use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use fax::decoder::DecodeStatus;
use fax::encoder::Encoder;
use fax::unified::{
    decode, DecodeOptions, Decoder, EncodingMode, Error, Limits, StopCheck, StopReason,
};
use fax::{Color, VecWriter};

fn countdown_stop(checks_before_stop: usize, reason: StopReason) -> StopCheck {
    let remaining = Arc::new(AtomicUsize::new(checks_before_stop));
    StopCheck::new(move || {
        let mut current = remaining.load(Ordering::Relaxed);
        loop {
            if current == 0 {
                return Err(reason);
            }
            match remaining.compare_exchange_weak(
                current,
                current - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Ok(()),
                Err(next) => current = next,
            }
        }
    })
}

fn encode_g4_rows(rows: &[Vec<Color>], width: u32) -> Vec<u8> {
    let mut enc = Encoder::new(VecWriter::new());
    for row in rows {
        enc.encode_line(row.iter().copied(), width).unwrap();
    }
    enc.finish().unwrap().finish()
}

#[test]
fn stop_check_layout_traits_and_constructors() {
    fn assert_send_sync_clone<T: Send + Sync + Clone + std::fmt::Debug>() {}
    assert_send_sync_clone::<StopCheck>();

    // Niche-optimized Option<Arc<dyn Fn>> is 2 pointers wide.
    assert_eq!(
        std::mem::size_of::<StopCheck>(),
        2 * std::mem::size_of::<usize>()
    );

    const NONE: StopCheck = StopCheck::none();
    assert!(!NONE.may_stop());
    assert_eq!(NONE.check(), Ok(()));

    let maybe_none = StopCheck::maybe(None::<fn() -> Result<(), StopReason>>);
    assert!(!maybe_none.may_stop());
    assert_eq!(maybe_none.check(), Ok(()));

    let maybe_flag_none = StopCheck::maybe_flag(None::<fn() -> bool>);
    assert!(!maybe_flag_none.may_stop());

    let flag = Arc::new(AtomicBool::new(false));
    let stop = StopCheck::from_atomic(flag.clone());
    let cloned = stop.clone();
    assert!(stop.may_stop());
    assert_eq!(cloned.check(), Ok(()));
    flag.store(true, Ordering::Relaxed);
    assert_eq!(stop.check(), Err(StopReason::Cancelled));
    assert_eq!(cloned.check(), Err(StopReason::Cancelled));

    let maybe_timed_out = StopCheck::maybe(Some(|| Err(StopReason::TimedOut)));
    assert!(maybe_timed_out.may_stop());
    assert_eq!(maybe_timed_out.check(), Err(StopReason::TimedOut));

    let maybe_flag = StopCheck::maybe_flag(Some(|| true));
    assert_eq!(maybe_flag.check(), Err(StopReason::Cancelled));
}

#[test]
fn stop_none_matches_regular_decode() {
    let rows = vec![
        vec![Color::White, Color::Black, Color::White, Color::Black],
        vec![Color::Black, Color::Black, Color::White, Color::White],
        vec![Color::White; 4],
    ];
    let data = encode_g4_rows(&rows, 4);
    let mut opts = DecodeOptions::pdf(-1, 4);
    opts.stop = StopCheck::none();
    let mut out = Vec::new();
    decode(data.iter().copied(), opts, |t| out.push(t.to_vec())).unwrap();
    assert_eq!(out, vec![vec![1, 2, 3], vec![0, 2], vec![]]);
}

