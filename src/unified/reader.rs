//! Bounded lookahead bit reader for the unified CCITT decoder.
//!
//! Maintains a left-aligned `u64` bit buffer (`buf`, `valid`) with all unused
//! lower `64 - valid` bits guaranteed zero, enabling single-shift peeks,
//! single-instruction `leading_zeros()` EOL/V(0) scans, register-cached inner
//! decode loops, and 8-byte bulk `u64::from_be_bytes` refills for slices.

use core::convert::{Infallible, TryFrom, TryInto};

use super::{Error, StopCheck};

/// Check cooperative cancellation every 4,096 bytes pulled from the input
/// source (~0.1–0.5 ms of CCITT decoding), keeping inner-loop overhead
/// negligible while guaranteeing sub-millisecond cancellation on huge
/// scanlines or damaged-row resync scans.
const STOP_CHECK_BYTE_MASK: u64 = 4095;

/// Opaque in-memory byte slice source backing [`super::Decoder::from_slice`]
/// (aliased as [`super::SliceDecoder`]).
///
/// Enables 64-bit bulk refills (`u64::from_be_bytes` / `u64::from_le_bytes`)
/// with zero `unsafe` code while preserving exact [`super::Decoder::bytes_used`],
/// [`super::Limits::max_input_bytes`], and [`StopCheck`] semantics.
#[derive(Debug)]
pub struct SliceInput<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> SliceInput<'a> {
    #[inline]
    pub(super) fn new(data: &'a [u8]) -> Self {
        SliceInput { data, pos: 0 }
    }
}

/// Sealed input byte source implemented for all fallible byte iterators
/// (`Iterator<Item = Result<u8, E>>`) and [`SliceInput`].
///
/// Callers do not implement this trait directly; construct a [`super::Decoder`]
/// via [`super::Decoder::from_slice`] or [`super::Decoder::new`].
pub trait ByteSource: sealed::Sealed {
    /// Reader error type (`Infallible` for [`SliceInput`]).
    type Error;

    /// True when the source is an in-memory slice whose lookahead cannot fail.
    #[doc(hidden)]
    const IS_SLICE: bool = false;

    #[doc(hidden)]
    fn next_byte(&mut self) -> Option<Result<u8, Self::Error>>;

    /// Optional 8-byte bulk load starting at `byte_pos` (MSB-first or LSB-first).
    /// Returns `Some((word, new_pos))` when 8 bytes are available from `byte_pos`.
    #[doc(hidden)]
    #[inline(always)]
    fn load_u64_bulk(&mut self, _byte_pos: usize, _reverse_bits: bool) -> Option<(u64, usize)> {
        None
    }
}

mod sealed {
    pub trait Sealed {}
    impl<E, R: Iterator<Item = Result<u8, E>>> Sealed for R {}
    impl Sealed for super::SliceInput<'_> {}
}

impl<E, R: Iterator<Item = Result<u8, E>>> ByteSource for R {
    type Error = E;

    #[inline(always)]
    fn next_byte(&mut self) -> Option<Result<u8, E>> {
        self.next()
    }
}

impl ByteSource for SliceInput<'_> {
    type Error = Infallible;
    const IS_SLICE: bool = true;

    #[inline(always)]
    fn next_byte(&mut self) -> Option<Result<u8, Infallible>> {
        if self.pos < self.data.len() {
            let b = self.data[self.pos];
            self.pos += 1;
            Some(Ok(b))
        } else {
            None
        }
    }

    #[inline(always)]
    fn load_u64_bulk(&mut self, byte_pos: usize, reverse_bits: bool) -> Option<(u64, usize)> {
        if self.data.len() >= 8 && byte_pos <= self.data.len() - 8 {
            let chunk: [u8; 8] = self.data[byte_pos..byte_pos + 8].try_into().unwrap();
            let word = if reverse_bits {
                u64::from_le_bytes(chunk).reverse_bits()
            } else {
                u64::from_be_bytes(chunk)
            };
            let new_pos = byte_pos + 8;
            self.pos = new_pos;
            Some((word, new_pos))
        } else {
            None
        }
    }
}

