//! Small CCITT payloads with known pixels for PDF filter and TIFF strip options.

mod common;

use common::{
    pack_bits as pack, EOL, MH1 as MH_FIRST, MH2 as MH_SECOND, MMR1 as MMR_FIRST, MR2 as MR_SECOND,
};
use fax::decoder::{pels, DecodeStatus};
use fax::unified::{decode, DecodeOptions, Decoder, EncodingMode, Error, Limits};
use fax::Color::{self, Black, White};
use std::convert::Infallible;

const WIDTH: u32 = 4;
const ROWS: [[Color; 4]; 2] = [[White, White, Black, Black], [White, White, White, Black]];

fn assert_rows(data: &[u8], options: DecodeOptions) {
    let mut via_callback = Vec::new();
    decode(data.iter().copied(), options.clone(), |changes| {
        via_callback.push(pels(changes, WIDTH).collect::<Vec<_>>());
    })
    .unwrap();
    assert_eq!(via_callback, ROWS);

    let input = data.iter().copied().map(Ok::<_, Infallible>);
    let mut stream = Decoder::new(input, options).unwrap();
    for expected in ROWS {
        assert_eq!(stream.advance().unwrap(), DecodeStatus::Incomplete);
        assert_eq!(
            pels(stream.transitions(), WIDTH).collect::<Vec<_>>(),
            expected
        );
    }
    assert_eq!(stream.advance().unwrap(), DecodeStatus::End);
    assert_eq!(stream.advance().unwrap(), DecodeStatus::End);
    assert_eq!(stream.lines_decoded(), ROWS.len() as u32);
}

mod pdf {
    use super::*;

    #[test]
    fn end_of_block_overrides_rows_for_each_k_mode() {
        let rtc = [EOL; 6].concat();
        let mr_rtc = [EOL, "1"].repeat(6).concat();
        for (encoding, data) in [
            (
                EncodingMode::Group4,
                pack(&[MMR_FIRST, MR_SECOND, EOL, EOL]),
            ),
            (
                EncodingMode::Group3_1D,
                pack(&[EOL, MH_FIRST, EOL, MH_SECOND, &rtc]),
            ),
            (
                EncodingMode::Group3_2D,
                pack(&[EOL, "1", MH_FIRST, EOL, "0", MR_SECOND, &mr_rtc]),
            ),
        ] {
            for rows_hint in [None, Some(1), Some(2), Some(3)] {
                let mut options = DecodeOptions::new(encoding, WIDTH, rows_hint);
                options.limits = Some(Limits::new(Some(u64::from(WIDTH) * 2), Some(data.len())));
                assert_rows(&data, options);
            }
        }
    }

    #[test]
    fn encoded_byte_align_for_mixed_group3_with_rtc() {
        // ISO 32000-1 EncodedByteAlign pads before each encoded line (before
        // EOL), covering both pre-EOL byte alignment and TIFF FILLBITS.
        let rtc = [EOL, "1"].repeat(6).concat();
        for data in [
            // Pre-EOL zero padding (EOL starts on a byte boundary).
            pack(&[
                EOL, "1", MH_FIRST, "00000", EOL, "0", MR_SECOND, "000", &rtc,
            ]),
            // TIFF T4Options=5 / Ghostscript FILLBITS (EOL ends on a byte boundary).
            pack(&[
                "0000", EOL, "1", MH_FIRST, "00000", EOL, "0", MR_SECOND, "000", &rtc,
            ]),
            // TIFF-F RFC 3949 (EOL + tag ends on a byte boundary).
            pack(&[
                "000", EOL, "1", MH_FIRST, "00000", EOL, "0", MR_SECOND, "0000", &rtc,
            ]),
        ] {
            let mut options = DecodeOptions::new(EncodingMode::Group3_2D, WIDTH, None);
            options.rows_are_byte_aligned = true;
            assert_rows(&data, options);
        }
    }

