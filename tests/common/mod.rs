#![allow(dead_code)]

use fax::decoder::{pels, DecodeStatus};
use fax::encoder::Encoder;
use fax::maps::{black, white, EOL as EOL_BITS};
use fax::unified::{decode, pack_row, DecodeOptions, Decoder};
use fax::{
    BitWriter, Bits,
    Color::{self, Black, White},
    VecWriter,
};
use sha2::{Digest, Sha256};
use std::cell::{Cell, RefCell};
use std::convert::Infallible;
use std::fmt::Write as FmtWrite;
use std::io::Write;
use std::path::Path;
use std::rc::Rc;

pub const EOL: &str = "000000000001";
pub const MH1: &str = "011111"; // width=4: W(2), B(2) -> [W, W, B, B]
pub const MH2: &str = "1000010"; // width=4: W(3), B(1) -> [W, W, W, B]
pub const MMR1: &str = "0000101"; // width=4: V(-2), V(0) -> [W, W, B, B]
pub const MR2: &str = "0111"; // width=4: V(+1), V(0) -> [W, W, W, B]
pub const BAD_OVERLONG: &str = "00111"; // white(10) on width=4
pub const BAD_SHORT: &str = "0111"; // white(2) on width=4 then EOL
pub const BAD_CODE: &str = "000000001"; // 8 zeros + 1 (invalid white Huffman code)

