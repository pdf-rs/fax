mod common;

use common::{decode_pbm_sha256, read_hex_fixture};
use fax::decoder::decode_g3;
use fax::decoder::decode_g4;
use fax::unified::{
    decode, decode_slice, pack_row_with_tail, pels, Color, DecodeOptions, Decoder, EncodingMode,
    Error, Limits, SliceDecoder, StopCheck, StopReason, TailBits, Termination,
};
use fax::{BitWriter, Bits, VecWriter};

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

    let opts = DecodeOptions::new(EncodingMode::Group4, 20);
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

    let opts = DecodeOptions::new(EncodingMode::Group3_1D, 8);
    let mut unified = Vec::new();
    decode(data.iter().copied(), opts, |t| unified.push(t.to_vec())).unwrap();
    assert_eq!(unified, vec![vec![4]]);
    let unified_pels: Vec<Vec<Color>> = unified.iter().map(|t| pels(t, 8).collect()).collect();
    assert_eq!(legacy_pels, unified_pels);
}

#[test]
fn g3_2d_basic() {
    let strip = read_hex_fixture("tiff/libtiff-g3-2d-176x8.raw.hex");
    let opts = DecodeOptions::new(EncodingMode::Group3_2D, 176)
        .with_height(8)
        .with_black_is_1(true);
    let (lines, hash) = decode_pbm_sha256(&strip, opts);
    assert_eq!(lines, 8);
    assert_eq!(hash, G3_2D_176X8_PBM_SHA256);
}

#[test]
fn limits_max_pixels() {
    let data = [0u8; 64];
    let opts = DecodeOptions::new(EncodingMode::Group4, 1000)
        .with_height(1000)
        .with_limits(Some(Limits::new(Some(100), None)));
    let result = decode(data.iter().copied(), opts, |_| {});
    assert!(matches!(result, Err(Error::LimitExceeded)));
}

// ---- Contract regression tests ----

use fax::maps::{black, mode, white, Mode, EDFB_HALF, EOL};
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

    // Direct Decoder::next_row() must yield Some for BOTH rows (including
    // the final row right before RTC), then None with no extra row.
    let opts = DecodeOptions::new(EncodingMode::Group3_1D, 8);
    let mut dec =
        Decoder::new(data.iter().copied().map(Ok::<u8, Infallible>), opts.clone()).unwrap();
    let mut via_iter = Vec::new();
    while let Some(row) = dec.next_row().unwrap() {
        assert_canonical(row.transitions(), 8);
        via_iter.push(row.transitions().to_vec());
    }
    // Calling next_row() again after None stays None.
    assert!(dec.next_row().unwrap().is_none());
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
    let opts = DecodeOptions::new(EncodingMode::Group3_1D, 8)
        .with_limits(Some(Limits::new(Some(12), None)));
    let mut dec = Decoder::new(data.iter().copied().map(Ok::<u8, Infallible>), opts).unwrap();
    let row0 = dec.next_row().unwrap().expect("row 0");
    assert_eq!(row0.transitions(), &[4]);
    assert_eq!(dec.lines_decoded(), 1);

    assert!(matches!(dec.next_row(), Err(Error::LimitExceeded)));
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
    let opts = DecodeOptions::new(EncodingMode::Group3_1D, 8)
        .with_limits(Some(Limits::new(None, Some(tight))));
    let mut dec = Decoder::new(CountingIter::new(&data, Rc::clone(&pulled)), opts).unwrap();
    assert!(dec.next_row().unwrap().is_some());
    assert!(dec.next_row().unwrap().is_some());
    assert_eq!(dec.lines_decoded(), 2);

    assert!(matches!(dec.next_row(), Err(Error::LimitExceeded)));
    assert_eq!(dec.lines_decoded(), 2);
    assert!(pulled.get() <= tight, "pulled {} > {}", pulled.get(), tight);
    assert_eq!(dec.bytes_loaded(), pulled.get());
}

#[test]
fn early_markers_marker_precedence_and_zero_row_streams() {
    // PDF marker termination: a valid 2-row G4 stream + EOFB with Termination::Marker
    // emits BOTH rows cleanly, and Height(3) stops at early EOFB without white padding.
    let g4_two = vec![
        vec![Color::Black, Color::Black, Color::White, Color::White],
        vec![Color::White, Color::Black, Color::Black, Color::White],
    ];
    let g4_two_data = encode_g4_rows(&g4_two, 4, true);

    for term in [Termination::Marker, Termination::Height(3)] {
        let opts = DecodeOptions::new(EncodingMode::Group4, 4)
            .with_termination(term)
            .with_limits(Some(Limits::new(Some(12), None)));
        let mut dec = Decoder::new(
            g4_two_data.iter().copied().map(Ok::<u8, Infallible>),
            opts.clone(),
        )
        .unwrap();
        let mut via_iter = Vec::new();
        while let Some(row) = dec.next_row().unwrap() {
            via_iter.push(row.transitions().to_vec());
        }
        let mut via_cb = Vec::new();
        decode(g4_two_data.iter().copied(), opts, |t| {
            via_cb.push(t.to_vec())
        })
        .unwrap();
        assert_eq!(
            via_iter,
            vec![vec![0, 2], vec![1, 3]],
            "G4 termination mismatch for {:?}",
            term
        );
        assert_eq!(
            via_cb, via_iter,
            "decode() must match Decoder::next_row() without white padding for {:?}",
            term
        );
    }

    // Same for G3 1D + RTC.
    let g3_two_data = encode_g3_1d(&[&[2], &[1, 3]], 4, true);
    for term in [Termination::Marker, Termination::Height(3)] {
        let opts = DecodeOptions::new(EncodingMode::Group3_1D, 4)
            .with_termination(term)
            .with_limits(Some(Limits::new(Some(12), None)));
        let mut cb_rows = Vec::new();
        decode(g3_two_data.iter().copied(), opts, |t| {
            cb_rows.push(t.to_vec())
        })
        .unwrap();
        assert_eq!(cb_rows, vec![vec![2], vec![1, 3]]);
    }

    // G3 2D early RTC: 1D row + 6x(EOL + tag=1) with Height(3) -> exactly 1 row (no padding).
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
    let opts = DecodeOptions::new(EncodingMode::Group3_2D, 4)
        .with_height(3)
        .with_limits(Some(Limits::new(Some(12), None)));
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
        DecodeOptions::new(EncodingMode::Group4, 8),
    )
    .unwrap();
    assert!(dec.next_row().unwrap().is_none());
    assert_eq!(dec.lines_decoded(), 0);

    let mut w = VecWriter::new();
    for _ in 0..6 {
        w.write(EOL).unwrap();
    }
    let empty_g3 = w.finish();
    let mut dec = Decoder::new(
        empty_g3.iter().copied().map(Ok::<u8, Infallible>),
        DecodeOptions::new(EncodingMode::Group3_1D, 8),
    )
    .unwrap();
    assert!(dec.next_row().unwrap().is_none());
    assert_eq!(dec.lines_decoded(), 0);
}

