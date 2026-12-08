//! Pure-Rust CCITT Group 3 and Group 4 bi-level (1-bit black-and-white) image
//! decoder and Group 4 encoder.
//!
//! Designed for PDF (`CCITTFaxDecode`, ISO 32000-1/2 §7.4.6), TIFF (Compression
//! 2, 3, and 4), and raw ITU-T T.4 / T.6 fax streams with zero required runtime
//! dependencies and `#![deny(unsafe_code)]`.
//!
//! # Start here
//!
//! For decoding, use [`unified`]:
//! - [`unified::Decoder::from_slice`] / [`unified::decode_slice`] for an
//!   in-memory `&[u8]` buffer (fastest, 64-bit bulk refills).
//! - [`unified::Decoder::new`] / [`unified::decode`] for streaming byte
//!   iterators (such as `std::io::Read::bytes()`).
//!
//! For Group 4 encoding, use [`encoder::Group4Encoder`] / [`encoder::encode_packed`]
//! (fastest, 64-bit word scanning and PDF/TIFF/JBIG2 presets), or legacy
//! [`encoder::Encoder`] with [`VecWriter`] (or any [`BitWriter`]). Legacy
//! decoders live in [`decoder`]; low-level bit I/O and raw Huffman tables live
//! at the crate root and in [`maps`].
//!
//! # Row representation
//!
//! [`unified`] decoders yield each scanline as canonical **color-change
//! positions** (`&[u32]`), strictly increasing and `< width`, implicitly
//! starting in white:
//! - `&[]` is an all-white row.
//! - `&[0]` is an all-black row (switches to black immediately at pixel `0`).
//! - `&[2, 5]` on an 8-pixel row means pixels `0..2` are white, `2..5` are
//!   black, and `5..8` are white.
//!
//! Pack rows to 1-bit MSB-first bytes with [`unified::Row::pack`] (or
//! [`unified::pack_row`]), or iterate per-pixel [`Color`] values with
//! [`unified::Row::pels`] (or [`unified::pels`]).
//!
//! # Example
//!
//! Encode two 8-pixel scanlines with Group 4 and decode them back through
//! [`unified::Decoder::from_slice`]:
//!
//! ```
//! use fax::encoder::Encoder;
//! use fax::unified::{Color, DecodeOptions, Decoder};
//! use fax::VecWriter;
//!
//! let rows = [
//!     vec![Color::White, Color::White, Color::Black, Color::Black,
//!          Color::White, Color::White, Color::White, Color::White],
//!     vec![Color::Black; 8],
//! ];
//!
//! let mut enc = Encoder::new(VecWriter::new());
//! for row in &rows {
//!     enc.encode_line(row.iter().copied(), 8).unwrap();
//! }
//! // First `finish()` writes the Group 4 EOFB marker; second returns the `Vec<u8>`.
//! let encoded = enc.finish().unwrap().finish();
//!
//! // Decode as PDF Group 4 (`k = -1`).
//! let mut dec = Decoder::from_slice(&encoded, DecodeOptions::pdf(-1, 8)).unwrap();
//! let mut decoded = Vec::new();
//! let mut packed = [0u8; 1];
//! while let Some(row) = dec.next_row().unwrap() {
//!     decoded.push(row.pels().collect::<Vec<_>>());
//!     row.pack(&mut packed);
//! }
//! assert_eq!(decoded, rows);
//! assert_eq!(packed, [0x00]); // all-black row under PDF BlackIs1=false (0 = black)
//! ```

#![cfg_attr(not(feature = "std"), no_std)]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;
use core::convert::Infallible;
use core::fmt;
use core::ops::Not;

#[cfg(feature = "debug")]
macro_rules! debug {
    ($($arg:expr),*) => (
        std::println!($($arg),*)
    )
}
#[cfg(not(feature = "debug"))]
macro_rules! debug {
    ($($arg:expr),*) => {
        ()
    };
}

