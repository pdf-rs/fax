#![no_main]
use fax::decoder::decode_g4;
use fax::maps::{black, mode, white, Mode, EOL};
use fax::unified::{DecodeOptions, Decoder as FaxDecoder, Limits, Termination};
use fax::{BitReader, Bits, ByteReader, Color};
use hayro_ccitt::{
    DecodeSettings, Decoder as HayroDecoder, DecoderContext, EncodingMode as HayroMode,
};
use libfuzzer_sys::fuzz_target;
use std::convert::Infallible;

/// Check (on the rare raw-mode mismatch slow path only) whether `stream`
/// decoded as Group 4 produces a duplicate `[x, x]` zero-length transition
/// pair before `row_limit`. On those streams, `fax::unified` deliberately
/// follows `libtiff` run-based reference-line parity while `hayro-ccitt` uses
/// pixel-canonical reference lines.
fn stream_has_2d_zero_run(
    stream: &[u8],
    width: u32,
    row_limit: usize,
    is_g3_2d: bool,
    byte_aligned: bool,
) -> bool {
    let mut r = ByteReader::new(stream.iter().copied().map(Ok::<u8, Infallible>)).unwrap();
    let mut reference: Vec<u32> = Vec::new();
    let mut current: Vec<u32> = Vec::new();

    for y in 0..row_limit {
        if y > 0 && byte_aligned {
            let rem = r.bits_to_byte_boundary();
            if rem > 0 && r.consume(rem).is_err() {
                return false;
            }
        }
        while r.peek(9) == Some(0) {
            let mut zeros = 0u32;
            loop {
                match r.peek(1) {
                    Some(0) => {
                        let _ = r.consume(1);
                        zeros += 1;
                    }
                    Some(1) => {
                        let _ = r.consume(1);
                        if zeros < 11 {
                            return false;
                        }
                        break;
                    }
                    _ => return false,
                }
            }
        }
        current.clear();
        if is_g3_2d {
            let Some(tag) = r.peek(1) else {
                return false;
            };
            if r.consume(1).is_err() {
                return false;
            }
            if tag == 1 {
                let mut a0 = 0u32;
                let mut cb = false;
                while a0 < width {
                    let mut sum = 0u32;
                    loop {
                        let Some(v) = (if cb {
                            black::decode(&mut r)
                        } else {
                            white::decode(&mut r)
                        }) else {
                            return false;
                        };
                        let Some(next) = sum.checked_add(u32::from(v)) else {
                            return false;
                        };
                        sum = next;
                        if v < 64 {
                            break;
                        }
                    }
                    a0 = a0.saturating_add(sum);
                    if a0 < width {
                        current.push(a0);
                    }
                    cb = !cb;
                }
                std::mem::swap(&mut reference, &mut current);
                continue;
            }
        }
        let mut a0 = 0u32;
        let mut color_black = false;
        let mut sor = true;
        let mut ref_idx = 0usize;
        while a0 < width {
            let Some(m) = mode::decode(&mut r) else {
                return false;
            };
            let find_b1 = |ref_idx: &mut usize, a0: u32, cb: bool, sor: bool| -> usize {
                if sor {
                    return 0;
                }
                while *ref_idx < reference.len() && reference[*ref_idx] <= a0 {
                    *ref_idx += 1;
                }
                let want = usize::from(cb);
                *ref_idx + ((*ref_idx ^ want) & 1)
            };
            match m {
                Mode::Pass => {
                    let b1_idx = find_b1(&mut ref_idx, a0, color_black, sor);
                    sor = false;
                    let Some(&b2) = reference.get(b1_idx + 1) else {
                        return false;
                    };
                    a0 = b2;
                    ref_idx = b1_idx + 2;
                }
                Mode::Vertical(d) => {
                    let b1_idx = find_b1(&mut ref_idx, a0, color_black, sor);
                    let b1 = reference.get(b1_idx).copied().unwrap_or(width);
                    let Some(a1) = b1.checked_add_signed(i32::from(d)) else {
                        return false;
                    };
                    if a1 == a0 && !sor && current.last() == Some(&a1) {
                        return true;
                    }
                    sor = false;
                    if a1 < width {
                        current.push(a1);
                    }
                    a0 = a1;
                    color_black = !color_black;
                    if d > 0 {
                        ref_idx = (b1_idx + 1).min(reference.len());
                    } else {
                        ref_idx = b1_idx.min(reference.len());
                        while ref_idx > 0 && reference[ref_idx - 1] > a1 {
                            ref_idx -= 1;
                        }
                    }
                }
                Mode::Horizontal => {
                    let mut read_run = |cb: bool| -> Option<u32> {
                        let mut sum = 0u32;
                        loop {
                            let v = if cb {
                                black::decode(&mut r)?
                            } else {
                                white::decode(&mut r)?
                            };
                            sum = sum.checked_add(u32::from(v))?;
                            if v < 64 {
                                return Some(sum);
                            }
                        }
                    };
                    let Some(r1) = read_run(color_black) else {
                        return false;
                    };
                    let Some(r2) = read_run(!color_black) else {
                        return false;
                    };
                    if (sor && r1 == 0 && r2 == 0)
                        || (!sor && r1 == 0 && current.last() == Some(&a0))
                    {
                        return true;
                    }
                    let a1 = a0 + r1;
                    let a2 = a1 + r2;
                    if a1 < width {
                        current.push(a1);
                    }
                    if a2 < width {
                        current.push(a2);
                    }
                    a0 = a2;
                    sor = false;
                }
                _ => return false,
            }
        }
        std::mem::swap(&mut reference, &mut current);
    }
    false
}

