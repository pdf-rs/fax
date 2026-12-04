//! Tests against external CCITT corpora and reference implementations:
//! - Pillow (MIT-CMU) and libtiff 4.7.0 (BSD) single-strip TIFF fixtures
//! - Real 19x6 TIFF strips from libtiff 4.7.0, Pillow 12.3.0, and ImageMagick
//! - Go `golang.org/x/image@v0.48.0/ccitt` corpus variants (BSD-3-Clause;
//!   see `test-files/go/LICENSE-GO`)
//! - Upstream `test-files/errors/*.raw` and `test-files/files/*.{fax,tiff}`
//!   verified against `test-files/reference-hashes.tsv`.

mod common;

use common::{
    decode_packed_all, decode_pbm_sha256, read_hex_fixture, render_pbm, sha256_hex, unhex,
};
use fax::decoder::pels;
use fax::unified::{decode, DecodeOptions, EncodingMode, Error, Limits};
use fax::{BitWriter, Bits, Color, VecWriter};
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use tiff::decoder::Decoder as TiffDecoder;
use tiff::tags::Tag;

const GO_GOPHER_NORMAL_SHA256: &str =
    "7bffdc961fad558d11d0d6320421b3c7c7a7975a3561f9941b0cd058d61813d9";
const GO_GOPHER_INVERTED_SHA256: &str =
    "482c6a3e781b644dd2452f113284bfb1846ba6559f47067c8f2fd0b750890a7c";
const RAW_19X6_B1: &str = "358e4015ccc0f00f20000000ffffe0555540";
const LIBTIFF_64X16_SHA256: &str =
    "46ad2fc9e868a8438472810ea7bf7b8bd43ab4977360c20694769c06350bc673";
const LIBTIFF_2700X4_SHA256: &str =
    "0c72d59952bb89868541e97370965959d6642a5fc46af2c9dcceb8c608da6e1f";

/// Extract G4/G3 raw strip data and metadata from a single-strip TIFF.
fn read_ccitt_tiff(path: &Path) -> Option<(Vec<u8>, u32, u32, u16, u32, bool)> {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|err| panic!("read TIFF fixture {}: {}", path.display(), err));
    let data: Vec<u8> = text
        .split_ascii_whitespace()
        .map(|byte| {
            u8::from_str_radix(byte, 16)
                .unwrap_or_else(|err| panic!("parse TIFF fixture {}: {}", path.display(), err))
        })
        .collect();
    let reader = std::io::Cursor::new(data.as_slice());
    let mut dec = TiffDecoder::new(reader).ok()?;
    let width = dec.get_tag(Tag::ImageWidth).ok()?.into_u32().ok()?;
    let height = dec.get_tag(Tag::ImageLength).ok()?.into_u32().ok()?;
    let compression = dec.get_tag(Tag::Compression).ok()?.into_u16().ok()?;
    let t4_options = dec
        .get_tag(Tag::from_u16_exhaustive(292))
        .ok()
        .and_then(|v| v.into_u32().ok())
        .unwrap_or(0);
    let strip_offset = dec.get_tag(Tag::StripOffsets).ok()?.into_u32().ok()? as usize;
    let strip_bytes = dec.get_tag(Tag::StripByteCounts).ok()?.into_u32().ok()? as usize;
    let fill_order_lsb = dec
        .get_tag(Tag::FillOrder)
        .ok()
        .and_then(|v| v.into_u16().ok())
        .unwrap_or(1)
        == 2;
    let strip = data[strip_offset..strip_offset + strip_bytes].to_vec();
    Some((
        strip,
        width,
        height,
        compression,
        t4_options,
        fill_order_lsb,
    ))
}

