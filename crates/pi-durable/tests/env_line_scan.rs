//! Port of `test/env-line-scan.test.ts`.

use pi_durable::env::{LineScanner, StreamDecoder};

fn random(seed: u32) -> impl FnMut() -> f64 {
    let mut state = seed;
    move || {
        state = state.wrapping_add(0x6d2b79f5);
        let mut t = state;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        f64::from(t ^ (t >> 14)) / 4294967296.0
    }
}

// Newlines, ASCII, a byte-order mark, valid multi-byte sequences, and bytes that form invalid or truncated sequences.
const PIECES: &[&[u8]] = &[
    &[0x0a],
    &[0x0a],
    &[0x61],
    &[0x62, 0x63],
    &[0xef, 0xbb, 0xbf],
    &[0xc3, 0xa9],
    &[0xe2, 0x82, 0xac],
    &[0xf0, 0x9f, 0x98, 0x80],
    &[0xe2, 0x82],
    &[0xff],
    &[0x80],
    &[0xf0, 0x9f],
    &[0x0d, 0x0a],
];

fn random_file(next: &mut impl FnMut() -> f64) -> Vec<u8> {
    let mut bytes = Vec::new();
    let pieces = (next() * 60.0) as usize;
    for _ in 0..pieces {
        bytes.extend_from_slice(PIECES[(next() * PIECES.len() as f64) as usize]);
    }
    bytes
}

/// `new TextDecoder().decode(bytes)`: lossy UTF-8 without a leading byte-order mark.
fn decode_whole(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes).into_owned();
    match text.strip_prefix('\u{feff}') {
        Some(rest) if bytes.starts_with(&[0xef, 0xbb, 0xbf]) => rest.to_owned(),
        _ => text,
    }
}

// "keeps a U+FEFF that does not start the stream"
#[test]
fn stream_decoder_keeps_a_feff_that_does_not_start_the_stream() {
    let bytes = [0xe2u8, 0x82, 0xef, 0xbb, 0xbf, 0x61];
    let mut decoder = StreamDecoder::new();
    let mut text = String::new();
    for byte in bytes {
        text.push_str(&decoder.decode(&[byte]));
    }
    text.push_str(&decoder.finish());
    assert_eq!(text, decode_whole(&bytes));
    assert_eq!(text, "\u{fffd}\u{feff}a");
}

// "decodes any chunking like decoding the whole stream"
#[test]
fn stream_decoder_decodes_any_chunking_like_the_whole_stream() {
    for seed in 1..=5000u32 {
        let mut next = random(seed);
        let bytes = random_file(&mut next);
        let mut decoder = StreamDecoder::new();
        let mut text = String::new();
        let mut offset = 0;
        while offset < bytes.len() {
            let size = 1 + (next() * 7.0) as usize;
            let end = (offset + size).min(bytes.len());
            text.push_str(&decoder.decode(&bytes[offset..end]));
            offset = end;
        }
        text.push_str(&decoder.finish());
        assert_eq!(text, decode_whole(&bytes), "seed {seed}");
    }
}

// "agrees with decoding and splitting the whole file"
#[test]
fn line_scanner_agrees_with_decoding_and_splitting_the_whole_file() {
    for seed in 1..=5000u32 {
        let mut next = random(seed);
        let file = random_file(&mut next);
        let decoded = decode_whole(&file);
        let lines: Vec<&str> = decoded.split('\n').collect();
        let start_line = (next() * (lines.len() + 2) as f64) as usize;
        let end_line = if next() < 0.3 {
            None
        } else {
            Some(start_line + 1 + (next() * (lines.len() + 1) as f64) as usize)
        };
        let mut scanner =
            LineScanner::new(start_line as u64, end_line.map(|end| end as u64)).unwrap();
        let mut offset = 0;
        while offset < file.len() {
            let size = 1 + (next() * 7.0) as usize;
            let end = (offset + size).min(file.len());
            scanner.push(&file[offset..end]);
            offset = end;
        }
        let scan = scanner.finish();
        let message = format!("seed {seed}");
        assert_eq!(scan.newlines as usize, lines.len() - 1, "{message}");
        let selected: Vec<&str> = if start_line < lines.len() {
            lines[start_line..end_line.map_or(lines.len(), |end| end.min(lines.len()))].to_vec()
        } else {
            Vec::new()
        };
        let decode = |from: u64, to: u64| {
            let slice = &file[from as usize..to as usize];
            if from > 0 {
                String::from_utf8_lossy(slice).into_owned()
            } else {
                decode_whole(slice)
            }
        };
        assert_eq!(
            decode(scan.start, scan.end),
            selected.join("\n"),
            "{message}"
        );
        assert_eq!(
            scan.selected_bytes as usize,
            selected.join("\n").len(),
            "{message}"
        );
        if start_line < lines.len() {
            assert_eq!(
                decode(scan.start, scan.first_line_end),
                lines[start_line],
                "{message}"
            );
            assert_eq!(
                scan.first_line_bytes as usize,
                lines[start_line].len(),
                "{message}"
            );
            let last_line = end_line.unwrap_or(usize::MAX).min(lines.len()) - 1;
            let last_end = if last_line + 1 < lines.len() {
                scan.last_line_start as usize
                    + file[scan.last_line_start as usize..]
                        .iter()
                        .position(|&b| b == 0x0a)
                        .unwrap()
            } else {
                file.len()
            };
            assert_eq!(
                decode(scan.last_line_start, last_end as u64),
                lines[last_line],
                "{message}"
            );
        } else {
            assert_eq!(
                (scan.start, scan.end, scan.selected_bytes),
                (file.len() as u64, file.len() as u64, 0),
                "{message}"
            );
        }
    }
}

// "rejects empty or invalid ranges" (negative and fractional lines cannot be expressed with u64)
#[test]
fn line_scanner_rejects_empty_ranges() {
    assert!(LineScanner::new(2, Some(2)).is_err());
    assert!(LineScanner::new(3, Some(1)).is_err());
}