/// True if `stream` starts with fill bits plus an EOL (`>= 11` zeros then `1`).
///
/// With `end_of_line = false`, `fax::unified` consumes such an EOL at the first
/// row (ISO 32000-1 allows it) and keeps the stream's byte-alignment grid,
/// while `hayro-ccitt` treats the leading EOL as evidence of EOL framing
/// (`has_eols`) and then reads EOLs after every row instead of aligning.
/// The two read different bits from row 0 on, so no parity holds on such a
/// stream and the differential oracle is skipped for it (same exclusion as
/// `fuzz_structured_tokens`).
fn starts_with_fill_eol(stream: &[u8]) -> bool {
    let mut zeros = 0usize;
    for &byte in stream {
        for shift in (0..8).rev() {
            if (byte >> shift) & 1 == 1 {
                return zeros >= 11;
            }
            zeros += 1;
        }
    }
    false
}

struct HayroCollector {
    rows: Vec<Vec<u32>>,
    max_rows: usize,
    overflowed: bool,
}

impl HayroCollector {
    fn new(max_rows: usize) -> Self {
        Self {
            rows: Vec::new(),
            max_rows,
            overflowed: false,
        }
    }
}

impl HayroDecoder for HayroCollector {
    fn push_row(&mut self, changes: &[u32]) {
        if self.rows.len() >= self.max_rows {
            self.overflowed = true;
            return;
        }
        self.rows.push(changes.to_vec());
    }
}

fn push_bits(out: &mut Vec<bool>, bits: Bits) {
    for shift in (0..bits.len).rev() {
        out.push(((bits.data >> shift) & 1) != 0);
    }
}

fn push_1d_run(out: &mut Vec<bool>, color: Color, mut len: u32) {
    let table = match color {
        Color::White => &white::ENTRIES,
        Color::Black => &black::ENTRIES,
    };
    let find = |n: u16| {
        table
            .iter()
            .find(|&&(val, _)| val == n)
            .map(|&(_, bits)| bits)
            .unwrap()
    };
    while len >= 2560 {
        push_bits(out, find(2560));
        len -= 2560;
    }
    if len >= 64 {
        let makeup = ((len / 64) * 64) as u16;
        push_bits(out, find(makeup));
        len %= 64;
    }
    push_bits(out, find(len as u16));
}

