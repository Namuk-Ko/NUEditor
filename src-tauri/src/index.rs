//! Builds the record-start offset index over a memory-mapped file.
//!
//! Quote-aware mode handles newlines inside quoted fields with a two-pass
//! scheme: each chunk is scanned in parallel assuming it starts outside quotes,
//! recording newline positions split by local quote parity. A sequential pass
//! then derives each chunk's true starting parity from the quote counts of the
//! chunks before it and keeps only newlines that fall outside quotes.

use memchr::{memchr2_iter, memchr_iter};
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const CHUNK: usize = 16 * 1024 * 1024;

struct ChunkScan {
    /// Newlines seen at even local quote parity.
    even: Vec<u64>,
    /// Newlines seen at odd local quote parity.
    odd: Vec<u64>,
    /// True if the chunk contains an odd number of quote characters.
    flips: bool,
}

fn scan_chunk(chunk: &[u8], base: u64, quote_aware: bool) -> ChunkScan {
    let mut even = Vec::new();
    let mut odd = Vec::new();
    let mut parity = false;
    if quote_aware {
        for i in memchr2_iter(b'\n', b'"', chunk) {
            if chunk[i] == b'"' {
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
    ChunkScan { even, odd, flips: parity }
}

pub struct RecordIndex {
    /// Byte offset where each record starts.
    pub starts: Vec<u64>,
    /// True if the file ends inside an open quote, a sign that a stray quote
    /// merged many lines into one record.
    pub unbalanced_quotes: bool,
}

/// Builds the record index. `first` is the offset of the first record
/// (non-zero when the file has a BOM). Returns `None` if `cancel` was set.
pub fn build_record_starts(
    data: &[u8],
    first: usize,
    quote_aware: bool,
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
                return ChunkScan { even: Vec::new(), odd: Vec::new(), flips: false };
            }
            let scan = scan_chunk(chunk, (first + i * CHUNK) as u64, quote_aware);
            progress.fetch_add(chunk.len() as u64, Ordering::Relaxed);
            scan
        })
        .collect();
    if cancel.load(Ordering::Relaxed) {
        return None;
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
        build_record_starts(data, first, quote_aware, &AtomicU64::new(0), &AtomicBool::new(false))
            .unwrap()
    }

    fn starts(data: &[u8], quote_aware: bool) -> Vec<u64> {
        build(data, 0, quote_aware).starts
    }

    #[test]
    fn stray_quote_is_flagged() {
        assert!(build(b"id,size\n1,5\" screen\n2,x\n", 0, true).unbalanced_quotes);
        assert!(!build(b"1,\"a\nb\"\n2,x\n", 0, true).unbalanced_quotes);
    }

    #[test]
    fn cancelled_build_returns_none() {
        let got = build_record_starts(b"a\nb", 0, true, &AtomicU64::new(0), &AtomicBool::new(true));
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
        build_record_starts(b"abc\ndef", 0, true, &progress, &AtomicBool::new(false));
        assert_eq!(progress.load(Ordering::Relaxed), 7);
    }
}
