#![cfg(feature = "std")]

use fax::encoder::{encode_packed, EncodeError, EncodeOptions, Encoder, Group4Encoder};
use fax::unified::{Color, DecodeOptions, Decoder, EncodingMode, StopCheck, StopReason, TailBits};
use fax::VecWriter;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

fn decode_all_packed(encoded: &[u8], opts: DecodeOptions) -> (Vec<Vec<u8>>, Vec<Vec<u32>>) {
    let mut dec = Decoder::from_slice(encoded, opts).expect("decoder init");
    let row_len = dec.packed_row_len();
    let mut packed_rows = Vec::new();
    let mut transitions = Vec::new();
    while let Some(row) = dec.next_row().expect("decode row") {
        let mut buf = vec![0u8; row_len];
        row.pack(&mut buf);
        packed_rows.push(buf);
        transitions.push(row.transitions().to_vec());
    }
    (packed_rows, transitions)
}

fn mask_tail(row: &mut [u8], columns: u32, tail_one: bool) {
    let rem = columns & 7;
    if rem != 0 {
        let keep = !0u8 << (8 - rem);
        let last = row.last_mut().unwrap();
        if tail_one {
            *last |= !keep;
        } else {
            *last &= keep;
        }
    }
}

/// Deterministic xorshift64 PRNG so tests are 100% reproducible without deps.
fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn make_random_packed_rows(width: u32, height: u32, seed: u64, density_shift: u32) -> Vec<Vec<u8>> {
    let mut state = seed.max(1);
    let row_len = ((width as usize) + 7) / 8;
    let mut rows = Vec::with_capacity(height as usize);
    for _ in 0..height {
        let mut row = vec![0u8; row_len];
        for b in &mut row {
            let mut v = (next_u64(&mut state) & 0xFF) as u8;
            for _ in 0..density_shift {
                v &= (next_u64(&mut state) & 0xFF) as u8;
            }
            *b = v;
        }
        rows.push(row);
    }
    rows
}

#[test]
fn all_option_combinations_and_widths_roundtrip() {
    let widths = [
        1u32, 2, 3, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129, 191, 192, 193, 257,
    ];
    let mut seed = 0x1234_5678_9abc_def0u64;

    for &width in &widths {
        let height = 9u32;
        // Include garbage bits in unused trailing bits of every row!
        let rows = make_random_packed_rows(width, height, seed, 1);
        seed = next_u64(&mut seed);

        for &black_is_1 in &[false, true] {
            for &msb_first in &[true, false] {
                for &byte_aligned in &[false, true] {
                    for &end_of_block in &[true, false] {
                        let enc_opts = EncodeOptions::new(width)
                            .with_black_is_1(black_is_1)
                            .with_msb_first(msb_first)
                            .with_byte_aligned(byte_aligned)
                            .with_end_of_block(end_of_block);

                        let mut enc = Group4Encoder::new(enc_opts.clone()).unwrap();
                        assert_eq!(enc.packed_row_len(), enc_opts.packed_row_len());
                        for (i, row) in rows.iter().enumerate() {
                            enc.encode_packed_row(row).unwrap();
                            assert_eq!(enc.rows_encoded(), (i + 1) as u32);
                        }
                        let encoded = enc.finish().unwrap();

                        // One-shot `encode_packed` must be bit-exact identical.
                        let flat: Vec<u8> = rows.iter().flatten().copied().collect();
                        let encoded_oneshot = encode_packed(&flat, height, enc_opts).unwrap();
                        assert_eq!(encoded, encoded_oneshot);

                        // Decode back via fax::unified with matching options.
                        let mut dec_opts = DecodeOptions::new(EncodingMode::Group4, width)
                            .with_black_is_1(black_is_1)
                            .with_msb_first(msb_first)
                            .with_byte_aligned(byte_aligned)
                            .with_tail_bits(TailBits::Zero);
                        if !end_of_block {
                            dec_opts = dec_opts.with_height(height);
                        }
                        let (dec_packed, dec_transitions) = decode_all_packed(&encoded, dec_opts);
                        assert_eq!(
                            dec_packed.len(),
                            height as usize,
                            "row count mismatch width={width} black_is_1={black_is_1} msb={msb_first} align={byte_aligned} eob={end_of_block}"
                        );

                        for (r, (orig, got)) in rows.iter().zip(dec_packed.iter()).enumerate() {
                            let mut expected = orig.clone();
                            mask_tail(&mut expected, width, false);
                            assert_eq!(
                                got, &expected,
                                "pixel mismatch row={r} width={width} black_is_1={black_is_1} msb={msb_first} align={byte_aligned} eob={end_of_block}"
                            );
                        }

                        // Re-encoding via `encode_transitions` and `encode_pels` must be
                        // bit-exact identical to `encode_packed_row`!
                        let mut enc_t = Group4Encoder::new(
                            EncodeOptions::new(width)
                                .with_black_is_1(black_is_1)
                                .with_msb_first(msb_first)
                                .with_byte_aligned(byte_aligned)
                                .with_end_of_block(end_of_block),
                        )
                        .unwrap();
                        let mut enc_p = Group4Encoder::new(
                            EncodeOptions::new(width)
                                .with_black_is_1(black_is_1)
                                .with_msb_first(msb_first)
                                .with_byte_aligned(byte_aligned)
                                .with_end_of_block(end_of_block),
                        )
                        .unwrap();
                        for t in &dec_transitions {
                            enc_t.encode_transitions(t).unwrap();
                            enc_p.encode_pels(fax::unified::pels(t, width)).unwrap();
                        }
                        assert_eq!(enc_t.finish().unwrap(), encoded);
                        assert_eq!(enc_p.finish().unwrap(), encoded);
                    }
                }
            }
        }
    }
}

