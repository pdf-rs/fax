use alloc::vec;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::fmt;
use core::iter::repeat;
use core::mem;

use crate::maps::{black, mode, white, Mode};
use crate::{BitReader, ByteReader, Color, Transitions};

fn with_markup<D, R>(decoder: D, reader: &mut R) -> Option<u32>
where
    D: Fn(&mut R) -> Option<u16>,
{
    let mut sum: u32 = 0;
    while let Some(n) = decoder(reader) {
        //print!("{} ", n);
        sum = sum.checked_add(n as u32)?;
        if n < 64 {
            //debug!("= {}", sum);
            return Some(sum);
        }
    }
    None
}

pub(crate) enum RunDecode {
    Run(u32),
    Eol,
    Unsupported,
    Unavailable,
    Overflow,
}

pub(crate) fn colored_strict(
    current: Color,
    reader: &mut impl BitReader,
    allow_1d_extension: bool,
) -> RunDecode {
    let mut sum: u32 = 0;
    loop {
        // ITU-T T.4 Table 4/5: 1-D uncompressed mode entrance (`000000001111`).
        if allow_1d_extension && reader.peek(12) == Some(0x000F) {
            return RunDecode::Unsupported;
        }
        // Nine leading zeros cannot start any valid T.4 white (max 7) or black
        // (max 6) run-length code; bail before the prefix table consumes EOL bits.
        if reader.peek(9) == Some(0) {
            return RunDecode::Eol;
        }
        let n = match current {
            Color::Black => black::decode(reader),
            Color::White => white::decode(reader),
        };
        let Some(n) = n else {
            return RunDecode::Unavailable;
        };
        match sum.checked_add(u32::from(n)) {
            Some(next) => sum = next,
            None => return RunDecode::Overflow,
        }
        if n < 64 {
            return RunDecode::Run(sum);
        }
    }
}

fn colored(current: Color, reader: &mut impl BitReader) -> Option<u32> {
    //debug!("{:?}", current);
    match current {
        Color::Black => with_markup(black::decode, reader),
        Color::White => with_markup(white::decode, reader),
    }
}

/// Turn a list of color changing position into an iterator of pixel colors
///
/// The width of the line/image has to be given in `width`.
/// The iterator will produce exactly that many items.
pub fn pels(line: &[u32], width: u32) -> impl Iterator<Item = Color> + '_ {
    let mut color = Color::White;
    let mut last = 0;
    let pad_color = if line.len() & 1 == 1 { !color } else { color };
    line.iter()
        .flat_map(move |&p| {
            let c = color;
            color = !color;
            let n = p.saturating_sub(last);
            last = p;
            repeat(c).take(n as usize)
        })
        .chain(repeat(pad_color))
        .take(width as usize)
}

/// Decode a Group 3 encoded image.
///
/// The callback `line_cb` is called for each decoded line.
/// The argument is the list of positions of color change, starting with white.
///
/// To obtain an iterator over the pixel colors, the `pels` function is provided.
pub fn decode_g3(input: impl Iterator<Item = u8>, mut line_cb: impl FnMut(&[u32])) -> Option<()> {
    let reader = input.map(Result::<u8, Infallible>::Ok);
    let mut decoder = Group3Decoder::new(reader).ok()?;

    while let Ok(status) = decoder.advance() {
        // Always emit the decoded line before checking for end-of-document.
        // The last line before the RTC (Return To Control) marker contains
        // valid data that should not be dropped.
        line_cb(decoder.transitions());
        if status == DecodeStatus::End {
            return Some(());
        }
    }
    None
}

#[derive(PartialEq, Eq, Debug, Copy, Clone)]
pub enum DecodeStatus {
    Incomplete,
    End,
}

