mod common;

use common::{decode_pbm_sha256, read_hex_fixture};
use fax::decoder::{decode_g3, decode_g4, pels};
use fax::unified::{decode, DecodeOptions, EncodingMode, Error, Limits};
use fax::{BitWriter, Bits, Color, VecWriter};

const BW_GOPHER_PBM_SHA256: &str =
    "7bffdc961fad558d11d0d6320421b3c7c7a7975a3561f9941b0cd058d61813d9";
const G3_2D_176X8_PBM_SHA256: &str =
    "089fbec6c82559852eacbeba17801de9970ba08888559aeeec41f74f1bad78bd";

#[test]
fn unified_g4_matches_legacy() {
    let writer = fax::VecWriter::new();
    let mut encoder = fax::encoder::Encoder::new(writer);
    let lines: Vec<Vec<Color>> = vec![
        (0..20)
            .map(|i| if i < 10 { Color::White } else { Color::Black })
            .collect(),
        vec![Color::White; 20],
        (0..20)
            .map(|i| if i < 5 { Color::White } else { Color::Black })
            .collect(),
    ];
    for line in &lines {
        encoder.encode_line(line.iter().copied(), 20).unwrap();
    }
    let data = encoder.finish().unwrap().finish();

    let mut legacy: Vec<Vec<u32>> = Vec::new();
    decode_g4(data.iter().copied(), 20, Some(3), |t| {
        legacy.push(t.to_vec());
    })
    .unwrap();

    let opts = DecodeOptions::new(EncodingMode::Group4, 20, Some(3));
    let mut unified = Vec::new();
    decode(data.iter().copied(), opts, |t| unified.push(t.to_vec())).unwrap();
    assert_eq!(legacy, unified);
}

#[test]
fn unified_g3_matches_legacy() {
    fn bits_to_bytes(bits: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let (mut byte, mut count) = (0u8, 0);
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
    let eol: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
    let mut bits = Vec::new();
    bits.extend_from_slice(eol);
    bits.extend_from_slice(&[1, 0, 1, 1]); // white(4)
    bits.extend_from_slice(&[0, 1, 1]); // black(4)
    bits.extend_from_slice(eol);
    for _ in 0..5 {
        bits.extend_from_slice(eol);
    }
    let data = bits_to_bytes(&bits);

    let mut legacy_pels: Vec<Vec<Color>> = Vec::new();
    decode_g3(data.iter().copied(), |t| {
        legacy_pels.push(pels(t, 8).collect());
    })
    .unwrap();

    let opts = DecodeOptions::new(EncodingMode::Group3_1D, 8, None);
    let mut unified = Vec::new();
    decode(data.iter().copied(), opts, |t| unified.push(t.to_vec())).unwrap();
    assert_eq!(unified, vec![vec![4]]);
    let unified_pels: Vec<Vec<Color>> = unified.iter().map(|t| pels(t, 8).collect()).collect();
    assert_eq!(legacy_pels, unified_pels);
}

#[test]
fn g3_2d_basic() {
    let strip = read_hex_fixture("tiff/libtiff-g3-2d-176x8.raw.hex");
    let mut opts = DecodeOptions::new(EncodingMode::Group3_2D, 176, Some(8));
    opts.end_of_block = false;
    opts.black_is_1 = true;
    let (lines, hash) = decode_pbm_sha256(&strip, opts);
    assert_eq!(lines, 8);
    assert_eq!(hash, G3_2D_176X8_PBM_SHA256);
}

#[test]
fn limits_max_pixels() {
    let data = [0u8; 64];
    let mut opts = DecodeOptions::new(EncodingMode::Group4, 1000, Some(1000));
    opts.end_of_block = false;
    opts.limits = Some(Limits::new(Some(100), None));
    let result = decode(data.iter().copied(), opts, |_| {});
    assert!(matches!(result, Err(Error::LimitExceeded)));
}

// ---- Contract regression tests ----

use fax::decoder::DecodeStatus;
use fax::maps::{black, mode, white, Mode, EDFB_HALF, EOL};
use fax::unified::Decoder;
use std::cell::Cell;
use std::convert::Infallible;
use std::rc::Rc;

#[derive(Debug, PartialEq, Eq)]
struct IoErr(u32);

impl std::fmt::Display for IoErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "io error {}", self.0)
    }
}

impl std::error::Error for IoErr {}

struct CountingIter<'a> {
    data: &'a [u8],
    pos: usize,
    pulled: Rc<Cell<usize>>,
    fail_at: Option<(usize, u32)>,
}

impl<'a> CountingIter<'a> {
    fn new(data: &'a [u8], pulled: Rc<Cell<usize>>) -> Self {
        CountingIter {
            data,
            pos: 0,
            pulled,
            fail_at: None,
        }
    }