fn try_decode_tiff(path: &Path) -> Result<(u32, u32, Vec<Vec<u32>>), String> {
    let (strip, width, height, compression, t4_options, fill_order_lsb) =
        read_ccitt_tiff(path).ok_or_else(|| format!("failed to read TIFF: {}", path.display()))?;

    let (encoding, end_of_line, rows_are_byte_aligned) = match compression {
        4 => (EncodingMode::Group4, false, false),
        3 => {
            let mode = if (t4_options & 1) != 0 {
                EncodingMode::Group3_2D
            } else {
                EncodingMode::Group3_1D
            };
            (mode, true, (t4_options & 4) != 0)
        }
        2 => (EncodingMode::Group3_1D, false, true),
        _ => return Err(format!("unsupported compression: {}", compression)),
    };

    let mut opts = DecodeOptions::new(encoding, width, Some(height));
    opts.msb_first = !fill_order_lsb;
    opts.end_of_line = end_of_line;
    opts.rows_are_byte_aligned = rows_are_byte_aligned;
    opts.end_of_block = false;

    let mut lines = Vec::new();
    decode(strip.iter().copied(), opts, |t| lines.push(t.to_vec())).map_err(|e| {
        format!(
            "decode error: {} (got {} of {} lines)",
            e,
            lines.len(),
            height
        )
    })?;
    Ok((width, height, lines))
}

/// G4 with FillOrder=2 (LSB-first bit order).
#[test]
fn pillow_g4_fillorder_lsb() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("test-files/pillow/g4-fillorder-test.tif.hex");
    let (strip, width, height, compression, _t4_options, fill_order_lsb) =
        read_ccitt_tiff(&path).unwrap();
    assert_eq!(compression, 4);
    assert!(fill_order_lsb);

    let mut opts = DecodeOptions::new(EncodingMode::Group4, width, Some(height));
    opts.msb_first = false;
    opts.end_of_block = false;

    let mut pbm = Vec::new();
    write!(pbm, "P4\n{} {}\n", width, height).unwrap();
    let mut line_count = 0u32;
    decode(strip.iter().copied(), opts, |t| {
        assert!(t.iter().all(|&x| x < width) && t.windows(2).all(|w| w[0] < w[1]));
        render_pbm(t, width, &mut pbm);
        line_count += 1;
    })
    .unwrap();
    assert_eq!(line_count, height);
    assert_eq!(
        sha256_hex(&pbm),
        "d77c9f77e3eca544b705a6873e4f23dd2e7cdd946773d4a02125ccb2db7d4d6e"
    );
}

/// Standard G4, 128x128 reference image.
#[test]
fn pillow_hopper_g4() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("test-files/pillow/hopper_g4.tif.hex");
    let (strip, width, height, compression, _t4_options, fill_order_lsb) =
        read_ccitt_tiff(&path).unwrap();
    assert_eq!(compression, 4);
    assert!(!fill_order_lsb);

    let mut opts = DecodeOptions::new(EncodingMode::Group4, width, Some(height));
    opts.end_of_block = false;

    let mut pbm = Vec::new();
    write!(pbm, "P4\n{} {}\n", width, height).unwrap();
    let mut line_count = 0u32;
    decode(strip.iter().copied(), opts, |t| {
        assert!(t.iter().all(|&x| x < width) && t.windows(2).all(|w| w[0] < w[1]));
        render_pbm(t, width, &mut pbm);
        line_count += 1;
    })
    .unwrap();
    assert_eq!(line_count, height);
    assert_eq!(
        sha256_hex(&pbm),
        "059de624d1d40bbd29627ce50305a43af84185a77dc98e458a0523420f4fb8dd"
    );
}

/// Crash regression: corrupt G4 strip (LSB strip missing FillOrder=2 tag)
/// must return `Error::Invalid` without panicking.
#[test]
fn pillow_crash_g4_0da0() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("test-files/pillow/crash-g4-0da0.tif.hex");
    let (strip, width, height, compression, _t4_options, fill_order_lsb) =
        read_ccitt_tiff(&path).unwrap();
    assert_eq!(compression, 4);
    assert!(!fill_order_lsb);
    let mut opts = DecodeOptions::new(EncodingMode::Group4, width, Some(height));
    opts.end_of_block = false;
    let res = decode(strip.iter().copied(), opts, |_| {});
    assert!(
        matches!(res, Err(Error::Invalid)),
        "expected Invalid on corrupt G4 strip, got {:?}",
        res
    );
}