#[test]
fn lsb_first_is_exact_bit_reversal_of_msb_first() {
    let width = 131u32;
    let rows = make_random_packed_rows(width, 25, 0xfeed_face_cafe_babe, 2);
    let flat: Vec<u8> = rows.iter().flatten().copied().collect();

    let msb = encode_packed(&flat, 25, EncodeOptions::tiff_group4(width)).unwrap();
    let lsb = encode_packed(
        &flat,
        25,
        EncodeOptions::tiff_group4(width).with_msb_first(false),
    )
    .unwrap();

    let expected_lsb: Vec<u8> = msb.iter().map(|b| b.reverse_bits()).collect();
    assert_eq!(lsb, expected_lsb);
}

#[test]
fn corpus_42_streams_bit_exact_with_legacy_encoder() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("test-files");
    let tsv = std::fs::read_to_string(root.join("reference-hashes.tsv")).unwrap();
    let mut checked = 0usize;

    for line in tsv.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        let (id, dir, w, h): (&str, &str, u32, u32) =
            (f[0], f[1], f[2].parse().unwrap(), f[3].parse().unwrap());
        let path = if dir == "errors" {
            root.join("errors").join(format!("{id}_0-w{w}.raw"))
        } else {
            root.join("files").join(format!("{id}.fax"))
        };
        if !path.exists() {
            continue;
        }

        let raw = std::fs::read(&path).unwrap();
        let dec_opts = DecodeOptions::tiff_group4(w, h);
        let (packed_rows, transitions) = decode_all_packed(&raw, dec_opts);

        // Legacy Encoder<VecWriter>
        let mut legacy = Encoder::new(VecWriter::new());
        for t in &transitions {
            legacy.encode_line(fax::unified::pels(t, w), w).unwrap();
        }
        let legacy_bytes = legacy.finish().unwrap().finish();

        // New Group4Encoder via packed rows
        let mut g4_packed = Group4Encoder::new(EncodeOptions::tiff_group4(w)).unwrap();
        for row in &packed_rows {
            g4_packed.encode_packed_row(row).unwrap();
        }
        let g4_packed_bytes = g4_packed.finish().unwrap();

        // New Group4Encoder via transitions
        let mut g4_trans = Group4Encoder::new(EncodeOptions::tiff_group4(w)).unwrap();
        for t in &transitions {
            g4_trans.encode_transitions(t).unwrap();
        }
        let g4_trans_bytes = g4_trans.finish().unwrap();

        assert_eq!(
            g4_packed_bytes, legacy_bytes,
            "packed Group4Encoder differed from legacy on {dir}/{id}"
        );
        assert_eq!(
            g4_trans_bytes, legacy_bytes,
            "transitions Group4Encoder differed from legacy on {dir}/{id}"
        );

        // Re-decode with fax::unified and verify exact transition parity.
        let (_, roundtrip_t) =
            decode_all_packed(&g4_packed_bytes, DecodeOptions::tiff_group4(w, h));
        assert_eq!(roundtrip_t, transitions, "roundtrip mismatch on {dir}/{id}");
        checked += 1;
    }

    assert_eq!(checked, 42, "expected all 42 corpus streams");
}

