//! An opened file: memory map plus record index. Row reads and searches go
//! straight to the mapped bytes, so memory use tracks the index, not the file.
//! Rows changed by a replace are kept in memory and read from there instead.
//! Rows are named by their number in the file (an id), also after others were
//! deleted; `id_at` and `pos_of` turn places into ids and back.

use crate::delimiter::{self, Verdict};
use crate::matcher::Matcher;
use crate::shape::{Map, Shape};
use crate::{index, parse, text};
use encoding_rs::Encoding;
use memmap2::Mmap;
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs::File;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;

/// Records longer than this are cut before parsing, so a broken quote that
/// swallows the rest of the file cannot stall the UI.
pub(crate) const MAX_RECORD_BYTES: usize = 1 << 20;
/// Longest row that can be copied.
const MAX_COPY_BYTES: usize = 64 << 20;
const SEARCH_WINDOW: usize = 16 * 1024 * 1024;
/// Smaller backwards, as a window is always read to its end for its last match.
const BACK_WINDOW: usize = 1024 * 1024;

/// Total decoded characters returned per row, so a very wide row cannot
/// produce a multi-megabyte response.
const ROW_CHAR_BUDGET: usize = 32_000;

/// What never changes once a file is indexed, shared by every version of a
/// document.
struct Base {
    mmap: Option<Mmap>,
    starts: Vec<u64>,
}

/// A changed row: its new record, in the file's encoding and without a line
/// end, with the columns there were when it was changed.
#[derive(Clone)]
pub(crate) struct Row {
    pub rec: Arc<[u8]>,
    pub layout: usize,
}

/// Everything changed since the file was opened. A new version is made for
/// every change, so readers of an older one are never disturbed.
#[derive(Clone, Default)]
pub(crate) struct Edits {
    /// By id. Rows deleted after they were changed stay, for undo.
    pub rows: BTreeMap<usize, Row>,
    pub shape: Shape,
    /// Memory the rows take, as counted by `entry_bytes`, and the shape.
    pub bytes: usize,
    /// Different for every version that has changes.
    pub version: u64,
}

impl Edits {
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty() && self.shape.is_file()
    }

    /// Memory everything but the order of the rows takes.
    pub fn bytes_but_order(&self) -> usize {
        self.bytes - self.shape.order_bytes()
    }

    /// The number of the columns now in use.
    pub fn layout(&self) -> usize {
        self.shape.cols.as_ref().map_or(0, |c| c.current())
    }
}

/// Memory one changed row takes: its bytes and its place in the map.
pub(crate) fn entry_bytes(rec: &[u8]) -> usize {
    rec.len() + 64
}

fn new_delimiter(enc: &'static Encoding, text: &str) -> Result<parse::Delim, String> {
    let (bytes, _, unmappable) = enc.encode(text);
    if text.is_empty() || text.contains(['"', '\n', '\r']) {
        return Err("unsupported delimiter".into());
    }
    if unmappable {
        return Err(format!("the delimiter does not exist in {}", enc.name()));
    }
    Ok(parse::Delim::new(&bytes, enc == encoding_rs::EUC_KR))
}

pub struct Document {
    base: Arc<Base>,
    edits: Arc<Edits>,
    delim: parse::Delim,
    pub quote_aware: bool,
    pub enc: &'static Encoding,
    /// Quote-aware indexing looks wrong: a quote seems to have merged rows or a
    /// record is longer than `MAX_RECORD_BYTES`.
    pub suspect_quotes: bool,
}

impl Document {
    /// Reads the file with `delimiter`, or with the one its first line has, and
    /// in `encoding`, or in the one it seems to have.
    pub fn open_with(
        path: &str,
        quote_aware: bool,
        delimiter: Option<&str>,
        encoding: Option<text::Choice>,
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
        let (enc, bom) = text::encoding_of(data, encoding)?;
        let delim = match delimiter {
            Some(text) => new_delimiter(enc, text)?,
            None => {
                let head = &data[bom..data.len().min(bom + 64 * 1024)];
                let first = head.split(|&b| b == b'\n').next().unwrap_or(head);
                parse::Delim::new(&[parse::detect_delimiter(first)], enc == encoding_rs::EUC_KR)
            }
        };
        let index = index::build_record_starts(data, bom, quote_aware, &delim, progress, cancel)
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
        let base = Arc::new(Base { mmap, starts });
        Ok(Self { base, edits: Arc::default(), delim, quote_aware, enc, suspect_quotes })
    }

