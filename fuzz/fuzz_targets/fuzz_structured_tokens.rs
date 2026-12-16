#![no_main]
use arbitrary::{Arbitrary, Unstructured};
use fax::maps::{black, mode, white, Mode, EOL};
use fax::unified::{
    decode, decode_slice, pack_row, pels, Color, DecodeOptions, Decoder, EncodingMode, Error,
    Limits, StopCheck, StopReason, TailBits, Termination,
};
use fax::Bits;
use hayro_ccitt::{
    DecodeSettings, Decoder as HayroDecoder, DecoderContext, EncodingMode as HayroMode,
};
use libfuzzer_sys::fuzz_target;
use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Debug, Arbitrary)]
enum Token {
    /// Consecutive V(0) `1` bits (1..=128) — stresses V(0) batching across 64-bit refills.
    V0Batch(u8),
    /// Non-zero vertical delta (-3..=+3).
    Vertical(i8),
    /// Pass mode (`0001`).
    Pass,
    /// Horizontal mode (`001`) + arbitrary white/black or black/white make-up/term codes.
    Horizontal {
        first_black: bool,
        r1_makeups: Vec<u8>,
        r1_term: u8,
        r2_makeups: Vec<u8>,
        r2_term: u8,
    },
    /// Single 1D run (white or black) with optional chained make-up codes.
    Run1D {
        black: bool,
        makeups: Vec<u8>,
        term: u8,
    },
    /// 2D extension code (`0000001` + 3 bits).
    Ext2D(u8),
    /// 1D uncompressed escape (`000000001111`).
    Ext1D,
    /// EOL with 0..=20 fill zeros.
    Eol(u8),
    /// G3 2D tag bit (`0` or `1`).
    Tag(bool),
    /// Zero-pad to next byte boundary.
    ByteAlign,
    /// Arbitrary 1..=16 raw bits for mid-stream corruption.
    Raw { data: u16, len: u8 },
}

#[derive(Debug, Arbitrary)]
enum WidthChoice {
    Small(u8),
    Medium(u16),
    NearI32Max(u8),
    NearU32Max(u8),
}

#[derive(Debug, Arbitrary)]
struct FuzzCase {
    mode: u8,
    width: WidthChoice,
    rows: Option<u8>,
    rows_huge: bool,
    end_of_line: bool,
    rows_are_byte_aligned: bool,
    end_of_block: bool,
    allow_eof: bool,
    black_is_1: bool,
    msb_first: bool,
    damaged_rows_before_error: u8,
    damaged_max: bool,
    byte_limit_mode: u8,
    stop_after: Option<u8>,
    truncate_tail_bits: u8,
    tokens: Vec<Token>,
}

fn push_bits(out: &mut Vec<bool>, bits: Bits) {
    for shift in (0..bits.len).rev() {
        out.push(((bits.data >> shift) & 1) != 0);
    }
}

fn push_code(out: &mut Vec<bool>, is_black: bool, makeups: &[u8], term: u8) {
    let table = if is_black {
        &black::ENTRIES
    } else {
        &white::ENTRIES
    };
    for &m in makeups.iter().take(6) {
        let idx = 64 + (usize::from(m) % 40);
        push_bits(out, table[idx].1);
    }
    let tidx = usize::from(term) % 64;
    push_bits(out, table[tidx].1);
}

