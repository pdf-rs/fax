//! Unified CCITT Group 3 / Group 4 decoder.
//!
//! Provides a single [`Decoder`] struct (and callback helper [`decode`]) that
//! handles Group 4 (ITU-T T.6 / MMR, 2D), Group 3 1D (ITU-T T.4 MH, run-length
//! per row), and Group 3 2D (ITU-T T.4 MR, mixed 1D/2D) coding through
//! [`DecodeOptions`], supporting the full PDF `CCITTFaxDecode` parameter set
//! (ISO 32000-1/2 §7.4.6 Table 11) as well as TIFF CCITT strips.
//!
//! Use [`decode`] when you have an infallible byte iterator (such as a slice)
//! and do not need [`Decoder::bytes_used`] or early abort. Use [`Decoder`] for
//! fallible byte sources (such as `std::io::Read::bytes()`, surfacing I/O
//! errors as [`Error::Reader`]), 1-bit row packing via [`Decoder::pack_row`],
//! or exact stream-end byte offsets via [`Decoder::bytes_used`].
//!
//! **Abbreviations:** **EOL** = end-of-line marker; **EOFB** = Group 4
//! end-of-facsimile-block marker; **RTC** = Group 3 return-to-control marker
//! (6 consecutive EOLs); **EOD** = end-of-data byte boundary.
//!
//! # Examples
//!
//! Decode a PDF Group 4 (`K = -1`) stream into 1-bit packed bytes:
//!
//! ```
//! use std::convert::Infallible;
//! use fax::decoder::DecodeStatus;
//! use fax::unified::{DecodeOptions, Decoder};
//!
//! // Width 4: row 0 = [W, W, B, B] (`0000101`), row 1 = [W, W, W, B] (`0111`), EOFB (`000000000001` x2)
//! let stream = [0x0A, 0xE0, 0x02, 0x00, 0x20];
//! let mut dec = Decoder::new(
//!     stream.iter().copied().map(Ok::<u8, Infallible>),
//!     DecodeOptions::pdf(-1, 4),
//! )
//! .unwrap();
//!
//! let mut packed_rows = Vec::new();
//! let mut row = [0u8; 1];
//! // DecodeStatus::Incomplete means one decoded row is ready (not "need more input").
//! while let DecodeStatus::Incomplete = dec.advance().unwrap() {
//!     dec.pack_row(&mut row);
//!     packed_rows.push(row[0]);
//! }
//! // PDF default BlackIs1=false: 1 = white, 0 = black (unused tail bits are white)
//! assert_eq!(packed_rows, vec![0b1100_1111, 0b1110_1111]);
//! assert_eq!(dec.bytes_used(), stream.len());
//! ```
//!
//! Decode a markerless, height-delimited TIFF Group 4 strip:
//!
//! ```
//! use fax::unified::{decode, DecodeOptions};
//!
//! let strip = [0x0A, 0xE0]; // two 4-pixel rows without EOFB
//! let opts = DecodeOptions::tiff_group4(4, 2);
//!
//! let mut transitions = Vec::new();
//! decode(strip.iter().copied(), opts, |t| transitions.push(t.to_vec())).unwrap();
//! assert_eq!(transitions, vec![vec![2], vec![3]]);
//! ```
//!
//! # Supported PDF and TIFF options
//!
//! - `encoding`: [`EncodingMode::Group4`] (T.6 / PDF `K < 0` / TIFF Compression 4),
//!   [`EncodingMode::Group3_1D`] (T.4 1D / PDF `K == 0` / TIFF Compression 2 & 3),
//!   [`EncodingMode::Group3_2D`] (T.4 2D / PDF `K > 0` / TIFF Compression 3 with `T4Options` bit 0).
//!   Use [`DecodeOptions::pdf`] for PDF `CCITTFaxDecode`, or
//!   [`DecodeOptions::tiff_rle`] / [`DecodeOptions::tiff_group3`] /
//!   [`DecodeOptions::tiff_group4`] for TIFF 6.0 strips.
//! - `columns`: image width in pixels (must be `>= 1`; PDF `Columns`, TIFF `ImageWidth`).
//! - `rows`: expected height in rows (`None` for PDF `Rows = 0` or unknown height;
//!   `Some(h)` for height-delimited TIFF strips or PDF `EndOfBlock = false`).
//! - `end_of_line`: when `true`, requires an EOL marker before every row (for all
//!   encoding modes, including Group 4); when `false`, EOL markers are optional and
//!   accepted if present (matching ISO 32000-1/2 `EndOfLine`).
//! - `rows_are_byte_aligned`: byte alignment for encoded lines — handles both
//!   pre-line byte padding (PDF `EncodedByteAlign`, TIFF Compression 2) and
//!   TIFF `T4Options` bit 2 (`FILLBITS`) / TIFF-F (RFC 3949), where zero-padding
//!   precedes each EOL so the EOL ends on a byte boundary.
//! - `end_of_block`: when `true` (PDF default), marker termination (EOFB for Group 4,
//!   6-EOL RTC for Group 3) takes precedence over `rows`; when `false`, decoding stops
//!   at `rows` (if set) or an early EOB marker.
//! - `allow_eof`: when `true` (set by [`DecodeOptions::pdf`]), clean end of input at
//!   a row boundary ends decoding with [`DecodeStatus::End`] (even when `end_of_block`
//!   is `true` and the EOB marker is omitted, or when `end_of_block` is `false` and
//!   `rows` is `None` or larger than the stream). When `false` (default in
//!   [`DecodeOptions::new`]), missing markers and truncated strips return
//!   [`Error::Invalid`].
//! - `black_is_1`: pixel polarity for packed 1-bit output via [`Decoder::pack_row`]
//!   and [`pack_row`] (`false` = PDF default `1 = white, 0 = black`; `true` =
//!   `1 = black, 0 = white`). [`Decoder::transitions`] always yields canonical
//!   white-first CCITT transitions.
//! - `damaged_rows_before_error`: error concealment for Group 3 streams with
//!   `end_of_line = true` (PDF `DamagedRowsBeforeError`).
//! - `msb_first`: bit order within bytes (`true` for MSB-first / PDF / TIFF
//!   `FillOrder = 1`, `false` for LSB-first / TIFF `FillOrder = 2`).
//! - `limits`: [`Limits`] bounding total decoded pixels and total input bytes pulled
//!   from the reader.
//! - `stop`: [`StopCheck`] cooperative cancellation handle (defaults to
//!   [`StopCheck::none()`], zero-cost and non-allocating; bridgeable from
//!   `Arc<AtomicBool>`, `enough`, `tokio_util::CancellationToken`, or any
//!   closure with zero extra dependencies).
//!
//! # What is not supported (deliberate strictness and scope)
//!
//! - **Uncompressed mode:** ITU-T T.4/T.6 extension codes (`0000001xxx` in 2D
//!   and `000000001111` in 1D; TIFF `T4Options`/`T6Options` bit 1) return
//!   [`Error::Unsupported`].
//! - **Non-canonical zero-length runs:**
//!   - 1D decoding rejects interior zero-length runs (only a leading white
//!     zero-length run is permitted to start a line with black).
//!   - 2D Horizontal mode rejects non-canonical zero-length `a1a2` runs before
//!     `columns` (e.g., AccuSoft ImageGear's `H(white=0, black=0)` followed by
//!     `Pass` over `[0, 0]`, as seen in libtiff's `testfax4.tiff`). All emitted
//!     transitions remain strictly increasing and strictly `< columns`. Legacy
//!     [`crate::decoder::Group4Decoder`] remains available if non-canonical
//!     compatibility is needed.
//! - **Out-of-spec row recovery:** `damaged_rows_before_error` applies only
//!   when `end_of_line` is `true` and `encoding` is Group 3 (`K >= 0`), per
//!   ISO 32000-1/2 §7.4.6 Table 11. Group 4 (`K < 0`) and EOL-less streams do
//!   not perform damaged-row concealment, and rows whose runs overshoot
//!   `columns` are never silently clamped.
//! - **No synthetic trailing white padding:** Neither [`Decoder::advance`] nor
//!   [`decode`] pads short or early-EOFB/RTC streams up to `rows` (only legacy
//!   [`crate::decoder::decode_g4`] preserves trailing white padding).
//! - **Container concerns:** This crate decodes raw CCITT bitstreams only.
//!   TIFF `Orientation`, `PhotometricInterpretation`, multi-strip/tile
//!   assembly, and PDF filter chains or `/Decode` arrays are handled by the
//!   container caller.
//! - **Encoding:** Only Group 4 encoding is currently provided (via
//!   [`crate::encoder::Encoder`]); Group 3 1D/2D encoding is not implemented.

