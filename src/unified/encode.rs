use alloc::vec::Vec;
use core::fmt;
use core::mem;

use super::{StopCheck, StopReason};
use crate::maps::{black, white, EDFB_HALF};
use crate::{BitWriter, Bits, Color};

pub(crate) const PASS_BITS: Bits = Bits { data: 1, len: 4 };
pub(crate) const HORIZONTAL_BITS: Bits = Bits { data: 1, len: 3 };
/// Vertical mode codes indexed by `(delta + 3) as usize` for `delta` in `-3..=3`.
pub(crate) const VERTICAL_BITS: [Bits; 7] = [
    Bits { data: 2, len: 7 }, // V(-3)
    Bits { data: 2, len: 6 }, // V(-2)
    Bits { data: 2, len: 3 }, // V(-1)
    Bits { data: 1, len: 1 }, // V(0)
    Bits { data: 3, len: 3 }, // V(+1)
    Bits { data: 3, len: 6 }, // V(+2)
    Bits { data: 3, len: 7 }, // V(+3)
];

/// Error returned by [`Encoder`] and [`encode_packed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncodeError {
    /// `columns` was `0`.
    ZeroWidth,
    /// Input packed byte slice was shorter than required.
    ShortRow {
        /// Minimum number of bytes required.
        expected: u64,
        /// Actual slice length provided.
        actual: usize,
    },
    /// [`Encoder::encode_pels`] received fewer or more than `columns` pixels.
    WrongPelCount {
        /// Configured row width in pixels.
        expected: u32,
    },
    /// [`Encoder::encode_transitions`] received transitions that are not
    /// strictly increasing or contain a value `>= columns`.
    InvalidTransitions,
    /// Encoding more than `u32::MAX` rows is not supported.
    RowCountOverflow,
    /// Memory allocation failed while growing an internal transition or output
    /// buffer.
    OutOfMemory,
    /// Stopped early by a [`StopCheck`].
    Stopped(StopReason),
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::ZeroWidth => f.write_str("row width (columns) must be greater than zero"),
            Self::ShortRow { expected, actual } => write!(
                f,
                "packed input too short: expected at least {} bytes, got {}",
                expected, actual
            ),
            Self::WrongPelCount { expected } => write!(
                f,
                "pel iterator length did not match configured width ({})",
                expected
            ),
            Self::InvalidTransitions => {
                f.write_str("transitions must be strictly increasing and less than columns")
            }
            Self::RowCountOverflow => f.write_str("row count overflowed u32::MAX"),
            Self::OutOfMemory => f.write_str("memory allocation failed"),
            Self::Stopped(reason) => write!(f, "encoding stopped: {}", reason),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for EncodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Stopped(reason) => Some(reason),
            _ => None,
        }
    }
}

#[inline(always)]
fn push_fallible<T>(vec: &mut Vec<T>, val: T) -> Result<(), EncodeError> {
    if vec.len() == vec.capacity() {
        reserve_cold(vec, 1)?;
    }
    vec.push(val);
    Ok(())
}

#[inline(always)]
fn extend_fallible(vec: &mut Vec<u8>, bytes: &[u8]) -> Result<(), EncodeError> {
    if vec.capacity() - vec.len() < bytes.len() {
        reserve_cold(vec, bytes.len())?;
    }
    vec.extend_from_slice(bytes);
    Ok(())
}

#[cold]
#[inline(never)]
fn reserve_cold<T>(vec: &mut Vec<T>, additional: usize) -> Result<(), EncodeError> {
    vec.try_reserve(additional)
        .map_err(|_| EncodeError::OutOfMemory)
}

/// Configuration for [`Encoder`] and [`encode_packed`].
///
/// Use one of the container presets to get the right bit polarity and framing
/// defaults:
/// - [`EncodeOptions::pdf`] for PDF `/CCITTFaxDecode` (`K = -1`)
/// - [`EncodeOptions::tiff_group4`] for TIFF Compression 4 (`WhiteIsZero` raw
///   sample bits, matching `libtiff` strip buffers and PBM `P4`)
/// - [`EncodeOptions::jbig2_mmr`] for JBIG2 MMR generic regions (ITU-T T.88 /
///   ISO 14492 §6.2.6)
#[derive(Clone, Debug)]
pub struct EncodeOptions {
    columns: u32,
    black_is_1: bool,
    end_of_block: bool,
    rows_are_byte_aligned: bool,
    msb_first: bool,
    stop: StopCheck,
}

impl EncodeOptions {
    /// Generic Group 4 options (`black_is_1 = false`, `end_of_block = true`,
    /// `rows_are_byte_aligned = false`, `msb_first = true`).
    #[inline]
    pub const fn new(columns: u32) -> Self {
        Self {
            columns,
            black_is_1: false,
            end_of_block: true,
            rows_are_byte_aligned: false,
            msb_first: true,
            stop: StopCheck::none(),
        }
    }

