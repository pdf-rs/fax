//! Compile-time lookup tables for unified CCITT 1D run-length and 2D mode decoding.
//!
//! All 1D tables are generated in `const fn` (MSRV 1.71 compatible) from
//! ITU-T T.4 Tables 1–3, and unit-tested for bit-exact parity against
//! `crate::maps::{white::ENTRIES, black::ENTRIES}`.
//!
//! Total table footprint is ~3.1 KiB (fits cleanly in L1D cache):
//! - `WHITE_MAIN`: 512 × `u16` (1 KiB) + `WHITE_EXT`: 32 × `u16` (64 B)
//! - `BLACK_MAIN`: 512 × `u16` (1 KiB) + `BLACK_EXT`: 512 × `u16` (1 KiB)
//! - `MODE_LUT`: 64 × `u8` (64 B, 1 cache line)

/// Special 1D table entries (all have `entry >> 12 == 0`; valid codes have `len in 1..=13`).
pub(super) const INVALID: u16 = 0;
pub(super) const EOL: u16 = 1;
pub(super) const EXTENSION: u16 = 2;
pub(super) const SUBTABLE: u16 = 3;

/// `(run_length, code_bits, bit_len)` for ITU-T T.4 white runs (Tables 1 & 2/3).
const WHITE_ENTRIES: [(u16, u16, u8); 104] = [
    (0, 53, 8),
    (1, 7, 6),
    (2, 7, 4),
    (3, 8, 4),
    (4, 11, 4),
    (5, 12, 4),
    (6, 14, 4),
    (7, 15, 4),
    (8, 19, 5),
    (9, 20, 5),
    (10, 7, 5),
    (11, 8, 5),
    (12, 8, 6),
    (13, 3, 6),
    (14, 52, 6),
    (15, 53, 6),
    (16, 42, 6),
    (17, 43, 6),
    (18, 39, 7),
    (19, 12, 7),
    (20, 8, 7),
    (21, 23, 7),
    (22, 3, 7),
    (23, 4, 7),
    (24, 40, 7),
    (25, 43, 7),
    (26, 19, 7),
    (27, 36, 7),
    (28, 24, 7),
    (29, 2, 8),
    (30, 3, 8),
    (31, 26, 8),
    (32, 27, 8),
    (33, 18, 8),
    (34, 19, 8),
    (35, 20, 8),
    (36, 21, 8),
    (37, 22, 8),
    (38, 23, 8),
    (39, 40, 8),
    (40, 41, 8),
    (41, 42, 8),
    (42, 43, 8),
    (43, 44, 8),
    (44, 45, 8),
    (45, 4, 8),
    (46, 5, 8),
    (47, 10, 8),
    (48, 11, 8),
    (49, 82, 8),
    (50, 83, 8),
    (51, 84, 8),
    (52, 85, 8),
    (53, 36, 8),
    (54, 37, 8),
    (55, 88, 8),
    (56, 89, 8),
    (57, 90, 8),
    (58, 91, 8),
    (59, 74, 8),
    (60, 75, 8),
    (61, 50, 8),
    (62, 51, 8),
    (63, 52, 8),
    (64, 27, 5),
    (128, 18, 5),
    (192, 23, 6),
    (256, 55, 7),
    (320, 54, 8),
    (384, 55, 8),
    (448, 100, 8),
    (512, 101, 8),
    (576, 104, 8),
    (640, 103, 8),
    (704, 204, 9),
    (768, 205, 9),
    (832, 210, 9),
    (896, 211, 9),
    (960, 212, 9),
    (1024, 213, 9),
    (1088, 214, 9),
    (1152, 215, 9),
    (1216, 216, 9),
    (1280, 217, 9),
    (1344, 218, 9),
    (1408, 219, 9),
    (1472, 152, 9),
    (1536, 153, 9),
    (1600, 154, 9),
    (1664, 24, 6),
    (1728, 155, 9),
    (1792, 8, 11),
    (1856, 12, 11),
    (1920, 13, 11),
    (1984, 18, 12),
    (2048, 19, 12),
    (2112, 20, 12),
    (2176, 21, 12),
    (2240, 22, 12),
    (2304, 23, 12),
    (2368, 28, 12),
    (2432, 29, 12),
    (2496, 30, 12),
    (2560, 31, 12),
];