mod decode;
mod reader;
mod rtc;
mod stop;
mod tables;

pub use reader::{ByteSource, SliceInput};
pub use stop::{StopCheck, StopReason};

use alloc::vec::Vec;
use core::convert::Infallible;
use core::fmt;
use core::mem;

use crate::decoder::{DecodeError, DecodeStatus};

use decode::{decode_1d_line, decode_2d_line};
use reader::UnifiedReader;
use rtc::{is_direct_g3_rtc, probe_and_consume_rtc, PrepareOutcome, EOFB};

/// Error type for the unified decoder.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error<E> {
    /// Error from the underlying reader.
    Reader(E),
    /// Invalid or malformed data (or invalid [`DecodeOptions`]).
    Invalid,
    /// Unsupported feature (e.g., uncompressed extension mode).
    Unsupported,
    /// A configured resource limit in [`Limits`] was exceeded.
    LimitExceeded,
    /// Decoding was stopped via [`DecodeOptions::stop`].
    Stopped(StopReason),
}

impl<E> From<StopReason> for Error<E> {
    fn from(reason: StopReason) -> Self {
        Error::Stopped(reason)
    }
}

impl<E> Error<E> {
    /// Transform the underlying reader error type.
    pub fn map_reader<F>(self, f: impl FnOnce(E) -> F) -> Error<F> {
        match self {
            Error::Reader(e) => Error::Reader(f(e)),
            Error::Invalid => Error::Invalid,
            Error::Unsupported => Error::Unsupported,
            Error::LimitExceeded => Error::LimitExceeded,
            Error::Stopped(reason) => Error::Stopped(reason),
        }
    }
}

impl Error<Infallible> {
    /// Convert an infallible-reader error (for example from
    /// [`DecodeOptions::tiff_group3`]) into an [`Error`] with any reader error
    /// type `E`.
    pub fn into_error<E>(self) -> Error<E> {
        self.map_reader(|e| match e {})
    }
}

impl<E> From<DecodeError<E>> for Error<E> {
    fn from(e: DecodeError<E>) -> Self {
        match e {
            DecodeError::Reader(e) => Error::Reader(e),
            DecodeError::Invalid => Error::Invalid,
            DecodeError::Unsupported => Error::Unsupported,
        }
    }
}

impl<E> fmt::Display for Error<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Reader(_) => write!(f, "reader error"),
            Error::Invalid => write!(f, "invalid data"),
            Error::Unsupported => write!(f, "unsupported feature"),
            Error::LimitExceeded => write!(f, "resource limit exceeded"),
            Error::Stopped(reason) => write!(f, "{}", reason),
        }
    }
}

#[cfg(feature = "std")]
impl<E: std::error::Error> std::error::Error for Error<E> {}

/// Coding mode for CCITT fax decoding.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncodingMode {
    /// Group 4 two-dimensional coding (ITU-T T.6 / MMR / PDF `K < 0` / TIFF Compression 4).
    Group4,
    /// Group 3 one-dimensional coding (ITU-T T.4 MH / PDF `K == 0` / TIFF Compression 2 & 3).
    Group3_1D,
    /// Group 3 mixed 1D/2D coding (ITU-T T.4 MR / PDF `K > 0` / TIFF Compression 3 with 2D flag).
    ///
    /// Decoding selects 1D vs 2D per line from the T.4 tag bit (`1` = 1D, `0` = 2D).
    Group3_2D,
}

/// Resource limits for untrusted input.
///
/// [`Limits::default()`] caps total decoded pixels at `65535 * 65535`
/// (~4.29 Gpx, or ~512 MiB as 1-bit packed pixels) and leaves `max_input_bytes`
/// unbounded. Lower both limits when decoding untrusted inputs.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Limits {
    /// Maximum total decoded pixels. `None` = unlimited.
    ///
    /// Marker-terminated decoding counts the rows it emits. Height-delimited
    /// decoding checks the configured height before pulling input.
    pub max_pixels: Option<u64>,
    /// Maximum input bytes pulled from the underlying iterator (including
    /// lookahead, EOL skipping, damaged-row resync, and trailing markers).
    /// `None` = unlimited.
    ///
    /// Note: when `DecodeOptions::allow_eof` is `true` and decoding reaches a
    /// clean row boundary at exactly `max_input_bytes`, the decoder probes the
    /// iterator once to distinguish genuine EOF (`None`) from truncated data
    /// (`Some(_)` -> `Error::LimitExceeded`).
    pub max_input_bytes: Option<usize>,
}

impl Limits {
    /// Construct limits with explicit pixel and input-byte caps.
    pub fn new(max_pixels: Option<u64>, max_input_bytes: Option<usize>) -> Self {
        Limits {
            max_pixels,
            max_input_bytes,
        }
    }

    /// Construct unbounded limits (no pixel or input-byte cap).
    pub fn unbounded() -> Self {
        Limits {
            max_pixels: None,
            max_input_bytes: None,
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            // Default to u16 x u16 range (~4.29 Gpx / ~512 MiB packed).
            // Lower explicitly for untrusted inputs or raise for larger images.
            max_pixels: Some(u64::from(u16::MAX) * u64::from(u16::MAX)),
            max_input_bytes: None,
        }
    }
}

