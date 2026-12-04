//! ISO 32000-1/2 §7.4.6 (`CCITTFaxDecode` Table 11) and ITU-T T.4/T.6 mode
//! compliance tests: full 19-mode matrix, `EndOfLine`, `EncodedByteAlign`,
//! `EndOfBlock`, `Rows`, `allow_eof`, `BlackIs1`/`pack_row`, chained 2560
//! make-up codes, RTC/EOF boundaries, and exact `bytes_used()` accounting.

mod common;

use common::{
    bits_to_bytes_msb, decode_packed_all, encode_pdf_stream, pack_bits, push_1d_run, push_bits,
    unhex, FailingIter, EOL, MH1, MH2, MMR1, MR2,
};
use fax::decoder::{pels, DecodeStatus};
use fax::maps::EOL as EOL_BITS;
use fax::unified::{decode, pack_row, DecodeOptions, Decoder, EncodingMode, Error, Limits};
use fax::{
    Bits,
    Color::{self, Black, White},
};
use std::cell::Cell;
use std::convert::Infallible;
use std::rc::Rc;

const RAW_19X6_B0: &str = "ca71bfea333f0ff0dfffffff00001faaaabf";
const RAW_19X6_B1: &str = "358e4015ccc0f00f20000000ffffe0555540";

const IMAGE_19X6_ROWS: [&str; 6] = [
    "1100101001110001101", // mixed runs
    "1110101000110011001", // shifted vertical deltas vs row 0
    "0000111111110000110", // starts with black
    "1111111111111111111", // all white
    "0000000000000000000", // all black
    "1010101010101010101", // alternating 1-pel runs
];

#[test]
fn pdf_ccitt_encode_decode_matrix_19x6() {
    let exp_b0 = unhex(RAW_19X6_B0);
    let exp_b1 = unhex(RAW_19X6_B1);
    let rows_colors: Vec<Vec<Color>> = IMAGE_19X6_ROWS
        .iter()
        .map(|s| {
            s.bytes()
                .map(|b| if b == b'1' { White } else { Black })
                .collect()
        })
        .collect();

    let cases: &[(&str, i32, bool, bool, bool, bool, bool)] = &[
        // (name, k, eol, align, fillbits_style, eob, black_is_1)
        ("g4", -1, false, false, false, true, false),
        ("g4_align", -1, false, true, false, true, false),
        ("g4_eol", -1, true, false, false, true, false),
        ("g4_eol_pre_align", -1, true, true, false, true, false),
        ("g4_eol_fillbits", -1, true, true, true, true, false),
        ("g4_no_eob", -1, false, false, false, false, false),
        ("g4_blackis1", -1, false, false, false, true, true),
        ("g3_1d_noeol", 0, false, false, false, true, false),
        ("g3_1d_noeol_align", 0, false, true, false, true, false),
        ("g3_1d_noeol_noeob", 0, false, false, false, false, false),
        ("g3_1d_eol", 0, true, false, false, true, false),
        ("g3_1d_eol_pre_align", 0, true, true, false, true, false),
        ("g3_1d_eol_fillbits", 0, true, true, true, true, false),
        ("g3_1d_eol_noeob", 0, true, false, false, false, false),
        ("g3_2d_eol", 4, true, false, false, true, false),
        ("g3_2d_eol_pre_align", 4, true, true, false, true, false),
        ("g3_2d_eol_fillbits", 4, true, true, true, true, false),
        ("g3_2d_eol_noeob", 4, true, false, false, false, false),
        ("g3_2d_eol_blackis1", 2, true, false, false, true, true),
    ];

    for &(name, k, eol, align, fillbits_style, eob, black_is_1) in cases {
        let data = encode_pdf_stream(&rows_colors, k, eol, align, fillbits_style, eob);
        let expected = if black_is_1 { &exp_b1 } else { &exp_b0 };

        let mut opts = DecodeOptions::pdf(k, 19);
        opts.end_of_line = eol;
        opts.rows_are_byte_aligned = align;
        opts.end_of_block = eob;
        opts.black_is_1 = black_is_1;
        opts.rows = if eob { None } else { Some(6) };

        let (rows, packed) = decode_packed_all(&data, opts.clone());
        assert_eq!(rows, 6, "{}: row count", name);
        assert_eq!(&packed, expected, "{}: packed output mismatch", name);

        if !eob {
            let mut eof_opts = opts.clone();
            eof_opts.rows = None;
            let (r2, p2) = decode_packed_all(&data, eof_opts);
            assert_eq!(r2, 6, "{} (Rows=0 EOF)", name);
            assert_eq!(&p2, expected, "{} (Rows=0 EOF)", name);

            let mut eob_eof_opts = opts;
            eob_eof_opts.end_of_block = true;
            eob_eof_opts.rows = None;
            let (r3, p3) = decode_packed_all(&data, eob_eof_opts);
            assert_eq!(r3, 6, "{} (EOB=true clean EOF)", name);
            assert_eq!(&p3, expected, "{} (EOB=true clean EOF)", name);
        }
    }
}