#[test]
fn missing_marker_policy_and_invalid_options() {
    // G4 strip without EOFB: rejected under Termination::Marker (allow_eof=false),
    // accepted under Termination::Height(2) or Termination::Eof.
    let g4_rows = vec![
        vec![Color::White, Color::Black, Color::Black, Color::White],
        vec![Color::Black, Color::White, Color::White, Color::Black],
    ];
    let no_eofb = encode_g4_rows(&g4_rows, 4, false);

    assert!(matches!(
        decode(
            no_eofb.iter().copied(),
            DecodeOptions::new(EncodingMode::Group4, 4),
            |_| {}
        ),
        Err(Error::Invalid)
    ));
    let tiff_opts = DecodeOptions::new(EncodingMode::Group4, 4).with_height(2);
    let mut got = Vec::new();
    decode(no_eofb.iter().copied(), tiff_opts, |t| {
        got.push(pels(t, 4).collect::<Vec<_>>())
    })
    .unwrap();
    assert_eq!(got, g4_rows);

    let eof_opts = DecodeOptions::new(EncodingMode::Group4, 4).with_termination(Termination::Eof);
    let mut got_eof = Vec::new();
    decode(no_eofb.iter().copied(), eof_opts, |t| {
        got_eof.push(pels(t, 4).collect::<Vec<_>>())
    })
    .unwrap();
    assert_eq!(got_eof, g4_rows);

    // G3 strip with 1 trailing EOL but no 6-EOL RTC: rejected under Termination::Marker.
    let mut w = VecWriter::new();
    w.write(EOL).unwrap();
    write_run(&mut w, Color::White, 4);
    write_run(&mut w, Color::Black, 4);
    w.write(EOL).unwrap(); // only 1 EOL, no RTC
    let single_eol = w.finish();
    assert!(matches!(
        decode(
            single_eol.iter().copied(),
            DecodeOptions::new(EncodingMode::Group3_1D, 8),
            |_| {}
        ),
        Err(Error::Invalid)
    ));

    // Invalid DecodeOptions (columns == 0) fail before reading any bytes.
    let pulled = Rc::new(Cell::new(0));
    let res = Decoder::new(
        CountingIter::new(&[0u8; 8], Rc::clone(&pulled)),
        DecodeOptions::new(EncodingMode::Group4, 0).with_height(1),
    );
    assert!(matches!(res, Err(Error::Invalid)));
    assert_eq!(pulled.get(), 0);

    // G3 with end_of_line=false and Termination::Marker is the PDF default and
    // is accepted (stopping at RTC, or clean EOF when allow_eof=true).
    let g3_no_eol_eob = DecodeOptions::new(EncodingMode::Group3_1D, 8).with_end_of_line(false);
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
    let opts = DecodeOptions::new(EncodingMode::Group3_1D, 8)
        .with_limits(Some(Limits::new(None, Some(0))));
    let mut dec = Decoder::new(CountingIter::new(&[0x00, 0x10], Rc::clone(&pulled)), opts).unwrap();
    assert_eq!(pulled.get(), 0);
    assert!(matches!(dec.next_row(), Err(Error::LimitExceeded)));
    assert_eq!(pulled.get(), 0);

    let pulled = Rc::new(Cell::new(0));
    let opts =
        DecodeOptions::new(EncodingMode::Group4, 8).with_limits(Some(Limits::new(None, Some(0))));
    let mut dec = Decoder::new(CountingIter::new(&[0x80, 0x00], Rc::clone(&pulled)), opts).unwrap();
    assert_eq!(pulled.get(), 0);
    assert!(matches!(dec.next_row(), Err(Error::LimitExceeded)));
    assert_eq!(pulled.get(), 0);

    // 2. Termination::Height(0) pulls 0 bytes.
    let pulled = Rc::new(Cell::new(0));
    let opts = DecodeOptions::new(EncodingMode::Group4, 8).with_height(0);
    let mut dec = Decoder::new(CountingIter::new(&[0xFF; 8], Rc::clone(&pulled)), opts).unwrap();
    assert!(dec.next_row().unwrap().is_none());
    assert_eq!(pulled.get(), 0);

    // 3. Initial zero-fill EOL skip honors max_input_bytes=Some(4) without over-reading.
    let zeros = vec![0u8; 64];
    let pulled = Rc::new(Cell::new(0));
    let opts = DecodeOptions::new(EncodingMode::Group3_1D, 8)
        .with_limits(Some(Limits::new(None, Some(4))));
    let mut dec = Decoder::new(CountingIter::new(&zeros, Rc::clone(&pulled)), opts).unwrap();
    assert!(matches!(dec.next_row(), Err(Error::LimitExceeded)));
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
    let opts = DecodeOptions::new(EncodingMode::Group4, 4)
        .with_height(2)
        .with_limits(Some(Limits::new(None, Some(strip.len()))));
    let mut dec = Decoder::new(CountingIter::new(&padded, Rc::clone(&pulled)), opts).unwrap();
    assert!(dec.next_row().unwrap().is_some());
    assert!(dec.next_row().unwrap().is_some());
    assert!(dec.next_row().unwrap().is_none());
    assert!(pulled.get() <= strip.len());
    assert_eq!(dec.bytes_loaded(), pulled.get());

    // 5. Lookahead capped at 1 byte when max_input_bytes = Some(1).
    let pulled = Rc::new(Cell::new(0));
    let opts = DecodeOptions::new(EncodingMode::Group4, 1)
        .with_height(1)
        .with_limits(Some(Limits::new(None, Some(1))));
    // Single white pixel = V(0) = 1 bit (`0x80`).
    let mut dec = Decoder::new(
        CountingIter::new(&[0x80, 0xFF, 0xFF], Rc::clone(&pulled)),
        opts,
    )
    .unwrap();
    assert_eq!(pulled.get(), 1);
    let row = dec.next_row().unwrap().expect("row 0");
    assert!(row.transitions().is_empty());
    assert!(dec.next_row().unwrap().is_none());
    assert_eq!(pulled.get(), 1);

    // 6. Exact max_pixels with Termination::Marker succeeds on G4 with EOFB, while max_pixels-1
    // rejects row 1 before committing.
    let g4_2rows = encode_g4_rows(&[vec![Color::White; 4], vec![Color::Black; 4]], 4, true);
    let exact =
        DecodeOptions::new(EncodingMode::Group4, 4).with_limits(Some(Limits::new(Some(8), None)));
    let mut rows = Vec::new();
    decode(g4_2rows.iter().copied(), exact, |t| rows.push(t.to_vec())).unwrap();
    assert_eq!(rows, vec![vec![], vec![0]]);

    let short =
        DecodeOptions::new(EncodingMode::Group4, 4).with_limits(Some(Limits::new(Some(7), None)));
    let mut dec = Decoder::new(g4_2rows.iter().copied().map(Ok::<u8, Infallible>), short).unwrap();
    assert!(dec.next_row().unwrap().is_some());
    assert!(matches!(dec.next_row(), Err(Error::LimitExceeded)));
    assert_eq!(dec.lines_decoded(), 1);
}