/// Options for the unified CCITT decoder.
///
/// [`DecodeOptions::default()`] configures Group 4 coding with PDF's default
/// width (`1728` columns), `end_of_block = true`, `allow_eof = false`,
/// `msb_first = true`, and [`Limits::default()`]. Prefer [`DecodeOptions::pdf`]
/// for PDF `CCITTFaxDecode`, [`DecodeOptions::tiff_rle`] /
/// [`DecodeOptions::tiff_group3`] / [`DecodeOptions::tiff_group4`] for TIFF 6.0
/// strips, or [`DecodeOptions::new`] for custom strict CCITT streams.
///
/// # Termination policy (`end_of_block`, `rows`, and `allow_eof`)
///
/// | `end_of_block` | `rows` | `allow_eof` | Behavior |
/// |---|---|---|---|
/// | `true` (PDF default) | any (**ignored**) | `true` / `false` | Stops at EOFB/RTC; clean EOF without a marker returns [`DecodeStatus::End`] if `allow_eof` is `true`, or [`Error::Invalid`] if `false`. |
/// | `false` (TIFF strips) | `Some(h)` | `false` (`new` default) | Stops after `h` rows (`Some(0)` emits 0 rows) or on an early marker; premature EOF returns [`Error::Invalid`]. |
/// | `false` | `Some(h)` | `true` | Stops after `h` rows, on an early marker, or at clean EOF on a row boundary. |
/// | `false` | `None` | `true` | Stops on an early marker or at clean EOF on a row boundary (`allow_eof = false` returns [`Error::Invalid`] from [`Decoder::new`]). |
///
/// Neither [`Decoder::advance`] nor [`decode`] synthesizes trailing all-white
/// padding rows; both entry points emit the exact same decoded rows. (Legacy
/// [`crate::decoder::decode_g4`] preserves its existing white-padding behavior.)
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct DecodeOptions {
    /// Image width in pixels (must be `>= 1`).
    pub columns: u32,
    /// Expected height in rows when `end_of_block` is `false`.
    /// Ignored when `end_of_block` is `true`.
    pub rows: Option<u32>,
    /// Coding mode (Group 4, Group 3 1D, Group 3 2D).
    pub encoding: EncodingMode,
    /// Enable byte alignment for encoded lines.
    ///
    /// Accepts both byte-alignment conventions when `end_of_line` is `true`:
    /// ITU-T T.4 / TIFF `T4Options` bit 2 (`FILLBITS`), where zero fill bits
    /// precede each EOL so the EOL *ends* on a byte boundary (and RFC 3949
    /// TIFF-F where `EOL + tag` ends on a byte boundary), and PDF
    /// `EncodedByteAlign` / Ghostscript style, where zero padding precedes each
    /// EOL so the EOL *starts* on a byte boundary. When `end_of_line` is
    /// `false`, aligns to a byte boundary before each encoded row (PDF
    /// `EncodedByteAlign`, TIFF Compression 2 / CCITT RLE).
    /// A Group 4 EOFB (or Group 3 RTC with `end_of_line = false`) may follow
    /// the last row directly or start on the next byte boundary.
    pub rows_are_byte_aligned: bool,
    /// Require an EOL marker before every encoded line (for all coding modes,
    /// including Group 4).
    ///
    /// When `false`, EOL markers are optional and accepted if present (matching
    /// ISO 32000-1/2 `EndOfLine = false`). For TIFF, use `true` for Compression 3
    /// and `false` for Compression 2 and 4.
    pub end_of_line: bool,
    /// Expect an end-of-block marker (EOFB for Group 4, RTC for Group 3).
    /// Set to `false` with `rows: Some(h)` for height-delimited TIFF strips.
    pub end_of_block: bool,
    /// Allow clean end of input at a row boundary (or after trailing zero pad
    /// bits / a single trailing EOL / partial RTC at EOF) to terminate decoding
    /// with [`DecodeStatus::End`].
    ///
    /// Rule of thumb: keep `true` for lenient / PDF decoding (set by
    /// [`DecodeOptions::pdf`]) and `false` for strict / TIFF strip decoding
    /// (default in [`DecodeOptions::new`]) so missing markers and truncated
    /// strips are reported as [`Error::Invalid`].
    pub allow_eof: bool,
    /// Output bit polarity for [`Decoder::pack_row`] and [`pack_row`].
    ///
    /// `false` ([`DecodeOptions::pdf`] / [`DecodeOptions::new`] default):
    /// `1 = white, 0 = black`.
    /// `true` ([`DecodeOptions::tiff_rle`] / [`DecodeOptions::tiff_group3`] /
    /// [`DecodeOptions::tiff_group4`] default): `1 = black, 0 = white`
    /// (matches TIFF 6.0 `WhiteIsZero` and `libtiff` strip output).
    ///
    /// Does not affect [`Decoder::transitions`], which always uses canonical
    /// white-first CCITT transitions.
    pub black_is_1: bool,
    /// Number of damaged rows to tolerate before returning [`Error::Invalid`]
    /// (PDF `DamagedRowsBeforeError`, default `0`).
    ///
    /// Applies only when `end_of_line` is `true` and `encoding` is
    /// [`EncodingMode::Group3_1D`] or [`EncodingMode::Group3_2D`] (`K >= 0`).
    /// Per ISO 32000-1:2008 §7.4.6 Table 11, on a damaged row the decoder
    /// resynchronizes to the next EOL (honoring [`Limits::max_input_bytes`])
    /// and substitutes the previous row if it was undamaged (and not row 0), or
    /// an all-white row if the previous row was also damaged.
    pub damaged_rows_before_error: u32,
    /// Bit order within bytes. `true` = MSB first (standard / PDF / TIFF `FillOrder = 1`).
    /// `false` = LSB first (TIFF `FillOrder = 2`).
    pub msb_first: bool,
    /// Resource limits for untrusted input.
    pub limits: Option<Limits>,
    /// Cooperative cancellation check (default: [`StopCheck::none()`], zero
    /// allocations and zero overhead).
    ///
    /// Checked at construction, on each row boundary, and every 4,096 input
    /// bytes pulled inside wide scanlines, EOL skips, and damaged-row resync
    /// scans.
    pub stop: StopCheck,
}

/// TIFF 6.0 Section 11 `T4Options` (tag 292) bit 0: 2D Group 3 coding.
const T4_OPT_2D: u32 = 0x1;
/// TIFF 6.0 Section 11 `T4Options` (tag 292) bit 1: uncompressed mode (unsupported).
const T4_OPT_UNCOMPRESSED: u32 = 0x2;
/// TIFF 6.0 Section 11 `T4Options` (tag 292) bit 2: `FILLBITS` byte-aligned EOLs.
const T4_OPT_FILLBITS: u32 = 0x4;
/// TIFF 6.0 Section 11 `T6Options` (tag 293) bit 1: uncompressed mode (unsupported).
#[allow(dead_code)]
const T6_OPT_UNCOMPRESSED: u32 = 0x2;