#[test]
fn pdf_end_of_line_optional_and_required_all_k() {
    let rtc1d = [EOL; 6].concat();
    let rtc2d = [EOL, "1"].repeat(6).concat();
    let exp = vec![vec![2u32], vec![3u32]];

    let g4_with_eols = pack_bits(&[EOL, MMR1, EOL, MR2, EOL, EOL]);
    let g4_bare = pack_bits(&[MMR1, MR2, EOL, EOL]);

    for (eol, data, should_ok) in [
        (true, &g4_with_eols, true),
        (true, &g4_bare, false),
        (false, &g4_with_eols, true),
        (false, &g4_bare, true),
    ] {
        let mut opts = DecodeOptions::pdf(-1, 4);
        opts.end_of_line = eol;
        let mut got = Vec::new();
        let res = decode(data.iter().copied(), opts, |t| got.push(t.to_vec()));
        if should_ok {
            res.unwrap();
            assert_eq!(got, exp, "G4 eol={}", eol);
        } else {
            assert!(matches!(res, Err(Error::Invalid)), "G4 eol={}", eol);
        }
    }

    let g3_with_eols = pack_bits(&[EOL, MH1, EOL, MH2, &rtc1d]);
    let g3_bare_rtc = pack_bits(&[MH1, MH2, &rtc1d]);
    let g3_bare = pack_bits(&[MH1, MH2]);

    for (eol, eob, data, should_ok) in [
        (false, true, &g3_with_eols, true),
        (false, true, &g3_bare_rtc, true),
        (false, false, &g3_with_eols, true),
        (false, false, &g3_bare, true),
        (true, false, &g3_bare, false),
    ] {
        let mut opts = DecodeOptions::pdf(0, 4);
        opts.end_of_line = eol;
        opts.end_of_block = eob;
        opts.rows = Some(2);
        let mut got = Vec::new();
        let res = decode(data.iter().copied(), opts, |t| got.push(t.to_vec()));
        if should_ok {
            res.unwrap();
            assert_eq!(got, exp, "G3 1D eol={} eob={}", eol, eob);
        } else {
            assert!(matches!(res, Err(Error::Invalid)));
        }
    }

    let g3_2d_with_eols = pack_bits(&[EOL, "1", MH1, EOL, "0", MR2, &rtc2d]);
    let g3_2d_bare_tag = pack_bits(&["1", MH1, "0", MR2]);
    for (eob, data) in [(true, &g3_2d_with_eols), (false, &g3_2d_bare_tag)] {
        let mut opts = DecodeOptions::pdf(4, 4);
        opts.end_of_line = false;
        opts.end_of_block = eob;
        opts.rows = Some(2);
        let mut got = Vec::new();
        decode(data.iter().copied(), opts, |t| got.push(t.to_vec())).unwrap();
        assert_eq!(got, exp, "G3 2D eob={}", eob);
    }
}