pub fn unhex(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    assert_eq!(bytes.len() % 2, 0);
    (0..bytes.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// Read an ASCII whitespace-separated hex fixture under `test-files/`.
pub fn read_hex_fixture(rel_path: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("test-files")
        .join(rel_path);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read hex fixture {}: {}", path.display(), err));
    text.split_ascii_whitespace()
        .map(|byte| {
            u8::from_str_radix(byte, 16)
                .unwrap_or_else(|err| panic!("parse hex fixture {}: {}", path.display(), err))
        })
        .collect()
}

pub fn pack_bits(parts: &[&str]) -> Vec<u8> {
    let bits: Vec<u8> = parts.iter().flat_map(|p| p.bytes()).collect();
    bits.chunks(8)
        .map(|chunk| {
            chunk.iter().enumerate().fold(0u8, |byte, (i, &b)| {
                assert!(matches!(b, b'0' | b'1'));
                byte | ((b - b'0') << (7 - i))
            })
        })
        .collect()
}

pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut hex = String::with_capacity(64);
    for b in digest {
        let _ = write!(hex, "{:02x}", b);
    }
    hex
}

pub fn render_pbm(transitions: &[u32], width: u32, pbm: &mut Vec<u8>) {
    let mut writer = VecWriter::new();
    for c in pels(transitions, width) {
        let bit = match c {
            Black => Bits { data: 1, len: 1 },
            White => Bits { data: 0, len: 1 },
        };
        writer.write(bit).unwrap();
    }
    writer.pad();
    pbm.extend(writer.finish());
}

pub fn decode_packed_all(data: &[u8], opts: DecodeOptions) -> (u32, Vec<u8>) {
    let width = opts.columns;
    let black_is_1 = opts.black_is_1;
    let row_bytes = ((u64::from(width) + 7) / 8) as usize;

    let mut via_stream = Vec::new();
    let mut row_buf = vec![0u8; row_bytes];
    let mut dec =
        Decoder::new(data.iter().copied().map(Ok::<_, Infallible>), opts.clone()).unwrap();
    let mut count = 0u32;
    while let DecodeStatus::Incomplete = dec.advance().unwrap() {
        let t = dec.transitions();
        assert!(t.iter().all(|&x| x < width) && t.windows(2).all(|w| w[0] < w[1]));
        dec.pack_row(&mut row_buf);
        via_stream.extend_from_slice(&row_buf);
        count += 1;
    }
    assert_eq!(dec.advance().unwrap(), DecodeStatus::End);
    assert_eq!(dec.lines_decoded(), count);

    let mut via_cb = Vec::new();
    let mut cb_count = 0u32;
    decode(data.iter().copied(), opts, |t| {
        pack_row(t, width, black_is_1, &mut row_buf);
        via_cb.extend_from_slice(&row_buf);
        cb_count += 1;
    })
    .unwrap();
    assert_eq!(cb_count, count);
    assert_eq!(via_cb, via_stream);

    (count, via_stream)
}

pub fn decode_pbm_sha256(data: &[u8], opts: DecodeOptions) -> (u32, String) {
    let width = opts.columns;
    let row_bytes = ((u64::from(width) + 7) / 8) as usize;
    let mut body = Vec::new();
    let mut row_buf = vec![0u8; row_bytes];
    let mut dec = Decoder::new(data.iter().copied().map(Ok::<_, Infallible>), opts).unwrap();
    let mut rows = 0u32;
    while let DecodeStatus::Incomplete = dec.advance().unwrap() {
        let t = dec.transitions();
        assert!(t.iter().all(|&x| x < width) && t.windows(2).all(|w| w[0] < w[1]));
        dec.pack_row(&mut row_buf);
        body.extend_from_slice(&row_buf);
        rows += 1;
    }
    let mut pbm = Vec::new();
    write!(pbm, "P4\n{} {}\n", width, rows).unwrap();
    pbm.extend_from_slice(&body);
    (rows, sha256_hex(&pbm))
}

struct SharedBitRecorder(Rc<RefCell<Vec<bool>>>);

impl BitWriter for SharedBitRecorder {
    type Error = Infallible;
    fn write(&mut self, bits: Bits) -> Result<(), Self::Error> {
        let mut buf = self.0.borrow_mut();
        for i in (0..bits.len).rev() {
            buf.push((bits.data >> i) & 1 == 1);
        }
        Ok(())
    }
}

pub fn push_bits(out: &mut Vec<bool>, bits: Bits) {
    for i in (0..bits.len).rev() {
        out.push((bits.data >> i) & 1 == 1);
    }
}

pub fn push_1d_run(out: &mut Vec<bool>, color: Color, mut len: u32) {
    while len >= 2560 {
        let bits = match color {
            White => white::encode(2560),
            Black => black::encode(2560),
        }
        .unwrap();
        push_bits(out, bits);
        len -= 2560;
    }
    if len >= 64 {
        let makeup = (len / 64) * 64;
        let bits = match color {
            White => white::encode(makeup as u16),
            Black => black::encode(makeup as u16),
        }
        .unwrap();
        push_bits(out, bits);
        len -= makeup;
    }
    let term = match color {
        White => white::encode(len as u16),
        Black => black::encode(len as u16),
    }
    .unwrap();
    push_bits(out, term);
}

pub fn push_1d_row(out: &mut Vec<bool>, row: &[Color]) {
    let mut color = White;
    let mut idx = 0;
    while idx < row.len() {
        let start = idx;
        while idx < row.len() && row[idx] == color {
            idx += 1;
        }
        push_1d_run(out, color, (idx - start) as u32);
        color = !color;
    }
}

pub fn pad_to_byte(out: &mut Vec<bool>) {
    while out.len() % 8 != 0 {
        out.push(false);
    }
}

/// Add zero fill bits before an EOL so that the EOL ends on a byte boundary
/// (TIFF `FILLBITS` / PDF `EndOfLine=true, EncodedByteAlign=true`).
pub fn push_fillbits_eol(out: &mut Vec<bool>) {
    while (out.len() + 12) % 8 != 0 {
        out.push(false);
    }
    push_bits(out, EOL_BITS);
}

pub fn bits_to_bytes_msb(bits: &[bool]) -> Vec<u8> {
    bits.chunks(8)
        .map(|chunk| {
            chunk
                .iter()
                .enumerate()
                .fold(0u8, |acc, (i, &b)| acc | (u8::from(b) << (7 - i)))
        })
        .collect()
}

pub fn encode_pdf_stream(
    rows: &[Vec<Color>],
    k: i32,
    eol: bool,
    align: bool,
    fillbits_style: bool,
    eob: bool,
) -> Vec<u8> {
    let width = rows[0].len() as u32;
    let mut out = Vec::new();

    let shared = Rc::new(RefCell::new(Vec::new()));
    let mut enc2d = Encoder::new(SharedBitRecorder(Rc::clone(&shared)));

    for (row_idx, row) in rows.iter().enumerate() {
        shared.borrow_mut().clear();
        enc2d.encode_line(row.iter().copied(), width).unwrap();
        let row_2d_bits: Vec<bool> = shared.borrow().clone();

        if row_idx > 0 && align && !(eol && fillbits_style) {
            pad_to_byte(&mut out);
        }
        if eol {
            if align && fillbits_style {
                push_fillbits_eol(&mut out);
            } else {
                push_bits(&mut out, EOL_BITS);
            }
        }

        if k < 0 {
            out.extend_from_slice(&row_2d_bits);
        } else if k == 0 {
            push_1d_row(&mut out, row);
        } else {
            let is_1d = row_idx % (k as usize) == 0;
            out.push(is_1d);
            if is_1d {
                push_1d_row(&mut out, row);
            } else {
                out.extend_from_slice(&row_2d_bits);
            }
        }
    }

    if eob {
        if align {
            pad_to_byte(&mut out);
        }
        if k < 0 {
            push_bits(&mut out, EOL_BITS);
            push_bits(&mut out, EOL_BITS);
        } else if k == 0 {
            for _ in 0..6 {
                push_bits(&mut out, EOL_BITS);
            }
        } else {
            for _ in 0..6 {
                push_bits(&mut out, EOL_BITS);
                out.push(true);
            }
        }
    }

    bits_to_bytes_msb(&out)
}

#[derive(Debug, PartialEq, Eq)]
pub struct TestIoErr(pub u32);

pub struct FailingIter<'a> {
    pub data: &'a [u8],
    pub pos: usize,
    pub pulled: Rc<Cell<usize>>,
    pub fail_at: Option<(usize, u32)>,
}

impl<'a> Iterator for FailingIter<'a> {
    type Item = Result<u8, TestIoErr>;
    fn next(&mut self) -> Option<Self::Item> {
        if let Some((idx, code)) = self.fail_at {
            if self.pos == idx {
                self.pos += 1;
                self.pulled.set(self.pulled.get() + 1);
                return Some(Err(TestIoErr(code)));
            }
        }
        if self.pos < self.data.len() {
            let b = self.data[self.pos];
            self.pos += 1;
            self.pulled.set(self.pulled.get() + 1);
            Some(Ok(b))
        } else {
            None
        }
    }
}
