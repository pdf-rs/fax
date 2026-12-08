//! Recommended unified CCITT Group 3 / Group 4 decoder and Group 4 encoder.
//!
//! Handles Group 4 (ITU-T T.6 / MMR, 2D), Group 3 1D (ITU-T T.4 MH, run-length
//! per row), and Group 3 2D (ITU-T T.4 MR, mixed 1D/2D) decoding through a
//! single [`Decoder`] and [`DecodeOptions`], supporting the full PDF
//! `CCITTFaxDecode` parameter set (ISO 32000-1/2 §7.4.6 Table 11) and TIFF 6.0
//! CCITT strips, plus fast Group 4 encoding through [`Encoder`],
//! [`EncodeOptions`], and [`encode_packed`].
//!
//! # Choosing an entry point
//!
//! | Input | Row-by-row control / packing / `bytes_used()` | Simple callback |
//! |---|---|---|
//! | In-memory `&[u8]` (**fastest**, 64-bit bulk refills) | [`Decoder::from_slice`] | [`decode_slice`] |
//! | Streaming byte iterator (`Read::bytes()`, fallible or infallible) | [`Decoder::new`] | [`decode`] |
//!
//! **Abbreviations:** **EOL** = end-of-line marker; **EOFB** = Group 4
//! end-of-facsimile-block marker; **RTC** = Group 3 return-to-control marker
//! (6 consecutive EOLs); **EOD** = end-of-data byte boundary.
//!
//! # Examples
//!
//! Decode a PDF Group 4 (`K = -1`) slice into 1-bit packed bytes:
//!
//! ```
//! use fax::unified::{DecodeOptions, Decoder};
//!
//! // Width 4: row 0 = [W, W, B, B], row 1 = [W, W, W, B], followed by EOFB.
//! let stream = [0x0A, 0xE0, 0x02, 0x00, 0x20];
//! let mut dec = Decoder::from_slice(&stream, DecodeOptions::pdf(-1, 4)).unwrap();
//!
//! let mut packed_rows = Vec::new();
//! let mut buf = [0u8; 1];
//! while let Some(row) = dec.next_row().unwrap() {
//!     row.pack(&mut buf);
//!     packed_rows.push(buf[0]);
//! }
//! // PDF default black_is_1 = false: 1 = white, 0 = black (tail bits are white).
//! assert_eq!(packed_rows, vec![0b1100_1111, 0b1110_1111]);
//! assert_eq!(dec.bytes_used(), stream.len());
//! ```
//!
//! Decode a markerless, height-delimited TIFF Group 4 strip with a callback:
//!
//! ```
//! use fax::unified::{decode_slice, DecodeOptions};
//!
//! let strip = [0x0A, 0xE0]; // two 4-pixel rows without EOFB
//! let mut transitions = Vec::new();
//! decode_slice(&strip, DecodeOptions::tiff_group4(4, 2), |t| {
//!     transitions.push(t.to_vec());
//! })
//! .unwrap();
//! assert_eq!(transitions, vec![vec![2], vec![3]]);
//! ```
//!
//! # Termination policy
//!
//! [`Termination`] determines when decoding stops:
//!
//! | [`Termination`] | `allow_eof` | Behavior |
//! |---|---|---|
//! | [`Termination::Marker`] (PDF default) | `true` / `false` | Stops at EOFB/RTC; clean EOF without a marker ends cleanly if `allow_eof` is `true`, or returns [`Error::Invalid`] if `false`. |
//! | [`Termination::Height`]`(h)` (TIFF strips) | `false` / `true` | Stops after `h` rows (`Height(0)` emits 0 rows and reads 0 bytes) or on an early marker; premature EOF returns [`Error::Invalid`] unless `allow_eof` is `true`. |
//! | [`Termination::Eof`] | always `true` | Stops on an early marker or clean EOF on a row boundary (markerless stream of unknown height). |
//!
//! Neither [`Decoder::next_row`] nor [`decode_slice`] / [`decode`] synthesizes
//! trailing all-white padding rows when a stream ends early (only legacy
//! [`crate::decoder::decode_g4`] preserves white padding).
//!
//! # Scope and compatibility notes
//!
//! - **Uncompressed mode:** ITU-T T.4/T.6 extension codes (`0000001xxx` in 2D
//!   and `000000001111` in 1D; TIFF `T4Options`/`T6Options` bit 1) return
//!   [`Error::Unsupported`].
//! - **Canonical transitions & `libtiff` zero-run compatibility:** All emitted
//!   transitions are strictly increasing and strictly `< columns` (`&[]` = all
//!   white, `&[0]` = all black). Single zero-length 2D color flips (at most one
//!   duplicate `[x, x]` pair per coordinate — such as leading `H(0, 0)`,
//!   `V(-1)` with `a1 == a0`, or `H(0, n)` emitted by legacy encoders like
//!   AccuSoft ImageGear / `libtiff`'s `testfax4.tiff`) are accepted and tracked
//!   internally for `libtiff` run-based reference-line parity while public
//!   transitions collapse duplicate pairs to stay strictly canonical. Interior
//!   zero-length 1D runs and repeated zero-length flips at the same coordinate
//!   are rejected.
//! - **Damaged-row recovery:** `damaged_rows_before_error` applies only when
//!   `end_of_line` is `true` and `encoding` is Group 3 (`K >= 0`), per
//!   ISO 32000-1/2 §7.4.6 Table 11.
//! - **Container concerns:** This crate decodes raw CCITT bitstreams only.
//!   TIFF `Orientation`, `PhotometricInterpretation`, multi-strip/tile
//!   assembly, and PDF filter chains or `/Decode` arrays belong in the caller.