    /// Preset for PDF `/CCITTFaxDecode` with `/K -1` (ISO 32000-1/2 §7.4.6):
    /// `BlackIs1 = false` (`1` = white, `0` = black), `EndOfBlock = true`,
    /// `EncodedByteAlign = false`, MSB-first bits.
    #[inline]
    pub const fn pdf(columns: u32) -> Self {
        Self::new(columns)
    }

    /// Preset for TIFF Compression 4 (CCITT Group 4):
    /// `black_is_1 = true` (`0` bit = CCITT white run, `1` bit = CCITT black
    /// run — matching `libtiff` strip buffers for `WhiteIsZero` raw sample
    /// bits, as well as PBM `P4`), `end_of_block = true`, `FillOrder = 1`
    /// (`msb_first = true`).
    ///
    /// A `BlackIsZero` buffer has `1 = white`, which is the caller's inversion
    /// to make: chain `.with_black_is_1(false)`. For `FillOrder = 2`, chain
    /// `.with_msb_first(false)`.
    #[inline]
    pub const fn tiff_group4(columns: u32) -> Self {
        Self {
            columns,
            black_is_1: true,
            end_of_block: true,
            rows_are_byte_aligned: false,
            msb_first: true,
            stop: StopCheck::none(),
        }
    }

    /// Preset for JBIG2 MMR generic regions with a known compressed byte length
    /// (ITU-T T.88 / ISO 14492 §6.2.6): `black_is_1 = true`,
    /// `end_of_block = false` (omits the 24-bit EOFB trailer), MSB-first bits.
    ///
    /// An unknown-length JBIG2 generic region segment requires
    /// `.with_end_of_block(true)` even when its row count is known.
    #[inline]
    pub const fn jbig2_mmr(columns: u32) -> Self {
        Self {
            columns,
            black_is_1: true,
            end_of_block: false,
            rows_are_byte_aligned: false,
            msb_first: true,
            stop: StopCheck::none(),
        }
    }

    /// Configure packed-input bit polarity for
    /// [`Encoder::encode_packed_row`] and [`encode_packed`].
    ///
    /// - `false` (PDF default): `1` bit = white, `0` bit = black.
    /// - `true` (TIFF `WhiteIsZero` / PBM `P4` / JBIG2): `1` bit = black,
    ///   `0` bit = white.
    ///
    /// Does not affect [`Encoder::encode_transitions`] or
    /// [`Encoder::encode_pels`].
    #[inline]
    pub const fn with_black_is_1(mut self, black_is_1: bool) -> Self {
        self.black_is_1 = black_is_1;
        self
    }

    /// Configure whether [`Encoder::finish`] appends the 24-bit Group 4
    /// EOFB marker (`000000000001` × 2).
    #[inline]
    pub const fn with_end_of_block(mut self, end_of_block: bool) -> Self {
        self.end_of_block = end_of_block;
        self
    }

    /// Pad every encoded scanline with `0` bits to a byte boundary
    /// (PDF `EncodedByteAlign = true`).
    #[inline]
    pub const fn with_byte_aligned(mut self, byte_aligned: bool) -> Self {
        self.rows_are_byte_aligned = byte_aligned;
        self
    }

    /// Configure compressed output bit order within each byte:
    /// `true` = MSB-first (standard / TIFF `FillOrder = 1`),
    /// `false` = LSB-first (TIFF `FillOrder = 2`).
    #[inline]
    pub const fn with_msb_first(mut self, msb_first: bool) -> Self {
        self.msb_first = msb_first;
        self
    }

    /// Attach a cooperative cancellation check polled before each row and on
    /// [`Encoder::finish`] / [`Encoder::try_finish`].
    #[inline]
    pub fn with_stop(mut self, stop: StopCheck) -> Self {
        self.stop = stop;
        self
    }

    /// Configured image width in pixels.
    #[inline]
    pub const fn columns(&self) -> u32 {
        self.columns
    }

    /// Number of bytes in one 1-bit packed scanline (`ceil(columns / 8)`).
    #[inline]
    pub const fn packed_row_len(&self) -> usize {
        ((self.columns as u64 + 7) >> 3) as usize
    }

    /// Packed-input bit polarity (`true`: `1` = black, `false`: `0` = black).
    #[inline]
    pub const fn black_is_1(&self) -> bool {
        self.black_is_1
    }

    /// Whether [`Encoder::finish`] writes the 24-bit EOFB marker.
    #[inline]
    pub const fn end_of_block(&self) -> bool {
        self.end_of_block
    }

    /// Whether each encoded scanline is zero-padded to a byte boundary.
    #[inline]
    pub const fn is_byte_aligned(&self) -> bool {
        self.rows_are_byte_aligned
    }