/// Malformed TIFF header fails in the TIFF parser, and feeding the embedded
/// raw G4 strip directly to the unified decoder must never panic.
#[test]
fn pillow_crash_g4_74d2() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("test-files/pillow/crash-g4-74d2.tif.hex");
    assert!(
        try_decode_tiff(&path).is_err(),
        "expected TIFF parser error on malformed TIFF crash-g4-74d2.tif"
    );

    let data = read_hex_fixture("pillow/crash-g4-74d2.tif.hex");
    let strip = &data[8..8 + 0x023a];
    for (w, h) in [(88u32, 590u32), (590, 88)] {
        let mut opts = DecodeOptions::new(EncodingMode::Group4, w, Some(h));
        opts.end_of_block = false;
        let res = decode(strip.iter().copied(), opts, |_| {});
        assert!(
            matches!(res, Ok(()) | Err(Error::Invalid) | Err(Error::Unsupported)),
            "unexpected result for {}x{}: {:?}",
            w,
            h,
            res
        );
    }
}

/// G3 1D WITHOUT EOL markers (TIFF Compression=2, CCITT RLE: byte-aligned
/// rows, Photometric=MinIsBlack). Verified against libtiff PBM hash.
#[test]
fn pillow_g3_no_eol() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("test-files/pillow/g3-noeol-176x8.tif.hex");
    let (strip, width, height, compression, _t4_options, fill_order_lsb) =
        read_ccitt_tiff(&path).unwrap();
    assert_eq!(compression, 2, "expected CCITT RLE (compression=2)");

    let mut opts = DecodeOptions::new(EncodingMode::Group3_1D, width, Some(height));
    opts.msb_first = !fill_order_lsb;
    opts.rows_are_byte_aligned = true;
    opts.end_of_line = false;
    opts.end_of_block = false;

    let mut pbm = Vec::new();
    write!(pbm, "P4\n{} {}\n", width, height).unwrap();
    let mut line_count = 0u32;
    decode(strip.iter().copied(), opts, |t| {
        assert!(t.iter().all(|&x| x < width) && t.windows(2).all(|w| w[0] < w[1]));
        let mut writer = VecWriter::new();
        for c in pels(t, width) {
            let bit = match c {
                Color::White => Bits { data: 1, len: 1 },
                Color::Black => Bits { data: 0, len: 1 },
            };
            writer.write(bit).unwrap();
        }
        writer.pad();
        pbm.extend(writer.finish());
        line_count += 1;
    })
    .unwrap();
    assert_eq!(line_count, height, "line count mismatch");
    assert_eq!(
        sha256_hex(&pbm),
        "089fbec6c82559852eacbeba17801de9970ba08888559aeeec41f74f1bad78bd"
    );
}