#[test]
fn mid_read_io_errors_are_preserved() {
    // 1. Constructor initial fill error (G4).
    let pulled = Rc::new(Cell::new(0));
    let res = Decoder::new(
        CountingIter::with_error_at(&[0x80, 0x00], Rc::clone(&pulled), 0, 11),
        DecodeOptions::new(EncodingMode::Group4, 8),
    );
    assert!(matches!(res, Err(Error::Reader(IoErr(11)))));

    // 2. Initial skip_to_eol error (G3 1D).
    let pulled = Rc::new(Cell::new(0));
    let mut dec = Decoder::new(
        CountingIter::with_error_at(&[0x00, 0x00, 0x00, 0x10], Rc::clone(&pulled), 2, 22),
        DecodeOptions::new(EncodingMode::Group3_1D, 8),
    )
    .unwrap();
    assert!(matches!(dec.next_row(), Err(Error::Reader(IoErr(22)))));

    // 3. Mid-row G4 error inside maps::mode / maps::white/black lookup.
    let g4 = read_hex_fixture("go/bw-gopher-g4.raw.hex");
    let g3 = read_hex_fixture("go/bw-gopher-g3.raw.hex");
    let pulled = Rc::new(Cell::new(0));
    let mut dec = Decoder::new(
        CountingIter::with_error_at(&g4, Rc::clone(&pulled), 10, 33),
        DecodeOptions::new(EncodingMode::Group4, 153),
    )
    .unwrap();
    let mut saw = None;
    loop {
        match dec.next_row() {
            Ok(Some(_)) => {}
            Ok(None) => break,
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
        DecodeOptions::new(EncodingMode::Group3_1D, 153),
    )
    .unwrap();
    let mut saw = None;
    loop {
        match dec.next_row() {
            Ok(Some(_)) => {}
            Ok(None) => break,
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
        DecodeOptions::new(EncodingMode::Group3_1D, 8),
    )
    .unwrap();
    assert!(dec.next_row().unwrap().is_some());
    assert_eq!(dec.lines_decoded(), 1);
    assert!(matches!(dec.next_row(), Err(Error::Reader(IoErr(55)))));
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
            DecodeOptions::new(EncodingMode::Group3_1D, 8),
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
            DecodeOptions::new(EncodingMode::Group3_1D, 8),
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
            DecodeOptions::new(EncodingMode::Group3_1D, 8),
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
    let opts = DecodeOptions::new(EncodingMode::Group4, width).with_limits(None);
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
            DecodeOptions::new(EncodingMode::Group4, 24),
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
            DecodeOptions::new(EncodingMode::Group4, 8),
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
            DecodeOptions::new(EncodingMode::Group3_2D, 16),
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
        DecodeOptions::new(EncodingMode::Group4, 16),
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
    let opts = DecodeOptions::new(EncodingMode::Group4, 153)
        .with_msb_first(false)
        .with_black_is_1(true);
    let (_, hash) = decode_pbm_sha256(&g4_lsb, opts);
    assert_eq!(hash, BW_GOPHER_PBM_SHA256);

    let g3_lsb: Vec<u8> = g3.iter().map(|b| b.reverse_bits()).collect();
    let opts = DecodeOptions::new(EncodingMode::Group3_1D, 153)
        .with_msb_first(false)
        .with_black_is_1(true);
    let (_, hash) = decode_pbm_sha256(&g3_lsb, opts);
    assert_eq!(hash, BW_GOPHER_PBM_SHA256);

    let g3_2d_lsb: Vec<u8> = g3_2d.iter().map(|b| b.reverse_bits()).collect();
    let opts = DecodeOptions::new(EncodingMode::Group3_2D, 176)
        .with_height(8)
        .with_msb_first(false)
        .with_black_is_1(true);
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
    let opts = DecodeOptions::new(EncodingMode::Group3_1D, 36).with_byte_aligned(true);
    let mut lines = Vec::new();
    decode(pdf_aligned.iter().copied(), opts, |t| {
        assert_canonical(t, 36);
        lines.push(t.to_vec());
    })
    .unwrap();
    assert_eq!(lines, vec![vec![22], vec![29]]);

    // 3. TIFF T4Options bit 2 (FILLBITS: fill zeros BEFORE EOL so EOL lands on byte boundary)
    // works identically with byte_aligned = true and false.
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
        let opts = DecodeOptions::new(EncodingMode::Group3_1D, 8).with_byte_aligned(aligned);
        let mut lines = Vec::new();
        decode(fillbits_g3.iter().copied(), opts, |t| {
            lines.push(t.to_vec())
        })
        .unwrap();
        assert_eq!(lines, vec![vec![4]]);
    }
}

#[test]
fn eof_budget_probe_does_not_drop_extra_byte_and_report_clean_eof() {
    // 1-row G4 stream: V(0) (1 bit '1') + 7 zero pad bits = 1 byte (0x80),
    // followed by 1 extra byte (0x80) that sits past max_input_bytes = 1.
    // With byte_aligned = true and allow_eof = true, prepare_g4_row
    // calls at_clean_eof() both before and after align_to_byte(). The second
    // check must NOT probe again and falsely report clean End.
    let mut w = VecWriter::new();
    w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap(); // 1 bit -> 0x80
    w.pad();
    w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap(); // 2nd byte
    w.pad();
    let data = w.finish();
    assert_eq!(data.len(), 2);

    let opts = DecodeOptions::new(EncodingMode::Group4, 8)
        .with_byte_aligned(true)
        .with_allow_eof(true)
        .with_limits(Some(Limits::new(Some(1024), Some(1))));

    let mut dec = Decoder::new(data.iter().copied().map(Ok::<u8, ()>), opts).unwrap();
    assert!(dec.next_row().unwrap().is_some());
    // Second next_row hits max_input_bytes = 1 with 1 unread byte remaining:
    // must return LimitExceeded, never a false None.
    assert!(matches!(dec.next_row(), Err(Error::LimitExceeded)));
}

#[test]
fn split_g4_eofb_does_not_prefetch_past_marker() {
    struct FailingAfter {
        bytes: Vec<u8>,
        pos: usize,
    }
    impl Iterator for FailingAfter {
        type Item = Result<u8, &'static str>;
        fn next(&mut self) -> Option<Self::Item> {
            if self.pos < self.bytes.len() {
                let b = self.bytes[self.pos];
                self.pos += 1;
                Some(Ok(b))
            } else {
                Some(Err("prefetched past EOFB"))
            }
        }
    }

    // Case 1: Group 4 with end_of_line = true. Row 0 = EOL + V(0), then EOFB (24 bits).
    // Place FailingAfter immediately at the end of the EOFB bytes.
    for extra_fill in 0..8u8 {
        let mut w = VecWriter::new();
        w.write(EDFB_HALF).unwrap();
        w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
        if extra_fill > 0 {
            w.write(Bits {
                data: 0,
                len: extra_fill,
            })
            .unwrap();
        }
        w.write(EDFB_HALF).unwrap();
        w.write(EDFB_HALF).unwrap();
        let bytes = w.finish();
        let expected_len = bytes.len();

        let opts = DecodeOptions::new(EncodingMode::Group4, 8).with_end_of_line(true);
        let mut dec = Decoder::new(FailingAfter { bytes, pos: 0 }, opts).unwrap();
        assert!(dec.next_row().unwrap().is_some());
        assert!(dec.next_row().unwrap().is_none());
        assert_eq!(dec.bytes_loaded(), expected_len);
    }

    // Case 2: Group 4 with end_of_line = false and fill-padded EOFB (extra zero
    // bits before first EOL so the fast 24-bit peek falls back to skip_to_eol).
    for extra_fill in 1..8u8 {
        let mut w = VecWriter::new();
        w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
        w.write(Bits {
            data: 0,
            len: extra_fill,
        })
        .unwrap();
        w.write(EDFB_HALF).unwrap();
        w.write(EDFB_HALF).unwrap();
        let bytes = w.finish();
        let expected_len = bytes.len();

        let opts = DecodeOptions::new(EncodingMode::Group4, 8);
        let mut dec = Decoder::new(FailingAfter { bytes, pos: 0 }, opts).unwrap();
        assert!(dec.next_row().unwrap().is_some());
        assert!(dec.next_row().unwrap().is_none());
        assert_eq!(dec.bytes_loaded(), expected_len);
    }
}

#[test]
fn dense_reference_horizontal_jump_matches_expected() {
    // Dense alternating reference row (10,000 transitions), followed by a 2D row
    // that skips 9,990 pixels in a single Horizontal mode and finishes with V(0)s.
    let width = 10_000u32;
    let mut w = VecWriter::new();
    // Row 0: 5,000 Horizontal pairs of (white=1, black=1) -> transitions 1,2,3,...,9999.
    for _ in 0..(width / 2) {
        w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
        write_run(&mut w, Color::White, 1);
        write_run(&mut w, Color::Black, 1);
    }
    // Row 1: Horizontal (white=9990, black=2) -> edges 9990, 9992; then V(0)s for
    // 9993..9999 and width.
    w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
    write_run(&mut w, Color::White, 9_990);
    write_run(&mut w, Color::Black, 2);
    for _ in 0..8 {
        w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
    }
    let data = w.finish();

    let opts = DecodeOptions::new(EncodingMode::Group4, width).with_height(2);
    let mut rows = Vec::new();
    decode(data.iter().copied(), opts, |t| {
        assert_canonical(t, width);
        rows.push(t.to_vec());
    })
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].len(), 9_999);
    assert_eq!(
        rows[1],
        vec![9_990, 9_992, 9_993, 9_994, 9_995, 9_996, 9_997, 9_998, 9_999]
    );
}