    fn with_error_at(data: &'a [u8], pulled: Rc<Cell<usize>>, idx: usize, code: u32) -> Self {
        CountingIter {
            data,
            pos: 0,
            pulled,
            fail_at: Some((idx, code)),
        }
    }
}

impl<'a> Iterator for CountingIter<'a> {
    type Item = Result<u8, IoErr>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some((idx, code)) = self.fail_at {
            if self.pos == idx {
                self.pos += 1;
                self.pulled.set(self.pulled.get() + 1);
                return Some(Err(IoErr(code)));
            }
        }
        if self.pos < self.data.len() {
            let b = self.data[self.pos];
            self.pos += 1;
            self.pulled.set(self.pulled.get() + 1);
            Some(Ok(b))
        } else {
            None
        }
    }
}

fn encode_g3_1d(rows: &[&[u32]], width: u32, with_rtc: bool) -> Vec<u8> {
    let mut w = VecWriter::new();
    w.write(EOL).unwrap();
    for (row_idx, &transitions) in rows.iter().enumerate() {
        let mut color = Color::White;
        let mut prev = 0u32;
        for &t in transitions {
            write_run(&mut w, color, t - prev);
            prev = t;
            color = !color;
        }
        write_run(&mut w, color, width - prev);
        if with_rtc || row_idx + 1 < rows.len() {
            w.write(EOL).unwrap();
        }
    }
    if with_rtc {
        for _ in 0..5 {
            w.write(EOL).unwrap();
        }
    }
    w.finish()
}

fn write_run(w: &mut VecWriter, color: Color, mut len: u32) {
    let encode_code = |val: u16| match color {
        Color::White => white::encode(val).unwrap(),
        Color::Black => black::encode(val).unwrap(),
    };
    while len >= 2560 {
        w.write(encode_code(2560)).unwrap();
        len -= 2560;
    }
    if len >= 64 {
        let makeup = (len / 64) * 64;
        w.write(encode_code(makeup as u16)).unwrap();
        len -= makeup;
    }
    w.write(encode_code(len as u16)).unwrap();
}

fn encode_g4_rows(rows: &[Vec<Color>], width: u32, with_eofb: bool) -> Vec<u8> {
    let mut enc = fax::encoder::Encoder::new(VecWriter::new());
    for row in rows {
        enc.encode_line(row.iter().copied(), width).unwrap();
    }
    if with_eofb {
        enc.finish().unwrap().finish()
    } else {
        // Strip the 24-bit EOFB by re-recording bits.
        struct BitRec(Vec<bool>);
        impl BitWriter for BitRec {
            type Error = Infallible;
            fn write(&mut self, bits: Bits) -> Result<(), Infallible> {
                for i in (0..bits.len).rev() {
                    self.0.push((bits.data >> i) & 1 == 1);
                }
                Ok(())
            }
        }
        let mut enc2 = fax::encoder::Encoder::new(BitRec(Vec::new()));
        for row in rows {
            enc2.encode_line(row.iter().copied(), width).unwrap();
        }
        let mut bits = enc2.finish().unwrap().0;
        bits.truncate(bits.len() - 24);
        bits.chunks(8)
            .map(|c| {
                c.iter()
                    .enumerate()
                    .fold(0u8, |acc, (i, &b)| acc | (u8::from(b) << (7 - i)))
            })
            .collect()
    }
}

fn assert_canonical(row: &[u32], width: u32) {
    assert!(
        row.iter().all(|&x| x < width) && row.windows(2).all(|w| w[0] < w[1]),
        "non-canonical row {:?} for width {}",
        row,
        width
    );
}

#[test]
fn iterator_and_callback_parity_on_g3_rtc_final_row() {
    let data = encode_g3_1d(&[&[4], &[2, 6]], 8, true);

    // Direct Decoder::advance() must yield Incomplete for BOTH rows (including
    // the final row right before RTC), then End with no extra row.
    let opts = DecodeOptions::new(EncodingMode::Group3_1D, 8, None);
    let mut dec =
        Decoder::new(data.iter().copied().map(Ok::<u8, Infallible>), opts.clone()).unwrap();
    let mut via_iter = Vec::new();
    while let DecodeStatus::Incomplete = dec.advance().unwrap() {
        assert_canonical(dec.transitions(), 8);
        via_iter.push(dec.transitions().to_vec());
    }
    // Calling advance() again after End stays End.
    assert_eq!(dec.advance().unwrap(), DecodeStatus::End);
    assert_eq!(dec.lines_decoded(), 2);

    let mut via_cb = Vec::new();
    decode(data.iter().copied(), opts, |t| via_cb.push(t.to_vec())).unwrap();

    assert_eq!(via_iter, vec![vec![4], vec![2, 6]]);
    assert_eq!(via_iter, via_cb);
}