/// Low-level ITU-T T.4 / T.6 Huffman code tables.
pub mod maps;

/// Legacy Group 3 and Group 4 decoders plus pixel iteration helpers.
///
/// Prefer [`unified`] for new code.
pub mod decoder;

pub mod unified;

pub mod encoder;

/// Minimal single-strip TIFF header writer helper.
pub mod tiff;

/// Low-level trait used to read data bitwise.
///
/// See [`ByteReader`] for the built-in implementation over byte iterators.
pub trait BitReader {
    type Error;

    /// Look at the next (up to 16) bits of data.
    ///
    /// Data is returned in the lower bits of the `u16`.
    fn peek(&self, bits: u8) -> Option<u16>;

    /// Consume the given amount of bits from the input.
    fn consume(&mut self, bits: u8) -> Result<(), Self::Error>;

    /// Check whether the next bits match the given pattern **without advancing**
    /// the reader.
    ///
    /// Returns `Err(None)` if fewer than `bits.len` bits are available, or
    /// `Err(Some(found))` if the available bits differ from `bits`.
    fn expect(&mut self, bits: Bits) -> Result<(), Option<Bits>> {
        match self.peek(bits.len) {
            None => Err(None),
            Some(val) if val == bits.data => Ok(()),
            Some(val) => Err(Some(Bits {
                data: val,
                len: bits.len,
            })),
        }
    }

    fn bits_to_byte_boundary(&self) -> u8;
}

/// Trait to write data bitwise
///
/// The `VecWriter` struct is provided for convenience.
pub trait BitWriter {
    type Error;
    fn write(&mut self, bits: Bits) -> Result<(), Self::Error>;
}
pub struct VecWriter {
    data: Vec<u8>,
    partial: u64,
    len: u8,
}
impl BitWriter for VecWriter {
    type Error = Infallible;
    #[inline]
    fn write(&mut self, bits: Bits) -> Result<(), Self::Error> {
        let mut len = u32::from(bits.len);
        if len == 0 {
            return Ok(());
        }
        let data = if len <= 16 {
            u64::from(bits.data) & (u64::from(u16::MAX) >> (16 - len))
        } else {
            while len > 32 {
                let chunk = (len - 32).min(32);
                self.len += chunk as u8;
                if self.len >= 32 {
                    self.data
                        .extend_from_slice(&((self.partial >> 32) as u32).to_be_bytes());
                    self.partial <<= 32;
                    self.len -= 32;
                }
                len -= chunk;
            }
            u64::from(bits.data)
        };
        self.partial |= data << (64 - u32::from(self.len) - len);
        self.len += len as u8;
        if self.len >= 32 {
            self.data
                .extend_from_slice(&((self.partial >> 32) as u32).to_be_bytes());
            self.partial <<= 32;
            self.len -= 32;
        }
        Ok(())
    }
}
impl VecWriter {
    pub fn new() -> Self {
        VecWriter {
            data: Vec::new(),
            partial: 0,
            len: 0,
        }
    }
    /// Create a writer pre-allocated for at least `n` **bits** (not bytes).
    pub fn with_capacity(n: usize) -> Self {
        VecWriter {
            data: Vec::with_capacity((n + 7) / 8),
            partial: 0,
            len: 0,
        }
    }

    /// Pad the output with `0` bits until it is at a byte boundary.
    pub fn pad(&mut self) {
        while self.len >= 8 {
            self.data.push((self.partial >> 56) as u8);
            self.partial <<= 8;
            self.len -= 8;
        }
        if self.len > 0 {
            self.data.push((self.partial >> 56) as u8);
            self.partial = 0;
            self.len = 0;
        }
    }

    /// pad and return the accumulated bytes
    pub fn finish(mut self) -> Vec<u8> {
        self.pad();
        self.data
    }
}

impl Default for VecWriter {
    fn default() -> Self {
        Self::new()
    }
}

