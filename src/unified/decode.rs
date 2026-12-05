//! Fast register-cached 1D and 2D CCITT scanline decoders for `fax::unified`.

use alloc::vec::Vec;

use super::reader::{ByteSource, UnifiedReader};
use super::tables::{
    BLACK_EXT, BLACK_MAIN, EOL, EXTENSION, MODE_EXTENSION, MODE_HORIZONTAL, MODE_LUT, MODE_PASS,
    SUBTABLE, WHITE_EXT, WHITE_MAIN,
};
use super::{Error, StopCheck};

#[inline(always)]
fn shl_clamped(buf: u64, n: u8) -> u64 {
    if n < 64 {
        buf << n
    } else {
        0
    }
}

#[inline(always)]
fn update_tz<const TRACK_TZ: bool>(tz: &mut u64, prev_buf: u64, bits: u8) {
    if TRACK_TZ && bits > 0 {
        let val = if bits >= 64 {
            prev_buf
        } else {
            prev_buf >> (64 - bits)
        };
        if val == 0 {
            *tz = tz.saturating_add(u64::from(bits));
        } else {
            *tz = u64::from(val.trailing_zeros());
        }
    }
}

/// Find the index of reference transition `b1` (first edge strictly right of
/// `a0` with opposite color to current coding color, or index 0 at `start_of_row`).
///
/// Probes linearly for small advances (the 99.9% common case) and falls back
/// to binary search (`partition_point`) on large jumps so a wide Horizontal
/// run over a dense reference row cannot stall `O(width)` without checking
/// `StopCheck`.
#[inline(always)]
fn find_b1_idx(
    reference: &[u32],
    ref_idx: &mut usize,
    a0: u32,
    color_is_black: bool,
    start_of_row: bool,
) -> usize {
    if start_of_row {
        return 0;
    }
    let ref_len = reference.len();
    let mut idx = *ref_idx;
    if idx < ref_len && reference[idx] <= a0 {
        idx = find_b1_advance(reference, idx, a0);
        *ref_idx = idx;
    }
    let want_parity = usize::from(color_is_black);
    idx + ((idx ^ want_parity) & 1)
}

#[inline]
fn find_b1_advance(reference: &[u32], mut idx: usize, a0: u32) -> usize {
    let ref_len = reference.len();
    let probe_end = idx.saturating_add(16).min(ref_len);
    idx += 1;
    while idx < probe_end && reference[idx] <= a0 {
        idx += 1;
    }
    if idx < ref_len && reference[idx] <= a0 {
        idx += reference[idx..].partition_point(|&x| x <= a0);
    }
    idx
}

type RunResult<E> = Result<(u32, u64, u8), (Error<E>, u64, u8)>;

/// Decode one complete CCITT run-length (zero or more make-up codes followed by
/// one terminating code), keeping `(buf, valid)` strictly in CPU registers.
///
/// Rejects an overwide make-up chain as soon as the accumulated make-up total
/// exceeds `max_run` (remaining pixels in the scanline).
#[inline(always)]
fn decode_run<const BLACK: bool, const ALLOW_1D_EXT: bool, const TRACK_TZ: bool, R>(
    reader: &mut UnifiedReader<R>,
    mut buf: u64,
    mut valid: u8,
    tz: &mut u64,
    max_run: u32,
    stop: &StopCheck,
) -> RunResult<R::Error>
where
    R: ByteSource,
{
    let main_tbl: &[u16; 512] = if BLACK { &BLACK_MAIN } else { &WHITE_MAIN };
    let mut sum: u32 = 0;

    loop {
        if valid < 13 {
            match reader.refill_hot_regs(buf, valid, stop) {
                Ok((b, v)) => {
                    buf = b;
                    valid = v;
                }
                Err(e) => return Err((e, reader.buf, reader.valid)),
            }
        }

        let mut entry = main_tbl[(buf >> 55) as usize];
        let mut len = (entry >> 12) as u8;
        if len == 0 {
            if entry == SUBTABLE {
                entry = if BLACK {
                    BLACK_EXT[((buf >> 51) & 0x1FF) as usize]
                } else {
                    WHITE_EXT[((buf >> 52) & 0x1F) as usize]
                };
                len = (entry >> 12) as u8;
            }
            if len == 0 {
                let err = match entry {
                    EOL if valid < 12 => reader.missing_bits_error(),
                    EOL => Error::Invalid,
                    EXTENSION if valid < 12 => reader.missing_bits_error(),
                    EXTENSION if ALLOW_1D_EXT => Error::Unsupported,
                    EXTENSION => Error::Invalid,
                    _ if valid < if BLACK { 13 } else { 12 } => reader.missing_bits_error(),
                    _ => Error::Invalid,
                };
                return Err((err, buf, valid));
            }
        }

        if valid < len {
            return Err((reader.missing_bits_error(), buf, valid));
        }
        let prev_buf = buf;
        buf <<= len;
        valid -= len;
        update_tz::<TRACK_TZ>(tz, prev_buf, len);

        let run = u32::from(entry & 0x0FFF);
        sum = match sum.checked_add(run) {
            Some(s) => s,
            None => return Err((Error::Invalid, buf, valid)),
        };
        if run < 64 {
            return Ok((sum, buf, valid));
        }
        if sum > max_run {
            return Err((Error::Invalid, buf, valid));
        }
    }
}