#[test]
fn rtc_final_row_respects_pixel_and_input_limits_before_commit() {
    let data = encode_g3_1d(&[&[4], &[2, 6]], 8, true);

    // 1. Pixel budget allows row 0 (8 px) but rejects row 1 (16 > 12) BEFORE
    // committing row 1, even though row 1 is followed by RTC.
    let mut opts = DecodeOptions::new(EncodingMode::Group3_1D, 8, None);
    opts.limits = Some(Limits::new(Some(12), None));
    let mut dec = Decoder::new(data.iter().copied().map(Ok::<u8, Infallible>), opts).unwrap();
    assert_eq!(dec.advance().unwrap(), DecodeStatus::Incomplete);
    assert_eq!(dec.lines_decoded(), 1);
    assert_eq!(dec.transitions(), &[4]);

    assert!(matches!(dec.advance(), Err(Error::LimitExceeded)));
    assert_eq!(dec.lines_decoded(), 1, "rejected row must not be committed");
    assert_eq!(
        dec.transitions(),
        &[4],
        "reference transitions must remain at previous row"
    );

    // 2. Input byte budget runs out during trailing RTC after row 1: must
    // fail with LimitExceeded without pulling past budget.
    let tight = data.len() - 1;
    let pulled = Rc::new(Cell::new(0));
    let mut opts = DecodeOptions::new(EncodingMode::Group3_1D, 8, None);
    opts.limits = Some(Limits::new(None, Some(tight)));
    let mut dec = Decoder::new(CountingIter::new(&data, Rc::clone(&pulled)), opts).unwrap();
    assert_eq!(dec.advance().unwrap(), DecodeStatus::Incomplete);
    assert_eq!(dec.advance().unwrap(), DecodeStatus::Incomplete);
    assert_eq!(dec.lines_decoded(), 2);

    assert!(matches!(dec.advance(), Err(Error::LimitExceeded)));
    assert_eq!(dec.lines_decoded(), 2);
    assert!(pulled.get() <= tight, "pulled {} > {}", pulled.get(), tight);
    assert_eq!(dec.bytes_consumed(), pulled.get());
}

#[test]
fn early_markers_marker_precedence_and_zero_row_streams() {
    // PDF marker precedence: a valid 2-row G4 stream + EOFB with end_of_block=true
    // emits BOTH rows even when options.rows=Some(1), and emits EXACTLY 2 rows
    // (no callback-only white padding) when options.rows=Some(3).
    let g4_two = vec![
        vec![Color::Black, Color::Black, Color::White, Color::White],
        vec![Color::White, Color::Black, Color::Black, Color::White],
    ];
    let g4_two_data = encode_g4_rows(&g4_two, 4, true);

    for declared_rows in [Some(1), Some(3), None] {
        let mut opts = DecodeOptions::new(EncodingMode::Group4, 4, declared_rows);
        opts.limits.as_mut().unwrap().max_pixels = Some(8);
        let mut dec = Decoder::new(
            g4_two_data.iter().copied().map(Ok::<u8, Infallible>),
            opts.clone(),
        )
        .unwrap();
        let mut via_iter = Vec::new();
        while let DecodeStatus::Incomplete = dec.advance().unwrap() {
            via_iter.push(dec.transitions().to_vec());
        }
        let mut via_cb = Vec::new();
        decode(g4_two_data.iter().copied(), opts, |t| {
            via_cb.push(t.to_vec())
        })
        .unwrap();
        assert_eq!(
            via_iter,
            vec![vec![0, 2], vec![1, 3]],
            "G4 marker precedence mismatch for rows={:?}",
            declared_rows
        );
        assert_eq!(
            via_cb, via_iter,
            "decode() must match Decoder::advance() without white padding for rows={:?}",
            declared_rows
        );
    }

    // Same marker precedence for G3 1D + RTC: rows=Some(1) emits both rows;
    // rows=Some(3) emits exactly 2 rows with no white padding.
    let g3_two_data = encode_g3_1d(&[&[2], &[1, 3]], 4, true);
    for declared_rows in [Some(1), Some(3), None] {
        let mut opts = DecodeOptions::new(EncodingMode::Group3_1D, 4, declared_rows);
        opts.limits.as_mut().unwrap().max_pixels = Some(8);
        let mut cb_rows = Vec::new();
        decode(g3_two_data.iter().copied(), opts, |t| {
            cb_rows.push(t.to_vec())
        })
        .unwrap();
        assert_eq!(cb_rows, vec![vec![2], vec![1, 3]]);
    }

    // G3 2D early RTC: 1D row + 6x(EOL + tag=1), rows=Some(3) -> exactly 1 row (no padding).
    let mut w = VecWriter::new();
    w.write(EOL).unwrap();
    w.write(Bits { data: 1, len: 1 }).unwrap(); // tag=1 (1D)
    write_run(&mut w, Color::White, 2);
    write_run(&mut w, Color::Black, 2);
    for _ in 0..6 {
        w.write(EOL).unwrap();
        w.write(Bits { data: 1, len: 1 }).unwrap();
    }
    let g3_2d_data = w.finish();
    let mut opts = DecodeOptions::new(EncodingMode::Group3_2D, 4, Some(3));
    opts.limits.as_mut().unwrap().max_pixels = Some(4);
    let mut cb_rows = Vec::new();
    decode(g3_2d_data.iter().copied(), opts, |t| {
        assert_canonical(t, 4);
        cb_rows.push(t.to_vec());
    })
    .unwrap();
    assert_eq!(cb_rows, vec![vec![2]]);

    // 0-row immediate EOFB (G4) and immediate RTC (G3 1D).
    let mut w = VecWriter::new();
    w.write(EDFB_HALF).unwrap();
    w.write(EDFB_HALF).unwrap();
    let empty_g4 = w.finish();
    let mut dec = Decoder::new(
        empty_g4.iter().copied().map(Ok::<u8, Infallible>),
        DecodeOptions::new(EncodingMode::Group4, 8, None),
    )
    .unwrap();
    assert_eq!(dec.advance().unwrap(), DecodeStatus::End);
    assert_eq!(dec.lines_decoded(), 0);

    let mut w = VecWriter::new();
    for _ in 0..6 {
        w.write(EOL).unwrap();
    }
    let empty_g3 = w.finish();
    let mut dec = Decoder::new(
        empty_g3.iter().copied().map(Ok::<u8, Infallible>),
        DecodeOptions::new(EncodingMode::Group3_1D, 8, None),
    )
    .unwrap();
    assert_eq!(dec.advance().unwrap(), DecodeStatus::End);
    assert_eq!(dec.lines_decoded(), 0);
}

