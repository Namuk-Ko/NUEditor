//! Builds the record-start offset index over a memory-mapped file.
//!
//! Quote-aware mode handles newlines inside quoted fields with a two-pass
//! scheme: each chunk is scanned in parallel assuming it starts outside quotes,
//! recording newline positions split by local quote parity. A sequential pass
//! then derives each chunk's true starting parity from the quote counts of the
//! chunks before it and keeps only newlines that fall outside quotes.
//!
//! Counting quotes is only right if every quoted field starts and ends next to
//! a delimiter or a line end. If one does not, as in `5" pipe`, the file is
//! scanned again from start to end the way cells are read.

use memchr::{memchr, memchr2, memchr2_iter, memchr_iter};
use rayon::prelude::*;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const CHUNK: usize = 16 * 1024 * 1024;

struct ChunkScan {
    /// Newlines seen at even local quote parity.
    even: Vec<u64>,
    /// Newlines seen at odd local quote parity.
    odd: Vec<u64>,
    /// True if the chunk contains an odd number of quote characters.
    flips: bool,
    /// Whether some quote is in the middle of a field, by the parity the
    /// chunk starts with.
    stray: [bool; 2],
}

/// Scans `data[range]`; the bytes around it tell whether its quotes are stray.
fn scan_chunk(data: &[u8], first: usize, range: Range<usize>, quote_aware: bool, delim: &[u8]) -> ChunkScan {
    let (chunk, base) = (&data[range.clone()], range.start as u64);
    let opens = |p: usize| p == first || matches!(data[p - 1], b'\n' | b'"') || data[first..p].ends_with(delim);
    let closes = |p: usize| match data.get(p + 1) {
        None | Some(b'\n' | b'\r' | b'"') => true,
        Some(_) => data[p + 1..].starts_with(delim),
    };
    let mut stray = [false; 2];
    let mut even = Vec::new();
    let mut odd = Vec::new();
    let mut parity = false;
    if quote_aware {
        for i in memchr2_iter(b'\n', b'"', chunk) {
            if chunk[i] == b'"' {
                let p = range.start + i;
                stray[usize::from(parity)] |= !opens(p);
                stray[usize::from(!parity)] |= !closes(p);
                parity = !parity;
            } else if parity {
                odd.push(base + i as u64);
            } else {
                even.push(base + i as u64);
            }
        }
    } else {
        even.extend(memchr_iter(b'\n', chunk).map(|i| base + i as u64));
    }
    ChunkScan { even, odd, flips: parity, stray }
}

/// Record starts of a file with stray quotes: a quote only opens a field at its
/// start, as in `parse`. Returns `None` if `cancel` was set.
fn scan_fields(data: &[u8], first: usize, delim: &[u8], progress: &AtomicU64, cancel: &AtomicBool) -> Option<RecordIndex> {
    let mut starts = vec![first as u64];
    let mut merged = false;
    let mut told = first;
    let mut at = first;
    // Outside quotes here; `at` moves past each line end and quoted field.
    while let Some(p) = memchr2(b'\n', b'"', &data[at..]).map(|p| at + p) {
        if p - told >= CHUNK {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            progress.store((p - first) as u64, Ordering::Relaxed);
            told = p;
        }
        at = p + 1;
        if data[p] == b'\n' {
            if at < data.len() {
                starts.push(at as u64);
            }
            continue;
        }
        let start = starts[starts.len() - 1] as usize;
        if p != start && !data[start..p].ends_with(delim) {
            continue;
        }
        loop {
            let Some(q) = memchr(b'"', &data[at..]).map(|q| at + q) else {
                return Some(RecordIndex { starts, unbalanced_quotes: true });
            };
            at = q + 1;
            if data.get(at) != Some(&b'"') {
                break;
            }
            at += 1;
        }
        // Text after a field of several lines: its first quote was hardly meant
        // to open one.
        let ends = matches!(data.get(at), None | Some(b'\n' | b'\r')) || data[at..].starts_with(delim);
        merged |= !ends && memchr(b'\n', &data[p..at]).is_some();
    }
    Some(RecordIndex { starts, unbalanced_quotes: merged })
}