    /// The same file with other changes.
    pub(crate) fn with_edits(&self, edits: Edits) -> Self {
        Self {
            base: self.base.clone(),
            edits: Arc::new(edits),
            delim: self.delim.clone(),
            quote_aware: self.quote_aware,
            enc: self.enc,
            suspect_quotes: self.suspect_quotes,
        }
    }

    pub(crate) fn edits(&self) -> &Edits {
        &self.edits
    }

    pub(crate) fn is_edited(&self, i: usize) -> bool {
        self.edits.rows.contains_key(&i)
    }

    pub fn open(path: &str, quote_aware: bool, progress: &AtomicU64, cancel: &AtomicBool) -> Result<Self, String> {
        Self::open_with(path, quote_aware, None, None, progress, cancel)
    }

    /// Only for files without stray quotes, whose rows do not depend on it.
    #[cfg(test)]
    pub fn set_delimiter(&mut self, text: &str) -> Result<(), String> {
        self.delim = new_delimiter(self.enc, text)?;
        Ok(())
    }

    pub fn delimiter(&self) -> String {
        text::decode(self.enc, self.delim.bytes())
    }

    /// Whether the delimiter in use fits the first rows of the file.
    pub fn check_delimiter(&self) -> Verdict {
        let data = self.data();
        let first = self.starts().first().map_or(data.len(), |&s| s as usize);
        let end = data.len().min(first + (1 << 20));
        delimiter::check(&data[first..end], end == data.len(), &self.delim, self.quote_aware, self.enc)
    }

    pub(crate) fn data(&self) -> &[u8] {
        self.base.mmap.as_deref().unwrap_or(&[])
    }

    fn starts(&self) -> &[u64] {
        &self.base.starts
    }

    pub fn row_count(&self) -> usize {
        self.edits.shape.order.as_ref().map_or(self.starts().len(), |o| o.len())
    }

    /// Rows in the file. Ids from here on are of added rows.
    pub(crate) fn file_rows(&self) -> usize {
        self.starts().len()
    }

    /// Ids are below this, also those of rows that an undo could bring back.
    pub fn id_end(&self) -> usize {
        self.edits.rows.last_key_value().map_or(0, |(&id, _)| id + 1).max(self.file_rows())
    }

    /// The row at place `pos`, which must be below `row_count`.
    pub fn id_at(&self, pos: usize) -> usize {
        self.edits.shape.order.as_ref().map_or(pos, |o| o.id_at(pos))
    }

    /// Where row `id` is, or None if it was deleted.
    pub fn pos_of(&self, id: usize) -> Option<usize> {
        self.edits.shape.order.as_ref().map_or(Some(id), |o| o.pos_of(id))
    }

    /// The rows at `places`. Only for files with at most `u32::MAX` rows.
    pub fn ids(&self, places: Range<usize>) -> Vec<u32> {
        let Some(order) = &self.edits.shape.order else {
            return (places.start as u32..places.end as u32).collect();
        };
        let mut out = Vec::with_capacity(places.len());
        order.ids(places).for_each(|run| out.extend(run.start as u32..run.end as u32));
        out
    }

    pub(crate) fn delim(&self) -> &parse::Delim {
        &self.delim
    }

