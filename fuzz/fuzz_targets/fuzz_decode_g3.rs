#![no_main]
use libfuzzer_sys::fuzz_target;
use fax::decoder;

fuzz_target!(|data: &[u8]| {
    decoder::decode_g3(data.iter().copied(), |_transitions| {});
});