    /// Compressed output bit order (`true` = MSB-first, `false` = LSB-first).
    #[inline]
    pub const fn msb_first(&self) -> bool {
        self.msb_first
    }
}

#[inline]
fn find_b1_idx(
    reference: &[u32],
    ref_idx: &mut usize,
    a0: u32,
    color_is_black: bool,
    start_of_line: bool,
) -> usize {
    if start_of_line {
        return 0;
    }
    let ref_len = reference.len();
    let mut idx = *ref_idx;
    if idx < ref_len && reference[idx] <= a0 {
        idx = find_b1_advance(reference, idx, a0);
        *ref_idx = idx;
    }
    let want_parity = usize::from(color_is_black);
    idx + ((idx ^ want_parity) & 1)
}

#[inline]
fn find_b1_advance(reference: &[u32], mut idx: usize, a0: u32) -> usize {
    let ref_len = reference.len();
    let probe_end = idx.saturating_add(16).min(ref_len);
    idx += 1;
    while idx < probe_end && reference[idx] <= a0 {
        idx += 1;
    }
    if idx < ref_len && reference[idx] <= a0 {
        idx += reference[idx..].partition_point(|&x| x <= a0);
    }
    idx
}

/// Private monomorphized sink so `unified::Encoder` (64-bit `FastBitWriter`)
/// and legacy `fax::encoder::Encoder<W: BitWriter>` share one T.6 row encoder.
trait BitSink {
    type Error;

    fn write_code(&mut self, bits: Bits) -> Result<(), Self::Error>;
    fn write_v0_ones(&mut self, count: usize) -> Result<(), Self::Error>;
    fn write_run(&mut self, color_is_black: bool, n: u32) -> Result<(), Self::Error>;
}

/// Private monomorphized transition source so `unified::Encoder` reads a
/// pre-extracted `&[u32]` slice with `V(0)` batching while legacy
/// `fax::encoder::Encoder<W>` consumes its pel iterator lazily on writer error.
trait TransitionSource {
    const SUPPORTS_V0_BATCH: bool;

    fn next_transition(&mut self) -> Option<u32>;
    fn match_v0_run(&mut self, reference_tail: &[u32]) -> (usize, u32, bool);
}

struct SliceTransitions<'a> {
    slice: &'a [u32],
    idx: usize,
}

impl<'a> TransitionSource for SliceTransitions<'a> {
    const SUPPORTS_V0_BATCH: bool = true;

    #[inline(always)]
    fn next_transition(&mut self) -> Option<u32> {
        if self.idx < self.slice.len() {
            let v = self.slice[self.idx];
            self.idx += 1;
            Some(v)
        } else {
            None
        }
    }

    #[inline(always)]
    fn match_v0_run(&mut self, reference_tail: &[u32]) -> (usize, u32, bool) {
        let mut matched = 0usize;
        let mut last_pos = 0u32;
        while self.idx < self.slice.len()
            && matched < reference_tail.len()
            && self.slice[self.idx] == reference_tail[matched]
        {
            last_pos = self.slice[self.idx];
            self.idx += 1;
            matched += 1;
        }
        (matched, last_pos, self.idx == self.slice.len())
    }
}

struct BitWriterSink<'a, W>(&'a mut W);

impl<'a, W: BitWriter> BitSink for BitWriterSink<'a, W> {
    type Error = W::Error;

    #[inline(always)]
    fn write_code(&mut self, bits: Bits) -> Result<(), W::Error> {
        self.0.write(bits)
    }

    #[inline(always)]
    fn write_v0_ones(&mut self, count: usize) -> Result<(), W::Error> {
        for _ in 0..count {
            self.0.write(VERTICAL_BITS[3])?;
        }
        Ok(())
    }

    #[inline]
    fn write_run(&mut self, color_is_black: bool, mut n: u32) -> Result<(), W::Error> {
        let table: &[(u16, Bits); 104] = if color_is_black {
            &black::ENTRIES
        } else {
            &white::ENTRIES
        };
        while n >= 2560 {
            self.0.write(table[103].1)?;
            n -= 2560;
        }
        if n >= 64 {
            let idx = (63 + (n >> 6)) as usize;
            self.0.write(table[idx].1)?;
            n &= 63;
        }
        self.0.write(table[n as usize].1)
    }
}

struct LazyPelTransitions<'a, I> {
    pels: I,
    x: u32,
    width: u32,
    prev: Color,
    current: &'a mut Vec<u32>,
}

impl<'a, I: Iterator<Item = Color>> TransitionSource for LazyPelTransitions<'a, I> {
    const SUPPORTS_V0_BATCH: bool = false;