pub struct RecordIndex {
    /// Byte offset where each record starts.
    pub starts: Vec<u64>,
    /// True if the file ends inside an open quote or one was closed in the
    /// middle of a field further down, signs that a stray quote merged lines
    /// into one record.
    pub unbalanced_quotes: bool,
}

/// Builds the record index. `first` is the offset of the first record
/// (non-zero when the file has a BOM), and `delim` the delimiter, which tells
/// where fields start. Returns `None` if `cancel` was set.
pub fn build_record_starts(
    data: &[u8],
    first: usize,
    quote_aware: bool,
    delim: &[u8],
    progress: &AtomicU64,
    cancel: &AtomicBool,
) -> Option<RecordIndex> {
    if first >= data.len() {
        return Some(RecordIndex { starts: Vec::new(), unbalanced_quotes: false });
    }
    let body = &data[first..];
    let scans: Vec<ChunkScan> = body
        .par_chunks(CHUNK)
        .enumerate()
        .map(|(i, chunk)| {
            if cancel.load(Ordering::Relaxed) {
                return ChunkScan { even: Vec::new(), odd: Vec::new(), flips: false, stray: [false; 2] };
            }
            let start = first + i * CHUNK;
            let scan = scan_chunk(data, first, start..start + chunk.len(), quote_aware, delim);
            progress.fetch_add(chunk.len() as u64, Ordering::Relaxed);
            scan
        })
        .collect();
    if cancel.load(Ordering::Relaxed) {
        return None;
    }

    let mut inside = false;
    let stray = scans.iter().any(|s| {
        let stray = s.stray[usize::from(inside)];
        inside ^= s.flips;
        stray
    });
    if stray {
        drop(scans);
        progress.store(0, Ordering::Relaxed);
        return scan_fields(data, first, delim, progress, cancel);
    }

    let len = data.len() as u64;
    let mut in_quote = false;
    let mut starts = Vec::with_capacity(1 + scans.iter().map(|s| s.even.len()).sum::<usize>());
    starts.push(first as u64);
    for scan in scans {
        // A newline is a record boundary when the global parity is even:
        // global = chunk start parity XOR local parity.
        let boundaries = if in_quote { &scan.odd } else { &scan.even };
        starts.extend(boundaries.iter().map(|p| p + 1).filter(|&s| s < len));
        in_quote ^= scan.flips;
    }
    Some(RecordIndex { starts, unbalanced_quotes: in_quote })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(data: &[u8], first: usize, quote_aware: bool) -> RecordIndex {
        build_record_starts(data, first, quote_aware, b",", &AtomicU64::new(0), &AtomicBool::new(false))
            .unwrap()
    }

    fn starts(data: &[u8], quote_aware: bool) -> Vec<u64> {
        build(data, 0, quote_aware).starts
    }

    #[test]
    fn a_quote_in_the_middle_of_a_field_is_text() {
        let lines = b"id,size\n1,5\" pipe\n2,x\n3,6\" a \"b\"\n4,\"q\n\"\"r\"\n5,\"\"\n";
        let got = build(lines, 0, true);
        assert_eq!((got.starts, got.unbalanced_quotes), (vec![0, 8, 18, 22, 33, 43], false));
    }

    #[test]
    fn an_open_quote_is_flagged() {
        // Never closed, and closed in the middle of a later field.
        assert!(build(b"1,\"open\n2,x\n", 0, true).unbalanced_quotes);
        let got = build(b"1,\"open\n2,5\" pipe\n3,x\n", 0, true);
        assert_eq!((got.starts, got.unbalanced_quotes), (vec![0, 18], true));
        assert!(!build(b"1,\"a\nb\"\n2,x\n", 0, true).unbalanced_quotes);
        assert!(!build(b"1,\"a\"b\n2,x\n", 0, true).unbalanced_quotes);
    }

    /// Splits like `parse` does, byte by byte.
    fn slow_starts(data: &[u8]) -> Vec<u64> {
        let (mut starts, mut field, mut quoted) = (vec![0], 0, false);
        let mut i = 0;
        while i < data.len() {
            match data[i] {
                b'"' if quoted && data.get(i + 1) == Some(&b'"') => i += 1,
                b'"' if quoted => quoted = false,
                b'"' if i == field => quoted = true,
                b',' if !quoted => field = i + 1,
                b'\n' if !quoted => {
                    field = i + 1;
                    starts.push(field as u64);
                }
                _ => {}
            }
            i += 1;
        }
        starts.retain(|&s| (s as usize) < data.len());
        starts
    }

    #[test]
    fn any_mix_of_quotes_splits_like_the_parser() {
        let mut seed = 7u64;
        for _ in 0..200_000 {
            let data: Vec<u8> = (0..12)
                .map(|_| {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    b"a,\"\"\n"[(seed >> 40) as usize % 5]
                })
                .collect();
            assert_eq!(starts(&data, true), slow_starts(&data), "{:?}", String::from_utf8_lossy(&data));
        }
    }

    #[test]
    fn stray_quotes_are_seen_across_chunks() {
        // The quote starts the second chunk, in the middle of a field.
        let mut data = vec![b'x'; CHUNK];
        data[CHUNK - 3] = b'\n';
        data.extend_from_slice(b"\" pipe\n1\" pipe\nz");
        let c = CHUNK as u64;
        assert_eq!(starts(&data, true), vec![0, c - 2, c + 7, c + 15]);
    }

    #[test]
    fn cancelled_build_returns_none() {
        let got = build_record_starts(b"a\nb", 0, true, b",", &AtomicU64::new(0), &AtomicBool::new(true));
        assert!(got.is_none());
    }

    #[test]
    fn empty_file_has_no_records() {
        assert!(starts(b"", true).is_empty());
    }

    #[test]
    fn simple_lines() {
        assert_eq!(starts(b"a,b\nc,d\ne,f", true), vec![0, 4, 8]);
    }

    #[test]
    fn trailing_newline_adds_no_empty_record() {
        assert_eq!(starts(b"a\nb\n", true), vec![0, 2]);
    }

    #[test]
    fn newline_inside_quotes_is_not_a_boundary() {
        let data = b"id,text\n1,\"line1\nline2\"\n2,x\n";
        assert_eq!(starts(data, true), vec![0, 8, 24]);
    }

    #[test]
    fn escaped_quotes_keep_parity() {
        let data = b"1,\"say \"\"hi\"\"\nok\"\n2,y";
        assert_eq!(starts(data, true), vec![0, 18]);
    }

    #[test]
    fn quote_unaware_splits_every_newline() {
        let data = b"1,\"a\nb\"\n2";
        assert_eq!(starts(data, false), vec![0, 5, 8]);
    }

    #[test]
    fn bom_offset_is_first_start() {
        let data = b"\xEF\xBB\xBFa\nb";
        assert_eq!(build(data, 3, true).starts, vec![3, 5]);
    }

    #[test]
    fn quoted_newline_spanning_chunk_boundary() {
        // Place an open quote just before a chunk boundary and the closing
        // quote after it, so the parity must carry across chunks.
        let mut data = vec![b'x'; CHUNK - 3];
        data.extend_from_slice(b"\n\"a\nb\"\nz");
        let got = starts(&data, true);
        let open = (CHUNK - 2) as u64;
        assert_eq!(got, vec![0, open, open + 6]);
    }

    #[test]
    fn progress_reaches_body_length() {
        let progress = AtomicU64::new(0);
        build_record_starts(b"abc\ndef", 0, true, b",", &progress, &AtomicBool::new(false));
        assert_eq!(progress.load(Ordering::Relaxed), 7);
    }
}