/// Real libtiff 4.7.0 single-strip TIFFs covering G3 2D (`T4Options=1`),
/// G3 2D + `FILLBITS` (`T4Options=5`), `FillOrder=2` (LSB), and wide
/// (`2700x4`, chained 2560 make-up codes) G3 1D and G4.
#[test]
fn libtiff_g3_2d_lsb_and_wide_2700_tiffs() {
    for &(rel_path, expected_w, expected_h, expected_sha) in &[
        (
            "tiff/libtiff-g3-2d-t4opt1.tif.hex",
            64u32,
            16u32,
            LIBTIFF_64X16_SHA256,
        ),
        (
            "tiff/libtiff-g3-2d-fill-t4opt5.tif.hex",
            64,
            16,
            LIBTIFF_64X16_SHA256,
        ),
        (
            "tiff/libtiff-g3-2d-fill-lsb.tif.hex",
            64,
            16,
            LIBTIFF_64X16_SHA256,
        ),
        (
            "tiff/libtiff-wide-2700-g3.tif.hex",
            2700,
            4,
            LIBTIFF_2700X4_SHA256,
        ),
        (
            "tiff/libtiff-wide-2700-g4.tif.hex",
            2700,
            4,
            LIBTIFF_2700X4_SHA256,
        ),
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("test-files")
            .join(rel_path);
        let (width, height, lines) =
            try_decode_tiff(&path).unwrap_or_else(|e| panic!("{}: {}", rel_path, e));
        assert_eq!((width, height), (expected_w, expected_h), "{}", rel_path);
        assert_eq!(lines.len() as u32, height, "{}", rel_path);
        let mut pbm = Vec::new();
        write!(pbm, "P4\n{} {}\n", width, height).unwrap();
        for t in &lines {
            assert!(t.iter().all(|&x| x < width) && t.windows(2).all(|w| w[0] < w[1]));
            render_pbm(t, width, &mut pbm);
        }
        assert_eq!(sha256_hex(&pbm), expected_sha, "{}", rel_path);
    }
}

/// Real 19x6 TIFF strips encoded by libtiff 4.7.0, Pillow 12.3.0, and ImageMagick.
#[test]
fn libtiff_pillow_imagemagick_real_strips_19x6() {
    let raw_b1 = unhex(RAW_19X6_B1);
    let mask_19 = |bytes: &[u8]| -> Vec<u8> {
        bytes
            .iter()
            .enumerate()
            .map(|(i, &b)| if i % 3 == 2 { b & 0xE0 } else { b })
            .collect()
    };
    let expected_top19 = mask_19(&raw_b1);

    let cases: &[(&str, &str, EncodingMode, bool, bool, bool)] = &[
        (
            "libtiff_g3_1d",
            "tiff/strip19x6-libtiff-g3-1d.raw.hex",
            EncodingMode::Group3_1D,
            true,
            false,
            true,
        ),
        (
            "libtiff_g3_1d_fill",
            "tiff/strip19x6-libtiff-g3-1d-fill.raw.hex",
            EncodingMode::Group3_1D,
            true,
            true,
            true,
        ),
        (
            "libtiff_g3_1d_lsb",
            "tiff/strip19x6-libtiff-g3-1d-lsb.raw.hex",
            EncodingMode::Group3_1D,
            true,
            false,
            false,
        ),
        (
            "libtiff_g3_2d",
            "tiff/strip19x6-libtiff-g3-2d.raw.hex",
            EncodingMode::Group3_2D,
            true,
            false,
            true,
        ),
        (
            "libtiff_g3_2d_fill",
            "tiff/strip19x6-libtiff-g3-2d-fill.raw.hex",
            EncodingMode::Group3_2D,
            true,
            true,
            true,
        ),
        (
            "libtiff_g3_2d_lsb",
            "tiff/strip19x6-libtiff-g3-2d-lsb.raw.hex",
            EncodingMode::Group3_2D,
            true,
            false,
            false,
        ),
        (
            "libtiff_g4",
            "tiff/strip19x6-libtiff-g4.raw.hex",
            EncodingMode::Group4,
            false,
            false,
            true,
        ),
        (
            "libtiff_g4_lsb",
            "tiff/strip19x6-libtiff-g4-lsb.raw.hex",
            EncodingMode::Group4,
            false,
            false,
            false,
        ),
        (
            "pil_comp2_rle",
            "tiff/strip19x6-pillow-comp2-rle.raw.hex",
            EncodingMode::Group3_1D,
            false,
            true,
            true,
        ),
        (
            "magick_g4",
            "tiff/strip19x6-imagemagick-g4.raw.hex",
            EncodingMode::Group4,
            false,
            false,
            true,
        ),
        (
            "magick_fax",
            "tiff/strip19x6-imagemagick-fax.raw.hex",
            EncodingMode::Group3_1D,
            true,
            true,
            true,
        ),
    ];

    for &(name, fixture, encoding, eol, align, msb_first) in cases {
        let strip = read_hex_fixture(fixture);
        let mut opts = DecodeOptions::new(encoding, 19, Some(6));
        opts.end_of_line = eol;
        opts.rows_are_byte_aligned = align;
        opts.end_of_block = false;
        opts.msb_first = msb_first;
        opts.black_is_1 = false;
        opts.limits = Some(Limits::new(Some(19 * 6), Some(strip.len())));
        let (rows, packed) = decode_packed_all(&strip, opts);
        assert_eq!(rows, 6, "{}: row count", name);
        assert_eq!(mask_19(&packed), expected_top19, "{}: pixel mismatch", name);
    }
}