pub struct Group3Decoder<R> {
    reader: ByteReader<R>,
    current: Vec<u32>,
}
impl<E: fmt::Debug, R: Iterator<Item = Result<u8, E>>> Group3Decoder<R> {
    pub fn new(reader: R) -> Result<Self, DecodeError<E>> {
        let mut reader = ByteReader::new(reader).map_err(DecodeError::Reader)?;
        // Skip any fill bits (zeros) then consume the initial EOL marker.
        skip_to_eol(&mut reader).map_err(|_| DecodeError::Invalid)?;

        Ok(Group3Decoder {
            reader,
            current: vec![],
        })
    }
    pub fn advance(&mut self) -> Result<DecodeStatus, DecodeError<E>> {
        self.current.clear();
        let mut a0: u32 = 0;
        let mut color = Color::White;
        loop {
            // Check for EOL before attempting to parse a run-length code.
            // This prevents the prefix tree from destructively consuming
            // EOL bits that it can't match as a valid code.
            if is_eol_ahead(&self.reader) {
                break;
            }
            match colored(color, &mut self.reader) {
                Some(p) => {
                    a0 = a0.checked_add(p).ok_or(DecodeError::Invalid)?;
                    self.current.push(a0);
                    color = !color;
                }
                None => break,
            }
        }
        // Skip any fill bits and consume the EOL.
        skip_to_eol(&mut self.reader).map_err(|_| DecodeError::Invalid)?;

        // Check for end-of-document: 6 consecutive EOLs (5 more after the one above).
        for _ in 0..5 {
            if is_eol_ahead(&self.reader) {
                skip_to_eol(&mut self.reader).map_err(|_| DecodeError::Invalid)?;
            } else {
                return Ok(DecodeStatus::Incomplete);
            }
        }

        Ok(DecodeStatus::End)
    }
    pub fn transitions(&self) -> &[u32] {
        &self.current
    }
}

/// Check if the next bits form an EOL marker (possibly with fill bits).
///
/// An EOL is `000000000001` (11 zeros + 1). Fill bits add extra leading
/// zeros for byte alignment (up to 7). No valid run-length code has more
/// than 7 leading zeros, so 8+ leading zeros guarantees fill + EOL.
///
/// We peek at 9 bits: if all zero, this is definitely fill+EOL or bare EOL
/// (the EOL itself starts with 11 zeros). This handles any fill count
/// without exceeding the 16-bit peek window.
fn is_eol_ahead<E, R: Iterator<Item = Result<u8, E>>>(reader: &ByteReader<R>) -> bool {
    // 9 zero bits cannot be the start of any valid run-length code
    // (max leading zeros in any code is 7). Must be fill + EOL.
    // This also matches bare EOL (000000000001) since its first 9 bits are zero.
    reader.peek(9) == Some(0)
}

/// Skip zero fill bits and consume the EOL marker (000000000001).
/// Returns Err if no valid EOL is found.
fn skip_to_eol<E: fmt::Debug, R: Iterator<Item = Result<u8, E>>>(
    reader: &mut ByteReader<R>,
) -> Result<(), DecodeError<E>> {
    // Skip zero fill bits (used for byte alignment in Group3Options bit 2).
    while reader.peek(1) == Some(0) {
        reader.consume(1).map_err(DecodeError::Reader)?;
    }
    // The next bit should be the '1' that terminates the EOL.
    if reader.peek(1) == Some(1) {
        reader.consume(1).map_err(DecodeError::Reader)?;
        Ok(())
    } else {
        Err(DecodeError::Invalid)
    }
}

/// Decode a Group 4 Image
///
/// - `width` is the width of the image.
/// - The callback `line_cb` is called for each decoded line.
///   The argument is the list of positions of color change, starting with white.
///
///   If `height` is specified, at most that many lines will be decoded,
///   otherwise data is decoded until the end-of-block marker (or end of data).
///
/// To obtain an iterator over the pixel colors, the `pels` function is provided.
pub fn decode_g4(
    input: impl Iterator<Item = u8>,
    width: u32,
    height: Option<u32>,
    mut line_cb: impl FnMut(&[u32]),
) -> Option<()> {
    let reader = input.map(Result::<u8, Infallible>::Ok);
    let mut decoder = Group4Decoder::new(reader, width).ok()?;

    let max_lines = height.unwrap_or(u32::MAX);
    let mut lines_emitted: u32 = 0;

    while lines_emitted < max_lines {
        let status = decoder.advance().ok()?;
        if status == DecodeStatus::End {
            break;
        }
        line_cb(decoder.transition());
        lines_emitted += 1;
    }

    // Some encoders omit trailing all-white lines before the EOFB,
    // expecting the receiver to pad to the known height.
    // Empty transitions = all-white line (pels handles this correctly).
    if let Some(h) = height {
        while lines_emitted < h {
            line_cb(&[]);
            lines_emitted += 1;
        }
    }

    Some(())
}

#[derive(Debug)]
pub enum DecodeError<E> {
    Reader(E),
    Invalid,
    Unsupported,
}
impl<E> fmt::Display for DecodeError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Decode Error")
    }
}
#[cfg(feature = "std")]
impl<E: std::error::Error> std::error::Error for DecodeError<E> {}