    #[inline(always)]
    fn next_transition(&mut self) -> Option<u32> {
        while self.x < self.width {
            let c = self.pels.next()?;
            let pos = self.x;
            self.x += 1;
            if c != self.prev {
                debug!("  {pos} {c:?}");
                self.prev = c;
                self.current.push(pos);
                return Some(pos);
            }
        }
        None
    }

    #[inline]
    fn match_v0_run(&mut self, _reference_tail: &[u32]) -> (usize, u32, bool) {
        (0, 0, false)
    }
}

/// 64-bit bulk bit-writer supporting both MSB-first and LSB-first (`FillOrder = 2`)
/// compressed output with fallible buffer growth.
struct FastBitWriter {
    out: Vec<u8>,
    start_len: usize,
    buf: u64,
    bits: u32,
    lsb_first: bool,
}

impl FastBitWriter {
    #[inline]
    fn new(out: Vec<u8>, lsb_first: bool) -> Self {
        let start_len = out.len();
        Self {
            out,
            start_len,
            buf: 0,
            bits: 0,
            lsb_first,
        }
    }

    #[inline(always)]
    fn write_bits(&mut self, code: u32, len: u32) -> Result<(), EncodeError> {
        debug_assert!(len > 0 && len <= 32);
        debug_assert!(self.bits < 32);
        self.buf |= u64::from(code) << (64 - self.bits - len);
        self.bits += len;
        if self.bits >= 32 {
            self.flush_u32()?;
        }
        Ok(())
    }

    #[inline(always)]
    fn flush_u32(&mut self) -> Result<(), EncodeError> {
        let hi = (self.buf >> 32) as u32;
        let bytes = if self.lsb_first {
            // Reversing all 32 bits puts each byte's reversed bits in the
            // opposite byte lane, so `to_le_bytes()` restores byte order.
            hi.reverse_bits().to_le_bytes()
        } else {
            hi.to_be_bytes()
        };
        extend_fallible(&mut self.out, &bytes)?;
        self.buf <<= 32;
        self.bits -= 32;
        Ok(())
    }

    #[inline]
    fn pad_byte(&mut self) -> Result<(), EncodeError> {
        let needed = ((self.bits as usize) + 7) / 8;
        if needed == 0 {
            return Ok(());
        }
        if self.out.capacity() - self.out.len() < needed {
            reserve_cold(&mut self.out, needed)?;
        }
        while self.bits >= 8 {
            let b = (self.buf >> 56) as u8;
            self.out
                .push(if self.lsb_first { b.reverse_bits() } else { b });
            self.buf <<= 8;
            self.bits -= 8;
        }
        if self.bits > 0 {
            let b = (self.buf >> 56) as u8;
            self.out
                .push(if self.lsb_first { b.reverse_bits() } else { b });
            self.buf = 0;
            self.bits = 0;
        }
        Ok(())
    }

    #[inline]
    fn bytes_written(&self) -> usize {
        (self.out.len() - self.start_len) + ((self.bits as usize) + 7) / 8
    }

    #[inline]
    fn into_vec(self) -> Vec<u8> {
        self.out
    }
}

impl BitSink for FastBitWriter {
    type Error = EncodeError;

    #[inline(always)]
    fn write_code(&mut self, bits: Bits) -> Result<(), EncodeError> {
        self.write_bits(u32::from(bits.data), u32::from(bits.len))
    }

    #[inline]
    fn write_v0_ones(&mut self, mut count: usize) -> Result<(), EncodeError> {
        while count >= 32 {
            self.write_bits(u32::MAX, 32)?;
            count -= 32;
        }
        if count > 0 {
            let n = count as u32;
            self.write_bits(u32::MAX >> (32 - n), n)?;
        }
        Ok(())
    }

    #[inline]
    fn write_run(&mut self, color_is_black: bool, mut n: u32) -> Result<(), EncodeError> {
        let table: &[(u16, Bits); 104] = if color_is_black {
            &black::ENTRIES
        } else {
            &white::ENTRIES
        };

        while n >= 2560 {
            self.write_code(table[103].1)?;
            n -= 2560;
        }
        if n >= 64 {
            let m = table[(63 + (n >> 6)) as usize].1;
            let t = table[(n & 63) as usize].1;
            let combined = (u32::from(m.data) << u32::from(t.len)) | u32::from(t.data);
            self.write_bits(combined, u32::from(m.len) + u32::from(t.len))
        } else {
            self.write_code(table[n as usize].1)
        }
    }
}

