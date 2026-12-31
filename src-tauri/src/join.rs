//! Joins the rows of another document to those of this one where their keys
//! are the same, and writes the result to a new file.

use crate::doc::Document;
use crate::parse;
use crate::save::{self, Outcome, Transcoder};
use crate::view::{is_code, parse_num};
use encoding_rs::{Encoding, UTF_8};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::Hasher;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};

/// Right rows looked at to guess the size of the result.
const SAMPLE: usize = 1000;
/// Rows between two reports of progress.
const STEP: usize = 4096;
/// All rows get as many cells as the longest one. A row with this many more
/// than the first is a stray quote or a wrong delimiter, not data.
const MAX_EXTRA_COLUMNS: usize = 100;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Spec {
    /// Pairs of a left and a right column. All of them have to be the same.
    pub keys: Vec<(usize, usize)>,
    pub take: Vec<Take>,
    /// Goes after the name of a taken column that the left file has too.
    pub suffix: String,
    /// Leave out left rows without a match instead of leaving cells empty.
    pub inner: bool,
    /// Join only the first of several rows with the same key.
    pub first_only: bool,
    pub match_case: bool,
    /// `007` is `7`.
    pub ignore_zeros: bool,
    /// `1.0` and `1.00` are the same number. Off, as they can be codes too.
    pub numbers: bool,
}

/// A right column that goes into the result.
#[derive(Clone, Deserialize)]
pub struct Take {
    pub col: usize,
    /// Its name if the right file has none for it.
    pub name: String,
}

/// What a join gives, before it is written. Rows do not count headers.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Summary {
    pub left_rows: u64,
    /// Left rows with a match.
    pub matched: u64,
    pub rows: u64,
    /// Most right rows that one left row is joined with.
    pub most: u64,
    /// Rough size of the result.
    pub bytes: u64,
    /// Columns the result has for rows longer than the first one.
    pub extra_columns: usize,
    /// More rows than can be opened.
    pub too_many: bool,
    /// Some left row is far longer than the first one.
    pub too_wide: bool,
}

/// Right files have fewer rows than this.
const NO_MATCH: u32 = u32::MAX;

/// 128 bits of hash, so that different keys never share one in practice.
type Hash = [u32; 4];

/// A right row and the hash of its key. Ordered by key, then by place.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Entry {
    hash: Hash,
    place: u32,
}

/// `left` and `right` with the same keys found in both. `row_at` gives the id
/// of each left row, a header included.
pub struct Join<'a, R> {
    left: &'a Document,
    row_at: R,
    /// 1 if the left rows start with a header, else 0.
    head: usize,
    right: &'a Document,
    spec: &'a Spec,
    index: Vec<Entry>,
    /// Per left row, where its matches start in `index`, or `NO_MATCH`.
    first: Vec<u32>,
    /// Per left row, how many rows of the result there are up to its last.
    ends: Vec<u64>,
    /// Cells of each left row in the result, so that the taken ones line up.
    width: usize,
    /// Names of the taken columns, and whether all of a name could be read.
    names: Vec<(String, bool)>,
    summary: Summary,
}

impl<'a, R: Fn(usize) -> usize + Sync> Join<'a, R> {
    /// `rows` counts the left rows. The flags say whether each side starts
    /// with a header. `done` counts the rows of both sides.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        left: &'a Document,
        rows: usize,
        row_at: R,
        left_header: bool,
        right: &'a Document,
        right_header: bool,
        spec: &'a Spec,
        done: &AtomicU64,
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        if spec.keys.is_empty() || spec.take.is_empty() {
            return Err("nothing to join".into());
        }
        if right.row_count() >= NO_MATCH as usize {
            return Err("the result has too many rows".into());
        }
        let go_on = || !cancel.load(Relaxed);
        let step = |i: usize| {
            if i.is_multiple_of(STEP) {
                done.fetch_add(STEP as u64, Relaxed);
            }
        };
        let (left_cols, right_cols): (Vec<usize>, Vec<usize>) = spec.keys.iter().copied().unzip();
        let mut index: Vec<Entry> = (usize::from(right_header)..right.row_count())
            .into_par_iter()
            .filter(|_| go_on())
            .inspect(|&p| step(p))
            .filter_map(|p| key(right, &right.full_record(right.id_at(p)), &right_cols, spec).map(|hash| Entry { hash, place: p as u32 }))
            .collect();
        if !go_on() {
            return Err("cancelled".into());
        }
        index.par_sort_unstable();

