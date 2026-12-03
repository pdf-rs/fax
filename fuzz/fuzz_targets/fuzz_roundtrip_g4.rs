#![no_main]

use libfuzzer_sys::fuzz_target;

// Roundtrip fuzzer: generate a pixel line, encode as G4, decode back,
// verify the decoded pixels match the input.
//
// Important: transition lists are NOT a canonical representation. For
// example, `[3]` and `[3, 4]` both represent "3W 1B" at width=4. The
// encoder and decoder must agree on the resulting pixels, but their
// internal transition lists may differ in whether they include the
// width-boundary sentinel. We compare pels (pixel colors) — the
// semantic form — not transition lists.
//
// Canonical form for this crate: transitions are strictly in [0, width),
// never equal to width. The decoder must preserve this invariant.
fuzz_target!(|data: &[u8]| {
    if data.len() < 3 {
        return;
    }
    let width = u32::from(u16::from_le_bytes([data[0], data[1]])).clamp(1, 2000);
    let remaining = &data[2..];

    // Build transition list from fuzz input (monotonic, within [0, width))
    let mut transitions: Vec<u32> = Vec::new();
    let mut pos = 0u32;
    for &b in remaining {
        let step = u32::from(b).min(width.saturating_sub(1).saturating_sub(pos));
        if step == 0 {
            break;
        }
        pos = pos.saturating_add(step);
        if pos >= width {
            break;
        }
        transitions.push(pos);
    }

    // Expected pels from the input
    let input_pels: Vec<_> = fax::decoder::pels(&transitions, width).collect();

    // Encode
    let writer = fax::VecWriter::new();
    let mut encoder = fax::encoder::Encoder::new(writer);
    encoder
        .encode_line(input_pels.iter().copied(), width)
        .unwrap();
    let encoded = encoder.finish().unwrap().finish();

    // Decode back
    let mut decoded_lines = Vec::new();
    fax::decoder::decode_g4(encoded.into_iter(), width, Some(1), |line| {
        decoded_lines.push(line.to_vec());
    })
    .expect("encoder output must decode");
    assert_eq!(decoded_lines.len(), 1);
    let decoded = &decoded_lines[0];
    assert!(
        decoded.iter().all(|&t| t < width),
        "decoder produced non-canonical transitions {:?} at width {}",
        decoded,
        width
    );
    let output_pels: Vec<_> = fax::decoder::pels(decoded, width).collect();
    assert_eq!(
        input_pels, output_pels,
        "G4 roundtrip differs at width {}, input transitions {:?}, decoded transitions {:?}",
        width, transitions, decoded
    );
});