#[test]
fn cancels_immediately_before_pulling_any_bytes() {
    let data = encode_g4_rows(&vec![vec![Color::White; 8]; 4], 8);
    for reason in [StopReason::Cancelled, StopReason::TimedOut] {
        let mut opts = DecodeOptions::pdf(-1, 8);
        opts.stop = StopCheck::new(move || Err(reason));
        let mut pulled = 0usize;
        let mut emitted = 0usize;
        let err = decode(data.iter().copied().inspect(|_| pulled += 1), opts, |_| {
            emitted += 1
        })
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

    // Callback cancellation via decode stops cleanly after row 2.
    let flag = Arc::new(AtomicBool::new(false));
    let mut opts = DecodeOptions::pdf(-1, 4);
    opts.stop = StopCheck::from_atomic(flag.clone());
    let mut seen = Vec::new();
    let err = decode(data.iter().copied(), opts, |t| {
        seen.push(t.to_vec());
        if seen.len() == 2 {
            flag.store(true, Ordering::Relaxed);
        }
    })
    .unwrap_err();
    assert!(matches!(err, Error::Stopped(StopReason::Cancelled)));
    assert_eq!(seen, vec![vec![2], vec![0, 2]]);

    // Streaming advance keeps the last committed row intact and latches Stopped.
    let timed_out = Arc::new(AtomicBool::new(false));
    let timed_out_clone = timed_out.clone();
    let mut opts2 = DecodeOptions::pdf(-1, 4);
    opts2.stop = StopCheck::new(move || {
        if timed_out_clone.load(Ordering::Relaxed) {
            Err(StopReason::TimedOut)
        } else {
            Ok(())
        }
    });
    let mut dec = Decoder::new(data.iter().copied().map(Ok::<u8, Infallible>), opts2).unwrap();
    assert_eq!(dec.advance().unwrap(), DecodeStatus::Incomplete);
    assert_eq!(dec.transitions(), &[2]);
    timed_out.store(true, Ordering::Relaxed);
    let err2 = dec.advance().unwrap_err();
    assert!(matches!(err2, Error::Stopped(StopReason::TimedOut)));
    assert_eq!(dec.transitions(), &[2]);
    assert_eq!(dec.lines_decoded(), 1);

    // Even if the flag is cleared again, the decoder remains latched in Stopped.
    timed_out.store(false, Ordering::Relaxed);
    assert!(matches!(
        dec.advance(),
        Err(Error::Stopped(StopReason::TimedOut))
    ));
    assert_eq!(dec.transitions(), &[2]);
    assert_eq!(dec.lines_decoded(), 1);
}

#[test]
fn cancels_inside_single_large_1d_and_2d_scanlines() {
    // 1D: 12,000 alternating 1-pixel runs (> 10 KiB compressed) — must stop
    // inside a single row at the 4,096-byte check stride without reading all input.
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

    // Allow Decoder::new check (1) + row-entry check (1), stop on the first
    // 4,096-byte reader check inside the scanline.
    let mut opts_1d = DecodeOptions::new(EncodingMode::Group3_1D, 24_000, Some(1));
    opts_1d.end_of_line = false;
    opts_1d.end_of_block = false;
    opts_1d.limits = Some(Limits::unbounded());
    opts_1d.stop = countdown_stop(2, StopReason::Cancelled);

    let mut dec_1d =
        Decoder::new(bytes_1d.iter().copied().map(Ok::<u8, Infallible>), opts_1d).unwrap();
    let err_1d = dec_1d.advance().unwrap_err();
    assert!(matches!(err_1d, Error::Stopped(StopReason::Cancelled)));
    assert_eq!(dec_1d.bytes_consumed(), 4096);

    // 2D (Group 4): single wide alternating row spanning > 8 KiB.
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

    let mut opts_2d = DecodeOptions::pdf(-1, 16_000);
    opts_2d.stop = countdown_stop(2, StopReason::TimedOut);

    let mut dec_2d =
        Decoder::new(bytes_2d.iter().copied().map(Ok::<u8, Infallible>), opts_2d).unwrap();
    let err_2d = dec_2d.advance().unwrap_err();
    assert!(matches!(err_2d, Error::Stopped(StopReason::TimedOut)));
    assert_eq!(dec_2d.bytes_consumed(), 4096);

    // Latched terminal stopped state prevents mid-row desync on retry.
    assert!(matches!(
        dec_2d.advance(),
        Err(Error::Stopped(StopReason::TimedOut))
    ));
    assert_eq!(dec_2d.bytes_consumed(), 4096);
    assert_eq!(dec_2d.lines_decoded(), 0);
}

#[test]
fn cancels_during_long_damaged_row_resync_without_swallowing_stop() {
    let mut data = vec![0x00, 0x1F];
    data.resize(10_000, 0xFF);

    let mut opts = DecodeOptions::pdf(0, 8);
    opts.end_of_line = true;
    opts.damaged_rows_before_error = 5;
    opts.stop = countdown_stop(2, StopReason::Cancelled);

    let mut dec = Decoder::new(data.iter().copied().map(Ok::<u8, Infallible>), opts).unwrap();
    let err = dec.advance().unwrap_err();
    assert!(matches!(err, Error::Stopped(StopReason::Cancelled)));
    assert_eq!(dec.bytes_consumed(), 4096);
    assert_eq!(dec.damaged_rows(), 0);
}

#[test]
fn stop_reason_converts_and_displays() {
    let err: Error<Infallible> = StopReason::TimedOut.into();
    assert!(matches!(err, Error::Stopped(StopReason::TimedOut)));
    assert_eq!(format!("{}", err), "operation timed out");
    let err2: Error<Infallible> = StopReason::Cancelled.into();
    assert_eq!(format!("{}", err2), "operation cancelled");
}