        let head = usize::from(left_header && rows > 0);
        let width = AtomicUsize::new(0);
        // For each left row: its first match and the number of matches.
        let found: Vec<(u32, u32)> = (head..rows)
            .into_par_iter()
            .map(|i| {
                if !go_on() {
                    return (0, 0);
                }
                step(i);
                let id = row_at(i);
                let rec = left.full_record(id);
                let (at, n) = key(left, &rec, &left_cols, spec).map_or((0, 0), |k| {
                    let at = index.partition_point(|e| e.hash < k);
                    (at, index[at..].partition_point(|e| e.hash == k))
                });
                let cells = left.cell_spans(&rec).count();
                // Most rows have the same, and only a write would be slow.
                if cells > width.load(Relaxed) {
                    width.fetch_max(cells, Relaxed);
                }
                (at as u32, n as u32)
            })
            .collect();
        if !go_on() {
            return Err("cancelled".into());
        }

        let header = if head == 1 { left.full_cells(row_at(0)) } else { Vec::new() };
        let usual = if rows > 0 { left.cell_spans(&left.full_record(row_at(0))).count() } else { 0 };
        let width = width.into_inner().max(usual);
        let extra_columns = width - usual;
        let names = if head == 1 { names(header, right, right_header, spec) } else { Vec::new() };