impl DecodeOptions {
    /// Create strict options for the given encoding mode and dimensions.
    ///
    /// Defaults to MSB-first, `end_of_block = true`, `allow_eof = false`,
    /// `rows_are_byte_aligned = false`, `end_of_line = true` for Group 3 modes
    /// (`false` for Group 4), `black_is_1 = false`,
    /// `damaged_rows_before_error = 0`, and default [`Limits`].
    pub fn new(encoding: EncodingMode, columns: u32, rows: Option<u32>) -> Self {
        let end_of_line = matches!(encoding, EncodingMode::Group3_1D | EncodingMode::Group3_2D);
        DecodeOptions {
            columns,
            rows,
            encoding,
            end_of_line,
            ..DecodeOptions::default()
        }
    }

    /// Create options matching PDF `CCITTFaxDecode` defaults (ISO 32000-1/2 §7.4.6 Table 11).
    ///
    /// Maps `k < 0` to [`EncodingMode::Group4`], `k == 0` to
    /// [`EncodingMode::Group3_1D`], and `k > 0` to [`EncodingMode::Group3_2D`].
    /// Sets `rows = None`, `end_of_line = false`, `rows_are_byte_aligned = false`,
    /// `end_of_block = true`, `allow_eof = true`, `black_is_1 = false`,
    /// `damaged_rows_before_error = 0`, `msb_first = true`, and default [`Limits`].
    pub fn pdf(k: i32, columns: u32) -> Self {
        let encoding = if k < 0 {
            EncodingMode::Group4
        } else if k == 0 {
            EncodingMode::Group3_1D
        } else {
            EncodingMode::Group3_2D
        };
        DecodeOptions {
            columns,
            rows: None,
            encoding,
            rows_are_byte_aligned: false,
            end_of_line: false,
            end_of_block: true,
            allow_eof: true,
            black_is_1: false,
            damaged_rows_before_error: 0,
            msb_first: true,
            limits: Some(Limits::default()),
            stop: StopCheck::none(),
        }
    }

    /// Create options for TIFF Compression = 2 (CCITT 1D Modified Huffman RLE,
    /// TIFF 6.0 Section 10).
    ///
    /// Pass the strip's or tile's actual row count in `rows` (including a
    /// shorter final strip). Unlike PDF's `/Rows = 0` (unknown height),
    /// `rows = 0` sets `Some(0)` and decodes zero rows without reading input;
    /// for unknown-height streams, set `rows = None` with `allow_eof = true` or
    /// `end_of_block = true`.
    ///
    /// Sets [`EncodingMode::Group3_1D`], `rows = Some(rows)`,
    /// `end_of_line = false`, `rows_are_byte_aligned = true`,
    /// `end_of_block = false`, `allow_eof = false`, `msb_first = true`
    /// (`FillOrder = 1`; set `false` for `FillOrder = 2`), `black_is_1 = true`
    /// (TIFF 6.0 / `libtiff` convention: CCITT white = `0` bit, black = `1` bit,
    /// matching `PhotometricInterpretation = 0` / `WhiteIsZero`), and default
    /// [`Limits`] (`stop = [`StopCheck::none()`]`).
    pub fn tiff_rle(columns: u32, rows: u32) -> Self {
        DecodeOptions {
            columns,
            rows: Some(rows),
            encoding: EncodingMode::Group3_1D,
            rows_are_byte_aligned: true,
            end_of_line: false,
            end_of_block: false,
            allow_eof: false,
            black_is_1: true,
            damaged_rows_before_error: 0,
            msb_first: true,
            limits: Some(Limits::default()),
            stop: StopCheck::none(),
        }
    }

    /// Create options for TIFF Compression = 3 (CCITT T.4 / Group 3 Fax,
    /// TIFF 6.0 Section 11 & RFC 3949).
    ///
    /// `t4_options` is the value of TIFF tag 292 (`T4Options`; pass `0` when
    /// the tag is absent):
    /// - Bit 0 (`0x1`): `0` = [`EncodingMode::Group3_1D`], `1` = [`EncodingMode::Group3_2D`].
    /// - Bit 1 (`0x2`): uncompressed mode — returns `Err(Error::Unsupported)`.
    /// - Bit 2 (`0x4`): `FILLBITS` — sets `rows_are_byte_aligned = true`, which
    ///   accepts both ITU-T T.4 / TIFF `FILLBITS` alignment (EOL *ends* on a
    ///   byte boundary, plus RFC 3949 `EOL + tag` alignment) and Ghostscript /
    ///   PDF `EncodedByteAlign` alignment (EOL *starts* on a byte boundary).
    /// - Bits 3..31: unused per TIFF 6.0 and ignored.
    ///
    /// Pass the strip's or tile's actual row count in `rows`. Unlike PDF's
    /// `/Rows = 0` (unknown height), `rows = 0` sets `Some(0)` and decodes zero
    /// rows without reading input; for unknown-height / marker-terminated
    /// streams, set `end_of_block = true` or `rows = None` with
    /// `allow_eof = true`.
    ///
    /// Sets `rows = Some(rows)`, `end_of_line = true`, `end_of_block = false`,
    /// `allow_eof = false`, `msb_first = true` (`FillOrder = 1`; set `false`
    /// for `FillOrder = 2`), `black_is_1 = true` (TIFF 6.0 / `libtiff`
    /// convention: CCITT white = `0` bit, black = `1` bit), and default
    /// [`Limits`] (`stop = [`StopCheck::none()`]`).
    ///
    /// # Errors
    /// Returns [`Error::Unsupported`] if `t4_options` bit 1 (`0x2`, uncompressed
    /// mode) is set. Use [`Error::into_error`] to convert into `Error<E>` for a
    /// fallible reader.
    pub fn tiff_group3(
        columns: u32,
        rows: u32,
        t4_options: u32,
    ) -> Result<Self, Error<Infallible>> {
        if (t4_options & T4_OPT_UNCOMPRESSED) != 0 {
            return Err(Error::Unsupported);
        }
        let encoding = if (t4_options & T4_OPT_2D) != 0 {
            EncodingMode::Group3_2D
        } else {
            EncodingMode::Group3_1D
        };
        let rows_are_byte_aligned = (t4_options & T4_OPT_FILLBITS) != 0;
        Ok(DecodeOptions {
            columns,
            rows: Some(rows),
            encoding,
            rows_are_byte_aligned,
            end_of_line: true,
            end_of_block: false,
            allow_eof: false,
            black_is_1: true,
            damaged_rows_before_error: 0,
            msb_first: true,
            limits: Some(Limits::default()),
            stop: StopCheck::none(),
        })
    }