    /// Row `i` cut to `MAX_RECORD_BYTES`, for reading and searching.
    pub(crate) fn record(&self, i: usize) -> Cow<'_, [u8]> {
        let (rec, map) = self.cut(i);
        self.with_columns(rec, map)
    }

    /// The same, before deleted columns are taken out.
    fn cut(&self, i: usize) -> (&[u8], Option<&Map>) {
        let (rec, map) = self.raw(i);
        (&rec[..rec.len().min(MAX_RECORD_BYTES)], map)
    }

    fn with_columns<'a>(&self, rec: &'a [u8], map: Option<&Map>) -> Cow<'a, [u8]> {
        map.map_or(Cow::Borrowed(rec), |m| m.apply(rec, &self.delim, self.quote_aware))
    }

    /// Row `i` as it is kept, and where to find the current columns in it if
    /// it was kept with others.
    fn raw(&self, i: usize) -> (&[u8], Option<&Map>) {
        let (rec, layout) = match self.edits.rows.get(&i) {
            Some(row) => (&row.rec[..], row.layout),
            None if i < self.file_rows() => (parse::trim_eol(self.bytes_of(i)), 0),
            // An added row that an undo took away while its id was still in use.
            None => (&[][..], self.edits.layout()),
        };
        (rec, self.edits.shape.cols.as_ref().and_then(|c| c.map(layout)))
    }

    /// Whether row `i` is too long to read in full other than for saving.
    pub(crate) fn is_long(&self, i: usize) -> bool {
        self.raw(i).0.len() > MAX_RECORD_BYTES
    }

    /// Row `i` however long it is, for saving.
    pub(crate) fn full_record(&self, i: usize) -> Cow<'_, [u8]> {
        let (rec, map) = self.raw(i);
        self.with_columns(rec, map)
    }

    /// Bytes row `i` is kept in, without touching the file.
    pub(crate) fn record_len(&self, i: usize) -> usize {
        if let Some(row) = self.edits.rows.get(&i) {
            return row.rec.len();
        }
        if i < self.file_rows() { self.bytes_of(i).len() } else { 0 }
    }

    /// Whether the file starts with a byte order mark. Read as CP949 it is text.
    pub fn has_bom(&self) -> bool {
        self.enc == encoding_rs::UTF_8 && self.data().starts_with(b"\xEF\xBB\xBF")
    }

    /// Row `i` as it is in the file, line end included.
    fn bytes_of(&self, i: usize) -> &[u8] {
        let data = self.data();
        let end = self.starts().get(i + 1).map_or(data.len(), |&e| e as usize);
        &data[self.starts()[i] as usize..end]
    }

    pub(crate) fn cell_spans<'a>(&'a self, rec: &'a [u8]) -> impl Iterator<Item = (usize, usize)> + 'a {
        parse::spans(rec, &self.delim, self.quote_aware)
    }

    /// What ends row `i` in the file: empty for a last row without a line end,
    /// None for an added row.
    pub(crate) fn line_end(&self, i: usize) -> Option<&[u8]> {
        (i < self.file_rows()).then(|| {
            let bytes = self.bytes_of(i);
            &bytes[parse::trim_eol(bytes).len()..]
        })
    }

    /// Whether the first row ends with CRLF.
    pub(crate) fn uses_crlf(&self) -> bool {
        !self.starts().is_empty() && self.bytes_of(0).ends_with(b"\r\n")
    }

    /// Returns decoded cells for rows `[start, start + count)`, clipped to the
    /// file. Each cell is cut to `max_chars` characters for display.
    pub fn rows(&self, start: usize, count: usize, max_chars: usize) -> Vec<Vec<String>> {
        let end = self.row_count().min(start.saturating_add(count));
        (start.min(end)..end).map(|i| self.display_cells(self.id_at(i), max_chars)).collect()
    }

    /// Display cells for each listed row (a filter/sort result).
    pub fn rows_at(&self, ids: &[u32], max_chars: usize) -> Vec<Vec<String>> {
        ids.iter().map(|&i| self.display_cells(i as usize, max_chars)).collect()
    }

    fn display_cells(&self, i: usize, max_chars: usize) -> Vec<String> {
        let mut budget = ROW_CHAR_BUDGET;
        let mut cells = Vec::new();
        for cell in parse::split_record(&self.record(i), &self.delim, self.quote_aware) {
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

    /// Whether row `i` is short enough to copy. A stray quote can make the rest
    /// of a huge file one row.
    pub fn can_copy(&self, i: usize) -> bool {
        self.record_len(i) <= MAX_COPY_BYTES
    }

    /// Every cell of row `i` in full, for copying.
    pub fn full_cells(&self, i: usize) -> Vec<String> {
        parse::split_record(&self.full_record(i), &self.delim, self.quote_aware)
            .iter()
            .map(|c| text::decode(self.enc, c))
            .collect()
    }

    /// Raw bytes of cell `col` in row `i` (quotes included), borrowed from the
    /// file or the changed row; `None` if the row has fewer cells.
    pub(crate) fn cell_raw(&self, i: usize, col: usize) -> Option<&[u8]> {
        let (rec, map) = self.cut(i);
        let col = map.map_or(Some(col), |m| m.get(col))?;
        parse::nth_cell(rec, &self.delim, self.quote_aware, col)
    }

    /// Tests whole rows with `m`: a row matches if the value of a cell does.
    pub(crate) fn row_test<'a>(&'a self, m: &'a Matcher) -> RowTest<'a> {
        if m.is_regex() {
            return RowTest { doc: self, m, by_cell: true, scan: false };
        }
        // Ignoring case, the long s matches an s as well.
        let fold = |s: &str| s.to_lowercase().replace('\u{17f}', "s");
        let value = fold(m.value());
        let quotes = self.quote_aware && value.contains('"');
        let delimiter = fold(&self.delimiter());
        RowTest { doc: self, m, by_cell: quotes || delimiter.chars().any(|c| value.contains(c)), scan: !quotes }
    }

    /// Finds the first position at or after `from` in `view` (a list of file
    /// rows, e.g. a filter result) whose row matches, wrapping.
    pub fn find_in_view(&self, m: &Matcher, view: &[u32], from: usize) -> Option<usize> {
        let test = self.row_test(m);
        let matches = |r: &u32| test.matches(*r as usize);
        let from = from.min(view.len());
        view[from..]
            .par_iter()
            .position_first(matches)
            .map(|p| p + from)
            .or_else(|| view[..from].par_iter().position_first(matches))
    }

    /// Like `find_in_view` but searching backwards from just before `from`.
    pub fn find_in_view_back(&self, m: &Matcher, view: &[u32], from: usize) -> Option<usize> {
        let test = self.row_test(m);
        let matches = |r: &u32| test.matches(*r as usize);
        let from = from.min(view.len());
        view[..from]
            .par_iter()
            .position_last(matches)
            .or_else(|| view[from..].par_iter().position_last(matches).map(|p| p + from))
    }

    /// Place of the first row at or after place `from_row` that matches,
    /// wrapping to the top.
    pub fn find(&self, m: &Matcher, from_row: usize) -> Option<usize> {
        let n = self.row_count();
        let from = from_row.min(n);
        let test = self.row_test(m);
        let first = |lo, hi| {
            let ids = self.id_span(lo, hi);
            let windows = self.windows(ids.start, ids.end, SEARCH_WINDOW);
            let hit = windows.into_par_iter().find_map_first(|(a, b)| test.first_in(a, b)).and_then(|id| self.pos_of(id));
            self.find_added(&test, lo..hit.unwrap_or(hi), false).or(hit)
        };
        first(from, n).or_else(|| first(0, from))
    }

    /// Place of the last row before place `before_row` that matches, wrapping
    /// to the end.
    pub fn find_back(&self, m: &Matcher, before_row: usize) -> Option<usize> {
        let n = self.row_count();
        let end = before_row.min(n);
        let test = self.row_test(m);
        let last = |lo, hi| {
            let ids = self.id_span(lo, hi);
            let windows = self.windows(ids.start, ids.end, BACK_WINDOW);
            let hit = windows.into_par_iter().find_map_last(|(a, b)| test.last_in(a, b)).and_then(|id| self.pos_of(id));
            self.find_added(&test, hit.map_or(lo, |pos| pos + 1)..hi, true).or(hit)
        };
        last(0, end).or_else(|| last(end, n))
    }

    /// Ids that take in the rows of the file at places `[lo, hi)` and no other
    /// one left.
    fn id_span(&self, lo: usize, hi: usize) -> Range<usize> {
        let id = |pos: usize| match &self.edits.shape.order {
            Some(order) => order.first_below(self.file_rows(), pos).unwrap_or(self.file_rows()),
            None => pos,
        };
        id(lo)..id(hi)
    }

    /// Place of the first (or last) added row at `places` that matches.
    fn find_added(&self, test: &RowTest, places: Range<usize>, last: bool) -> Option<usize> {
        let ids: Vec<usize> = self.edits.rows.range(self.file_rows()..).map(|(&id, _)| id).collect();
        // Rows beyond the best match so far need no test.
        let best = AtomicUsize::new(if last { places.start } else { places.end });
        let better = |&(pos, _): &(usize, usize)| {
            let best = best.load(Relaxed);
            places.contains(&pos) && if last { pos >= best } else { pos < best }
        };
        let hits = ids
            .into_par_iter()
            .filter_map(|id| self.pos_of(id).map(|pos| (pos, id)))
            .filter(|row| better(row) && test.matches(row.1))
            .map(|(pos, _)| {
                if last { best.fetch_max(pos, Relaxed) } else { best.fetch_min(pos, Relaxed) };
                pos
            });
        if last { hits.max() } else { hits.min() }
    }

    /// Splits the file rows `[lo, hi)` into row ranges of about `size` bytes.
    /// They end between rows, so no match is cut by a window edge.
    fn windows(&self, lo: usize, hi: usize, size: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut a = lo;
        while a < hi {
            let stop = self.starts()[a] + size as u64;
            let b = (a + self.starts()[a..hi].partition_point(|&s| s < stop)).max(a + 1);
            out.push((a, b));
            a = b;
        }
        out
    }

}

/// A `Matcher` applied to rows. Most values are found by scanning raw bytes;
/// that is only exact when the value cannot span cells or meet a quote.
pub(crate) struct RowTest<'a> {
    doc: &'a Document,
    m: &'a Matcher,
    /// The value has a quote or a part of the delimiter: look at each cell.
    by_cell: bool,
    /// Every match shows up in the raw bytes. Not so for a value with a quote,
    /// which is doubled in the file.
    scan: bool,
}