/// All 10 Go `golang.org/x/image@v0.48.0/ccitt` corpus variants (153x55
/// bw-gopher; BSD-3-Clause, see `test-files/go/LICENSE-GO`).
#[test]
fn go_ccitt_full_corpus_variants() {
    let g4 = read_hex_fixture("go/bw-gopher-g4.raw.hex");
    let g3 = read_hex_fixture("go/bw-gopher-g3.raw.hex");
    let aligned_g4 = read_hex_fixture("go/bw-gopher-aligned-g4.raw.hex");

    // Normal G4, G3, and byte-aligned G4.
    for &(name, data, encoding, aligned) in &[
        ("g4", g4.as_slice(), EncodingMode::Group4, false),
        ("g3", g3.as_slice(), EncodingMode::Group3_1D, false),
        (
            "aligned_g4",
            aligned_g4.as_slice(),
            EncodingMode::Group4,
            true,
        ),
    ] {
        let mut opts = DecodeOptions::new(encoding, 153, Some(55));
        opts.rows_are_byte_aligned = aligned;
        opts.black_is_1 = true;
        let (rows, hash) = decode_pbm_sha256(data, opts);
        assert_eq!(rows, 55, "{}", name);
        assert_eq!(hash, GO_GOPHER_NORMAL_SHA256, "{}", name);
    }

    // Exact pixel match between G3 and G4.
    let mut g4_pels: Vec<Vec<Color>> = Vec::new();
    decode(
        g4.iter().copied(),
        DecodeOptions::new(EncodingMode::Group4, 153, Some(55)),
        |t| g4_pels.push(pels(t, 153).collect()),
    )
    .unwrap();
    let mut g3_pels: Vec<Vec<Color>> = Vec::new();
    decode(
        g3.iter().copied(),
        DecodeOptions::new(EncodingMode::Group3_1D, 153, Some(55)),
        |t| g3_pels.push(pels(t, 153).collect()),
    )
    .unwrap();
    assert_eq!(g4_pels, g3_pels);

    // Inverted streams.
    for &(name, fixture, k, eol, align) in &[
        (
            "inverted_g3",
            "go/bw-gopher-inverted-g3.raw.hex",
            0,
            true,
            false,
        ),
        (
            "inverted_g4",
            "go/bw-gopher-inverted-g4.raw.hex",
            -1,
            false,
            false,
        ),
        (
            "inverted_aligned_g4",
            "go/bw-gopher-inverted-aligned-g4.raw.hex",
            -1,
            false,
            true,
        ),
    ] {
        let data = read_hex_fixture(fixture);
        let mut opts = DecodeOptions::pdf(k, 153);
        opts.end_of_line = eol;
        opts.rows_are_byte_aligned = align;
        opts.black_is_1 = true;
        let (rows, hash) = decode_pbm_sha256(&data, opts);
        assert_eq!(rows, 55, "{}", name);
        assert_eq!(hash, GO_GOPHER_INVERTED_SHA256, "{}", name);
    }

    // Truncated0 (0-padded, no RTC/EOFB).
    for &(name, fixture, k, eol) in &[
        (
            "truncated0_g3",
            "go/bw-gopher-truncated0-g3.raw.hex",
            0,
            true,
        ),
        (
            "truncated0_g4",
            "go/bw-gopher-truncated0-g4.raw.hex",
            -1,
            false,
        ),
    ] {
        let data = read_hex_fixture(fixture);
        let mut pdf_eob = DecodeOptions::pdf(k, 153);
        pdf_eob.end_of_line = eol;
        pdf_eob.black_is_1 = true;
        let (rows, hash) = decode_pbm_sha256(&data, pdf_eob);
        assert_eq!(rows, 55, "{} pdf EOB=true", name);
        assert_eq!(hash, GO_GOPHER_NORMAL_SHA256, "{} pdf EOB=true", name);

        let mut pdf_eof = DecodeOptions::pdf(k, 153);
        pdf_eof.end_of_line = eol;
        pdf_eof.end_of_block = false;
        pdf_eof.rows = None;
        pdf_eof.black_is_1 = true;
        let (rows, hash) = decode_pbm_sha256(&data, pdf_eof);
        assert_eq!(rows, 55, "{} pdf Rows=0", name);
        assert_eq!(hash, GO_GOPHER_NORMAL_SHA256, "{} pdf Rows=0", name);
    }

    // Truncated1 (1-padded trailing bits in final byte, Adobe Acrobat TIFF quirk).
    for &(name, fixture, k, eol) in &[
        (
            "truncated1_g3",
            "go/bw-gopher-truncated1-g3.raw.hex",
            0,
            true,
        ),
        (
            "truncated1_g4",
            "go/bw-gopher-truncated1-g4.raw.hex",
            -1,
            false,
        ),
    ] {
        let data = read_hex_fixture(fixture);
        let mut opts = DecodeOptions::pdf(k, 153);
        opts.end_of_line = eol;
        opts.end_of_block = false;
        opts.rows = Some(55);
        opts.black_is_1 = true;
        let (rows, hash) = decode_pbm_sha256(&data, opts);
        assert_eq!(rows, 55, "{}", name);
        assert_eq!(hash, GO_GOPHER_NORMAL_SHA256, "{}", name);
    }
}

