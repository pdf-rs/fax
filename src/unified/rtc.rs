//! EOFB and Group 3 RTC marker detection helpers.

use super::reader::UnifiedReader;
use super::{Error, StopCheck};

pub(super) const EOFB: u32 = 0x001001; // Two 12-bit EOL markers.
pub(super) const RTC2D_PAIR_1: u32 = 0x0000_6003; // Two 13-bit (EOL + tag=1) markers.
pub(super) const RTC2D_PAIR_0: u32 = 0x0000_4002; // Two 13-bit (EOL + tag=0) markers.

pub(super) enum PrepareOutcome {
    Ready,
    EndOfBlock,
    EmptyDamagedRows(u8),
}

/// True when an unaligned Group 3 RTC immediately follows the previous row
/// without intervening byte-alignment padding (`end_of_line = false`,
/// `rows_are_byte_aligned = true`).
pub(super) fn is_direct_g3_rtc<E, R: Iterator<Item = Result<u8, E>>>(
    reader: &mut UnifiedReader<R>,
    is_2d: bool,
    stop: &impl StopCheck,
) -> Result<bool, Error<E>> {
    if reader.bits_to_byte_boundary() == 0 {
        return Ok(false);
    }
    if is_2d {
        Ok(matches!(reader.peek(13), Some(0x0003) | Some(0x0002))
            && matches!(
                reader.peek_u32(26, stop)?,
                Some(RTC2D_PAIR_1) | Some(RTC2D_PAIR_0)
            ))
    } else {
        Ok(reader.peek(12) == Some(1) && reader.peek_u32(24, stop)? == Some(EOFB))
    }
}

/// Probe for and consume the remaining 5 EOLs of an RTC right after an EOL
/// has already been consumed.
///
/// - For Group 3 2D (`is_2d = true`), accepts both standard `(EOL + 1) x 6`
///   and libtiff's `(EOL + 0) x 6` (requiring a consistent tag across all 6).
/// - When `allow_eof` is `true`, a truncated RTC ending in clean EOF returns
///   `PrepareOutcome::EndOfBlock`.
/// - When `can_recover` is `true`, `1..=4` extra EOLs followed by row data
///   return `PrepareOutcome::EmptyDamagedRows` instead of failing.
pub(super) fn probe_and_consume_rtc<E, R: Iterator<Item = Result<u8, E>>>(
    reader: &mut UnifiedReader<R>,
    is_2d: bool,
    allow_eof: bool,
    can_recover: bool,
    stop: &impl StopCheck,
) -> Result<PrepareOutcome, Error<E>> {
    if is_2d {
        // Neither a 1D row (tag=1, max 7 leading zeros) nor a 2D row (tag=0,
        // max 6 leading zeros) can follow a tag bit with 9 zeros.
        let Some(first_tag) = reader
            .peek(10)
            .filter(|&v| (v & 0x1FF) == 0)
            .map(|v| v >> 9)
        else {
            return Ok(PrepareOutcome::Ready);
        };
        reader.consume_checked(1, stop)?;

        for pair in 1..=5 {
            if pair == 5 {
                reader.skip_to_eol_no_fill(stop)?;
                if reader.valid_bits() == 0 {
                    reader.fill_to(1, stop)?;
                }
                return match reader.peek(1) {
                    Some(t) if t == first_tag => {
                        reader.consume_no_fill(1);
                        Ok(PrepareOutcome::EndOfBlock)
                    }
                    Some(_) => Err(Error::Invalid),
                    None if allow_eof && reader.at_clean_eof(stop)? => {
                        Ok(PrepareOutcome::EndOfBlock)
                    }
                    None => Err(reader.missing_bits_error()),
                };
            }
            if pair == 4 {
                reader.skip_to_eol_no_fill(stop)?;
                reader.fill_to(10, stop)?;
            } else {
                reader.skip_to_eol(stop)?;
            }
            if allow_eof && reader.at_clean_eof(stop)? {
                return Ok(PrepareOutcome::EndOfBlock);
            }
            let next_is_same_rtc = reader
                .peek(10)
                .is_some_and(|v| (v & 0x1FF) == 0 && (v >> 9) == first_tag);
            if next_is_same_rtc {
                if pair == 4 {
                    reader.consume_no_fill(1);
                } else {
                    reader.consume_checked(1, stop)?;
                }
            } else if allow_eof
                && reader.peek(1) == Some(first_tag)
                && reader.at_clean_eof_after_one_bit()?
            {
                reader.consume_no_fill(1);
                return Ok(PrepareOutcome::EndOfBlock);
            } else if can_recover {
                return Ok(PrepareOutcome::EmptyDamagedRows(pair as u8));
            } else {
                return Err(Error::Invalid);
            }
        }
        return Ok(PrepareOutcome::EndOfBlock);
    }

    if !reader.is_eol_ahead() {
        return Ok(PrepareOutcome::Ready);
    }

    for extra in 1..=5 {
        if extra == 5 {
            reader.skip_to_eol_no_fill(stop)?;
            return Ok(PrepareOutcome::EndOfBlock);
        }
        if extra == 4 {
            reader.skip_to_eol_no_fill(stop)?;
            reader.fill_to(9, stop)?;
        } else {
            reader.skip_to_eol(stop)?;
        }
        if allow_eof && reader.at_clean_eof(stop)? {
            return Ok(PrepareOutcome::EndOfBlock);
        }
        if !reader.is_eol_ahead() {
            if can_recover {
                return Ok(PrepareOutcome::EmptyDamagedRows(extra as u8));
            }
            return Err(Error::Invalid);
        }
    }
    Ok(PrepareOutcome::EndOfBlock)
}