mod decode;
pub(crate) mod encode;
mod reader;
mod rtc;
mod stop;
mod tables;

pub use crate::decoder::pels;
pub use crate::Color;
pub use encode::{encode_packed, EncodeError, EncodeOptions, Encoder};
pub use reader::{ByteSource, SliceInput};
pub use stop::{StopCheck, StopReason};

/// Convenience alias for an in-memory slice [`Decoder`] created via
/// [`Decoder::from_slice`].
pub type SliceDecoder<'a> = Decoder<SliceInput<'a>>;

use alloc::vec::Vec;
use core::convert::Infallible;
use core::fmt;
use core::mem;

use crate::decoder::DecodeError;

use decode::{decode_1d_line, decode_2d_line};
use reader::UnifiedReader;
use rtc::{is_direct_g3_rtc, probe_and_consume_rtc, PrepareOutcome, EOFB};

/// Error type for the unified decoder.
///
/// Defaults `E` to [`Infallible`] so slice-based callers
/// ([`Decoder::from_slice`], [`decode_slice`], [`decode`],
/// [`DecodeOptions::tiff_group3`]) can write `fax::unified::Error`, while
/// fallible iterator callers ([`Decoder::new`]) get `Error<R::Error>`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error<E = Infallible> {
    /// Error from the underlying reader.
    Reader(E),
    /// Invalid or malformed data (or invalid [`DecodeOptions`]).
    Invalid,
    /// Unsupported feature (e.g., uncompressed extension mode).
    Unsupported,
    /// A configured resource limit in [`Limits`] was exceeded.
    LimitExceeded,
    /// Decoding was stopped via [`StopCheck`].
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
    /// [`DecodeOptions::tiff_group3`] or [`Decoder::from_slice`]) into an
    /// [`Error`] with any reader error type `E`.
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
            Error::Invalid => write!(f, "invalid data or options"),
            Error::Unsupported => write!(f, "unsupported feature"),
            Error::LimitExceeded => write!(f, "resource limit exceeded"),
            Error::Stopped(reason) => write!(f, "{}", reason),
        }
    }
}

#[cfg(feature = "std")]
impl<E: std::error::Error + 'static> std::error::Error for Error<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Reader(e) => Some(e),
            Error::Stopped(reason) => Some(reason),
            _ => None,
        }
    }
}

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

/// How the unified decoder determines when a CCITT image ends.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Termination {
    /// Decode until the format's end-of-block marker (EOFB for Group 4, 6-EOL
    /// RTC for Group 3). Matches PDF `EndOfBlock = true`.
    Marker,
    /// Decode at most the specified number of rows, stopping earlier on an
    /// explicit EOFB/RTC marker. `Height(0)` emits zero rows without reading
    /// input. Matches TIFF strips and PDF `EndOfBlock = false` with `/Rows > 0`.
    Height(u32),
    /// Decode a markerless stream of unknown height until an early marker or
    /// clean EOF on a row boundary (implicitly enables `allow_eof`).
    Eof,
}

/// Bit value written into unused trailing bits of the final byte when packing
/// a row whose width is not a multiple of 8.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TailBits {
    /// Fill unused trailing bits with the white bit value (`1` when
    /// `black_is_1 == false`, `0` when `black_is_1 == true`). Default.
    White,
    /// Always fill unused trailing bits with `0` bits regardless of
    /// `black_is_1`.
    Zero,
}

/// Resource limits for untrusted input.
///
/// [`Limits::default()`] caps total decoded pixels at `65535 * 65535`
/// (~4.29 Gpx, or ~512 MiB as 1-bit packed pixels) and leaves `max_input_bytes`
/// unbounded. Lower both limits when decoding untrusted inputs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    max_pixels: Option<u64>,
    max_input_bytes: Option<usize>,
}

impl Limits {
    /// Construct limits with explicit pixel and input-byte caps.
    pub fn new(max_pixels: Option<u64>, max_input_bytes: Option<usize>) -> Self {
        Limits {
            max_pixels,
            max_input_bytes,
        }
    }

    /// Construct unbounded limits (removes pixel and input-byte caps).
    pub fn unbounded() -> Self {
        Limits {
            max_pixels: None,
            max_input_bytes: None,
        }
    }

    /// Set the maximum total decoded pixels (`None` = unlimited).
    ///
    /// Marker-terminated decoding counts the rows it emits. Height-delimited
    /// decoding checks `columns * rows` before pulling input.
    #[must_use]
    pub fn with_max_pixels(mut self, max_pixels: Option<u64>) -> Self {
        self.max_pixels = max_pixels;
        self
    }

    /// Set the maximum input bytes loaded from the underlying source
    /// (`None` = unlimited).
    ///
    /// Counts all bytes pulled including lookahead, EOL skipping, damaged-row
    /// resync, and trailing markers. When `allow_eof` is `true` and decoding
    /// reaches a clean row boundary at exact `max_input_bytes`, the decoder
    /// probes one additional byte to distinguish genuine EOF from truncation.
    #[must_use]
    pub fn with_max_input_bytes(mut self, max_input_bytes: Option<usize>) -> Self {
        self.max_input_bytes = max_input_bytes;
        self
    }

    /// Configured maximum total decoded pixels (`None` = unlimited).
    pub fn max_pixels(&self) -> Option<u64> {
        self.max_pixels
    }