/// Minimal G3 image (32x2, height-delimited TIFF strip with no trailing EOL/RTC).
/// From libtiff test suite (testfax3_bug_513.tiff, BSD).
#[test]
fn libtiff_g3_minimal() {
    #[rustfmt::skip]
    const TIFF: &[u8] = &[
        0x49, 0x49, 0x2a, 0x00, 0x30, 0x00, 0x00, 0x00, 0x00, 0x13, 0x54, 0x3a,
        0x1d, 0x0e, 0x87, 0x43, 0xa1, 0xd0, 0xe8, 0x74, 0x3a, 0x1d, 0x0e, 0x87,
        0x43, 0xa1, 0xd0, 0xe8, 0x70, 0x01, 0x1d, 0x0e, 0x87, 0x43, 0xa1, 0xd0,
        0xe8, 0x74, 0x3a, 0x1d, 0x0e, 0x87, 0x43, 0xa1, 0xd0, 0xe8, 0x74, 0x3a,
        0x0c, 0x00, 0x00, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x20, 0x00,
        0x00, 0x00, 0x01, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x00,
        0x00, 0x00, 0x02, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00,
        0x00, 0x00, 0x03, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x03, 0x00,
        0x00, 0x00, 0x06, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x11, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x08, 0x00,
        0x00, 0x00, 0x15, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00,
        0x00, 0x00, 0x16, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x00,
        0x00, 0x00, 0x17, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x28, 0x00,
        0x00, 0x00, 0x1a, 0x01, 0x05, 0x00, 0x01, 0x00, 0x00, 0x00, 0xbe, 0x00,
        0x00, 0x00, 0x1b, 0x01, 0x05, 0x00, 0x01, 0x00, 0x00, 0x00, 0xc6, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    ];
    let reader = std::io::Cursor::new(TIFF);
    let mut dec = TiffDecoder::new(reader).unwrap();
    let width = dec.get_tag(Tag::ImageWidth).unwrap().into_u32().unwrap();
    let height = dec.get_tag(Tag::ImageLength).unwrap().into_u32().unwrap();
    let off = dec.get_tag(Tag::StripOffsets).unwrap().into_u32().unwrap() as usize;
    let len = dec
        .get_tag(Tag::StripByteCounts)
        .unwrap()
        .into_u32()
        .unwrap() as usize;
    let strip = &TIFF[off..off + len];

    let strict_opts = DecodeOptions::new(EncodingMode::Group3_1D, width, Some(height));
    assert!(matches!(
        decode(strip.iter().copied(), strict_opts, |_| {}),
        Err(Error::Invalid)
    ));

    let mut opts = DecodeOptions::new(EncodingMode::Group3_1D, width, Some(height));
    opts.end_of_block = false;
    let mut pbm = Vec::new();
    let mut lines = Vec::new();
    decode(strip.iter().copied(), opts, |t| {
        assert!(t.iter().all(|&x| x < width) && t.windows(2).all(|w| w[0] < w[1]));
        render_pbm(t, width, &mut pbm);
        lines.push(t.to_vec());
    })
    .unwrap();
    assert_eq!(lines.len() as u32, height);
    assert_eq!(pbm, vec![0xaa, 0xaa, 0xaa, 0xaa, 0x55, 0x55, 0x55, 0x55]);
}

