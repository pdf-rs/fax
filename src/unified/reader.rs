//! Bounded lookahead bit reader for the unified CCITT decoder.

use crate::decoder::DecodeError;
use crate::BitReader;

use super::{Error, NoStop, StopCheck};

/// Check cooperative cancellation every 4,096 bytes pulled from the input
/// iterator (~0.1–0.5 ms of CCITT decoding), keeping inner-loop overhead
/// negligible while guaranteeing sub-millisecond cancellation on huge
/// scanlines or damaged-row resync scans.
const STOP_CHECK_BYTE_MASK: usize = 4095;

/// Bit reader for the unified decoder that enforces `max_input_bytes` before
/// pulling any byte (including lookahead) and tracks trailing consumed zero
/// bits for lossless EOL resynchronization.
pub(super) struct UnifiedReader<R> {
    read: R,
    partial: u64,
    valid: u8,
    trailing_zeros: u64,
    reverse_bits: bool,
    pub(super) bytes_read: usize,
    max_bytes: Option<usize>,
    eof: bool,
    budget_blocked: bool,
}

impl<E, R: Iterator<Item = Result<u8, E>>> UnifiedReader<R> {
    pub(super) fn new(
        read: R,
        reverse_bits: bool,
        max_bytes: Option<usize>,
        prefill: bool,
    ) -> Result<Self, Error<E>> {
        let mut reader = UnifiedReader {
            read,
            partial: 0,
            valid: 0,
            trailing_zeros: 0,
            reverse_bits,
            bytes_read: 0,
            max_bytes,
            eof: false,
            budget_blocked: false,
        };
        if prefill {
            reader.fill_to(16, &NoStop)?;
        }
        Ok(reader)
    }

    pub(super) fn valid_bits(&self) -> u8 {
        self.valid
    }