    /// Create options for TIFF Compression = 4 (CCITT T.6 / Group 4 Fax,
    /// TIFF 6.0 Section 11).
    ///
    /// Pass the strip's or tile's actual row count in `rows` (including a
    /// shorter final strip). Unlike PDF's `/Rows = 0` (unknown height),
    /// `rows = 0` sets `Some(0)` and decodes zero rows without reading input;
    /// for unknown-height / marker-terminated streams, set `end_of_block = true`
    /// or `rows = None` with `allow_eof = true`.
    ///
    /// Sets [`EncodingMode::Group4`], `rows = Some(rows)`,
    /// `end_of_line = false`, `rows_are_byte_aligned = false`,
    /// `end_of_block = false`, `allow_eof = false`, `msb_first = true`
    /// (`FillOrder = 1`; set `false` for `FillOrder = 2`), `black_is_1 = true`
    /// (TIFF 6.0 / `libtiff` convention: CCITT white = `0` bit, black = `1` bit),
    /// and default [`Limits`] (`stop = [`StopCheck::none()`]`).
    ///
    /// If the TIFF IFD sets `T6Options` (tag 293) bit 1 (`0x2`, uncompressed
    /// mode), reject it at the container layer; any uncompressed escape code in
    /// the bitstream also returns [`Error::Unsupported`].
    pub fn tiff_group4(columns: u32, rows: u32) -> Self {
        DecodeOptions {
            columns,
            rows: Some(rows),
            encoding: EncodingMode::Group4,
            rows_are_byte_aligned: false,
            end_of_line: false,
            end_of_block: false,
            allow_eof: false,
            black_is_1: true,
            damaged_rows_before_error: 0,
            msb_first: true,
            limits: Some(Limits::default()),
            stop: StopCheck::none(),
        }
    }
}

impl Default for DecodeOptions {
    fn default() -> Self {
        DecodeOptions {
            columns: 1728,
            rows: None,
            encoding: EncodingMode::Group4,
            rows_are_byte_aligned: false,
            end_of_line: false,
            end_of_block: true,
            allow_eof: false,
            black_is_1: false,
            damaged_rows_before_error: 0,
            msb_first: true,
            limits: Some(Limits::default()),
            stop: StopCheck::none(),
        }
    }
}

/// Unified CCITT Group 3 / Group 4 decoder.
///
/// Handles Group 4, Group 3 1D, and Group 3 2D coding through a single
/// struct configured via [`DecodeOptions`].
///
/// # Row-ready vs end contract
/// - `Ok(DecodeStatus::Incomplete)` always means a new row was decoded and
///   committed; call [`Decoder::transitions`] for canonical white-first edges
///   (strictly increasing, strictly `< columns`) or [`Decoder::pack_row`] for
///   1-bit packed bytes honoring [`DecodeOptions::black_is_1`].
/// - `Ok(DecodeStatus::End)` always means no new row was produced (the stream
///   or row limit has ended).
pub struct Decoder<R> {
    reader: UnifiedReader<R>,
    reference: Vec<u32>,
    current: Vec<u32>,
    options: DecodeOptions,
    lines_decoded: u32,
    pixels_emitted: u64,
    damaged_rows: u32,
    prev_row_damaged: bool,
    eol_already_consumed: bool,
    pending_empty_damaged_rows: u8,
    finished: bool,
    stopped: Option<StopReason>,
}

impl<'a> Decoder<SliceInput<'a>> {
    /// Create a new decoder directly from an in-memory byte slice using
    /// 64-bit bulk refills (`u64::from_be_bytes` / `u64::from_le_bytes`).
    ///
    /// Preserves exact [`Decoder::bytes_used`], [`Limits::max_input_bytes`],
    /// and [`StopCheck`] semantics with zero `unsafe` code. For a one-shot
    /// callback API over `&[u8]`, see [`decode_slice`].
    ///
    /// # Errors
    /// - [`Error::Stopped`] if `options.stop` has already fired.
    /// - [`Error::Invalid`] if `options.columns == 0`, or if
    ///   `!options.end_of_block && options.rows.is_none() && !options.allow_eof`.
    /// - [`Error::LimitExceeded`] if height-delimited `columns * rows` exceeds
    ///   [`Limits::max_pixels`].
    pub fn from_slice(data: &'a [u8], options: DecodeOptions) -> Result<Self, Error<Infallible>> {
        Self::from_source(SliceInput::new(data), options)
    }
}

impl<E, R: Iterator<Item = Result<u8, E>>> Decoder<R> {
    /// Create a new decoder with the given options.
    ///
    /// Accepts any fallible byte iterator (for example `std::io::Read::bytes()`);
    /// for an in-memory byte slice, prefer [`Decoder::from_slice`] (or
    /// [`decode_slice`]) for faster 64-bit bulk refills. Construction prefills
    /// the internal bit buffer unless height-delimited with `rows == Some(0)`.
    ///
    /// # Errors
    /// - [`Error::Stopped`] if `options.stop` has already fired (checked before
    ///   pulling any input bytes).
    /// - [`Error::Invalid`] if `options.columns == 0`, or if
    ///   `!options.end_of_block && options.rows.is_none() && !options.allow_eof`.
    /// - [`Error::LimitExceeded`] if height-delimited `columns * rows` exceeds
    ///   [`Limits::max_pixels`], or initial prefill exceeds [`Limits::max_input_bytes`].
    /// - [`Error::Reader`] if `reader` returns an error during initial prefill.
    pub fn new(reader: R, options: DecodeOptions) -> Result<Self, Error<E>> {
        Self::from_source(reader, options)
    }
}

impl<R: ByteSource> Decoder<R> {
    fn from_source(reader: R, options: DecodeOptions) -> Result<Self, Error<R::Error>> {
        options.stop.check()?;
        if options.columns == 0 {
            return Err(Error::Invalid);
        }
        if !options.end_of_block && options.rows.is_none() && !options.allow_eof {
            return Err(Error::Invalid);
        }

        let max_input_bytes = options.limits.as_ref().and_then(|l| l.max_input_bytes);
        let max_pixels = options.limits.as_ref().and_then(|l| l.max_pixels);
        let height = options.rows.filter(|_| !options.end_of_block);
        // Check a declared height before pulling any input bytes. In
        // marker-terminated streams the budget applies to the actual rows.
        if let (Some(max_pixels), Some(rows)) = (max_pixels, height) {
            if u64::from(options.columns) * u64::from(rows) > max_pixels {
                return Err(Error::LimitExceeded);
            }
        }

        let zero_height_delimited = height == Some(0);
        let track_trailing_zeros = options.end_of_line
            && !matches!(options.encoding, EncodingMode::Group4)
            && options.damaged_rows_before_error > 0;
        // 24-bit lookahead is safe whenever >= 24 bits follow every row
        // (EOFB = 24 bits, RTC = 72 bits, or > 24 rows remaining), and for
        // infallible in-memory slices (whose lookahead cannot trigger I/O errors).
        let allow_24bit_lookahead =
            R::IS_SLICE || options.end_of_block || height.is_some_and(|rows| rows > 24);
        let reader = UnifiedReader::new(
            reader,
            !options.msb_first,
            max_input_bytes,
            track_trailing_zeros,
            allow_24bit_lookahead,
            &options.stop,
            !zero_height_delimited,
        )?;

        Ok(Decoder {
            reader,
            reference: Vec::new(),
            current: Vec::new(),
            options,
            lines_decoded: 0,
            pixels_emitted: 0,
            damaged_rows: 0,
            prev_row_damaged: false,
            eol_already_consumed: false,
            pending_empty_damaged_rows: 0,
            finished: zero_height_delimited,
            stopped: None,
        })
    }

