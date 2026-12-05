# fax

[![CI](https://github.com/pdf-rs/fax/actions/workflows/ci.yml/badge.svg)](https://github.com/pdf-rs/fax/actions/workflows/ci.yml)
[![Crates.io](https://img.shields.io/crates/v/fax.svg)](https://crates.io/crates/fax)
[![docs.rs](https://docs.rs/fax/badge.svg)](https://docs.rs/fax)
[![License: MIT](https://img.shields.io/crates/l/fax.svg)](https://github.com/pdf-rs/fax/blob/master/LICENSE)
[![MSRV 1.71](https://img.shields.io/badge/MSRV-1.71-blue.svg)](https://github.com/pdf-rs/fax/blob/master/Cargo.toml)

Pure-Rust CCITT Group 3 and Group 4 bi-level (1-bit black-and-white) image
decoder and Group 4 encoder for PDF (`CCITTFaxDecode`), TIFF, and raw fax
streams. `#![deny(unsafe_code)]`, `no_std` + `alloc` compatible, zero required
runtime dependencies.

## Quick Start

> **Note:** `fax::unified` is currently on `master` (ahead of `0.3.0` on
> crates.io and docs.rs). Use a git dependency until the next release:

```sh
cargo add fax --git https://github.com/pdf-rs/fax --branch master
```

### How decoded rows are represented

Every decoded scanline in `fax::unified` is yielded as a slice of **color-change
positions** (`&[u32]`), strictly increasing and `< width`. Every row implicitly
begins in white:

- `&[]` — all-white row
- `&[0]` — all-black row (switches to black immediately at pixel `0`)
- `&[2, 5]` on an 8-pixel row — pixels `0..2` white, `2..5` black, `5..8` white
  (an odd length ends in black)

Convert a row into whatever pixel format you need:

- **1-bit packed bytes (MSB-first):** call `Decoder::pack_row` or
  `fax::unified::pack_row` with a buffer of at least `(width + 7) / 8` bytes
  (unused trailing bits in the last byte are filled with white; panics if the
  buffer is too small).
- **Per-pixel colors / grayscale / RGB:** iterate `Color::White` and
  `Color::Black` pixels with `fax::decoder::pels(transitions, width)` (a shared
  helper, not deprecated) — e.g. map `Color::White => 255u8`, `Color::Black => 0u8`
  for 8-bit grayscale.

- **Bit polarity (`black_is_1`):** controls `pack_row` output bits only (never
  changes `transitions` or `pels`; packed output is always MSB-first regardless of
  compressed input `msb_first`):
  - `black_is_1 = false` (`DecodeOptions::pdf` / `DecodeOptions::new` default):
    `1` bit = white, `0` bit = black (matches PDF default and TIFF
    `PhotometricInterpretation = 1` / `BlackIsZero`).
  - `black_is_1 = true` (`DecodeOptions::tiff_*` default): `1` bit = black,
    `0` bit = white (matches PBM `P4`, `libtiff` strip output, and TIFF
    `PhotometricInterpretation = 0` / `WhiteIsZero`).

### Decode a TIFF CCITT strip (callback API)

Use `fax::unified::decode` for an infallible byte iterator (slices, `Vec<u8>`)
when you do not need `bytes_used()` or early abort. For height-delimited TIFF
strips, use `DecodeOptions::tiff_group4` / `tiff_rle` / `tiff_group3` with each
strip's actual row count (including a shorter final strip), and set `msb_first`
from TIFF `FillOrder` (`1` or absent → `true`, `2` → `false`):

```rust
use fax::decoder::pels;
use fax::unified::{decode, DecodeOptions};
use fax::Color;

fn decode_tiff_g4_strip_gray8(
    strip: &[u8],
    width: u32,
    strip_rows: u32,
    fill_order_lsb: bool,
) -> Vec<u8> {
    let mut opts = DecodeOptions::tiff_group4(width, strip_rows);
    opts.msb_first = !fill_order_lsb;

    let mut gray = Vec::new();
    decode(strip.iter().copied(), opts, |transitions| {
        gray.extend(pels(transitions, width).map(|c| match c {
            Color::White => 255u8,
            Color::Black => 0u8,
        }));
    })
    .expect("valid TIFF G4 strip");
    gray
}
```

### Decode a PDF `CCITTFaxDecode` stream (streaming API)

Use `DecodeOptions::pdf(k, columns)` to apply ISO 32000-1/2 §7.4.6 Table 11
defaults (PDF `/K` defaults to `0`, `/Columns` defaults to `1728`; `k < 0` =
Group 4, `k == 0` = Group 3 1D, `k > 0` = Group 3 mixed 1D/2D).

Use streaming `Decoder` when you want fallible I/O (such as
`std::io::Read::bytes()`, returning `Error::Reader`), 1-bit packed rows via
`pack_row`, early termination, or the exact byte offset consumed (`bytes_used()`).
For an in-memory slice, wrap items in `Ok::<u8, Infallible>`:

```rust
use std::convert::Infallible;
use fax::decoder::DecodeStatus;
use fax::unified::{DecodeOptions, Decoder, Limits};

fn decode_pdf_ccitt(stream: &[u8], k: i32, columns: u32, rows: Option<u32>) -> Vec<u8> {
    // Starts with PDF Table 11 defaults; override any fields present in /DecodeParms.
    let mut opts = DecodeOptions::pdf(k, columns);
    opts.rows = rows;                   // PDF /Rows (0 in PDF means None; used only when end_of_block = false)
    opts.end_of_line = false;           // PDF /EndOfLine
    opts.rows_are_byte_aligned = false; // PDF /EncodedByteAlign
    opts.end_of_block = true;           // PDF /EndOfBlock
    opts.black_is_1 = false;            // PDF /BlackIs1 (false: 1 = white, 0 = black)
    opts.damaged_rows_before_error = 0; // PDF /DamagedRowsBeforeError
    // Default Limits caps pixels at 65535^2 (~4.29 Gpx) with unbounded input bytes;
    // tighten both when decoding untrusted streams.
    opts.limits = Some(Limits::new(Some(64_000_000), Some(stream.len())));

    let row_bytes = ((u64::from(columns) + 7) / 8) as usize;
    let mut row_buf = vec![0u8; row_bytes];
    let mut out = Vec::new();

    let mut dec = Decoder::new(stream.iter().copied().map(Ok::<u8, Infallible>), opts)
        .expect("valid options");
    // DecodeStatus::Incomplete means one decoded row is ready to read (not "need more input").
    while let DecodeStatus::Incomplete = dec.advance().expect("valid CCITT stream") {
        dec.pack_row(&mut row_buf);
        out.extend_from_slice(&row_buf);
    }
    out
}
```

### Format-to-options cheat sheet

For all three TIFF constructors below, pass the strip's actual height as
`strip_rows` (`0` decodes zero rows, unlike PDF `/Rows = 0` for unknown height)
and set `msb_first = fill_order != 2` (TIFF `FillOrder = 1` or absent is
MSB-first; `2` is LSB-first). All three set `black_is_1 = true` (TIFF 6.0 /
`libtiff` convention: CCITT white = `0`, black = `1`, matching `WhiteIsZero`),
`end_of_block = false`, and `allow_eof = false`.

| Format | Constructor & key options |
|---|---|
| PDF `CCITTFaxDecode` | `DecodeOptions::pdf(k, columns)` (`k` defaults to `0`, `columns` to `1728`); override `rows` (`None` if `/Rows = 0`), `end_of_line`, `rows_are_byte_aligned`, `end_of_block`, `black_is_1`, `damaged_rows_before_error` from `/DecodeParms` |
| TIFF Compression 4 (Group 4) | `DecodeOptions::tiff_group4(w, strip_rows)` |
| TIFF Compression 2 (CCITT RLE) | `DecodeOptions::tiff_rle(w, strip_rows)` (1D, no EOLs, each row padded to a byte boundary) |
| TIFF Compression 3 (Group 3) | `DecodeOptions::tiff_group3(w, strip_rows, t4_options)?` (tag 292, pass `0` when absent; bit 0 = 2D, bit 1 = uncompressed → `Error::Unsupported`, bit 2 = `FILLBITS` byte-aligned EOLs) |

### Termination rules (`end_of_block`, `rows`, `allow_eof`)

`fax::unified` never synthesizes trailing white rows when a stream ends early;
count emitted rows if your caller requires an exact height.

| `end_of_block` | `rows` | `allow_eof` | Behavior |
|---|---|---|---|
| `true` (PDF default) | any (**ignored**) | `true` / `false` | Stops at end-of-block marker (EOFB for Group 4, 6-EOL RTC for Group 3). Clean EOF without a marker returns `End` if `allow_eof = true`, or `Error::Invalid` if `false`. |
| `false` (TIFF strips) | `Some(h)` | `false` (`new` default) | Stops after `h` rows (`Some(0)` emits 0 rows) or on an early marker. Premature EOF returns `Error::Invalid`. |
| `false` | `Some(h)` | `true` | Stops after `h` rows, on an early marker, or at clean EOF on a row boundary. |
| `false` | `None` | `true` | Stops on an early marker or at clean EOF on a row boundary. (`allow_eof = false` is rejected by `Decoder::new` with `Error::Invalid`.) |

### Encode a Group 4 image

```rust
use fax::encoder::Encoder;
use fax::{Color, VecWriter};

fn encode_g4(rows: &[Vec<Color>], width: u32) -> Vec<u8> {
    let mut enc = Encoder::new(VecWriter::new());
    for row in rows {
        enc.encode_line(row.iter().copied(), width).unwrap();
    }
    // First `.finish()` writes the Group 4 EOFB marker and returns the `VecWriter`;
    // second `.finish()` pads the final byte and returns `Vec<u8>`.
    enc.finish().unwrap().finish()
}
```

## Glossary & Supported Features

**Terms:** **1D** codes each row independently as run lengths; **2D** codes a
row relative to the previous row; **EOL** = end-of-line marker; **EOFB** =
Group 4 end-of-facsimile-block marker; **RTC** = Group 3 return-to-control
marker (6 consecutive EOLs); **EOD** = end-of-data byte boundary.

- **Unified decoder (`fax::unified`):**
  - Group 4 / MMR (two-dimensional; ITU-T T.6, PDF `K < 0`, TIFF Compression 4)
  - Group 3 1D / MH (one-dimensional; ITU-T T.4, PDF `K == 0`, TIFF Compression 2 & 3)
  - Group 3 2D / MR (mixed 1D/2D; ITU-T T.4, PDF `K > 0`, TIFF Compression 3 with `T4Options` bit 0)
  - Full ISO 32000-1 / ISO 32000-2 §7.4.6 (`CCITTFaxDecode` Table 11) parameter set via `DecodeOptions::pdf`: `K`, `EndOfLine`, `EncodedByteAlign` (pre-line byte alignment and TIFF `FILLBITS`), `Columns`, `Rows`, `EndOfBlock`, `BlackIs1`, `DamagedRowsBeforeError` (for `K >= 0` with `EndOfLine = true`), and clean EOF termination (`allow_eof`)
  - TIFF 6.0 / RFC 3949 framing: height-delimited strips (`end_of_block = false`), `FillOrder` 1 (MSB-first) and 2 (LSB-first), `FILLBITS`, and libtiff 2D RTC markers
  - Wide scanlines (`>= 2624` px via chained make-up codes), `u32` dimensions, explicit `Limits` (`max_pixels`, `max_input_bytes`), zero-dependency cooperative cancellation via `DecodeOptions::stop` (`StopCheck` / `StopReason`, compatible with `enough`, `Arc<AtomicBool>`, or any closure), canonical white-first transitions (`< columns`), 1-bit row packing (`pack_row`), and exact logical byte offset (`Decoder::bytes_used()`) vs pulled bytes including lookahead (`Decoder::bytes_consumed()`)
- **Encoder (`fax::encoder`):** Group 4 (T.6 / MMR).
- **Shared helpers & legacy decoders (`fax::decoder`):** Shared `DecodeStatus` and `pels` helpers (used with `fax::unified`), plus the original Group 3 / Group 4 decoders preserved unchanged for backwards compatibility.

## Not Supported (Deliberate Strictness & Scope)

- **Uncompressed mode:** ITU-T T.4/T.6 uncompressed extension codes (TIFF `T4Options`/`T6Options` bit 1) return `Error::Unsupported` (not part of Baseline TIFF or PDF `CCITTFaxDecode`, and also unsupported by `libtiff`, Poppler, MuPDF, and `hayro-ccitt`).
- **Non-canonical zero-length runs in `fax::unified`:** Interior zero-length 1D runs and certain non-canonical 2D zero-length horizontal runs emitted by legacy encoders (such as AccuSoft ImageGear in libtiff's `testfax4.tiff`) are rejected with `Error::Invalid` so emitted transitions stay strictly increasing and `< columns`. Legacy `fax::decoder::Group4Decoder` remains available where non-canonical compatibility is required.
- **Concealment outside Group 3 + EOL:** `DamagedRowsBeforeError` applies only to Group 3 (`K >= 0`) with `EndOfLine = true` per ISO 32000-1/2; Group 4 and EOL-less streams do not conceal damaged rows, and overlong runs are never silently clamped.
- **No synthetic trailing row padding in `fax::unified`:** Early end-of-block (EOFB/RTC) markers stop at the decoded rows (only legacy `fax::decoder::decode_g4` pads missing rows with white).
- **Group 3 encoding:** Not implemented (Group 4 encoding only).
- **Container framing:** TIFF `Orientation`, `PhotometricInterpretation` inversion, multi-strip/tile assembly, and PDF filter chains or `/Decode` arrays are handled by the container caller.

## Cargo Features

- **`std`** *(default)*: Enables `std::error::Error` implementations and debug
  printing helpers on `ByteReader`. Disable with `default-features = false` for
  `no_std` + `alloc` targets.
- **`debug`** *(optional, implies `std`)*: Enables verbose debug logging.

## Community

You can ask questions on [Zulip](https://type.zulipchat.com/#narrow/stream/209232-pdf/topic/fax.20.2F.20master).

## License

MIT