pub(crate) enum Line2dStatus {
    Complete,
    Eof,
    CodeUnavailable,
}

/// Shared 2D line decoder used by both `Group4Decoder` and `unified::Decoder`.
///
/// When `strict` is false, preserves `Group4Decoder` compatibility (breaking
/// out of the row loop on out-of-range/non-monotonic vertical steps and
/// accepting horizontal mode as-is). When `strict` is true, rejects
/// out-of-range/non-monotonic vertical steps, horizontal runs exceeding
/// `width` or producing non-monotonic edges, and missing `b2` in pass mode.
pub(crate) fn decode_2d_line<R: BitReader>(
    reader: &mut R,
    reference: &[u32],
    current: &mut Vec<u32>,
    width: u32,
    strict: bool,
) -> Result<Line2dStatus, DecodeError<R::Error>> {
    let mut transitions = Transitions::new(reference);
    let mut a0 = 0;
    let mut color = Color::White;
    let mut start_of_row = true;

    loop {
        if strict && reader.peek(7) == Some(0) {
            return Ok(Line2dStatus::Eof);
        }
        let mode = match mode::decode(reader) {
            Some(mode) => mode,
            None => return Ok(Line2dStatus::CodeUnavailable),
        };

        match mode {
            Mode::Pass => {
                if start_of_row && color == Color::White {
                    transitions.pos += 1;
                } else {
                    transitions
                        .next_color(a0, !color, false)
                        .ok_or(DecodeError::Invalid)?;
                }
                if let Some(b2) = transitions.next() {
                    a0 = b2;
                } else if strict {
                    return Err(DecodeError::Invalid);
                }
            }
            Mode::Vertical(delta) => {
                let b1 = transitions
                    .next_color(a0, !color, start_of_row)
                    .unwrap_or(width);
                let a1 = match b1.checked_add_signed(delta as i32) {
                    Some(a1) if (start_of_row || a1 > a0) && a1 <= width => a1,
                    _ if strict => return Err(DecodeError::Invalid),
                    _ => break,
                };
                // Canonical form: only store transitions strictly less
                // than width. A transition at width is the implicit
                // end-of-line and is not a color change.
                if a1 < width {
                    current.push(a1);
                }
                color = !color;
                a0 = a1;
                if delta < 0 {
                    transitions.seek_back(a0);
                }
            }
            Mode::Horizontal => {
                let (a0a1, a1a2) = if strict {
                    let a0a1 = match colored_strict(color, reader, false) {
                        RunDecode::Run(n) => n,
                        RunDecode::Eol => return Ok(Line2dStatus::Eof),
                        RunDecode::Unsupported => return Err(DecodeError::Unsupported),
                        RunDecode::Unavailable => return Ok(Line2dStatus::CodeUnavailable),
                        RunDecode::Overflow => return Err(DecodeError::Invalid),
                    };
                    let a1a2 = match colored_strict(!color, reader, false) {
                        RunDecode::Run(n) => n,
                        RunDecode::Eol => return Ok(Line2dStatus::Eof),
                        RunDecode::Unsupported => return Err(DecodeError::Unsupported),
                        RunDecode::Unavailable => return Ok(Line2dStatus::CodeUnavailable),
                        RunDecode::Overflow => return Err(DecodeError::Invalid),
                    };
                    (a0a1, a1a2)
                } else {
                    let Some(a0a1) = colored(color, reader) else {
                        return Ok(Line2dStatus::CodeUnavailable);
                    };
                    let Some(a1a2) = colored(!color, reader) else {
                        return Ok(Line2dStatus::CodeUnavailable);
                    };
                    (a0a1, a1a2)
                };
                let a1 = a0.checked_add(a0a1).ok_or(DecodeError::Invalid)?;
                let a2 = a1.checked_add(a1a2).ok_or(DecodeError::Invalid)?;
                if strict {
                    let non_monotonic_a1 = current.last().is_some_and(|&prev| a1 <= prev);
                    if non_monotonic_a1 || a2 > width || (a2 < width && a1a2 == 0) {
                        return Err(DecodeError::Invalid);
                    }
                }
                if a1 < width {
                    current.push(a1);
                }
                if a2 >= width {
                    break;
                }
                current.push(a2);
                a0 = a2;
            }
            Mode::Extension => {
                if reader.peek(3).is_none() {
                    return Ok(Line2dStatus::CodeUnavailable);
                }
                if strict {
                    reader.consume(3).map_err(DecodeError::Reader)?;
                } else {
                    let _ = reader.consume(3);
                }
                return Err(DecodeError::Unsupported);
            }
            Mode::EOF => return Ok(Line2dStatus::Eof),
        }
        start_of_row = false;

        if a0 >= width {
            break;
        }
    }

    Ok(Line2dStatus::Complete)
}

