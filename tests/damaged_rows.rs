//! ISO 32000-1/2 §7.4.6 Table 11 `DamagedRowsBeforeError` recovery tests:
//! 1D and 2D damaged-row substitution, error propagation invariants,
//! trailing-zero-preserving EOL resync, overrun junk, and empty rows.

mod common;

use common::{
    bits_to_bytes_msb, pack_bits, push_bits, FailingIter, TestIoErr, BAD_CODE, BAD_OVERLONG,
    BAD_SHORT, EOL, MH1, MH2, MMR1, MR2,
};
use fax::decoder::DecodeStatus;
use fax::maps::EOL as EOL_BITS;
use fax::unified::{decode, DecodeOptions, Decoder, Error, Limits};
use fax::Bits;
use std::cell::Cell;
use std::convert::Infallible;
use std::rc::Rc;

#[test]
fn pdf_damaged_rows_before_error_comprehensive() {
    let rtc1d = [EOL; 6].concat();
    let rtc2d = [EOL, "1"].repeat(6).concat();

    let mid_makeup_bad = "11011"; // white(64) make-up immediately followed by EOL
    for (label, align, data) in [
        (
            "overlong",
            false,
            pack_bits(&[EOL, MH1, EOL, BAD_OVERLONG, EOL, MH2, &rtc1d]),
        ),
        (
            "short_premature_eol",
            false,
            pack_bits(&[EOL, MH1, EOL, BAD_SHORT, EOL, MH2, &rtc1d]),
        ),
        (
            "bad_huffman_code",
            false,
            pack_bits(&[EOL, MH1, EOL, BAD_CODE, EOL, MH2, &rtc1d]),
        ),
        (
            "mid_makeup_eol",
            false,
            pack_bits(&[EOL, MH1, EOL, mid_makeup_bad, EOL, MH2, &rtc1d]),
        ),
        (
            "byte_aligned_damaged",
            true,
            pack_bits(&[
                EOL, MH1, "000000", EOL, BAD_CODE, "000", EOL, MH2, "00000", &rtc1d,
            ]),
        ),
    ] {
        let mut strict_opts = DecodeOptions::pdf(0, 4);
        strict_opts.end_of_line = true;
        strict_opts.rows_are_byte_aligned = align;
        assert!(
            matches!(
                decode(data.iter().copied(), strict_opts, |_| {}),
                Err(Error::Invalid)
            ),
            "{}: dmg=0 should fail",
            label
        );

        let mut opts = DecodeOptions::pdf(0, 4);
        opts.end_of_line = true;
        opts.rows_are_byte_aligned = align;
        opts.damaged_rows_before_error = 1;
        let mut dec = Decoder::new(data.iter().copied().map(Ok::<_, Infallible>), opts).unwrap();
        let mut rows = Vec::new();
        while let DecodeStatus::Incomplete = dec.advance().unwrap() {
            rows.push(dec.transitions().to_vec());
        }
        assert_eq!(rows, vec![vec![2u32], vec![2u32], vec![3u32]], "{}", label);
        assert_eq!(dec.damaged_rows(), 1, "{}", label);
    }

    // Row 0 damaged -> substitutes all-white ([]).
    let bad_row0 = pack_bits(&[EOL, BAD_OVERLONG, EOL, MH1, &rtc1d]);
    let mut opts = DecodeOptions::pdf(0, 4);
    opts.end_of_line = true;
    opts.damaged_rows_before_error = 1;
    let mut rows = Vec::new();
    decode(bad_row0.into_iter(), opts, |t| rows.push(t.to_vec())).unwrap();
    assert_eq!(rows, vec![vec![], vec![2u32]]);

    // Two consecutive damaged rows with dmg=2:
    // 1st substitutes previous undamaged row ([2]), 2nd substitutes all-white ([]).
    let two_consec = pack_bits(&[
        EOL,
        MH1,
        EOL,
        BAD_OVERLONG,
        EOL,
        BAD_OVERLONG,
        EOL,
        MH2,
        &rtc1d,
    ]);
    let mut opts = DecodeOptions::pdf(0, 4);
    opts.end_of_line = true;
    opts.damaged_rows_before_error = 2;
    let mut rows = Vec::new();
    decode(two_consec.iter().copied(), opts, |t| rows.push(t.to_vec())).unwrap();
    assert_eq!(rows, vec![vec![2u32], vec![2u32], vec![], vec![3u32]]);

    // Exceeding damaged_rows_before_error (consecutive and non-consecutive).
    let mut opts = DecodeOptions::pdf(0, 4);
    opts.end_of_line = true;
    opts.damaged_rows_before_error = 1;
    assert!(matches!(
        decode(two_consec.into_iter(), opts.clone(), |_| {}),
        Err(Error::Invalid)
    ));
    let two_non_consec = pack_bits(&[
        EOL,
        BAD_OVERLONG,
        EOL,
        MH1,
        EOL,
        BAD_OVERLONG,
        EOL,
        MH2,
        &rtc1d,
    ]);
    assert!(matches!(
        decode(two_non_consec.into_iter(), opts, |_| {}),
        Err(Error::Invalid)
    ));

    // Damaged final row followed immediately by RTC.
    let bad_last = pack_bits(&[EOL, MH1, EOL, BAD_SHORT, &rtc1d]);
    let mut opts = DecodeOptions::pdf(0, 4);
    opts.end_of_line = true;
    opts.damaged_rows_before_error = 1;
    let mut rows = Vec::new();
    decode(bad_last.into_iter(), opts, |t| rows.push(t.to_vec())).unwrap();
    assert_eq!(rows, vec![vec![2u32], vec![2u32]]);

    // Group 3 2D (K > 0): damaged 2D row followed by 1D recovery, followed by
    // 2D row referencing substituted previous row, and premature EOL in H mode.
    let g3_2d_recover_1d = pack_bits(&[EOL, "1", MH1, EOL, "0", "0001", EOL, "1", MH2, &rtc2d]);
    let mut opts = DecodeOptions::pdf(4, 4);
    opts.end_of_line = true;
    opts.damaged_rows_before_error = 1;
    let mut rows = Vec::new();
    decode(g3_2d_recover_1d.into_iter(), opts.clone(), |t| {
        rows.push(t.to_vec())
    })
    .unwrap();
    assert_eq!(rows, vec![vec![2u32], vec![2u32], vec![3u32]]);

    let g3_2d_recover_2d = pack_bits(&[EOL, "1", MH1, EOL, "0", "0001", EOL, "0", "0101", &rtc2d]);
    let mut rows = Vec::new();
    decode(g3_2d_recover_2d.into_iter(), opts.clone(), |t| {
        rows.push(t.to_vec())
    })
    .unwrap();
    assert_eq!(rows, vec![vec![2u32], vec![2u32], vec![1u32]]);

    let g3_2d_horiz_premature_eol =
        pack_bits(&[EOL, "1", MH1, EOL, "0", "001", EOL, "1", MH2, &rtc2d]);
    let mut rows = Vec::new();
    decode(g3_2d_horiz_premature_eol.into_iter(), opts, |t| {
        rows.push(t.to_vec())
    })
    .unwrap();
    assert_eq!(rows, vec![vec![2u32], vec![2u32], vec![3u32]]);

    // Ignored when EndOfLine=false or K < 0 (Group 4).
    let g3_no_eol_bad = pack_bits(&[MH1, BAD_OVERLONG, MH2]);
    let mut opts = DecodeOptions::pdf(0, 4);
    opts.end_of_line = false;
    opts.end_of_block = false;
    opts.rows = Some(3);
    opts.damaged_rows_before_error = 5;
    assert!(matches!(
        decode(g3_no_eol_bad.into_iter(), opts, |_| {}),
        Err(Error::Invalid)
    ));

    let g4_bad = pack_bits(&[EOL, MMR1, EOL, "0001", EOL, MR2, EOL, EOL]);
    let mut opts = DecodeOptions::pdf(-1, 4);
    opts.end_of_line = true;
    opts.damaged_rows_before_error = 5;
    assert!(matches!(
        decode(g4_bad.into_iter(), opts, |_| {}),
        Err(Error::Invalid)
    ));

    // NEVER swallows LimitExceeded (during resync), Reader, or Unsupported.
    let mut endless_bad = pack_bits(&[EOL, BAD_OVERLONG]);
    endless_bad.extend_from_slice(&[0u8; 64]);
    let pulled = Rc::new(Cell::new(0));
    let mut opts = DecodeOptions::pdf(0, 4);
    opts.end_of_line = true;
    opts.damaged_rows_before_error = 2;
    opts.limits = Some(Limits::new(None, Some(4)));
    let mut dec = Decoder::new(
        FailingIter {
            data: &endless_bad,
            pos: 0,
            pulled: Rc::clone(&pulled),
            fail_at: None,
        },
        opts,
    )
    .unwrap();
    assert!(matches!(dec.advance(), Err(Error::LimitExceeded)));
    assert_eq!(pulled.get(), 4);

    let pulled = Rc::new(Cell::new(0));
    let mut opts = DecodeOptions::pdf(0, 4);
    opts.end_of_line = true;
    opts.damaged_rows_before_error = 2;
    let mut dec = Decoder::new(
        FailingIter {
            data: &endless_bad,
            pos: 0,
            pulled: Rc::clone(&pulled),
            fail_at: Some((3, 77)),
        },
        opts,
    )
    .unwrap();
    assert!(matches!(dec.advance(), Err(Error::Reader(TestIoErr(77)))));

    let g3_2d_ext = pack_bits(&[EOL, "0", "0000001", "000", EOL, "1", MH1, &rtc2d]);
    let mut opts = DecodeOptions::pdf(4, 4);
    opts.end_of_line = true;
    opts.damaged_rows_before_error = 5;
    assert!(matches!(
        decode(g3_2d_ext.into_iter(), opts, |_| {}),
        Err(Error::Unsupported)
    ));

    let g3_1d_uncomp = pack_bits(&[EOL, "000000001111", EOL, MH1, &rtc1d]);
    let mut opts = DecodeOptions::pdf(0, 4);
    opts.end_of_line = true;
    opts.damaged_rows_before_error = 5;
    assert!(matches!(
        decode(g3_1d_uncomp.into_iter(), opts, |_| {}),
        Err(Error::Unsupported)
    ));
}