    #[test]
    fn byte_aligned_group4_rows_with_eofb_at_either_boundary() {
        for fill in ["", "0000"] {
            let data = pack(&[MMR_FIRST, "0", MR_SECOND, fill, EOL, EOL]);
            let mut options = DecodeOptions::new(EncodingMode::Group4, WIDTH, None);
            options.rows_are_byte_aligned = true;
            assert_rows(&data, options);
        }
    }

    #[test]
    fn group4_eofb_requires_consecutive_eols() {
        let data = pack(&[MMR_FIRST, MR_SECOND, EOL, "0", EOL]);
        let options = DecodeOptions::new(EncodingMode::Group4, WIDTH, None);
        assert!(matches!(
            decode(data.into_iter(), options, |_| {}),
            Err(Error::Invalid)
        ));
    }

    #[test]
    fn mixed_group3_rtc_requires_the_sixth_tag() {
        let five_pairs = [EOL, "1"].repeat(5).concat();
        let options = DecodeOptions::new(EncodingMode::Group3_2D, WIDTH, None);
        let complete = pack(&[EOL, "1", MH_FIRST, &five_pairs, EOL, "1"]);
        let mut rows = Vec::new();
        decode(complete.into_iter(), options.clone(), |changes| {
            rows.push(changes.to_vec());
        })
        .unwrap();
        assert_eq!(rows, [vec![2]]);

        // The sixth EOL ends on a byte boundary, so omitting its tag leaves
        // no padding bits for the decoder to read. The valid first row is
        // emitted before the malformed trailing RTC returns Invalid.
        for tag in ["", "0"] {
            let incomplete = pack(&[EOL, "1", MH_FIRST, &five_pairs, EOL, tag]);
            let mut emitted = 0;
            let result = decode(incomplete.into_iter(), options.clone(), |_| emitted += 1);
            assert!(matches!(result, Err(Error::Invalid)), "final tag {:?}", tag);
            assert_eq!(emitted, 1);
        }
    }

    #[test]
    fn known_height_group3_without_eol_or_rtc() {
        let data = pack(&[MH_FIRST, MH_SECOND]);
        let mut options = DecodeOptions::new(EncodingMode::Group3_1D, WIDTH, Some(2));
        options.end_of_line = false;
        options.end_of_block = false;
        assert_rows(&data, options);
    }

    #[test]
    fn optional_eols_accepted_when_end_of_line_is_false() {
        let rtc = [EOL; 6].concat();
        let data = pack(&[EOL, MH_FIRST, EOL, MH_SECOND, &rtc]);
        let mut options = DecodeOptions::new(EncodingMode::Group3_1D, WIDTH, None);
        assert_rows(&data, options.clone());

        // ISO 32000-1 EndOfLine=false accepts optional EOLs and RTC markers.
        options.end_of_line = false;
        assert_rows(&data, options);
    }
}

mod tiff {
    use super::*;

    #[test]
    fn markerless_strips_cover_compressions_and_fill_orders() {
        for (encoding, has_eol, aligned, data) in [
            // Compression 2: Modified Huffman rows padded to a byte boundary.
            (
                EncodingMode::Group3_1D,
                false,
                true,
                pack(&[MH_FIRST, "00", MH_SECOND]),
            ),
            // Compression 3 with T4Options=4: zero fill before EOL.
            (
                EncodingMode::Group3_1D,
                true,
                true,
                pack(&["0000", EOL, MH_FIRST, "000000", EOL, MH_SECOND]),
            ),
            // Compression 3 with T4Options=5: 1D then 2D row, with EOL fill.
            (
                EncodingMode::Group3_2D,
                true,
                true,
                pack(&["0000", EOL, "1", MH_FIRST, "00000", EOL, "0", MR_SECOND]),
            ),
            // TIFF-F (RFC 3949) aligns the data after the tag. The fill bits
            // before EOL do the alignment, so advance directly to the tag.
            (
                EncodingMode::Group3_2D,
                true,
                false,
                pack(&["000", EOL, "1", MH_FIRST, "00000", EOL, "0", MR_SECOND]),
            ),
            // Compression 4: two bit-packed rows and no EOFB.
            (
                EncodingMode::Group4,
                false,
                false,
                pack(&[MMR_FIRST, MR_SECOND]),
            ),
        ] {
            for msb_first in [true, false] {
                let strip = if msb_first {
                    data.clone()
                } else {
                    data.iter().map(|byte| byte.reverse_bits()).collect()
                };
                let mut options = DecodeOptions::new(encoding, WIDTH, Some(2));
                options.end_of_block = false;
                options.end_of_line = has_eol;
                options.rows_are_byte_aligned = aligned;
                options.msb_first = msb_first;
                options.limits = Some(Limits::new(Some(u64::from(WIDTH) * 2), Some(strip.len())));
                assert_rows(&strip, options);
            }
        }
    }

