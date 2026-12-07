use fax::decoder;
use fax::tiff::wrap;
use std::fs;

fn main() {
    let mut args = std::env::args().skip(1);
    let input: String = args.next().unwrap();
    let width: u32 = args.next().unwrap().parse().unwrap();
    let output = args.next().unwrap();

    let data = fs::read(&input).unwrap();
    let mut height = 0;
    decoder::decode_g4(data.iter().cloned(), width, None, |_transitions| {
        height += 1;
    });

    std::fs::write(output, wrap(&data, width as _, height)).unwrap();
}
