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

### Choosing an entry point (`fax::unified`)

| Input | Row-by-row control / packing / `bytes_used()` | Simple callback |
|---|---|---|
| In-memory `&[u8]` (**fastest**, 64-bit bulk refills) | `Decoder::from_slice` | `decode_slice` |
| Streaming byte iterator (`Read::bytes()`, fallible or infallible) | `Decoder::new` | `decode` |

### How decoded rows are represented

Every decoded scanline in `fax::unified` is represented as a slice of
**color-change positions** (`&[u32]`), strictly increasing and `< columns`.
Every row implicitly begins in white:

- `&[]` — all-white row
- `&[0]` — all-black row (switches to black immediately at pixel `0`)
- `&[2, 5]` on an 8-pixel row — pixels `0..2` white, `2..5` black, `5..8` white
  (an odd length ends in black)

Each `Row` returned by `Decoder::next_row()` converts directly into the pixel
representation you need:

- **1-bit packed bytes (MSB-first):** call `row.pack(&mut buf)` with a buffer of
  at least `row.packed_len()` (or `dec.packed_row_len()`, i.e. `ceil(columns / 8)`)
  bytes. Configure bit polarity with `.with_black_is_1(...)` and unused trailing
  bits on non-multiple-of-8 widths with `.with_tail_bits(TailBits::White | TailBits::Zero)`.
- **Per-pixel colors / grayscale / RGB:** iterate `Color::White` and
  `Color::Black` via `row.pels()` (or `fax::unified::pels(transitions, width)`
  in callbacks) — e.g. map `Color::White => 255u8`, `Color::Black => 0u8`.
- **Bit polarity (`black_is_1`):** controls `pack` / `pack_row` output bits only
  (never changes `transitions` or `pels`; packed output is always MSB-first
  regardless of compressed input `msb_first`):
  - `black_is_1 = false` (`DecodeOptions::pdf` / `DecodeOptions::new` default):
    `1` bit = white, `0` bit = black (matches PDF default and TIFF
    `PhotometricInterpretation = 1` / `BlackIsZero`).
  - `black_is_1 = true` (`DecodeOptions::tiff_*` default): `1` bit = black,
    `0` bit = white (matches PBM `P4`, `libtiff` strip output, and TIFF
    `PhotometricInterpretation = 0` / `WhiteIsZero`).

### Decode a TIFF CCITT strip (slice callback API)

For height-delimited TIFF strips, use `DecodeOptions::tiff_group4` /
`tiff_rle` / `tiff_group3` with each strip's actual row count (including a
shorter final strip), and set `.with_msb_first(!fill_order_lsb)` from TIFF
`FillOrder` (`1` or absent → `true`, `2` → `false`):

```rust
use fax::unified::{decode_slice, pels, Color, DecodeOptions};

fn decode_tiff_g4_strip_gray8(
    strip: &[u8],
    width: u32,
    strip_rows: u32,
    fill_order_lsb: bool,
    min_is_black: bool, // TIFF PhotometricInterpretation: 0 (WhiteIsZero) => false, 1 (BlackIsZero) => true
) -> Vec<u8> {
    let opts = DecodeOptions::tiff_group4(width, strip_rows)
        .with_msb_first(!fill_order_lsb);

    let (white_px, black_px) = if min_is_black { (0u8, 255u8) } else { (255u8, 0u8) };
    let mut gray = Vec::new();
    decode_slice(strip, opts, |transitions| {
        gray.extend(pels(transitions, width).map(|c| match c {
            Color::White => white_px,
            Color::Black => black_px,
        }));
    })
    .expect("valid TIFF G4 strip");
    gray
}
```

### Decode a PDF `CCITTFaxDecode` stream (slice streaming API)

Use `DecodeOptions::pdf(k, columns)` to apply ISO 32000-1/2 §7.4.6 Table 11
defaults (PDF `/K` defaults to `0`, `/Columns` defaults to `1728`; `k < 0` =
Group 4, `k == 0` = Group 3 1D, `k > 0` = Group 3 mixed 1D/2D).

Use `Decoder::from_slice` (or `Decoder::new` for fallible `Read::bytes()`) when
you want row-by-row 1-bit packing via `row.pack(...)`, early abort, or the exact
logical byte offset consumed (`dec.bytes_used()`):

```rust
use fax::unified::{DecodeOptions, Decoder, Limits, TailBits, Termination};

fn decode_pdf_ccitt(
    stream: &[u8],
    k: i32,
    columns: u32,
    rows: Option<u32>,
    end_of_block: bool,
) -> Vec<u8> {
    let termination = match (end_of_block, rows) {
        (true, _) => Termination::Marker,
        (false, Some(h)) => Termination::Height(h),
        (false, None) => Termination::Eof,
    };
    let opts = DecodeOptions::pdf(k, columns)
        .with_termination(termination)
        .with_end_of_line(false)           // PDF /EndOfLine
        .with_byte_aligned(false)          // PDF /EncodedByteAlign
        .with_black_is_1(false)            // PDF /BlackIs1 (false: 1 = white, 0 = black)
        .with_tail_bits(TailBits::White)   // or TailBits::Zero for zero-padded tail bits
        .with_damaged_rows_before_error(0) // PDF /DamagedRowsBeforeError
        // Default Limits caps pixels at 65535^2 (~4.29 Gpx) with unbounded input bytes;
        // tighten both when decoding untrusted streams.
        .with_limits(Some(Limits::new(Some(64_000_000), Some(stream.len()))));

    let mut dec = Decoder::from_slice(stream, opts).expect("valid options");
    let mut row_buf = vec![0u8; dec.packed_row_len()];
    let mut out = Vec::new();

    while let Some(row) = dec.next_row().expect("valid CCITT stream") {
        row.pack(&mut row_buf);
        out.extend_from_slice(&row_buf);
    }
    out
}
```