pub struct Group4Decoder<R> {
    reader: ByteReader<R>,
    reference: Vec<u32>,
    current: Vec<u32>,
    width: u32,
}
impl<E, R: Iterator<Item = Result<u8, E>>> Group4Decoder<R> {
    pub fn new(reader: R, width: u32) -> Result<Self, E> {
        Ok(Group4Decoder {
            reader: ByteReader::new(reader)?,
            reference: Vec::new(),
            current: Vec::new(),
            width,
        })
    }
    // when Complete::Complete is returned, there is no useful data in .transitions() or .line()
    pub fn advance(&mut self) -> Result<DecodeStatus, DecodeError<E>> {
        self.current.clear();
        match decode_2d_line(
            &mut self.reader,
            &self.reference,
            &mut self.current,
            self.width,
            false,
        )? {
            Line2dStatus::Complete => {}
            Line2dStatus::Eof => return Ok(DecodeStatus::End),
            Line2dStatus::CodeUnavailable => return Err(DecodeError::Invalid),
        }

        mem::swap(&mut self.reference, &mut self.current);
        self.current.clear();

        Ok(DecodeStatus::Incomplete)
    }

    pub fn transition(&self) -> &[u32] {
        &self.reference
    }

    pub fn line(&self) -> Line<'_> {
        Line {
            transitions: &self.reference,
            width: self.width,
        }
    }
}

pub struct Line<'a> {
    pub transitions: &'a [u32],
    pub width: u32,
}
impl<'a> Line<'a> {
    pub fn pels(&self) -> impl Iterator<Item = Color> + 'a {
        pels(self.transitions, self.width)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maps::EDFB_HALF;

    /// Fuzz artifact: 5 bytes that triggered checked_add overflow in G4
    /// horizontal mode before the fix. The overflow is now caught by
    /// checked_add and the decoder recovers, producing partial output.
    #[test]
    fn g4_fuzz_crash_horizontal_overflow() {
        let data: Vec<u8> = vec![0xe8, 0x05, 0x00, 0x00, 0x00];
        let mut lines = 0u32;
        let result = decode_g4(data.into_iter(), 100, Some(10), |_| {
            lines += 1;
        });
        // Decoder recovers from the overflow and produces some lines.
        // The key assertion: no panic. Before the fix this was an
        // "attempt to add with overflow" panic.
        assert!(
            result.is_some(),
            "decoder should recover from caught overflow"
        );
        assert!(lines <= 10, "should not exceed requested height");
    }

    /// Fuzz artifact: 119 bytes that triggered G3 run-length overflow.
    /// After the fix, checked_add returns DecodeError::Invalid and the
    /// decoder returns None.
    #[test]
    fn g3_fuzz_crash_run_length_overflow() {
        let mut data = vec![
            0x10, 0x10, 0x00, 0x04, 0x00, 0x10, 0x00, 0xb3, 0x00, 0x00, 0x10, 0x00, 0xb3, 0x00,
            0x10, 0x10,
        ];
        data.extend_from_slice(&[0xce; 103]);
        let result = decode_g3(data.into_iter(), |_| {});
        assert_eq!(result, None, "corrupt G3 data should return None");
    }

    /// Width > 32767 used to overflow i16 in vertical mode delta.
    /// Now uses i32 — must not panic.
    #[test]
    fn g4_large_width_no_overflow() {
        let data: Vec<u8> = vec![0x00; 512];
        let result = decode_g4(data.into_iter(), 40000, Some(1), |_| {});
        let _ = result; // must not panic
    }

    /// Zero-width image: degenerate, must not loop forever or panic.
    #[test]
    fn g4_zero_width_no_panic() {
        let data: Vec<u8> = vec![0x00; 64];
        let result = decode_g4(data.into_iter(), 0, Some(1), |_| {});
        let _ = result; // must not panic
    }