        let taken = taken_bytes(right, usize::from(right_header), spec);
        let padding = ((width - usual) * left.delim().bytes().len()) as u64;
        let (mut first, mut ends) = (Vec::with_capacity(found.len()), Vec::with_capacity(found.len()));
        let (mut total, mut matched, mut most, mut bytes) = (0, 0, 0, 0u64);
        for (i, (at, n)) in found.into_iter().enumerate() {
            let matches = u64::from(if spec.first_only { n.min(1) } else { n });
            matched += u64::from(matches > 0);
            most = most.max(matches);
            let n = if spec.inner { matches } else { matches.max(1) };
            total += n;
            let len = left.record_len(row_at(i + head)) as u64 + padding + taken;
            bytes = bytes.saturating_add(n.saturating_mul(len));
            first.push(if matches > 0 { at } else { NO_MATCH });
            ends.push(total);
        }
        let summary = Summary {
            left_rows: ends.len() as u64,
            matched,
            rows: total,
            most,
            bytes,
            extra_columns,
            too_many: total + head as u64 > u32::MAX as u64,
            too_wide: extra_columns > MAX_EXTRA_COLUMNS,
        };
        Ok(Self { left, row_at, head, right, spec, index, first, ends, width, names, summary })
    }

    pub fn summary(&self) -> &Summary {
        &self.summary
    }

    /// Writes the result in the encoding and with the delimiter of the left
    /// file. Ids in the outcome are of left rows.
    pub fn save(&self, path: &Path, allow_lossy: bool, done: &AtomicU64, cancel: &AtomicBool) -> Result<Outcome, String> {
        if self.summary.too_many {
            return Err("the result has too many rows".into());
        }
        if self.summary.too_wide {
            return Err("a row has too many cells".into());
        }
        let rows = self.summary.rows as usize + self.head;
        let parts = |next: usize| {
            let mut at = self.cursor(next);
            let mut long = false;
            let ranges = save::batch(next, rows, |j| {
                let (left, right) = self.pair(&mut at, j);
                let sizes = [self.left.record_len(left), right.map_or(0, |r| self.right.record_len(r))];
                long |= sizes.iter().any(|&n| n > save::MAX_RECORD);
                sizes[0] + sizes[1] + (self.width + self.spec.take.len()) * self.left.delim().bytes().len()
            });
            if long { Err("a row is too long".into()) } else { Ok(ranges) }
        };
        let delimiter = self.left.delimiter();
        let to = self.left.enc;
        let from_left = Transcoder::new(to, to, &delimiter);
        let from_right = Transcoder::new(self.right.enc, to, &delimiter);
        let from_names = Transcoder::new(UTF_8, to, &delimiter);
        let eol: &[u8] = if self.left.uses_crlf() { b"\r\n" } else { b"\n" };
        let write = |range: Range<usize>, out: &mut Vec<u8>| {
            let (mut lossy, mut first) = (0, None);
            let mut at = self.cursor(range.start);
            // The left cells of a row are the same for all its matches.
            let mut cells = (None, Vec::new(), true);
            for j in range {
                if cancel.load(Relaxed) {
                    break;
                }
                let (left, right) = self.pair(&mut at, j);
                if cells.0 != Some(left) {
                    cells.1.clear();
                    let clean = self.write_left(left, &from_left, &mut cells.1);
                    (cells.0, cells.2) = (Some(left), clean);
                }
                out.extend_from_slice(&cells.1);
                let mut clean = cells.2;
                if j < self.head {
                    for (name, whole) in &self.names {
                        clean &= *whole;
                        clean &= self.write_cell(name.as_bytes(), false, &from_names, out);
                    }
                } else {
                    clean &= self.write_right(right, &from_right, out);
                }
                out.extend_from_slice(self.left.line_end(left).filter(|own| own.ends_with(b"\n")).unwrap_or(eol));
                if !clean {
                    lossy += 1;
                    first.get_or_insert(left as u64);
                }
            }
            (lossy, first)
        };
        save::write_file(path, rows, self.left.has_bom(), allow_lossy, parts, write, done, cancel)
    }

    /// The left row that row `j` of the result belongs to, not counting a header.
    fn cursor(&self, j: usize) -> usize {
        let j = j.saturating_sub(self.head) as u64;
        self.ends.partition_point(|&e| e <= j)
    }

    /// Ids of the left and the right row of row `j` of the result. `at` is
    /// the left row of an earlier `j`, and is moved on.
    fn pair(&self, at: &mut usize, j: usize) -> (usize, Option<usize>) {
        if j < self.head {
            return ((self.row_at)(j), None);
        }
        let j = (j - self.head) as u64;
        while self.ends[*at] <= j {
            *at += 1;
        }
        let start = if *at == 0 { 0 } else { self.ends[*at - 1] };
        let hit = self.first[*at] as usize;
        let left = (self.row_at)(*at + self.head);
        let right = (hit != NO_MATCH as usize).then(|| self.index[hit + (j - start) as usize].place);
        (left, right.map(|p| self.right.id_at(p as usize)))
    }

    /// Appends the cells of left row `id`, with empty ones up to `width`.
    fn write_left(&self, id: usize, text: &Transcoder, out: &mut Vec<u8>) -> bool {
        let (doc, delim) = (self.left, self.left.delim());
        let rec = doc.full_record(id);
        let quotes = memchr::memchr_iter(b'"', &rec).count();
        // A plain copy, unless its end would read differently with cells
        // after it, or its quotes were not read as such.
        let copy = (doc.quote_aware || quotes == 0)
            && !delim.can_clash()
            && !rec.ends_with(b"\r")
            && (quotes == 0 || doc.cell_spans(&rec).last().is_none_or(|(s, e)| parse::is_closed(&rec[s..e])));
        let (mut cells, mut joined) = (0, Vec::new());
        for (s, e) in doc.cell_spans(&rec) {
            if !copy {
                if cells > 0 {
                    joined.extend_from_slice(delim.bytes());
                }
                save::write_cell(&rec[s..e], doc.quote_aware, delim, &mut joined);
            }
            cells += 1;
        }
        let clean = text.write(if copy { &rec } else { &joined }, out);
        for _ in cells..self.width {
            out.extend_from_slice(delim.bytes());
        }
        clean
    }

    /// Appends the taken cells of right row `id`, or empty ones.
    fn write_right(&self, id: Option<usize>, text: &Transcoder, out: &mut Vec<u8>) -> bool {
        let rec = id.map_or(Cow::Borrowed(&[][..]), |id| self.right.full_record(id));
        let used = self.spec.take.iter().map(|t| t.col + 1).max().unwrap_or(0);
        let spans: Vec<(usize, usize)> = self.right.cell_spans(&rec).take(used).collect();
        let mut clean = true;
        for t in &self.spec.take {
            let raw = spans.get(t.col).map_or(&[][..], |&(s, e)| &rec[s..e]);
            clean &= self.write_cell(raw, self.right.quote_aware, text, out);
        }
        clean
    }

    /// Appends a delimiter and a cell that comes from elsewhere.
    fn write_cell(&self, raw: &[u8], quote_aware: bool, text: &Transcoder, out: &mut Vec<u8>) -> bool {
        let mut cell = Vec::with_capacity(raw.len());
        let clean = text.write(raw, &mut cell);
        out.extend_from_slice(self.left.delim().bytes());
        save::write_cell(&cell, quote_aware, self.left.delim(), out);
        clean
    }
}