/// Single-byte fast-path state collapsing `max_bytes`, `stop`, `reverse_bits`,
/// `eof`, and `budget_blocked` into one branch during hot-loop refills.
#[derive(Copy, Clone, PartialEq, Eq)]
enum RefillMode {
    FastMsb,
    FastLsb,
    Checked,
}

/// Bit reader for the unified decoder that enforces `max_input_bytes` before
/// pulling any byte (including lookahead) and optionally tracks trailing
/// consumed zero bits for lossless EOL resynchronization.
pub(super) struct UnifiedReader<R> {
    read: R,
    /// Left-aligned bit buffer: MSB (bit 63) is the next bit to read; bits
    /// `0..(64 - valid)` are always `0`.
    pub(super) buf: u64,
    /// Number of valid bits currently held in `buf` (`0..=64`).
    pub(super) valid: u8,
    mode: RefillMode,
    pub(super) trailing_zeros: u64,
    pub(super) track_trailing_zeros: bool,
    reverse_bits: bool,
    pub(super) bytes_read: u64,
    max_bytes: Option<u64>,
    hot_refill_bits: u8,
    eof: bool,
    budget_blocked: bool,
    saw_byte_past_budget: bool,
}

impl<R: ByteSource> UnifiedReader<R> {
    pub(super) fn new(
        read: R,
        reverse_bits: bool,
        max_bytes: Option<usize>,
        track_trailing_zeros: bool,
        allow_24bit_lookahead: bool,
        stop: &StopCheck,
        prefill: bool,
    ) -> Result<Self, Error<R::Error>> {
        let mode = if allow_24bit_lookahead && max_bytes.is_none() && !stop.may_stop() {
            if reverse_bits {
                RefillMode::FastLsb
            } else {
                RefillMode::FastMsb
            }
        } else {
            RefillMode::Checked
        };
        let mut reader = UnifiedReader {
            read,
            buf: 0,
            valid: 0,
            mode,
            trailing_zeros: 0,
            track_trailing_zeros,
            reverse_bits,
            bytes_read: 0,
            max_bytes: max_bytes.map(|m| m as u64),
            hot_refill_bits: if allow_24bit_lookahead { 24 } else { 16 },
            eof: false,
            budget_blocked: false,
            saw_byte_past_budget: false,
        };
        if prefill {
            reader.fill_to(16, &StopCheck::none())?;
        }
        Ok(reader)
    }

    #[inline(always)]
    pub(super) fn valid_bits(&self) -> u8 {
        self.valid
    }

    /// Cap hot scanline decode refills to 16 bits near the end of a markerless
    /// height-delimited image (`remaining_rows <= 24`) so inner row loops stay
    /// within the baseline 16-bit lookahead window. Marker peeks in
    /// `prepare_row` / `is_direct_g3_rtc` may still pull up to 24–26 bits via
    /// `peek_u32` / `fill_to` when checking for EOFB or RTC.
    #[inline]
    pub(super) fn cap_lookahead_16(&mut self) {
        self.hot_refill_bits = 16;
        self.mode = RefillMode::Checked;
    }

    /// Ensure at least `min_bits` bits are buffered (up to EOF or `max_bytes`).
    #[inline]
    pub(super) fn fill_to(
        &mut self,
        min_bits: u8,
        stop: &StopCheck,
    ) -> Result<(), Error<R::Error>> {
        if self.valid >= min_bits {
            return Ok(());
        }
        self.fill_slow(min_bits, stop)
    }