#[test]
fn overwide_makeup_chain_rejects_immediately() {
    // 10,000 copies of White make-up 64 on a 16-pixel-wide 1D row must fail
    // immediately on the first make-up code, without reading the remaining bytes.
    let mut w = VecWriter::new();
    let w64 = white::encode(64).unwrap();
    for _ in 0..10_000 {
        w.write(w64).unwrap();
    }
    let data = w.finish();

    let opts = DecodeOptions::new(EncodingMode::Group3_1D, 16)
        .with_height(1)
        .with_end_of_line(false);
    let mut dec = Decoder::new(data.iter().copied().map(Ok::<u8, ()>), opts).unwrap();
    assert!(matches!(dec.next_row(), Err(Error::Invalid)));
    assert!(
        dec.bytes_loaded() <= 4,
        "overwide 1D make-up chain loaded {} bytes",
        dec.bytes_loaded()
    );

    // Same for 2D Horizontal mode (both white and black make-up chains).
    let mut w = VecWriter::new();
    w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
    for _ in 0..10_000 {
        w.write(w64).unwrap();
    }
    let data = w.finish();
    let opts = DecodeOptions::new(EncodingMode::Group4, 16).with_height(1);
    let mut dec = Decoder::new(data.iter().copied().map(Ok::<u8, ()>), opts).unwrap();
    assert!(matches!(dec.next_row(), Err(Error::Invalid)));
    assert!(
        dec.bytes_loaded() <= 4,
        "overwide 2D H white make-up chain loaded {} bytes",
        dec.bytes_loaded()
    );

    let mut w = VecWriter::new();
    w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
    w.write(white::encode(8).unwrap()).unwrap();
    let b64 = black::encode(64).unwrap();
    for _ in 0..10_000 {
        w.write(b64).unwrap();
    }
    let data = w.finish();
    let opts = DecodeOptions::new(EncodingMode::Group4, 16).with_height(1);
    let mut dec = Decoder::new(data.iter().copied().map(Ok::<u8, ()>), opts).unwrap();
    assert!(matches!(dec.next_row(), Err(Error::Invalid)));
    assert!(
        dec.bytes_loaded() <= 6,
        "overwide 2D H black make-up chain loaded {} bytes",
        dec.bytes_loaded()
    );
}

#[test]
fn markerless_final_row_respects_16bit_lookahead() {
    struct FailAt {
        bytes: Vec<u8>,
        pos: usize,
    }
    impl Iterator for FailAt {
        type Item = Result<u8, &'static str>;
        fn next(&mut self) -> Option<Self::Item> {
            if self.pos < self.bytes.len() {
                let b = self.bytes[self.pos];
                self.pos += 1;
                Some(Ok(b))
            } else {
                Some(Err("over-prefetched past 16-bit window"))
            }
        }
    }

    // 2 rows of 8px G4, markerless (Termination::Height(2)).
    // Row 0 = H(4, 4) -> 10 bits; Row 1 = V(0), V(0) -> 2 bits (total 12 bits = 2 bytes).
    // Provide 2 trailing slack bytes (4 bytes total = 32 bits) before FailAt fires.
    // After bit 10, 16-bit lookahead fills to 22 bits (4 bytes) and stops; a 24-bit
    // refill would pull byte 4 and trigger FailAt.
    let mut w = VecWriter::new();
    w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap(); // 3 bits
    write_run(&mut w, Color::White, 4); // 4 bits -> 7
    write_run(&mut w, Color::Black, 4); // 3 bits -> 10
    w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap(); // 11
    w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap(); // 12
    let mut bytes = w.finish();
    assert_eq!(bytes.len(), 2);
    bytes.extend_from_slice(&[0x00, 0x00]); // 16-bit lookahead slack, no 5th byte allowed

    let opts = DecodeOptions::new(EncodingMode::Group4, 8).with_height(2);
    let mut dec = Decoder::new(FailAt { bytes, pos: 0 }, opts).unwrap();
    assert_eq!(dec.next_row().unwrap().unwrap().transitions(), &[4]);
    assert_eq!(dec.next_row().unwrap().unwrap().transitions(), &[4]);
    assert!(dec.next_row().unwrap().is_none());
}