/// Shared ITU-T T.6 2D row encoder used by both [`Encoder`] and legacy
/// [`crate::encoder::Encoder`].
#[inline]
fn encode_2d_row<W: BitSink, S: TransitionSource>(
    writer: &mut W,
    reference: &[u32],
    mut source: S,
    width: u32,
) -> Result<(), W::Error> {
    let ref_len = reference.len();
    let mut ref_idx = 0usize;
    let mut a0: u32 = 0;
    let mut color_is_black = false;
    let mut start_of_line = true;

    while a0 < width {
        let a1 = source.next_transition().unwrap_or(width);

        loop {
            let b1_idx = find_b1_idx(reference, &mut ref_idx, a0, color_is_black, start_of_line);
            let b1 = if b1_idx < ref_len {
                reference[b1_idx]
            } else {
                width
            };
            let b2 = reference.get(b1_idx + 1).copied();
            start_of_line = false;
            debug!("  a0={a0}, a1={a1}, b1={b1}, b2={b2:?}");

            if let Some(b2_val) = b2 {
                if b2_val < a1 {
                    debug!("  Pass");
                    writer.write_code(PASS_BITS)?;
                    a0 = b2_val;
                    ref_idx = (b1_idx + 2).min(ref_len);
                    continue;
                }
            }

            if S::SUPPORTS_V0_BATCH && a1 == b1 {
                // Fast V(0) batching: while subsequent current and reference
                // transitions match identically, every transition is guaranteed
                // to be V(0) (since reference is strictly increasing, b2 > a1).
                if b1_idx < ref_len {
                    let tail = &reference[b1_idx + 1..];
                    let (matched, matched_last, src_done) = source.match_v0_run(tail);
                    let mut v0_count = 1 + matched;
                    let next_ref = b1_idx + 1 + matched;
                    let last_pos = if matched > 0 { matched_last } else { a1 };
                    if src_done && next_ref == ref_len {
                        // Final run to `width` also matches V(0).
                        v0_count += 1;
                        return writer.write_v0_ones(v0_count);
                    }
                    writer.write_v0_ones(v0_count)?;
                    a0 = last_pos;
                    if (v0_count & 1) != 0 {
                        color_is_black = !color_is_black;
                    }
                    ref_idx = next_ref;
                } else {
                    // Both reached `width` simultaneously.
                    return writer.write_v0_ones(1);
                }
            } else if a1.abs_diff(b1) <= 3 {
                // Positions are u32, and rows may be wider than 32,767
                // pixels, so neither operand fits in i16/i8 on its own:
                // `a1 as i16 - b1 as i16` overflows as soon as the two
                // straddle 32,767. Only the *difference* is known to be
                // small, and that is enough: we are here only when
                // |a1 - b1| <= 3, so the true difference is -3..=3.
                //
                // wrapping_sub subtracts modulo 2^32. Since a1 and b1
                // are congruent to their difference mod 2^32, and 2^8
                // divides 2^32, the wrapped result is also congruent to
                // the true difference mod 2^8 -- i.e. its low 8 bits are
                // exactly the two's-complement form of a value in
                // -3..=3. `as i8` reads off precisely those 8 bits, so
                // the cast returns the true difference with no wider
                // intermediate type involved.
                let delta = a1.wrapping_sub(b1) as i8;
                debug!("  Vertical({delta})");
                writer.write_code(VERTICAL_BITS[(delta + 3) as usize])?;
                a0 = a1;
                color_is_black = !color_is_black;
                ref_idx = if delta < 0 {
                    b1_idx.saturating_sub(1).min(ref_len)
                } else {
                    (b1_idx + 1).min(ref_len)
                };
            } else {
                let a2 = source.next_transition().unwrap_or(width);
                let a0a1 = a1.saturating_sub(a0);
                let a1a2 = a2.saturating_sub(a1);
                debug!(
                    "  Horizontal({}, {}) color={}",
                    a0a1,
                    a1a2,
                    if color_is_black { "Black" } else { "White" }
                );
                writer.write_code(HORIZONTAL_BITS)?;
                writer.write_run(color_is_black, a0a1)?;
                writer.write_run(!color_is_black, a1a2)?;
                a0 = a2;
            }
            break;
        }
    }
    Ok(())
}

/// Bridge used by legacy [`crate::encoder::Encoder`] so it delegates to the
/// shared T.6 row encoder while preserving lazy iterator consumption on
/// fallible `BitWriter` errors.
#[inline]
pub(crate) fn encode_2d_row_legacy<W: BitWriter>(
    writer: &mut W,
    reference: &[u32],
    current: &mut Vec<u32>,
    pels: impl Iterator<Item = Color>,
    width: u32,
) -> Result<(), W::Error> {
    current.clear();
    let mut sink = BitWriterSink(writer);
    let source = LazyPelTransitions {
        pels,
        x: 0,
        width,
        prev: Color::White,
        current,
    };
    encode_2d_row(&mut sink, reference, source, width)
}