#[test]
fn pdf_encoded_byte_align_all_k_and_bare_tag_collision() {
    let rtc1d = [EOL; 6].concat();
    let rtc2d = [EOL, "1"].repeat(6).concat();

    let w2b3w3 = "0111101000"; // width=8, 10 bits: W(2), B(3), W(3) -> [2, 5]
    let w8 = "10011"; // width=8, 5 bits: W(8) -> []
    let tiff_fill_2bit = pack_bits(&[
        "0000", EOL, w2b3w3, "00", EOL, w8, "0000000", EOL, "0000", EOL, "0000", EOL, "0000", EOL,
        "0000", EOL, "0000", EOL,
    ]);
    let pdf_pre_eol_0pad = pack_bits(&[EOL, w2b3w3, "00", EOL, w8, "0000000", &rtc1d]);
    let pdf_pre_eol_1pad = pack_bits(&[EOL, w2b3w3, "11", EOL, w8, "1111111", &rtc1d]);

    for (label, data) in [
        ("tiff_fill_2bit", &tiff_fill_2bit),
        ("pdf_pre_eol_0pad", &pdf_pre_eol_0pad),
        ("pdf_pre_eol_1pad", &pdf_pre_eol_1pad),
    ] {
        let mut opts = DecodeOptions::pdf(0, 8);
        opts.end_of_line = true;
        opts.rows_are_byte_aligned = true;
        let mut got = Vec::new();
        decode(data.iter().copied(), opts, |t| got.push(t.to_vec())).unwrap();
        assert_eq!(got, vec![vec![2u32, 5], vec![]], "{}", label);
    }

    let g3_1d_opt = pack_bits(&[EOL, MH1, "000000", EOL, MH2, "00000", &rtc1d]);
    let mut opts = DecodeOptions::pdf(0, 4);
    opts.rows_are_byte_aligned = true;
    let mut got = Vec::new();
    decode(g3_1d_opt.into_iter(), opts, |t| got.push(t.to_vec())).unwrap();
    assert_eq!(got, vec![vec![2u32], vec![3u32]]);

    let g3_2d_opt = pack_bits(&[EOL, "1", MH1, "00000", EOL, "0", MR2, "0000000", &rtc2d]);
    let mut opts = DecodeOptions::pdf(4, 4);
    opts.rows_are_byte_aligned = true;
    let mut got = Vec::new();
    decode(g3_2d_opt.into_iter(), opts, |t| got.push(t.to_vec())).unwrap();
    assert_eq!(got, vec![vec![2u32], vec![3u32]]);

    // Collision regression: K=4, EOL=false, Align=true, bare tag where row 0
    // ends with 7 zero pad bits and row 1 starts with tag=0 + V(-3) (`0_0000010`).
    let collision = pack_bits(&[
        "1", "1011", "0010",    // 9 bits: W(4), B(6) on width=10 -> ref=[4]
        "0000000", // 7 zero pad bits to byte boundary
        "0", "0000010", "1", // tag=0, V(-3) -> a1=1, V(0) -> a1=10 => [1]
    ]);
    let mut opts = DecodeOptions::pdf(4, 10);
    opts.end_of_line = false;
    opts.rows_are_byte_aligned = true;
    opts.end_of_block = false;
    opts.rows = Some(2);
    let mut got = Vec::new();
    decode(collision.into_iter(), opts, |t| got.push(t.to_vec())).unwrap();
    assert_eq!(got, vec![vec![4u32], vec![1u32]]);
}