    pub(super) fn fill_to(&mut self, min_bits: u8, stop: &impl StopCheck) -> Result<(), Error<E>> {
        while self.valid < min_bits && !self.eof && !self.budget_blocked {
            if self.max_bytes.is_some_and(|max| self.bytes_read >= max) {
                self.budget_blocked = true;
                break;
            }
            match self.read.next() {
                Some(Ok(byte)) => {
                    let byte = if self.reverse_bits {
                        byte.reverse_bits()
                    } else {
                        byte
                    };
                    self.partial = (self.partial << 8) | u64::from(byte);
                    self.valid += 8;
                    self.bytes_read += 1;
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

    pub(super) fn peek(&self, bits: u8) -> Option<u16> {
        if bits > 16 || self.valid < bits {
            return None;
        }
        if bits == 0 {
            return Some(0);
        }
        let shift = self.valid - bits;
        let mask = (1u64 << bits) - 1;
        Some(((self.partial >> shift) & mask) as u16)
    }

    pub(super) fn bits_to_byte_boundary(&self) -> u8 {
        self.valid & 7
    }

    pub(super) fn missing_bits_error(&self) -> Error<E> {
        if self.budget_blocked {
            Error::LimitExceeded
        } else {
            Error::Invalid
        }
    }

    pub(super) fn peek_u32(
        &mut self,
        bits: u8,
        stop: &impl StopCheck,
    ) -> Result<Option<u32>, Error<E>> {
        debug_assert!(bits <= 32);
        self.fill_to(bits, stop)?;
        if self.valid >= bits {
            let shift = self.valid - bits;
            let mask = if bits == 32 {
                u64::from(u32::MAX)
            } else {
                (1u64 << bits) - 1
            };
            Ok(Some(((self.partial >> shift) & mask) as u32))
        } else {
            Ok(None)
        }
    }

    fn update_trailing_zeros(&mut self, bits: u8) {
        let taken = bits.min(self.valid);
        if taken == 0 {
            return;
        }
        let shift = self.valid - taken;
        let mask = if taken >= 64 {
            u64::MAX
        } else {
            (1u64 << taken) - 1
        };
        let val = (self.partial >> shift) & mask;
        if val == 0 {
            self.trailing_zeros = self.trailing_zeros.saturating_add(u64::from(taken));
        } else {
            self.trailing_zeros = u64::from(val.trailing_zeros());
        }
    }

    /// Consume bits without prefetching more bytes from the underlying iterator.
    pub(super) fn consume_no_fill(&mut self, bits: u8) {
        self.update_trailing_zeros(bits);
        self.valid = self.valid.saturating_sub(bits);
    }

    pub(super) fn consume_checked(
        &mut self,
        bits: u8,
        stop: &impl StopCheck,
    ) -> Result<(), Error<E>> {
        self.consume_no_fill(bits);
        self.fill_to(16, stop)
    }

    pub(super) fn align_to_byte(&mut self, stop: &impl StopCheck) -> Result<(), Error<E>> {
        let n = self.bits_to_byte_boundary();
        if n > 0 {
            self.consume_checked(n, stop)?;
        }
        Ok(())
    }

    /// Discard remaining bits in the current byte without pulling more bytes
    /// (ISO 32000-1/2 §7.4.6: at EOD, skip to the next byte boundary).
    pub(super) fn align_eod_in_place(&mut self) {
        let n = self.bits_to_byte_boundary();
        if n > 0 {
            self.consume_no_fill(n);
        }
    }

    /// Exact number of input bytes used up to the current position (excluding
    /// unread lookahead bytes still buffered in `partial`).
    pub(super) fn bytes_used(&self) -> usize {
        self.bytes_read.saturating_sub(usize::from(self.valid / 8))
    }

    fn buffered_bits_all_zero(&self) -> bool {
        if self.valid == 0 {
            return true;
        }
        let rem = if self.valid >= 64 {
            self.partial
        } else {
            self.partial & ((1u64 << self.valid) - 1)
        };
        rem == 0
    }

    /// Probe the iterator once at exact `max_input_bytes` to distinguish
    /// genuine EOF (`Ok(true)`) from unread trailing bytes (`Ok(false)`,
    /// marking `budget_blocked`).
    fn probe_eof_at_budget(&mut self) -> Result<bool, Error<E>> {
        match self.read.next() {
            None => {
                self.eof = true;
                self.budget_blocked = false;
                Ok(true)
            }
            Some(Ok(_)) => {
                self.budget_blocked = true;
                Ok(false)
            }
            Some(Err(e)) => Err(Error::Reader(e)),
        }
    }

    /// True when the underlying iterator has genuinely reached EOF and no `1`
    /// bits remain in the buffered tail (including multi-byte zero tails).
    pub(super) fn at_clean_eof(&mut self, stop: &impl StopCheck) -> Result<bool, Error<E>> {
        if !self.buffered_bits_all_zero() {
            return Ok(false);
        }

        // Pull any additional trailing zero bytes into `partial` (keeping
        // non-zero bytes intact for subsequent EOL/row decoding) so multi-byte
        // zero tails at EOF are recognized cleanly without over-prefetching.
        while !self.eof && self.buffered_bits_all_zero() {
            if self.max_bytes.is_some_and(|max| self.bytes_read >= max) {
                return self.probe_eof_at_budget();
            }
            if self.valid > 56 {
                // Already holding 57..=64 zero bits; compact 8 zero bits into
                // `trailing_zeros` while retaining >= 49 zero bits (>= 11 for EOL).
                self.consume_no_fill(8);
            }
            match self.read.next() {
                Some(Ok(byte)) => {
                    let byte = if self.reverse_bits {
                        byte.reverse_bits()
                    } else {
                        byte
                    };
                    self.partial = (self.partial << 8) | u64::from(byte);
                    self.valid += 8;
                    self.bytes_read += 1;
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

        Ok(self.eof && !self.budget_blocked && self.buffered_bits_all_zero())
    }

    /// True when all buffered bits after the next single bit are zero and the
    /// underlying stream is at genuine EOF (used for partial 2D RTC at EOF).
    pub(super) fn at_clean_eof_after_one_bit(&mut self) -> Result<bool, Error<E>> {
        if self.valid == 0 {
            return Ok(false);
        }
        let rem_bits = self.valid - 1;
        if rem_bits > 0 && (self.partial & ((1u64 << rem_bits) - 1)) != 0 {
            return Ok(false);
        }
        if !self.eof && self.max_bytes.is_some_and(|max| self.bytes_read >= max) {
            return self.probe_eof_at_budget();
        }
        Ok(self.eof && !self.budget_blocked)
    }

    /// 9 leading zeros cannot begin any valid T.4 run-length code (max 7 zeros)
    /// or T.4 2D `(tag, mode)` prefix (max 7 zeros).
    pub(super) fn is_eol_ahead(&self) -> bool {
        self.peek(9) == Some(0)
    }

    /// Skip zero fill bits and consume an EOL marker (`>= 11` zero bits followed by `1`).
    pub(super) fn skip_to_eol(&mut self, stop: &impl StopCheck) -> Result<(), Error<E>> {
        self.skip_to_eol_inner(true, stop)
    }

    /// Like [`UnifiedReader::skip_to_eol`], but does not prefetch past the
    /// terminating `1` bit (used for the final EOL of an RTC).
    pub(super) fn skip_to_eol_no_fill(&mut self, stop: &impl StopCheck) -> Result<(), Error<E>> {
        self.skip_to_eol_inner(false, stop)
    }

    fn skip_to_eol_inner(
        &mut self,
        fill_after_end: bool,
        stop: &impl StopCheck,
    ) -> Result<(), Error<E>> {
        let mut zeros: u64 = 0;
        loop {
            if self.valid == 0 {
                self.fill_to(1, stop)?;
            }
            match self.peek(1) {
                Some(0) => {
                    if fill_after_end {
                        self.consume_checked(1, stop)?;
                    } else {
                        self.consume_no_fill(1);
                    }
                    zeros += 1;
                }
                Some(1) => {
                    if fill_after_end {
                        self.consume_checked(1, stop)?;
                    } else {
                        self.consume_no_fill(1);
                    }
                    if zeros >= 11 {
                        return Ok(());
                    }
                    return Err(Error::Invalid);
                }
                _ => return Err(self.missing_bits_error()),
            }
        }
    }

    /// Scan forward through damaged row bits until an EOL (`>= 11` zeros + `1`)
    /// is found and consumed, strictly honoring `max_input_bytes`.
    ///
    /// Seeds the zero counter from `self.trailing_zeros` so a corrupted row
    /// that consumed leading zeros of its terminating EOL never skips past
    /// that EOL into the following valid row.
    pub(super) fn resync_to_eol(&mut self, stop: &impl StopCheck) -> Result<(), Error<E>> {
        let mut zeros: u64 = self.trailing_zeros;
        loop {
            match self.peek(1) {
                Some(0) => {
                    self.consume_checked(1, stop)?;
                    zeros = zeros.saturating_add(1);
                }
                Some(1) => {
                    self.consume_checked(1, stop)?;
                    if zeros >= 11 {
                        return Ok(());
                    }
                    zeros = 0;
                }
                _ => return Err(self.missing_bits_error()),
            }
        }
    }
}

/// Stack-local `BitReader` adapter that captures reader I/O and cancellation
/// errors that would otherwise be converted to `None` by `maps::Entry::find`'s
/// `.ok()?`.
pub(super) struct ErrorCapturingReader<'a, R, E, S> {
    reader: &'a mut UnifiedReader<R>,
    stop: &'a S,
    captured_error: Option<Error<E>>,
}

impl<'a, E, R: Iterator<Item = Result<u8, E>>, S: StopCheck> ErrorCapturingReader<'a, R, E, S> {
    pub(super) fn new(reader: &'a mut UnifiedReader<R>, stop: &'a S) -> Self {
        ErrorCapturingReader {
            reader,
            stop,
            captured_error: None,
        }
    }

    pub(super) fn take_captured_error(&mut self) -> Result<(), Error<E>> {
        if let Some(e) = self.captured_error.take() {
            Err(e)
        } else {
            Ok(())
        }
    }

    pub(super) fn map_decode_error(&mut self, err: DecodeError<()>) -> Error<E> {
        if let Some(e) = self.captured_error.take() {
            return e;
        }
        match err {
            DecodeError::Unsupported => Error::Unsupported,
            DecodeError::Reader(()) | DecodeError::Invalid => Error::Invalid,
        }
    }
}

impl<'a, E, R: Iterator<Item = Result<u8, E>>, S: StopCheck> BitReader
    for ErrorCapturingReader<'a, R, E, S>
{
    type Error = ();

    fn peek(&self, bits: u8) -> Option<u16> {
        self.reader.peek(bits)
    }

    fn consume(&mut self, bits: u8) -> Result<(), ()> {
        match self.reader.consume_checked(bits, self.stop) {
            Ok(()) => Ok(()),
            Err(err @ Error::Reader(_)) => {
                self.captured_error = Some(err);
                Err(())
            }
            #[cfg(feature = "enough")]
            Err(err @ Error::Stopped(_)) => {
                self.captured_error = Some(err);
                Err(())
            }
            Err(_) => Err(()),
        }
    }

    fn bits_to_byte_boundary(&self) -> u8 {
        self.reader.bits_to_byte_boundary()
    }
}