#[inline]
fn encode_2d_row_slice(
    writer: &mut FastBitWriter,
    reference: &[u32],
    current: &[u32],
    width: u32,
) -> Result<(), EncodeError> {
    if reference.is_empty() && current.is_empty() {
        return writer.write_bits(1, 1);
    }
    encode_2d_row(
        writer,
        reference,
        SliceTransitions {
            slice: current,
            idx: 0,
        },
        width,
    )
}

/// Extract canonical color-change positions (`< columns`, implicitly starting
/// in white) from an MSB-first 1-bit packed scanline using 64-bit word scans.
fn packed_to_transitions(
    row: &[u8],
    columns: u32,
    black_is_1: bool,
    out: &mut Vec<u32>,
) -> Result<(), EncodeError> {
    out.clear();
    let inv: u64 = if black_is_1 { 0 } else { !0u64 };
    let mut cur_mask: u64 = 0; // 0 = currently White, !0 = currently Black
    let mut x: u32 = 0;

    let full_words = (columns / 64) as usize;
    let chunks = &row[..full_words * 8];
    for chunk in chunks.chunks_exact(8) {
        let word = u64::from_be_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]) ^ inv;
        let mut diff = word ^ cur_mask;
        if diff != 0 {
            loop {
                let bit = diff.leading_zeros();
                push_fallible(out, x + bit)?;
                cur_mask = !cur_mask;
                if bit == 63 {
                    break;
                }
                let rem_mask = !0u64 >> (bit + 1);
                diff = (!diff) & rem_mask;
                if diff == 0 {
                    break;
                }
            }
        }
        x += 64;
    }

    let rem_bits = columns & 63;
    if rem_bits > 0 {
        let rem_bytes = ((rem_bits + 7) >> 3) as usize;
        let tail = &row[full_words * 8..full_words * 8 + rem_bytes];
        let mut buf = [0u8; 8];
        buf[..rem_bytes].copy_from_slice(tail);
        let valid_mask = !0u64 << (64 - rem_bits);
        let word = (u64::from_be_bytes(buf) ^ inv) & valid_mask;
        let mut diff = (word ^ cur_mask) & valid_mask;
        while diff != 0 {
            let bit = diff.leading_zeros();
            push_fallible(out, x + bit)?;
            cur_mask = !cur_mask;
            if bit + 1 >= rem_bits {
                break;
            }
            let rem_mask = (!0u64 >> (bit + 1)) & valid_mask;
            diff = (!diff) & rem_mask;
        }
    }
    Ok(())
}

/// Fast CCITT Group 4 (ITU-T T.6) encoder with container presets for PDF,
/// TIFF, and JBIG2 MMR.
///
/// Accepts 1-bit packed scanlines ([`Self::encode_packed_row`], fastest),
/// canonical transition slices ([`Self::encode_transitions`], zero-unpacking
/// transcode from [`super::Row::transitions`]), or per-pixel
/// [`Color`] iterators ([`Self::encode_pels`]).
///
/// # Example
///
/// ```
/// use fax::unified::{DecodeOptions, Decoder, EncodeOptions, Encoder};
///
/// // Encode two 12-pixel rows in TIFF WhiteIsZero polarity (1 = black).
/// let row0 = [0b1111_0000, 0b1010_0000]; // 12 pixels + 4 ignored pad bits
/// let row1 = [0b1111_0000, 0b1100_0000];
///
/// let mut enc = Encoder::new(EncodeOptions::tiff_group4(12)).unwrap();
/// enc.encode_packed_row(&row0).unwrap();
/// enc.encode_packed_row(&row1).unwrap();
/// let encoded = enc.finish().unwrap();
///
/// let mut dec = Decoder::from_slice(&encoded, DecodeOptions::tiff_group4(12, 2)).unwrap();
/// let mut out = [0u8; 2];
/// dec.next_row().unwrap().unwrap().pack(&mut out);
/// assert_eq!(out, [0b1111_0000, 0b1010_0000]);
/// dec.next_row().unwrap().unwrap().pack(&mut out);
/// assert_eq!(out, [0b1111_0000, 0b1100_0000]);
/// ```
pub struct Encoder {
    options: EncodeOptions,
    writer: FastBitWriter,
    reference: Vec<u32>,
    current: Vec<u32>,
    rows_encoded: u32,
}

impl Encoder {
    /// Create a new Group 4 encoder with the given [`EncodeOptions`].
    ///
    /// Returns [`EncodeError::ZeroWidth`] if `options.columns() == 0`.
    pub fn new(options: EncodeOptions) -> Result<Self, EncodeError> {
        Self::with_buffer(Vec::new(), options)
    }