struct RefEntry {
    width: u32,
    height: u32,
    sha256: String,
}

fn load_reference_hashes() -> HashMap<String, RefEntry> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("test-files/reference-hashes.tsv");
    let content = std::fs::read_to_string(&path).expect("reference-hashes.tsv not found");
    let mut map = HashMap::new();
    for line in content.lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        assert!(f.len() == 5, "bad line: {}", line);
        map.insert(
            format!("{}:{}", f[1], f[0]),
            RefEntry {
                width: f[2].parse().unwrap(),
                height: f[3].parse().unwrap(),
                sha256: f[4].to_string(),
            },
        );
    }
    map
}

fn parse_raw_filename(name: &str) -> Option<(&str, u16)> {
    let name = name.strip_suffix(".raw")?;
    let (id, rest) = name.split_once('_')?;
    let width_str = rest.strip_prefix("0-w")?;
    let width = width_str.parse().ok()?;
    Some((id, width))
}

/// Decode all 36 errors/*.raw through the unified decoder and verify
/// SHA-256 of decoded PBM output matches libtiff reference hashes.
#[test]
fn unified_errors_match_libtiff_hashes() {
    let refs = load_reference_hashes();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("test-files/errors");
    let mut tested = 0;
    let mut failures = vec![];

    for entry in std::fs::read_dir(&dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let (id, _width) = match parse_raw_filename(&name) {
            Some(v) => v,
            None => continue,
        };
        let reference = match refs.get(&format!("errors:{}", id)) {
            Some(r) => r,
            None => {
                failures.push(format!("{}: no hash in TSV", id));
                tested += 1;
                continue;
            }
        };
        let data = std::fs::read(&path).unwrap();
        let opts = DecodeOptions::new(
            EncodingMode::Group4,
            reference.width,
            Some(reference.height),
        );
        let mut pbm = Vec::new();
        write!(pbm, "P4\n{} {}\n", reference.width, reference.height).unwrap();
        let mut decoded_rows = 0u32;
        if let Err(e) = decode(data.iter().copied(), opts, |t| {
            render_pbm(t, reference.width, &mut pbm);
            decoded_rows += 1;
        }) {
            failures.push(format!("{}: decode error {:?}", id, e));
            tested += 1;
            continue;
        }
        const EARLY_EOFB_ERRORS: &[(&str, u32)] = &[("105", 680), ("185", 68), ("192", 3012)];
        if decoded_rows != reference.height {
            if EARLY_EOFB_ERRORS
                .iter()
                .any(|&(early_id, expected_rows)| early_id == id && expected_rows == decoded_rows)
            {
                for _ in decoded_rows..reference.height {
                    render_pbm(&[], reference.width, &mut pbm);
                }
            } else {
                failures.push(format!(
                    "{}: decoded {} rows, expected {}",
                    id, decoded_rows, reference.height
                ));
                tested += 1;
                continue;
            }
        }
        let hash = sha256_hex(&pbm);
        if hash != reference.sha256 {
            failures.push(format!("{}: hash mismatch", id));
        }
        tested += 1;
    }
    assert_eq!(
        tested,
        refs.keys().filter(|key| key.starts_with("errors:")).count()
    );
    assert!(
        failures.is_empty(),
        "{} of {} failed:\n  {}",
        failures.len(),
        tested,
        failures.join("\n  ")
    );
}