/// `(run_length, code_bits, bit_len)` for ITU-T T.4 black runs (Tables 1 & 2/3).
const BLACK_ENTRIES: [(u16, u16, u8); 104] = [
    (0, 55, 10),
    (1, 2, 3),
    (2, 3, 2),
    (3, 2, 2),
    (4, 3, 3),
    (5, 3, 4),
    (6, 2, 4),
    (7, 3, 5),
    (8, 5, 6),
    (9, 4, 6),
    (10, 4, 7),
    (11, 5, 7),
    (12, 7, 7),
    (13, 4, 8),
    (14, 7, 8),
    (15, 24, 9),
    (16, 23, 10),
    (17, 24, 10),
    (18, 8, 10),
    (19, 103, 11),
    (20, 104, 11),
    (21, 108, 11),
    (22, 55, 11),
    (23, 40, 11),
    (24, 23, 11),
    (25, 24, 11),
    (26, 202, 12),
    (27, 203, 12),
    (28, 204, 12),
    (29, 205, 12),
    (30, 104, 12),
    (31, 105, 12),
    (32, 106, 12),
    (33, 107, 12),
    (34, 210, 12),
    (35, 211, 12),
    (36, 212, 12),
    (37, 213, 12),
    (38, 214, 12),
    (39, 215, 12),
    (40, 108, 12),
    (41, 109, 12),
    (42, 218, 12),
    (43, 219, 12),
    (44, 84, 12),
    (45, 85, 12),
    (46, 86, 12),
    (47, 87, 12),
    (48, 100, 12),
    (49, 101, 12),
    (50, 82, 12),
    (51, 83, 12),
    (52, 36, 12),
    (53, 55, 12),
    (54, 56, 12),
    (55, 39, 12),
    (56, 40, 12),
    (57, 88, 12),
    (58, 89, 12),
    (59, 43, 12),
    (60, 44, 12),
    (61, 90, 12),
    (62, 102, 12),
    (63, 103, 12),
    (64, 15, 10),
    (128, 200, 12),
    (192, 201, 12),
    (256, 91, 12),
    (320, 51, 12),
    (384, 52, 12),
    (448, 53, 12),
    (512, 108, 13),
    (576, 109, 13),
    (640, 74, 13),
    (704, 75, 13),
    (768, 76, 13),
    (832, 77, 13),
    (896, 114, 13),
    (960, 115, 13),
    (1024, 116, 13),
    (1088, 117, 13),
    (1152, 118, 13),
    (1216, 119, 13),
    (1280, 82, 13),
    (1344, 83, 13),
    (1408, 84, 13),
    (1472, 85, 13),
    (1536, 90, 13),
    (1600, 91, 13),
    (1664, 100, 13),
    (1728, 101, 13),
    (1792, 8, 11),
    (1856, 12, 11),
    (1920, 13, 11),
    (1984, 18, 12),
    (2048, 19, 12),
    (2112, 20, 12),
    (2176, 21, 12),
    (2240, 22, 12),
    (2304, 23, 12),
    (2368, 28, 12),
    (2432, 29, 12),
    (2496, 30, 12),
    (2560, 31, 12),
];

#[inline]
const fn pack_run(len: u8, run: u16) -> u16 {
    ((len as u16) << 12) | run
}

