//! An opened file: memory map plus record index. Row reads and searches go
//! straight to the mapped bytes, so memory use tracks the index, not the file.

use crate::delimiter::{self, Verdict};
use crate::{index, parse, text};
use encoding_rs::Encoding;
use memchr::memmem;
use memmap2::Mmap;
use rayon::prelude::*;
use std::fs::File;
use std::sync::atomic::{AtomicBool, AtomicU64};

/// Records longer than this are cut before parsing, so a broken quote that
/// swallows the rest of the file cannot stall the UI.
const MAX_RECORD_BYTES: usize = 1 << 20;
const SEARCH_WINDOW: usize = 16 * 1024 * 1024;

/// Total decoded characters returned per row, so a very wide row cannot
/// produce a multi-megabyte response.
const ROW_CHAR_BUDGET: usize = 32_000;

pub struct Document {
    mmap: Option<Mmap>,
    starts: Vec<u64>,
    delim: parse::Delim,
    pub quote_aware: bool,
    pub enc: &'static Encoding,
    /// Quote-aware indexing looks wrong: the file ends inside a quote or a
    /// record is longer than `MAX_RECORD_BYTES`.
    pub suspect_quotes: bool,
}

impl Document {
    pub fn open(
        path: &str,
        quote_aware: bool,
        progress: &AtomicU64,
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("cannot open file: {e}"))?;
        let len = file.metadata().map_err(|e| e.to_string())?.len();
        // Mapping a zero-length file fails on Windows, so skip it.
        let mmap = if len == 0 {
            None
        } else {
            // SAFETY: the file is opened read-only. If another process
            // truncates it while mapped, reads may fault; this is the same
            // trade-off every mmap-based viewer makes.
            Some(unsafe { Mmap::map(&file) }.map_err(|e| format!("cannot map file: {e}"))?)
        };
        let data: &[u8] = mmap.as_deref().unwrap_or(&[]);
        let (enc, bom) = text::detect(data)?;
        let index = index::build_record_starts(data, bom, quote_aware, progress, cancel)
            .ok_or("cancelled")?;
        let starts = index.starts;
        let max_gap = starts
            .windows(2)
            .map(|w| w[1] - w[0])
            .chain(starts.last().map(|&s| data.len() as u64 - s))
            .max()
            .unwrap_or(0);
        let suspect_quotes =
            quote_aware && (index.unbalanced_quotes || max_gap > MAX_RECORD_BYTES as u64);
        let delim = starts
            .first()
            .map(|&s| {
                let end = data.len().min(s as usize + 64 * 1024);
                let head = &data[s as usize..end];
                let first = head.split(|&b| b == b'\n').next().unwrap_or(head);
                parse::detect_delimiter(first)
            })
            .unwrap_or(b',');
        let delim = parse::Delim::new(&[delim], enc == encoding_rs::EUC_KR);
        Ok(Self { mmap, starts, delim, quote_aware, enc, suspect_quotes })
    }

    /// Replaces the detected delimiter. Rows do not depend on it, so the index
    /// stays valid.
    pub fn set_delimiter(&mut self, text: &str) -> Result<(), String> {
        let (bytes, _, unmappable) = self.enc.encode(text);
        if text.is_empty() || text.contains(['"', '\n', '\r']) {
            return Err("unsupported delimiter".into());
        }
        if unmappable {
            return Err(format!("the delimiter does not exist in {}", self.enc.name()));
        }
        self.delim = parse::Delim::new(&bytes, self.enc == encoding_rs::EUC_KR);
        Ok(())
    }

    pub fn delimiter(&self) -> String {
        text::decode(self.enc, self.delim.bytes())
    }

    /// Whether the delimiter in use fits the first rows of the file.
    pub fn check_delimiter(&self) -> Verdict {
        let mut budget = 1 << 20;
        let mut rows = Vec::new();
        for i in 0..self.row_count().min(300) {
            let rec = self.record(i);
            if rec.len() > budget || rows.len() == 200 {
                break;
            }
            budget -= rec.len();
            if !rec.is_empty() {
                rows.push(rec);
            }
        }
        delimiter::check(&rows, &self.delim, self.quote_aware, self.enc)
    }

    pub(crate) fn data(&self) -> &[u8] {
        self.mmap.as_deref().unwrap_or(&[])
    }

    pub fn row_count(&self) -> usize {
        self.starts.len()
    }

    /// Row `i` cut to `MAX_RECORD_BYTES`, for reading and searching.
    pub(crate) fn record(&self, i: usize) -> &[u8] {
        let rec = self.bytes_of(i);
        parse::trim_eol(&rec[..rec.len().min(MAX_RECORD_BYTES)])
    }

    /// Row `i` however long it is, for saving.
    pub(crate) fn full_record(&self, i: usize) -> &[u8] {
        parse::trim_eol(self.bytes_of(i))
    }

    /// Bytes of row `i` in the file, without touching the file.
    pub(crate) fn record_len(&self, i: usize) -> usize {
        let end = self.starts.get(i + 1).map_or(self.data().len(), |&e| e as usize);
        end - self.starts[i] as usize
    }

    /// Whether the file starts with a byte order mark.
    pub fn has_bom(&self) -> bool {
        self.data().starts_with(b"\xEF\xBB\xBF")
    }

    fn bytes_of(&self, i: usize) -> &[u8] {
        let data = self.data();
        let end = self.starts.get(i + 1).map_or(data.len(), |&e| e as usize);
        &data[self.starts[i] as usize..end]
    }

    pub(crate) fn cell_spans<'a>(&'a self, rec: &'a [u8]) -> impl Iterator<Item = (usize, usize)> + 'a {
        parse::spans(rec, &self.delim, self.quote_aware)
    }

    /// Whether the first row ends with CRLF.
    pub(crate) fn uses_crlf(&self) -> bool {
        !self.starts.is_empty() && self.bytes_of(0).ends_with(b"\r\n")
    }

    /// Returns decoded cells for rows `[start, start + count)`, clipped to the
    /// file. Each cell is cut to `max_chars` characters for display.
    pub fn rows(&self, start: usize, count: usize, max_chars: usize) -> Vec<Vec<String>> {
        let end = self.row_count().min(start.saturating_add(count));
        (start.min(end)..end).map(|i| self.display_cells(i, max_chars)).collect()
    }

    /// Display cells for each listed file row (a filter/sort result).
    pub fn rows_at(&self, ids: &[u32], max_chars: usize) -> Vec<Vec<String>> {
        ids.iter().map(|&i| self.display_cells(i as usize, max_chars)).collect()
    }

    fn display_cells(&self, i: usize, max_chars: usize) -> Vec<String> {
        let mut budget = ROW_CHAR_BUDGET;
        let mut cells = Vec::new();
        for cell in parse::split_record(self.record(i), &self.delim, self.quote_aware) {
            if budget == 0 {
                cells.push("...".to_string());
                break;
            }
            let s = truncate(text::decode(self.enc, &cell), max_chars.min(budget));
            budget = budget.saturating_sub(s.chars().count().max(1));
            cells.push(s);
        }
        cells
    }

    /// Every cell of row `i`, fully decoded with no display cut, for copying.
    pub fn full_cells(&self, i: usize) -> Vec<String> {
        parse::split_record(self.record(i), &self.delim, self.quote_aware)
            .iter()
            .map(|c| text::decode(self.enc, c))
            .collect()
    }

    /// Raw bytes of cell `col` in row `i` (quotes included), borrowed from the
    /// map; `None` if the row has fewer cells.
    pub(crate) fn cell_raw(&self, i: usize, col: usize) -> Option<&[u8]> {
        parse::nth_cell(self.record(i), &self.delim, self.quote_aware, col)
    }

    /// Finds the first position at or after `from` in `view` (a list of file
    /// rows, e.g. a filter result) whose row contains `query`, wrapping.
    pub fn find_in_view(&self, query: &str, view: &[u32], from: usize) -> Option<usize> {
        if query.is_empty() || view.is_empty() {
            return None;
        }
        let needle = text::encode(self.enc, query);
        let finder = memmem::Finder::new(&needle);
        let verify = self.enc != encoding_rs::UTF_8;
        let matches = |r: &u32| {
            let rec = self.record(*r as usize);
            finder.find(rec).is_some() && (!verify || text::decode(self.enc, rec).contains(query))
        };
        let from = from.min(view.len());
        view[from..]
            .par_iter()
            .position_first(matches)
            .map(|p| p + from)
            .or_else(|| view[..from].par_iter().position_first(matches))
    }

    /// Like `find_in_view` but searching backwards from just before `from`.
    pub fn find_in_view_back(&self, query: &str, view: &[u32], from: usize) -> Option<usize> {
        if query.is_empty() || view.is_empty() {
            return None;
        }
        let needle = text::encode(self.enc, query);
        let finder = memmem::Finder::new(&needle);
        let verify = self.enc != encoding_rs::UTF_8;
        let matches = |r: &u32| {
            let rec = self.record(*r as usize);
            finder.find(rec).is_some() && (!verify || text::decode(self.enc, rec).contains(query))
        };
        let from = from.min(view.len());
        view[..from]
            .par_iter()
            .position_last(matches)
            .or_else(|| view[from..].par_iter().position_last(matches).map(|p| p + from))
    }

    /// Finds the last row before `before_row` containing `query`, wrapping to
    /// the end of the file.
    pub fn find_back(&self, query: &str, before_row: usize) -> Option<usize> {
        if query.is_empty() || self.row_count() == 0 {
            return None;
        }
        let needle = text::encode(self.enc, query);
        let len = self.data().len();
        let end = self.starts.get(before_row).map_or(len, |&s| s as usize);
        self.rfind_row(&needle, query, 0, end)
            .or_else(|| self.rfind_row(&needle, query, end, len))
    }

    fn rfind_row(&self, needle: &[u8], query: &str, lo: usize, mut hi: usize) -> Option<usize> {
        let verify = self.enc != encoding_rs::UTF_8;
        loop {
            let hit = rfind_bytes(self.data(), needle, lo, hi)?;
            let row = self.row_of(hit as u64);
            if !verify || text::decode(self.enc, self.record(row)).contains(query) {
                return Some(row);
            }
            hi = self.starts[row] as usize;
        }
    }

    /// Row containing byte offset `pos`.
    fn row_of(&self, pos: u64) -> usize {
        self.starts.partition_point(|&s| s <= pos).saturating_sub(1)
    }

    /// Finds the first row at or after `from_row` whose bytes contain `query`,
    /// wrapping to the top of the file. Case-sensitive.
    pub fn find(&self, query: &str, from_row: usize) -> Option<usize> {
        if query.is_empty() || self.row_count() == 0 {
            return None;
        }
        let needle = text::encode(self.enc, query);
        let len = self.data().len();
        // Past the last row means "wrap": the forward pass is empty.
        let from = self.starts.get(from_row).map_or(len, |&s| s as usize);
        self.find_row(&needle, query, from, len)
            .or_else(|| self.find_row(&needle, query, 0, from.min(len)))
    }

    /// Row of the first match starting in `[lo, hi)`. In CP949 a trail byte
    /// can equal an ASCII letter, so byte hits are confirmed on decoded text.
    fn find_row(&self, needle: &[u8], query: &str, mut lo: usize, hi: usize) -> Option<usize> {
        let verify = self.enc != encoding_rs::UTF_8;
        loop {
            let hit = find_bytes(self.data(), needle, lo, hi)?;
            let row = self.row_of(hit as u64);
            if !verify || text::decode(self.enc, self.record(row)).contains(query) {
                return Some(row);
            }
            lo = self.starts.get(row + 1).map_or(hi, |&s| s as usize);
        }
    }
}