#[test]
fn from_slice_and_decode_slice_match_iterator_across_modes_and_limits() {
    // 1. Parity across G4, G3 1D, G3 2D, and LSB FillOrder=2 (including >8-byte bulk refills).
    let g4 = read_hex_fixture("go/bw-gopher-g4.raw.hex");
    let g3 = read_hex_fixture("go/bw-gopher-g3.raw.hex");
    let g3_2d = read_hex_fixture("tiff/libtiff-g3-2d-176x8.raw.hex");
    let g4_lsb: Vec<u8> = g4.iter().map(|b| b.reverse_bits()).collect();

    let cases = vec![
        (g4.clone(), DecodeOptions::new(EncodingMode::Group4, 153)),
        (g3.clone(), DecodeOptions::new(EncodingMode::Group3_1D, 153)),
        (
            g3_2d.clone(),
            DecodeOptions::tiff_group3(176, 8, 1).unwrap(),
        ),
        (
            g4_lsb,
            DecodeOptions::new(EncodingMode::Group4, 153).with_msb_first(false),
        ),
    ];

    for (data, opts) in cases {
        let mut iter_rows = Vec::new();
        let mut iter_dec =
            Decoder::new(data.iter().copied().map(Ok::<u8, Infallible>), opts.clone()).unwrap();
        while let Some(row) = iter_dec.next_row().unwrap() {
            iter_rows.push(row.transitions().to_vec());
        }

        let mut slice_rows = Vec::new();
        let mut slice_dec = Decoder::from_slice(&data, opts.clone()).unwrap();
        while let Some(row) = slice_dec.next_row().unwrap() {
            slice_rows.push(row.transitions().to_vec());
        }
        assert_eq!(slice_rows, iter_rows);
        assert_eq!(slice_dec.bytes_used(), iter_dec.bytes_used());

        let mut cb_rows = Vec::new();
        decode_slice(&data, opts, |t| cb_rows.push(t.to_vec())).unwrap();
        assert_eq!(cb_rows, iter_rows);
    }

    // 2. Exact bytes_used() with trailing garbage past EOFB on a >8-byte slice.
    let mut with_trailer = g4.clone();
    with_trailer.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF, 0x11, 0x22, 0x33, 0x44]);
    let mut dec = Decoder::from_slice(&with_trailer, DecodeOptions::pdf(-1, 153)).unwrap();
    let mut rows = 0;
    while dec.next_row().unwrap().is_some() {
        rows += 1;
    }
    assert_eq!(rows, 55);
    assert_eq!(dec.bytes_used(), g4.len());

    // 3. Strict max_input_bytes enforcement on SliceInput (allow_eof = false).
    let opts =
        DecodeOptions::new(EncodingMode::Group4, 153).with_limits(Some(Limits::new(None, Some(8))));
    let mut dec = Decoder::from_slice(&g4, opts).unwrap();
    let mut saw_limit = false;
    loop {
        match dec.next_row() {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(Error::LimitExceeded) => {
                saw_limit = true;
                break;
            }
            Err(other) => panic!("unexpected error: {:?}", other),
        }
    }
    assert!(saw_limit);
    assert!(dec.bytes_loaded() <= 8);

    // 4. Short (<8 byte) slices work identically without panics.
    let short_strip = [0x0A, 0xE0];
    let mut short_rows = Vec::new();
    decode_slice(&short_strip, DecodeOptions::tiff_group4(4, 2), |t| {
        short_rows.push(t.to_vec())
    })
    .unwrap();
    assert_eq!(short_rows, vec![vec![2], vec![3]]);

    // 5. StopCheck fires immediately before reading bytes.
    let stop_opts =
        DecodeOptions::pdf(-1, 153).with_stop(StopCheck::new(|| Err(StopReason::Cancelled)));
    assert!(matches!(
        Decoder::from_slice(&g4, stop_opts),
        Err(Error::Stopped(StopReason::Cancelled))
    ));
}

#[test]
fn eof_budget_probe_does_not_inflate_bytes_used() {
    // 1-row G4 stream: V(0) (1 bit '1') + 7 zero pad bits = 1 byte (0x80),
    // followed by 1 extra byte past max_input_bytes = 1.
    let mut w = VecWriter::new();
    w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
    w.pad();
    w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
    w.pad();
    let data = w.finish();
    assert_eq!(data.len(), 2);

    let opts = DecodeOptions::new(EncodingMode::Group4, 8)
        .with_byte_aligned(true)
        .with_allow_eof(true)
        .with_limits(Some(Limits::new(Some(1024), Some(1))));

    for use_slice in [false, true] {
        let (is_limit, loaded, used) = if use_slice {
            let mut dec = Decoder::from_slice(&data, opts.clone()).unwrap();
            assert!(dec.next_row().unwrap().is_some());
            let is_limit = matches!(dec.next_row(), Err(Error::LimitExceeded));
            (is_limit, dec.bytes_loaded(), dec.bytes_used())
        } else {
            let mut dec =
                Decoder::new(data.iter().copied().map(Ok::<u8, Infallible>), opts.clone()).unwrap();
            assert!(dec.next_row().unwrap().is_some());
            let is_limit = matches!(dec.next_row(), Err(Error::LimitExceeded));
            (is_limit, dec.bytes_loaded(), dec.bytes_used())
        };
        assert!(is_limit);
        assert_eq!(loaded, 2);
        assert!(used <= 1, "bytes_used={} exceeded max_input_bytes=1", used);
    }
}

#[test]
fn truncated_eol_prefix_at_budget_returns_limit_exceeded() {
    // 1D row: 6-bit white(10) = `001110`, followed by 10 zero bits (total 16 bits = 2 bytes),
    // followed by a 3rd byte (0x01) beyond max_input_bytes = 2.
    // After decoding white(10), 10 zero bits remain (`valid == 10`, in `9..=11`).
    // With max_input_bytes = Some(2), truncation must classify as LimitExceeded;
    // at genuine EOF (2-byte slice, no byte limit), it must classify as Invalid.
    let mut w = VecWriter::new();
    w.write(white::encode(10).unwrap()).unwrap(); // 6 bits
    w.write(Bits { data: 0, len: 10 }).unwrap(); // 10 zeros -> 16 bits = 2 bytes
    w.write(Bits { data: 0x01, len: 8 }).unwrap(); // 3rd byte
    let data = w.finish();
    assert_eq!(data.len(), 3);

    let budget_opts = DecodeOptions::new(EncodingMode::Group3_1D, 16)
        .with_height(1)
        .with_end_of_line(false)
        .with_limits(Some(Limits::new(None, Some(2))));

    let mut iter_dec = Decoder::new(
        data.iter().copied().map(Ok::<u8, Infallible>),
        budget_opts.clone(),
    )
    .unwrap();
    assert!(matches!(iter_dec.next_row(), Err(Error::LimitExceeded)));

    let mut slice_dec = Decoder::from_slice(&data, budget_opts).unwrap();
    assert!(matches!(slice_dec.next_row(), Err(Error::LimitExceeded)));

    // Same 2 bytes at genuine EOF (no byte limit) -> Error::Invalid.
    let eof_opts = DecodeOptions::new(EncodingMode::Group3_1D, 16)
        .with_height(1)
        .with_end_of_line(false);
    let mut eof_dec = Decoder::from_slice(&data[..2], eof_opts).unwrap();
    assert!(matches!(eof_dec.next_row(), Err(Error::Invalid)));
}