    /// Configured maximum input bytes (`None` = unlimited).
    pub fn max_input_bytes(&self) -> Option<usize> {
        self.max_input_bytes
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

/// Configuration for the unified CCITT decoder.
///
/// Prefer the container presets [`DecodeOptions::pdf`],
/// [`DecodeOptions::tiff_rle`], [`DecodeOptions::tiff_group3`], or
/// [`DecodeOptions::tiff_group4`], or [`DecodeOptions::new`] for custom strict
/// streams, then refine with `.with_*()` builder methods:
///
/// ```
/// use fax::unified::{DecodeOptions, Limits, TailBits};
///
/// let opts = DecodeOptions::pdf(-1, 1728)
///     .with_height(2200)
///     .with_tail_bits(TailBits::Zero)
///     .with_limits(Some(Limits::default().with_max_input_bytes(Some(1_000_000))));
/// assert_eq!(opts.columns(), 1728);
/// ```
#[derive(Clone, Debug)]
pub struct DecodeOptions {
    columns: u32,
    encoding: EncodingMode,
    termination: Termination,
    rows_are_byte_aligned: bool,
    end_of_line: bool,
    allow_eof: bool,
    black_is_1: bool,
    tail_bits: TailBits,
    damaged_rows_before_error: u32,
    msb_first: bool,
    limits: Option<Limits>,
    stop: StopCheck,
}

/// TIFF 6.0 Section 11 `T4Options` (tag 292) bit 0: 2D Group 3 coding.
const T4_OPT_2D: u32 = 0x1;
/// TIFF 6.0 Section 11 `T4Options` (tag 292) bit 1: uncompressed mode (unsupported).
const T4_OPT_UNCOMPRESSED: u32 = 0x2;
/// TIFF 6.0 Section 11 `T4Options` (tag 292) bit 2: `FILLBITS` byte-aligned EOLs.
const T4_OPT_FILLBITS: u32 = 0x4;
/// TIFF 6.0 Section 11 `T6Options` (tag 293) bit 1: uncompressed mode (unsupported).
const T6_OPT_UNCOMPRESSED: u32 = 0x2;

impl DecodeOptions {
    /// Create strict options for the given encoding mode and width (`columns`).
    ///
    /// Defaults to [`Termination::Marker`], `allow_eof = false`, `msb_first = true`,
    /// `end_of_line = true` for Group 3 modes (`false` for Group 4),
    /// `byte_aligned = false`, `black_is_1 = false`, [`TailBits::White`],
    /// `damaged_rows_before_error = 0`, and [`Limits::default()`].
    ///
    /// Chain [`.with_height(rows)`](Self::with_height) for height-delimited
    /// decoding.
    pub fn new(encoding: EncodingMode, columns: u32) -> Self {
        let end_of_line = matches!(encoding, EncodingMode::Group3_1D | EncodingMode::Group3_2D);
        DecodeOptions {
            columns,
            encoding,
            termination: Termination::Marker,
            rows_are_byte_aligned: false,
            end_of_line,
            allow_eof: false,
            black_is_1: false,
            tail_bits: TailBits::White,
            damaged_rows_before_error: 0,
            msb_first: true,
            limits: Some(Limits::default()),
            stop: StopCheck::none(),
        }
    }

    /// Create options matching PDF `CCITTFaxDecode` defaults (ISO 32000-1/2 §7.4.6 Table 11).
    ///
    /// Maps `k < 0` to [`EncodingMode::Group4`], `k == 0` to
    /// [`EncodingMode::Group3_1D`], and `k > 0` to [`EncodingMode::Group3_2D`].
    /// Sets [`Termination::Marker`], `allow_eof = true`, `end_of_line = false`,
    /// `byte_aligned = false`, `black_is_1 = false`, [`TailBits::White`],
    /// `msb_first = true`, and [`Limits::default()`].
    ///
    /// If `/EndOfBlock` is `false` and `/Rows > 0`, chain
    /// [`.with_height(rows)`](Self::with_height); if `/EndOfBlock` is `false`
    /// and `/Rows == 0`, chain [`.with_termination(Termination::Eof)`](Self::with_termination).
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
            encoding,
            termination: Termination::Marker,
            rows_are_byte_aligned: false,
            end_of_line: false,
            allow_eof: true,
            black_is_1: false,
            tail_bits: TailBits::White,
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
    /// shorter final strip, **not** raw `RowsPerStrip = u32::MAX`).
    /// Sets [`EncodingMode::Group3_1D`], [`Termination::Height`]`(rows)`,
    /// `byte_aligned = true`, `end_of_line = false`, `allow_eof = false`,
    /// `msb_first = true` (set `false` for TIFF `FillOrder = 2`), and
    /// `black_is_1 = true` (TIFF 6.0 / `libtiff` convention).
    pub fn tiff_rle(columns: u32, rows: u32) -> Self {
        DecodeOptions {
            columns,
            encoding: EncodingMode::Group3_1D,
            termination: Termination::Height(rows),
            rows_are_byte_aligned: true,
            end_of_line: false,
            allow_eof: false,
            black_is_1: true,
            tail_bits: TailBits::White,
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
    /// absent):
    /// - Bit 0 (`0x1`): `0` = [`EncodingMode::Group3_1D`], `1` = [`EncodingMode::Group3_2D`].
    /// - Bit 1 (`0x2`): uncompressed mode — returns `Err(Error::Unsupported)`.
    /// - Bit 2 (`0x4`): `FILLBITS` — enables byte-aligned EOL handling.
    ///
    /// Pass the strip's or tile's actual row count in `rows`.
    ///
    /// # Errors
    /// Returns [`Error::Unsupported`] if `t4_options` bit 1 (`0x2`) is set.
    /// Use [`Error::into_error`] to convert into `Error<E>` for a fallible reader.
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
            encoding,
            termination: Termination::Height(rows),
            rows_are_byte_aligned,
            end_of_line: true,
            allow_eof: false,
            black_is_1: true,
            tail_bits: TailBits::White,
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
    /// shorter final strip). Sets [`EncodingMode::Group4`],
    /// [`Termination::Height`]`(rows)`, `end_of_line = false`,
    /// `byte_aligned = false`, `allow_eof = false`, `msb_first = true` (set
    /// `false` for TIFF `FillOrder = 2`), and `black_is_1 = true`.
    ///
    /// If the TIFF file specifies tag 293 (`T6Options`), use
    /// [`DecodeOptions::tiff_group4_with_options`] to reject uncompressed mode
    /// (bit 1) with [`Error::Unsupported`].
    pub fn tiff_group4(columns: u32, rows: u32) -> Self {
        DecodeOptions {
            columns,
            encoding: EncodingMode::Group4,
            termination: Termination::Height(rows),
            rows_are_byte_aligned: false,
            end_of_line: false,
            allow_eof: false,
            black_is_1: true,
            tail_bits: TailBits::White,
            damaged_rows_before_error: 0,
            msb_first: true,
            limits: Some(Limits::default()),
            stop: StopCheck::none(),
        }
    }

    /// Create options for TIFF Compression = 4 (CCITT T.6 / Group 4 Fax,
    /// TIFF 6.0 Section 11), validating TIFF tag 293 (`T6Options`).
    ///
    /// Pass `0` when tag 293 is absent.
    ///
    /// # Errors
    /// Returns [`Error::Unsupported`] if `t6_options` bit 1 (`0x2`,
    /// uncompressed mode) is set. Use [`Error::into_error`] to convert into
    /// `Error<E>` for a fallible reader.
    pub fn tiff_group4_with_options(
        columns: u32,
        rows: u32,
        t6_options: u32,
    ) -> Result<Self, Error> {
        if (t6_options & T6_OPT_UNCOMPRESSED) != 0 {
            return Err(Error::Unsupported);
        }
        Ok(Self::tiff_group4(columns, rows))
    }

    /// Set how decoding terminates ([`Termination::Marker`],
    /// [`Termination::Height`], or [`Termination::Eof`]).
    #[must_use]
    pub fn with_termination(mut self, termination: Termination) -> Self {
        self.termination = termination;
        self
    }

    /// Shorthand for `.with_termination(Termination::Height(rows))`.
    #[must_use]
    pub fn with_height(mut self, rows: u32) -> Self {
        self.termination = Termination::Height(rows);
        self
    }

    /// Require an EOL marker before every encoded line (`true`), or treat EOL
    /// markers as optional (`false`).
    #[must_use]
    pub fn with_end_of_line(mut self, end_of_line: bool) -> Self {
        self.end_of_line = end_of_line;
        self
    }

    /// Enable byte alignment for encoded lines.
    ///
    /// When `end_of_line` is `true`, accepts both ITU-T T.4 / TIFF `FILLBITS`
    /// (zero padding before EOL so EOL *ends* on a byte boundary, plus RFC 3949
    /// `EOL + tag`) and PDF `EncodedByteAlign` (EOL *starts* on a byte
    /// boundary). When `end_of_line` is `false`, aligns before each row
    /// (PDF `EncodedByteAlign`, TIFF Compression 2).
    #[must_use]
    pub fn with_byte_aligned(mut self, byte_aligned: bool) -> Self {
        self.rows_are_byte_aligned = byte_aligned;
        self
    }

    /// Allow clean end-of-input at a row boundary (or after trailing zero pad
    /// bits / a single trailing EOL / partial RTC at EOF) to end decoding
    /// cleanly instead of returning [`Error::Invalid`].
    ///
    /// Always treated as `true` when [`Termination::Eof`] is active.
    #[must_use]
    pub fn with_allow_eof(mut self, allow_eof: bool) -> Self {
        self.allow_eof = allow_eof;
        self
    }

    /// Set output bit polarity for [`Row::pack`] / [`Decoder::pack_row`].
    ///
    /// - `false` (PDF default): `1 = white, 0 = black`.
    /// - `true` (TIFF / PBM default): `1 = black, 0 = white`.
    ///
    /// Does not affect [`Row::transitions`] or [`Row::pels`].
    #[must_use]
    pub fn with_black_is_1(mut self, black_is_1: bool) -> Self {
        self.black_is_1 = black_is_1;
        self
    }

    /// Set the bit value written into unused trailing bits of the final byte
    /// when packing a row whose width is not a multiple of 8.
    #[must_use]
    pub fn with_tail_bits(mut self, tail_bits: TailBits) -> Self {
        self.tail_bits = tail_bits;
        self
    }

    /// Set compressed input bit order within each byte (`true` = MSB-first /
    /// PDF / TIFF `FillOrder = 1`; `false` = LSB-first / TIFF `FillOrder = 2`).
    ///
    /// Affects compressed input only; packed output is always MSB-first.
    #[must_use]
    pub fn with_msb_first(mut self, msb_first: bool) -> Self {
        self.msb_first = msb_first;
        self
    }

    /// Maximum damaged rows to conceal before returning [`Error::Invalid`]
    /// (PDF `DamagedRowsBeforeError`, default `0`).
    ///
    /// Applies only when `end_of_line` is `true` and `encoding` is Group 3
    /// (`Group3_1D` or `Group3_2D`).
    #[must_use]
    pub fn with_damaged_rows_before_error(mut self, max_damaged: u32) -> Self {
        self.damaged_rows_before_error = max_damaged;
        self
    }

    /// Configure resource [`Limits`] (`None` disables pixel and byte caps).
    #[must_use]
    pub fn with_limits(mut self, limits: Option<Limits>) -> Self {
        self.limits = limits;
        self
    }

    /// Attach a cooperative cancellation [`StopCheck`].
    #[must_use]
    pub fn with_stop(mut self, stop: StopCheck) -> Self {
        self.stop = stop;
        self
    }

    /// Image width in pixels.
    pub fn columns(&self) -> u32 {
        self.columns
    }

    /// Byte length of one 1-bit packed scanline (`ceil(columns / 8)`).
    pub fn packed_row_len(&self) -> usize {
        ((u64::from(self.columns) + 7) / 8) as usize
    }

    /// Configured CCITT coding mode.
    pub fn encoding(&self) -> EncodingMode {
        self.encoding
    }

    /// Configured termination policy.
    pub fn termination(&self) -> Termination {
        self.termination
    }

    /// Whether an EOL marker is required before every encoded line.
    pub fn end_of_line(&self) -> bool {
        self.end_of_line
    }

    /// Whether encoded lines / EOLs are byte-aligned.
    pub fn is_byte_aligned(&self) -> bool {
        self.rows_are_byte_aligned
    }

    /// Whether clean EOF at a row boundary ends decoding cleanly.
    pub fn allow_eof(&self) -> bool {
        self.allow_eof || matches!(self.termination, Termination::Eof)
    }

    /// Output bit polarity for [`Row::pack`] / [`Decoder::pack_row`].
    pub fn black_is_1(&self) -> bool {
        self.black_is_1
    }

    /// Trailing pad-bit policy for [`Row::pack`] / [`Decoder::pack_row`].
    pub fn tail_bits(&self) -> TailBits {
        self.tail_bits
    }

    /// Input byte bit order (`true` = MSB-first, `false` = LSB-first).
    pub fn msb_first(&self) -> bool {
        self.msb_first
    }

    /// Maximum concealed damaged rows (Group 3 with required EOL only).
    pub fn damaged_rows_before_error(&self) -> u32 {
        self.damaged_rows_before_error
    }

    /// Configured resource limits, if any.
    pub fn limits(&self) -> Option<&Limits> {
        self.limits.as_ref()
    }

    /// Configured cooperative cancellation check.
    pub fn stop(&self) -> &StopCheck {
        &self.stop
    }

    #[inline]
    fn height_limit(&self) -> Option<u32> {
        match self.termination {
            Termination::Height(h) => Some(h),
            Termination::Marker | Termination::Eof => None,
        }
    }
}

/// A single decoded scanline yielded by [`Decoder::next_row`].
#[derive(Copy, Clone, Debug)]
pub struct Row<'a> {
    transitions: &'a [u32],
    index: u32,
    width: u32,
    black_is_1: bool,
    tail_bits: TailBits,
}

impl<'a> Row<'a> {
    /// Zero-based scanline index (`0` for the first row, `1` for the second, …).
    #[inline]
    pub fn index(&self) -> u32 {
        self.index
    }

    /// Canonical strictly-increasing color-change positions in `0..width`,
    /// implicitly starting in white (`&[]` = all white, `&[0]` = all black).
    #[inline]
    pub fn transitions(&self) -> &'a [u32] {
        self.transitions
    }

    /// Row width in pixels (`DecodeOptions::columns`).
    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Minimum destination byte length required by [`Row::pack`]: `ceil(width / 8)`.
    #[inline]
    pub fn packed_len(&self) -> usize {
        ((u64::from(self.width) + 7) / 8) as usize
    }

    /// Pack this scanline into 1-bit-per-pixel MSB-first bytes honoring the
    /// `black_is_1` polarity and [`TailBits`] policy configured on
    /// [`DecodeOptions`].
    ///
    /// # Panics
    /// Panics if `dst.len() < self.packed_len()`. Any bytes beyond
    /// `self.packed_len()` are left untouched.
    #[inline]
    pub fn pack(&self, dst: &mut [u8]) {
        pack_row_with_tail(
            self.transitions,
            self.width,
            self.black_is_1,
            self.tail_bits,
            dst,
        );
    }

    /// Iterate individual [`Color`] pixels across `0..width`.
    #[inline]
    pub fn pels(&self) -> impl Iterator<Item = Color> + 'a {
        pels(self.transitions, self.width)
    }
}

#[derive(Copy, Clone, Debug)]
enum TerminalError {
    Invalid,
    Unsupported,
    LimitExceeded,
    Stopped(StopReason),
    ReaderFailed,
}

impl TerminalError {
    fn to_error<E>(self) -> Error<E> {
        match self {
            TerminalError::Invalid | TerminalError::ReaderFailed => Error::Invalid,
            TerminalError::Unsupported => Error::Unsupported,
            TerminalError::LimitExceeded => Error::LimitExceeded,
            TerminalError::Stopped(reason) => Error::Stopped(reason),
        }
    }
}

/// Unified CCITT Group 3 / Group 4 streaming decoder.
///
/// Use [`Decoder::from_slice`] (returns [`SliceDecoder`]) for an in-memory
/// `&[u8]` buffer (64-bit bulk refills) or [`Decoder::new`] for a fallible byte
/// iterator, then loop over [`Decoder::next_row`].
pub struct Decoder<R> {
    reader: UnifiedReader<R>,
    reference: Vec<u32>,
    current: Vec<u32>,
    /// Populated only when `ref_has_zero_run` is true (collapsing `[x, x]`
    /// zero-length run pairs so public transitions stay strictly canonical).
    canonical: Vec<u32>,
    ref_has_zero_run: bool,
    options: DecodeOptions,
    lines_decoded: u32,
    pixels_emitted: u64,
    damaged_rows: u32,
    prev_row_damaged: bool,
    eol_already_consumed: bool,
    pending_empty_damaged_rows: u8,
    finished: bool,
    terminal: Option<TerminalError>,
}

impl<'a> Decoder<SliceInput<'a>> {
    /// Create a decoder directly from an in-memory byte slice using safe 64-bit
    /// bulk refills (`u64::from_be_bytes` / `u64::from_le_bytes`).
    ///
    /// Preserves exact [`Decoder::bytes_used`], [`Limits::max_input_bytes`],
    /// and [`StopCheck`] semantics. For a one-shot callback over `&[u8]`, see
    /// [`decode_slice`].
    ///
    /// # Errors
    /// - [`Error::Stopped`] if `options.stop()` has already fired.
    /// - [`Error::Invalid`] if `options.columns() == 0`.
    /// - [`Error::LimitExceeded`] if `Termination::Height(rows)` has
    ///   `columns * rows > Limits::max_pixels()`.
    pub fn from_slice(data: &'a [u8], options: DecodeOptions) -> Result<Self, Error<Infallible>> {
        Self::from_source(SliceInput::new(data), options)
    }
}

impl<E, R: Iterator<Item = Result<u8, E>>> Decoder<R> {
    /// Create a decoder from any fallible byte iterator (for example
    /// `std::io::Read::bytes()`).
    ///
    /// For an in-memory `&[u8]`, prefer [`Decoder::from_slice`] (or
    /// [`decode_slice`]) for faster 64-bit bulk refills. Construction prefills
    /// the internal bit buffer unless `Termination::Height(0)` is configured.
    ///
    /// # Errors
    /// - [`Error::Stopped`] if `options.stop()` has already fired (checked
    ///   before pulling any input bytes).
    /// - [`Error::Invalid`] if `options.columns() == 0`.
    /// - [`Error::LimitExceeded`] if `Termination::Height(rows)` has
    ///   `columns * rows > Limits::max_pixels()`.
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