fn encode_1d_row(out: &mut Vec<bool>, transitions: &[u32], width: u32) {
    let mut pos = 0u32;
    let mut color = Color::White;
    for &t in transitions {
        push_1d_run(out, color, t - pos);
        pos = t;
        color = !color;
    }
    if pos < width {
        push_1d_run(out, color, width - pos);
    }
}

fn encode_2d_row(out: &mut Vec<bool>, cur: &[u32], prev: &[u32], width: u32) {
    let mut a0_start = true;
    let mut a0 = 0u32;
    let mut color = Color::White;
    let mut cur_idx = 0usize;
    let mut prev_idx = 0usize;

    let v_code = |d: i32| -> Bits {
        match d {
            0 => Bits { data: 0b1, len: 1 },
            1 => Bits {
                data: 0b011,
                len: 3,
            },
            -1 => Bits {
                data: 0b010,
                len: 3,
            },
            2 => Bits {
                data: 0b000011,
                len: 6,
            },
            -2 => Bits {
                data: 0b000010,
                len: 6,
            },
            3 => Bits {
                data: 0b0000011,
                len: 7,
            },
            -3 => Bits {
                data: 0b0000010,
                len: 7,
            },
            _ => unreachable!(),
        }
    };

    while a0 < width {
        while cur_idx < cur.len() && (cur[cur_idx] < a0 || (!a0_start && cur[cur_idx] == a0)) {
            cur_idx += 1;
        }
        let a1 = cur.get(cur_idx).copied().unwrap_or(width);

        while prev_idx < prev.len() {
            let p = prev[prev_idx];
            let p_color = if (prev_idx & 1) == 0 {
                Color::Black
            } else {
                Color::White
            };
            let strictly_right = if a0_start { true } else { p > a0 };
            if strictly_right && p_color != color {
                break;
            }
            prev_idx += 1;
        }
        let b1 = prev.get(prev_idx).copied().unwrap_or(width);
        let b2 = prev.get(prev_idx + 1).copied().unwrap_or(width);

        if b2 < a1 {
            push_bits(
                out,
                Bits {
                    data: 0b0001,
                    len: 4,
                },
            );
            a0 = b2;
            a0_start = false;
            prev_idx += 2;
        } else {
            let delta = a1 as i32 - b1 as i32;
            if (-3..=3).contains(&delta) {
                push_bits(out, v_code(delta));
                a0 = a1;
                a0_start = false;
                color = !color;
                prev_idx = prev_idx.saturating_sub(1);
            } else {
                let a2 = cur.get(cur_idx + 1).copied().unwrap_or(width);
                push_bits(
                    out,
                    Bits {
                        data: 0b001,
                        len: 3,
                    },
                );
                push_1d_run(out, color, a1 - a0);
                push_1d_run(out, !color, a2 - a1);
                a0 = a2;
                a0_start = false;
                prev_idx = prev_idx.saturating_sub(1);
            }
        }
    }
}

fn encode_ccitt_stream(
    rows: &[Vec<u32>],
    width: u32,
    k: i32,
    eol: bool,
    byte_align: bool,
    eob: bool,
) -> Vec<u8> {
    let mut bits = Vec::new();
    let mut prev: &[u32] = &[];
    for (y, row) in rows.iter().enumerate() {
        if byte_align {
            while bits.len() % 8 != 0 {
                bits.push(false);
            }
        }
        if eol {
            push_bits(&mut bits, EOL);
        }
        if k < 0 {
            encode_2d_row(&mut bits, row, prev, width);
        } else if k == 0 {
            encode_1d_row(&mut bits, row, width);
        } else {
            let is_1d = y % (k as usize) == 0;
            bits.push(is_1d);
            if is_1d {
                encode_1d_row(&mut bits, row, width);
            } else {
                encode_2d_row(&mut bits, row, prev, width);
            }
        }
        prev = row;
    }
    if eob {
        if byte_align {
            while bits.len() % 8 != 0 {
                bits.push(false);
            }
        }
        if k < 0 {
            push_bits(&mut bits, EOL);
            push_bits(&mut bits, EOL);
        } else if k == 0 {
            for _ in 0..6 {
                push_bits(&mut bits, EOL);
            }
        } else {
            for _ in 0..6 {
                push_bits(&mut bits, EOL);
                bits.push(true);
            }
        }
    }
    while bits.len() % 8 != 0 {
        bits.push(false);
    }
    bits.chunks(8)
        .map(|chunk| {
            let mut b = 0u8;
            for (i, &bit) in chunk.iter().enumerate() {
                if bit {
                    b |= 1 << (7 - i);
                }
            }
            b
        })
        .collect()
}