#[test]
fn presets_and_buffer_reuse() {
    // Verify preset accessors.
    let pdf = EncodeOptions::pdf(100);
    assert_eq!(pdf.columns(), 100);
    assert_eq!(pdf.packed_row_len(), 13);
    assert!(!pdf.black_is_1());
    assert!(pdf.end_of_block());
    assert!(!pdf.is_byte_aligned());
    assert!(pdf.msb_first());

    let tiff = EncodeOptions::tiff_group4(100);
    assert!(tiff.black_is_1());
    assert!(tiff.end_of_block());
    assert!(tiff.msb_first());

    let jbig2 = EncodeOptions::jbig2_mmr(100);
    assert!(jbig2.black_is_1());
    assert!(!jbig2.end_of_block());
    assert!(jbig2.msb_first());

    // Strip reuse with `with_buffer`: strip 2 must not inherit strip 1's reference.
    let mut buf = Vec::with_capacity(256);
    let mut enc1 = Group4Encoder::with_buffer(buf, EncodeOptions::tiff_group4(16)).unwrap();
    enc1.encode_packed_row(&[0xFF, 0xFF]).unwrap();
    buf = enc1.finish().unwrap();
    let strip1 = buf.clone();

    buf.clear();
    let cap_before = buf.capacity();
    let mut enc2 = Group4Encoder::with_buffer(buf, EncodeOptions::tiff_group4(16)).unwrap();
    enc2.encode_packed_row(&[0xFF, 0xFF]).unwrap();
    buf = enc2.finish().unwrap();
    assert_eq!(buf, strip1, "reused strip must encode identically");
    assert_eq!(buf.capacity(), cap_before);

    // Pre-existing caller prefix is preserved and excluded from bytes_written().
    let prefix = vec![0xDEu8, 0xAD];
    let mut enc3 = Group4Encoder::with_buffer(prefix, EncodeOptions::tiff_group4(16)).unwrap();
    assert_eq!(enc3.bytes_written(), 0);
    enc3.encode_packed_row(&[0xFF, 0xFF]).unwrap();
    assert!(enc3.bytes_written() >= 1);
    let out = enc3.finish().unwrap();
    assert_eq!(&out[..2], &[0xDE, 0xAD]);
    assert_eq!(&out[2..], &strip1[..]);
}

#[test]
fn wide_rows_and_pathological_patterns() {
    // Test widths across 32,767 and 65,535 with all-white, all-black,
    // alternating checkerboard, and sparse edges (triggers V(0) batching,
    // make-up loops >= 2560, and u32 delta arithmetic).
    let width = 70_003u32;
    let row_len = ((width as usize) + 7) / 8;

    let white = vec![0x00u8; row_len];
    let black = vec![0xFFu8; row_len];
    let checker_a = vec![0xAAu8; row_len];
    let checker_b = vec![0x55u8; row_len];
    let mut sparse = vec![0x00u8; row_len];
    sparse[4095] = 0b0000_1111; // straddles 32,767
    sparse[row_len - 1] = 0xE0; // last 3 valid pixels black

    let mut enc = Group4Encoder::new(EncodeOptions::tiff_group4(width)).unwrap();
    enc.encode_packed_row(&white).unwrap();
    enc.encode_packed_row(&white).unwrap(); // blank-row fast path
    enc.encode_packed_row(&black).unwrap();
    enc.encode_packed_row(&black).unwrap(); // V(0) batching on all-black
    enc.encode_packed_row(&checker_a).unwrap();
    enc.encode_packed_row(&checker_a).unwrap(); // huge V(0) batch (>32k edges!)
    enc.encode_packed_row(&checker_b).unwrap();
    enc.encode_packed_row(&sparse).unwrap();
    let encoded = enc.finish().unwrap();

    let (decoded, _) = decode_all_packed(
        &encoded,
        DecodeOptions::tiff_group4(width, 8).with_tail_bits(TailBits::Zero),
    );
    assert_eq!(decoded.len(), 8);
    let expected_rows = [
        white.clone(),
        white,
        black.clone(),
        black,
        checker_a.clone(),
        checker_a,
        checker_b,
        sparse,
    ];
    for (r, (exp, got)) in expected_rows.iter().zip(decoded.iter()).enumerate() {
        let mut exp_masked = exp.clone();
        mask_tail(&mut exp_masked, width, false);
        assert_eq!(got, &exp_masked, "wide pattern mismatch at row {r}");
    }
}