    /// Random bytes fed to G3 decoder — must not panic regardless of content.
    #[test]
    fn g3_random_bytes_no_panic() {
        let data: Vec<u8> = (0..512).map(|i| (i * 37 + 13) as u8).collect();
        let result = decode_g3(data.into_iter(), |_| {});
        let _ = result; // must not panic
    }

    /// Roundtrip: a line with a color change at width-1 should produce
    /// the same pels after encode→decode. Note that transition lists are
    /// NOT a canonical representation — e.g., `[3]` and `[3, 4]` both
    /// represent "3 white + 1 black" at width=4. We compare pels (the
    /// semantic form) rather than transition lists.
    #[test]
    fn g4_roundtrip_width_boundary_transition() {
        let transitions = vec![3u32, 4];
        let width = 4u32;
        let input_pels: Vec<_> = super::pels(&transitions, width).collect();
        let writer = crate::VecWriter::new();
        let mut encoder = crate::encoder::Encoder::new(writer);
        let _ = encoder.encode_line(input_pels.iter().copied(), width);
        let encoded = encoder.finish().unwrap().finish();
        let mut decoded = Vec::new();
        let _ = decode_g4(encoded.into_iter(), width, Some(1), |line| {
            decoded.push(line.to_vec());
        });
        let decoded_line = decoded.first().expect("decoded one line");
        let output_pels: Vec<_> = super::pels(decoded_line, width).collect();
        assert_eq!(
            input_pels, output_pels,
            "pels must roundtrip (decoded transitions: {:?})",
            decoded_line
        );
    }

    /// Single transition at arbitrary position should roundtrip cleanly.
    /// Regression for the 23 "crash" artifacts surfaced by cargo fuzz cmin:
    /// the decoder was producing non-canonical transition lists (appending
    /// width sentinel), which the fuzz assertion flagged as mismatches.
    #[test]
    fn g4_roundtrip_canonical_form() {
        for &(width, ref transitions) in &[
            (10u32, vec![5]),
            (2000, vec![10]),
            (2000, vec![3, 51]),
            (4, vec![3]),
            (100, vec![50]),
            (100, vec![1]),
            (100, vec![99]),
        ] {
            let input_pels: Vec<_> = super::pels(transitions, width).collect();
            let writer = crate::VecWriter::new();
            let mut encoder = crate::encoder::Encoder::new(writer);
            let _ = encoder.encode_line(input_pels.iter().copied(), width);
            let encoded = encoder.finish().unwrap().finish();
            let mut decoded = Vec::new();
            let _ = decode_g4(encoded.into_iter(), width, Some(1), |line| {
                decoded.push(line.to_vec());
            });
            let decoded_line = decoded.first().expect("decoded one line");
            let output_pels: Vec<_> = super::pels(decoded_line, width).collect();
            assert_eq!(
                input_pels, output_pels,
                "pels must roundtrip for width={width} transitions={transitions:?}, \
                 got decoded transitions {decoded_line:?}"
            );
            // Canonical form: decoder must not append the width sentinel.
            assert!(
                decoded_line.iter().all(|&t| t < width),
                "decoder produced non-canonical transition list {:?} \
                 (contains width={}); transitions should all be < width",
                decoded_line,
                width
            );
        }
    }

    #[test]
    fn g4_vertical_width_across_i32_boundary_and_u32_max() {
        use crate::{BitWriter, VecWriter};

        // Cross the i32::MAX / 0x8000_0000 boundary in both directions:
        // row 0 computes 0x8000_0000 + (-1) = 0x7fff_ffff (used to wrap to
        // i32::MIN and panic on i32::MIN - 1), and row 1 computes
        // 0x7fff_ffff + 1 = 0x8000_0000 (used to panic on i32::MAX + 1).
        let width: u32 = 0x8000_0000;
        let mut w = VecWriter::new();
        w.write(mode::encode(Mode::Vertical(-1)).unwrap()).unwrap();
        w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
        w.write(mode::encode(Mode::Vertical(1)).unwrap()).unwrap();
        w.write(EDFB_HALF).unwrap();
        w.write(EDFB_HALF).unwrap();

        let mut lines = Vec::new();
        let ok = decode_g4(w.finish().into_iter(), width, Some(2), |line| {
            lines.push(line.to_vec());
        });
        assert_eq!(ok, Some(()));
        assert_eq!(lines, vec![vec![0x7fff_ffff], vec![]]);

        // Exercise u32::MAX as well, including an out-of-range +1 step at u32::MAX.
        let mut w = VecWriter::new();
        w.write(mode::encode(Mode::Vertical(-3)).unwrap()).unwrap();
        w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
        w.write(mode::encode(Mode::Vertical(3)).unwrap()).unwrap();
        w.write(mode::encode(Mode::Vertical(1)).unwrap()).unwrap();
        w.write(EDFB_HALF).unwrap();
        w.write(EDFB_HALF).unwrap();

        let mut lines = Vec::new();
        let ok = decode_g4(w.finish().into_iter(), u32::MAX, Some(3), |line| {
            lines.push(line.to_vec());
        });
        assert_eq!(ok, Some(()));
        assert_eq!(lines, vec![vec![u32::MAX - 3], vec![], vec![]]);
    }