fn decode_fax_transitions(data: &[u8], opts: DecodeOptions) -> Option<Vec<Vec<u32>>> {
    let mut dec = FaxDecoder::new(data.iter().copied().map(Ok::<u8, Infallible>), opts).ok()?;
    let mut rows = Vec::new();
    loop {
        match dec.next_row() {
            Ok(Some(row)) => rows.push(row.transitions().to_vec()),
            Ok(None) => return Some(rows),
            Err(_) => return None,
        }
    }
}

fn decode_hayro_transitions(
    data: &[u8],
    width: u32,
    height: u32,
    k: i32,
    eol: bool,
    align: bool,
    eob: bool,
) -> Option<Vec<Vec<u32>>> {
    let encoding = if k < 0 {
        HayroMode::Group4
    } else if k == 0 {
        HayroMode::Group3_1D
    } else {
        HayroMode::Group3_2D
    };
    let settings = DecodeSettings {
        columns: width,
        rows: height,
        end_of_block: eob,
        end_of_line: eol,
        rows_are_byte_aligned: align,
        encoding,
        strict: true,
    };
    let mut ctx = DecoderContext::new(settings);
    let mut col = HayroCollector::new(height as usize + 4);
    let res = hayro_ccitt::decode(data, &mut col, &mut ctx);
    if res.is_ok() && !col.overflowed {
        Some(col.rows)
    } else {
        None
    }
}