#[test]
fn damaged_row_resync_never_drops_subsequent_row() {
    let rtc1d = [EOL; 6].concat();
    let w4_b4 = "1011011"; // width=8: W(4), B(4) -> [4]
    let w8 = "10011"; // width=8: W(8) -> []

    // Minimal witness: "1000" (white(3)) consumes 3 leading zeros of the
    // terminating EOL; resync MUST preserve those trailing zeros and stop at
    // that EOL rather than swallowing row 2.
    let witness = pack_bits(&[EOL, w4_b4, EOL, "1000", EOL, w8, &rtc1d]);
    let mut opts = DecodeOptions::pdf(0, 8);
    opts.end_of_line = true;
    opts.damaged_rows_before_error = 1;
    let mut dec = Decoder::new(witness.iter().copied().map(Ok::<_, Infallible>), opts).unwrap();
    let mut rows = Vec::new();
    while let DecodeStatus::Incomplete = dec.advance().unwrap() {
        rows.push(dec.transitions().to_vec());
    }
    assert_eq!(rows, vec![vec![4u32], vec![4u32], vec![]]);
    assert_eq!(dec.damaged_rows(), 1);

    // Exhaustive brute-force over all 1..=12 bit garbage payloads (excluding
    // patterns containing a genuine 12-bit EOL).
    let mut checked = 0usize;
    let mut recovered = 0usize;
    for len in 1u8..=12 {
        let count = 1u32 << len;
        for pat in 0..count {
            if len == 12 && pat == 1 {
                continue;
            }
            let mut bits = Vec::with_capacity(128);
            push_bits(&mut bits, EOL_BITS);
            for b in w4_b4.bytes() {
                bits.push(b == b'1');
            }
            push_bits(&mut bits, EOL_BITS);
            push_bits(
                &mut bits,
                Bits {
                    data: pat as u16,
                    len,
                },
            );
            push_bits(&mut bits, EOL_BITS);
            for b in w8.bytes() {
                bits.push(b == b'1');
            }
            for _ in 0..6 {
                push_bits(&mut bits, EOL_BITS);
            }
            let data = bits_to_bytes_msb(&bits);
            let mut opts = DecodeOptions::pdf(0, 8);
            opts.end_of_line = true;
            opts.damaged_rows_before_error = 1;
            let mut out = Vec::new();
            if decode(data.into_iter(), opts, |t| out.push(t.to_vec())).is_ok() {
                assert_eq!(
                    out.len(),
                    3,
                    "dropped row on len={} pat={:#x}: got {:?}",
                    len,
                    pat,
                    out
                );
                assert_eq!(out[0], vec![4u32]);
                assert_eq!(out[2], Vec::<u32>::new());
                recovered += 1;
            }
            checked += 1;
        }
    }
    assert_eq!(checked, 8189);
    assert!(
        recovered > 8000,
        "expected most garbage rows to recover, got {}",
        recovered
    );

    // Every single-bit flip on a 24-pel row (`W(4) B(4) W(8) B(8)`) between
    // two good rows must recover all 3 rows without dropping row 2.
    let row24 = "101101110011000101"; // 18 bits -> [4, 8, 16]
    let w24 = "0101000"; // W(24) -> []
    for flip in 0..row24.len() {
        let mut flipped: Vec<u8> = row24.as_bytes().to_vec();
        flipped[flip] = if flipped[flip] == b'0' { b'1' } else { b'0' };
        let flipped_str = std::str::from_utf8(&flipped).unwrap();
        let data = pack_bits(&[EOL, row24, EOL, flipped_str, EOL, w24, &rtc1d]);
        let mut opts = DecodeOptions::pdf(0, 24);
        opts.end_of_line = true;
        opts.damaged_rows_before_error = 1;
        let mut out = Vec::new();
        let res = decode(data.into_iter(), opts, |t| out.push(t.to_vec()));
        assert!(res.is_ok(), "single-bit flip {} failed: {:?}", flip, res);
        assert_eq!(out.len(), 3, "single-bit flip {} dropped a row", flip);
        assert_eq!(out[0], vec![4u32, 8, 16]);
        assert_eq!(out[2], Vec::<u32>::new());
    }
}