#[test]
fn from_slice_checked_mode_honors_exact_stop_and_budget_with_bulk_refill() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    // Build a >12 KiB G4 stream so Checked-mode 64-bit bulk refills cross
    // multiple 4,096-byte StopCheck boundaries.
    let width = 512u32;
    let rows = 300u32;
    let mut enc = fax::encoder::Encoder::new(VecWriter::new());
    for y in 0..rows {
        let line = (0..width).map(|x| {
            if ((x / 2 + y * 5) % 11) < 4 {
                Color::Black
            } else {
                Color::White
            }
        });
        enc.encode_line(line, width).unwrap();
    }
    let stream = enc.finish().unwrap().finish();
    assert!(
        stream.len() > 10_000,
        "expected >10 KiB stream, got {}",
        stream.len()
    );

    // 1. Exact parity with both StopCheck (non-firing) and exact max_input_bytes.
    for msb_first in [true, false] {
        let data: Vec<u8> = if msb_first {
            stream.clone()
        } else {
            stream.iter().map(|b| b.reverse_bits()).collect()
        };
        let flag = Arc::new(AtomicBool::new(false));
        let opts = DecodeOptions::new(EncodingMode::Group4, width)
            .with_msb_first(msb_first)
            .with_limits(Some(Limits::new(None, Some(data.len()))))
            .with_stop(StopCheck::from_atomic(flag));

        let mut iter_dec =
            Decoder::new(data.iter().copied().map(Ok::<u8, Infallible>), opts.clone()).unwrap();
        let mut slice_dec = Decoder::from_slice(&data, opts).unwrap();
        let mut count = 0u32;
        loop {
            let a = iter_dec
                .next_row()
                .unwrap()
                .map(|r| r.transitions().to_vec());
            let b = slice_dec
                .next_row()
                .unwrap()
                .map(|r| r.transitions().to_vec());
            assert_eq!(a, b);
            if a.is_none() {
                break;
            }
            count += 1;
        }
        assert_eq!(count, rows);
        assert_eq!(slice_dec.bytes_used(), iter_dec.bytes_used());
        assert_eq!(slice_dec.bytes_used(), data.len());
    }

    // 2. Mid-row StopCheck on a huge single 1D row fires at exact byte 4,096
    //    even with Checked-mode 64-bit bulk refills enabled.
    let huge_1d = vec![0xFFu8; 16_384];
    let checks = Arc::new(AtomicUsize::new(0));
    let checks_cb = Arc::clone(&checks);
    // Call 0 = Decoder::from_slice, call 1 = next_row(), call 2 = byte 4,096.
    let opts = DecodeOptions::new(EncodingMode::Group3_1D, 1_000_000)
        .with_height(1)
        .with_end_of_line(false)
        .with_stop(StopCheck::new(move || {
            if checks_cb.fetch_add(1, Ordering::Relaxed) >= 2 {
                Err(StopReason::Cancelled)
            } else {
                Ok(())
            }
        }));
    let mut dec = Decoder::from_slice(&huge_1d, opts).unwrap();
    assert!(matches!(
        dec.next_row(),
        Err(Error::Stopped(StopReason::Cancelled))
    ));
    assert_eq!(dec.bytes_loaded(), 4096);
}

#[test]
fn row_api_and_tail_bits_policy() {
    // 4-pixel G4 stream: row 0 = [W, W, B, B] (&[2]), row 1 = [W, W, W, W] (&[]).
    let mut w = VecWriter::new();
    w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
    write_run(&mut w, Color::White, 2);
    write_run(&mut w, Color::Black, 2);
    w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
    write_run(&mut w, Color::White, 4);
    write_run(&mut w, Color::Black, 0);
    w.write(EDFB_HALF).unwrap();
    w.write(EDFB_HALF).unwrap();
    let stream = w.finish();

    for (black_is_1, tail_bits, exp_row0, exp_row1) in [
        (false, TailBits::White, 0b1100_1111u8, 0b1111_1111u8),
        (false, TailBits::Zero, 0b1100_0000u8, 0b1111_0000u8),
        (true, TailBits::White, 0b0011_0000u8, 0b0000_0000u8),
        (true, TailBits::Zero, 0b0011_0000u8, 0b0000_0000u8),
    ] {
        let opts = DecodeOptions::pdf(-1, 4)
            .with_black_is_1(black_is_1)
            .with_tail_bits(tail_bits);
        assert_eq!(opts.packed_row_len(), 1);
        let mut dec = Decoder::from_slice(&stream, opts).unwrap();
        assert_eq!(dec.packed_row_len(), 1);
        let mut buf = [0xAAu8; 2];

        let r0 = dec.next_row().unwrap().expect("row 0");
        assert_eq!(r0.index(), 0);
        assert_eq!(r0.width(), 4);
        assert_eq!(r0.packed_len(), 1);
        assert_eq!(r0.transitions(), &[2]);
        assert_eq!(
            r0.pels().collect::<Vec<_>>(),
            vec![Color::White, Color::White, Color::Black, Color::Black]
        );
        r0.pack(&mut buf);
        assert_eq!(buf, [exp_row0, 0xAA]);

        let r1 = dec.next_row().unwrap().expect("row 1");
        assert_eq!(r1.index(), 1);
        assert_eq!(r1.transitions(), &[] as &[u32]);
        r1.pack(&mut buf);
        assert_eq!(buf, [exp_row1, 0xAA]);

        assert!(dec.next_row().unwrap().is_none());

        // Verify standalone pack_row_with_tail matches for all widths 1..=17.
        for width in 1u32..=17 {
            let len = ((u64::from(width) + 7) / 8) as usize;
            let mut out = vec![0xAAu8; len];
            pack_row_with_tail(&[], width, black_is_1, tail_bits, &mut out);
            let white_bit = u8::from(!black_is_1);
            let tail_bit = match tail_bits {
                TailBits::White => white_bit,
                TailBits::Zero => 0,
                _ => unreachable!(),
            };
            for x in 0..(width as usize) {
                let bit = (out[x >> 3] >> (7 - (x & 7))) & 1;
                assert_eq!(bit, white_bit);
            }
            for x in (width as usize)..(len * 8) {
                let bit = (out[x >> 3] >> (7 - (x & 7))) & 1;
                assert_eq!(bit, tail_bit);
            }
        }
    }
}