#[test]
fn missing_marker_policy_and_invalid_options() {
    // G4 strip without EOFB: rejected under end_of_block=true, accepted under false + rows=Some.
    let g4_rows = vec![
        vec![Color::White, Color::Black, Color::Black, Color::White],
        vec![Color::Black, Color::White, Color::White, Color::Black],
    ];
    let no_eofb = encode_g4_rows(&g4_rows, 4, false);

    assert!(matches!(
        decode(
            no_eofb.iter().copied(),
            DecodeOptions::new(EncodingMode::Group4, 4, None),
            |_| {}
        ),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        decode(
            no_eofb.iter().copied(),
            DecodeOptions::new(EncodingMode::Group4, 4, Some(2)),
            |_| {}
        ),
        Err(Error::Invalid)
    ));
    let mut tiff_opts = DecodeOptions::new(EncodingMode::Group4, 4, Some(2));
    tiff_opts.end_of_block = false;
    let mut got = Vec::new();
    decode(no_eofb.iter().copied(), tiff_opts, |t| {
        got.push(pels(t, 4).collect::<Vec<_>>())
    })
    .unwrap();
    assert_eq!(got, g4_rows);

    // G3 strip with 1 trailing EOL but no 6-EOL RTC: rejected under end_of_block=true.
    let mut w = VecWriter::new();
    w.write(EOL).unwrap();
    write_run(&mut w, Color::White, 4);
    write_run(&mut w, Color::Black, 4);
    w.write(EOL).unwrap(); // only 1 EOL, no RTC
    let single_eol = w.finish();
    assert!(matches!(
        decode(
            single_eol.iter().copied(),
            DecodeOptions::new(EncodingMode::Group3_1D, 8, Some(1)),
            |_| {}
        ),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        decode(
            single_eol.iter().copied(),
            DecodeOptions::new(EncodingMode::Group3_1D, 8, None),
            |_| {}
        ),
        Err(Error::Invalid)
    ));

    // Invalid DecodeOptions fail before reading any bytes.
    let pulled = Rc::new(Cell::new(0));
    let res = Decoder::new(
        CountingIter::new(&[0u8; 8], Rc::clone(&pulled)),
        DecodeOptions::new(EncodingMode::Group4, 0, Some(1)),
    );
    assert!(matches!(res, Err(Error::Invalid)));
    assert_eq!(pulled.get(), 0);

    let mut no_rows_no_eob = DecodeOptions::new(EncodingMode::Group4, 8, None);
    no_rows_no_eob.end_of_block = false;
    let res = Decoder::new(
        CountingIter::new(&[0u8; 8], Rc::clone(&pulled)),
        no_rows_no_eob,
    );
    assert!(matches!(res, Err(Error::Invalid)));
    assert_eq!(pulled.get(), 0);

    // G3 with end_of_line=false and end_of_block=true is the PDF default and
    // is accepted (stopping at RTC, or clean EOF when allow_eof=true).
    let mut g3_no_eol_eob = DecodeOptions::new(EncodingMode::Group3_1D, 8, Some(1));
    g3_no_eol_eob.end_of_line = false;
    g3_no_eol_eob.end_of_block = true;
    let mut w = VecWriter::new();
    write_run(&mut w, Color::White, 4);
    write_run(&mut w, Color::Black, 4);
    for _ in 0..6 {
        w.write(EOL).unwrap();
    }
    let g3_no_eol_rtc = w.finish();
    let mut rows = Vec::new();
    decode(g3_no_eol_rtc.into_iter(), g3_no_eol_eob, |t| {
        rows.push(t.to_vec())
    })
    .unwrap();
    assert_eq!(rows, vec![vec![4]]);
}