#[test]
fn pdf_end_of_block_rows_and_allow_eof() {
    let rtc1d = [EOL; 6].concat();
    let rtc2d = [EOL, "1"].repeat(6).concat();

    for (k, eol, data) in [
        (-1, false, vec![]),
        (0, false, vec![]),
        (0, true, vec![]),
        (-1, false, pack_bits(&[EOL, EOL])),
        (0, true, pack_bits(&[&rtc1d])),
        (4, true, pack_bits(&[&rtc2d])),
    ] {
        let mut opts = DecodeOptions::pdf(k, 4);
        opts.end_of_line = eol;
        let mut rows = 0;
        decode(data.into_iter(), opts, |_| rows += 1).unwrap();
        assert_eq!(rows, 0);
    }

    let trailing_eol = pack_bits(&[EOL, MH1, EOL, MH2, EOL]);
    let mut opts = DecodeOptions::pdf(0, 4);
    opts.end_of_line = true;
    let mut got = Vec::new();
    decode(trailing_eol.into_iter(), opts, |t| got.push(t.to_vec())).unwrap();
    assert_eq!(got, vec![vec![2u32], vec![3u32]]);

    let trailing_zero_byte = pack_bits(&[MMR1, "000000000"]);
    let mut got = Vec::new();
    decode(
        trailing_zero_byte.into_iter(),
        DecodeOptions::pdf(-1, 4),
        |t| got.push(t.to_vec()),
    )
    .unwrap();
    assert_eq!(got, vec![vec![2u32]]);

    let seven_eols = pack_bits(&[EOL, MH1, &[EOL; 7].concat()]);
    let mut opts = DecodeOptions::pdf(0, 4);
    opts.end_of_line = true;
    let mut got = Vec::new();
    decode(seven_eols.into_iter(), opts, |t| got.push(t.to_vec())).unwrap();
    assert_eq!(got, vec![vec![2u32]]);

    let two_rows = pack_bits(&[MMR1, MR2]);
    let mut opts = DecodeOptions::pdf(-1, 4);
    opts.end_of_block = false;
    opts.rows = Some(3);
    let mut got = Vec::new();
    decode(two_rows.iter().copied(), opts, |t| got.push(t.to_vec())).unwrap();
    assert_eq!(got, vec![vec![2u32], vec![3u32]]);

    let truncated_h = pack_bits(&[MMR1, "001"]);
    let res = decode(truncated_h.into_iter(), DecodeOptions::pdf(-1, 4), |_| {});
    assert!(matches!(res, Err(Error::Invalid)));

    let mut opts = DecodeOptions::pdf(-1, 4);
    opts.limits = Some(Limits::new(None, Some(1)));
    let res = decode(two_rows.into_iter(), opts, |_| {});
    assert!(matches!(res, Err(Error::LimitExceeded)));
}

#[test]
fn pdf_black_is_1_and_pack_row_exhaustive() {
    let g4 = pack_bits(&[MMR1, MR2, EOL, EOL]);
    let mut opts_b0 = DecodeOptions::pdf(-1, 4);
    opts_b0.black_is_1 = false;
    let (r0, p0) = decode_packed_all(&g4, opts_b0);
    assert_eq!(r0, 2);
    assert_eq!(p0, vec![0b1100_1111, 0b1110_1111]);

    let mut opts_b1 = DecodeOptions::pdf(-1, 4);
    opts_b1.black_is_1 = true;
    let (r1, p1) = decode_packed_all(&g4, opts_b1);
    assert_eq!(r1, 2);
    assert_eq!(p1, vec![0b0011_0000, 0b0001_0000]);

    for width in 1u32..=33 {
        let row_bytes = ((u64::from(width) + 7) / 8) as usize;
        let test_rows: Vec<Vec<u32>> = vec![
            vec![],
            vec![0],
            vec![width / 2],
            if width > 3 {
                vec![1, width - 1]
            } else {
                vec![]
            },
            if width > 10 {
                vec![0, 3, 9, width - 1]
            } else {
                vec![]
            },
        ];
        for transitions in test_rows {
            let expected_pels: Vec<Color> = pels(&transitions, width).collect();
            for black_is_1 in [false, true] {
                let mut buf = vec![0xAAu8; row_bytes];
                pack_row(&transitions, width, black_is_1, &mut buf);
                for x in 0..width as usize {
                    let bit = (buf[x >> 3] >> (7 - (x & 7))) & 1;
                    let expected_bit = match (expected_pels[x], black_is_1) {
                        (White, false) | (Black, true) => 1,
                        (Black, false) | (White, true) => 0,
                    };
                    assert_eq!(
                        bit, expected_bit,
                        "width={} transitions={:?} black_is_1={} x={}",
                        width, transitions, black_is_1, x
                    );
                }
                let expected_tail = if black_is_1 { 0 } else { 1 };
                for x in (width as usize)..(row_bytes * 8) {
                    let bit = (buf[x >> 3] >> (7 - (x & 7))) & 1;
                    assert_eq!(bit, expected_tail);
                }
            }
        }
    }
}