### Format-to-options cheat sheet

For all three TIFF constructors below, pass the strip's actual height as
`strip_rows` (`0` decodes zero rows, unlike PDF `/Rows = 0` for unknown height)
and set `.with_msb_first(fill_order != 2)` (TIFF `FillOrder = 1` or absent is
MSB-first; `2` is LSB-first). All three set `black_is_1 = true` (TIFF 6.0 /
`libtiff` convention: CCITT white = `0`, black = `1`, matching `WhiteIsZero`),
`Termination::Height(strip_rows)`, and `allow_eof = false`.

| Format | Constructor & key options |
|---|---|
| PDF `CCITTFaxDecode` | `DecodeOptions::pdf(k, columns)` (`k` defaults to `0`, `columns` to `1728`); refine `.with_termination(...)`, `.with_end_of_line(...)`, `.with_byte_aligned(...)`, `.with_black_is_1(...)`, `.with_damaged_rows_before_error(...)` from `/DecodeParms` |
| TIFF Compression 4 (Group 4) | `DecodeOptions::tiff_group4(w, strip_rows)` (or `tiff_group4_with_options(w, strip_rows, t6_options)?` to reject tag 293 bit 1 uncompressed mode) |
| TIFF Compression 2 (CCITT RLE) | `DecodeOptions::tiff_rle(w, strip_rows)` (1D, no EOLs, each row padded to a byte boundary) |
| TIFF Compression 3 (Group 3) | `DecodeOptions::tiff_group3(w, strip_rows, t4_options)?` (tag 292, pass `0` when absent; bit 0 = 2D, bit 1 = uncompressed → `Error::Unsupported`, bit 2 = `FILLBITS` byte-aligned EOLs) |

### Termination rules (`Termination` & `allow_eof`)

`fax::unified` never synthesizes trailing white rows when a stream ends early;
count emitted rows if your caller requires an exact height.

| `Termination` | `allow_eof` | Behavior |
|---|---|---|
| `Termination::Marker` (PDF default) | `true` / `false` | Stops at end-of-block marker (EOFB for Group 4, 6-EOL RTC for Group 3). Clean EOF without a marker ends cleanly if `allow_eof = true`, or returns `Error::Invalid` if `false`. |
| `Termination::Height(h)` (TIFF strips) | `false` (`new` / `tiff_*`) / `true` | Stops after `h` rows (`Height(0)` emits 0 rows and reads 0 bytes) or on an early marker. Premature EOF returns `Error::Invalid` unless `allow_eof = true`. |
| `Termination::Eof` | always `true` | Stops on an early marker or at clean EOF on a row boundary (markerless stream of unknown height). |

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
  - TIFF 6.0 / RFC 3949 framing: height-delimited strips (`Termination::Height`), `FillOrder` 1 (MSB-first) and 2 (LSB-first), `FILLBITS`, libtiff 2D RTC markers, and real-world 2D zero-length run compatibility (AccuSoft ImageGear / `testfax4.tiff`) while emitting strictly canonical transitions
  - Wide scanlines (`>= 2624` px via chained make-up codes), `u32` dimensions, explicit `Limits` (`max_pixels`, `max_input_bytes`), zero-dependency cooperative cancellation via `DecodeOptions::with_stop` (`StopCheck` / `StopReason`, compatible with `enough`, `Arc<AtomicBool>`, or any closure), canonical white-first transitions (`< columns`), 1-bit row packing (`Row::pack` / `pack_row` / `pack_row_with_tail` with `TailBits::White` or `TailBits::Zero`), and exact logical byte offset (`Decoder::bytes_used()`) vs pulled bytes including lookahead (`Decoder::bytes_loaded()`)
- **Encoder (`fax::encoder`):** Group 4 (T.6 / MMR).
- **Legacy decoders (`fax::decoder`):** The original `0.3` Group 3 / Group 4 decoders (`decode_g3`, `decode_g4`, `Group4Decoder`, `DecodeStatus`) preserved unchanged for backwards compatibility.

## Not Supported (Deliberate Strictness & Scope)

- **Uncompressed mode:** ITU-T T.4/T.6 uncompressed extension codes (TIFF `T4Options`/`T6Options` bit 1) return `Error::Unsupported` (not part of Baseline TIFF or PDF `CCITTFaxDecode`, and also unsupported by `libtiff`, Poppler, MuPDF, and `hayro-ccitt`).
- **Non-canonical interior 1D zero-length runs in `fax::unified`:** Interior zero-length 1D runs and repeated zero-length 2D flips at the same coordinate are rejected with `Error::Invalid` so decoding stays bounded and emitted transitions stay strictly increasing and `< columns`. (Single zero-length 2D color flips emitted by legacy encoders such as AccuSoft ImageGear / `libtiff`'s `testfax4.tiff` are accepted for `libtiff` run-based reference-line parity and collapsed in public transitions.)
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
