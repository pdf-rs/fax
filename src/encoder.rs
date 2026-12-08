//! Legacy Group 4 encoder over [`BitWriter`].
//!
//! Prefer [`crate::unified::Encoder`] and [`crate::unified::encode_packed`] for
//! new code. This wrapper delegates its T.6 row encoding to the shared unified
//! encoder core under the hood so existing callers remain backwards-compatible.

use alloc::vec;
use alloc::vec::Vec;
use core::mem;

use crate::maps::EDFB_HALF;
use crate::unified::encode::encode_2d_row_legacy;
use crate::{BitWriter, Color};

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
        pels: impl Iterator<Item = Color>,
        width: u32,
    ) -> Result<(), W::Error> {
        encode_2d_row_legacy(
            &mut self.writer,
            &self.reference,
            &mut self.current,
            pels,
            width,
        )?;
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
    use crate::maps::{black, white};
    use crate::unified::encode::{HORIZONTAL_BITS, PASS_BITS, VERTICAL_BITS};
    use crate::unified::{DecodeOptions, Decoder};
    use crate::{Bits, VecWriter};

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