/// The cells of the first row, and an empty name for each further cell that the
/// longest row has. Far longer rows are not data, see `MAX_EXTRA_COLUMNS`.
pub fn columns(doc: &Document) -> Vec<String> {
    if doc.row_count() == 0 || !doc.can_copy(doc.id_at(0)) {
        return Vec::new();
    }
    let mut names = doc.full_cells(doc.id_at(0));
    let most = names.len() + MAX_EXTRA_COLUMNS;
    let cells = |p| doc.cell_spans(&doc.full_record(doc.id_at(p))).take(most).count();
    let longest = (0..doc.row_count()).into_par_iter().map(cells).max().unwrap_or(0);
    names.resize(longest.max(names.len()), String::new());
    names
}

/// Hash of the key in record `rec`, or None if a part of it is empty.
fn key(doc: &Document, rec: &[u8], cols: &[usize], spec: &Spec) -> Option<Hash> {
    let mut parts = Vec::new();
    for &c in cols {
        let raw = parse::nth_cell(rec, doc.delim(), doc.quote_aware, c)?;
        let start = parts.len();
        parts.extend_from_slice(&[0; 8]);
        if !push_part(doc.enc, &parse::cell_value(raw, doc.quote_aware), spec, &mut parts) {
            return None;
        }
        // With the length, no two lists of parts look the same.
        let len = (parts.len() - start - 8) as u64;
        parts[start..start + 8].copy_from_slice(&len.to_le_bytes());
    }
    let half = |seed: u8| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        h.write_u8(seed);
        h.write(&parts);
        h.finish()
    };
    let (a, b) = (half(0), half(1));
    Some([(a >> 32) as u32, a as u32, (b >> 32) as u32, b as u32])
}

/// Appends `value` in a form that is the same for all values that count as the
/// same. Returns false if it is empty.
fn push_part(enc: &'static Encoding, value: &[u8], spec: &Spec, out: &mut Vec<u8>) -> bool {
    let (text, broken) = enc.decode_without_bom_handling(value);
    if broken {
        // Decoded, all broken characters would look the same.
        out.push(b'b');
        out.extend_from_slice(value);
        return true;
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some(digits) = number(trimmed, spec.ignore_zeros).filter(|_| spec.numbers) {
        out.push(b'n');
        out.extend_from_slice(digits.as_bytes());
    } else if spec.ignore_zeros && text.bytes().all(|b| b.is_ascii_digit()) {
        out.push(b't');
        let digits = text.trim_start_matches('0');
        out.extend_from_slice(if digits.is_empty() { "0" } else { digits }.as_bytes());
    } else {
        out.push(b't');
        if spec.match_case {
            out.extend_from_slice(text.as_bytes());
        } else {
            let mut buf = [0; 4];
            text.chars().flat_map(char::to_lowercase).for_each(|c| out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes()));
        }
    }
    true
}

