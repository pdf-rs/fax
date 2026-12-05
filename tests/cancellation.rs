#![cfg(feature = "enough")]

use core::convert::Infallible;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use enough::{Stop, StopReason, Unstoppable};
use fax::decoder::DecodeStatus;
use fax::encoder::Encoder;
use fax::unified::{decode_with_stop, DecodeOptions, Decoder, EncodingMode, Error, Limits};
use fax::{Color, VecWriter};

struct AtomicStop {
    cancelled: AtomicBool,
    reason: StopReason,
}

impl AtomicStop {
    fn new(reason: StopReason) -> Self {
        AtomicStop {
            cancelled: AtomicBool::new(false),
            reason,
        }
    }

    fn trigger(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Stop for AtomicStop {
    fn check(&self) -> Result<(), StopReason> {
        if self.cancelled.load(Ordering::Relaxed) {
            Err(self.reason)
        } else {
            Ok(())
        }
    }
}

struct CountdownStop {
    remaining: AtomicUsize,
    reason: StopReason,
}

impl CountdownStop {
    fn new(checks_before_stop: usize, reason: StopReason) -> Self {
        CountdownStop {
            remaining: AtomicUsize::new(checks_before_stop),
            reason,
        }
    }
}

impl Stop for CountdownStop {
    fn check(&self) -> Result<(), StopReason> {
        let mut current = self.remaining.load(Ordering::Relaxed);
        loop {
            if current == 0 {
                return Err(self.reason);
            }
            match self.remaining.compare_exchange_weak(
                current,
                current - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Ok(()),
                Err(next) => current = next,
            }
        }
    }
}

fn encode_g4_rows(rows: &[Vec<Color>], width: u32) -> Vec<u8> {
    let mut enc = Encoder::new(VecWriter::new());
    for row in rows {
        enc.encode_line(row.iter().copied(), width).unwrap();
    }
    enc.finish().unwrap().finish()
}

#[test]
fn unstoppable_matches_regular_decode() {
    let rows = vec![
        vec![Color::White, Color::Black, Color::White, Color::Black],
        vec![Color::Black, Color::Black, Color::White, Color::White],
        vec![Color::White; 4],
    ];
    let data = encode_g4_rows(&rows, 4);
    let mut out = Vec::new();
    decode_with_stop(
        data.iter().copied(),
        DecodeOptions::pdf(-1, 4),
        Unstoppable,
        |t| out.push(t.to_vec()),
    )
    .unwrap();
    assert_eq!(out, vec![vec![1, 2, 3], vec![0, 2], vec![]]);
}

#[test]
fn cancels_immediately_before_pulling_any_bytes() {
    let data = encode_g4_rows(&vec![vec![Color::White; 8]; 4], 8);
    for reason in [StopReason::Cancelled, StopReason::TimedOut] {
        let stop = AtomicStop::new(reason);
        stop.trigger();
        let mut pulled = 0usize;
        let mut emitted = 0usize;
        let err = decode_with_stop(
            data.iter().copied().inspect(|_| pulled += 1),
            DecodeOptions::pdf(-1, 8),
            &stop,
            |_| emitted += 1,
        )
        .unwrap_err();
        assert_eq!(pulled, 0);
        assert_eq!(emitted, 0);
        assert!(matches!(err, Error::Stopped(r) if r == reason));
    }
}

#[test]
fn cancels_mid_image_in_callback_and_preserves_decoder_state() {
    let rows = vec![
        vec![Color::White, Color::White, Color::Black, Color::Black],
        vec![Color::Black, Color::Black, Color::White, Color::White],
        vec![Color::White, Color::Black, Color::White, Color::Black],
        vec![Color::Black; 4],
    ];
    let data = encode_g4_rows(&rows, 4);

    // Callback cancellation via decode_with_stop stops cleanly after row 2.
    let stop = AtomicStop::new(StopReason::Cancelled);
    let mut seen = Vec::new();
    let err = decode_with_stop(
        data.iter().copied(),
        DecodeOptions::pdf(-1, 4),
        &stop,
        |t| {
            seen.push(t.to_vec());
            if seen.len() == 2 {
                stop.trigger();
            }
        },
    )
    .unwrap_err();
    assert!(matches!(err, Error::Stopped(StopReason::Cancelled)));
    assert_eq!(seen, vec![vec![2], vec![0, 2]]);

    // Streaming advance_with_stop keeps the last committed row intact.
    let stop2 = AtomicStop::new(StopReason::TimedOut);
    let mut dec = Decoder::new(
        data.iter().copied().map(Ok::<u8, Infallible>),
        DecodeOptions::pdf(-1, 4),
    )
    .unwrap();
    assert_eq!(
        dec.advance_with_stop(&stop2).unwrap(),
        DecodeStatus::Incomplete
    );
    assert_eq!(dec.transitions(), &[2]);
    stop2.trigger();
    let err2 = dec.advance_with_stop(&stop2).unwrap_err();
    assert!(matches!(err2, Error::Stopped(StopReason::TimedOut)));
    assert_eq!(dec.transitions(), &[2]);
    assert_eq!(dec.lines_decoded(), 1);
}

#[test]
fn cancels_inside_single_large_1d_and_2d_scanlines() {
    // 1D: 12,000 bytes of alternating 1-pixel runs (~20k+ pixels) — must stop
    // inside a single row at the 4,096-byte check stride without reading all input.
    // White(1) = `000111` (6 bits), Black(1) = `010` (3 bits) -> 9 bits per 2 pixels.
    let mut bits = Vec::new();
    for _ in 0..12_000 {
        bits.extend_from_slice(&[0, 0, 0, 1, 1, 1, 0, 1, 0]);
    }
    let mut bytes_1d = Vec::with_capacity(bits.len() / 8 + 1);
    let mut cur = 0u8;
    let mut n = 0u8;
    for b in bits {
        cur = (cur << 1) | b;
        n += 1;
        if n == 8 {
            bytes_1d.push(cur);
            cur = 0;
            n = 0;
        }
    }
    if n > 0 {
        bytes_1d.push(cur << (8 - n));
    }
    assert!(bytes_1d.len() > 10_000);

    let mut opts_1d = DecodeOptions::new(EncodingMode::Group3_1D, 24_000, Some(1));
    opts_1d.end_of_line = false;
    opts_1d.end_of_block = false;
    opts_1d.limits = Some(Limits::unbounded());

    // Allow initial row-entry check (1), stop on the first 4,096-byte reader check.
    let stop_1d = CountdownStop::new(1, StopReason::Cancelled);
    let mut dec_1d =
        Decoder::new(bytes_1d.iter().copied().map(Ok::<u8, Infallible>), opts_1d).unwrap();
    let err_1d = dec_1d.advance_with_stop(&stop_1d).unwrap_err();
    assert!(matches!(err_1d, Error::Stopped(StopReason::Cancelled)));
    assert_eq!(dec_1d.bytes_consumed(), 4096);

    // 2D (Group 4): repeat V(0) / horizontal-free high-density single row > 8 KiB.
    // Encode a single wide alternating row with Group 4 so it spans > 8 KiB.
    let wide_row: Vec<Color> = (0..16_000)
        .map(|i| {
            if i % 2 == 0 {
                Color::White
            } else {
                Color::Black
            }
        })
        .collect();
    let bytes_2d = encode_g4_rows(&[wide_row], 16_000);
    assert!(bytes_2d.len() > 8_192);

    let stop_2d = CountdownStop::new(1, StopReason::TimedOut);
    let mut dec_2d = Decoder::new(
        bytes_2d.iter().copied().map(Ok::<u8, Infallible>),
        DecodeOptions::pdf(-1, 16_000),
    )
    .unwrap();
    let err_2d = dec_2d.advance_with_stop(&stop_2d).unwrap_err();
    assert!(matches!(err_2d, Error::Stopped(StopReason::TimedOut)));
    assert_eq!(dec_2d.bytes_consumed(), 4096);

    // Stopped state is latched: retrying advance_with_stop (even with Unstoppable)
    // or advance deterministically returns the same Stopped error without
    // desynchronizing the bitstream.
    assert!(matches!(
        dec_2d.advance_with_stop(Unstoppable),
        Err(Error::Stopped(StopReason::TimedOut))
    ));
    assert!(matches!(
        dec_2d.advance(),
        Err(Error::Stopped(StopReason::TimedOut))
    ));
    assert_eq!(dec_2d.bytes_consumed(), 4096);
    assert_eq!(dec_2d.lines_decoded(), 0);
}

#[test]
fn cancels_during_long_damaged_row_resync_without_swallowing_stop() {
    // Initial EOL (0000_0000_0001) followed by 10 KiB of 0xFF (no EOL) so
    // resync_to_eol scans forward and must return Error::Stopped rather than
    // concealing a damaged row.
    let mut data = vec![0x00, 0x1F];
    data.resize(10_000, 0xFF);

    let mut opts = DecodeOptions::pdf(0, 8);
    opts.end_of_line = true;
    opts.damaged_rows_before_error = 5;

    let stop = CountdownStop::new(1, StopReason::Cancelled);
    let mut dec = Decoder::new(data.iter().copied().map(Ok::<u8, Infallible>), opts).unwrap();
    let err = dec.advance_with_stop(&stop).unwrap_err();
    assert!(matches!(err, Error::Stopped(StopReason::Cancelled)));
    assert_eq!(dec.bytes_consumed(), 4096);
    assert_eq!(dec.damaged_rows(), 0);
}

#[test]
fn stop_reason_converts_and_displays() {
    let err: Error<Infallible> = StopReason::TimedOut.into();
    assert!(matches!(err, Error::Stopped(StopReason::TimedOut)));
    assert_eq!(format!("{}", err), "operation timed out");
}
