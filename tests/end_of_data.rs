//! Codes in the last bits of the input must decode: the code tables peek up to 16 bits, and
//! data that ends without EOFB (as TIFF strips may) leaves fewer than that after the last code.

use fax::{
    decoder,
    encoder::Encoder,
    maps::{black, white, EDFB_HALF},
    slice_reader, BitReader, BitWriter, Bits, Color,
};

/// Records written bits so the end-of-block marker can be removed.
#[derive(Default)]
struct Recorder(Vec<bool>);

impl BitWriter for Recorder {
    type Error = std::convert::Infallible;
    fn write(&mut self, bits: Bits) -> Result<(), Self::Error> {
        for i in (0..bits.len).rev() {
            self.0.push((bits.data >> i) & 1 == 1);
        }
        Ok(())
    }
}

fn rows(width: u32, height: usize, seed: u32) -> Vec<Vec<Color>> {
    let mut state = seed.wrapping_mul(2654435761) | 1;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    (0..height)
        .map(|_| {
            let mut row = Vec::new();
            let mut color = if next() % 2 == 0 {
                Color::White
            } else {
                Color::Black
            };
            while row.len() < width as usize {
                let n = (next() % 9 + 1) as usize;
                row.extend(std::iter::repeat(color).take(n.min(width as usize - row.len())));
                color = !color;
            }
            row
        })
        .collect()
}

fn encode_without_eofb(rows: &[Vec<Color>], width: u32) -> Vec<u8> {
    let mut encoder = Encoder::new(Recorder::default());
    for row in rows {
        encoder.encode_line(row.iter().copied(), width).unwrap();
    }

    let mut bits = encoder.finish().unwrap().0;
    bits.truncate(bits.len() - 2 * usize::from(EDFB_HALF.len));
    bits.chunks(8)
        .map(|chunk| {
            chunk
                .iter()
                .enumerate()
                .fold(0, |byte, (i, &bit)| byte | (u8::from(bit) << (7 - i)))
        })
        .collect()
}

fn matches_rows(rows: &[Vec<Color>], width: u32) -> bool {
    let data = encode_without_eofb(rows, width);
    let mut decoded = Vec::new();
    let status = decoder::decode_g4(data.into_iter(), width, Some(rows.len() as u32), |line| {
        decoded.push(decoder::pels(line, width).collect::<Vec<_>>());
    });
    status.is_some() && decoded == rows
}

#[test]
fn g4_without_eofb_decodes_last_row() {
    let mut failures = Vec::new();
    for seed in 0..200 {
        let width = 1 + seed % 40;
        if !matches_rows(&rows(width, 3, seed), width) {
            failures.push(seed);
        }
    }
    assert!(failures.is_empty(), "rows differ for seeds {:?}", failures);
}

#[test]
fn g4_without_eofb_decodes_every_small_row_pair() {
    for width in 1..=8 {
        let rows: Vec<Vec<Color>> = (0..1u32 << width)
            .map(|pattern| {
                (0..width)
                    .map(|x| {
                        if pattern & (1 << x) != 0 {
                            Color::Black
                        } else {
                            Color::White
                        }
                    })
                    .collect()
            })
            .collect();

        for (first, reference) in rows.iter().enumerate() {
            for (second, current) in rows.iter().enumerate() {
                assert!(
                    matches_rows(&[reference.clone(), current.clone()], width),
                    "row pair differs at width {} for patterns {} and {}",
                    width,
                    first,
                    second
                );
            }
        }
    }
}

#[test]
fn run_codes_at_exact_input_end_require_every_bit() {
    for (is_black, entries) in [(false, &white::ENTRIES), (true, &black::ENTRIES)] {
        for &(run, code) in entries {
            for available in 1..=code.len {
                // Put only the available prefix at the end of the input.
                let prefix = code.data >> (code.len - available);
                let bytes = prefix.to_be_bytes();
                let byte_count = (usize::from(available) + 7) / 8;
                let mut reader = slice_reader(&bytes[bytes.len() - byte_count..]);
                reader.consume((byte_count * 8) as u8 - available).unwrap();
                let decoded = if is_black {
                    black::decode(&mut reader)
                } else {
                    white::decode(&mut reader)
                };
                if available == code.len {
                    assert_eq!(decoded, Some(run));
                    assert_eq!(reader.peek(1), None);
                } else {
                    assert_eq!(
                        decoded, None,
                        "accepted {} of {} bits for run {} (black={})",
                        available, code.len, run, is_black
                    );
                }
            }
        }
    }
}

fn unified_matches_rows(rows: &[Vec<Color>], width: u32) -> bool {
    let data = encode_without_eofb(rows, width);
    let mut opts = fax::unified::DecodeOptions::new(
        fax::unified::EncodingMode::Group4,
        width,
        Some(rows.len() as u32),
    );
    opts.end_of_block = false;
    opts.limits = Some(fax::unified::Limits::new(
        Some(u64::from(width) * rows.len() as u64),
        Some(data.len()),
    ));
    let mut decoded = Vec::new();
    let res = fax::unified::decode(data.iter().copied(), opts, |line| {
        assert!(
            line.iter().all(|&t| t < width) && line.windows(2).all(|w| w[0] < w[1]),
            "non-canonical unified transitions {:?} at width {}",
            line,
            width
        );
        decoded.push(decoder::pels(line, width).collect::<Vec<_>>());
    });
    res.is_ok() && decoded == rows
}

#[test]
fn unified_g4_without_eofb_decodes_last_row() {
    let mut failures = Vec::new();
    for seed in 0..200 {
        let width = 1 + seed % 40;
        let img = rows(width, 3, seed);
        if !unified_matches_rows(&img, width) {
            failures.push(seed);
        }
        // Marker-terminated mode (end_of_block = true) must reject strips without EOFB.
        let data = encode_without_eofb(&img, width);
        let strict =
            fax::unified::DecodeOptions::new(fax::unified::EncodingMode::Group4, width, Some(3));
        assert!(
            matches!(
                fax::unified::decode(data.iter().copied(), strict, |_| {}),
                Err(fax::unified::Error::Invalid)
            ),
            "seed {} without EOFB unexpectedly accepted with end_of_block=true",
            seed
        );
    }
    assert!(failures.is_empty(), "rows differ for seeds {:?}", failures);
}

#[test]
fn unified_g4_without_eofb_decodes_every_small_row_pair() {
    for width in 1..=8 {
        let rows: Vec<Vec<Color>> = (0..1u32 << width)
            .map(|pattern| {
                (0..width)
                    .map(|x| {
                        if pattern & (1 << x) != 0 {
                            Color::Black
                        } else {
                            Color::White
                        }
                    })
                    .collect()
            })
            .collect();

        for (first, reference) in rows.iter().enumerate() {
            for (second, current) in rows.iter().enumerate() {
                assert!(
                    unified_matches_rows(&[reference.clone(), current.clone()], width),
                    "unified row pair differs at width {} for patterns {} and {}",
                    width,
                    first,
                    second
                );
            }
        }
    }
}