#[test]
fn damaged_row_overrun_junk_and_empty_rows_recover_cleanly() {
    let rtc1d = [EOL; 6].concat();
    let rtc2d = [EOL, "1"].repeat(6).concat();
    let w8 = "10011"; // width=8: W(8) -> []

    // Overrun junk bit after a row finishes at `columns`.
    let overrun = pack_bits(&[EOL, w8, "1", EOL, w8, &rtc1d]);
    let mut strict = DecodeOptions::pdf(0, 8);
    strict.end_of_line = true;
    assert!(matches!(
        decode(overrun.iter().copied(), strict, |_| {}),
        Err(Error::Invalid)
    ));

    let mut recover = DecodeOptions::pdf(0, 8);
    recover.end_of_line = true;
    recover.damaged_rows_before_error = 1;
    let mut dec = Decoder::new(overrun.iter().copied().map(Ok::<_, Infallible>), recover).unwrap();
    let mut out = Vec::new();
    while let DecodeStatus::Incomplete = dec.advance().unwrap() {
        out.push(dec.transitions().to_vec());
    }
    assert_eq!(out, vec![Vec::<u32>::new(), Vec::<u32>::new()]);
    assert_eq!(dec.damaged_rows(), 1);

    // Consecutive empty rows (1..=4 extra EOLs before row data) in Group 3 1D.
    let one_empty_1d = pack_bits(&[EOL, MH1, EOL, EOL, MH2, &rtc1d]);
    let mut strict_1d = DecodeOptions::pdf(0, 4);
    strict_1d.end_of_line = true;
    assert!(matches!(
        decode(one_empty_1d.iter().copied(), strict_1d, |_| {}),
        Err(Error::Invalid)
    ));

    let mut rec_1d = DecodeOptions::pdf(0, 4);
    rec_1d.end_of_line = true;
    rec_1d.damaged_rows_before_error = 1;
    let mut dec = Decoder::new(
        one_empty_1d.iter().copied().map(Ok::<_, Infallible>),
        rec_1d,
    )
    .unwrap();
    let mut out = Vec::new();
    while let DecodeStatus::Incomplete = dec.advance().unwrap() {
        out.push(dec.transitions().to_vec());
    }
    assert_eq!(out, vec![vec![2u32], vec![2u32], vec![3u32]]);
    assert_eq!(dec.damaged_rows(), 1);

    let two_empty_1d = pack_bits(&[EOL, MH1, EOL, EOL, EOL, MH2, &rtc1d]);
    let mut rec_2 = DecodeOptions::pdf(0, 4);
    rec_2.end_of_line = true;
    rec_2.damaged_rows_before_error = 2;
    let mut out = Vec::new();
    decode(two_empty_1d.into_iter(), rec_2, |t| out.push(t.to_vec())).unwrap();
    assert_eq!(out, vec![vec![2u32], vec![2u32], vec![], vec![3u32]]);

    let four_empty_1d = pack_bits(&[EOL, MH1, EOL, EOL, EOL, EOL, EOL, MH2, &rtc1d]);
    let mut rec_4 = DecodeOptions::pdf(0, 4);
    rec_4.end_of_line = true;
    rec_4.damaged_rows_before_error = 4;
    let mut dec = Decoder::new(four_empty_1d.into_iter().map(Ok::<_, Infallible>), rec_4).unwrap();
    let mut out = Vec::new();
    while let DecodeStatus::Incomplete = dec.advance().unwrap() {
        out.push(dec.transitions().to_vec());
    }
    assert_eq!(
        out,
        vec![vec![2u32], vec![2u32], vec![], vec![], vec![], vec![3u32]]
    );
    assert_eq!(dec.damaged_rows(), 4);

    // Empty row in Group 3 2D with both tag=1 and tag=0 on the empty EOL.
    for empty_tag in ["1", "0"] {
        let empty_2d = pack_bits(&[EOL, "1", MH1, EOL, empty_tag, EOL, "0", MR2, &rtc2d]);
        let mut rec_2d = DecodeOptions::pdf(4, 4);
        rec_2d.end_of_line = true;
        rec_2d.damaged_rows_before_error = 1;
        let mut dec = Decoder::new(empty_2d.into_iter().map(Ok::<_, Infallible>), rec_2d).unwrap();
        let mut out = Vec::new();
        while let DecodeStatus::Incomplete = dec.advance().unwrap() {
            out.push(dec.transitions().to_vec());
        }
        assert_eq!(
            out,
            vec![vec![2u32], vec![2u32], vec![3u32]],
            "empty_tag={}",
            empty_tag
        );
        assert_eq!(dec.damaged_rows(), 1);
    }
}