#[test]
fn one_byte_counting_iterator_and_strict_read_budgets() {
    // 1. max_input_bytes = Some(0): never pulls a single byte (G3 or G4).
    let pulled = Rc::new(Cell::new(0));
    let mut opts = DecodeOptions::new(EncodingMode::Group3_1D, 8, None);
    opts.limits = Some(Limits::new(None, Some(0)));
    let mut dec = Decoder::new(CountingIter::new(&[0x00, 0x10], Rc::clone(&pulled)), opts).unwrap();
    assert_eq!(pulled.get(), 0);
    assert!(matches!(dec.advance(), Err(Error::LimitExceeded)));
    assert_eq!(pulled.get(), 0);

    let pulled = Rc::new(Cell::new(0));
    let mut opts = DecodeOptions::new(EncodingMode::Group4, 8, None);
    opts.limits = Some(Limits::new(None, Some(0)));
    let mut dec = Decoder::new(CountingIter::new(&[0x80, 0x00], Rc::clone(&pulled)), opts).unwrap();
    assert_eq!(pulled.get(), 0);
    assert!(matches!(dec.advance(), Err(Error::LimitExceeded)));
    assert_eq!(pulled.get(), 0);

    // 2. rows=Some(0), end_of_block=false pulls 0 bytes.
    let pulled = Rc::new(Cell::new(0));
    let mut opts = DecodeOptions::new(EncodingMode::Group4, 8, Some(0));
    opts.end_of_block = false;
    let mut dec = Decoder::new(CountingIter::new(&[0xFF; 8], Rc::clone(&pulled)), opts).unwrap();
    assert_eq!(dec.advance().unwrap(), DecodeStatus::End);
    assert_eq!(pulled.get(), 0);

    // 3. Initial zero-fill EOL skip honors max_input_bytes=Some(4) without over-reading.
    let zeros = vec![0u8; 64];
    let pulled = Rc::new(Cell::new(0));
    let mut opts = DecodeOptions::new(EncodingMode::Group3_1D, 8, None);
    opts.limits = Some(Limits::new(None, Some(4)));
    let mut dec = Decoder::new(CountingIter::new(&zeros, Rc::clone(&pulled)), opts).unwrap();
    assert!(matches!(dec.advance(), Err(Error::LimitExceeded)));
    assert_eq!(pulled.get(), 4);

    // 4. Exact-length G4 strip followed by 64 trailing bytes succeeds with
    // max_input_bytes = Some(strip.len()) and never pulls past strip.len().
    let strip = encode_g4_rows(
        &[
            vec![Color::White, Color::Black, Color::White, Color::Black],
            vec![Color::Black, Color::White, Color::Black, Color::White],
        ],
        4,
        false,
    );
    let mut padded = strip.clone();
    padded.extend_from_slice(&[0xAA; 64]);
    let pulled = Rc::new(Cell::new(0));
    let mut opts = DecodeOptions::new(EncodingMode::Group4, 4, Some(2));
    opts.end_of_block = false;
    opts.limits = Some(Limits::new(None, Some(strip.len())));
    let mut dec = Decoder::new(CountingIter::new(&padded, Rc::clone(&pulled)), opts).unwrap();
    assert_eq!(dec.advance().unwrap(), DecodeStatus::Incomplete);
    assert_eq!(dec.advance().unwrap(), DecodeStatus::Incomplete);
    assert_eq!(dec.advance().unwrap(), DecodeStatus::End);
    assert!(pulled.get() <= strip.len());
    assert_eq!(dec.bytes_consumed(), pulled.get());

    // 5. Lookahead capped at 1 byte when max_input_bytes = Some(1).
    let pulled = Rc::new(Cell::new(0));
    let mut opts = DecodeOptions::new(EncodingMode::Group4, 1, Some(1));
    opts.end_of_block = false;
    opts.limits = Some(Limits::new(None, Some(1)));
    // Single white pixel = V(0) = 1 bit (`0x80`).
    let mut dec = Decoder::new(
        CountingIter::new(&[0x80, 0xFF, 0xFF], Rc::clone(&pulled)),
        opts,
    )
    .unwrap();
    assert_eq!(pulled.get(), 1);
    assert_eq!(dec.advance().unwrap(), DecodeStatus::Incomplete);
    assert!(dec.transitions().is_empty());
    assert_eq!(dec.advance().unwrap(), DecodeStatus::End);
    assert_eq!(pulled.get(), 1);

    // 6. Exact max_pixels with rows=None succeeds on G4 with EOFB, while max_pixels-1
    // rejects row 1 before committing.
    let g4_2rows = encode_g4_rows(&[vec![Color::White; 4], vec![Color::Black; 4]], 4, true);
    let mut exact = DecodeOptions::new(EncodingMode::Group4, 4, None);
    exact.limits = Some(Limits::new(Some(8), None));
    let mut rows = Vec::new();
    decode(g4_2rows.iter().copied(), exact, |t| rows.push(t.to_vec())).unwrap();
    assert_eq!(rows, vec![vec![], vec![0]]);

    let mut short = DecodeOptions::new(EncodingMode::Group4, 4, None);
    short.limits = Some(Limits::new(Some(7), None));
    let mut dec = Decoder::new(g4_2rows.iter().copied().map(Ok::<u8, Infallible>), short).unwrap();
    assert_eq!(dec.advance().unwrap(), DecodeStatus::Incomplete);
    assert!(matches!(dec.advance(), Err(Error::LimitExceeded)));
    assert_eq!(dec.lines_decoded(), 1);
}