    /// Create a new Group 4 encoder appending into a caller-supplied buffer.
    ///
    /// Useful for reusing a single `Vec<u8>` allocation across multiple TIFF
    /// strips (`buf.clear()` before each strip) or appending compressed bytes
    /// directly after a container header prefix.
    ///
    /// Any existing prefix in `buffer` is preserved and excluded from
    /// [`Self::bytes_written`]. The prefix must end on a byte boundary of the
    /// compressed stream: encoding starts a fresh byte and [`Self::finish`]
    /// pads the last byte with zeros, so the output cannot be bit-spliced onto
    /// a partial byte.
    ///
    /// Returns [`EncodeError::ZeroWidth`] if `options.columns() == 0`.
    pub fn with_buffer(buffer: Vec<u8>, options: EncodeOptions) -> Result<Self, EncodeError> {
        if options.columns == 0 {
            return Err(EncodeError::ZeroWidth);
        }
        let lsb_first = !options.msb_first;
        Ok(Self {
            options,
            writer: FastBitWriter::new(buffer, lsb_first),
            reference: Vec::new(),
            current: Vec::new(),
            rows_encoded: 0,
        })
    }

    /// Encode one MSB-first 1-bit packed scanline.
    ///
    /// Reads the first [`Self::packed_row_len`] bytes (`ceil(columns / 8)`) of
    /// `row`, interpreting bits according to [`EncodeOptions::black_is_1`] and
    /// ignoring unused trailing bits when `columns` is not a multiple of 8.
    ///
    /// Passing a slice longer than `packed_row_len()` is permitted (e.g. a
    /// strided row slice); passing a shorter slice returns
    /// [`EncodeError::ShortRow`] without mutating encoder state.
    pub fn encode_packed_row(&mut self, row: &[u8]) -> Result<(), EncodeError> {
        let needed = self.options.packed_row_len();
        if row.len() < needed {
            return Err(EncodeError::ShortRow {
                expected: needed as u64,
                actual: row.len(),
            });
        }
        let next_rows = self
            .rows_encoded
            .checked_add(1)
            .ok_or(EncodeError::RowCountOverflow)?;
        self.options.stop.check().map_err(EncodeError::Stopped)?;

        packed_to_transitions(
            row,
            self.options.columns,
            self.options.black_is_1,
            &mut self.current,
        )?;
        self.commit_current_row(next_rows)
    }

    /// Encode one scanline directly from canonical color-change positions.
    ///
    /// `transitions` must be strictly increasing and every element must be
    /// `< columns` (matching [`super::Row::transitions`]), where the
    /// row implicitly starts in white (`&[]` = all white, `&[0]` = all black).
    ///
    /// Returns [`EncodeError::InvalidTransitions`] if `transitions` violates
    /// that invariant, without mutating encoder state.
    pub fn encode_transitions(&mut self, transitions: &[u32]) -> Result<(), EncodeError> {
        let width = self.options.columns;
        let mut prev: Option<u32> = None;
        for &pos in transitions {
            if pos >= width {
                return Err(EncodeError::InvalidTransitions);
            }
            if let Some(p) = prev {
                if pos <= p {
                    return Err(EncodeError::InvalidTransitions);
                }
            }
            prev = Some(pos);
        }
        let next_rows = self
            .rows_encoded
            .checked_add(1)
            .ok_or(EncodeError::RowCountOverflow)?;
        self.options.stop.check().map_err(EncodeError::Stopped)?;

        // Reserve reference storage before writing bits so an allocation
        // failure leaves the committed stream and reference line untouched.
        if self.reference.capacity() < transitions.len() {
            let need = transitions.len() - self.reference.len();
            reserve_cold(&mut self.reference, need)?;
        }

        encode_2d_row_slice(&mut self.writer, &self.reference, transitions, width)?;
        if self.options.rows_are_byte_aligned {
            self.writer.pad_byte()?;
        }
        self.reference.clear();
        self.reference.extend_from_slice(transitions);
        self.rows_encoded = next_rows;
        Ok(())
    }

    /// Encode one scanline from a per-pixel [`Color`] iterator.
    ///
    /// The iterator must yield **exactly** `columns` pixels; yielding fewer or
    /// more returns [`EncodeError::WrongPelCount`] without mutating encoder
    /// state.
    pub fn encode_pels<I>(&mut self, pels: I) -> Result<(), EncodeError>
    where
        I: IntoIterator<Item = Color>,
    {
        let next_rows = self
            .rows_encoded
            .checked_add(1)
            .ok_or(EncodeError::RowCountOverflow)?;
        self.options.stop.check().map_err(EncodeError::Stopped)?;

        let width = self.options.columns;
        self.current.clear();
        let mut prev = Color::White;
        let mut count: u32 = 0;
        let mut iter = pels.into_iter();
        while count < width {
            let c = match iter.next() {
                Some(c) => c,
                None => return Err(EncodeError::WrongPelCount { expected: width }),
            };
            if c != prev {
                push_fallible(&mut self.current, count)?;
                prev = c;
            }
            count += 1;
        }
        if iter.next().is_some() {
            return Err(EncodeError::WrongPelCount { expected: width });
        }

        self.commit_current_row(next_rows)
    }