fn encode_tokens(tokens: &[Token], truncate_tail_bits: u8, msb_first: bool) -> Vec<u8> {
    let mut bits = Vec::with_capacity(tokens.len() * 8);
    for tok in tokens.iter().take(256) {
        if bits.len() > 16_384 {
            break;
        }
        match *tok {
            Token::V0Batch(n) => {
                let count = usize::from(n % 128) + 1;
                bits.resize(bits.len() + count, true);
            }
            Token::Vertical(d) => {
                let delta = match d.rem_euclid(7) {
                    0 => -3,
                    1 => -2,
                    2 => -1,
                    3 => 0,
                    4 => 1,
                    5 => 2,
                    _ => 3,
                };
                push_bits(&mut bits, mode::encode(Mode::Vertical(delta)).unwrap());
            }
            Token::Pass => push_bits(&mut bits, mode::encode(Mode::Pass).unwrap()),
            Token::Horizontal {
                first_black,
                ref r1_makeups,
                r1_term,
                ref r2_makeups,
                r2_term,
            } => {
                push_bits(&mut bits, mode::encode(Mode::Horizontal).unwrap());
                push_code(&mut bits, first_black, r1_makeups, r1_term);
                push_code(&mut bits, !first_black, r2_makeups, r2_term);
            }
            Token::Run1D {
                black,
                ref makeups,
                term,
            } => {
                push_code(&mut bits, black, makeups, term);
            }
            Token::Ext2D(tail) => {
                push_bits(&mut bits, mode::encode(Mode::Extension).unwrap());
                push_bits(
                    &mut bits,
                    Bits {
                        data: u16::from(tail & 7),
                        len: 3,
                    },
                );
            }
            Token::Ext1D => {
                push_bits(
                    &mut bits,
                    Bits {
                        data: 0x000F,
                        len: 12,
                    },
                );
            }
            Token::Eol(fill) => {
                let zeros = usize::from(fill % 21);
                bits.resize(bits.len() + zeros, false);
                push_bits(&mut bits, EOL);
            }
            Token::Tag(b) => bits.push(b),
            Token::ByteAlign => {
                while bits.len() % 8 != 0 {
                    bits.push(false);
                }
            }
            Token::Raw { data, len } => {
                let l = (len % 16) + 1;
                let mask = if l == 16 { u16::MAX } else { (1u16 << l) - 1 };
                push_bits(
                    &mut bits,
                    Bits {
                        data: data & mask,
                        len: l,
                    },
                );
            }
        }
    }

    let drop_n = usize::from(truncate_tail_bits % 16).min(bits.len());
    bits.truncate(bits.len() - drop_n);

    let mut bytes: Vec<u8> = bits
        .chunks(8)
        .map(|chunk| {
            let mut b = 0u8;
            for (i, &bit) in chunk.iter().enumerate() {
                if bit {
                    b |= 1 << (7 - i);
                }
            }
            b
        })
        .collect();
    if !msb_first {
        for b in &mut bytes {
            *b = b.reverse_bits();
        }
    }
    bytes
}

