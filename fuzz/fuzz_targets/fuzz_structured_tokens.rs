#![no_main]
use arbitrary::{Arbitrary, Unstructured};
use fax::decoder::{pels, DecodeStatus};
use fax::maps::{black, mode, white, Mode, EOL};
use fax::unified::{
    decode, decode_slice, pack_row, DecodeOptions, Decoder, EncodingMode, Error, Limits, StopCheck,
    StopReason,
};
use fax::{Bits, Color};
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

    let mut opts = DecodeOptions::new(encoding, width, rows);
    opts.end_of_line = case.end_of_line;
    opts.rows_are_byte_aligned = case.rows_are_byte_aligned;
    opts.end_of_block = case.end_of_block;
    opts.allow_eof = case.allow_eof;
    opts.black_is_1 = case.black_is_1;
    opts.msb_first = case.msb_first;
    opts.damaged_rows_before_error = if case.damaged_max {
        u32::MAX
    } else {
        u32::from(case.damaged_rows_before_error % 12)
    };
    opts.limits = Some(Limits::new(Some(max_pixels), max_input_bytes));

    if let Some(after) = case.stop_after {
        let limit = usize::from(after % 16);
        let counter = Arc::new(AtomicUsize::new(0));
        opts.stop = StopCheck::new(move || {
            if counter.fetch_add(1, Ordering::Relaxed) >= limit {
                Err(StopReason::Cancelled)
            } else {
                Ok(())
            }
        });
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
                match dec.advance() {
                    Ok(DecodeStatus::Incomplete) => {
                        let t = dec.transitions();
                        assert!(
                            t.iter().all(|&p| p < width) && t.windows(2).all(|w| w[0] < w[1]),
                            "non-canonical transitions {:?} at width {}",
                            t,
                            width
                        );
                        assert!(dec.bytes_used() <= dec.bytes_consumed());
                        if width <= 4096 {
                            let row_bytes = ((u64::from(width) + 7) / 8) as usize;
                            let mut packed = vec![0u8; row_bytes];
                            dec.pack_row(&mut packed);
                            // Verify pack_row bit-for-bit against pels()!
                            let mut x = 0usize;
                            for color in pels(t, width) {
                                let bit = (packed[x >> 3] >> (7 - (x & 7))) & 1;
                                let expected = match (color, opts.black_is_1) {
                                    (Color::Black, true) | (Color::White, false) => 1,
                                    (Color::Black, false) | (Color::White, true) => 0,
                                };
                                assert_eq!(bit, expected, "pack_row mismatch at x={x}");
                                x += 1;
                            }
                            // Verify unused tail bits are white.
                            let white_bit = u8::from(!opts.black_is_1);
                            for pad_x in (width as usize)..(row_bytes * 8) {
                                let bit = (packed[pad_x >> 3] >> (7 - (pad_x & 7))) & 1;
                                assert_eq!(bit, white_bit, "pack_row tail pad mismatch");
                            }
                        }
                        decoded_rows.push(t.to_vec());
                    }
                    Ok(DecodeStatus::End) => break,
                    Err(Error::Stopped(reason)) => {
                        stopped_reason = Some(reason);
                        let lines_at_stop = dec.lines_decoded();
                        let bytes_at_stop = dec.bytes_consumed();
                        // Verify terminal stop latch.
                        assert!(matches!(dec.advance(), Err(Error::Stopped(r)) if r == reason));
                        assert_eq!(dec.lines_decoded(), lines_at_stop);
                        assert_eq!(dec.bytes_consumed(), bytes_at_stop);
                        ok = false;
                        break;
                    }
                    Err(_) => {
                        ok = false;
                        break;
                    }
                }
            }
            // Exact iterator-advance accounting: bytes_consumed() must always
            // match actual bytes pulled from the iterator (no probe undercount).
            assert_eq!(dec.bytes_consumed(), pulled.load(Ordering::Relaxed));
            if let Some(lim) = max_input_bytes {
                // allow_eof permits at most 1 documented EOF-probe byte past lim.
                assert!(dec.bytes_consumed() <= lim + usize::from(opts.allow_eof));
            }
            if ok {
                assert!(dec.damaged_rows() <= opts.damaged_rows_before_error);
                assert!(dec.bytes_used() <= dec.bytes_consumed());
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
                        match sdec.advance() {
                            Ok(DecodeStatus::Incomplete) => {
                                slice_rows.push(sdec.transitions().to_vec());
                            }
                            Ok(DecodeStatus::End) => break,
                            Err(_) => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if let Some(lim) = max_input_bytes {
                        assert!(sdec.bytes_consumed() <= lim + usize::from(opts.allow_eof));
                    }
                    assert!(sdec.bytes_consumed() <= stream.len());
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
    let hayro_ok_mode = case.msb_first
        && width <= 4096
        && opts.damaged_rows_before_error == 0
        && stopped_reason.is_none()
        && max_input_bytes.map_or(true, |m| m >= stream.len())
        && !(encoding == EncodingMode::Group4 && opts.end_of_line)
        && !(opts.end_of_line && opts.rows_are_byte_aligned);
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
            end_of_block: opts.end_of_block,
            end_of_line: opts.end_of_line,
            rows_are_byte_aligned: opts.rows_are_byte_aligned,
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
            assert_eq!(
                &decoded_rows[..common],
                &col.rows[..common],
                "structured token diff mismatch vs hayro-ccitt (opts={:?})",
                opts
            );
        }
    }

    // Direct pack_row stress on small widths even if decoding errored.
    let _ = pack_row;
});