#[test]
fn mid_read_io_errors_are_preserved() {
    // 1. Constructor initial fill error (G4).
    let pulled = Rc::new(Cell::new(0));
    let res = Decoder::new(
        CountingIter::with_error_at(&[0x80, 0x00], Rc::clone(&pulled), 0, 11),
        DecodeOptions::new(EncodingMode::Group4, 8, None),
    );
    assert!(matches!(res, Err(Error::Reader(IoErr(11)))));

    // 2. Initial skip_to_eol error (G3 1D).
    let pulled = Rc::new(Cell::new(0));
    let mut dec = Decoder::new(
        CountingIter::with_error_at(&[0x00, 0x00, 0x00, 0x10], Rc::clone(&pulled), 2, 22),
        DecodeOptions::new(EncodingMode::Group3_1D, 8, None),
    )
    .unwrap();
    assert!(matches!(dec.advance(), Err(Error::Reader(IoErr(22)))));

    // 3. Mid-row G4 error inside maps::mode / maps::white/black lookup.
    let g4 = read_hex_fixture("go/bw-gopher-g4.raw.hex");
    let g3 = read_hex_fixture("go/bw-gopher-g3.raw.hex");
    let pulled = Rc::new(Cell::new(0));
    let mut dec = Decoder::new(
        CountingIter::with_error_at(&g4, Rc::clone(&pulled), 10, 33),
        DecodeOptions::new(EncodingMode::Group4, 153, Some(55)),
    )
    .unwrap();
    let mut saw = None;
    loop {
        match dec.advance() {
            Ok(DecodeStatus::Incomplete) => {}
            Ok(DecodeStatus::End) => break,
            Err(e) => {
                saw = Some(e);
                break;
            }
        }
    }
    assert!(matches!(saw, Some(Error::Reader(IoErr(33)))));

    // 4. Mid-row G3 1D error inside colored() run-length lookup.
    let pulled = Rc::new(Cell::new(0));
    let mut dec = Decoder::new(
        CountingIter::with_error_at(&g3, Rc::clone(&pulled), 12, 44),
        DecodeOptions::new(EncodingMode::Group3_1D, 153, Some(55)),
    )
    .unwrap();
    let mut saw = None;
    loop {
        match dec.advance() {
            Ok(DecodeStatus::Incomplete) => {}
            Ok(DecodeStatus::End) => break,
            Err(e) => {
                saw = Some(e);
                break;
            }
        }
    }
    assert!(matches!(saw, Some(Error::Reader(IoErr(44)))));

    // 5. Error during trailing RTC in G3 1D.
    let g3 = encode_g3_1d(&[&[4]], 8, true);
    let err_at = g3.len() - 1;
    let pulled = Rc::new(Cell::new(0));
    let mut dec = Decoder::new(
        CountingIter::with_error_at(&g3, Rc::clone(&pulled), err_at, 55),
        DecodeOptions::new(EncodingMode::Group3_1D, 8, None),
    )
    .unwrap();
    assert_eq!(dec.advance().unwrap(), DecodeStatus::Incomplete);
    assert_eq!(dec.lines_decoded(), 1);
    assert!(matches!(dec.advance(), Err(Error::Reader(IoErr(55)))));
    assert_eq!(dec.lines_decoded(), 1);
}