const fn build_white_main() -> [u16; 512] {
    let mut table = [INVALID; 512];
    let mut i = 0;
    while i < WHITE_ENTRIES.len() {
        let (run, data, len) = WHITE_ENTRIES[i];
        if len <= 9 {
            let shift = 9 - len;
            let start = (data as usize) << shift;
            let count = 1usize << shift;
            let entry = pack_run(len, run);
            let mut k = 0;
            while k < count {
                table[start + k] = entry;
                k += 1;
            }
        }
        i += 1;
    }
    // All >9-bit white codes (1792..=2560), 1D extension (`000000001111`), and
    // EOL (`000000000...`) start with 7 leading zeros (slots 0..4).
    let mut s = 0;
    while s < 4 {
        assert!(table[s] == INVALID);
        table[s] = SUBTABLE;
        s += 1;
    }
    table
}

const fn build_white_ext() -> [u16; 32] {
    let mut table = [INVALID; 32];
    // 7 leading zeros + 2 more zeros (`00xxx` -> slots 0..8) => >=9 leading zeros (EOL).
    let mut s = 0;
    while s < 8 {
        table[s] = EOL;
        s += 1;
    }
    // 7 leading zeros + `01111` (slot 15) => `000000001111` (12-bit 1D uncompressed escape).
    table[15] = EXTENSION;

    let mut i = 0;
    while i < WHITE_ENTRIES.len() {
        let (run, data, len) = WHITE_ENTRIES[i];
        if len > 9 {
            assert!(len <= 12);
            let rem_len = len - 7;
            assert!((data >> rem_len) == 0);
            let shift = 5 - rem_len;
            let start = (data as usize) << shift;
            let count = 1usize << shift;
            let entry = pack_run(len, run);
            let mut k = 0;
            while k < count {
                assert!(table[start + k] == INVALID);
                table[start + k] = entry;
                k += 1;
            }
        }
        i += 1;
    }
    table
}

const fn build_black_main() -> [u16; 512] {
    let mut table = [INVALID; 512];
    let mut i = 0;
    while i < BLACK_ENTRIES.len() {
        let (run, data, len) = BLACK_ENTRIES[i];
        if len <= 9 {
            let shift = 9 - len;
            let start = (data as usize) << shift;
            let count = 1usize << shift;
            let entry = pack_run(len, run);
            let mut k = 0;
            while k < count {
                table[start + k] = entry;
                k += 1;
            }
        }
        i += 1;
    }
    // All >9-bit black codes, 1D extension, and EOL start with 4 leading zeros
    // (slots 0..32). Mark every unoccupied slot in 0..32 as SUBTABLE.
    let mut s = 0;
    while s < 32 {
        if table[s] == INVALID {
            table[s] = SUBTABLE;
        }
        s += 1;
    }
    table
}

const fn build_black_ext() -> [u16; 512] {
    let mut table = [INVALID; 512];
    // 4 leading zeros + 5 more zeros (`00000xxxx` -> slots 0..16) => >=9 leading zeros (EOL).
    let mut s = 0;
    while s < 16 {
        table[s] = EOL;
        s += 1;
    }
    // 4 leading zeros + `00001111x` (slots 30..32) => `000000001111` (12-bit 1D extension).
    table[30] = EXTENSION;
    table[31] = EXTENSION;

    let mut i = 0;
    while i < BLACK_ENTRIES.len() {
        let (run, data, len) = BLACK_ENTRIES[i];
        if len > 9 {
            assert!(len <= 13);
            let rem_len = len - 4;
            assert!((data >> rem_len) == 0);
            let shift = 9 - rem_len;
            let start = (data as usize) << shift;
            let count = 1usize << shift;
            let entry = pack_run(len, run);
            let mut k = 0;
            while k < count {
                assert!(table[start + k] == INVALID);
                table[start + k] = entry;
                k += 1;
            }
        }
        i += 1;
    }
    table
}