#[test]
fn itu_t4_tiff6_chained_2560_makeup_codes() {
    let width = 5201u32;
    let mut bits = Vec::new();
    push_bits(&mut bits, EOL_BITS);
    push_1d_run(&mut bits, White, 5194);
    push_1d_run(&mut bits, Black, 7);
    for _ in 0..6 {
        push_bits(&mut bits, EOL_BITS);
    }
    let g3_data = bits_to_bytes_msb(&bits);
    let mut opts = DecodeOptions::pdf(0, width);
    opts.end_of_line = true;
    let mut rows = Vec::new();
    decode(g3_data.into_iter(), opts, |t| rows.push(t.to_vec())).unwrap();
    assert_eq!(rows, vec![vec![5194]]);

    let mut g4_bits = Vec::new();
    push_bits(
        &mut g4_bits,
        Bits {
            data: 0b001,
            len: 3,
        },
    );
    push_1d_run(&mut g4_bits, White, 5194);
    push_1d_run(&mut g4_bits, Black, 7);
    push_bits(&mut g4_bits, EOL_BITS);
    push_bits(&mut g4_bits, EOL_BITS);
    let g4_data = bits_to_bytes_msb(&g4_bits);
    let mut rows = Vec::new();
    decode(g4_data.into_iter(), DecodeOptions::pdf(-1, width), |t| {
        rows.push(t.to_vec())
    })
    .unwrap();
    assert_eq!(rows, vec![vec![5194]]);
}

#[test]
fn g3_2d_zero_tag_rtc_and_partial_rtc_at_eof() {
    // libtiff Fax3Close writes (EOL + 0) x 6 for Group 3 2D RTC.
    let rtc2d_zero = [EOL, "0"].repeat(6).concat();
    let stream = pack_bits(&[EOL, "1", MH1, EOL, "0", MR2, &rtc2d_zero]);
    let mut opts = DecodeOptions::pdf(4, 4);
    opts.end_of_line = true;
    let mut out = Vec::new();
    decode(stream.into_iter(), opts.clone(), |t| out.push(t.to_vec())).unwrap();
    assert_eq!(out, vec![vec![2u32], vec![3u32]]);

    // Mixed tags (five 0-tags followed by a 1-tag) remain invalid.
    let five_zero = [EOL, "0"].repeat(5).concat();
    let mixed = pack_bits(&[EOL, "1", MH1, &five_zero, EOL, "1"]);
    assert!(matches!(
        decode(mixed.into_iter(), opts, |_| {}),
        Err(Error::Invalid)
    ));

    // Partial RTC (2..=5 EOLs) right at clean EOF: accepted when allow_eof=true,
    // rejected when allow_eof=false.
    for count in 2usize..=5 {
        let partial_1d = [EOL].repeat(count).concat();
        let data_1d = pack_bits(&[EOL, MH1, &partial_1d]);

        let mut pdf_opts = DecodeOptions::pdf(0, 4);
        pdf_opts.end_of_line = true;
        let mut out = Vec::new();
        decode(data_1d.iter().copied(), pdf_opts, |t| out.push(t.to_vec())).unwrap();
        assert_eq!(out, vec![vec![2u32]], "1D partial RTC count={}", count);

        let strict_opts = DecodeOptions::new(EncodingMode::Group3_1D, 4, None);
        assert!(
            matches!(
                decode(data_1d.into_iter(), strict_opts, |_| {}),
                Err(Error::Invalid)
            ),
            "1D strict partial RTC count={}",
            count
        );

        let partial_2d = [EOL, "1"].repeat(count).concat();
        let data_2d = pack_bits(&[EOL, "1", MH1, &partial_2d]);
        let mut pdf_2d = DecodeOptions::pdf(4, 4);
        pdf_2d.end_of_line = true;
        let mut out = Vec::new();
        decode(data_2d.iter().copied(), pdf_2d, |t| out.push(t.to_vec())).unwrap();
        assert_eq!(out, vec![vec![2u32]], "2D partial RTC count={}", count);
    }
}