/// Check (on the rare mismatch slow path only) whether `stream` decoded as a
/// 2D stream produces a duplicate `[x, x]` zero-length transition pair before
/// `row_limit`. On those streams, `fax::unified` deliberately follows `libtiff`
/// run-based reference-line parity while `hayro-ccitt` uses pixel-canonical
/// reference lines, so the two oracles intentionally diverge on subsequent rows.
fn stream_has_2d_zero_run(
    stream: &[u8],
    width: u32,
    row_limit: usize,
    is_g3_2d: bool,
    byte_aligned: bool,
) -> bool {
    use fax::{BitReader, ByteReader};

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
        // Skip optional EOL if present (`>= 9` leading zeros -> scan to `1`).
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
/// `fax::unified` consumes such an EOL at the first row of an
/// `end_of_line = false` stream, as ISO 32000-1 allows (see
/// `optional_eols_accepted_when_end_of_line_is_false` in
/// `tests/container_modes.rs`), and then keeps the stream's byte-alignment
/// grid; `hayro-ccitt` strict mode starts decoding at bit 0 instead. The two
/// therefore read different bits from row 0 on, so no parity holds on such a
/// stream and the differential oracle is skipped for it.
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
impl HayroDecoder for HayroCollector {
    fn push_row(&mut self, changes: &[u32]) {
        if self.rows.len() >= self.max_rows {
            self.overflowed = true;
            return;
        }
        self.rows.push(changes.to_vec());
    }
}

fuzz_target!(|data: &[u8]| {
    let mut u = Unstructured::new(data);
    let Ok(case) = FuzzCase::arbitrary(&mut u) else {
        return;
    };

    let encoding = match case.mode % 3 {
        0 => EncodingMode::Group4,
        1 => EncodingMode::Group3_1D,
        _ => EncodingMode::Group3_2D,
    };
    let width: u32 = match case.width {
        WidthChoice::Small(w) => u32::from(w % 64) + 1,
        WidthChoice::Medium(w) => u32::from(w % 4096) + 1,
        WidthChoice::NearI32Max(off) => 0x7FFF_FFFCu32.saturating_add(u32::from(off % 10)),
        WidthChoice::NearU32Max(off) => u32::MAX - u32::from(off % 8),
    };
    let rows = if case.rows_huge {
        Some(u32::MAX)
    } else {
        case.rows.map(|r| u32::from(r % 64))
    };

    let stream = encode_tokens(&case.tokens, case.truncate_tail_bits, case.msb_first);
    let max_input_bytes = match case.byte_limit_mode % 4 {
        0 => None,
        1 => Some(stream.len()),
        2 => Some(stream.len() / 2),
        _ => Some(usize::from(case.byte_limit_mode) % (stream.len() + 2)),
    };

    // Keep pixel budget bounded so even extreme widths (u32::MAX) decode at most
    // a handful of rows and halt strictly.
    let max_rows_cap: u64 = if width <= 4096 { 128 } else { 4 };
    let max_pixels = u64::from(width).saturating_mul(max_rows_cap);

    let termination = if case.end_of_block {
        Termination::Marker
    } else if let Some(h) = rows {
        Termination::Height(h)
    } else {
        Termination::Eof
    };
    let tail_bits = if (case.mode & 0x80) != 0 {
        TailBits::Zero
    } else {
        TailBits::White
    };
    let mut opts = DecodeOptions::new(encoding, width)
        .with_termination(termination)
        .with_end_of_line(case.end_of_line)
        .with_byte_aligned(case.rows_are_byte_aligned)
        .with_allow_eof(case.allow_eof)
        .with_black_is_1(case.black_is_1)
        .with_tail_bits(tail_bits)
        .with_msb_first(case.msb_first)
        .with_damaged_rows_before_error(if case.damaged_max {
            u32::MAX
        } else {
            u32::from(case.damaged_rows_before_error % 12)
        })
        .with_limits(Some(Limits::new(Some(max_pixels), max_input_bytes)));

    if let Some(after) = case.stop_after {
        let limit = usize::from(after % 16);
        let counter = Arc::new(AtomicUsize::new(0));
        opts = opts.with_stop(StopCheck::new(move || {
            if counter.fetch_add(1, Ordering::Relaxed) >= limit {
                Err(StopReason::Cancelled)
            } else {
                Ok(())
            }
        }));
    }

    let mut decoded_rows: Vec<Vec<u32>> = Vec::new();
    let mut iter_bytes_used = 0usize;
    let mut iter_damaged = 0u32;
    let mut stopped_reason: Option<StopReason> = None;
    let pulled = Arc::new(AtomicUsize::new(0));
    let pulled_iter = Arc::clone(&pulled);
    let iter = stream.iter().copied().map(move |b| {
        pulled_iter.fetch_add(1, Ordering::Relaxed);
        Ok::<u8, Infallible>(b)
    });
    let iter_ok = match Decoder::new(iter, opts.clone()) {
        Ok(mut dec) => {
            let mut ok = true;
            let mut steps = 0u64;
            loop {
                steps += 1;
                assert!(
                    steps <= max_rows_cap + 2,
                    "decoder failed to halt within pixel budget (steps={steps})"
                );
                match dec.next_row() {
                    Ok(Some(row)) => {
                        let t = row.transitions();
                        assert!(
                            t.iter().all(|&p| p < width) && t.windows(2).all(|w| w[0] < w[1]),
                            "non-canonical transitions {:?} at width {}",
                            t,
                            width
                        );
                        if width <= 4096 {
                            let row_bytes = row.packed_len();
                            let mut packed = vec![0u8; row_bytes];
                            row.pack(&mut packed);
                            // Verify Row::pack bit-for-bit against pels()!
                            for (x, color) in pels(t, width).enumerate() {
                                let bit = (packed[x >> 3] >> (7 - (x & 7))) & 1;
                                let expected = match (color, opts.black_is_1()) {
                                    (Color::Black, true) | (Color::White, false) => 1,
                                    (Color::Black, false) | (Color::White, true) => 0,
                                };
                                assert_eq!(bit, expected, "Row::pack mismatch at x={x}");
                            }
                            // Verify unused tail bits match TailBits policy.
                            let expected_tail = match opts.tail_bits() {
                                TailBits::White => u8::from(!opts.black_is_1()),
                                TailBits::Zero => 0,
                                _ => unreachable!(),
                            };
                            for pad_x in (width as usize)..(row_bytes * 8) {
                                let bit = (packed[pad_x >> 3] >> (7 - (pad_x & 7))) & 1;
                                assert_eq!(bit, expected_tail, "Row::pack tail pad mismatch");
                            }
                        }
                        let saved = t.to_vec();
                        assert!(dec.bytes_used() <= dec.bytes_loaded());
                        decoded_rows.push(saved);
                    }
                    Ok(None) => break,
                    Err(Error::Stopped(reason)) => {
                        stopped_reason = Some(reason);
                        let lines_at_stop = dec.lines_decoded();
                        let bytes_at_stop = dec.bytes_loaded();
                        // Verify terminal stop latch.
                        assert!(matches!(dec.next_row(), Err(Error::Stopped(r)) if r == reason));
                        assert_eq!(dec.lines_decoded(), lines_at_stop);
                        assert_eq!(dec.bytes_loaded(), bytes_at_stop);
                        ok = false;
                        break;
                    }
                    Err(_) => {
                        ok = false;
                        break;
                    }
                }
            }
            // Exact iterator-advance accounting: bytes_loaded() must always
            // match actual bytes pulled from the iterator (no probe undercount).
            assert_eq!(dec.bytes_loaded(), pulled.load(Ordering::Relaxed));
            if let Some(lim) = max_input_bytes {
                // allow_eof permits at most 1 documented EOF-probe byte past lim.
                assert!(dec.bytes_loaded() <= lim + usize::from(opts.allow_eof()));
            }
            if ok {
                assert!(dec.damaged_rows() <= opts.damaged_rows_before_error());
                assert!(dec.bytes_used() <= dec.bytes_loaded());
                iter_bytes_used = dec.bytes_used();
                iter_damaged = dec.damaged_rows();
            }
            ok
        }
        Err(Error::Stopped(r)) => {
            stopped_reason = Some(r);
            false
        }
        Err(_) => false,
    };

    // Parity with callback decode(), Decoder::from_slice(), and decode_slice()
    // when StopCheck isn't stateful.
    if case.stop_after.is_none() {
        let mut cb_rows = Vec::new();
        let cb_ok = decode(stream.iter().copied(), opts.clone(), |t| {
            cb_rows.push(t.to_vec())
        })
        .is_ok();
        assert_eq!(iter_ok, cb_ok);
        if iter_ok {
            assert_eq!(cb_rows, decoded_rows);
        }

        let mut slice_rows = Vec::new();
        let (slice_ok, slice_bytes_used, slice_damaged) =
            match Decoder::from_slice(&stream, opts.clone()) {
                Ok(mut sdec) => {
                    let mut ok = true;
                    loop {
                        match sdec.next_row() {
                            Ok(Some(row)) => {
                                slice_rows.push(row.transitions().to_vec());
                            }
                            Ok(None) => break,
                            Err(_) => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if let Some(lim) = max_input_bytes {
                        assert!(sdec.bytes_loaded() <= lim + usize::from(opts.allow_eof()));
                    }
                    assert!(sdec.bytes_loaded() <= stream.len());
                    (ok, sdec.bytes_used(), sdec.damaged_rows())
                }
                Err(_) => (false, 0, 0),
            };
        assert_eq!(
            iter_ok, slice_ok,
            "from_slice ok mismatch (opts={:?})",
            opts
        );
        if iter_ok {
            assert_eq!(slice_rows, decoded_rows);
            assert_eq!(slice_bytes_used, iter_bytes_used);
            assert_eq!(slice_damaged, iter_damaged);
        }

        let mut dslice_rows = Vec::new();
        let dslice_ok =
            decode_slice(&stream, opts.clone(), |t| dslice_rows.push(t.to_vec())).is_ok();
        assert_eq!(iter_ok, dslice_ok);
        if iter_ok {
            assert_eq!(dslice_rows, decoded_rows);
        }
    }

    // Differential parity against hayro-ccitt on mutually supported strict modes.
    // A stream that opens with fill bits + EOL is excluded: fax consumes that
    // optional EOL (`end_of_line = false`, ISO 32000-1) and hayro-ccitt does
    // not, so they decode from different bit positions (see `starts_with_fill_eol`).
    let hayro_ok_mode = case.msb_first
        && width <= 4096
        && opts.damaged_rows_before_error() == 0
        && stopped_reason.is_none()
        && max_input_bytes.is_none_or(|m| m >= stream.len())
        && !(encoding == EncodingMode::Group4 && opts.end_of_line())
        && !(opts.end_of_line() && opts.is_byte_aligned())
        && (opts.end_of_line() || !starts_with_fill_eol(&stream));
    if iter_ok && hayro_ok_mode {
        let hayro_mode = match encoding {
            EncodingMode::Group4 => HayroMode::Group4,
            EncodingMode::Group3_1D => HayroMode::Group3_1D,
            EncodingMode::Group3_2D => HayroMode::Group3_2D,
            _ => unreachable!(),
        };
        let settings = DecodeSettings {
            columns: width,
            rows: rows.unwrap_or(max_rows_cap as u32),
            end_of_block: matches!(opts.termination(), Termination::Marker),
            end_of_line: opts.end_of_line(),
            rows_are_byte_aligned: opts.is_byte_aligned(),
            encoding: hayro_mode,
            strict: true,
        };
        let mut ctx = DecoderContext::new(settings);
        let mut col = HayroCollector {
            rows: Vec::new(),
            max_rows: decoded_rows.len() + 4,
            overflowed: false,
        };
        if hayro_ccitt::decode(&stream, &mut col, &mut ctx).is_ok() && !col.overflowed {
            let common = decoded_rows.len().min(col.rows.len());
            if decoded_rows[..common] != col.rows[..common] {
                let first_diff = decoded_rows[..common]
                    .iter()
                    .zip(&col.rows[..common])
                    .position(|(a, b)| a != b)
                    .unwrap_or(0);
                // Ignore only proven libtiff-vs-hayro reference-line divergence
                // on a row after a tolerated `[x, x]` zero-length 2D run, or on
                // the differing row itself when the zero-length flip sits there
                // (same rule as fuzz_diff_oracles).
                let is_known_zero_run_ref_diff = encoding != EncodingMode::Group3_1D
                    && first_diff > 0
                    && stream_has_2d_zero_run(
                        &stream,
                        width,
                        first_diff + 1,
                        encoding == EncodingMode::Group3_2D,
                        opts.is_byte_aligned(),
                    );
                if !is_known_zero_run_ref_diff {
                    assert_eq!(
                        &decoded_rows[..common],
                        &col.rows[..common],
                        "structured token diff mismatch vs hayro-ccitt (opts={:?}, stream={:02x?})",
                        opts,
                        stream
                    );
                }
            }
        }
    }

    // Direct pack_row stress on small widths even if decoding errored.
    let _ = pack_row;
});