    fn can_recover_damaged(&self) -> bool {
        self.options.end_of_line
            && !matches!(self.options.encoding, EncodingMode::Group4)
            && self.options.damaged_rows_before_error > 0
    }

    /// Decode the next line.
    ///
    /// - `Ok(DecodeStatus::Incomplete)` means **one decoded row is ready** in
    ///   [`Decoder::transitions`] (or via [`Decoder::pack_row`]), including a
    ///   concealed replacement row when `damaged_rows_before_error > 0`. It
    ///   does *not* mean "need more input".
    /// - `Ok(DecodeStatus::End)` means no new row was produced (EOFB/RTC
    ///   reached, row limit satisfied, or clean EOF with `allow_eof = true`).
    /// - `Err(Error::Stopped(reason))` means [`DecodeOptions::stop`] fired.
    ///   The decoder latches in the stopped state (subsequent `advance` calls
    ///   return the same error; create a new [`Decoder`] to retry) while
    ///   preserving [`Decoder::transitions`], [`Decoder::lines_decoded`], and
    ///   [`Decoder::damaged_rows`] at the last committed row.
    pub fn advance(&mut self) -> Result<DecodeStatus, Error<R::Error>> {
        if let Some(reason) = self.stopped {
            return Err(Error::Stopped(reason));
        }
        let result = self.advance_row_inner();
        if let Err(Error::Stopped(reason)) = result {
            self.stopped = Some(reason);
        }
        result
    }

    fn advance_row_inner(&mut self) -> Result<DecodeStatus, Error<R::Error>> {
        if self.finished {
            return Ok(DecodeStatus::End);
        }
        self.options.stop.check()?;

        // In height-delimited mode (`end_of_block = false`), `rows` caps decoding.
        // In marker-terminated mode (`end_of_block = true`), the EOB marker
        // takes precedence over `rows` (PDF `EndOfBlock` semantics).
        if !self.options.end_of_block {
            if let Some(rows) = self.options.rows {
                if self.lines_decoded >= rows {
                    self.reader.align_eod_in_place();
                    self.finished = true;
                    return Ok(DecodeStatus::End);
                }
            }
        }

        let width = self.options.columns;
        let next_lines = self.lines_decoded.checked_add(1);
        let next_pixels = self.pixels_emitted.checked_add(u64::from(width));
        let max_pixels = self.options.limits.as_ref().and_then(|l| l.max_pixels);
        let check_row_budget = || -> Result<(u32, u64), Error<R::Error>> {
            let lines = next_lines.ok_or(Error::LimitExceeded)?;
            let pixels = next_pixels.ok_or(Error::LimitExceeded)?;
            if max_pixels.is_some_and(|max| pixels > max) {
                return Err(Error::LimitExceeded);
            }
            Ok((lines, pixels))
        };

        // Drain any consecutive empty damaged rows discovered during an
        // earlier EOL/RTC scan (e.g., `EOL EOL EOL <row>`).
        if self.pending_empty_damaged_rows > 0 {
            let (lines, pixels) = check_row_budget()?;
            self.pending_empty_damaged_rows -= 1;
            return self.commit_substituted_damaged_row(lines, pixels);
        }

        // Handle pre-row alignment, EOL framing, EOB markers (EOFB/RTC), and
        // clean EOF BEFORE enforcing the pixel budget so an image ending right
        // at `max_pixels` terminates cleanly.
        match self.prepare_row()? {
            PrepareOutcome::EndOfBlock => {
                self.reader.align_eod_in_place();
                self.finished = true;
                return Ok(DecodeStatus::End);
            }
            PrepareOutcome::EmptyDamagedRows(count) => {
                let (lines, pixels) = check_row_budget()?;
                debug_assert!(count >= 1);
                self.pending_empty_damaged_rows = count - 1;
                self.eol_already_consumed = true;
                return self.commit_substituted_damaged_row(lines, pixels);
            }
            PrepareOutcome::Ready => {}
        }

        let (lines, pixels) = check_row_budget()?;

        self.current.clear();
        let can_recover = self.can_recover_damaged();
        let is_height_last_row = if !self.options.end_of_block {
            if let Some(rows) = self.options.rows {
                if !R::IS_SLICE && rows.saturating_sub(lines) < 24 {
                    self.reader.cap_lookahead_16();
                }
                lines >= rows
            } else {
                false
            }
        } else {
            false
        };

        let mut decode_result = match self.options.encoding {
            EncodingMode::Group4 => self.decode_2d_row(),
            EncodingMode::Group3_1D => decode_1d_line(
                &mut self.reader,
                &mut self.current,
                width,
                &self.options.stop,
            ),
            EncodingMode::Group3_2D => self.decode_g3_2d_row(),
        };

        // When damaged-row recovery is active on a non-final EOL-framed row,
        // verify the row ends cleanly at EOL (or clean EOF under allow_eof)
        // before committing it; trailing overrun bits mark THIS row damaged.
        if decode_result.is_ok() && can_recover && !is_height_last_row {
            decode_result = self.verify_post_row_eol();
        }

        match decode_result {
            Ok(()) => {
                mem::swap(&mut self.reference, &mut self.current);
                self.current.clear();
                self.prev_row_damaged = false;
                self.lines_decoded = lines;
                self.pixels_emitted = pixels;
                if is_height_last_row {
                    self.reader.align_eod_in_place();
                    self.finished = true;
                }
                Ok(DecodeStatus::Incomplete)
            }
            Err(Error::Invalid) if can_recover => {
                if self.damaged_rows >= self.options.damaged_rows_before_error {
                    self.damaged_rows = self.damaged_rows.saturating_add(1);
                    return Err(Error::Invalid);
                }
                self.reader.resync_to_eol(&self.options.stop)?;
                self.eol_already_consumed = true;
                self.commit_substituted_damaged_row(lines, pixels)
            }
            Err(err) => Err(err),
        }
    }

    /// ISO 32000-1:2008 §7.4.6 Table 11: substitute previous row if it was
    /// undamaged (and not row 0), otherwise substitute an all-white row.
    fn commit_substituted_damaged_row(
        &mut self,
        next_lines: u32,
        next_pixels: u64,
    ) -> Result<DecodeStatus, Error<R::Error>> {
        if self.damaged_rows >= self.options.damaged_rows_before_error {
            self.damaged_rows = self.damaged_rows.saturating_add(1);
            return Err(Error::Invalid);
        }
        self.damaged_rows += 1;
        if self.prev_row_damaged || self.lines_decoded == 0 {
            self.reference.clear();
        }
        self.current.clear();
        self.prev_row_damaged = true;
        self.lines_decoded = next_lines;
        self.pixels_emitted = next_pixels;
        if !self.options.end_of_block
            && self
                .options
                .rows
                .is_some_and(|rows| self.lines_decoded >= rows)
        {
            self.reader.align_eod_in_place();
            self.finished = true;
        }
        Ok(DecodeStatus::Incomplete)
    }