pub struct ByteReader<R> {
    read: R,
    partial: u32,
    valid: u8,
}
impl<E, R: Iterator<Item = Result<u8, E>>> ByteReader<R> {
    /// Construct a new `ByteReader` from a fallible byte iterator and prefill
    /// the internal 16-bit lookahead buffer.
    pub fn new(read: R) -> Result<Self, E> {
        let mut bits = ByteReader {
            read,
            partial: 0,
            valid: 0,
        };
        bits.fill()?;
        Ok(bits)
    }
    fn fill(&mut self) -> Result<(), E> {
        while self.valid < 16 {
            match self.read.next() {
                Some(Ok(byte)) => {
                    self.partial = self.partial << 8 | byte as u32;
                    self.valid += 8;
                }
                Some(Err(e)) => return Err(e),
                None => break,
            }
        }
        Ok(())
    }
    /// Print the remaining data (drains the underlying iterator and stops on
    /// the first error without returning it).
    ///
    /// Note: For debug purposes only, not part of the public API.
    #[doc(hidden)]
    #[cfg(feature = "std")]
    pub fn print_remaining(&mut self) {
        std::println!(
            "partial: {:0w$b}, valid: {}",
            self.partial & ((1 << self.valid) - 1),
            self.valid,
            w = self.valid as usize
        );
        while let Some(Ok(b)) = self.read.next() {
            std::print!("{:08b} ", b);
        }
        std::println!();
    }
    #[doc(hidden)]
    #[cfg(feature = "std")]
    pub fn print_peek(&self) {
        std::println!(
            "partial: {:0w$b}, valid: {}",
            self.partial & ((1 << self.valid) - 1),
            self.valid,
            w = self.valid as usize
        );
    }
}

pub fn slice_reader(slice: &[u8]) -> ByteReader<impl Iterator<Item = Result<u8, Infallible>> + '_> {
    ByteReader::new(slice.iter().cloned().map(Ok)).unwrap()
}
pub fn slice_bits(slice: &[u8]) -> impl Iterator<Item = bool> + '_ {
    slice
        .iter()
        .flat_map(|&b| [7, 6, 5, 4, 3, 2, 1, 0].map(|i| (b >> i) & 1 != 0))
}

impl<E, R: Iterator<Item = Result<u8, E>>> BitReader for ByteReader<R> {
    type Error = E;

    fn peek(&self, bits: u8) -> Option<u16> {
        if bits > 16 {
            return None;
        }
        if self.valid >= bits {
            let shift = self.valid - bits;
            let mask = if bits >= 16 {
                u16::MAX
            } else {
                (1u16 << bits) - 1
            };
            let out = (self.partial >> shift) as u16 & mask;
            Some(out)
        } else {
            None
        }
    }
    fn consume(&mut self, bits: u8) -> Result<(), E> {
        self.valid = self.valid.saturating_sub(bits);
        self.fill()
    }
    fn bits_to_byte_boundary(&self) -> u8 {
        self.valid & 7
    }
}

#[test]
fn test_bits() {
    let mut bits = slice_reader(&[0b0000_1101, 0b1010_0000]);
    assert_eq!(maps::black::decode(&mut bits), Some(42));
}

#[test]
fn test_peek_over_16_returns_none() {
    let bits = slice_reader(&[0xFF, 0xFF, 0xFF]);
    // peek(17) should return None, not panic
    assert_eq!(bits.peek(17), None);
    assert_eq!(bits.peek(255), None);
    // peek(16) should still work
    assert!(bits.peek(16).is_some());
}