#[test]
fn zero_run_and_pass_vertical_equality_match_libtiff_oracles() {
    // All 8 fixtures below were cross-checked bit-for-bit against libtiff 4.7.0
    // (TIFF WhiteIsZero 1-bit packed output, 0 = white, 1 = black).
    struct OracleCase<'a> {
        name: &'a str,
        strip: &'a [u8],
        width: u32,
        expected_packed: &'a [u8],
        expected_rows: &'a [&'a [u32]],
    }
    let oracle_cases: &[OracleCase<'_>] = &[
        // 1. Grana 8x1 witness: leading H(white=0, black=0) + V(0) + EOFB.
        OracleCase {
            name: "grana_8x1",
            strip: &[0x26, 0xA1, 0xBC, 0x00, 0x40, 0x04],
            width: 8,
            expected_packed: &[0x00],
            expected_rows: &[&[]],
        },
        // 2. Pass-then-Vertical equality (width 8): Pass moves a0 = b2 = 2
        //    without emitting a transition; V(-2) against b1 = 4 lands at
        //    a1 = 2 == a0 as a normal visible transition (verified against
        //    both libtiff 4.7.0 and Go golang.org/x/image@v0.48.0/ccitt).
        OracleCase {
            name: "pass_then_vertical_eq",
            strip: &[0x23, 0xA2, 0xEC, 0x42, 0x80, 0x08, 0x00, 0x80],
            width: 8,
            expected_packed: &[0x4F, 0x3F],
            expected_rows: &[&[1, 2, 4], &[2]],
        },
        // 3. Leading H(0, 0) + H(4, 2), followed by Pass skipping internal [0, 0].
        OracleCase {
            name: "leading_h00_pass",
            strip: &[0x26, 0xA1, 0xB9, 0xBE, 0x3C, 0x00, 0x40, 0x04],
            width: 8,
            expected_packed: &[0x0C, 0x0C],
            expected_rows: &[&[4, 6], &[4, 6]],
        },
        // 4. Leading H(0, 0) + H(4, 2), followed by V(0) at start_of_row
        //    (must not batch across internal [0, 0]).
        OracleCase {
            name: "leading_h00_v0",
            strip: &[0x26, 0xA1, 0xB9, 0xBF, 0xC0, 0x04, 0x00, 0x40],
            width: 8,
            expected_packed: &[0x0C, 0xFC],
            expected_rows: &[&[4, 6], &[0, 6]],
        },
        // 5. AccuSoft ImageGear patterns: Row 0 has V(-1) zero-length flip at
        //    a0 = width - 1 = 7 (`[0, 2, 4, 7, 7]` -> canonical `[0, 2, 4]`);
        //    Row 1 has V(0) -> 0 followed by H(black=0, white=4) (`[0, 0, 4, 7]`
        //    -> canonical `[4, 7]`).
        OracleCase {
            name: "accusoft_v_minus1_and_h0n",
            strip: &[0x26, 0xB9, 0x79, 0x64, 0x37, 0xBC, 0x00, 0x40, 0x04],
            width: 8,
            expected_packed: &[0xCF, 0x0E],
            expected_rows: &[&[0, 2, 4], &[4, 7]],
        },
        // 6. Pass landing at a0 = 0 over leading [0, 0] with empty `current`,
        //    followed by V(-2) against b1 = 2 -> a1 = 0 (visible black start
        //    at 0, not a duplicate pair).
        OracleCase {
            name: "pass_to_zero_then_v_zero",
            strip: &[0x26, 0xA1, 0xB9, 0x7E, 0x21, 0x60, 0x02, 0x00, 0x20],
            width: 8,
            expected_packed: &[0x30, 0xF0],
            expected_rows: &[&[2, 4], &[0, 4]],
        },
        // 7. Contrasting already-[0] case: Row 0 = [0, 2]; Row 1 does V(0) -> 0
        //    (`current = [0]`), then V(-2) against b1 = 2 -> a1 = 0 (duplicate
        //    `[0, 0]` flips back to white -> canonical `[]`).
        OracleCase {
            name: "already_zero_then_v_zero_dup",
            strip: &[0x26, 0xBE, 0x14, 0x00, 0x40, 0x04],
            width: 8,
            expected_packed: &[0xC0, 0x00],
            expected_rows: &[&[0, 2], &[]],
        },
        // 8. LibTIFF run-based reference-line parity after a `[58, 58]` duplicate
        //    pair (width 59): Row 0 = V(-1)->58, V(-1)->58, V(0)->59 (canonical `[]`,
        //    internal ref `[58, 58]`); Row 1 = V(0)->58, V(0)->59 => `[58]`
        //    (matches libtiff 4.7.0 bit-for-bit).
        OracleCase {
            name: "libtiff_ref_line_after_dup_pair",
            strip: &[0x4B, 0x80],
            width: 59,
            expected_packed: &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x20],
            expected_rows: &[&[], &[58]],
        },
    ];

    for case in oracle_cases {
        let OracleCase {
            name,
            strip,
            width,
            expected_packed,
            expected_rows,
        } = *case;
        let height = expected_rows.len() as u32;
        let opts = DecodeOptions::tiff_group4(width, height);

        // Verify SliceDecoder (64-bit bulk refill) matches libtiff packed output
        // and yields strictly canonical transitions with matching row indices.
        let mut sdec: SliceDecoder<'_> = Decoder::from_slice(strip, opts.clone()).unwrap();
        let mut slice_packed = Vec::new();
        let mut slice_rows = Vec::new();
        let mut buf = vec![0u8; sdec.packed_row_len()];
        while let Some(row) = sdec.next_row().unwrap() {
            assert_eq!(row.index(), slice_rows.len() as u32, "{}", name);
            assert_canonical(row.transitions(), width);
            row.pack(&mut buf);
            slice_packed.extend_from_slice(&buf);
            slice_rows.push(row.transitions().to_vec());
        }
        assert_eq!(slice_packed, expected_packed, "{}: packed vs libtiff", name);
        let exp: Vec<Vec<u32>> = expected_rows.iter().map(|r| r.to_vec()).collect();
        assert_eq!(slice_rows, exp, "{}: transitions", name);

        // Verify iterator Decoder::new matches SliceDecoder identically.
        let mut idec = Decoder::new(strip.iter().copied().map(Ok::<u8, Infallible>), opts).unwrap();
        let mut iter_rows = Vec::new();
        while let Some(row) = idec.next_row().unwrap() {
            iter_rows.push(row.transitions().to_vec());
        }
        assert_eq!(iter_rows, exp, "{}: iterator parity", name);
    }

    // Leading H(0, 0) is only allowed at start_of_row: a second H(0, 0) mid-row is rejected.
    let mut w = VecWriter::new();
    w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
    write_run(&mut w, Color::White, 0);
    write_run(&mut w, Color::Black, 0);
    w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
    write_run(&mut w, Color::White, 0);
    write_run(&mut w, Color::Black, 0);
    w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
    w.write(EDFB_HALF).unwrap();
    w.write(EDFB_HALF).unwrap();
    assert_eq!(
        decode_slice(
            &w.finish(),
            DecodeOptions::new(EncodingMode::Group4, 8),
            |_| {}
        ),
        Err(Error::Invalid)
    );

    // Repeated zero-length vertical flips at the same coordinate (`[x, x, x]`)
    // remain strictly rejected (both at nonzero x and at x = 0) so row steps stay O(width).
    let mut w = VecWriter::new();
    w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
    write_run(&mut w, Color::White, 4);
    write_run(&mut w, Color::Black, 3); // a2=7
    w.write(mode::encode(Mode::Vertical(-1)).unwrap()).unwrap(); // 7 (1st flip)
    w.write(mode::encode(Mode::Vertical(-1)).unwrap()).unwrap(); // 7 (2nd flip -> Invalid)
    w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
    w.write(EDFB_HALF).unwrap();
    w.write(EDFB_HALF).unwrap();
    assert_eq!(
        decode_slice(
            &w.finish(),
            DecodeOptions::new(EncodingMode::Group4, 8),
            |_| {}
        ),
        Err(Error::Invalid)
    );

    // Same triple-zero rejection at x = 0:
    // Row 0 = [0, 1, 2, 4] (idx 0=0 B, idx 1=1 W, idx 2=2 B);
    // Row 1 = V(0)->0, V(-1)->0 (1st flip), V(-2)->0 (2nd flip -> Invalid).
    let mut w = VecWriter::new();
    w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
    write_run(&mut w, Color::White, 0);
    write_run(&mut w, Color::Black, 1);
    w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
    write_run(&mut w, Color::White, 1);
    write_run(&mut w, Color::Black, 2);
    w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
    w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
    w.write(mode::encode(Mode::Vertical(-1)).unwrap()).unwrap();
    w.write(mode::encode(Mode::Vertical(-2)).unwrap()).unwrap();
    w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
    w.write(EDFB_HALF).unwrap();
    w.write(EDFB_HALF).unwrap();
    assert_eq!(
        decode_slice(
            &w.finish(),
            DecodeOptions::new(EncodingMode::Group4, 8),
            |_| {}
        ),
        Err(Error::Invalid)
    );
}