#[test]
fn width_mode_and_vertical_monotonicity_cases() {
    // 1. Exact 1D width: premature EOL (short row) -> Invalid.
    let mut w = VecWriter::new();
    w.write(EOL).unwrap();
    write_run(&mut w, Color::White, 4);
    w.write(EOL).unwrap();
    for _ in 0..5 {
        w.write(EOL).unwrap();
    }
    let short_1d = w.finish();
    assert!(matches!(
        decode(
            short_1d.iter().copied(),
            DecodeOptions::new(EncodingMode::Group3_1D, 8, None),
            |_| {}
        ),
        Err(Error::Invalid)
    ));

    // 2. Exact 1D width: overlong run (a0 > width) -> Invalid.
    let mut w = VecWriter::new();
    w.write(EOL).unwrap();
    write_run(&mut w, Color::White, 10);
    for _ in 0..6 {
        w.write(EOL).unwrap();
    }
    let long_1d = w.finish();
    assert!(matches!(
        decode(
            long_1d.iter().copied(),
            DecodeOptions::new(EncodingMode::Group3_1D, 8, None),
            |_| {}
        ),
        Err(Error::Invalid)
    ));

    // 3. Exact 1D width: interior zero-length run -> Invalid.
    let mut w = VecWriter::new();
    w.write(EOL).unwrap();
    write_run(&mut w, Color::White, 4);
    write_run(&mut w, Color::Black, 0);
    write_run(&mut w, Color::White, 4);
    for _ in 0..6 {
        w.write(EOL).unwrap();
    }
    let zero_interior = w.finish();
    assert!(matches!(
        decode(
            zero_interior.iter().copied(),
            DecodeOptions::new(EncodingMode::Group3_1D, 8, None),
            |_| {}
        ),
        Err(Error::Invalid)
    ));

    // 4. Wide G4 across i32::MAX / u32::MAX boundary (PR #34 parity).
    let width: u32 = 0x8000_0000;
    let mut w = VecWriter::new();
    w.write(mode::encode(Mode::Vertical(-1)).unwrap()).unwrap();
    w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
    w.write(mode::encode(Mode::Vertical(1)).unwrap()).unwrap();
    w.write(EDFB_HALF).unwrap();
    w.write(EDFB_HALF).unwrap();
    let mut opts = DecodeOptions::new(EncodingMode::Group4, width, Some(2));
    opts.limits = None;
    let mut lines = Vec::new();
    decode(w.finish().iter().copied(), opts, |t| lines.push(t.to_vec())).unwrap();
    assert_eq!(lines, vec![vec![0x7fff_ffff], vec![]]);

    // 5. Non-monotonic vertical step (VL(3) giving a1 <= a0) rejected in unified G4.
    let mut w = VecWriter::new();
    w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
    w.write(white::encode(2).unwrap()).unwrap();
    w.write(black::encode(3).unwrap()).unwrap();
    w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
    w.write(white::encode(6).unwrap()).unwrap();
    w.write(black::encode(9).unwrap()).unwrap();
    w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
    // Row 1: Horizontal to a0 = 10, then VL(3) against b1 = 11 -> a1 = 8 < a0.
    w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
    w.write(white::encode(4).unwrap()).unwrap();
    w.write(black::encode(6).unwrap()).unwrap();
    w.write(mode::encode(Mode::Vertical(-3)).unwrap()).unwrap();
    w.write(EDFB_HALF).unwrap();
    w.write(EDFB_HALF).unwrap();
    let non_mono = w.finish();
    assert!(matches!(
        decode(
            non_mono.iter().copied(),
            DecodeOptions::new(EncodingMode::Group4, 24, Some(2)),
            |_| {}
        ),
        Err(Error::Invalid)
    ));

    // 6. Mode::Extension -> Unsupported.
    let mut w = VecWriter::new();
    w.write(mode::encode(Mode::Extension).unwrap()).unwrap();
    w.write(Bits { data: 0, len: 3 }).unwrap();
    let ext = w.finish();
    assert!(matches!(
        decode(
            ext.iter().copied(),
            DecodeOptions::new(EncodingMode::Group4, 8, Some(1)),
            |_| {}
        ),
        Err(Error::Unsupported)
    ));

    // 7. Group3_2D premature EOL inside 2D line -> Invalid.
    let mut w = VecWriter::new();
    w.write(EOL).unwrap();
    w.write(Bits { data: 0, len: 1 }).unwrap(); // tag=0 (2D)
    w.write(EOL).unwrap(); // premature EOL before width reached
    let g3_2d_premature = w.finish();
    assert!(matches!(
        decode(
            g3_2d_premature.iter().copied(),
            DecodeOptions::new(EncodingMode::Group3_2D, 16, Some(1)),
            |_| {}
        ),
        Err(Error::Invalid)
    ));

    // 8. Tolerate Pass followed by Horizontal(0, run) with canonical output.
    let mut w = VecWriter::new();
    // Row 0: [2, 6]
    w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
    w.write(white::encode(2).unwrap()).unwrap();
    w.write(black::encode(4).unwrap()).unwrap();
    w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
    // Row 1: Pass (a0 = b2 = 6), Horizontal(0, 4) -> [6, 10], V(0) to 16.
    w.write(mode::encode(Mode::Pass).unwrap()).unwrap();
    w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
    w.write(white::encode(0).unwrap()).unwrap();
    w.write(black::encode(4).unwrap()).unwrap();
    w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
    w.write(EDFB_HALF).unwrap();
    w.write(EDFB_HALF).unwrap();
    let mut lines = Vec::new();
    decode(
        w.finish().iter().copied(),
        DecodeOptions::new(EncodingMode::Group4, 16, Some(2)),
        |t| {
            assert_canonical(t, 16);
            lines.push(t.to_vec());
        },
    )
    .unwrap();
    assert_eq!(lines, vec![vec![2, 6], vec![6, 10]]);
}