    /// Check that an EOL (with optional fill/pad bits) or clean EOF follows a
    /// completed EOL-framed row before committing it under recovery mode.
    fn verify_post_row_eol(&mut self) -> Result<(), Error<R::Error>> {
        self.reader.fill_to(16, &self.options.stop)?;
        if self.reader.is_eol_ahead() {
            return Ok(());
        }
        if self.options.allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
            return Ok(());
        }
        if self.options.rows_are_byte_aligned {
            // Allow byte-boundary padding (even non-zero pad bits) before the
            // next byte-aligned EOL.
            let pad = self.reader.bits_to_byte_boundary();
            if pad > 0 && self.reader.peek(pad + 9).is_some_and(|v| (v & 0x1FF) == 0) {
                return Ok(());
            }
        }
        Err(Error::Invalid)
    }

    /// Consume pre-row alignment/EOL framing and detect EOB markers or clean EOF.
    fn prepare_row(&mut self) -> Result<PrepareOutcome, Error<R::Error>> {
        match self.options.encoding {
            EncodingMode::Group4 => self.prepare_g4_row(),
            EncodingMode::Group3_1D => self.prepare_g3_row(false),
            EncodingMode::Group3_2D => self.prepare_g3_row(true),
        }
    }

    fn prepare_g4_row(&mut self) -> Result<PrepareOutcome, Error<R::Error>> {
        self.reader.fill_to(16, &self.options.stop)?;
        if self.options.allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
            return Ok(PrepareOutcome::EndOfBlock);
        }

        if self.lines_decoded > 0 && self.options.rows_are_byte_aligned {
            if self.options.end_of_line {
                if !self.reader.is_eol_ahead() {
                    self.reader.align_to_byte(&self.options.stop)?;
                    if self.options.allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
                        return Ok(PrepareOutcome::EndOfBlock);
                    }
                }
            } else {
                // Allow a direct unaligned EOFB right after the final row.
                // `peek(12) == Some(1)` with `bits_to_byte_boundary() != 0` is
                // disjoint from zero-padded byte-aligned EOFB (which starts with
                // >= 12 zeros).
                if self.reader.bits_to_byte_boundary() != 0
                    && self.reader.peek(12) == Some(1)
                    && self.reader.peek_u32(24, &self.options.stop)? == Some(EOFB)
                {
                    self.reader.consume_no_fill(24);
                    return Ok(PrepareOutcome::EndOfBlock);
                }
                self.reader.align_to_byte(&self.options.stop)?;
                if self.options.allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
                    return Ok(PrepareOutcome::EndOfBlock);
                }
            }
        }

        if self.options.end_of_line {
            self.reader.skip_to_eol_no_fill(&self.options.stop)?;
            self.reader.fill_to(12, &self.options.stop)?;
            if self.reader.peek(12) == Some(1) {
                self.reader.consume_no_fill(12);
                return Ok(PrepareOutcome::EndOfBlock);
            }
            if self.options.allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
                return Ok(PrepareOutcome::EndOfBlock);
            }
            return Ok(PrepareOutcome::Ready);
        }

        // Group 4 with EndOfLine = false: check exact 24-bit EOFB first, then
        // optional single EOL (or fill-padded EOFB).
        if self.reader.peek(7) == Some(0) {
            if self.reader.peek_u32(24, &self.options.stop)? == Some(EOFB) {
                self.reader.consume_no_fill(24);
                return Ok(PrepareOutcome::EndOfBlock);
            }
            if self.reader.is_eol_ahead() {
                self.reader.skip_to_eol_no_fill(&self.options.stop)?;
                self.reader.fill_to(12, &self.options.stop)?;
                if self.reader.peek(12) == Some(1) {
                    self.reader.consume_no_fill(12);
                    return Ok(PrepareOutcome::EndOfBlock);
                }
                if self.options.allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
                    return Ok(PrepareOutcome::EndOfBlock);
                }
            }
        }

        Ok(PrepareOutcome::Ready)
    }

    fn prepare_g3_row(&mut self, is_2d: bool) -> Result<PrepareOutcome, Error<R::Error>> {
        self.reader.fill_to(16, &self.options.stop)?;
        let consumed_eol = if self.eol_already_consumed {
            self.eol_already_consumed = false;
            true
        } else {
            if self.options.allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
                return Ok(PrepareOutcome::EndOfBlock);
            }

            if self.lines_decoded > 0 && self.options.rows_are_byte_aligned {
                if self.options.end_of_line {
                    if !self.reader.is_eol_ahead() {
                        self.reader.align_to_byte(&self.options.stop)?;
                        if self.options.allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
                            return Ok(PrepareOutcome::EndOfBlock);
                        }
                    }
                } else if !is_direct_g3_rtc(&mut self.reader, is_2d, &self.options.stop)? {
                    self.reader.align_to_byte(&self.options.stop)?;
                    if self.options.allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
                        return Ok(PrepareOutcome::EndOfBlock);
                    }
                }
            }

            if self.options.end_of_line || self.reader.is_eol_ahead() {
                self.reader.skip_to_eol(&self.options.stop)?;
                true
            } else {
                false
            }
        };

        if consumed_eol {
            if self.options.allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
                return Ok(PrepareOutcome::EndOfBlock);
            }
            let allow_empty_rows = self.can_recover_damaged();
            return probe_and_consume_rtc(
                &mut self.reader,
                is_2d,
                self.options.allow_eof,
                allow_empty_rows,
                &self.options.stop,
            );
        }

        Ok(PrepareOutcome::Ready)
    }

    fn decode_g3_2d_row(&mut self) -> Result<(), Error<R::Error>> {
        if self.reader.valid_bits() == 0 {
            self.reader.fill_to(16, &self.options.stop)?;
        }
        let tag = match self.reader.peek(1) {
            Some(t) => t,
            None => return Err(self.reader.missing_bits_error()),
        };
        self.reader.consume_checked(1, &self.options.stop)?;

        if tag == 1 {
            decode_1d_line(
                &mut self.reader,
                &mut self.current,
                self.options.columns,
                &self.options.stop,
            )
        } else {
            self.decode_2d_row()
        }
    }

    fn decode_2d_row(&mut self) -> Result<(), Error<R::Error>> {
        decode_2d_line(
            &mut self.reader,
            &self.reference,
            &mut self.current,
            self.options.columns,
            &self.options.stop,
        )
    }

    /// Get the decoded canonical transitions for the most recently decoded row.
    ///
    /// Transitions are strictly increasing positions in `0..columns`,
    /// implicitly starting in `Color::White` (`&[]` = all white, `&[0]` = all
    /// black). Use [`crate::decoder::pels`] to iterate pixel colors, or
    /// [`Decoder::pack_row`] to write 1-bit packed bytes honoring
    /// [`DecodeOptions::black_is_1`].
    pub fn transitions(&self) -> &[u32] {
        &self.reference
    }

    /// Pack the most recently decoded row into 1-bit-per-pixel MSB-first bytes,
    /// honoring [`DecodeOptions::black_is_1`].
    ///
    /// See [`pack_row`] for polarity, padding, and buffer length requirements.
    pub fn pack_row(&self, dst: &mut [u8]) {
        pack_row(
            &self.reference,
            self.options.columns,
            self.options.black_is_1,
            dst,
        );
    }

    /// Inspect the active decoder options.
    pub fn options(&self) -> &DecodeOptions {
        &self.options
    }

    /// Number of rows decoded and committed so far (including concealed
    /// damaged rows).
    pub fn lines_decoded(&self) -> u32 {
        self.lines_decoded
    }

    /// Number of damaged rows concealed under
    /// [`DecodeOptions::damaged_rows_before_error`].
    pub fn damaged_rows(&self) -> u32 {
        self.damaged_rows
    }

    /// Total number of bytes pulled from the underlying iterator, including
    /// lookahead buffered ahead of the current bit position.
    ///
    /// Use this to observe how far a shared iterator has been advanced; use
    /// [`Decoder::bytes_used`] to find the exact logical byte offset where the
    /// CCITT stream ended.
    pub fn bytes_consumed(&self) -> usize {
        self.reader.bytes_consumed()
    }

    /// Exact logical number of input bytes consumed up to the current decoder
    /// position, excluding unread lookahead bytes.
    ///
    /// Use this after [`DecodeStatus::End`] when slicing an in-memory buffer or
    /// locating the byte immediately following an inline PDF stream; it
    /// includes the end-of-data (EOD) byte-boundary alignment specified by
    /// ISO 32000-1/2 §7.4.6.
    pub fn bytes_used(&self) -> usize {
        self.reader.bytes_used()
    }
}