/// Decode a single 1D (Modified Huffman) scanline into canonical `u32` transitions.
pub(super) fn decode_1d_line<R: ByteSource>(
    reader: &mut UnifiedReader<R>,
    current: &mut Vec<u32>,
    width: u32,
    stop: &StopCheck,
) -> Result<(), Error<R::Error>> {
    if reader.track_trailing_zeros {
        decode_1d_line_inner::<true, R>(reader, current, width, stop)
    } else {
        decode_1d_line_inner::<false, R>(reader, current, width, stop)
    }
}

fn decode_1d_line_inner<const TRACK_TZ: bool, R: ByteSource>(
    reader: &mut UnifiedReader<R>,
    current: &mut Vec<u32>,
    width: u32,
    stop: &StopCheck,
) -> Result<(), Error<R::Error>> {
    let mut buf = reader.buf;
    let mut valid = reader.valid;
    let mut tz = reader.trailing_zeros;

    macro_rules! finish {
        ($res:expr) => {{
            reader.buf = buf;
            reader.valid = valid;
            if TRACK_TZ {
                reader.trailing_zeros = tz;
            }
            return $res;
        }};
    }

    // First run is always White (a leading 0-length white run is permitted).
    let mut a0 =
        match decode_run::<false, true, TRACK_TZ, R>(reader, buf, valid, &mut tz, width, stop) {
            Ok((run, b, v)) => {
                buf = b;
                valid = v;
                run
            }
            Err((e, b, v)) => {
                buf = b;
                valid = v;
                finish!(Err(e));
            }
        };

    if a0 >= width {
        finish!(if a0 == width {
            Ok(())
        } else {
            Err(Error::Invalid)
        });
    }

    let mut stage = [0u32; 32];
    stage[0] = a0;
    let mut stage_len = 1usize;

    macro_rules! step_run {
        ($black:expr) => {{
            let run = match decode_run::<$black, true, TRACK_TZ, R>(
                reader,
                buf,
                valid,
                &mut tz,
                width - a0,
                stop,
            ) {
                Ok((r, b, v)) => {
                    buf = b;
                    valid = v;
                    r
                }
                Err((e, b, v)) => {
                    buf = b;
                    valid = v;
                    finish!(Err(e));
                }
            };
            if run == 0 {
                finish!(Err(Error::Invalid));
            }
            a0 = match a0.checked_add(run) {
                Some(next) => next,
                None => finish!(Err(Error::Invalid)),
            };
            if a0 >= width {
                finish!(if a0 == width {
                    current.extend_from_slice(&stage[..stage_len]);
                    Ok(())
                } else {
                    Err(Error::Invalid)
                });
            }
            stage[stage_len] = a0;
            stage_len += 1;
        }};
    }

    // Alternating Black, White pairs without branching on color.
    loop {
        step_run!(true);
        step_run!(false);
        if stage_len >= 30 {
            current.extend_from_slice(&stage[..stage_len]);
            stage_len = 0;
        }
    }
}

/// Decode a single 2D (T.6 / T.4 MR) scanline into internal run-based transitions.
///
/// Sets `*has_zero_run = true` if the row contains a tolerated zero-length run
/// pair (`[x, x]`) emitted by legacy encoders (such as AccuSoft ImageGear /
/// `libtiff`'s `testfax4.tiff`), so the caller can expose strictly canonical
/// public transitions while retaining the raw transitions for next-row
/// `libtiff` run-based reference-line parity.
pub(super) fn decode_2d_line<R: ByteSource>(
    reader: &mut UnifiedReader<R>,
    reference: &[u32],
    ref_has_zero_run: bool,
    current: &mut Vec<u32>,
    has_zero_run: &mut bool,
    width: u32,
    stop: &StopCheck,
) -> Result<(), Error<R::Error>> {
    *has_zero_run = false;
    if reader.track_trailing_zeros {
        decode_2d_line_inner::<true, R>(
            reader,
            reference,
            ref_has_zero_run,
            current,
            has_zero_run,
            width,
            stop,
        )
    } else {
        decode_2d_line_inner::<false, R>(
            reader,
            reference,
            ref_has_zero_run,
            current,
            has_zero_run,
            width,
            stop,
        )
    }
}