/// A key that is a number, written the same way for all that are equal: all
/// digits count, but no needless zeros, commas or plus sign. `12e4` is text,
/// as codes such as `0e12` and `0e34` would all be zero.
fn number(text: &str, ignore_zeros: bool) -> Option<String> {
    let code = is_code(text.as_bytes());
    if text.contains(['e', 'E']) || code && !ignore_zeros {
        return None;
    }
    parse_num(text.as_bytes())?;
    let (minus, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let digits = digits.replace(',', "");
    let (int, frac) = digits.split_once('.').unwrap_or((&digits, ""));
    let (int, frac) = (int.trim_start_matches('0'), frac.trim_end_matches('0'));
    let sign = if minus && !(int.is_empty() && frac.is_empty()) { "-" } else { "" };
    Some(format!("{sign}{int}.{frac}"))
}

/// Names of the taken columns, none of them the same as another one.
fn names(left: Vec<String>, right: &Document, right_header: bool, spec: &Spec) -> Vec<(String, bool)> {
    let own = if right_header && right.row_count() > 0 {
        parse::split_record(&right.full_record(right.id_at(0)), right.delim(), right.quote_aware)
    } else {
        Vec::new()
    };
    let mut used: HashSet<String> = left.into_iter().collect();
    let mut names = Vec::new();
    for t in &spec.take {
        let own = own.get(t.col).filter(|n| !n.is_empty());
        let (name, broken) = own.map_or(((&t.name).into(), false), |n| right.enc.decode_without_bom_handling(n));
        let numbered = (2..).map(|k| format!("{name}_{}_{k}", spec.suffix));
        let mut free = [name.to_string(), format!("{name}_{}", spec.suffix)].into_iter().chain(numbered);
        let name = free.find(|n| !used.contains(n)).unwrap_or_default();
        used.insert(name.clone());
        names.push((name, !broken));
    }
    names
}

/// About how many bytes the taken cells of a row have.
fn taken_bytes(right: &Document, head: usize, spec: &Spec) -> u64 {
    let step = (right.row_count().saturating_sub(head) / SAMPLE).max(1);
    let (mut n, mut bytes) = (0, 0);
    for p in (head..right.row_count()).step_by(step) {
        let id = right.id_at(p);
        bytes += spec.take.iter().map(|t| right.cell_raw(id, t.col).map_or(0, <[u8]>::len) + 1).sum::<usize>();
        n += 1;
    }
    (bytes / n.max(1)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::EUC_KR;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU32;

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let d = std::env::temp_dir().join(format!("nu_join_{}_{}", std::process::id(), N.fetch_add(1, Relaxed)));
            std::fs::create_dir_all(&d).unwrap();
            Self(d)
        }
        fn doc(&self, name: &str, bytes: &[u8], quote_aware: bool) -> Document {
            let p = self.0.join(name);
            std::fs::write(&p, bytes).unwrap();
            Document::open(p.to_str().unwrap(), quote_aware, &AtomicU64::new(0), &AtomicBool::new(false)).unwrap()
        }
        fn join(&self, l: &Document, r: &Document, s: &Spec) -> (Summary, String) {
            self.join_headers(l, r, s, true, true)
        }
        fn join_headers(&self, l: &Document, r: &Document, s: &Spec, lh: bool, rh: bool) -> (Summary, String) {
            let no = AtomicBool::new(false);
            let j = Join::new(l, l.row_count(), |i| l.id_at(i), lh, r, rh, s, &AtomicU64::new(0), &no).unwrap();
            let out = self.0.join("out");
            let o = j.save(&out, true, &AtomicU64::new(0), &no).unwrap();
            assert!(o.saved);
            let bytes = std::fs::read(out).unwrap();
            (j.summary, l.enc.decode_without_bom_handling(&bytes).0.into_owned())
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn spec(keys: &[(usize, usize)], take: &[usize]) -> Spec {
        Spec {
            keys: keys.to_vec(),
            take: take.iter().map(|&col| Take { col, name: format!("col{col}") }).collect(),
            suffix: "r".into(),
            inner: false,
            first_only: false,
            match_case: true,
            ignore_zeros: false,
            numbers: false,
        }
    }

    #[test]
    fn joins_left_inner_and_first_only() {
        let d = Dir::new();
        let l = d.doc("l", b"id,cust\n1,a\n2,b\n3,\n4,z\n", true);
        let r = d.doc("r", b"cust,name,id\na,Ann,7\na,Abe,8\nb,\"B, b\",9\n,none,0\n", true);
        let mut s = spec(&[(1, 0)], &[1, 2]);
        let (sum, text) = d.join(&l, &r, &s);
        assert_eq!(text, "id,cust,name,id_r\n1,a,Ann,7\n1,a,Abe,8\n2,b,\"B, b\",9\n3,,,\n4,z,,\n");
        assert_eq!((sum.left_rows, sum.matched, sum.rows, sum.most), (4, 2, 5, 2));
        s.inner = true;
        assert_eq!(d.join(&l, &r, &s).1, "id,cust,name,id_r\n1,a,Ann,7\n1,a,Abe,8\n2,b,\"B, b\",9\n");
        s.first_only = true;
        assert_eq!(d.join(&l, &r, &s).1, "id,cust,name,id_r\n1,a,Ann,7\n2,b,\"B, b\",9\n");
    }

    #[test]
    fn keys_are_text_unless_told_otherwise() {
        let same = |a: &str, b: &str, change: fn(&mut Spec)| {
            let mut s = spec(&[(0, 0)], &[0]);
            change(&mut s);
            let part = |v: &str| {
                let mut out = Vec::new();
                push_part(UTF_8, v.as_bytes(), &s, &mut out).then_some(out)
            };
            part(a).is_some() && part(a) == part(b)
        };
        let text = |a, b| same(a, b, |_| ());
        for (a, b) in [("1.1", "1.10"), ("1", "1.0"), ("1,000", "1000"), (" 5", "5"), ("001", "1"), ("a", "A")] {
            assert!(text(a, a) && !text(a, b), "{a} {b}");
        }
        let zeros = |a, b| same(a, b, |s| s.ignore_zeros = true);
        for (a, b) in [("001", "1"), ("000", "0"), ("0010", "10")] {
            assert!(zeros(a, b), "{a} {b}");
        }
        for (a, b) in [("00A", "A"), ("000", "1"), ("01.1", "1.10"), ("1.0", "1")] {
            assert!(!zeros(a, b), "{a} {b}");
        }
        let plain = |a, b| same(a, b, |s| s.numbers = true);
        for (a, b) in [("1", "1.0"), ("1,000", "1000"), (" 5", "5"), ("-0", "0"), ("가", "가"), ("9007199254740993", "9007199254740993.0"), ("+.50", "0.5"), ("-1", "-1.00")] {
            assert!(plain(a, b), "{a} {b}");
        }
        for (a, b) in [
            ("001", "1"), ("001", "01"), ("a", "A"), ("a", " a"), ("", ""), (" ", " "),
            ("9007199254740992", "9007199254740993"), ("0e12", "0e34"), ("20240101123015.124", "20240101123015.125"), ("-1", "1"), ("1e2", "100"), ("nan", "inf"),
        ] {
            assert!(!plain(a, b), "{a} {b}");
        }
        let zeros = |a, b| same(a, b, |s| (s.numbers, s.ignore_zeros) = (true, true));
        for (a, b) in [("001", "1"), ("000", "0"), ("00.5", "0.5"), ("0010", "10.0")] {
            assert!(zeros(a, b), "{a} {b}");
        }
        assert!(!zeros("00A", "A") && !zeros("000", "1"));
        assert!(same("aÉ가", "Aé가", |s| s.match_case = false));
    }

    #[test]
    fn several_keys_do_not_run_together() {
        let d = Dir::new();
        let l = d.doc("l", b"a,b\nx,yz\nxy,z\nx,\n", true);
        let r = d.doc("r", b"a,b,v\nxy,z,1\nx,,2\n", true);
        assert_eq!(d.join(&l, &r, &spec(&[(0, 0), (1, 1)], &[2])).1, "a,b,v\nx,yz,\nxy,z,1\nx,,\n");
    }

    #[test]
    fn taken_cells_line_up_under_their_names() {
        let d = Dir::new();
        let l = d.doc("l", b"k,v\n1\n2,b,extra\n\n3,\"open\n", true);
        let r = d.doc("r", b"k,w\n1,x\n2\n3,y\n", true);
        let (sum, text) = d.join(&l, &r, &spec(&[(0, 0)], &[1]));
        assert_eq!(sum.extra_columns, 1);
        assert_eq!(text, "k,v,,w\n1,,,x\n2,b,extra,\n,,,\n3,open,,y\n");
    }

    #[test]
    fn an_open_quote_does_not_take_in_the_joined_cells() {
        let d = Dir::new();
        let l = d.doc("l", b"k,a,b\n1,5\" pipe,\"open\n", true);
        let r = d.doc("r", b"k,w\n1,x\n", true);
        assert_eq!(d.join(&l, &r, &spec(&[(0, 0)], &[1])).1, "k,a,b,w\n1,\"5\"\" pipe\",open,x\n");
        for (raw, closed) in [("a", true), ("\"a\"", true), ("\"a", false), ("\"a\"\"", false), ("\"", false), ("\"\"b", true)] {
            assert_eq!(parse::is_closed(raw.as_bytes()), closed, "{raw}");
        }
    }

    #[test]
    fn columns_beyond_the_first_row_are_listed() {
        let d = Dir::new();
        let long = "n".repeat(40_000);
        let doc = d.doc("c", format!("{long},b\n1,2,3\n{}\n", ",".repeat(500)).as_bytes(), true);
        let names = columns(&doc);
        assert_eq!((names.len(), &names[1][..], &names[2][..]), (102, "b", ""));
        assert_eq!(names[0], long);
        assert!(columns(&d.doc("e", b"", true)).is_empty());
    }

    #[test]
    fn a_row_with_far_too_many_cells_is_refused() {
        let d = Dir::new();
        let l = d.doc("l", format!("k,v\n1,2\n3{}\n", ",".repeat(500)).as_bytes(), true);
        let s = spec(&[(0, 0)], &[1]);
        let no = AtomicBool::new(false);
        let j = Join::new(&l, 3, |i| i, true, &l, true, &s, &AtomicU64::new(0), &no).unwrap();
        assert_eq!((j.summary.too_wide, j.summary.extra_columns), (true, 499));
        assert_eq!(j.save(&d.0.join("out"), true, &AtomicU64::new(0), &no).unwrap_err(), "a row has too many cells");
    }

    #[test]
    fn broken_names_are_reported() {
        let d = Dir::new();
        let l = d.doc("l", b"k\n1\n", true);
        let r = d.doc("r", b"\xEF\xBB\xBFk,\xFFw\n1,x\n", true);
        let s = spec(&[(0, 0)], &[1]);
        let no = AtomicBool::new(false);
        let j = Join::new(&l, 2, |i| i, true, &r, true, &s, &AtomicU64::new(0), &no).unwrap();
        let o = j.save(&d.0.join("out"), false, &AtomicU64::new(0), &no).unwrap();
        assert_eq!((o.saved, o.lossy_rows, o.first_lossy), (false, 1, Some(0)));
    }

    #[test]
    fn changed_documents_and_filtered_rows_are_joined_as_shown() {
        let d = Dir::new();
        let l = d.doc("l", b"k,v\n1,a\n2,b\n3,c\n", true);
        let r = d.doc("r", b"x,k,w\n0,1,p\n0,1,q\n0,3,r\n", true);
        // Right: its first column and its first data row are gone.
        let cut = |doc: &Document, change: &dyn Fn(&mut crate::shape::Shape)| {
            let mut e = crate::doc::Edits::default();
            change(&mut e.shape);
            doc.with_edits(e)
        };
        let r = cut(&r, &|s| {
            s.cols = Some(crate::shape::Columns::all().without(&[0]).into());
            s.order = Some(crate::shape::Order::all(4).without(std::slice::from_ref(&(1..2))).into());
        });
        assert_eq!(d.join(&l, &r, &spec(&[(0, 0)], &[1])).1, "k,v,w\n1,a,q\n2,b,\n3,c,r\n");
        let rows = [0usize, 3, 1];
        let s = spec(&[(0, 0)], &[1]);
        let no = AtomicBool::new(false);
        let j = Join::new(&l, 3, |i| rows[i], true, &r, true, &s, &AtomicU64::new(0), &no).unwrap();
        j.save(&d.0.join("view"), true, &AtomicU64::new(0), &no).unwrap();
        assert_eq!(std::fs::read_to_string(d.0.join("view")).unwrap(), "k,v,w\n3,c,r\n1,a,q\n");
    }

    #[test]
    fn files_differ_in_encoding_delimiter_and_quotes() {
        let d = Dir::new();
        let l = d.doc("l", &EUC_KR.encode("키,값\r\n서울,1\r\n부산,2\r\n").0, true);
        let r = d.doc("r", "도시\t메모\n서울\t가,\"나\"\n부산\t\u{1F600}\n".as_bytes(), false);
        assert!(l.enc == EUC_KR && r.enc == UTF_8);
        let s = spec(&[(0, 0)], &[1]);
        assert_eq!(d.join(&l, &r, &s).1, "키,값,메모\r\n서울,1,\"가,\"\"나\"\"\"\r\n부산,2,?\r\n");
        let no = AtomicBool::new(false);
        let j = Join::new(&l, 3, |i| i, true, &r, true, &s, &AtomicU64::new(0), &no).unwrap();
        let o = j.save(&d.0.join("lossy"), false, &AtomicU64::new(0), &no).unwrap();
        assert_eq!((o.saved, o.lossy_rows, o.first_lossy), (false, 1, Some(2)));
        assert!(!d.0.join("lossy").exists());
        let (_, back) = d.join(&r, &l, &spec(&[(0, 0)], &[1]));
        assert_eq!(back, "도시\t메모\t값\n서울\t\"가,\"\"나\"\"\"\t1\n부산\t\u{1F600}\t2\n");
    }

    #[test]
    fn headers_can_be_missing_on_either_side() {
        let d = Dir::new();
        let l = d.doc("l", b"1,a\n2,b\n", true);
        let r = d.doc("r", b"1,x\n2,y\n", true);
        let s = spec(&[(0, 0)], &[1, 1]);
        assert_eq!(d.join_headers(&l, &r, &s, false, false).1, "1,a,x,x\n2,b,y,y\n");
        assert_eq!(d.join_headers(&l, &r, &s, true, false).1, "1,a,col1,col1_r\n2,b,y,y\n");
        assert_eq!(d.join_headers(&l, &r, &s, false, true).1, "1,a,,\n2,b,y,y\n");
    }

    #[test]
    fn too_many_rows_are_counted_but_not_written() {
        let d = Dir::new();
        let l = d.doc("l", "k\n".repeat(70_000).as_bytes(), true);
        let s = spec(&[(0, 0)], &[0]);
        let no = AtomicBool::new(false);
        let j = Join::new(&l, l.row_count(), |i| i, false, &l, false, &s, &AtomicU64::new(0), &no).unwrap();
        assert_eq!((j.summary.rows, j.summary.too_many), (4_900_000_000, true));
        assert_eq!(j.save(&d.0.join("out"), true, &AtomicU64::new(0), &no).unwrap_err(), "the result has too many rows");
        let r = Join::new(&l, l.row_count(), |i| i, false, &l, false, &s, &AtomicU64::new(0), &AtomicBool::new(true));
        assert_eq!(r.err().unwrap(), "cancelled");
    }

    #[test]
    fn results_of_messy_files_read_back_the_same() {
        let mut seed = 11u64;
        let mut next = move |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let d = Dir::new();
        let pieces = ["a", "1", ",", ",", "\"", "\"", "\r", "|", "||", "\u{b6}", "가", " ", "\n", "\n1,"];
        let open_with = |name: &str, quote_aware, delimiter: &str| {
            let path = d.0.join(name);
            Document::open_with(path.to_str().unwrap(), quote_aware, Some(delimiter), None, &AtomicU64::new(0), &AtomicBool::new(false)).unwrap()
        };
        for round in 0..300 {
            let mut doc = |name: &str| {
                let text: String = (0..next(40) + 1).map(|_| pieces[next(pieces.len())]).collect();
                let enc = [UTF_8, EUC_KR][next(2)];
                let quote_aware = next(4) > 0;
                drop(d.doc(name, &enc.encode(&format!("1,가\n{text}")).0, quote_aware));
                open_with(name, quote_aware, [",", ",", "||", "\u{b6}"][next(4)])
            };
            let (l, r) = (doc("l"), doc("r"));
            let s = spec(&[(0, 0)], &[1, 0]);
            let no = AtomicBool::new(false);
            let j = Join::new(&l, l.row_count(), |i| i, false, &r, false, &s, &AtomicU64::new(0), &no).unwrap();
            let out = d.0.join("out");
            j.save(&out, true, &AtomicU64::new(0), &no).unwrap();
            let mut want = Vec::new();
            let mut at = 0;
            for i in 0..j.summary.rows as usize {
                let (a, b) = j.pair(&mut at, i);
                let mut row = l.full_cells(a);
                row.resize(j.width, String::new());
                let cells = b.map_or(Vec::new(), |b| r.full_cells(b));
                row.extend([1, 0].map(|c| cells.get(c).cloned().unwrap_or_default()));
                want.push(row);
            }
            let back = open_with("out", true, &l.delimiter());
            let got: Vec<_> = (0..back.row_count()).map(|i| back.full_cells(i)).collect();
            assert_eq!(got, want, "round {round}: {:?} {:?}", std::fs::read(d.0.join("l")), l.delimiter());
        }
    }

    #[test]
    fn agrees_with_a_plain_double_loop() {
        let mut seed = 7u64;
        let mut next = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let d = Dir::new();
        for round in 0..30 {
            let mut table = |rows: u64| -> Vec<Vec<String>> {
                (0..rows).map(|i| vec![format!("k{}", next(20)), format!("v{i}")]).collect()
            };
            let (l, r) = (table(3000), table(round * 3));
            let csv = |t: &[Vec<String>]| t.iter().fold("k,v\n".to_string(), |s, r| s + &r.join(",") + "\n");
            let (ld, rd) = (d.doc("l", csv(&l).as_bytes(), true), d.doc("r", csv(&r).as_bytes(), true));
            let mut s = spec(&[(0, 0)], &[1]);
            (s.inner, s.first_only) = (round % 2 == 0, round % 3 == 0);
            let mut want = "k,v,v_r\n".to_string();
            for a in &l {
                let limit = if s.first_only { 1 } else { usize::MAX };
                let hits: Vec<_> = r.iter().filter(|b| b[0] == a[0]).take(limit).collect();
                hits.iter().for_each(|b| want += &format!("{},{},{}\n", a[0], a[1], b[1]));
                if hits.is_empty() && !s.inner {
                    want += &format!("{},{},\n", a[0], a[1]);
                }
            }
            assert_eq!(d.join(&ld, &rd, &s).1, want);
        }
    }
}
