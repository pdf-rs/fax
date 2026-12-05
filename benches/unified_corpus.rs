//! Decode throughput over the real CCITT corpus in `test-files/`.
//!
//! No benchmark framework and no extra dependencies (`harness = false`), so it
//! builds on the crate MSRV with the normal dependency graph:
//!
//! ```text
//! cargo bench --bench unified_corpus
//! cargo bench --bench unified_corpus -- /path/to/test-files
//! FAX_BENCH_CORPUS=/path/to/test-files cargo bench --bench unified_corpus
//! ```
//!
//! Corpus: every `test-files/errors/*_0-w<width>.raw` Group 4 strip and every
//! `test-files/files/*.fax` stream, with dimensions taken from
//! `test-files/reference-hashes.tsv`. Each stream is decoded four ways:
//!
//! * `decode_slice`: in-memory slice API (`Decoder::from_slice`), transitions only
//! * `Decoder::from_slice` + `pack_row`: slice API with 1-bit packed rows
//! * `decode`: iterator API over a slice, transitions only
//! * `Decoder::new` + `pack_row`: iterator API with 1-bit packed rows
//!
//! The two `pack_row` variants are what a PDF or TIFF consumer actually pays.
//! Bit-exactness of these streams against libtiff is covered by
//! `tests/external_corpus.rs`; this binary only measures time, and asserts that
//! all four entry points agree on the number of rows.
//!
//! Scope: Group 4 strips only. Container parsing (TIFF/PDF) and the smaller
//! synthetic G3/RLE fixtures are deliberately left out, so the numbers are
//! decoder time and nothing else. The `s/i` column is `decode_slice` divided by
//! `decode` for that stream: the gain from 64-bit slice refills alone.
//!
//! A sample repeats the decode until it has run for at least 5 ms, so the
//! numbers are per-decode averages and not timer noise; the best of five
//! samples is reported.

use fax::decoder::DecodeStatus;
use fax::unified::{decode, decode_slice, DecodeOptions, Decoder, EncodingMode};
use std::convert::Infallible;
use std::env;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Timed runs per stream and entry point; the fastest one is reported.
const SAMPLES: usize = 5;

/// Minimum wall time per sample. A sample keeps repeating the decode until it
/// reaches this, so a 40-row strip is averaged over thousands of runs instead
/// of being lost in timer resolution.
const MIN_SAMPLE: Duration = Duration::from_millis(5);

struct Fixture {
    name: String,
    width: u32,
    height: u32,
    data: Vec<u8>,
}

fn corpus_root() -> PathBuf {
    if let Some(dir) = env::var_os("FAX_BENCH_CORPUS") {
        return PathBuf::from(dir);
    }
    if let Some(dir) = env::args().skip(1).find(|arg| !arg.starts_with('-')) {
        return PathBuf::from(dir);
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("test-files")
}

/// `(dir, id) -> (width, height)` from `reference-hashes.tsv`.
fn load_dimensions(root: &Path) -> Vec<(String, String, u32, u32)> {
    let path = root.join("reference-hashes.tsv");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read {}: {}", path.display(), err));
    let mut out = Vec::new();
    for line in text.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        assert_eq!(fields.len(), 5, "bad reference-hashes.tsv line: {:?}", line);
        out.push((
            fields[1].to_string(),
            fields[0].to_string(),
            fields[2].parse().expect("width"),
            fields[3].parse().expect("height"),
        ));
    }
    out
}

fn load_corpus(root: &Path) -> Vec<Fixture> {
    let dims = load_dimensions(root);
    let find = |dir: &str, id: &str| -> Option<(u32, u32)> {
        dims.iter()
            .find(|(d, i, _, _)| d == dir && i == id)
            .map(|(_, _, w, h)| (*w, *h))
    };

    let mut fixtures = Vec::new();

    // test-files/errors/<id>_0-w<width>.raw: real Group 4 scans.
    let errors = root.join("errors");
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&errors)
        .unwrap_or_else(|err| panic!("read {}: {}", errors.display(), err))
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "raw"))
        .collect();
    entries.sort();
    for path in entries {
        let stem = path.file_stem().unwrap().to_string_lossy().to_string();
        let id = stem.split('_').next().unwrap_or(&stem).to_string();
        if let Some((width, height)) = find("errors", &id) {
            fixtures.push(Fixture {
                name: format!("errors/{}", stem),
                width,
                height,
                data: std::fs::read(&path).unwrap(),
            });
        }
    }

    // test-files/files/*.fax: upstream raw streams (65.fax is a real page).
    let files = root.join("files");
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&files)
        .unwrap_or_else(|err| panic!("read {}: {}", files.display(), err))
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "fax"))
        .collect();
    entries.sort();
    for path in entries {
        let stem = path.file_stem().unwrap().to_string_lossy().to_string();
        if let Some((width, height)) = find("files", &stem) {
            fixtures.push(Fixture {
                name: format!("files/{}.fax", stem),
                width,
                height,
                data: std::fs::read(&path).unwrap(),
            });
        }
    }

    assert!(
        !fixtures.is_empty(),
        "no corpus fixtures found under {}",
        root.display()
    );
    fixtures
}

fn options(fixture: &Fixture) -> DecodeOptions {
    DecodeOptions::new(EncodingMode::Group4, fixture.width, Some(fixture.height))
}