fn decode_2d_line_inner<const TRACK_TZ: bool, R: ByteSource>(
    reader: &mut UnifiedReader<R>,
    reference: &[u32],
    ref_has_zero_run: bool,
    current: &mut Vec<u32>,
    has_zero_run: &mut bool,
    width: u32,
    stop: &StopCheck,
) -> Result<(), Error<R::Error>> {
    let mut buf = reader.buf;
    let mut valid = reader.valid;
    let mut tz = reader.trailing_zeros;

    macro_rules! finish {
        ($res:expr) => {{
            reader.buf = buf;
            reader.valid = valid;
            if TRACK_TZ {
                reader.trailing_zeros = tz;
            }
            return $res;
        }};
    }

    macro_rules! consume_bits {
        ($n:expr) => {{
            let n = $n;
            update_tz::<TRACK_TZ>(&mut tz, buf, n);
            buf <<= n;
            valid -= n;
        }};
    }

    macro_rules! decode_h_run {
        ($black:expr, $max_run:expr) => {
            match decode_run::<$black, false, TRACK_TZ, R>(
                reader, buf, valid, &mut tz, $max_run, stop,
            ) {
                Ok((r, b, v)) => {
                    buf = b;
                    valid = v;
                    r
                }
                Err((e, b, v)) => {
                    buf = b;
                    valid = v;
                    finish!(Err(e));
                }
            }
        };
    }

    let ref_len = reference.len();
    let mut ref_idx: usize = 0;
    let mut a0: u32 = 0;
    let mut color_is_black = false;
    let mut start_of_row = true;

    loop {
        if valid < 7 {
            match reader.refill_hot_regs(buf, valid, stop) {
                Ok((b, v)) => {
                    buf = b;
                    valid = v;
                }
                Err(e) => {
                    buf = reader.buf;
                    valid = reader.valid;
                    finish!(Err(e));
                }
            }
            if valid == 0 {
                finish!(Err(reader.missing_bits_error()));
            }
        }

        // Fast path: V(0) (MSB = 1), including batched consecutive V(0) runs.
        if (buf as i64) < 0 {
            let b1_idx = find_b1_idx(reference, &mut ref_idx, a0, color_is_black, start_of_row);
            // If the reference line contains an internal zero-length `[x, x]`
            // pair, step one V(0) at a time so `find_b1_idx` skips duplicate
            // coordinates identically to `libtiff`'s run-based reference scan.
            let ones = if ref_has_zero_run {
                1
            } else {
                (!buf).leading_zeros().min(u32::from(valid)) as usize
            };
            start_of_row = false;
            let rem = ref_len.saturating_sub(b1_idx);

            if ones > rem {
                if rem > 0 {
                    current.extend_from_slice(&reference[b1_idx..ref_len]);
                }
                let consumed = (rem + 1) as u8;
                buf = shl_clamped(buf, consumed);
                valid -= consumed;
                if TRACK_TZ {
                    tz = 0;
                }
                finish!(Ok(()));
            }

            let end_idx = b1_idx + ones;
            if ones == 1 {
                let pos = reference[b1_idx];
                current.push(pos);
                a0 = pos;
                color_is_black = !color_is_black;
                buf <<= 1;
                valid -= 1;
            } else {
                current.extend_from_slice(&reference[b1_idx..end_idx]);
                a0 = reference[end_idx - 1];
                color_is_black ^= (ones & 1) != 0;
                let consumed = ones as u8;
                buf = shl_clamped(buf, consumed);
                valid -= consumed;
            }
            ref_idx = end_idx;
            if TRACK_TZ {
                tz = 0;
            }
            continue;
        }

        // Non-V(0) mode: single 64-byte L1 table lookup.
        let entry = MODE_LUT[(buf >> 57) as usize];
        let len = entry >> 4;
        let tag = entry & 0x0F;
        if valid < len {
            finish!(Err(reader.missing_bits_error()));
        }

        if tag <= 6 {
            consume_bits!(len);
            let delta = i32::from(tag) - 3;
            let b1_idx = find_b1_idx(reference, &mut ref_idx, a0, color_is_black, start_of_row);
            let b1 = if b1_idx < ref_len {
                reference[b1_idx]
            } else {
                width
            };
            let a1 = match b1.checked_add_signed(delta) {
                Some(a1) if (start_of_row || a1 > a0) && a1 <= width => a1,
                Some(a1) if a1 == a0 && a1 < width => {
                    if current.last() == Some(&a1) {
                        // Zero-length vertical color flip (e.g., AccuSoft ImageGear
                        // `V(-1)` at `a0 = width - 1`, `b1 = width`): allow at most
                        // one duplicate `[x, x]` pair per coordinate so row length
                        // stays strictly bounded by `2 * width`.
                        if current.len() >= 2 && current[current.len() - 2] == a1 {
                            finish!(Err(Error::Invalid));
                        }
                        *has_zero_run = true;
                    }
                    // Otherwise `a0` was positioned by Pass without emitting a
                    // transition at `a0` (`current` is empty or `current.last() < a1`),
                    // so `a1` is an ordinary monotonic visible transition (matching
                    // `libtiff` and Go `x/image/ccitt`).
                    a1
                }
                _ => finish!(Err(Error::Invalid)),
            };
            start_of_row = false;
            if a1 == width {
                finish!(Ok(()));
            }
            current.push(a1);
            a0 = a1;
            color_is_black = !color_is_black;
            if delta > 0 {
                ref_idx = (b1_idx + 1).min(ref_len);
            } else {
                ref_idx = b1_idx.min(ref_len);
                while ref_idx > 0 && reference[ref_idx - 1] > a1 {
                    ref_idx -= 1;
                }
            }
        } else if tag == MODE_HORIZONTAL {
            consume_bits!(3);
            let max1 = width - a0;
            let a0a1 = if !color_is_black {
                decode_h_run!(false, max1)
            } else {
                decode_h_run!(true, max1)
            };
            let a1 = match a0.checked_add(a0a1) {
                Some(v) if v <= width => v,
                _ => finish!(Err(Error::Invalid)),
            };
            let max2 = width - a1;
            let a1a2 = if !color_is_black {
                decode_h_run!(true, max2)
            } else {
                decode_h_run!(false, max2)
            };
            let a2 = match a1.checked_add(a1a2) {
                Some(v) => v,
                None => finish!(Err(Error::Invalid)),
            };
            // Accept at most one zero-length run pair per coordinate:
            // - Leading `H(white=0, black=0)` at `start_of_row` (`[0, 0]`)
            // - `H(0, n)` with `n > 0` right after a transition at `a0`
            //   (e.g., `V(0) -> 0` followed by `H(0, n)`, storing `[0, 0, n]`).
            // Public transitions collapse duplicate `[x, x]` pairs to stay
            // strictly canonical, while the internal reference line retains
            // them for next-row `libtiff` run-based reference-line parity.
            let leading_zero_pair = start_of_row && a0a1 == 0 && a1a2 == 0;
            let zero_a1_flip = !start_of_row
                && a0a1 == 0
                && a1a2 > 0
                && current.last() == Some(&a1)
                && (current.len() < 2 || current[current.len() - 2] != a1);
            let non_monotonic_a1 = current.last().is_some_and(|&prev| a1 <= prev) && !zero_a1_flip;
            if non_monotonic_a1 || a2 > width || (a2 < width && a1a2 == 0 && !leading_zero_pair) {
                finish!(Err(Error::Invalid));
            }
            if leading_zero_pair || zero_a1_flip {
                *has_zero_run = true;
            }
            if a1 < width {
                current.push(a1);
            }
            if a2 >= width {
                finish!(Ok(()));
            }
            current.push(a2);
            a0 = a2;
            start_of_row = false;
        } else if tag == MODE_PASS {
            consume_bits!(4);
            let b1_idx = find_b1_idx(reference, &mut ref_idx, a0, color_is_black, start_of_row);
            start_of_row = false;
            if b1_idx + 1 >= ref_len {
                finish!(Err(Error::Invalid));
            }
            a0 = reference[b1_idx + 1];
            ref_idx = b1_idx + 2;
            if a0 >= width {
                finish!(Ok(()));
            }
        } else if tag == MODE_EXTENSION {
            consume_bits!(7);
            if valid < 3 {
                match reader.refill_hot_regs(buf, valid, stop) {
                    Ok((b, v)) => {
                        buf = b;
                        valid = v;
                    }
                    Err(e) => {
                        buf = reader.buf;
                        valid = reader.valid;
                        finish!(Err(e));
                    }
                }
                if valid < 3 {
                    finish!(Err(reader.missing_bits_error()));
                }
            }
            consume_bits!(3);
            finish!(Err(Error::Unsupported));
        } else {
            // MODE_EOF (`0000000`, 7 zeros): leave EOL bits unconsumed for resync.
            finish!(Err(Error::Invalid));
        }
    }
}