#[test]
fn error_default_generic_source_chain_and_terminal_latch() {
    use std::error::Error as StdError;

    // 1. Default generic parameter `Error` == `Error<Infallible>`, plus PartialEq/Eq/Clone.
    let err: Error = Error::Invalid;
    assert_eq!(err.clone(), Error::Invalid);
    assert!(err.source().is_none());
    assert!(Error::<Infallible>::Unsupported.source().is_none());
    assert!(Error::<Infallible>::LimitExceeded.source().is_none());

    // 2. std::error::Error::source() forwards Error::Reader(io_err) and Error::Stopped(reason).
    let io_err = std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pipe closed");
    let reader_err: Error<std::io::Error> = Error::Reader(io_err);
    let src = reader_err.source().expect("Reader must expose source()");
    assert!(src.to_string().contains("pipe closed"));

    let stop_err: Error = Error::Stopped(StopReason::TimedOut);
    let stop_src = stop_err.source().expect("Stopped must expose source()");
    assert_eq!(stop_src.to_string(), "operation timed out");

    // 3. Terminal error latching: once next_row() returns an error, subsequent
    //    calls never emit corrupt rows and preserve last committed row state.
    let g4_2rows = encode_g4_rows(&[vec![Color::White; 4], vec![Color::Black; 4]], 4, true);

    // 3a. LimitExceeded latches as LimitExceeded.
    let opts =
        DecodeOptions::new(EncodingMode::Group4, 4).with_limits(Some(Limits::new(Some(4), None)));
    let mut dec = Decoder::from_slice(&g4_2rows, opts).unwrap();
    assert_eq!(dec.next_row().unwrap().unwrap().index(), 0);
    assert_eq!(dec.next_row().unwrap_err(), Error::LimitExceeded);
    assert_eq!(dec.next_row().unwrap_err(), Error::LimitExceeded);
    assert_eq!(dec.lines_decoded(), 1);

    // 3b. Unsupported latches as Unsupported.
    let mut w = VecWriter::new();
    w.write(mode::encode(Mode::Extension).unwrap()).unwrap();
    w.write(Bits { data: 0, len: 3 }).unwrap();
    let ext = w.finish();
    let mut dec = Decoder::from_slice(&ext, DecodeOptions::new(EncodingMode::Group4, 8)).unwrap();
    assert_eq!(dec.next_row().unwrap_err(), Error::Unsupported);
    assert_eq!(dec.next_row().unwrap_err(), Error::Unsupported);

    // 3c. Mid-row Reader error latches as terminal (never yields bogus row on retry).
    let g4 = read_hex_fixture("go/bw-gopher-g4.raw.hex");
    let pulled = Rc::new(Cell::new(0));
    let mut dec = Decoder::new(
        CountingIter::with_error_at(&g4, Rc::clone(&pulled), 10, 88),
        DecodeOptions::new(EncodingMode::Group4, 153),
    )
    .unwrap();
    let mut hit_reader_err = false;
    while let Some(res) = match dec.next_row() {
        Ok(Some(_)) => Some(Ok(())),
        Ok(None) => None,
        Err(e) => Some(Err(e)),
    } {
        if let Err(e) = res {
            assert_eq!(e, Error::Reader(IoErr(88)));
            hit_reader_err = true;
            break;
        }
    }
    assert!(hit_reader_err);
    let lines_at_err = dec.lines_decoded();
    let last_row = dec.transitions().to_vec();
    assert_eq!(dec.next_row().unwrap_err(), Error::Invalid);
    assert_eq!(dec.lines_decoded(), lines_at_err);
    assert_eq!(dec.transitions(), last_row.as_slice());
}

#[test]
fn byte_budget_truncation_is_reported_as_limit_exceeded_not_invalid() {
    use std::fs;
    use std::path::Path;

    // Real G4 streams whose rows all decode before the cut, so the bytes that
    // the budget removes are the EOFB tail. The buffered remainder is then all
    // zero bits, which used to be decoded as a row and reported as `Invalid`.
    // A byte sitting past `max_input_bytes` means truncation, not damage:
    // `LimitExceeded` is what a caller retries with more input.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("test-files/files");
    for (name, columns) in [("65.fax", 1840u32), ("44.fax", 1984)] {
        let path = dir.join(name);
        let Ok(data) = fs::read(&path) else { continue };
        // Every cut inside the final byte and the seven before it.
        for cut in data.len().saturating_sub(8)..=data.len() {
            let opts = DecodeOptions::new(EncodingMode::Group4, columns)
                .with_allow_eof(true)
                .with_limits(Some(Limits::new(None, Some(cut))));
            let mut rows = 0usize;
            match decode(data.iter().copied(), opts, |_| rows += 1) {
                Ok(_) | Err(Error::LimitExceeded) => {}
                Err(other) => panic!(
                    "{name} cut to {cut} of {} bytes: {other:?} after {rows} rows",
                    data.len()
                ),
            }
        }
    }
}