    #[test]
    fn g4_vertical_preserves_transitions_above_i32_max_width() {
        use crate::{BitWriter, VecWriter};

        // Previously `self.width as i32` was negative for widths >= 0x8000_0000,
        // causing `a1_i32 > self.width as i32` to break on small coordinates.
        let width: u32 = 0x8000_0010;
        let mut w = VecWriter::new();
        w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
        w.write(white::encode(4).unwrap()).unwrap();
        w.write(black::encode(6).unwrap()).unwrap();
        w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
        w.write(mode::encode(Mode::Vertical(1)).unwrap()).unwrap();
        w.write(mode::encode(Mode::Vertical(-1)).unwrap()).unwrap();
        w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
        w.write(EDFB_HALF).unwrap();
        w.write(EDFB_HALF).unwrap();

        let mut lines = Vec::new();
        let ok = decode_g4(w.finish().into_iter(), width, Some(2), |line| {
            lines.push(line.to_vec());
        });
        assert_eq!(ok, Some(()));
        assert_eq!(lines, vec![vec![4, 10], vec![5, 9]]);
    }

    #[test]
    fn g4_vertical_rejects_non_monotonic_transition() {
        use crate::{BitWriter, VecWriter};

        let width: u32 = 32;
        let mut w = VecWriter::new();
        // Row 0: reference transitions [2, 5, 11, 20]
        w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
        w.write(white::encode(2).unwrap()).unwrap();
        w.write(black::encode(3).unwrap()).unwrap();
        w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
        w.write(white::encode(6).unwrap()).unwrap();
        w.write(black::encode(9).unwrap()).unwrap();
        w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
        // Row 1: Horizontal to a0 = 10 ([4, 10]), then VL(3) against b1 = 11 -> a1 = 8 < a0
        w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
        w.write(white::encode(4).unwrap()).unwrap();
        w.write(black::encode(6).unwrap()).unwrap();
        w.write(mode::encode(Mode::Vertical(-3)).unwrap()).unwrap();
        w.write(EDFB_HALF).unwrap();
        w.write(EDFB_HALF).unwrap();

        let mut lines = Vec::new();
        let ok = decode_g4(w.finish().into_iter(), width, Some(2), |line| {
            lines.push(line.to_vec());
        });
        assert_eq!(ok, Some(()));
        assert_eq!(lines, vec![vec![2, 5, 11, 20], vec![4, 10]]);
    }

    #[test]
    fn g4_advance_clears_partial_transitions_after_error() {
        use crate::{BitWriter, Bits, VecWriter};

        let mut w = VecWriter::new();
        w.write(mode::encode(Mode::Horizontal).unwrap()).unwrap();
        w.write(white::encode(3).unwrap()).unwrap();
        w.write(black::encode(4).unwrap()).unwrap();
        w.write(mode::encode(Mode::Extension).unwrap()).unwrap();
        w.write(Bits { data: 0, len: 3 }).unwrap();
        w.write(mode::encode(Mode::Vertical(0)).unwrap()).unwrap();
        w.write(EDFB_HALF).unwrap();
        w.write(EDFB_HALF).unwrap();

        let bytes = w.finish();
        let mut dec =
            Group4Decoder::new(bytes.into_iter().map(Ok::<u8, Infallible>), 32).unwrap();
        assert!(matches!(dec.advance(), Err(DecodeError::Unsupported)));
        assert_eq!(dec.advance().unwrap(), DecodeStatus::Incomplete);
        assert!(dec.transition().is_empty());
        assert_eq!(dec.advance().unwrap(), DecodeStatus::End);
    }
}