impl RowTest<'_> {
    pub fn matches(&self, row: usize) -> bool {
        // Taking the deleted columns out costs more than a look at the bytes.
        if let (true, (rec, Some(_))) = (self.scan, self.doc.cut(row)) {
            if self.m.candidate(rec).is_none() {
                return false;
            }
        }
        self.matches_record(&self.doc.record(row))
    }

    pub fn matches_record(&self, rec: &[u8]) -> bool {
        if !self.by_cell {
            return self.m.is_match(rec);
        }
        (!self.scan || self.m.candidate(rec).is_some())
            && self.doc.cell_spans(rec).any(|(s, e)| self.m.is_match(&parse::cell_value(&rec[s..e], self.doc.quote_aware)))
    }

    /// Whether `row` was changed, is still there and matches.
    fn changed(&self, row: usize) -> bool {
        self.doc.pos_of(row).is_some() && self.matches(row)
    }

    /// First matching row with an id in `[a, b)`. The file bytes of a changed
    /// row are stale, so changed rows are tested on their own, and the scan of
    /// the file stops at the first of them that matches.
    fn first_in(&self, a: usize, b: usize) -> Option<usize> {
        let edited = self.doc.edits.rows.range(a..b).map(|(&r, _)| r).find(|&r| self.changed(r));
        self.scan_first(a, edited.unwrap_or(b)).or(edited)
    }

    /// Last matching row in `[a, b)`: the last changed row that matches, or a
    /// row after it found in the file.
    fn last_in(&self, a: usize, b: usize) -> Option<usize> {
        let edited = self.doc.edits.rows.range(a..b).rev().map(|(&r, _)| r).find(|&r| self.changed(r));
        let mut hit = edited;
        let mut row = edited.map_or(a, |r| r + 1);
        while let Some(r) = self.scan_first(row, b) {
            hit = Some(r);
            row = r + 1;
        }
        hit
    }

    /// First unchanged row in `[a, b)` that matches, scanning the file bytes
    /// in one go. A hit can be in a deleted row or column.
    fn scan_first(&self, mut a: usize, b: usize) -> Option<usize> {
        let (data, starts) = (self.doc.data(), self.doc.starts());
        let end = starts.get(b).map_or(data.len(), |&s| s as usize);
        while a < b {
            let lo = starts[a] as usize;
            let pos = if self.scan {
                match self.m.candidate(&data[lo..end]) {
                    Some(p) => p,
                    None => break,
                }
            } else {
                0
            };
            let row = a + starts[a..b].partition_point(|&s| s <= (lo + pos) as u64) - 1;
            if let Some(order) = &self.doc.edits.shape.order {
                let left = order.next_id(row).unwrap_or(b);
                if left != row {
                    a = left;
                    continue;
                }
            }
            if !self.doc.is_edited(row) && self.matches(row) {
                return Some(row);
            }
            a = row + 1;
        }
        None
    }
}