/// Primary 9-bit lookup table for white runs (`buf >> 55`).
pub(super) static WHITE_MAIN: [u16; 512] = build_white_main();
/// Secondary 5-bit lookup table for white codes starting with 7 zeros (`(buf >> 52) & 0x1F`).
pub(super) static WHITE_EXT: [u16; 32] = build_white_ext();
/// Primary 9-bit lookup table for black runs (`buf >> 55`).
pub(super) static BLACK_MAIN: [u16; 512] = build_black_main();
/// Secondary 9-bit lookup table for black codes starting with 4 zeros (`(buf >> 51) & 0x1FF`).
pub(super) static BLACK_EXT: [u16; 512] = build_black_ext();

/// Packed 2D mode table for codes starting with a `0` bit (`(buf >> 57) as usize`, 0..64).
///
/// Encoding: `(len << 4) | tag`
/// - `tag in 0..=6`: Vertical with `delta = (tag as i32) - 3` (all 6 non-zero deltas share one path!)
/// - `tag == 8`: Horizontal (`001`, len 3)
/// - `tag == 9`: Pass (`0001`, len 4)
/// - `tag == 10`: Extension (`0000001`, len 7)
/// - `tag == 11`: EOF / EOL (`0000000`, len 7)
pub(super) const MODE_HORIZONTAL: u8 = 8;
pub(super) const MODE_PASS: u8 = 9;
pub(super) const MODE_EXTENSION: u8 = 10;
pub(super) const MODE_EOF: u8 = 11;

const fn pack_mode(len: u8, tag: u8) -> u8 {
    (len << 4) | tag
}

const fn build_mode_lut() -> [u8; 64] {
    let mut table = [0u8; 64];
    let mut i = 0usize;
    while i < 64 {
        // Index `i` is the 7-bit prefix `0xxxxxx` (top bit is known 0).
        table[i] = if i >= 0b011_0000 {
            // `011xxxx` -> V(+1), len 3
            pack_mode(3, 4)
        } else if i >= 0b010_0000 {
            // `010xxxx` -> V(-1), len 3
            pack_mode(3, 2)
        } else if i >= 0b001_0000 {
            // `001xxxx` -> Horizontal, len 3
            pack_mode(3, MODE_HORIZONTAL)
        } else if i >= 0b000_1000 {
            // `0001xxx` -> Pass, len 4
            pack_mode(4, MODE_PASS)
        } else if i >= 0b000_0110 {
            // `000011x` -> V(+2), len 6
            pack_mode(6, 5)
        } else if i >= 0b000_0100 {
            // `000010x` -> V(-2), len 6
            pack_mode(6, 1)
        } else if i == 0b000_0011 {
            // `0000011` -> V(+3), len 7
            pack_mode(7, 6)
        } else if i == 0b000_0010 {
            // `0000010` -> V(-3), len 7
            pack_mode(7, 0)
        } else if i == 0b000_0001 {
            // `0000001` -> Extension, len 7
            pack_mode(7, MODE_EXTENSION)
        } else {
            // `0000000` -> EOF/EOL, len 7
            pack_mode(7, MODE_EOF)
        };
        i += 1;
    }
    table
}

/// 64-byte (single cache line) lookup table for all non-`V(0)` 2D modes.
pub(super) static MODE_LUT: [u8; 64] = build_mode_lut();

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maps::{black, white};

    #[test]
    fn table_entries_match_maps_bit_for_bit() {
        assert_eq!(WHITE_ENTRIES.len(), white::ENTRIES.len());
        for (&(run, data, len), &(m_run, m_bits)) in WHITE_ENTRIES.iter().zip(white::ENTRIES.iter())
        {
            assert_eq!((run, data, len), (m_run, m_bits.data, m_bits.len));
        }

        assert_eq!(BLACK_ENTRIES.len(), black::ENTRIES.len());
        for (&(run, data, len), &(m_run, m_bits)) in BLACK_ENTRIES.iter().zip(black::ENTRIES.iter())
        {
            assert_eq!((run, data, len), (m_run, m_bits.data, m_bits.len));
        }
    }
}