/// Pack canonical white-first transitions into 1-bit-per-pixel MSB-first bytes.
///
/// - When `black_is_1` is `false` (PDF `CCITTFaxDecode` default), white pixels
///   are `1` bits and black pixels are `0` bits.
/// - When `black_is_1` is `true`, black pixels are `1` bits and white pixels
///   are `0` bits (matching PBM `P4` and TIFF `WhiteIsZero`).
///
/// Unused trailing bits in the final byte (when `width % 8 != 0`) are filled
/// with the white bit value (`1` when `black_is_1 == false`, `0` when
/// `black_is_1 == true`).
///
/// # Panics
/// Panics if `dst.len() < ((u64::from(width) + 7) / 8) as usize`.
pub fn pack_row(transitions: &[u32], width: u32, black_is_1: bool, dst: &mut [u8]) {
    let row_bytes = ((u64::from(width) + 7) / 8) as usize;
    assert!(
        dst.len() >= row_bytes,
        "destination slice too small: need {} bytes for width {}, got {}",
        row_bytes,
        width,
        dst.len()
    );
    let row = &mut dst[..row_bytes];
    if black_is_1 {
        pack_row_inner::<true>(transitions, width, row);
    } else {
        pack_row_inner::<false>(transitions, width, row);
    }
}

fn pack_row_inner<const BLACK_IS_1: bool>(transitions: &[u32], width: u32, row: &mut [u8]) {
    let white_byte = if BLACK_IS_1 { 0x00 } else { 0xFF };
    row.fill(white_byte);
    if transitions.is_empty() {
        return;
    }

    let mut chunks = transitions.chunks_exact(2);
    for pair in &mut chunks {
        let start = pair[0].min(width) as usize;
        let end = pair[1].min(width) as usize;
        fill_black_span::<BLACK_IS_1>(row, start, end);
    }
    if let [last] = chunks.remainder() {
        let start = (*last).min(width) as usize;
        fill_black_span::<BLACK_IS_1>(row, start, width as usize);
    }
}

#[inline(always)]
fn fill_black_span<const BLACK_IS_1: bool>(row: &mut [u8], start: usize, end: usize) {
    if start >= end {
        return;
    }
    let first_byte = start >> 3;
    let last_byte = (end - 1) >> 3;
    let start_mask = 0xFFu8 >> (start & 7);
    let end_mask = 0xFFu8 << (7 - ((end - 1) & 7));
    if first_byte == last_byte {
        let mask = start_mask & end_mask;
        if BLACK_IS_1 {
            row[first_byte] |= mask;
        } else {
            row[first_byte] &= !mask;
        }
        return;
    }
    if BLACK_IS_1 {
        row[first_byte] |= start_mask;
        row[last_byte] |= end_mask;
    } else {
        row[first_byte] &= !start_mask;
        row[last_byte] &= !end_mask;
    }
    let mid_start = first_byte + 1;
    if mid_start < last_byte {
        let black_byte = if BLACK_IS_1 { 0xFF } else { 0x00 };
        let mid = &mut row[mid_start..last_byte];
        if mid.len() <= 16 {
            for b in mid {
                *b = black_byte;
            }
        } else {
            mid.fill(black_byte);
        }
    }
}

/// Decode a CCITT-encoded image from an infallible byte iterator using the
/// unified decoder.
///
/// This is a convenience wrapper over [`Decoder::new`] that wraps `input` in
/// `Ok::<u8, Infallible>` and returns `Result<(), Error<Infallible>>`. Use
/// [`Decoder`] directly if you need fallible I/O (such as
/// `std::io::Read::bytes()`), early abort, or [`Decoder::bytes_used`].
///
/// The callback `line_cb` is called once for each decoded row with canonical
/// color-change positions (`&[u32]`, strictly increasing and `< options.columns`,
/// implicitly starting in white). Use [`crate::decoder::pels`] to iterate pixel
/// colors or [`pack_row`] to pack 1-bit bytes with `options.black_is_1`.
///
/// Emits the exact same rows as driving [`Decoder::advance`] directly (no
/// synthetic trailing white padding when an early EOFB/RTC ends the stream).
pub fn decode(
    input: impl Iterator<Item = u8>,
    options: DecodeOptions,
    mut line_cb: impl FnMut(&[u32]),
) -> Result<(), Error<Infallible>> {
    let reader = input.map(Result::<u8, Infallible>::Ok);
    let mut decoder = Decoder::new(reader, options)?;

    while let DecodeStatus::Incomplete = decoder.advance()? {
        line_cb(decoder.transitions());
    }

    Ok(())
}

/// Decode a CCITT-encoded image directly from an in-memory byte slice using
/// [`Decoder::from_slice`] (64-bit bulk refills).
///
/// Semantically identical to [`decode`], but avoids per-byte iterator refills
/// when the compressed stream is already contiguous in memory.
pub fn decode_slice(
    input: &[u8],
    options: DecodeOptions,
    mut line_cb: impl FnMut(&[u32]),
) -> Result<(), Error<Infallible>> {
    let mut decoder = Decoder::from_slice(input, options)?;

    while let DecodeStatus::Incomplete = decoder.advance()? {
        line_cb(decoder.transitions());
    }

    Ok(())
}