#[test]
fn test_consume_more_than_valid_saturates() {
    let mut bits = slice_reader(&[0xAB]);
    // consume more bits than available — should not panic
    let _ = bits.consume(200);
    // after saturating to 0, peek should return None for any nonzero request
    assert_eq!(bits.peek(1), None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// Build a Group 3 bitstream from a sequence of bits.
    fn bits_to_bytes(bits: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut byte = 0u8;
        let mut count = 0;
        for &b in bits {
            byte = (byte << 1) | (b & 1);
            count += 1;
            if count == 8 {
                bytes.push(byte);
                byte = 0;
                count = 0;
            }
        }
        if count > 0 {
            byte <<= 8 - count;
            bytes.push(byte);
        }
        bytes
    }

    #[test]
    fn test_group3_all_white_line() {
        // Build a minimal Group 3 stream:
        // - Initial EOL (000000000001)
        // - Line 1: white(8) = 10011, EOL
        // - RTC: 5 more EOLs
        let mut stream_bits = Vec::new();

        // Initial EOL
        let eol: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
        stream_bits.extend_from_slice(eol);

        // Line 1: white run of 8 pixels = 10011
        stream_bits.extend_from_slice(&[1, 0, 0, 1, 1]);
        // EOL after line 1
        stream_bits.extend_from_slice(eol);

        // RTC: 5 more EOLs
        for _ in 0..5 {
            stream_bits.extend_from_slice(eol);
        }

        let data = bits_to_bytes(&stream_bits);
        let mut lines = Vec::new();
        decoder::decode_g3(data.into_iter(), |transitions| {
            lines.push(transitions.to_vec());
        });

        assert_eq!(lines.len(), 1, "expected 1 line, got {}", lines.len());
        // All-white line: single transition at position 8 (white→black at the end)
        // Actually, the run-length is 8 white pixels. The transitions list shows
        // color change positions. For an all-white line, there are no transitions
        // (white runs the full width). But the decoder adds a0 += p after each code,
        // and pushes a0. For white(8), a0 = 8, pushed once. That's one transition.
        assert_eq!(lines[0], vec![8]);
    }

    #[test]
    fn test_group3_mixed_line() {
        // Width 16: 4 white, 4 black, 8 white
        // white(4) = 1011, black(4) = 011, white(8) = 10011
        let mut stream_bits = Vec::new();

        let eol: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];

        // Initial EOL
        stream_bits.extend_from_slice(eol);

        // Line: white(4)=1011, black(4)=011, white(8)=10011
        stream_bits.extend_from_slice(&[1, 0, 1, 1]); // white 4
        stream_bits.extend_from_slice(&[0, 1, 1]); // black 4
        stream_bits.extend_from_slice(&[1, 0, 0, 1, 1]); // white 8
        stream_bits.extend_from_slice(eol);

        // RTC
        for _ in 0..5 {
            stream_bits.extend_from_slice(eol);
        }

        let data = bits_to_bytes(&stream_bits);
        let mut lines = Vec::new();
        decoder::decode_g3(data.into_iter(), |transitions| {
            lines.push(transitions.to_vec());
        });

        assert_eq!(lines.len(), 1);
        // Transitions: white(4) -> position 4, black(4) -> position 8, white(8) -> position 16
        assert_eq!(lines[0], vec![4, 8, 16]);
    }

    #[test]
    fn test_group3_with_fill_bits() {
        // T.4 allows 0-7 fill bits (zeros) before each EOL for byte
        // alignment. Test all fill counts to verify is_eol_ahead detects
        // fill+EOL without the prefix tree consuming fill bits.
        let eol: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];

        for fill_count in 0u8..=7 {
            // Initial EOL with fill
            let mut stream_bits = alloc::vec![0u8; usize::from(fill_count)];
            stream_bits.extend_from_slice(eol);

            // Line: white(4) = 1011
            stream_bits.extend_from_slice(&[1, 0, 1, 1]);

            // EOL with fill
            stream_bits.resize(stream_bits.len() + usize::from(fill_count), 0);
            stream_bits.extend_from_slice(eol);

            // RTC: 5 more EOLs with fill
            for _ in 0..5 {
                stream_bits.resize(stream_bits.len() + usize::from(fill_count), 0);
                stream_bits.extend_from_slice(eol);
            }

            let data = bits_to_bytes(&stream_bits);
            let mut lines = Vec::new();
            decoder::decode_g3(data.into_iter(), |transitions| {
                lines.push(transitions.to_vec());
            });

            assert_eq!(
                lines.len(),
                1,
                "fill={fill_count}: expected 1 line, got {}",
                lines.len()
            );
            assert_eq!(
                lines[0],
                vec![4],
                "fill={fill_count}: expected [4], got {:?}",
                lines[0]
            );
        }
    }

    #[test]
    fn test_group3_multiple_lines() {
        let mut stream_bits = Vec::new();
        let eol: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];

        // Initial EOL
        stream_bits.extend_from_slice(eol);

        // Line 1: white(4)=1011
        stream_bits.extend_from_slice(&[1, 0, 1, 1]);
        stream_bits.extend_from_slice(eol);

        // Line 2: white(8)=10011
        stream_bits.extend_from_slice(&[1, 0, 0, 1, 1]);
        stream_bits.extend_from_slice(eol);

        // Line 3: white(2)=0111, black(3)=10
        stream_bits.extend_from_slice(&[0, 1, 1, 1]); // white 2
        stream_bits.extend_from_slice(&[1, 0]); // black 3
        stream_bits.extend_from_slice(eol);

        // RTC
        for _ in 0..5 {
            stream_bits.extend_from_slice(eol);
        }

        let data = bits_to_bytes(&stream_bits);
        let mut lines = Vec::new();
        decoder::decode_g3(data.into_iter(), |transitions| {
            lines.push(transitions.to_vec());
        });

        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], vec![4]);
        assert_eq!(lines[1], vec![8]);
        assert_eq!(lines[2], vec![2, 5]); // white 2, then black 3 = positions 2, 5
    }
}