fn truncate(s: String, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((cut, _)) => format!("{}...", &s[..cut]),
        None => s,
    }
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
        assert_eq!(doc.find(&exact(&doc, "x"), 0), None);
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn find_moves_forward_then_wraps() {
        let (doc, path) = doc_from(b"h\nfoo\nbar\nfoo\n");
        assert_eq!(doc.find(&exact(&doc, "foo"), 0), Some(1));
        assert_eq!(doc.find(&exact(&doc, "foo"), 2), Some(3));
        assert_eq!(doc.find(&exact(&doc, "foo"), 4), Some(1));
        assert_eq!(doc.find(&exact(&doc, "zzz"), 0), None);
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn find_in_cp949_file() {
        let bytes = text::encode(encoding_rs::EUC_KR, "이름,도시\n홍길동,서울\n");
        let (doc, path) = doc_from(&bytes);
        assert_eq!(doc.find(&exact(&doc, "서울"), 0), Some(1));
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
        assert_eq!(doc.find(&exact(&doc, "A"), 0), Some(2));
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn stray_quote_marks_document_suspect() {
        let (doc, path) = doc_from(b"id,size\n1,\"open\n2,x\n");
        assert!(doc.suspect_quotes);
        drop(doc);
        // One in the middle of a cell is text and merges nothing.
        std::fs::write(&path, b"id|size\n1|5\" screen\n2|6\", \"x\"\n").unwrap();
        for delimiter in [None, Some("|")] {
            let doc = Document::open_with(path.to_str().unwrap(), true, delimiter, None, &AtomicU64::new(0), &AtomicBool::new(false)).unwrap();
            assert!(!doc.suspect_quotes);
            assert_eq!(doc.rows(1, 2, 100), vec![vec!["1", "5\" screen"], vec!["2", "6\", \"x\""]]);
        }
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
        assert_eq!(doc.find_in_view(&exact(&doc, "foo"), &view, 0), Some(1));
        assert_eq!(doc.find_in_view(&exact(&doc, "foo"), &view, 2), Some(3));
        assert_eq!(doc.find_in_view(&exact(&doc, "baz"), &view, 1), Some(0));
        assert_eq!(doc.find_in_view(&exact(&doc, "zzz"), &view, 0), None);
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn find_back_moves_backward_then_wraps() {
        let (doc, path) = doc_from(b"h\nfoo\nbar\nfoo\n");
        assert_eq!(doc.find_back(&exact(&doc, "foo"), 3), Some(1));
        assert_eq!(doc.find_back(&exact(&doc, "foo"), 1), Some(3));
        assert_eq!(doc.find_back(&exact(&doc, "foo"), 4), Some(3));
        assert_eq!(doc.find_back(&exact(&doc, "zzz"), 2), None);
        let view = [3, 2, 1, 0];
        assert_eq!(doc.find_in_view_back(&exact(&doc, "foo"), &view, 3), Some(2));
        assert_eq!(doc.find_in_view_back(&exact(&doc, "foo"), &view, 1), Some(0));
        assert_eq!(doc.find_in_view_back(&exact(&doc, "foo"), &view, 0), Some(2));
        drop(doc);
        std::fs::remove_file(path).unwrap();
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

    fn exact(doc: &Document, value: &str) -> Matcher {
        Matcher::new(doc.enc, value, true).unwrap()
    }

    #[test]
    fn find_ignores_case_unless_asked() {
        for enc in [encoding_rs::UTF_8, encoding_rs::EUC_KR] {
            let (doc, path) = doc_from(&text::encode(enc, "서울\nBATTERY\nbattery\nБ\n"));
            assert_eq!(doc.enc, enc);
            let any = |v: &str| Matcher::new(enc, v, false).unwrap();
            assert_eq!(doc.find(&any("battery"), 0), Some(1));
            assert_eq!(doc.find(&exact(&doc, "battery"), 0), Some(2));
            assert_eq!(doc.find_back(&any("Battery"), 0), Some(2));
            assert_eq!(doc.find(&any("б"), 0), Some(3));
            assert_eq!(doc.find(&exact(&doc, "б"), 0), None);
            drop(doc);
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn find_in_a_file_of_several_windows() {
        // 45 MB: rows of 1000 bytes, with hits on both sides of a window edge.
        let edge = SEARCH_WINDOW / 1000;
        let hits = [edge - 1, edge, edge + 1, 44_999];
        let mut bytes = Vec::with_capacity(45_000_000);
        for i in 0..45_000 {
            let word: &[u8] = if hits.contains(&i) { b"needle" } else { b"noodle" };
            bytes.resize(bytes.len() + 993, b'.');
            bytes.extend(word);
            bytes.push(b'\n');
        }
        let (doc, path) = doc_from(&bytes);
        let m = exact(&doc, "needle");
        let mut forward = vec![doc.find(&m, 0).unwrap()];
        while let Some(r) = doc.find(&m, forward[forward.len() - 1] + 1).filter(|&r| r > forward[forward.len() - 1]) {
            forward.push(r);
        }
        assert_eq!(forward, hits);
        assert_eq!(doc.find_back(&m, 44_999), Some(edge + 1));
        assert_eq!(doc.find_back(&m, edge), Some(edge - 1));
        assert_eq!(doc.find_back(&m, 0), Some(44_999));
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn search_sees_cell_values_not_raw_bytes() {
        let (doc, path) = doc_from("h,v\n1,\"say \"\"hi\"\" now\"\nkim,서울\n\"a,b\",c\n".as_bytes());
        let find = |v: &str| doc.find(&exact(&doc, v), 0);
        assert_eq!(find("say \"hi\""), Some(1));
        assert_eq!(find("\"\"hi"), None);
        // A match never runs from one cell into the next.
        assert_eq!(find("kim,서울"), None);
        assert_eq!(find("a,b"), Some(3));
        assert_eq!(doc.find_in_view(&exact(&doc, "a,b"), &[2, 3], 0), Some(1));
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn regex_search_tests_each_cell() {
        for enc in [encoding_rs::UTF_8, encoding_rs::EUC_KR] {
            let (doc, path) = doc_from(&text::encode(enc, "h,v\nkim,서울\n\"say \"\"hi\"\"\",x\nID-42,y\nid-7,z\n"));
            let re = |p: &str, case| Matcher::regex(enc, p, case).unwrap();
            // Anchors apply to a cell, not the row, and quotes are undone.
            assert_eq!(doc.find(&re("^서울$", false), 0), Some(1));
            assert_eq!(doc.find(&re("^say \"hi\"$", false), 0), Some(2));
            assert_eq!(doc.find(&re(r"^id-\d+$", false), 0), Some(3));
            assert_eq!(doc.find(&re(r"^id-\d+$", true), 0), Some(4));
            assert_eq!(doc.find_back(&re(r"\d", false), 0), Some(4));
            assert_eq!(doc.find_in_view(&re("^x$", false), &[4, 3, 2], 0), Some(2));
            // A match never runs from one cell into the next.
            assert_eq!(doc.find(&re("kim,", false), 0), None);
            drop(doc);
            std::fs::remove_file(path).unwrap();
        }
        assert!(Matcher::regex(encoding_rs::UTF_8, "(", false).err().unwrap().starts_with("invalid regex"));
        // Classes are Unicode, and an empty cell matches an empty pattern.
        let (doc, path) = doc_from("h,v\n-,-\n서울,-\n-,\n".as_bytes());
        let re = |p: &str| Matcher::regex(doc.enc, p, false).unwrap();
        assert_eq!(doc.find(&re(r"^\w+$"), 1), Some(2));
        assert_eq!(doc.find(&re("^$"), 1), Some(3));
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn very_long_rows_are_searched_alike_and_copied_whole() {
        let (doc, path) = doc_from(format!("a,{}NEEDLE\n", "x".repeat(MAX_RECORD_BYTES)).as_bytes());
        let m = exact(&doc, "NEEDLE");
        assert_eq!((doc.find(&m, 0), doc.find_back(&m, 0), doc.find_in_view(&m, &[0], 0)), (None, None, None));
        assert!(doc.full_cells(0)[1].ends_with("NEEDLE"));
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }
}