    #[inline(always)]
    fn fill_fast<const LSB: bool>(
        &mut self,
        mut buf: u64,
        mut valid: u8,
        min_bits: u8,
    ) -> Result<(u64, u8), Error<R::Error>> {
        if let Ok(byte_pos) = usize::try_from(self.bytes_read - u64::from((valid + 7) >> 3)) {
            if let Some((word, new_pos)) = self.read.load_u64_bulk(byte_pos, LSB) {
                let bit_in_byte = (64 - valid) & 7;
                self.bytes_read = new_pos as u64;
                return Ok((word << bit_in_byte, 64 - bit_in_byte));
            }
        }
        let start_valid = valid;
        while valid < min_bits {
            match self.read.next_byte() {
                Some(Ok(byte)) => {
                    let b = if LSB { byte.reverse_bits() } else { byte };
                    buf |= u64::from(b) << (56 - valid);
                    valid += 8;
                }
                Some(Err(e)) => {
                    self.bytes_read = self
                        .bytes_read
                        .saturating_add(u64::from((valid - start_valid) >> 3));
                    self.buf = buf;
                    self.valid = valid;
                    return Err(Error::Reader(e));
                }
                None => {
                    self.eof = true;
                    self.mode = RefillMode::Checked;
                    break;
                }
            }
        }
        self.bytes_read = self
            .bytes_read
            .saturating_add(u64::from((valid - start_valid) >> 3));
        Ok((buf, valid))
    }

    /// Inline 8-byte bulk refill for `SliceInput` under `RefillMode::Checked`
    /// (`max_input_bytes` and/or `StopCheck` active).
    ///
    /// Runs whenever 8 bytes stay strictly inside `max_bytes` and strictly
    /// before the next 4,096-byte `StopCheck` boundary; falls back to the
    /// byte-by-byte loop at the exact 4,096-byte cadence and within the final
    /// 7 bytes of `max_bytes` or EOF.
    #[inline(always)]
    fn try_fill_checked_slice(&mut self, valid: u8, stop: &StopCheck) -> Option<(u64, u8)> {
        let byte_pos = self.bytes_read - u64::from((valid + 7) >> 3);
        let end_pos = byte_pos.checked_add(8)?;
        if let Some(max) = self.max_bytes {
            if end_pos > max {
                return None;
            }
        }
        if stop.may_stop() {
            let next_stop =
                (self.bytes_read & !STOP_CHECK_BYTE_MASK).saturating_add(STOP_CHECK_BYTE_MASK + 1);
            if end_pos >= next_stop {
                return None;
            }
        }
        let bp = usize::try_from(byte_pos).ok()?;
        let (word, new_pos) = self.read.load_u64_bulk(bp, self.reverse_bits)?;
        let bit_in_byte = (64 - valid) & 7;
        self.bytes_read = new_pos as u64;
        Some((word << bit_in_byte, 64 - bit_in_byte))
    }