/// Enum used to signal black/white.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Color {
    Black,
    White,
}
impl Not for Color {
    type Output = Self;
    fn not(self) -> Self {
        match self {
            Color::Black => Color::White,
            Color::White => Color::Black,
        }
    }
}

struct Transitions<'a> {
    edges: &'a [u32],
    pos: usize,
}
impl<'a> Transitions<'a> {
    fn new(edges: &'a [u32]) -> Self {
        Transitions { edges, pos: 0 }
    }
    fn seek_back(&mut self, start: u32) {
        self.pos = self.pos.min(self.edges.len().saturating_sub(1));
        while self.pos > 0 {
            if start < self.edges[self.pos - 1] {
                self.pos -= 1;
            } else {
                break;
            }
        }
    }
    fn next_color(&mut self, start: u32, color: Color, start_of_row: bool) -> Option<u32> {
        if start_of_row {
            if color == Color::Black {
                self.pos = 1;
                return self.edges.first().cloned();
            } else {
                self.pos = 2;
                return self.edges.get(1).cloned();
            }
        }
        while self.pos < self.edges.len() {
            if self.edges[self.pos] <= start {
                self.pos += 1;
                continue;
            }

            if (self.pos % 2 == 0) != (color == Color::Black) {
                self.pos += 1;
            }

            break;
        }
        if self.pos < self.edges.len() {
            let val = self.edges[self.pos];
            self.pos += 1;
            Some(val)
        } else {
            None
        }
    }
    fn next(&mut self) -> Option<u32> {
        if self.pos < self.edges.len() {
            let val = self.edges[self.pos];
            self.pos += 1;
            Some(val)
        } else {
            None
        }
    }
}

/// Up to 16 right-aligned bits (`len` in `0..=16`; values `> 16` are
/// zero-extended on the high side by [`VecWriter`]).
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Bits {
    pub data: u16,
    pub len: u8,
}

impl fmt::Debug for Bits {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "d={:0b} w={}", self.data, self.len)
    }
}
impl fmt::Display for Bits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:0w$b}",
            self.data & ((1 << self.len) - 1),
            w = self.len as usize
        )
    }
}