        let max_input_bytes = options.limits.as_ref().and_then(|l| l.max_input_bytes);
        let max_pixels = options.limits.as_ref().and_then(|l| l.max_pixels);
        let height = options.height_limit();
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
        let allow_24bit_lookahead = R::IS_SLICE
            || matches!(options.termination, Termination::Marker)
            || height.is_some_and(|rows| rows > 24);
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
            canonical: Vec::new(),
            ref_has_zero_run: false,
            options,
            lines_decoded: 0,
            pixels_emitted: 0,
            damaged_rows: 0,
            prev_row_damaged: false,
            eol_already_consumed: false,
            pending_empty_damaged_rows: 0,
            finished: zero_height_delimited,
            terminal: None,
        })
    }

    fn can_recover_damaged(&self) -> bool {
        self.options.end_of_line
            && !matches!(self.options.encoding, EncodingMode::Group4)
            && self.options.damaged_rows_before_error > 0
    }

    #[inline]
    fn canonical_transitions(&self) -> &[u32] {
        if self.ref_has_zero_run {
            &self.canonical
        } else {
            &self.reference
        }
    }

    fn rebuild_canonical(&mut self) {
        self.canonical.clear();
        for &pos in &self.reference {
            if self.canonical.last() == Some(&pos) {
                self.canonical.pop();
            } else {
                self.canonical.push(pos);
            }
        }
    }

    /// Decode and return the next scanline.
    ///
    /// - `Ok(Some(row))` yields one committed scanline (including a concealed
    ///   replacement row when `damaged_rows_before_error > 0`).
    /// - `Ok(None)` means decoding has ended cleanly (EOFB/RTC marker reached,
    ///   configured height reached, or clean EOF when allowed).
    /// - `Err(err)` latches the decoder in a terminal error state (never
    ///   yielding corrupt partial rows on subsequent calls) while preserving
    ///   [`Decoder::transitions`], [`Decoder::lines_decoded`], and
    ///   [`Decoder::damaged_rows`] at the last committed row.
    pub fn next_row(&mut self) -> Result<Option<Row<'_>>, Error<R::Error>> {
        if let Some(err) = self.terminal {
            return Err(err.to_error());
        }
        let has_row = match self.advance_row_inner() {
            Ok(has_row) => has_row,
            Err(err) => {
                self.terminal = Some(match &err {
                    Error::Invalid => TerminalError::Invalid,
                    Error::Unsupported => TerminalError::Unsupported,
                    Error::LimitExceeded => TerminalError::LimitExceeded,
                    Error::Stopped(reason) => TerminalError::Stopped(*reason),
                    Error::Reader(_) => TerminalError::ReaderFailed,
                });
                return Err(err);
            }
        };
        if has_row {
            Ok(Some(Row {
                transitions: self.canonical_transitions(),
                index: self.lines_decoded - 1,
                width: self.options.columns,
                black_is_1: self.options.black_is_1,
                tail_bits: self.options.tail_bits,
            }))
        } else {
            Ok(None)
        }
    }

    fn advance_row_inner(&mut self) -> Result<bool, Error<R::Error>> {
        if self.finished {
            return Ok(false);
        }
        self.options.stop.check()?;

        let height_limit = self.options.height_limit();
        if let Some(rows) = height_limit {
            if self.lines_decoded >= rows {
                self.reader.align_eod_in_place();
                self.finished = true;
                return Ok(false);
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
                return Ok(false);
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
        let is_height_last_row = if let Some(rows) = height_limit {
            if !R::IS_SLICE && rows.saturating_sub(lines) < 24 {
                self.reader.cap_lookahead_16();
            }
            lines >= rows
        } else {
            false
        };

        let mut row_has_zero_run = false;
        let mut decode_result = match self.options.encoding {
            EncodingMode::Group4 => self.decode_2d_row(&mut row_has_zero_run),
            EncodingMode::Group3_1D => decode_1d_line(
                &mut self.reader,
                &mut self.current,
                width,
                &self.options.stop,
            ),
            EncodingMode::Group3_2D => self.decode_g3_2d_row(&mut row_has_zero_run),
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
                self.ref_has_zero_run = row_has_zero_run;
                if row_has_zero_run {
                    self.rebuild_canonical();
                }
                self.prev_row_damaged = false;
                self.lines_decoded = lines;
                self.pixels_emitted = pixels;
                if is_height_last_row {
                    self.reader.align_eod_in_place();
                    self.finished = true;
                }
                Ok(true)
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

    /// Substitute a concealed row when `damaged_rows_before_error > 0`
    /// (ISO 32000-1:2008 §7.4.6 Table 11 caps the tolerated damaged-row count;
    /// following standard Group 3 concealment, repeat the previous row if it
    /// was undamaged and not row 0, otherwise emit an all-white row).
    fn commit_substituted_damaged_row(
        &mut self,
        next_lines: u32,
        next_pixels: u64,
    ) -> Result<bool, Error<R::Error>> {
        if self.damaged_rows >= self.options.damaged_rows_before_error {
            self.damaged_rows = self.damaged_rows.saturating_add(1);
            return Err(Error::Invalid);
        }
        self.damaged_rows += 1;
        if self.prev_row_damaged || self.lines_decoded == 0 {
            self.reference.clear();
            self.ref_has_zero_run = false;
        }
        self.current.clear();
        self.prev_row_damaged = true;
        self.lines_decoded = next_lines;
        self.pixels_emitted = next_pixels;
        if self
            .options
            .height_limit()
            .is_some_and(|rows| self.lines_decoded >= rows)
        {
            self.reader.align_eod_in_place();
            self.finished = true;
        }
        Ok(true)
    }

    /// Check that an EOL (with optional fill/pad bits) or clean EOF follows a
    /// completed EOL-framed row before committing it under recovery mode.
    fn verify_post_row_eol(&mut self) -> Result<(), Error<R::Error>> {
        self.reader.fill_to(16, &self.options.stop)?;
        if self.reader.is_eol_ahead() {
            return Ok(());
        }
        if self.options.allow_eof() && self.reader.at_clean_eof(&self.options.stop)? {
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
        let allow_eof = self.options.allow_eof();
        self.reader.fill_to(16, &self.options.stop)?;
        if allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
            return Ok(PrepareOutcome::EndOfBlock);
        }

        if self.lines_decoded > 0 && self.options.rows_are_byte_aligned {
            if self.options.end_of_line {
                if !self.reader.is_eol_ahead() {
                    self.reader.align_to_byte(&self.options.stop)?;
                    if allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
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
                if allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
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
            if allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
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
                if allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
                    return Ok(PrepareOutcome::EndOfBlock);
                }
            }
        }

        Ok(PrepareOutcome::Ready)
    }

    fn prepare_g3_row(&mut self, is_2d: bool) -> Result<PrepareOutcome, Error<R::Error>> {
        let allow_eof = self.options.allow_eof();
        self.reader.fill_to(16, &self.options.stop)?;
        let consumed_eol = if self.eol_already_consumed {
            self.eol_already_consumed = false;
            true
        } else {
            if allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
                return Ok(PrepareOutcome::EndOfBlock);
            }

            if self.lines_decoded > 0 && self.options.rows_are_byte_aligned {
                if self.options.end_of_line {
                    if !self.reader.is_eol_ahead() {
                        self.reader.align_to_byte(&self.options.stop)?;
                        if allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
                            return Ok(PrepareOutcome::EndOfBlock);
                        }
                    }
                } else if !is_direct_g3_rtc(&mut self.reader, is_2d, &self.options.stop)? {
                    self.reader.align_to_byte(&self.options.stop)?;
                    if allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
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
            if allow_eof && self.reader.at_clean_eof(&self.options.stop)? {
                return Ok(PrepareOutcome::EndOfBlock);
            }
            let allow_empty_rows = self.can_recover_damaged();
            return probe_and_consume_rtc(
                &mut self.reader,
                is_2d,
                allow_eof,
                allow_empty_rows,
                &self.options.stop,
            );
        }

        Ok(PrepareOutcome::Ready)
    }

    fn decode_g3_2d_row(&mut self, has_zero_run: &mut bool) -> Result<(), Error<R::Error>> {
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
            self.decode_2d_row(has_zero_run)
        }
    }

    fn decode_2d_row(&mut self, has_zero_run: &mut bool) -> Result<(), Error<R::Error>> {
        decode_2d_line(
            &mut self.reader,
            &self.reference,
            self.ref_has_zero_run,
            &mut self.current,
            has_zero_run,
            self.options.columns,
            &self.options.stop,
        )
    }

    /// Get the decoded canonical transitions for the most recently committed row.
    ///
    /// Prefer [`Row::transitions`] inside a [`Decoder::next_row`] loop; this
    /// accessor remains useful for inspecting the last committed row after an
    /// early stop or error. Transitions are strictly increasing positions in
    /// `0..columns`, implicitly starting in [`Color::White`] (`&[]` = all white,
    /// `&[0]` = all black).
    pub fn transitions(&self) -> &[u32] {
        self.canonical_transitions()
    }

    /// Pack the most recently committed row into 1-bit-per-pixel MSB-first
    /// bytes, honoring `black_is_1` and [`TailBits`] configured on
    /// [`DecodeOptions`].
    ///
    /// Prefer [`Row::pack`] inside a [`Decoder::next_row`] loop.
    ///
    /// # Panics
    /// Panics if `dst.len() < self.packed_row_len()`. Any bytes beyond
    /// `self.packed_row_len()` are left untouched.
    pub fn pack_row(&self, dst: &mut [u8]) {
        pack_row_with_tail(
            self.canonical_transitions(),
            self.options.columns,
            self.options.black_is_1,
            self.options.tail_bits,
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

    /// Byte length of one 1-bit packed scanline (`ceil(columns / 8)`), for
    /// sizing the buffer passed to [`Row::pack`] or [`Decoder::pack_row`].
    pub fn packed_row_len(&self) -> usize {
        self.options.packed_row_len()
    }

    /// Number of damaged rows concealed under
    /// [`DecodeOptions::damaged_rows_before_error`].
    pub fn damaged_rows(&self) -> u32 {
        self.damaged_rows
    }

    /// Total number of bytes loaded from the underlying source, including
    /// unread lookahead bytes buffered ahead of the current bit position.
    ///
    /// Use this to observe how far a shared iterator was advanced; use
    /// [`Decoder::bytes_used`] to find the exact logical byte offset where the
    /// CCITT stream ended.
    pub fn bytes_loaded(&self) -> usize {
        self.reader.bytes_consumed()
    }

    /// Exact logical byte offset consumed up to the current decoder position,
    /// excluding unread lookahead bytes and any single EOF-probe byte.
    ///
    /// Use this after [`Decoder::next_row`] returns `Ok(None)` when slicing an
    /// in-memory buffer or locating the byte immediately following an inline
    /// PDF stream; it includes the end-of-data (EOD) byte-boundary alignment
    /// specified by ISO 32000-1/2 §7.4.6.
    pub fn bytes_used(&self) -> usize {
        self.reader.bytes_used()
    }
}

/// Pack canonical white-first transitions into 1-bit-per-pixel MSB-first bytes
/// with [`TailBits::White`] padding.
///
/// - `black_is_1 = false` (PDF default): `1 = white, 0 = black`. For width 4
///   and `&[2]` (`[W, W, B, B]`), outputs `0b1100_1111`.
/// - `black_is_1 = true` (TIFF / PBM default): `1 = black, 0 = white`. For
///   width 4 and `&[2]`, outputs `0b0011_0000`.
///
/// For zero-filled unused trailing bits under `black_is_1 = false`, use
/// [`pack_row_with_tail`] with [`TailBits::Zero`].
///
/// # Panics
/// Panics if `dst.len() < ((u64::from(width) + 7) / 8) as usize`. Any bytes
/// beyond `ceil(width / 8)` are left untouched.
pub fn pack_row(transitions: &[u32], width: u32, black_is_1: bool, dst: &mut [u8]) {
    pack_row_with_tail(transitions, width, black_is_1, TailBits::White, dst);
}

/// Like [`pack_row`], with an explicit [`TailBits`] policy for unused trailing
/// bits in the final byte when `width % 8 != 0`.
///
/// For width 4, `&[2]`, and `black_is_1 = false`:
/// - [`TailBits::White`] writes `0b1100_1111`.
/// - [`TailBits::Zero`] writes `0b1100_0000`.
///
/// # Panics
/// Panics if `dst.len() < ((u64::from(width) + 7) / 8) as usize`. Any bytes
/// beyond `ceil(width / 8)` are left untouched.
pub fn pack_row_with_tail(
    transitions: &[u32],
    width: u32,
    black_is_1: bool,
    tail_bits: TailBits,
    dst: &mut [u8],
) {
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
        pack_row_inner::<true>(transitions, width, tail_bits, row);
    } else {
        pack_row_inner::<false>(transitions, width, tail_bits, row);
    }
}

fn pack_row_inner<const BLACK_IS_1: bool>(
    transitions: &[u32],
    width: u32,
    tail_bits: TailBits,
    row: &mut [u8],
) {
    let white_byte = if BLACK_IS_1 { 0x00 } else { 0xFF };
    row.fill(white_byte);
    if !transitions.is_empty() {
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
    if !BLACK_IS_1 && matches!(tail_bits, TailBits::Zero) {
        let rem = (width & 7) as u8;
        if rem != 0 {
            if let Some(last) = row.last_mut() {
                *last &= 0xFFu8 << (8 - rem);
            }
        }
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

/// Decode a CCITT-encoded image directly from an in-memory byte slice using
/// [`Decoder::from_slice`] (64-bit bulk refills).
///
/// The callback `line_cb` receives each row's canonical transitions (`&[u32]`,
/// strictly increasing and `< columns`, implicitly starting in white). Use
/// [`Decoder::from_slice`] instead if you need early abort, [`Row::pack`], or
/// [`Decoder::bytes_used`].
pub fn decode_slice(
    input: &[u8],
    options: DecodeOptions,
    mut line_cb: impl FnMut(&[u32]),
) -> Result<(), Error<Infallible>> {
    let mut decoder = Decoder::from_slice(input, options)?;

    while let Some(row) = decoder.next_row()? {
        line_cb(row.transitions());
    }

    Ok(())
}

/// Decode a CCITT-encoded image from an infallible byte iterator using
/// [`Decoder::new`].
///
/// For an in-memory `&[u8]` slice, prefer [`decode_slice`] (or
/// [`Decoder::from_slice`]) for faster 64-bit bulk refills. Use [`Decoder::new`]
/// directly if you need fallible I/O (`std::io::Read::bytes()`), early abort,
/// or [`Decoder::bytes_used`].
pub fn decode(
    input: impl Iterator<Item = u8>,
    options: DecodeOptions,
    mut line_cb: impl FnMut(&[u32]),
) -> Result<(), Error<Infallible>> {
    let reader = input.map(Result::<u8, Infallible>::Ok);
    let mut decoder = Decoder::new(reader, options)?;

    while let Some(row) = decoder.next_row()? {
        line_cb(row.transitions());
    }

    Ok(())
}