#[test]
fn exact_byte_budget_and_multi_byte_zero_tail_at_eof() {
    for (label, k, eol, data) in [
        ("g4_eof", -1, false, pack_bits(&[MMR1, MR2])),
        ("g3_1d_eof", 0, true, pack_bits(&[EOL, MH1, EOL, MH2])),
        (
            "g3_2d_eof",
            4,
            true,
            pack_bits(&[EOL, "1", MH1, EOL, "0", MR2]),
        ),
    ] {
        let mut opts = DecodeOptions::pdf(k, 4);
        opts.end_of_line = eol;
        opts.limits = Some(Limits::new(None, Some(data.len())));
        let mut out = Vec::new();
        decode(data.iter().copied(), opts.clone(), |t| out.push(t.to_vec())).unwrap();
        assert_eq!(out, vec![vec![2u32], vec![3u32]], "{}", label);

        let mut extended = data.clone();
        extended.push(0xFF);
        assert!(
            matches!(
                decode(extended.into_iter(), opts, |_| {}),
                Err(Error::LimitExceeded)
            ),
            "{}: extra byte past max_input_bytes",
            label
        );
    }

    for tail_zeros in [2usize, 3, 8] {
        let mut data = pack_bits(&[MMR1, MR2]);
        data.extend(std::iter::repeat(0u8).take(tail_zeros));
        let mut out = Vec::new();
        decode(data.into_iter(), DecodeOptions::pdf(-1, 4), |t| {
            out.push(t.to_vec())
        })
        .unwrap();
        assert_eq!(
            out,
            vec![vec![2u32], vec![3u32]],
            "tail_zeros={}",
            tail_zeros
        );
    }
}

#[test]
fn no_prefetch_past_eob_and_exact_bytes_used() {
    let g4_stream = pack_bits(&["1", EOL, EOL]);
    let pulled = Rc::new(Cell::new(0));
    let mut dec = Decoder::new(
        FailingIter {
            data: &g4_stream,
            pos: 0,
            pulled: Rc::clone(&pulled),
            fail_at: Some((g4_stream.len(), 99)),
        },
        DecodeOptions::pdf(-1, 4),
    )
    .unwrap();
    assert_eq!(dec.advance().unwrap(), DecodeStatus::Incomplete);
    assert_eq!(dec.transitions(), &[] as &[u32]);
    assert_eq!(dec.advance().unwrap(), DecodeStatus::End);
    assert_eq!(dec.bytes_used(), g4_stream.len());
    assert_eq!(pulled.get(), g4_stream.len());

    let rtc1d = [EOL; 6].concat();
    let g3_stream = pack_bits(&[EOL, MH1, &rtc1d]);
    let pulled = Rc::new(Cell::new(0));
    let mut g3_opts = DecodeOptions::pdf(0, 4);
    g3_opts.end_of_line = true;
    let mut dec = Decoder::new(
        FailingIter {
            data: &g3_stream,
            pos: 0,
            pulled: Rc::clone(&pulled),
            fail_at: Some((g3_stream.len(), 99)),
        },
        g3_opts,
    )
    .unwrap();
    assert_eq!(dec.advance().unwrap(), DecodeStatus::Incomplete);
    assert_eq!(dec.transitions(), &[2u32]);
    assert_eq!(dec.advance().unwrap(), DecodeStatus::End);
    assert_eq!(dec.bytes_used(), g3_stream.len());
    assert_eq!(pulled.get(), g3_stream.len());

    let mut with_trailer = g4_stream.clone();
    with_trailer.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
    let mut dec = Decoder::new(
        with_trailer.iter().copied().map(Ok::<_, Infallible>),
        DecodeOptions::pdf(-1, 4),
    )
    .unwrap();
    assert_eq!(dec.advance().unwrap(), DecodeStatus::Incomplete);
    assert_eq!(dec.advance().unwrap(), DecodeStatus::End);
    assert_eq!(dec.bytes_used(), g4_stream.len());
    assert!(dec.bytes_consumed() >= dec.bytes_used());
}