/// Decode all files/*.fax and files/*.tiff through the unified decoder
/// and verify SHA-256 matches reference hashes.
#[test]
fn unified_files_match_libtiff_hashes() {
    let refs = load_reference_hashes();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("test-files/files");
    let mut tested = 0;
    let mut failures = vec![];

    for entry in std::fs::read_dir(&dir).unwrap() {
        let entry = entry.unwrap();
        let p = entry.path();
        let stem = p.file_stem().unwrap().to_string_lossy().to_string();

        let stream = if p.extension().is_some_and(|e| e == "fax") {
            std::fs::read(&p).unwrap()
        } else if p.extension().is_some_and(|e| e == "tiff") {
            let data = std::fs::read(&p).unwrap();
            let reader = std::io::Cursor::new(data.as_slice());
            let mut dec = TiffDecoder::new(reader).unwrap();
            let off = dec.get_tag(Tag::StripOffsets).unwrap().into_u32().unwrap() as usize;
            let len = dec
                .get_tag(Tag::StripByteCounts)
                .unwrap()
                .into_u32()
                .unwrap() as usize;
            data[off..off + len].to_vec()
        } else {
            continue;
        };

        let reference = match refs.get(&format!("files:{}", stem)) {
            Some(r) => r,
            None => {
                failures.push(format!("{}: no hash in TSV", stem));
                tested += 1;
                continue;
            }
        };

        let opts = DecodeOptions::new(
            EncodingMode::Group4,
            reference.width,
            Some(reference.height),
        );
        let mut pbm = Vec::new();
        write!(pbm, "P4\n{} {}\n", reference.width, reference.height).unwrap();
        let mut decoded_rows = 0u32;
        if let Err(e) = decode(stream.iter().copied(), opts, |t| {
            render_pbm(t, reference.width, &mut pbm);
            decoded_rows += 1;
        }) {
            failures.push(format!("{}: decode error {:?}", stem, e));
            tested += 1;
            continue;
        }
        const EARLY_EOFB_FILES: &[&str] = &["4", "6", "33", "44", "65", "71"];
        if decoded_rows != reference.height {
            if EARLY_EOFB_FILES.contains(&stem.as_str()) && decoded_rows < reference.height {
                for _ in decoded_rows..reference.height {
                    render_pbm(&[], reference.width, &mut pbm);
                }
            } else {
                failures.push(format!(
                    "{}: decoded {} rows, expected {}",
                    stem, decoded_rows, reference.height
                ));
                tested += 1;
                continue;
            }
        }
        let hash = sha256_hex(&pbm);
        if hash != reference.sha256 {
            failures.push(format!("{}: hash mismatch", stem));
        }
        tested += 1;
    }
    assert_eq!(
        tested,
        refs.keys().filter(|key| key.starts_with("files:")).count()
    );
    assert!(
        failures.is_empty(),
        "{} of {} failed:\n  {}",
        failures.len(),
        tested,
        failures.join("\n  ")
    );
}