#[test]
fn bit_order_byte_alignment_and_rtc_collision_edge_cases() {
    // 1. LSB-first bit order across G4, G3 1D, and G3 2D matches MSB-first hashes.
    let g4 = read_hex_fixture("go/bw-gopher-g4.raw.hex");
    let g3 = read_hex_fixture("go/bw-gopher-g3.raw.hex");
    let g3_2d = read_hex_fixture("tiff/libtiff-g3-2d-176x8.raw.hex");

    let g4_lsb: Vec<u8> = g4.iter().map(|b| b.reverse_bits()).collect();
    let mut opts = DecodeOptions::new(EncodingMode::Group4, 153, Some(55));
    opts.msb_first = false;
    opts.black_is_1 = true;
    let (_, hash) = decode_pbm_sha256(&g4_lsb, opts);
    assert_eq!(hash, BW_GOPHER_PBM_SHA256);

    let g3_lsb: Vec<u8> = g3.iter().map(|b| b.reverse_bits()).collect();
    let mut opts = DecodeOptions::new(EncodingMode::Group3_1D, 153, Some(55));
    opts.msb_first = false;
    opts.black_is_1 = true;
    let (_, hash) = decode_pbm_sha256(&g3_lsb, opts);
    assert_eq!(hash, BW_GOPHER_PBM_SHA256);

    let g3_2d_lsb: Vec<u8> = g3_2d.iter().map(|b| b.reverse_bits()).collect();
    let mut opts = DecodeOptions::new(EncodingMode::Group3_2D, 176, Some(8));
    opts.end_of_block = false;
    opts.msb_first = false;
    opts.black_is_1 = true;
    let (_, hash) = decode_pbm_sha256(&g3_2d_lsb, opts);
    assert_eq!(hash, G3_2D_176X8_PBM_SHA256);

    // 2. PDF EncodedByteAlign (pre-EOL padding) for G3 1D where row 0 ends mid-byte
    // and the next EOL starts on the next byte boundary.
    let mut w = VecWriter::new();
    w.write(EOL).unwrap();
    write_run(&mut w, Color::White, 22);
    write_run(&mut w, Color::Black, 14);
    w.pad();
    w.write(EOL).unwrap();
    write_run(&mut w, Color::White, 29);
    write_run(&mut w, Color::Black, 7);
    w.pad();
    for _ in 0..6 {
        w.write(EOL).unwrap();
    }
    let pdf_aligned = w.finish();
    let mut opts = DecodeOptions::new(EncodingMode::Group3_1D, 36, Some(2));
    opts.rows_are_byte_aligned = true;
    let mut lines = Vec::new();
    decode(pdf_aligned.iter().copied(), opts, |t| {
        assert_canonical(t, 36);
        lines.push(t.to_vec());
    })
    .unwrap();
    assert_eq!(lines, vec![vec![22], vec![29]]);

    // 3. TIFF T4Options bit 2 (FILLBITS: fill zeros BEFORE EOL so EOL lands on byte boundary)
    // works identically with rows_are_byte_aligned = true and false.
    let mut w = VecWriter::new();
    w.write(Bits { data: 0, len: 4 }).unwrap();
    w.write(EOL).unwrap(); // 16 bits -> ends on byte boundary
    write_run(&mut w, Color::White, 4); // 4 bits
    write_run(&mut w, Color::Black, 4); // 3 bits -> 7 bits
    w.write(Bits { data: 0, len: 5 }).unwrap(); // 12 bits + 12-bit EOL = 24 bits -> byte boundary
    w.write(EOL).unwrap();
    for _ in 0..5 {
        w.write(Bits { data: 0, len: 4 }).unwrap();
        w.write(EOL).unwrap();
    }
    let fillbits_g3 = w.finish();
    for aligned in [false, true] {
        let mut opts = DecodeOptions::new(EncodingMode::Group3_1D, 8, Some(1));
        opts.rows_are_byte_aligned = aligned;
        let mut lines = Vec::new();
        decode(fillbits_g3.iter().copied(), opts, |t| {
            lines.push(t.to_vec())
        })
        .unwrap();
        assert_eq!(lines, vec![vec![4]]);
    }
}
