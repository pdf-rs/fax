//! CCITT Group 4 (ITU-T T.6) bi-level image encoders.
//!
//! # Start here
//!
//! For new code, prefer [`Group4Encoder`] (or one-shot [`encode_packed`]) with
//! [`EncodeOptions`]:
//! - Presets for PDF ([`EncodeOptions::pdf`]), TIFF
//!   ([`EncodeOptions::tiff_group4`]), and JBIG2 MMR
//!   ([`EncodeOptions::jbig2_mmr`]).
//! - Direct 1-bit packed input ([`Group4Encoder::encode_packed_row`], 64-bit
//!   word scanning), zero-unpacking transition input
//!   ([`Group4Encoder::encode_transitions`]), and per-pixel fallback
//!   ([`Group4Encoder::encode_pels`]).
//! - Full container controls: `black_is_1`, `end_of_block`,
//!   `rows_are_byte_aligned`, `msb_first` (`FillOrder`), and cooperative
//!   cancellation via [`StopCheck`](crate::unified::StopCheck).
//!
//! The legacy [`Encoder`] over [`BitWriter`] remains available for backwards
//! compatibility.

mod group4;

pub use group4::{encode_packed, EncodeError, EncodeOptions, Group4Encoder};

use alloc::vec;
use alloc::vec::Vec;
use core::mem;

use crate::{
    maps::{black, white, EDFB_HALF},
    BitWriter, Bits, Color,
};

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

