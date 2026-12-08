#![no_main]

use arbitrary::Arbitrary;
use fax::encoder::Encoder as LegacyEncoder;
use fax::unified::{
    encode_packed, pels, DecodeOptions, Decoder, EncodeOptions, Encoder, EncodingMode, TailBits,
};
use fax::VecWriter;
use hayro_ccitt::{
    DecodeSettings, Decoder as HayroDecoder, DecoderContext, EncodingMode as HayroMode,
};
use libfuzzer_sys::fuzz_target;

#[derive(Arbitrary, Debug)]
struct EncodeCase {
    width_raw: u16,
    height_raw: u8,
    black_is_1: bool,
    msb_first: bool,
    byte_aligned: bool,
    end_of_block: bool,
    payload: Vec<u8>,
}

struct HayroCollector {
    rows: Vec<Vec<u32>>,
}

impl HayroDecoder for HayroCollector {
    fn push_row(&mut self, row: &[u32]) {
        self.rows.push(row.to_vec());
    }
}

fn mask_tail(row: &mut [u8], columns: u32) {
    let rem = columns & 7;
    if rem != 0 {
        let keep = !0u8 << (8 - rem);
        if let Some(last) = row.last_mut() {
            *last &= keep;
        }
    }
}

fuzz_target!(|case: EncodeCase| {
    let width = u32::from(case.width_raw % 2048) + 1;
    let row_len = (width as usize).div_ceil(8);
    let max_rows = (case.payload.len() / row_len).min(64);
    let height = usize::from(case.height_raw).min(max_rows) as u32;
    let used_len = (height as usize) * row_len;
    let data = &case.payload[..used_len];

    let opts = EncodeOptions::new(width)
        .with_black_is_1(case.black_is_1)
        .with_msb_first(case.msb_first)
        .with_byte_aligned(case.byte_aligned)
        .with_end_of_block(case.end_of_block);

    // 1. One-shot `encode_packed`
    let encoded = encode_packed(data, height, opts.clone()).expect("encode_packed");

    // 2. Decode with `fax::unified`
    let mut dec_opts = DecodeOptions::new(EncodingMode::Group4, width)
        .with_black_is_1(case.black_is_1)
        .with_msb_first(case.msb_first)
        .with_byte_aligned(case.byte_aligned)
        .with_tail_bits(TailBits::Zero);
    if !case.end_of_block {
        dec_opts = dec_opts.with_height(height);
    }
    let mut dec = Decoder::from_slice(&encoded, dec_opts).expect("decoder init");
    let mut transitions = Vec::with_capacity(height as usize);
    let mut decoded_rows = Vec::with_capacity(height as usize);
    while let Some(row) = dec.next_row().expect("decode row") {
        let mut buf = vec![0u8; row_len];
        row.pack(&mut buf);
        transitions.push(row.transitions().to_vec());
        decoded_rows.push(buf);
    }
    assert_eq!(decoded_rows.len(), height as usize);
    for (orig, got) in data.chunks_exact(row_len).zip(decoded_rows.iter()) {
        let mut exp = orig.to_vec();
        mask_tail(&mut exp, width);
        assert_eq!(got, &exp, "unified roundtrip pixel mismatch");
    }

    // 3. Re-encode via `encode_transitions` and `encode_pels` -> must be bit-exact!
    let mut enc_t = Encoder::new(opts.clone()).unwrap();
    let mut enc_p = Encoder::new(opts).unwrap();
    for t in &transitions {
        enc_t.encode_transitions(t).unwrap();
        enc_p.encode_pels(pels(t, width)).unwrap();
    }
    assert_eq!(enc_t.finish().unwrap(), encoded);
    assert_eq!(enc_p.finish().unwrap(), encoded);

    // 4. On default framing, must be bit-exact with legacy `Encoder<VecWriter>`.
    if case.msb_first && case.end_of_block && !case.byte_aligned {
        let mut legacy = LegacyEncoder::new(VecWriter::new());
        for t in &transitions {
            legacy.encode_line(pels(t, width), width).unwrap();
        }
        assert_eq!(legacy.finish().unwrap().finish(), encoded);
    }

    // 5. Independent oracle (`hayro-ccitt` strict) on mutually supported modes.
    if case.msb_first && height > 0 {
        let settings = DecodeSettings {
            columns: width,
            rows: height,
            end_of_block: case.end_of_block,
            end_of_line: false,
            rows_are_byte_aligned: case.byte_aligned,
            encoding: HayroMode::Group4,
            strict: true,
        };
        let mut ctx = DecoderContext::new(settings);
        let mut collector = HayroCollector {
            rows: Vec::with_capacity(height as usize),
        };
        hayro_ccitt::decode(&encoded, &mut collector, &mut ctx)
            .expect("hayro-ccitt must decode Encoder output");
        assert_eq!(
            collector.rows, transitions,
            "hayro-ccitt oracle transition mismatch"
        );
    }
});