/// Per-decode time: the fastest of `SAMPLES` samples, where each sample
/// repeats `run` until it has taken at least [`MIN_SAMPLE`].
fn timed<F: FnMut()>(mut run: F) -> Duration {
    let mut best = Duration::MAX;
    for _ in 0..SAMPLES {
        let start = Instant::now();
        let mut iterations = 0u32;
        loop {
            run();
            iterations += 1;
            if start.elapsed() >= MIN_SAMPLE {
                break;
            }
        }
        let per_iteration = start.elapsed() / iterations;
        if per_iteration < best {
            best = per_iteration;
        }
    }
    best
}

fn rows_decode_slice(data: &[u8], opts: &DecodeOptions) -> u32 {
    let mut rows = 0u32;
    decode_slice(data, opts.clone(), |_| rows += 1).expect("decode_slice");
    rows
}

fn rows_decoder_slice(data: &[u8], opts: &DecodeOptions) -> u32 {
    let row_bytes = ((opts.columns as usize) + 7) / 8;
    let mut packed = vec![0u8; row_bytes.max(1)];
    let mut rows = 0u32;
    let mut dec = Decoder::from_slice(data, opts.clone()).expect("Decoder::from_slice");
    while let DecodeStatus::Incomplete = dec.advance().expect("advance") {
        dec.pack_row(&mut packed);
        rows += 1;
    }
    rows
}

fn rows_decode_iter(data: &[u8], opts: &DecodeOptions) -> u32 {
    let mut rows = 0u32;
    decode(data.iter().copied(), opts.clone(), |_| rows += 1).expect("decode");
    rows
}

fn rows_decoder_iter(data: &[u8], opts: &DecodeOptions) -> u32 {
    let row_bytes = ((opts.columns as usize) + 7) / 8;
    let mut packed = vec![0u8; row_bytes.max(1)];
    let mut rows = 0u32;
    let reader = data.iter().copied().map(Ok::<u8, Infallible>);
    let mut dec = Decoder::new(reader, opts.clone()).expect("Decoder::new");
    while let DecodeStatus::Incomplete = dec.advance().expect("advance") {
        dec.pack_row(&mut packed);
        rows += 1;
    }
    rows
}

fn main() {
    let root = corpus_root();
    let fixtures = load_corpus(&root);

    let total_bytes: usize = fixtures.iter().map(|f| f.data.len()).sum();
    println!(
        "fax unified decode benchmark: {} streams, {:.1} KiB compressed, best of {}",
        fixtures.len(),
        total_bytes as f64 / 1024.0,
        SAMPLES
    );
    println!(
        "{:<28} {:>11} {:>8} {:>10} {:>11} {:>10} {:>11} {:>7}",
        "stream", "w x h", "KiB", "slice us", "slice+pack", "iter us", "iter+pack", "s/i"
    );

    let mut totals = [Duration::ZERO; 4];
    let mut total_pixels = 0u64;
    let mut total_rows = 0u64;

    for fixture in &fixtures {
        let opts = options(fixture);
        let data = &fixture.data;

        // One checked pass: all entry points must agree on the row count.
        let expected = rows_decode_slice(data, &opts);
        assert_eq!(
            rows_decoder_slice(data, &opts),
            expected,
            "{}",
            fixture.name
        );
        assert_eq!(rows_decode_iter(data, &opts), expected, "{}", fixture.name);
        assert_eq!(rows_decoder_iter(data, &opts), expected, "{}", fixture.name);
        assert!(expected > 0, "{} decoded no rows", fixture.name);

        let slice = timed(|| {
            rows_decode_slice(data, &opts);
        });
        let slice_pack = timed(|| {
            rows_decoder_slice(data, &opts);
        });
        let iter = timed(|| {
            rows_decode_iter(data, &opts);
        });
        let iter_pack = timed(|| {
            rows_decoder_iter(data, &opts);
        });

        totals[0] += slice;
        totals[1] += slice_pack;
        totals[2] += iter;
        totals[3] += iter_pack;
        total_pixels += u64::from(fixture.width) * u64::from(expected);
        total_rows += u64::from(expected);

        println!(
            "{:<28} {:>11} {:>8.1} {:>10} {:>11} {:>10} {:>11} {:>7.2}",
            fixture.name,
            format!("{}x{}", fixture.width, fixture.height),
            data.len() as f64 / 1024.0,
            micros(slice),
            micros(slice_pack),
            micros(iter),
            micros(iter_pack),
            slice.as_secs_f64() / iter.as_secs_f64(),
        );
    }

    println!();
    println!(
        "corpus total: {} rows, {} pixels, {:.1} KiB compressed",
        total_rows,
        total_pixels,
        total_bytes as f64 / 1024.0
    );
    let labels = [
        "decode_slice",
        "Decoder::from_slice + pack_row",
        "decode (iterator)",
        "Decoder::new + pack_row",
    ];
    for (label, total) in labels.iter().zip(totals.iter()) {
        let secs = total.as_secs_f64();
        let throughput = total_pixels as f64 / secs / 1e9;
        let byte_rate = total_bytes as f64 / secs / (1024.0 * 1024.0);
        let mut line = String::new();
        let _ = write!(
            line,
            "{:<31} {:>10} total  {:>7.2} Gpx/s  {:>6.1} MiB/s",
            label,
            micros(*total),
            throughput,
            byte_rate,
        );
        println!("{}", line);
    }
}

/// Format one per-decode duration: 2 decimals below 10 us, integer below 1 ms.
fn micros(duration: Duration) -> String {
    let us = duration.as_secs_f64() * 1e6;
    if us >= 1000.0 {
        format!("{:.2}ms", us / 1000.0)
    } else if us >= 10.0 {
        format!("{:.0}us", us)
    } else {
        format!("{:.2}us", us)
    }
}