    #[inline]
    fn commit_current_row(&mut self, next_rows: u32) -> Result<(), EncodeError> {
        encode_2d_row_slice(
            &mut self.writer,
            &self.reference,
            &self.current,
            self.options.columns,
        )?;
        if self.options.rows_are_byte_aligned {
            self.writer.pad_byte()?;
        }
        mem::swap(&mut self.reference, &mut self.current);
        self.rows_encoded = next_rows;
        Ok(())
    }

    /// Finalize the stream, writing the optional 24-bit EOFB marker (if
    /// [`EncodeOptions::end_of_block`] is `true`) and zero-padding the final
    /// partial byte.
    ///
    /// If you passed a reusable buffer via [`Self::with_buffer`] and need to
    /// reclaim it when a [`StopCheck`] or allocation error fires during
    /// finalization, use [`Self::try_finish`].
    pub fn finish(self) -> Result<Vec<u8>, EncodeError> {
        self.try_finish().map_err(|(_, err)| err)
    }

    /// Like [`Self::finish`], but returns `(buffer, err)` on failure so a
    /// caller who supplied a reusable `Vec<u8>` via [`Self::with_buffer`]
    /// always reclaims its allocation (see [`Self::into_buffer`] regarding
    /// buffered bits).
    pub fn try_finish(mut self) -> Result<Vec<u8>, (Vec<u8>, EncodeError)> {
        if let Err(reason) = self.options.stop.check() {
            return Err((self.writer.into_vec(), EncodeError::Stopped(reason)));
        }
        if self.options.end_of_block {
            if let Err(err) = self
                .writer
                .write_code(EDFB_HALF)
                .and_then(|()| self.writer.write_code(EDFB_HALF))
            {
                return Err((self.writer.into_vec(), err));
            }
        }
        if let Err(err) = self.writer.pad_byte() {
            return Err((self.writer.into_vec(), err));
        }
        Ok(self.writer.into_vec())
    }

    /// Drop encoder state and return the underlying output buffer without
    /// flushing buffered bits or writing EOFB/padding.
    ///
    /// Because the internal bit-buffer flushes in 32-bit chunks, up to 31
    /// recently encoded bits (up to 3 complete bytes plus partial bits) remain
    /// buffered and are **not** included in the returned `Vec<u8>`. Use
    /// [`Self::finish`] or [`Self::try_finish`] to obtain a complete stream;
    /// use `into_buffer` only to reclaim a reused allocation after
    /// cancellation or error.
    #[inline]
    pub fn into_buffer(self) -> Vec<u8> {
        self.writer.into_vec()
    }

    /// Number of scanlines encoded so far.
    #[inline]
    pub fn rows_encoded(&self) -> u32 {
        self.rows_encoded
    }

    /// Number of bytes required for one 1-bit packed scanline (`ceil(columns / 8)`).
    #[inline]
    pub fn packed_row_len(&self) -> usize {
        self.options.packed_row_len()
    }

    /// Number of compressed bytes produced by this encoder so far (including
    /// any partially filled trailing byte, and excluding any pre-existing
    /// caller prefix in a [`Self::with_buffer`] buffer).
    #[inline]
    pub fn bytes_written(&self) -> usize {
        self.writer.bytes_written()
    }

    /// Borrow the active [`EncodeOptions`].
    #[inline]
    pub fn options(&self) -> &EncodeOptions {
        &self.options
    }
}

/// One-shot Group 4 encode of a tightly packed 1-bit image (`rows` scanlines,
/// each `ceil(columns / 8)` bytes, MSB-first).
///
/// Reads `rows * options.packed_row_len()` bytes from the start of `data`.
/// Returns [`EncodeError::ShortRow`] if `data` is shorter than that.
pub fn encode_packed(
    data: &[u8],
    rows: u32,
    options: EncodeOptions,
) -> Result<Vec<u8>, EncodeError> {
    if options.columns == 0 {
        return Err(EncodeError::ZeroWidth);
    }
    let row_len = options.packed_row_len();
    // `u32::MAX * ceil(u32::MAX / 8) < 2^61`, so `u64` never overflows.
    let needed_u64 = u64::from(rows) * (row_len as u64);
    if (data.len() as u64) < needed_u64 {
        return Err(EncodeError::ShortRow {
            expected: needed_u64,
            actual: data.len(),
        });
    }
    let needed = needed_u64 as usize;

    let mut enc = Encoder::new(options)?;
    for row in data[..needed].chunks_exact(row_len) {
        enc.encode_packed_row(row)?;
    }
    enc.finish()
}