    /// Fast inline hot-loop refill taking `(buf, valid)` by value so LLVM keeps
    /// them in CPU registers with zero stack spills.
    ///
    /// For [`SliceInput`], performs a single 8-byte `u64::from_be_bytes` (or
    /// `u64::from_le_bytes().reverse_bits()`) load yielding `57..=64` valid
    /// bits (including in `Checked` mode when inside budget and stop boundaries).
    /// For general iterators, pulls until `valid >= 24` when at least 24 stream
    /// bits are guaranteed to follow, or caps to 16 bits near markerless
    /// boundaries.
    #[inline(always)]
    pub(super) fn refill_hot_regs(
        &mut self,
        buf: u64,
        valid: u8,
        stop: &StopCheck,
    ) -> Result<(u64, u8), Error<R::Error>> {
        match self.mode {
            RefillMode::FastMsb => self.fill_fast::<false>(buf, valid, 24),
            RefillMode::FastLsb => self.fill_fast::<true>(buf, valid, 24),
            RefillMode::Checked => {
                if R::IS_SLICE && !self.eof && !self.budget_blocked {
                    if let Some(res) = self.try_fill_checked_slice(valid, stop) {
                        return Ok(res);
                    }
                }
                self.refill_hot_cold(buf, valid, stop)
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn refill_hot_cold(
        &mut self,
        buf: u64,
        valid: u8,
        stop: &StopCheck,
    ) -> Result<(u64, u8), Error<R::Error>> {
        self.buf = buf;
        self.valid = valid;
        self.fill_slow(self.hot_refill_bits, stop)?;
        Ok((self.buf, self.valid))
    }

    fn fill_slow(&mut self, min_bits: u8, stop: &StopCheck) -> Result<(), Error<R::Error>> {
        if self.eof || self.budget_blocked {
            return Ok(());
        }
        match self.mode {
            RefillMode::FastMsb => {
                let (buf, valid) = self.fill_fast::<false>(self.buf, self.valid, min_bits)?;
                self.buf = buf;
                self.valid = valid;
                return Ok(());
            }
            RefillMode::FastLsb => {
                let (buf, valid) = self.fill_fast::<true>(self.buf, self.valid, min_bits)?;
                self.buf = buf;
                self.valid = valid;
                return Ok(());
            }
            RefillMode::Checked => {}
        }

        while self.valid < min_bits {
            if self.max_bytes.is_some_and(|max| self.bytes_read >= max) {
                self.budget_blocked = true;
                break;
            }
            match self.read.next_byte() {
                Some(Ok(byte)) => {
                    let byte = if self.reverse_bits {
                        byte.reverse_bits()
                    } else {
                        byte
                    };
                    self.buf |= u64::from(byte) << (56 - self.valid);
                    self.valid += 8;
                    self.bytes_read = self.bytes_read.saturating_add(1);
                    if (self.bytes_read & STOP_CHECK_BYTE_MASK) == 0 {
                        stop.check()?;
                    }
                }
                Some(Err(e)) => return Err(Error::Reader(e)),
                None => {
                    self.eof = true;
                    break;
                }
            }
        }
        Ok(())
    }

    #[inline(always)]
    pub(super) fn peek(&self, bits: u8) -> Option<u16> {
        if bits > 16 || self.valid < bits {
            return None;
        }
        if bits == 0 {
            return Some(0);
        }
        Some((self.buf >> (64 - bits)) as u16)
    }

    #[inline(always)]
    pub(super) fn bits_to_byte_boundary(&self) -> u8 {
        self.valid & 7
    }

    pub(super) fn missing_bits_error(&self) -> Error<R::Error> {
        if self.budget_blocked {
            Error::LimitExceeded
        } else {
            Error::Invalid
        }
    }

    pub(super) fn peek_u32(
        &mut self,
        bits: u8,
        stop: &StopCheck,
    ) -> Result<Option<u32>, Error<R::Error>> {
        debug_assert!(bits > 0 && bits <= 32);
        self.fill_to(bits, stop)?;
        if self.valid >= bits {
            Ok(Some((self.buf >> (64 - bits)) as u32))
        } else {
            Ok(None)
        }
    }

    #[inline]
    fn record_consumed_bits(&mut self, prev_buf: u64, bits: u8) {
        if !self.track_trailing_zeros || bits == 0 {
            return;
        }
        let val = if bits >= 64 {
            prev_buf
        } else {
            prev_buf >> (64 - bits)
        };
        if val == 0 {
            self.trailing_zeros = self.trailing_zeros.saturating_add(u64::from(bits));
        } else {
            self.trailing_zeros = u64::from(val.trailing_zeros());
        }
    }

    /// Consume bits without prefetching more bytes from the underlying iterator.
    #[inline(always)]
    pub(super) fn consume_no_fill(&mut self, bits: u8) {
        let taken = bits.min(self.valid);
        if taken == 0 {
            return;
        }
        if self.track_trailing_zeros {
            self.record_consumed_bits(self.buf, taken);
        }
        self.buf = if taken >= 64 { 0 } else { self.buf << taken };
        self.valid -= taken;
    }

    #[inline]
    pub(super) fn consume_checked(
        &mut self,
        bits: u8,
        stop: &StopCheck,
    ) -> Result<(), Error<R::Error>> {
        self.consume_no_fill(bits);
        self.fill_to(16, stop)
    }

    pub(super) fn align_to_byte(&mut self, stop: &StopCheck) -> Result<(), Error<R::Error>> {
        let n = self.bits_to_byte_boundary();
        if n > 0 {
            self.consume_checked(n, stop)?;
        }
        Ok(())
    }

    /// Discard remaining bits in the current byte without pulling more bytes
    /// (ISO 32000-1/2 §7.4.6: at EOD, skip to the next byte boundary).
    #[inline]
    pub(super) fn align_eod_in_place(&mut self) {
        let n = self.bits_to_byte_boundary();
        if n > 0 {
            self.consume_no_fill(n);
        }
    }

    /// Total number of bytes pulled from the underlying iterator (saturating
    /// at `usize::MAX` on 32-bit targets for unbounded streams > 4 GiB).
    #[inline]
    pub(super) fn bytes_consumed(&self) -> usize {
        usize::try_from(self.bytes_read).unwrap_or(usize::MAX)
    }

    /// Exact number of input bytes used up to the current position (excluding
    /// unread lookahead bytes still buffered in `buf` and any single EOF-probe
    /// byte pulled past `max_input_bytes`).
    #[inline]
    pub(super) fn bytes_used(&self) -> usize {
        let unconsumed = u64::from(self.valid / 8) + u64::from(self.saw_byte_past_budget);
        let used = self.bytes_read.saturating_sub(unconsumed);
        usize::try_from(used).unwrap_or(usize::MAX)
    }

    #[inline(always)]
    fn buffered_bits_all_zero(&self) -> bool {
        self.buf == 0
    }

    /// Probe the source once at exact `max_input_bytes` to distinguish
    /// genuine EOF (`Ok(true)`) from unread trailing bytes (`Ok(false)`,
    /// marking `budget_blocked`). Latches the non-EOF probe result so a second
    /// check never drops another byte or falsely reports clean EOF.
    fn probe_eof_at_budget(&mut self) -> Result<bool, Error<R::Error>> {
        if self.saw_byte_past_budget {
            return Ok(false);
        }
        match self.read.next_byte() {
            None => {
                self.eof = true;
                self.mode = RefillMode::Checked;
                self.budget_blocked = false;
                Ok(true)
            }
            Some(Ok(_)) => {
                self.bytes_read = self.bytes_read.saturating_add(1);
                self.saw_byte_past_budget = true;
                self.budget_blocked = true;
                Ok(false)
            }
            Some(Err(e)) => Err(Error::Reader(e)),
        }
    }

    /// True when the underlying source has genuinely reached EOF and no `1`
    /// bits remain in the buffered tail (including multi-byte zero tails).
    pub(super) fn at_clean_eof(&mut self, stop: &StopCheck) -> Result<bool, Error<R::Error>> {
        if !self.buffered_bits_all_zero() {
            return Ok(false);
        }

        while !self.eof && self.buffered_bits_all_zero() {
            if self.max_bytes.is_some_and(|max| self.bytes_read >= max) {
                // A byte beyond the budget means the rest of the stream is
                // unavailable, so this is truncation at a clean boundary
                // rather than a clean end. Decoding the zero tail instead
                // would report damage that is not in the data.
                return if self.probe_eof_at_budget()? {
                    Ok(true)
                } else {
                    Err(Error::LimitExceeded)
                };
            }
            if self.valid > 56 {
                self.consume_no_fill(8);
            }
            match self.read.next_byte() {
                Some(Ok(byte)) => {
                    let byte = if self.reverse_bits {
                        byte.reverse_bits()
                    } else {
                        byte
                    };
                    self.buf |= u64::from(byte) << (56 - self.valid);
                    self.valid += 8;
                    self.bytes_read = self.bytes_read.saturating_add(1);
                    if (self.bytes_read & STOP_CHECK_BYTE_MASK) == 0 {
                        stop.check()?;
                    }
                }
                Some(Err(e)) => return Err(Error::Reader(e)),
                None => {
                    self.eof = true;
                    self.mode = RefillMode::Checked;
                    break;
                }
            }
        }

        Ok(self.eof && !self.budget_blocked && self.buffered_bits_all_zero())
    }

    /// True when all buffered bits after the next single bit are zero and the
    /// underlying stream is at genuine EOF (used for partial 2D RTC at EOF).
    pub(super) fn at_clean_eof_after_one_bit(&mut self) -> Result<bool, Error<R::Error>> {
        if self.valid == 0 || (self.buf << 1) != 0 {
            return Ok(false);
        }
        if !self.eof && self.max_bytes.is_some_and(|max| self.bytes_read >= max) {
            // A byte beyond `max_input_bytes` is truncation, not damage.
            return if self.probe_eof_at_budget()? {
                Ok(true)
            } else {
                Err(Error::LimitExceeded)
            };
        }
        Ok(self.eof && !self.budget_blocked)
    }

    /// 9 leading zeros cannot begin any valid T.4 run-length code (max 7 zeros)
    /// or T.4 2D `(tag, mode)` prefix (max 7 zeros).
    #[inline(always)]
    pub(super) fn is_eol_ahead(&self) -> bool {
        self.valid >= 9 && (self.buf >> 55) == 0
    }

    /// Skip zero fill bits and consume an EOL marker (`>= 11` zero bits followed by `1`).
    pub(super) fn skip_to_eol(&mut self, stop: &StopCheck) -> Result<(), Error<R::Error>> {
        self.skip_to_eol_inner(true, stop)
    }

    /// Like [`UnifiedReader::skip_to_eol`], but does not prefetch past the
    /// terminating `1` bit (used for the final EOL of an RTC).
    pub(super) fn skip_to_eol_no_fill(&mut self, stop: &StopCheck) -> Result<(), Error<R::Error>> {
        self.skip_to_eol_inner(false, stop)
    }

    fn skip_to_eol_inner(
        &mut self,
        fill_after_end: bool,
        stop: &StopCheck,
    ) -> Result<(), Error<R::Error>> {
        let mut zeros: u64 = 0;
        loop {
            if self.valid == 0 {
                self.fill_to(if fill_after_end { 16 } else { 1 }, stop)?;
                if self.valid == 0 {
                    return Err(self.missing_bits_error());
                }
            }
            let lz = self.buf.leading_zeros().min(u32::from(self.valid)) as u8;
            if lz < self.valid {
                let total_zeros = zeros.saturating_add(u64::from(lz));
                self.consume_no_fill(lz + 1);
                if fill_after_end {
                    self.fill_to(16, stop)?;
                }
                return if total_zeros >= 11 {
                    Ok(())
                } else {
                    Err(Error::Invalid)
                };
            }
            zeros = zeros.saturating_add(u64::from(self.valid));
            self.consume_no_fill(self.valid);
        }
    }

    /// Scan forward through damaged row bits until an EOL (`>= 11` zeros + `1`)
    /// is found and consumed, strictly honoring `max_input_bytes`.
    pub(super) fn resync_to_eol(&mut self, stop: &StopCheck) -> Result<(), Error<R::Error>> {
        let mut zeros: u64 = self.trailing_zeros;
        loop {
            if self.valid == 0 {
                self.fill_to(16, stop)?;
                if self.valid == 0 {
                    return Err(self.missing_bits_error());
                }
            }
            let lz = self.buf.leading_zeros().min(u32::from(self.valid)) as u8;
            if lz < self.valid {
                let total_zeros = zeros.saturating_add(u64::from(lz));
                self.consume_no_fill(lz + 1);
                if total_zeros >= 11 {
                    self.fill_to(16, stop)?;
                    return Ok(());
                }
                zeros = 0;
            } else {
                zeros = zeros.saturating_add(u64::from(self.valid));
                self.consume_no_fill(self.valid);
            }
        }
    }
}