#[inline]
pub(crate) fn find_b1_idx(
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

#[inline]
fn encode_run<W: BitWriter>(
    writer: &mut W,
    color_is_black: bool,
    mut n: u32,
) -> Result<(), W::Error> {
    let table: &[(u16, Bits); 104] = if color_is_black {
        &black::ENTRIES
    } else {
        &white::ENTRIES
    };

    while n >= 2560 {
        writer.write(table[103].1)?;
        n -= 2560;
    }
    if n >= 64 {
        let idx = (63 + (n >> 6)) as usize;
        writer.write(table[idx].1)?;
        n &= 63;
    }

    writer.write(table[n as usize].1)
}

#[inline]
fn next_transition(
    pels: &mut impl Iterator<Item = Color>,
    x: &mut u32,
    prev: &mut Color,
    width: u32,
) -> Option<u32> {
    while *x < width {
        let c = pels.next()?;
        let pos = *x;
        *x += 1;
        if c != *prev {
            debug!("  {pos} {c:?}");
            *prev = c;
            return Some(pos);
        }
    }
    None
}

pub struct Encoder<W> {
    writer: W,
    reference: Vec<u32>,
    current: Vec<u32>,
}

impl<W: BitWriter> Encoder<W> {
    pub fn new(writer: W) -> Self {
        Encoder {
            writer,
            reference: vec![],
            current: vec![],
        }
    }

    pub fn encode_line(
        &mut self,
        mut pels: impl Iterator<Item = Color>,
        width: u32,
    ) -> Result<(), W::Error> {
        self.current.clear();
        let ref_len = self.reference.len();
        let mut ref_idx = 0usize;
        let mut a0: u32 = 0;
        let mut color_is_black = false;
        let mut start_of_line = true;
        let mut pel_x: u32 = 0;
        let mut pel_prev = Color::White;

        while a0 < width {
            let a1 = match next_transition(&mut pels, &mut pel_x, &mut pel_prev, width) {
                Some(a1) => {
                    self.current.push(a1);
                    a1
                }
                None => width,
            };

            loop {
                let b1_idx = find_b1_idx(
                    &self.reference,
                    &mut ref_idx,
                    a0,
                    color_is_black,
                    start_of_line,
                );
                let b1 = if b1_idx < ref_len {
                    self.reference[b1_idx]
                } else {
                    width
                };
                let b2 = self.reference.get(b1_idx + 1).copied();
                start_of_line = false;
                debug!("  a0={a0}, a1={a1}, b1={b1}, b2={b2:?}");

                if let Some(b2_val) = b2 {
                    if b2_val < a1 {
                        debug!("  Pass");
                        self.writer.write(PASS_BITS)?;
                        a0 = b2_val;
                        ref_idx = (b1_idx + 2).min(ref_len);
                        continue;
                    }
                }

                if a1.abs_diff(b1) <= 3 {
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
                    self.writer.write(VERTICAL_BITS[(delta + 3) as usize])?;
                    a0 = a1;
                    color_is_black = !color_is_black;
                    ref_idx = if delta < 0 {
                        b1_idx.saturating_sub(1).min(ref_len)
                    } else {
                        (b1_idx + 1).min(ref_len)
                    };
                } else {
                    let a2 = match next_transition(&mut pels, &mut pel_x, &mut pel_prev, width) {
                        Some(a2) => {
                            self.current.push(a2);
                            a2
                        }
                        None => width,
                    };
                    let a0a1 = a1.saturating_sub(a0);
                    let a1a2 = a2.saturating_sub(a1);
                    debug!(
                        "  Horizontal({}, {}) color={}",
                        a0a1,
                        a1a2,
                        if color_is_black { "Black" } else { "White" }
                    );
                    self.writer.write(HORIZONTAL_BITS)?;
                    encode_run(&mut self.writer, color_is_black, a0a1)?;
                    encode_run(&mut self.writer, !color_is_black, a1a2)?;
                    a0 = a2;
                }
                break;
            }
        }

        mem::swap(&mut self.reference, &mut self.current);
        debug!("next line");
        Ok(())
    }

    pub fn finish(mut self) -> Result<W, W::Error> {
        self.writer.write(EDFB_HALF)?;
        self.writer.write(EDFB_HALF)?;
        Ok(self.writer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maps::mode::{self, Mode};
    use crate::unified::{DecodeOptions, Decoder};
    use crate::VecWriter;

    #[test]
    fn encoder_lut_tables_match_maps() {
        assert_eq!(PASS_BITS, mode::encode(Mode::Pass).unwrap());
        assert_eq!(HORIZONTAL_BITS, mode::encode(Mode::Horizontal).unwrap());
        for delta in -3i8..=3 {
            assert_eq!(
                VERTICAL_BITS[(delta + 3) as usize],
                mode::encode(Mode::Vertical(delta)).unwrap()
            );
        }
        for table in [&white::ENTRIES, &black::ENTRIES] {
            for n in 0u16..64 {
                assert_eq!(table[n as usize].0, n);
            }
            for step in 1u16..=40 {
                assert_eq!(table[(63 + step) as usize].0, step * 64);
            }
        }
    }

    #[test]
    fn encode_line_clamps_overlong_iterator() {
        // An un-truncated iterator (e.g. `slice_bits` on a non-multiple-of-8
        // width with trailing 1-bits) must not emit transitions >= width or
        // corrupt subsequent reference lines.
        let width = 5u32;
        let row0 = [
            Color::White,
            Color::Black,
            Color::Black,
            Color::White,
            Color::White,
            // Extra elements beyond width that would corrupt reference if not clamped:
            Color::Black,
            Color::White,
            Color::Black,
        ];
        let row1 = [
            Color::Black,
            Color::Black,
            Color::White,
            Color::Black,
            Color::White,
            Color::Black,
            Color::Black,
            Color::Black,
        ];

        let mut enc = Encoder::new(VecWriter::new());
        enc.encode_line(row0.iter().copied(), width).unwrap();
        enc.encode_line(row1.iter().copied(), width).unwrap();
        let encoded = enc.finish().unwrap().finish();

        let mut dec = Decoder::from_slice(&encoded, DecodeOptions::pdf(-1, width)).unwrap();
        let mut decoded = Vec::new();
        while let Some(row) = dec.next_row().unwrap() {
            decoded.push(row.pels().collect::<Vec<_>>());
        }
        assert_eq!(decoded, vec![row0[..5].to_vec(), row1[..5].to_vec()]);
    }

    #[test]
    fn encode_line_short_iterator_pads_with_last_color_semantics() {
        // Legacy behavior: an iterator shorter than `width` ends with a final
        // run extending to `width` in the last observed color.
        let width = 8u32;
        let short_black_tail = [Color::White, Color::Black];
        let mut enc = Encoder::new(VecWriter::new());
        enc.encode_line(short_black_tail.iter().copied(), width)
            .unwrap();
        let encoded = enc.finish().unwrap().finish();

        let mut dec = Decoder::from_slice(&encoded, DecodeOptions::pdf(-1, width)).unwrap();
        let row = dec.next_row().unwrap().unwrap();
        assert_eq!(row.transitions(), &[1]);
        assert!(dec.next_row().unwrap().is_none());
    }

    #[test]
    fn encode_line_width_zero_is_noop() {
        let mut enc = Encoder::new(VecWriter::new());
        enc.encode_line([Color::Black, Color::White].iter().copied(), 0)
            .unwrap();
        let encoded = enc.finish().unwrap().finish();
        // Only EOFB (24 bits = 3 bytes).
        assert_eq!(encoded, [0x00, 0x10, 0x01]);
    }

    #[test]
    fn encode_wide_lines_over_65535_roundtrip() {
        let width = 70_000u32;
        let mut enc = Encoder::new(VecWriter::new());
        // Row 0: white 0..32766, black 32766..32770, white 32770..69998, black 69998..70000
        let r0 = (0..width).map(|x| {
            if (32_766..32_770).contains(&x) || x >= 69_998 {
                Color::Black
            } else {
                Color::White
            }
        });
        // Row 1: shifted across 32,767 and near end (exercises V(-3..=+3) & Pass & Horizontal)
        let r1 = (0..width).map(|x| {
            if (32_768..32_773).contains(&x) || x >= 69_995 {
                Color::Black
            } else {
                Color::White
            }
        });
        enc.encode_line(r0, width).unwrap();
        enc.encode_line(r1, width).unwrap();
        let encoded = enc.finish().unwrap().finish();

        let mut dec = Decoder::from_slice(&encoded, DecodeOptions::pdf(-1, width)).unwrap();
        let got0 = dec.next_row().unwrap().unwrap().transitions().to_vec();
        let got1 = dec.next_row().unwrap().unwrap().transitions().to_vec();
        assert!(dec.next_row().unwrap().is_none());
        assert_eq!(got0, vec![32_766, 32_770, 69_998]);
        assert_eq!(got1, vec![32_768, 32_773, 69_995]);
    }

    #[test]
    fn vec_writer_zero_len_and_multiple_pads() {
        let mut w = VecWriter::new();
        w.write(Bits { data: 0, len: 0 }).unwrap();
        w.write(Bits {
            data: 0b101,
            len: 3,
        })
        .unwrap();
        w.pad();
        w.write(Bits { data: 0b11, len: 2 }).unwrap();
        assert_eq!(w.finish(), vec![0b1010_0000, 0b1100_0000]);
    }

    #[test]
    fn vec_writer_masks_high_bits_and_handles_wide_lengths() {
        // High bits above `bits.len` must never corrupt previously written bytes.
        let mut w = VecWriter::new();
        w.write(Bits { data: 0, len: 8 }).unwrap();
        w.write(Bits { data: 0xff, len: 1 }).unwrap();
        assert_eq!(w.finish(), vec![0x00, 0x80]);

        // Full 16-bit write and zero-extended lengths > 16 must not overflow shifts.
        let mut w2 = VecWriter::new();
        w2.write(Bits {
            data: 0xabcd,
            len: 16,
        })
        .unwrap();
        w2.write(Bits {
            data: 0x0001,
            len: 17,
        })
        .unwrap();
        w2.write(Bits {
            data: 0x0003,
            len: 47,
        })
        .unwrap();
        assert_eq!(
            w2.finish(),
            vec![0xab, 0xcd, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x03]
        );
    }

    #[test]
    fn encode_line_failing_writer_consumes_lazily() {
        struct FailFirst;
        impl BitWriter for FailFirst {
            type Error = ();
            fn write(&mut self, _bits: Bits) -> Result<(), ()> {
                Err(())
            }
        }

        let row: Vec<Color> = (0..16)
            .map(|i| {
                if i % 2 == 0 {
                    Color::Black
                } else {
                    Color::White
                }
            })
            .collect();
        let mut iter = row.into_iter();
        let mut enc = Encoder::new(FailFirst);
        assert_eq!(enc.encode_line(&mut iter, 16), Err(()));
        // Only pulled a1=0 (1st pel) and a2=1 (2nd pel) before Horizontal write failed.
        assert_eq!(iter.len(), 14);
    }
}