fuzz_target!(|data: &[u8]| {
    if data.len() < 6 {
        return;
    }

    let flags = data[0];
    let structured = (flags & 0x80) != 0;
    let k = match flags & 0x03 {
        0 => -1i32,
        1 => 0i32,
        2 => 2i32,
        _ => 4i32,
    };
    let eol = (flags & 0x04) != 0;
    let align = (flags & 0x08) != 0;
    let eob = (flags & 0x10) != 0;

    if structured {
        // Mode B: Encode a random bitmap in CCITT (G4 / G3 1D / G3 2D) and
        // assert exact 3-way parity: ground truth == fax::unified == hayro-ccitt
        // (plus legacy decode_g4 for standard Group 4).
        let width = (u32::from(data[1]) % 192) + 1;
        let height = (u32::from(data[2]) % 24) + 1;
        let payload = &data[6..];

        let mut transitions: Vec<Vec<u32>> = Vec::with_capacity(height as usize);
        for y in 0..height as usize {
            let mut row_t = Vec::new();
            let mut cur_black = false;
            for x in 0..width as usize {
                let idx = y * (width as usize) + x;
                let byte = payload.get(idx >> 3).copied().unwrap_or(0);
                let is_black = ((byte >> (7 - (idx & 7))) & 1) != 0;
                if is_black != cur_black {
                    row_t.push(x as u32);
                    cur_black = is_black;
                }
            }
            transitions.push(row_t);
        }

        // G3 2D with EOB=true requires EOLs for RTC2D to be unambiguous.
        let eff_eol = if k > 0 && eob { true } else { eol };
        let encoded = encode_ccitt_stream(&transitions, width, k, eff_eol, align, eob);

        let fopts = DecodeOptions::pdf(k, width)
            .with_end_of_line(eff_eol)
            .with_byte_aligned(align)
            .with_termination(if eob {
                Termination::Marker
            } else {
                Termination::Height(height)
            })
            .with_limits(Some(Limits::new(
                Some(u64::from(width) * u64::from(height)),
                Some(encoded.len()),
            )));

        let fax_rows = decode_fax_transitions(&encoded, fopts)
            .expect("fax::unified must decode every valid encoded CCITT stream");
        assert_eq!(fax_rows, transitions, "fax::unified transition mismatch");

        // Cross-check independent hayro-ccitt oracle on all modes it supports
        // (hayro-ccitt 0.5.0 does not support K<0 with EndOfLine=true, or
        // EncodedByteAlign=true with EndOfLine=true).
        let hayro_supported = !(k < 0 && eff_eol) && !(eff_eol && align);
        if hayro_supported {
            let hayro_rows =
                decode_hayro_transitions(&encoded, width, height, k, eff_eol, align, eob)
                    .expect("hayro-ccitt must decode valid stream");
            assert_eq!(
                fax_rows, hayro_rows,
                "fax::unified vs hayro-ccitt mismatch (k={}, eol={}, align={}, eob={})",
                k, eff_eol, align, eob
            );
        }

        // Cross-check legacy decode_g4 for standard Group 4 streams.
        if k < 0 && !eff_eol && !align && eob {
            let mut legacy = Vec::new();
            decode_g4(encoded.iter().copied(), width, Some(height), |t| {
                legacy.push(t.to_vec());
            })
            .expect("legacy decode_g4 must decode valid G4 stream");
            assert_eq!(legacy, transitions);
        }
        return;
    }

    // Mode A: Raw adversarial fuzz bytes decoded by BOTH fax::unified and
    // hayro-ccitt (zero crashes/UB, and exact transition parity whenever both
    // strict decoders accept a stream in a mutually supported mode).
    let width = (u32::from(u16::from_le_bytes([data[1], data[2]])) % 512) + 1;
    let height = (u32::from(data[3]) % 32) + 1;
    let payload = &data[6..];

    let fopts = DecodeOptions::pdf(k, width)
        .with_end_of_line(eol)
        .with_byte_aligned(align)
        .with_termination(if eob {
            Termination::Marker
        } else {
            Termination::Height(height)
        })
        .with_limits(Some(Limits::new(Some(512 * 32), Some(payload.len()))));

    let fax_res = decode_fax_transitions(payload, fopts);
    let hayro_res = decode_hayro_transitions(payload, width, height, k, eol, align, eob);

    let hayro_supported =
        !(k < 0 && eol) && !(eol && align) && (eol || !starts_with_fill_eol(payload));
    if hayro_supported {
        if let (Some(f_rows), Some(h_rows)) = (fax_res, hayro_res) {
            let common = f_rows.len().min(h_rows.len());
            if f_rows[..common] != h_rows[..common] {
                let first_diff = f_rows[..common]
                    .iter()
                    .zip(&h_rows[..common])
                    .position(|(a, b)| a != b)
                    .unwrap_or(0);
                // The zero-length flip can sit in an earlier row, where it shifts
                // the reference line, or in the differing row itself, where a
                // V(0) that starts the row black is followed by a vertical code
                // that lands back on the same position. Cover that row too.
                let is_known_zero_run_ref_diff = k != 0
                    && first_diff > 0
                    && stream_has_2d_zero_run(payload, width, first_diff + 1, k > 0, align);
                if !is_known_zero_run_ref_diff {
                    assert_eq!(
                        &f_rows[..common],
                        &h_rows[..common],
                        "raw differential mismatch (k={}, w={}, h={}, eol={}, align={}, eob={})",
                        k,
                        width,
                        height,
                        eol,
                        align,
                        eob
                    );
                }
            }
        }
    }
});