fn truncate(s: String, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((cut, _)) => format!("{}...", &s[..cut]),
        None => s,
    }
}

/// First occurrence of `needle` starting in `[lo, hi)`, searched in parallel
/// windows that overlap by `needle.len() - 1` bytes.
fn find_bytes(data: &[u8], needle: &[u8], lo: usize, hi: usize) -> Option<usize> {
    if lo >= hi {
        return None;
    }
    let finder = memmem::Finder::new(needle);
    let windows = (hi - lo).div_ceil(SEARCH_WINDOW);
    (0..windows).into_par_iter().find_map_first(|w| {
        let start = lo + w * SEARCH_WINDOW;
        let stop = (start + SEARCH_WINDOW).min(hi);
        let end = (stop + needle.len() - 1).min(data.len());
        finder.find(&data[start..end]).map(|p| start + p).filter(|&p| p < stop)
    })
}

/// Last occurrence of `needle` starting in `[lo, hi)`, searched in parallel
/// windows. A window's slice ends `needle.len() - 1` bytes past its stop, so
/// any match found in it starts before the stop.
fn rfind_bytes(data: &[u8], needle: &[u8], lo: usize, hi: usize) -> Option<usize> {
    if lo >= hi || needle.is_empty() {
        return None;
    }
    let finder = memmem::FinderRev::new(needle);
    let windows = (hi - lo).div_ceil(SEARCH_WINDOW);
    (0..windows).into_par_iter().find_map_last(|w| {
        let start = lo + w * SEARCH_WINDOW;
        let stop = (start + SEARCH_WINDOW).min(hi);
        let end = (stop + needle.len() - 1).min(data.len());
        finder.rfind(&data[start..end]).map(|p| start + p)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn doc_from(bytes: &[u8]) -> (Document, std::path::PathBuf) {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("csvv_test_{}_{}.csv", std::process::id(), rand_suffix()));
        std::fs::File::create(&path).unwrap().write_all(bytes).unwrap();
        let doc = Document::open(path.to_str().unwrap(), true, &AtomicU64::new(0), &AtomicBool::new(false))
            .unwrap();
        (doc, path)
    }

    fn rand_suffix() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        N.fetch_add(1, Ordering::Relaxed)
    }

    #[test]
    fn reads_rows_with_quoted_newline() {
        let (doc, path) = doc_from(b"id,text\r\n1,\"a\nb\"\r\n2,c\r\n");
        assert_eq!(doc.row_count(), 3);
        assert_eq!(doc.rows(1, 5, 100), vec![vec!["1", "a\nb"], vec!["2", "c"]]);
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn delimiter_can_be_set_after_opening() {
        // The title line has commas only, so detection picks the wrong one.
        let (mut doc, path) = doc_from("report, 2026, draft\nid\tname\n1\tkim\n".as_bytes());
        assert_eq!(doc.rows(2, 1, 100), vec![vec!["1\tkim"]]);
        doc.set_delimiter("\t").unwrap();
        assert_eq!(doc.rows(2, 1, 100), vec![vec!["1", "kim"]]);
        for bad in ["", "\"", "a\n"] {
            assert!(doc.set_delimiter(bad).is_err());
        }
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn pilcrow_delimiter_in_cp949() {
        let bytes = text::encode(encoding_rs::EUC_KR, "이름\u{b6}도시\n홍길동\u{b6}서울\n");
        let (mut doc, path) = doc_from(&bytes);
        doc.set_delimiter("\u{b6}").unwrap();
        assert_eq!(doc.rows(1, 1, 100), vec![vec!["홍길동", "서울"]]);
        assert_eq!(doc.delimiter(), "\u{b6}");
        assert!(doc.set_delimiter("\u{1F600}").is_err());
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn empty_file_opens_with_zero_rows() {
        let (doc, path) = doc_from(b"");
        assert_eq!(doc.row_count(), 0);
        assert!(doc.rows(0, 10, 100).is_empty());
        assert_eq!(doc.find("x", 0), None);
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn find_moves_forward_then_wraps() {
        let (doc, path) = doc_from(b"h\nfoo\nbar\nfoo\n");
        assert_eq!(doc.find("foo", 0), Some(1));
        assert_eq!(doc.find("foo", 2), Some(3));
        assert_eq!(doc.find("foo", 4), Some(1));
        assert_eq!(doc.find("zzz", 0), None);
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn find_in_cp949_file() {
        let bytes = text::encode(encoding_rs::EUC_KR, "이름,도시\n홍길동,서울\n");
        let (doc, path) = doc_from(&bytes);
        assert_eq!(doc.find("서울", 0), Some(1));
        assert_eq!(doc.rows(1, 1, 100), vec![vec!["홍길동", "서울"]]);
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn cp949_trail_byte_is_not_an_ascii_match() {
        // In CP949 the trail byte of this syllable is 0x41 ('A').
        let syllable = text::encode(encoding_rs::EUC_KR, "갂");
        assert_eq!(syllable[1], b'A');
        let bytes = text::encode(encoding_rs::EUC_KR, "h\n갂\nA\n");
        let (doc, path) = doc_from(&bytes);
        assert_eq!(doc.find("A", 0), Some(2));
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn stray_quote_marks_document_suspect() {
        let (doc, path) = doc_from(b"id,size\n1,5\" screen\n2,x\n");
        assert!(doc.suspect_quotes);
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn wide_row_is_cut_by_budget() {
        let row = vec!["x".repeat(1000); 100].join(",");
        let (doc, path) = doc_from(row.as_bytes());
        let cells = &doc.rows(0, 1, 2000)[0];
        let total: usize = cells.iter().map(|c| c.chars().count()).sum();
        assert!(total <= ROW_CHAR_BUDGET + 10, "total = {total}");
        assert_eq!(cells.last().unwrap(), "...");
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn find_in_view_follows_view_order_and_wraps() {
        let (doc, path) = doc_from(b"h\nfoo\nbar\nfoo\nbaz\n");
        let view = [4, 3, 2, 1];
        assert_eq!(doc.find_in_view("foo", &view, 0), Some(1));
        assert_eq!(doc.find_in_view("foo", &view, 2), Some(3));
        assert_eq!(doc.find_in_view("baz", &view, 1), Some(0));
        assert_eq!(doc.find_in_view("zzz", &view, 0), None);
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn find_back_moves_backward_then_wraps() {
        let (doc, path) = doc_from(b"h\nfoo\nbar\nfoo\n");
        assert_eq!(doc.find_back("foo", 3), Some(1));
        assert_eq!(doc.find_back("foo", 1), Some(3));
        assert_eq!(doc.find_back("foo", 4), Some(3));
        assert_eq!(doc.find_back("zzz", 2), None);
        let view = [3, 2, 1, 0];
        assert_eq!(doc.find_in_view_back("foo", &view, 3), Some(2));
        assert_eq!(doc.find_in_view_back("foo", &view, 1), Some(0));
        assert_eq!(doc.find_in_view_back("foo", &view, 0), Some(2));
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rfind_bytes_across_window_boundary() {
        let mut data = vec![b'.'; SEARCH_WINDOW - 2];
        data.extend_from_slice(b"needle..");
        data.extend(vec![b'.'; SEARCH_WINDOW]);
        assert_eq!(rfind_bytes(&data, b"needle", 0, data.len()), Some(SEARCH_WINDOW - 2));
        assert_eq!(rfind_bytes(&data, b"needle", 0, SEARCH_WINDOW - 2), None);
    }

    #[test]
    fn full_cells_are_not_truncated() {
        let long = "x".repeat(5000);
        let (doc, path) = doc_from(format!("a,{long}\n").as_bytes());
        assert_eq!(doc.full_cells(0), vec!["a".to_string(), long]);
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn long_cells_are_truncated_for_display() {
        let (doc, path) = doc_from(b"abcdef\n");
        assert_eq!(doc.rows(0, 1, 3), vec![vec!["abc..."]]);
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn find_bytes_across_window_boundary() {
        let mut data = vec![b'.'; SEARCH_WINDOW - 2];
        data.extend_from_slice(b"needle");
        assert_eq!(find_bytes(&data, b"needle", 0, data.len()), Some(SEARCH_WINDOW - 2));
    }
}
