#![no_main]
use fax::decoder::{decode_g4, DecodeStatus, Group4Decoder};
use fax::encoder::Encoder;
use fax::maps::EOL;
use fax::unified::{decode, DecodeOptions, Decoder, EncodingMode, Limits};
use fax::{BitWriter, Bits, Color, VecWriter};
use libfuzzer_sys::fuzz_target;
use std::convert::Infallible;

fn bits_contains_eol(bits: &[bool]) -> bool {
    let mut zeros = 0usize;
    for &b in bits {
        if !b {
            zeros += 1;
        } else {
            if zeros >= 11 {
                return true;
            }
            zeros = 0;
        }
    }
    false
}

fuzz_target!(|data: &[u8]| {
    if data.len() < 8 {
        return;
    }

    let flags = data[0];
    let pdf_flags = data[7];
    let mode_bits = flags & 0x03;

    // 1. Structured G4 Encoder -> unified::Decoder + legacy decode_g4 roundtrip
    //    (exercised on 1/4 of fuzz inputs).
    if mode_bits == 3 {
        let width = (u32::from(data[1]) % 128) + 1;
        let height = ((u32::from(data[2]) % 32) + 1) as usize;
        let payload = &data[8..];
        let mut pixels = Vec::with_capacity(height);
        for y in 0..height {
            let mut row = Vec::with_capacity(width as usize);
            for x in 0..(width as usize) {
                let idx = y * (width as usize) + x;
                let byte = payload.get(idx >> 3).copied().unwrap_or(0);
                let is_black = ((byte >> (7 - (idx & 7))) & 1) != 0;
                row.push(if is_black { Color::Black } else { Color::White });
            }
            pixels.push(row);
        }

        let mut enc = Encoder::new(VecWriter::new());
        for row in &pixels {
            enc.encode_line(row.iter().copied(), width).unwrap();
        }
        let encoded = enc.finish().unwrap().finish();

        let mut opts = DecodeOptions::new(EncodingMode::Group4, width, Some(height as u32));
        opts.black_is_1 = (pdf_flags & 0x01) != 0;
        let mut unified_rows = Vec::new();
        decode(encoded.iter().copied(), opts, |t| {
            let pels: Vec<Color> = fax::decoder::pels(t, width).collect();
            unified_rows.push(pels);
        })
        .unwrap();
        assert_eq!(unified_rows, pixels);

        let mut legacy_rows = Vec::new();
        decode_g4(encoded.iter().copied(), width, Some(height as u32), |t| {
            let pels: Vec<Color> = fax::decoder::pels(t, width).collect();
            legacy_rows.push(pels);
        })
        .unwrap();
        assert_eq!(legacy_rows, pixels);
        return;
    }

    let encoding = match mode_bits {
        0 => EncodingMode::Group4,
        1 => EncodingMode::Group3_1D,
        _ => EncodingMode::Group3_2D,
    };
    let rows_are_byte_aligned = (flags & 0x04) != 0;
    let end_of_line = (flags & 0x08) != 0;
    let end_of_block = (flags & 0x10) != 0;
    let msb_first = (flags & 0x20) != 0;
    let bounded_bytes = (flags & 0x40) != 0;
    let allow_eof = (flags & 0x80) != 0;
    let black_is_1 = (pdf_flags & 0x01) != 0;
    let damaged_rows_before_error = u32::from((pdf_flags >> 1) & 0x07);

    let width = (u32::from(u16::from_le_bytes([data[1], data[2]])) % 2048) + 1;
    let height_raw = u32::from(u16::from_le_bytes([data[3], data[4]]));
    let rows = if height_raw == 0 {
        None
    } else {
        Some((height_raw % 256).max(1))
    };
    let max_bytes = if bounded_bytes {
        Some(usize::from(u16::from_le_bytes([data[5], data[6]])))
    } else {
        None
    };

    let payload = &data[8..];
    let mut opts = DecodeOptions::new(encoding, width, rows);
    opts.rows_are_byte_aligned = rows_are_byte_aligned;
    opts.end_of_line = end_of_line;
    opts.end_of_block = end_of_block;
    opts.allow_eof = allow_eof;
    opts.black_is_1 = black_is_1;
    opts.damaged_rows_before_error = damaged_rows_before_error;
    opts.msb_first = msb_first;
    opts.limits = Some(Limits::new(Some(512 * 512), max_bytes));

    let row_bytes = u64::from(width).div_ceil(8) as usize;
    let mut packed_buf = vec![0u8; row_bytes];
    let mut via_iter = Vec::new();
    let iter_ok = match Decoder::new(
        payload.iter().copied().map(Ok::<u8, Infallible>),
        opts.clone(),
    ) {
        Ok(mut dec) => {
            let mut ok = true;
            loop {
                match dec.advance() {
                    Ok(DecodeStatus::Incomplete) => {
                        let row = dec.transitions();
                        assert!(
                            row.iter().all(|&t| t < width) && row.windows(2).all(|w| w[0] < w[1]),
                            "non-canonical transitions {:?} at width {}",
                            row,
                            width
                        );
                        dec.pack_row(&mut packed_buf);
                        assert!(dec.bytes_used() <= dec.bytes_consumed());
                        via_iter.push(row.to_vec());
                    }
                    Ok(DecodeStatus::End) => break,
                    Err(_) => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                assert!(dec.damaged_rows() <= damaged_rows_before_error);
                assert!(dec.bytes_used() <= dec.bytes_consumed());
            }
            if let Some(limit) = max_bytes {
                // `Limits::max_input_bytes` allows exactly one byte past the
                // budget when `allow_eof` lets the decoder probe the source to
                // tell a clean EOF from truncated input (see the note on
                // `Limits::max_input_bytes`); `bytes_used` hides that byte.
                assert!(
                    dec.bytes_consumed() <= limit + usize::from(allow_eof),
                    "bytes_consumed {} exceeded limit {} plus the one probe byte",
                    dec.bytes_consumed(),
                    limit
                );
                assert!(
                    dec.bytes_used() <= limit,
                    "bytes_used {} exceeded limit {}",
                    dec.bytes_used(),
                    limit
                );
            }
            if !end_of_block {
                if let Some(h) = rows {
                    assert!(dec.lines_decoded() <= h);
                }
            }
            ok
        }
        Err(_) => false,
    };

    let mut via_cb = Vec::new();
    let cb_ok = decode(payload.iter().copied(), opts, |row| {
        via_cb.push(row.to_vec());
    })
    .is_ok();

    assert_eq!(iter_ok, cb_ok);
    if iter_ok {
        assert_eq!(via_cb, via_iter);
    }

    // 2. Unified vs legacy Group4Decoder parity on valid raw G4 streams
    //    (using Group4Decoder directly so legacy decode_g4's callback-only
    //    trailing white-row padding does not mask early-EOL differences).
    if iter_ok
        && encoding == EncodingMode::Group4
        && !rows_are_byte_aligned
        && !end_of_line
        && msb_first
        && !allow_eof
    {
        let mut g4 =
            Group4Decoder::new(payload.iter().copied().map(Ok::<u8, Infallible>), width).unwrap();
        let mut legacy = Vec::new();
        let max_rows = via_iter.len();
        while legacy.len() < max_rows {
            match g4.advance() {
                Ok(DecodeStatus::Incomplete) => legacy.push(g4.transition().to_vec()),
                Ok(DecodeStatus::End) | Err(_) => break,
            }
        }
        let common = via_iter.len().min(legacy.len());
        assert_eq!(&via_iter[..common], &legacy[..common]);
    }

    // 3. Damaged-row concealment non-dropping invariant: arbitrary 1..=24-bit
    //    garbage (without an embedded 12-bit EOL) between two valid 8-pel G3 1D
    //    rows must NEVER return Ok with fewer than 3 rows.
    if encoding == EncodingMode::Group3_1D && !payload.is_empty() {
        let bit_len = ((usize::from(payload[0]) % 24) + 1).min((payload.len() - 1) * 8);
        if bit_len > 0 {
            let mut junk = Vec::with_capacity(bit_len);
            for i in 0..bit_len {
                let b = (payload[1 + (i >> 3)] >> (7 - (i & 7))) & 1;
                junk.push(b != 0);
            }
            if !bits_contains_eol(&junk) {
                let mut w = VecWriter::new();
                w.write(EOL).unwrap();
                // Row 0: W(4)="1011", B(4)="011" -> [4]
                w.write(Bits {
                    data: 0b1011011,
                    len: 7,
                })
                .unwrap();
                w.write(EOL).unwrap();
                for b in junk {
                    w.write(Bits {
                        data: u16::from(b),
                        len: 1,
                    })
                    .unwrap();
                }
                w.write(EOL).unwrap();
                // Row 2: W(8)="10011" -> []
                w.write(Bits {
                    data: 0b10011,
                    len: 5,
                })
                .unwrap();
                for _ in 0..6 {
                    w.write(EOL).unwrap();
                }
                w.pad();
                let stream = w.finish();
                let mut rec_opts = DecodeOptions::pdf(0, 8);
                rec_opts.end_of_line = true;
                rec_opts.damaged_rows_before_error = 1;
                let mut out = Vec::new();
                if decode(stream.into_iter(), rec_opts, |t| out.push(t.to_vec())).is_ok() {
                    assert_eq!(out.len(), 3, "damaged-row recovery dropped a row");
                    assert_eq!(out[0], vec![4u32]);
                    assert_eq!(out[2], Vec::<u32>::new());
                }
            }
        }
    }
});