#[test]
fn error_paths_and_state_preservation() {
    // ZeroWidth
    assert_eq!(
        Group4Encoder::new(EncodeOptions::pdf(0)).err(),
        Some(EncodeError::ZeroWidth)
    );
    assert_eq!(
        encode_packed(&[], 0, EncodeOptions::pdf(0)).err(),
        Some(EncodeError::ZeroWidth)
    );

    // ShortRow on encode_packed (including huge row*stride that would overflow 32-bit usize)
    assert_eq!(
        encode_packed(&[0u8; 3], 2, EncodeOptions::pdf(16)),
        Err(EncodeError::ShortRow {
            expected: 4,
            actual: 3
        })
    );
    assert_eq!(
        encode_packed(&[], u32::MAX, EncodeOptions::pdf(u32::MAX)),
        Err(EncodeError::ShortRow {
            expected: u64::from(u32::MAX) * 536_870_912,
            actual: 0
        })
    );

    let mut enc = Group4Encoder::new(EncodeOptions::tiff_group4(10)).unwrap();
    // Valid row 0
    enc.encode_transitions(&[2, 7]).unwrap();
    assert_eq!(enc.rows_encoded(), 1);
    let bytes_after_r0 = enc.bytes_written();
    assert!(bytes_after_r0 >= 1);

    // ShortRow does not corrupt state
    assert_eq!(
        enc.encode_packed_row(&[0u8; 1]),
        Err(EncodeError::ShortRow {
            expected: 2,
            actual: 1
        })
    );
    assert_eq!(enc.rows_encoded(), 1);

    // InvalidTransitions: duplicate, descending, == columns, > columns
    assert_eq!(
        enc.encode_transitions(&[3, 3]),
        Err(EncodeError::InvalidTransitions)
    );
    assert_eq!(
        enc.encode_transitions(&[5, 2]),
        Err(EncodeError::InvalidTransitions)
    );
    assert_eq!(
        enc.encode_transitions(&[10]),
        Err(EncodeError::InvalidTransitions)
    );
    assert_eq!(
        enc.encode_transitions(&[1, 11]),
        Err(EncodeError::InvalidTransitions)
    );
    assert_eq!(enc.rows_encoded(), 1);

    // WrongPelCount: too short and too long
    assert_eq!(
        enc.encode_pels([Color::White; 9]),
        Err(EncodeError::WrongPelCount { expected: 10 })
    );
    assert_eq!(
        enc.encode_pels([Color::White; 11]),
        Err(EncodeError::WrongPelCount { expected: 10 })
    );
    assert_eq!(enc.rows_encoded(), 1);

    // Subsequent valid row encodes cleanly against row 0!
    enc.encode_transitions(&[2, 7]).unwrap();
    let encoded = enc.finish().unwrap();
    let (_, decoded) = decode_all_packed(&encoded, DecodeOptions::tiff_group4(10, 2));
    assert_eq!(decoded, vec![vec![2, 7], vec![2, 7]]);
}

#[test]
fn cooperative_cancellation_stop_check() {
    let flag = Arc::new(AtomicBool::new(false));
    let opts = EncodeOptions::tiff_group4(16).with_stop(StopCheck::from_atomic(flag.clone()));
    let mut enc = Group4Encoder::new(opts).unwrap();

    enc.encode_packed_row(&[0xF0, 0x0F]).unwrap();
    flag.store(true, Ordering::Relaxed);
    let err = enc.encode_packed_row(&[0x00, 0x00]).unwrap_err();
    assert_eq!(err, EncodeError::Stopped(StopReason::Cancelled));
    assert_eq!(enc.rows_encoded(), 1);

    // std::error::Error::source() exposes StopReason.
    let src = std::error::Error::source(&err).expect("Stopped must have source");
    assert_eq!(src.to_string(), "operation cancelled");

    // Reclaim buffer via into_buffer().
    let _buf = enc.into_buffer();

    // StopCheck firing on try_finish() preserves encoder & caller buffer:
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = calls.clone();
    let stop = StopCheck::new(move || {
        if calls_c.fetch_add(1, Ordering::Relaxed) >= 1 {
            Err(StopReason::TimedOut)
        } else {
            Ok(())
        }
    });
    let mut prefix = Vec::with_capacity(64);
    prefix.extend_from_slice(&[0xCA, 0xFE]);
    let cap = prefix.capacity();
    let mut enc2 =
        Group4Encoder::with_buffer(prefix, EncodeOptions::tiff_group4(8).with_stop(stop)).unwrap();
    enc2.encode_packed_row(&[0xAA]).unwrap();
    assert_eq!(enc2.rows_encoded(), 1);
    let (reclaimed, err2) = enc2.try_finish().unwrap_err();
    assert_eq!(err2, EncodeError::Stopped(StopReason::TimedOut));
    assert_eq!(reclaimed.capacity(), cap);
    assert_eq!(&reclaimed[..2], &[0xCA, 0xFE]);
}

#[test]
fn empty_zero_row_stream() {
    let with_eob = encode_packed(&[], 0, EncodeOptions::pdf(16)).unwrap();
    assert_eq!(with_eob, [0x00, 0x10, 0x01]);

    let without_eob = encode_packed(&[], 0, EncodeOptions::jbig2_mmr(16)).unwrap();
    assert!(without_eob.is_empty());
}