    #[test]
    fn height_delimited_group4_requires_the_configured_rows() {
        let data = pack(&[MMR_FIRST, MR_SECOND]);
        let mut options = DecodeOptions::new(EncodingMode::Group4, WIDTH, Some(3));
        options.end_of_block = false;
        let mut lines = Vec::new();
        let result = decode(data.into_iter(), options, |changes| {
            lines.push(pels(changes, WIDTH).collect::<Vec<_>>());
        });
        assert!(matches!(result, Err(Error::Invalid)));
        assert_eq!(lines, ROWS);
    }

    #[test]
    fn group4_geometry_error_at_the_exact_byte_limit() {
        // H(white run 2, black run 4) exceeds the declared width of four.
        let data = pack(&["001", "0111", "011"]);
        let mut options = DecodeOptions::tiff_group4(WIDTH, 1);
        options.limits = Some(Limits::new(Some(u64::from(WIDTH)), Some(data.len())));
        let result = decode(data.into_iter(), options, |_| panic!("unexpected row"));
        assert!(matches!(result, Err(Error::Invalid)), "{:?}", result);
    }

    #[test]
    fn tiff_preset_constructors_match_spec_defaults_and_decode_strips() {
        let cases = [
            // Compression 2 (TIFF 6.0 §10): Modified Huffman RLE, byte-aligned rows, no EOL.
            (
                DecodeOptions::tiff_rle(WIDTH, 2),
                EncodingMode::Group3_1D,
                false,
                true,
                pack(&[MH_FIRST, "00", MH_SECOND]),
            ),
            // Compression 3 (TIFF 6.0 §11), T4Options = 0: 1D, EOLs, unaligned.
            (
                DecodeOptions::tiff_group3(WIDTH, 2, 0).unwrap(),
                EncodingMode::Group3_1D,
                true,
                false,
                pack(&[EOL, MH_FIRST, EOL, MH_SECOND]),
            ),
            // Compression 3, T4Options = 1: 2D, EOLs, unaligned.
            (
                DecodeOptions::tiff_group3(WIDTH, 2, 1).unwrap(),
                EncodingMode::Group3_2D,
                true,
                false,
                pack(&[EOL, "1", MH_FIRST, EOL, "0", MR_SECOND]),
            ),
            // Compression 3, T4Options = 4: 1D, FILLBITS byte-aligned EOLs.
            (
                DecodeOptions::tiff_group3(WIDTH, 2, 4).unwrap(),
                EncodingMode::Group3_1D,
                true,
                true,
                pack(&["0000", EOL, MH_FIRST, "000000", EOL, MH_SECOND]),
            ),
            // Compression 3, T4Options = 5: 2D, FILLBITS byte-aligned EOLs.
            (
                DecodeOptions::tiff_group3(WIDTH, 2, 5).unwrap(),
                EncodingMode::Group3_2D,
                true,
                true,
                pack(&["0000", EOL, "1", MH_FIRST, "00000", EOL, "0", MR_SECOND]),
            ),
            // Compression 3, TIFF-F (RFC 3949) with T4Options = 5.
            (
                DecodeOptions::tiff_group3(WIDTH, 2, 5).unwrap(),
                EncodingMode::Group3_2D,
                true,
                true,
                pack(&["000", EOL, "1", MH_FIRST, "00000", EOL, "0", MR_SECOND]),
            ),
            // Compression 3 with unused higher T4Options bits ignored (matches libtiff).
            (
                DecodeOptions::tiff_group3(WIDTH, 2, 0xFFFF_FFF0 | 5).unwrap(),
                EncodingMode::Group3_2D,
                true,
                true,
                pack(&["0000", EOL, "1", MH_FIRST, "00000", EOL, "0", MR_SECOND]),
            ),
            // Compression 4 (TIFF 6.0 §11): Group 4, markerless height-delimited strip.
            (
                DecodeOptions::tiff_group4(WIDTH, 2),
                EncodingMode::Group4,
                false,
                false,
                pack(&[MMR_FIRST, MR_SECOND]),
            ),
        ];

        for (base_opts, expected_encoding, expected_eol, expected_aligned, data) in cases {
            assert_eq!(base_opts.encoding, expected_encoding);
            assert_eq!(base_opts.end_of_line, expected_eol);
            assert_eq!(base_opts.rows_are_byte_aligned, expected_aligned);
            assert!(!base_opts.end_of_block);
            assert!(!base_opts.allow_eof);
            assert!(base_opts.black_is_1);
            assert!(base_opts.msb_first);
            assert_eq!(base_opts.damaged_rows_before_error, 0);
            assert_eq!(base_opts.rows, Some(2));
            assert_eq!(base_opts.limits, Some(Limits::default()));

            for msb_first in [true, false] {
                let strip: Vec<u8> = if msb_first {
                    data.clone()
                } else {
                    data.iter().map(|byte| byte.reverse_bits()).collect()
                };
                let mut opts = base_opts.clone();
                opts.msb_first = msb_first;
                assert_rows(&strip, opts.clone());

                // Verify pack_row uses TIFF WhiteIsZero polarity (0 = white, 1 = black,
                // unused tail bits filled with white = 0).
                let mut dec =
                    Decoder::new(strip.iter().copied().map(Ok::<u8, Infallible>), opts).unwrap();
                let mut packed = [0u8; 1];
                assert_eq!(dec.advance().unwrap(), DecodeStatus::Incomplete);
                dec.pack_row(&mut packed);
                assert_eq!(packed, [0b0011_0000]); // [W, W, B, B]
                assert_eq!(dec.advance().unwrap(), DecodeStatus::Incomplete);
                dec.pack_row(&mut packed);
                assert_eq!(packed, [0b0001_0000]); // [W, W, W, B]
                assert_eq!(dec.advance().unwrap(), DecodeStatus::End);
            }
        }
    }

    #[test]
    fn tiff_group3_rejects_uncompressed_t4_options_bit() {
        for t4_options in [0x2, 0x3, 0x6, 0x7, 0x8000_0002] {
            let err = DecodeOptions::tiff_group3(WIDTH, 2, t4_options).unwrap_err();
            assert!(
                matches!(err, Error::Unsupported),
                "t4_options={:#x}",
                t4_options
            );
            let mapped: Error<std::io::Error> = err.into_error();
            assert!(matches!(mapped, Error::Unsupported));
        }
    }

    #[test]
    fn error_map_reader_preserves_variants() {
        let io_err: Error<&str> = Error::Reader("boom");
        assert!(matches!(io_err.map_reader(|s| s.len()), Error::Reader(4)));
        assert!(matches!(
            Error::<&str>::Invalid.map_reader(|s| s.len()),
            Error::Invalid
        ));
        assert!(matches!(
            Error::<&str>::Unsupported.map_reader(|s| s.len()),
            Error::Unsupported
        ));
        assert!(matches!(
            Error::<&str>::LimitExceeded.map_reader(|s| s.len()),
            Error::LimitExceeded
        ));
    }
}
