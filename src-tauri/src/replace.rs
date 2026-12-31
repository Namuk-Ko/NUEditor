//! Replacing text in cells. A changed row is rebuilt from its cells, with the
//! cells that did not change copied byte for byte, and kept in memory as a
//! `doc::Edits` entry; the file itself is never written to. Typing into one
//! cell works the same way.

use crate::doc::{self, Document, MAX_RECORD_BYTES};
use crate::matcher::Matcher;
use crate::parse;
use crate::shape::{Columns, Layout, Order, Part, Shape};
use encoding_rs::{Encoding, UTF_8};
use rayon::prelude::*;
use serde::Deserialize;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::collections::HashMap;
use std::sync::Arc;

/// Rows per step; cancellation and progress are checked between steps.
const CHUNK: usize = 1 << 16;

/// What to replace with what, and where.
#[derive(Clone, PartialEq, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Spec {
    pub find: String,
    pub with: String,
    #[serde(default)]
    pub regex: bool,
    #[serde(default)]
    pub match_case: bool,
    /// One column, or every column.
    pub column: Option<usize>,
}

enum Re {
    Bytes(regex::bytes::Regex),
    Text(regex::Regex),
}

/// What became of one cell.
enum Cell {
    NoMatch,
    /// It matched, but the result cannot be written back: bytes that do not
    /// decode in a CP949 file, or a delimiter or line break in a file read
    /// without quotes.
    Unwritable,
    Changed(Vec<u8>, usize),
}

/// A `Spec` ready to run on a document's rows.
pub struct Replacer {
    enc: &'static Encoding,
    re: Re,
    with: String,
    /// `$1` and `${name}` in `with` stand for groups.
    expand: bool,
    /// Finds rows with a match quickly. None for a regex, which every row
    /// is tested with anyway.
    rows: Option<Matcher>,
    column: Option<usize>,
}

/// A row after replacing.
pub struct RowChange {
    pub rec: Vec<u8>,
    pub cells: usize,
    pub hits: usize,
    pub unwritable: usize,
}

impl Replacer {
    pub fn new(enc: &'static Encoding, spec: &Spec) -> Result<Self, String> {
        if spec.find.is_empty() {
            return Err("nothing to replace".into());
        }
        if enc.encode(&spec.with).2 {
            return Err(format!("the replacement does not exist in {}", enc.name()));
        }
        let pattern = if spec.regex { spec.find.clone() } else { regex::escape(&spec.find) };
        let error = |e: regex::Error| {
            if spec.regex { format!("invalid regex: {e}") } else { "text is too long".to_string() }
        };
        let re = if enc == UTF_8 {
            Re::Bytes(
                regex::bytes::RegexBuilder::new(&pattern).case_insensitive(!spec.match_case).build().map_err(error)?,
            )
        } else {
            Re::Text(regex::RegexBuilder::new(&pattern).case_insensitive(!spec.match_case).build().map_err(error)?)
        };
        let rows = if spec.regex { None } else { Some(Matcher::new(enc, &spec.find, spec.match_case)?) };
        Ok(Self { enc, re, with: spec.with.clone(), expand: spec.regex, rows, column: spec.column })
    }

    fn cell(&self, value: &[u8]) -> Cell {
        match &self.re {
            Re::Bytes(re) => {
                let hits = re.find_iter(value).count();
                if hits == 0 {
                    return Cell::NoMatch;
                }
                let with = self.with.as_bytes();
                let out = if self.expand {
                    re.replace_all(value, with)
                } else {
                    re.replace_all(value, regex::bytes::NoExpand(with))
                };
                Cell::Changed(out.into_owned(), hits)
            }
            Re::Text(re) => {
                // Bytes that do not decode would come back as U+FFFD.
                let Some(text) = self.enc.decode_without_bom_handling_and_without_replacement(value) else {
                    return if re.is_match(&self.enc.decode_without_bom_handling(value).0) {
                        Cell::Unwritable
                    } else {
                        Cell::NoMatch
                    };
                };
                let hits = re.find_iter(&text).count();
                if hits == 0 {
                    return Cell::NoMatch;
                }
                let out = if self.expand {
                    re.replace_all(&text, self.with.as_str())
                } else {
                    re.replace_all(&text, regex::NoExpand(&self.with))
                };
                // Only text from the cell and from `with` is in `out`, and both
                // exist in the encoding.
                Cell::Changed(self.enc.encode(&out).0.into_owned(), hits)
            }
        }
    }

    /// `rec` with every match replaced, or None if nothing matches.
    pub fn rewrite(&self, doc: &Document, rec: &[u8]) -> Option<RowChange> {
        if let Some(m) = &self.rows {
            if !doc.row_test(m).matches_record(rec) {
                return None;
            }
        }
        let mut change = RowChange { rec: Vec::new(), cells: 0, hits: 0, unwritable: 0 };
        let mut copied = 0;
        for (k, (s, e)) in doc.cell_spans(rec).enumerate() {
            if self.column.is_some_and(|c| c != k) {
                continue;
            }
            let raw = &rec[s..e];
            let value = parse::cell_value(raw, doc.quote_aware);
            let (new, hits) = match self.cell(&value) {
                Cell::NoMatch => continue,
                Cell::Unwritable => {
                    change.unwritable += 1;
                    continue;
                }
                Cell::Changed(new, hits) => (new, hits),
            };
            if new[..] == value[..] {
                continue;
            }
            if !write_cell(doc, raw, &new, &rec[copied..s], &mut change.rec) {
                change.unwritable += 1;
                continue;
            }
            copied = e;
            change.cells += 1;
            change.hits += hits;
        }
        if change.cells == 0 && change.unwritable == 0 {
            return None;
        }
        change.rec.extend_from_slice(&rec[copied..]);
        Some(change)
    }
}

/// Appends `before` and then a raw cell holding `value`, quoted where it has
/// to be or where the old cell was. False, with nothing appended, if a file
/// read without quotes cannot hold `value` in one cell.
fn write_cell(doc: &Document, old_raw: &[u8], value: &[u8], before: &[u8], out: &mut Vec<u8>) -> bool {
    let special = value.iter().any(|&b| b == b'\n' || b == b'\r') || doc.delim().clashes(value);
    if !doc.quote_aware {
        // Rows end at a line feed; a CR before it would join the line end.
        if value.contains(&b'\n') || value.ends_with(b"\r") || doc.delim().clashes(value) {
            return false;
        }
        out.extend_from_slice(before);
        out.extend_from_slice(value);
        return true;
    }
    out.extend_from_slice(before);
    if !special && !value.contains(&b'"') && old_raw.first() != Some(&b'"') {
        out.extend_from_slice(value);
        return true;
    }
    out.push(b'"');
    for &b in value {
        if b == b'"' {
            out.push(b'"');
        }
        out.push(b);
    }
    out.push(b'"');
    true
}

/// The whole text of one cell, to be edited; "" where the row has no such
/// cell.
pub fn cell_text(doc: &Document, row: usize, col: usize) -> Result<String, String> {
    if doc.is_long(row) {
        return Err("the row is too long to edit".into());
    }
    let rec = doc.full_record(row);
    let raw = parse::nth_cell(&rec, doc.delim(), doc.quote_aware, col).unwrap_or_default();
    // Bytes that do not decode would come back as U+FFFD.
    let value = parse::cell_value(raw, doc.quote_aware);
    let text = doc.enc.decode_without_bom_handling_and_without_replacement(&value);
    text.map(|t| t.into_owned()).ok_or_else(|| "the cell has broken characters".into())
}

/// The record of `row` with the cell in column `col` holding `text`. A row
/// with fewer cells gets empty ones up to it. `old` is the text the user
/// started from; a cell that holds anything else by now is left alone. None if
/// whatever was there is typed over.
pub fn set_cell(doc: &Document, row: usize, col: usize, old: Option<&str>, text: &str) -> Result<Vec<u8>, String> {
    if doc.is_long(row) {
        return Err("the row is too long to edit".into());
    }
    if let Some(old) = old {
        if cell_text(doc, row, col)? != old {
            return Err("the cell has changed".into());
        }
    }
    let rec = doc.full_record(row);
    let spans: Vec<(usize, usize)> = doc.cell_spans(&rec).collect();
    let (s, e) = spans.get(col).copied().unwrap_or((rec.len(), rec.len()));
    if text.is_empty() && col >= spans.len() {
        return Ok(rec.into_owned());
    }
    let (value, _, unmappable) = doc.enc.encode(text);
    if unmappable {
        return Err(format!("the text does not exist in {}", doc.enc.name()));
    }
    let mut before = rec[..s].to_vec();
    for _ in spans.len()..=col {
        before.extend_from_slice(doc.delim().bytes());
    }
    let mut out = Vec::with_capacity(before.len() + value.len() + rec.len() - e + 2);
    if !write_cell(doc, &rec[s..e], &value, &before, &mut out) {
        return Err("the cell cannot hold this text".into());
    }
    out.extend_from_slice(&rec[e..]);
    // Many programs skip a line with nothing in it.
    if out.is_empty() && doc.quote_aware && !rec.is_empty() {
        out.extend_from_slice(b"\"\"");
    }
    if out.len() > MAX_RECORD_BYTES {
        return Err("the row is too long to edit".into());
    }
    // Quotes that are broken elsewhere in the row could swallow the cell.
    let written = parse::nth_cell(&out, doc.delim(), doc.quote_aware, col);
    let intact = written.is_some_and(|raw| parse::cell_value(raw, doc.quote_aware) == value)
        && doc.cell_spans(&out).count() == spans.len().max(col + 1);
    if !intact {
        return Err("the cell cannot hold this text".into());
    }
    Ok(out)
}

/// A block of cells to write: which columns, and the values, which start over
/// where the block is larger than they are.
pub struct Fill {
    cols: Vec<usize>,
    /// By row, in the encoding of the file.
    values: Vec<Vec<Vec<u8>>>,
}

impl Fill {
    pub fn new(enc: &'static Encoding, cols: Vec<usize>, values: &[Vec<String>]) -> Result<Self, String> {
        if cols.is_empty() || values.is_empty() || values.iter().any(|r| r.is_empty()) {
            return Err("nothing to write".into());
        }
        let encode = |text: &String| match enc.encode(text) {
            (_, _, true) => Err(format!("the text does not exist in {}", enc.name())),
            (value, ..) => Ok(value.into_owned()),
        };
        let values = values.iter().map(|r| r.iter().map(encode).collect()).collect::<Result<_, String>>()?;
        Ok(Self { cols, values })
    }

    /// `rec` with the values for row `i` of the block, or None if it has them.
    fn rewrite(&self, doc: &Document, i: usize, rec: &[u8]) -> Result<Option<Vec<u8>>, String> {
        let values = &self.values[i % self.values.len()];
        let new: HashMap<usize, &[u8]> =
            self.cols.iter().enumerate().map(|(k, &c)| (c, &values[k % values.len()][..])).collect();
        let spans: Vec<(usize, usize)> = doc.cell_spans(rec).collect();
        // An empty value adds no cells to a shorter row.
        let end = new.iter().filter(|(_, v)| !v.is_empty()).map(|(&c, _)| c + 1).max().unwrap_or(0).max(spans.len());
        let value_of = |raw| parse::cell_value(raw, doc.quote_aware);
        let mut out = Vec::with_capacity(rec.len());
        let mut changed = false;
        for c in 0..end {
            let raw = spans.get(c).map_or(&[][..], |&(s, e)| &rec[s..e]);
            let before = if c > 0 { doc.delim().bytes() } else { &[] };
            match new.get(&c) {
                Some(&value) if value_of(raw)[..] != *value => {
                    changed = true;
                    if !write_cell(doc, raw, value, before, &mut out) {
                        return Err("the cell cannot hold this text".into());
                    }
                }
                _ => {
                    out.extend_from_slice(before);
                    out.extend_from_slice(raw);
                }
            }
        }
        if !changed {
            return Ok(None);
        }
        // Many programs skip a line with nothing in it.
        if out.is_empty() && doc.quote_aware {
            out.extend_from_slice(b"\"\"");
        }
        if out.len() > MAX_RECORD_BYTES {
            return Err("the row is too long to edit".into());
        }
        // Quotes that are broken elsewhere in the row could swallow a cell.
        let written: Vec<(usize, usize)> = doc.cell_spans(&out).collect();
        let intact = written.len() == end
            && written.iter().enumerate().all(|(c, &(s, e))| match new.get(&c) {
                Some(&value) => value_of(&out[s..e])[..] == *value,
                None => out[s..e] == *spans.get(c).map_or(&[][..], |&(s, e)| &rec[s..e]),
            });
        if !intact {
            return Err("the cell cannot hold this text".into());
        }
        Ok(Some(out))
    }
}

/// Changed rows by id.
type Changes = Vec<(usize, Arc<[u8]>)>;

/// The rows that `f` changes among `count`, the `i`th having the id
/// `row_at(i)`. All or none: fails if a cell cannot be written, or if the rows
/// need more than `budget` bytes.
pub fn fill<R>(
    doc: &Document,
    f: &Fill,
    count: usize,
    row_at: R,
    budget: usize,
    done: &AtomicU64,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Changes, String>
where
    R: Fn(usize) -> usize + Sync,
{
    let mut out = Vec::new();
    let mut used = 0;
    let mut lo = 0;
    while lo < count {
        if cancelled() {
            return Err("cancelled".into());
        }
        let hi = (lo + CHUNK).min(count);
        let rows: Vec<(usize, Vec<u8>)> = (lo..hi)
            .into_par_iter()
            .filter_map(|i| {
                let row = row_at(i);
                if doc.is_long(row) {
                    return Some(Err("the row is too long to edit".to_string()));
                }
                f.rewrite(doc, i, &doc.full_record(row)).map(|rec| rec.map(|rec| (row, rec))).transpose()
            })
            .collect::<Result<_, _>>()?;
        for (row, rec) in rows {
            used += doc::entry_bytes(&rec);
            if used > budget {
                return Err("too many changes to keep in memory".into());
            }
            out.push((row, rec.into()));
        }
        done.store(hi as u64, Relaxed);
        lo = hi;
    }
    Ok(out)
}

/// What a replace would do, and the rows it would change.
#[derive(Default)]
pub struct Preview {
    pub rows: u64,
    pub cells: u64,
    pub hits: u64,
    /// Cells left as they are, as their result cannot be written back.
    pub unwritable: u64,
    /// Rows with a match that are too long to change in memory.
    pub long_rows: u64,
    /// The changes need more than the memory allowed. They are not kept, so
    /// `changes` is empty.
    pub too_big: bool,
    pub changes: Changes,
}

/// Runs `r` over `count` rows, the `i`th having the id `row_at(i)`, and
/// keeps the changed rows while they fit in `budget` bytes.
pub fn preview<R>(
    doc: &Document,
    r: &Replacer,
    count: usize,
    row_at: R,
    budget: usize,
    done: &AtomicU64,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Preview, String>
where
    R: Fn(usize) -> usize + Sync,
{
    let mut p = Preview::default();
    let mut used = 0usize;
    let mut lo = 0;
    while lo < count {
        if cancelled() {
            return Err("cancelled".into());
        }
        let hi = (lo + CHUNK).min(count);
        let found: Vec<(usize, Option<RowChange>)> = (lo..hi)
            .into_par_iter()
            .filter_map(|i| {
                let row = row_at(i);
                if doc.is_long(row) {
                    // The cut record tells whether there is a match in reach.
                    return r.rewrite(doc, &doc.record(row)).map(|_| (row, None));
                }
                r.rewrite(doc, &doc.full_record(row)).map(|c| (row, Some(c)))
            })
            .collect();
        for (row, change) in found {
            let Some(c) = change else {
                p.long_rows += 1;
                continue;
            };
            p.unwritable += c.unwritable as u64;
            if c.cells == 0 {
                continue;
            }
            p.rows += 1;
            p.cells += c.cells as u64;
            p.hits += c.hits as u64;
            if p.too_big {
                continue;
            }
            used += doc::entry_bytes(&c.rec);
            if used > budget {
                p.too_big = true;
                p.changes = Vec::new();
                continue;
            }
            p.changes.push((row, c.rec.into()));
        }
        done.store(hi as u64, Relaxed);
        lo = hi;
    }
    Ok(p)
}

/// One step to undo or to do again.
#[derive(Default)]
pub(crate) struct Step {
    /// Each row to change, with what it becomes (None: as in the file).
    pub rows: Vec<(usize, Option<doc::Row>)>,
    pub shape: Reshape,
}

/// What a step does to the rows or columns there are.
#[derive(Default)]
pub(crate) enum Reshape {
    #[default]
    None,
    /// Rows to put back.
    Rows(Vec<Part>),
    /// The places of rows to take out, in order and apart.
    Out(Vec<std::ops::Range<usize>>),
    /// Back to the columns before.
    Columns,
    /// On to the columns that were taken back.
    Again(Arc<Layout>),
}

/// Puts `changes` into a copy of `edits`. Returns the new edits and the step
/// that undoes them.
pub(crate) fn commit(edits: &doc::Edits, changes: Changes, version: u64) -> (doc::Edits, Step) {
    let mut next = edits.clone();
    let mut rows = Vec::with_capacity(changes.len());
    let layout = edits.layout();
    for (row, rec) in changes {
        next.bytes += doc::entry_bytes(&rec);
        let old = next.rows.insert(row, doc::Row { rec, layout });
        if let Some(o) = &old {
            next.bytes -= doc::entry_bytes(&o.rec);
        }
        rows.push((row, old));
    }
    next.version = version;
    (next, Step { rows, shape: Reshape::None })
}

/// The rows of `doc` as an `Order`, also if they are those of the file.
fn order_of(doc: &Document) -> Arc<Order> {
    doc.edits().shape.order.clone().unwrap_or_else(|| Arc::new(Order::all(doc.file_rows())))
}

/// `edits` with another shape.
fn reshaped(edits: &doc::Edits, shape: Shape, version: u64) -> doc::Edits {
    let mut next = edits.clone();
    next.bytes = next.bytes + shape.bytes() - edits.shape.bytes();
    next.shape = shape;
    next.version = version;
    next
}

/// Deletes the rows at the places `gone`, which are in order and apart, if
/// that takes at most `budget` bytes. Otherwise like `commit`.
pub(crate) fn delete_rows(
    doc: &Document,
    gone: &[std::ops::Range<usize>],
    budget: usize,
    version: u64,
) -> Result<(doc::Edits, Step), String> {
    let old = order_of(doc);
    // The new order takes the place of the old one; the step keeps the rest.
    if old.bytes_after(2 * gone.len()) > budget {
        return Err("too many changes to keep in memory".into());
    }
    let order = Some(Arc::new(old.without(gone)));
    let shape = Shape { order, cols: doc.edits().shape.cols.clone() };
    let step = Step { rows: Vec::new(), shape: Reshape::Rows(old.parts(gone)) };
    Ok((reshaped(doc.edits(), shape, version), step))
}

/// Deletes the columns `gone`, which are in order, like `commit`.
pub(crate) fn delete_columns(doc: &Document, gone: &[usize], version: u64) -> (doc::Edits, Step) {
    let Shape { order, cols: old } = doc.edits().shape.clone();
    let cols = old.as_ref().map_or_else(|| Columns::all().without(gone), |c| c.without(gone));
    let step = Step { rows: Vec::new(), shape: Reshape::Columns };
    (reshaped(doc.edits(), Shape { order, cols: Some(Arc::new(cols)) }, version), step)
}

/// Adds `count` empty rows at place `at`, with as many cells as the row at
/// place `like`, or as the first one if that has more. Like `delete_rows`.
pub(crate) fn add_rows(
    doc: &Document,
    at: usize,
    count: usize,
    like: usize,
    budget: usize,
    version: u64,
) -> Result<(doc::Edits, Step), String> {
    let cells = |pos| doc.cell_spans(&doc.record(doc.id_at(pos))).count();
    let rec = match cells(like).max(cells(0)) {
        // Many programs skip a line with nothing in it.
        1 if doc.quote_aware => b"\"\"".to_vec(),
        n => doc.delim().bytes().repeat(n - 1),
    };
    let old = order_of(doc);
    let each = doc::entry_bytes(&rec) + 16;
    if each.saturating_mul(count).saturating_add(old.bytes_after(2)) > budget {
        return Err("too many changes to keep in memory".into());
    }
    let ids = doc.id_end()..doc.id_end() + count;
    let rec: Arc<[u8]> = rec.into();
    let (edits, step) = commit(doc.edits(), ids.clone().map(|id| (id, rec.clone())).collect(), version);
    let order = Some(Arc::new(old.with(&[Part { pos: at, ids }])));
    let shape = Shape { order, cols: edits.shape.cols.clone() };
    Ok((reshaped(&edits, shape, version), Step { shape: Reshape::Out(std::iter::once(at..at + count).collect()), ..step }))
}

/// Adds an empty column before column `at`, like `commit`. `name` is the row
/// with the column names and the name to put there.
pub(crate) fn add_column(
    doc: &Document,
    at: usize,
    name: Option<(usize, &str)>,
    version: u64,
) -> Result<(doc::Edits, Step), String> {
    // Only quotes could keep such a cell apart from what follows.
    if !doc.quote_aware && doc.delim().can_clash() {
        let clashes = |pos| {
            let rec = doc.full_record(doc.id_at(pos));
            let last = doc.cell_spans(&rec).enumerate().last();
            last.is_some_and(|(c, (s, e))| c + 1 == at && doc.delim().clashes(&rec[s..e]))
        };
        if (0..doc.row_count()).into_par_iter().any(clashes) {
            return Err("a cell would run into the new column".into());
        }
    }
    let Shape { order, cols: old } = doc.edits().shape.clone();
    let cols = old.as_ref().map_or_else(|| Columns::all().with(at), |c| c.with(at));
    let mut edits = reshaped(doc.edits(), Shape { order, cols: Some(Arc::new(cols)) }, version);
    let mut rows = Vec::new();
    if let Some((head, name)) = name.filter(|(_, name)| !name.is_empty()) {
        let rec = set_cell(&doc.with_edits(edits.clone()), head, at, Some(""), name)?;
        let (named, step) = commit(&edits, vec![(head, rec.into())], version);
        (edits, rows) = (named, step.rows);
    }
    Ok((edits, Step { rows, shape: Reshape::Columns }))
}

/// Takes `step`, the last one, on a copy of the changes of `doc`. Returns the
/// new edits and the step that takes it back.
pub(crate) fn turn(doc: &Document, step: Step, version: u64) -> (doc::Edits, Step) {
    let edits = doc.edits();
    let mut next = edits.clone();
    let mut rows = Vec::with_capacity(step.rows.len());
    for (row, new) in step.rows.into_iter().rev() {
        let old = match new {
            Some(new) => {
                next.bytes += doc::entry_bytes(&new.rec);
                next.rows.insert(row, new)
            }
            None => next.rows.remove(&row),
        };
        if let Some(o) = &old {
            next.bytes -= doc::entry_bytes(&o.rec);
        }
        rows.push((row, old));
    }
    let Shape { order, cols } = edits.shape.clone();
    let some = |order: Order| Some(order).filter(|o| !o.is_file(doc.file_rows())).map(Arc::new);
    let (shape, back) = match step.shape {
        Reshape::None => (Shape { order, cols }, Reshape::None),
        Reshape::Rows(parts) => {
            let places = parts.iter().map(|p| p.pos..p.pos + p.ids.len()).collect::<Vec<_>>();
            (Shape { order: some(order_of(doc).with(&parts)), cols }, Reshape::Out(joined(places)))
        }
        Reshape::Out(places) => {
            let old = order_of(doc);
            (Shape { order: some(old.without(&places)), cols }, Reshape::Rows(old.parts(&places)))
        }
        Reshape::Columns => {
            let last = cols.as_ref().expect("the columns were changed").last();
            (Shape { order, cols: cols.and_then(|c| c.before()).map(Arc::new) }, Reshape::Again(last))
        }
        Reshape::Again(layout) => {
            let cols = cols.map_or_else(|| Columns::all().and(layout.clone()), |c| c.and(layout.clone()));
            (Shape { order, cols: Some(Arc::new(cols)) }, Reshape::Columns)
        }
    };
    next = reshaped(&next, shape, version);
    (next, Step { rows, shape: back })
}

/// Ranges in order, with those that touch made one.
fn joined(ranges: Vec<std::ops::Range<usize>>) -> Vec<std::ops::Range<usize>> {
    let mut out: Vec<std::ops::Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        match out.last_mut() {
            Some(last) if last.end == r.start => last.end = r.end,
            _ => out.push(r),
        }
    }
    out
}

/// Memory a step keeps alive: what it would bring back.
pub(crate) fn step_bytes(step: &Step) -> usize {
    let rows: usize = step.rows.iter().map(|(_, old)| old.as_ref().map_or(16, |o| doc::entry_bytes(&o.rec))).sum();
    rows + match &step.shape {
        Reshape::Rows(parts) => parts.len() * size_of::<Part>(),
        Reshape::Out(places) => places.len() * size_of::<std::ops::Range<usize>>(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{save, text, view};
    use encoding_rs::EUC_KR;
    use std::sync::atomic::AtomicBool;

    struct Temp(Vec<std::path::PathBuf>);
    impl Drop for Temp {
        fn drop(&mut self) {
            for p in &self.0 {
                let _ = std::fs::remove_file(p);
            }
        }
    }

    fn path(tmp: &mut Temp) -> std::path::PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!("nu_replace_{}_{}.csv", std::process::id(), N.fetch_add(1, Relaxed)));
        tmp.0.push(p.clone());
        p
    }

    fn open(tmp: &mut Temp, bytes: &[u8], quote_aware: bool) -> Document {
        let p = path(tmp);
        std::fs::write(&p, bytes).unwrap();
        Document::open(p.to_str().unwrap(), quote_aware, &AtomicU64::new(0), &AtomicBool::new(false)).unwrap()
    }

    fn spec(find: &str, with: &str) -> Spec {
        Spec { find: find.into(), with: with.into(), regex: false, match_case: false, column: None }
    }

    /// Previews `s` over every row but the header.
    fn run(doc: &Document, s: &Spec, budget: usize) -> Preview {
        let r = Replacer::new(doc.enc, s).unwrap();
        let n = doc.row_count();
        preview(doc, &r, n - 1, |i| i + 1, budget, &AtomicU64::new(0), &|| false).unwrap()
    }

    /// Replaces `s` and returns the new document and the undo step.
    fn apply(doc: &Document, s: &Spec) -> (Document, Step) {
        let p = run(doc, s, usize::MAX);
        let (edits, step) = commit(doc.edits(), p.changes, doc.edits().version + 1);
        (doc.with_edits(edits), step)
    }

    fn cells(doc: &Document) -> Vec<Vec<String>> {
        doc.rows(0, doc.row_count(), 1000)
    }

    const PEOPLE: &str = "name,city,note\nkim,Seoul,\"a, b\"\nlee,seoul,\"say \"\"hi\"\"\"\npark,Busan,seoul\n";

    #[test]
    fn counts_and_replaces_ignoring_case_but_not_the_header() {
        let mut tmp = Temp(Vec::new());
        let doc = open(&mut tmp, PEOPLE.replace("city", "seoul city").as_bytes(), true);
        let p = run(&doc, &spec("seoul", "Busan"), usize::MAX);
        assert_eq!((p.rows, p.cells, p.hits, p.unwritable, p.long_rows, p.too_big), (3, 3, 3, 0, 0, false));
        let (doc, _) = apply(&doc, &spec("seoul", "Busan"));
        let c = cells(&doc);
        assert_eq!(c[0][1], "seoul city");
        assert_eq!((c[1][1].as_str(), c[2][1].as_str(), c[3][2].as_str()), ("Busan", "Busan", "Busan"));
        // Cells that did not change keep their quotes and bytes.
        assert_eq!(doc.full_record(2)[..], b"lee,Busan,\"say \"\"hi\"\"\""[..]);
    }

    #[test]
    fn one_column_and_matching_case() {
        let mut tmp = Temp(Vec::new());
        let doc = open(&mut tmp, PEOPLE.as_bytes(), true);
        let s = Spec { column: Some(1), match_case: true, ..spec("seoul", "X") };
        let (doc, _) = apply(&doc, &s);
        let c = cells(&doc);
        assert_eq!((c[1][1].as_str(), c[2][1].as_str(), c[3][2].as_str()), ("Seoul", "X", "seoul"));
    }

    #[test]
    fn regex_groups_and_quoting_of_new_values() {
        let mut tmp = Temp(Vec::new());
        let doc = open(&mut tmp, b"id,v\n1,12-34\n2,5-6x\n3,none\n", true);
        let s = Spec { regex: true, ..spec(r"(\d+)-(\d+)", "$2-$1") };
        let (doc, _) = apply(&doc, &s);
        assert_eq!(cells(&doc)[1..3], [vec!["1", "34-12"], vec!["2", "6-5x"]]);
        // A value that gets a delimiter, quote or line break is quoted.
        let (doc, _) = apply(&doc, &spec("34-12", "a,\"b\"\nc"));
        assert_eq!(doc.full_record(1)[..], b"1,\"a,\"\"b\"\"\nc\""[..]);
        assert_eq!(cells(&doc)[1][1], "a,\"b\"\nc");
        // ${1}x is group 1 then x; $1x would be a group named "1x".
        let s = Spec { regex: true, ..spec(r"^(\d)$", "${1}0") };
        let (doc, _) = apply(&doc, &s);
        assert_eq!(cells(&doc)[3][0], "30");
    }

    #[test]
    fn a_file_read_without_quotes_skips_cells_it_cannot_hold() {
        let mut tmp = Temp(Vec::new());
        let doc = open(&mut tmp, b"h,v\nab,x\nab,y\n", false);
        let p = run(&doc, &spec("a", ","), usize::MAX);
        assert_eq!((p.rows, p.unwritable), (0, 2));
        let p = run(&doc, &spec("a", "-"), usize::MAX);
        assert_eq!((p.rows, p.unwritable), (2, 0));
    }

    #[test]
    fn cp949_file_and_unknown_characters() {
        let mut tmp = Temp(Vec::new());
        let doc = open(&mut tmp, &text::encode(EUC_KR, "이름,도시\n홍길동,서울\n김,서울시\n"), true);
        assert_eq!(doc.enc, EUC_KR);
        let (doc, _) = apply(&doc, &spec("서울", "부산"));
        assert_eq!(cells(&doc)[1..], [vec!["홍길동", "부산"], vec!["김", "부산시"]]);
        assert_eq!(doc.full_record(1)[..], text::encode(EUC_KR, "홍길동,부산")[..]);
        let err = Replacer::new(EUC_KR, &spec("부산", "\u{1F600}")).err().unwrap();
        assert!(err.starts_with("the replacement does not exist in"));
        assert_eq!(Replacer::new(EUC_KR, &spec("", "x")).err().unwrap(), "nothing to replace");
    }

    #[test]
    fn search_filter_and_sort_see_the_new_values() {
        let mut tmp = Temp(Vec::new());
        let doc = open(&mut tmp, b"k,v\na,zebra\nb,apple\nc,mango\n", true);
        let (doc, _) = apply(&doc, &spec("zebra", "aardvark"));
        let m = Matcher::new(doc.enc, "aardvark", false).unwrap();
        assert_eq!(doc.find(&m, 0), Some(1));
        assert_eq!(doc.find_back(&m, 0), Some(1));
        let old = Matcher::new(doc.enc, "zebra", false).unwrap();
        assert_eq!(doc.find(&old, 0), None);
        let f = view::Filter { column: Some(1), op: view::Op::Contains, value: "aard".into(), match_case: false };
        let f = view::Filters { conditions: vec![f], any: false };
        assert_eq!(view::filter(&doc, 1, &f, &AtomicU64::new(0), &|| false).unwrap(), vec![1]);
        let sorted = view::sort(&doc, &[1, 2, 3], 1, false, &AtomicU64::new(0), &|| false).unwrap();
        assert_eq!(sorted, vec![1, 2, 3]);
        let sorted = view::sort(&doc, &[1, 2, 3], 1, true, &AtomicU64::new(0), &|| false).unwrap();
        assert_eq!(sorted, vec![3, 2, 1]);
    }

    #[test]
    fn find_sees_a_changed_row_before_a_later_file_match() {
        // Row 1 now matches; row 3 matched in the file all along.
        let mut tmp = Temp(Vec::new());
        let doc = open(&mut tmp, b"h\nold\nx\nneedle\n", true);
        let (doc, _) = apply(&doc, &spec("old", "needle"));
        let m = Matcher::new(doc.enc, "needle", false).unwrap();
        assert_eq!(doc.find(&m, 0), Some(1));
        assert_eq!(doc.find(&m, 2), Some(3));
        assert_eq!(doc.find_back(&m, 3), Some(1));
        assert_eq!(doc.find_back(&m, 0), Some(3));
        // A row whose file bytes match but whose new value does not.
        let (doc, _) = apply(&doc, &spec("needle", "pin"));
        assert_eq!(doc.find(&m, 0), None);
    }

    #[test]
    fn find_back_takes_the_last_of_changed_and_file_rows() {
        let mut tmp = Temp(Vec::new());
        let doc = open(&mut tmp, b"h\nneedle\nold\nx\nold\nneedle\n", true);
        let (doc, _) = apply(&doc, &spec("old", "needle"));
        let m = Matcher::new(doc.enc, "needle", false).unwrap();
        let back: Vec<_> = [6, 5, 4, 3, 2, 1].iter().map(|&r| doc.find_back(&m, r)).collect();
        assert_eq!(back, [Some(5), Some(4), Some(2), Some(2), Some(1), Some(5)]);
        let forward: Vec<_> = [0, 2, 3, 5].iter().map(|&r| doc.find(&m, r)).collect();
        assert_eq!(forward, [Some(1), Some(2), Some(4), Some(5)]);
    }

    #[test]
    fn sort_orders_changed_values_sharing_a_long_prefix() {
        let mut tmp = Temp(Vec::new());
        let doc = open(&mut tmp, b"v\nc\nb\na\nSeoul Metro 0\n", true);
        let s = Spec { regex: true, ..spec("^([abc])$", "Seoul Metro $1") };
        let (doc, _) = apply(&doc, &s);
        let rows: Vec<u32> = (1..5).collect();
        let sorted = view::sort(&doc, &rows, 0, false, &AtomicU64::new(0), &|| false).unwrap();
        assert_eq!(sorted, vec![4, 3, 2, 1]);
    }

    #[test]
    fn undo_brings_back_each_step() {
        let mut tmp = Temp(Vec::new());
        let doc0 = open(&mut tmp, PEOPLE.as_bytes(), true);
        let (doc1, step1) = apply(&doc0, &spec("seoul", "Busan"));
        let (doc2, step2) = apply(&doc1, &spec("busan", "Daegu"));
        assert_eq!(cells(&doc2)[1][1], "Daegu");
        let doc = doc2.with_edits(turn(&doc2, step2, 10).0);
        assert_eq!(cells(&doc), cells(&doc1));
        let doc = doc.with_edits(turn(&doc, step1, 11).0);
        assert_eq!(cells(&doc), cells(&doc0));
        assert!(doc.edits().rows.is_empty());
        assert_eq!(doc.edits().bytes, 0);
    }

    #[test]
    fn too_big_keeps_counting_but_no_rows() {
        let mut tmp = Temp(Vec::new());
        let doc = open(&mut tmp, b"h\na\na\na\n", true);
        let p = run(&doc, &spec("a", "b"), 2 * doc::entry_bytes(b"b"));
        assert_eq!((p.rows, p.too_big, p.changes.len()), (3, true, 0));
    }

    #[test]
    fn rows_too_long_are_left_alone() {
        let mut tmp = Temp(Vec::new());
        let long = format!("h\nx{}\nx\n", "y".repeat(MAX_RECORD_BYTES));
        let doc = open(&mut tmp, long.as_bytes(), true);
        let p = run(&doc, &spec("x", "z"), usize::MAX);
        assert_eq!((p.rows, p.long_rows), (1, 1));
    }

    #[test]
    fn saving_writes_the_changes_and_can_replace_on_the_way() {
        let mut tmp = Temp(Vec::new());
        let doc = open(&mut tmp, b"name,city\r\nkim,Seoul\r\nlee,Busan\r\n", true);
        let (doc, _) = apply(&doc, &spec("seoul", "Daegu"));
        let out = path(&mut tmp);
        let save = |doc: &Document, replace: Option<(&Replacer, Option<usize>)>| {
            let o = save::Options { delimiter: ",", target: save::Target::Utf8, allow_lossy: false, replace };
            save::save(doc, &out, doc.row_count(), |i| i, &o, &AtomicU64::new(0), &AtomicBool::new(false)).unwrap();
            std::fs::read_to_string(&out).unwrap()
        };
        assert_eq!(save(&doc, None), "name,city\r\nkim,Daegu\r\nlee,Busan\r\n");
        let r = Replacer::new(doc.enc, &spec("a", "4")).unwrap();
        assert_eq!(save(&doc, Some((&r, Some(0)))), "name,city\r\nkim,D4egu\r\nlee,Bus4n\r\n");
        // Another delimiter: changed rows are split and quoted like the rest.
        let o = save::Options { delimiter: "\t", target: save::Target::Utf8, allow_lossy: false, replace: None };
        let (doc, _) = apply(&doc, &spec("Daegu", "a\tb"));
        save::save(&doc, &out, doc.row_count(), |i| i, &o, &AtomicU64::new(0), &AtomicBool::new(false)).unwrap();
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "name\tcity\r\nkim\t\"a\tb\"\r\nlee\tBusan\r\n");
    }

    /// `doc` less the rows at `rows` and the columns `cols`, and the undo step.
    fn cut(doc: &Document, rows: std::ops::Range<usize>, cols: &[usize]) -> (Document, Step) {
        let (edits, step) = if cols.is_empty() {
            delete_rows(doc, &[rows], usize::MAX, 5).unwrap()
        } else {
            delete_columns(doc, cols, 5)
        };
        (doc.with_edits(edits), step)
    }

    fn saved(tmp: &mut Temp, doc: &Document, delimiter: &str) -> String {
        let out = path(tmp);
        let o = save::Options { delimiter, target: save::Target::Utf8, allow_lossy: false, replace: None };
        save::save(doc, &out, doc.row_count(), |i| doc.id_at(i), &o, &AtomicU64::new(0), &AtomicBool::new(false)).unwrap();
        std::fs::read_to_string(&out).unwrap()
    }

    #[test]
    fn deleted_rows_and_columns_are_gone_everywhere() {
        let mut tmp = Temp(vec![]);
        let doc = open(&mut tmp, b"title\nk,secret,v\na,x1,needle\nb,needle,2\nc,x3,needle\nd,x4\n", true);
        let (doc, _) = cut(&doc, 0..1, &[]);
        let (doc, _) = cut(&doc, 0..0, &[1]);
        assert_eq!(cells(&doc), [vec!["k", "v"], vec!["a", "needle"], vec!["b", "2"], vec!["c", "needle"], vec!["d"]]);
        let (doc, _) = cut(&doc, 1..2, &[]);
        let m = Matcher::new(doc.enc, "needle", false).unwrap();
        let find: Vec<_> = (0..4).map(|p| (doc.find(&m, p), doc.find_back(&m, p))).collect();
        assert_eq!(find, [(Some(2), Some(2)); 4]);
        let x = Matcher::new(doc.enc, "x", false).unwrap();
        assert_eq!((doc.find(&x, 0), doc.find_back(&x, 0)), (None, None));
        // Filters and sorts give ids; `c` is still the fifth row of the file.
        let f = view::Filter { column: None, op: view::Op::Contains, value: "needle".into(), match_case: false };
        let f = view::Filters { conditions: vec![f], any: false };
        assert_eq!(view::filter(&doc, 1, &f, &AtomicU64::new(0), &|| false).unwrap(), [4]);
        let sorted = view::sort(&doc, &doc.ids(1..4), 1, true, &AtomicU64::new(0), &|| false).unwrap();
        assert_eq!(sorted, [4, 3, 5]);
        assert_eq!(saved(&mut tmp, &doc, ","), "k,v\nb,2\nc,needle\nd\n");
        assert_eq!(saved(&mut tmp, &doc, "\t"), "k\tv\nb\t2\nc\tneedle\nd\n");
    }

    #[test]
    fn added_rows_and_columns_are_found_sorted_and_saved_in_place() {
        let mut tmp = Temp(vec![]);
        let doc0 = open(&mut tmp, b"k,v\nb,1\na\nb,3\n", true);
        let added = |doc: &Document, at, count, like| {
            let (edits, step) = add_rows(doc, at, count, like, usize::MAX, 7).unwrap();
            (doc.with_edits(edits), step)
        };
        let typed = |doc: &Document, pos, col, text| {
            let id = doc.id_at(pos);
            let rec = set_cell(doc, id, col, Some(""), text).unwrap();
            let (edits, step) = commit(doc.edits(), vec![(id, rec.into())], 8);
            (doc.with_edits(edits), step)
        };
        let (doc1, s1) = added(&doc0, 2, 2, 2);
        assert_eq!(saved(&mut tmp, &doc1, ","), "k,v\nb,1\n,\n,\na\nb,3\n");
        let (doc2, s2) = typed(&doc1, 3, 0, "b");
        let (edits, s3) = add_column(&doc2, 1, Some((0, "new, one")), 9).unwrap();
        let doc3 = doc2.with_edits(edits);
        assert_eq!(saved(&mut tmp, &doc3, ","), "k,\"new, one\",v\nb,,1\n,,\nb,,\na,\nb,,3\n");
        let (doc4, s4) = typed(&doc3, 5, 1, "x");
        let (doc5, s5) = added(&doc4, 6, 1, 5);
        assert_eq!(cells(&doc5)[5..], [["b", "x", "3"], ["", "", ""]]);

        let m = Matcher::new(doc5.enc, "b", false).unwrap();
        let find: Vec<_> = (0..7).map(|p| (doc5.find(&m, p).unwrap(), doc5.find_back(&m, p).unwrap())).collect();
        assert_eq!(find, [(1, 5), (1, 5), (3, 1), (3, 1), (5, 3), (5, 3), (1, 5)]);
        // Ids: b,1 is 1, a is 2, b,3 is 3; the added rows are 4, 5 and 6.
        let rows = doc5.ids(1..7);
        assert_eq!(rows, [1, 4, 5, 2, 3, 6]);
        let sort = |col, desc| view::sort(&doc5, &rows, col, desc, &AtomicU64::new(0), &|| false).unwrap();
        assert_eq!(sort(0, false), [2, 1, 5, 3, 4, 6]);
        assert_eq!(sort(1, false), [3, 1, 4, 5, 2, 6]);
        let f = view::Filter { column: Some(1), op: view::Op::Eq, value: "".into(), match_case: false };
        let f = view::Filters { conditions: vec![f], any: false };
        assert_eq!(view::filter(&doc5, 1, &f, &AtomicU64::new(0), &|| false).unwrap(), [1, 4, 5, 2, 6]);

        // An added row that is deleted keeps its id to itself.
        let (doc6, s6) = cut(&doc5, 2..3, &[]);
        let (doc7, s7) = added(&doc6, 0, 1, 0);
        assert_eq!(doc7.ids(0..7), [7, 0, 1, 5, 2, 3, 6]);
        let mut doc = doc7;
        for (step, was) in
            [(s7, &doc6), (s6, &doc5), (s5, &doc4), (s4, &doc3), (s3, &doc2), (s2, &doc1), (s1, &doc0)]
        {
            doc = doc.with_edits(turn(&doc, step, 20).0);
            assert_eq!(cells(&doc), cells(was));
            assert_eq!(doc.ids(0..doc.row_count()), was.ids(0..was.row_count()));
        }
        assert!(doc.edits().is_empty());
        assert_eq!(doc.edits().bytes, 0);
        assert!(add_rows(&doc, 1, 1000, 1, 1000, 1).is_err());
    }

    #[test]
    fn a_column_is_refused_where_a_cell_could_not_be_kept_apart() {
        let mut tmp = Temp(vec![]);
        let mut doc = open(&mut tmp, b"a||b\nc||d|\ne|\n", false);
        doc.set_delimiter("||").unwrap();
        let try_at = |at| add_column(&doc, at, Some((0, "")), 1).map(|(edits, _)| cells(&doc.with_edits(edits)));
        assert_eq!(try_at(0).unwrap(), [vec!["", "a", "b"], vec!["", "c", "d|"], vec!["", "e|"]]);
        assert!(try_at(1).is_err());
        assert!(try_at(2).is_err());
        assert!(try_at(3).is_ok());
    }

    #[test]
    fn changes_before_and_after_a_deletion_undo_in_turn() {
        let mut tmp = Temp(vec![]);
        let doc0 = open(&mut tmp, b"a,b,c\n1,x,3\n4,x,6\n7,8,9\n", true);
        let (doc1, s1) = apply(&doc0, &spec("x", "y"));
        let (doc2, s2) = cut(&doc1, 0..0, &[0]);
        let rec = set_cell(&doc2, 2, 1, Some("6"), "six").unwrap();
        assert_eq!(rec, b"y,six");
        let (edits, s3) = commit(doc2.edits(), vec![(2, rec.into())], 9);
        let doc3 = doc2.with_edits(edits);
        let (doc4, s4) = cut(&doc3, 1..2, &[]);
        let (doc5, s5) = cut(&doc4, 0..0, &[0]);
        assert_eq!(cells(&doc5), [["c"], ["six"], ["9"]]);
        let mut doc = doc5;
        for (step, was) in [(s5, &doc4), (s4, &doc3), (s3, &doc2), (s2, &doc1), (s1, &doc0)] {
            doc = doc.with_edits(turn(&doc, step, 20).0);
            assert_eq!(cells(&doc), cells(was));
        }
        assert!(doc.edits().is_empty());
        assert_eq!(doc.edits().bytes, 0);
    }

    #[test]
    fn every_kind_of_step_can_be_undone_and_done_again() {
        let mut tmp = Temp(vec![]);
        let mut doc = open(&mut tmp, b"a,b,c\n1,x,3\n4,x,6\n7,8,9\n", true);
        let (mut undo, mut seen) = (Vec::new(), vec![cells(&doc)]);
        let mut make = |doc: &mut Document, f: &dyn Fn(&Document) -> (doc::Edits, Step)| {
            let (edits, step) = f(doc);
            *doc = doc.with_edits(edits);
            undo.push(step);
            seen.push(cells(doc));
        };
        make(&mut doc, &|d| add_column(d, 1, Some((0, "new")), 1).unwrap());
        make(&mut doc, &|d| add_rows(d, 2, 2, 1, usize::MAX, 2).unwrap());
        make(&mut doc, &|d| {
            let f = Fill::new(d.enc, vec![1, 0], &[vec!["p".into(), "q".into()]]).unwrap();
            let rows = fill(d, &f, 3, |i| d.id_at(i + 1), usize::MAX, &AtomicU64::new(0), &|| false).unwrap();
            commit(d.edits(), rows, 3)
        });
        make(&mut doc, &|d| delete_columns(d, &[0, 2], 4));
        make(&mut doc, &|d| delete_rows(d, &[1..2, 3..5], usize::MAX, 5).unwrap());
        for _ in 0..2 {
            let mut redo = Vec::new();
            for was in seen.iter().rev().skip(1) {
                let (edits, back) = turn(&doc, undo.pop().unwrap(), 9);
                doc = doc.with_edits(edits);
                redo.push(back);
                assert_eq!(&cells(&doc), was);
            }
            assert!(doc.edits().is_empty() && doc.edits().bytes == 0);
            for is in &seen[1..] {
                let (edits, back) = turn(&doc, redo.pop().unwrap(), 9);
                doc = doc.with_edits(edits);
                undo.push(back);
                assert_eq!(&cells(&doc), is);
            }
        }
    }

    /// The rows from the second on after `values` are written over `cols`.
    fn filled(doc: &Document, cols: &[usize], values: &[&[&str]]) -> Result<Vec<(usize, String)>, String> {
        let values: Vec<Vec<String>> = values.iter().map(|r| r.iter().map(|v| v.to_string()).collect()).collect();
        let f = Fill::new(doc.enc, cols.to_vec(), &values)?;
        let rows = fill(doc, &f, doc.row_count() - 1, |i| i + 1, usize::MAX, &AtomicU64::new(0), &|| false)?;
        Ok(rows.into_iter().map(|(id, rec)| (id, text::decode(doc.enc, &rec))).collect())
    }

    #[test]
    fn a_block_is_written_in_the_order_of_the_columns_given() {
        let mut tmp = Temp(vec![]);
        let doc = open(&mut tmp, b"a,b,c\n1,\"2\",3\n4\n7,8,9\n", true);
        let out = filled(&doc, &[2, 0], &[&["x", "y,z"], &["p", "q"], &["9", "7"]]).unwrap();
        // The last row had these values already.
        assert_eq!(out, [(1, "\"y,z\",\"2\",x".into()), (2, "q,,p".into())]);
        // One value for every cell; clearing makes no row longer.
        let out = filled(&doc, &[1, 2], &[&[""]]).unwrap();
        assert_eq!(out, [(1, "1,\"\",".into()), (3, "7,,".into())]);
    }

    #[test]
    fn a_cleared_row_of_one_cell_does_not_become_an_empty_line() {
        let mut tmp = Temp(vec![]);
        let doc = open(&mut tmp, b"a\n1\n2\n", true);
        assert_eq!(filled(&doc, &[0], &[&[""]]).unwrap(), [(1, "\"\"".into()), (2, "\"\"".into())]);
        assert_eq!(edited(&doc, 1, 0, "").unwrap(), "\"\"");
    }

    #[test]
    fn a_block_is_written_as_a_whole_or_not_at_all() {
        let mut tmp = Temp(vec![]);
        let plain = open(&mut tmp, b"a,b\n1,2\n3,4\n", false);
        assert!(filled(&plain, &[0], &[&["x"], &["y,z"]]).unwrap_err().contains("cannot hold"));
        let open_quote = open(&mut tmp, b"a,b\n1,2\n1,\"open\n", true);
        assert!(filled(&open_quote, &[2], &[&["x"]]).is_err());
        let f = Fill::new(plain.enc, vec![0], &[vec!["long".into()]]).unwrap();
        let few = fill(&plain, &f, 2, |i| i + 1, 80, &AtomicU64::new(0), &|| false);
        assert!(few.unwrap_err().contains("too many changes"));
        let stopped = fill(&plain, &f, 2, |i| i + 1, 800, &AtomicU64::new(0), &|| true);
        assert_eq!(stopped.unwrap_err(), "cancelled");
        assert!(Fill::new(EUC_KR, vec![0], &[vec!["\u{1F600}".into()]]).is_err());
    }

    /// Row `row` as in the file after its cell `col` is set to `text`.
    fn edited(doc: &Document, row: usize, col: usize, text: &str) -> Result<String, String> {
        let old = doc.full_cells(row).get(col).cloned().unwrap_or_default();
        set_cell(doc, row, col, Some(&old), text).map(|rec| text::decode(doc.enc, &rec))
    }

    #[test]
    fn typing_into_a_cell_changes_only_that_cell() {
        let mut tmp = Temp(vec![]);
        let doc = open(&mut tmp, PEOPLE.as_bytes(), true);
        assert_eq!(edited(&doc, 1, 1, "Busan").unwrap(), "kim,Busan,\"a, b\"");
        assert_eq!(edited(&doc, 1, 1, "").unwrap(), "kim,,\"a, b\"");
        assert_eq!(edited(&doc, 1, 1, "x, \"y\"\r\nz").unwrap(), "kim,\"x, \"\"y\"\"\r\nz\",\"a, b\"");
        assert_eq!(edited(&doc, 1, 2, "c").unwrap(), "kim,Seoul,\"c\"");
        assert_eq!(edited(&doc, 2, 0, "\"").unwrap(), "\"\"\"\",seoul,\"say \"\"hi\"\"\"");
        assert!(set_cell(&doc, 1, 1, Some("other"), "Busan").unwrap_err().contains("has changed"));
    }

    #[test]
    fn typing_past_the_end_of_a_short_row_fills_it_up() {
        let mut tmp = Temp(vec![]);
        let doc = open(&mut tmp, b"a,b,c\n1\n\n1,\"open\n", true);
        assert_eq!(edited(&doc, 1, 2, "x").unwrap(), "1,,x");
        assert_eq!(edited(&doc, 2, 1, "x").unwrap(), ",x");
        assert_eq!(edited(&doc, 1, 2, "").unwrap(), "1");
        // The new cell would end up inside the quote that is never closed.
        assert!(edited(&doc, 3, 2, "x").is_err());
    }

    #[test]
    fn a_cell_is_left_alone_when_the_text_cannot_be_written() {
        let mut tmp = Temp(vec![]);
        let plain = open(&mut tmp, PEOPLE.as_bytes(), false);
        assert_eq!(edited(&plain, 1, 1, "\"q").unwrap(), "kim,\"q,\"a, b\"");
        assert!(edited(&plain, 1, 1, "a,b").unwrap_err().contains("cannot hold"));
        assert!(edited(&plain, 1, 1, "a\nb").unwrap_err().contains("cannot hold"));

        let mut bytes = "이름,도시\n김,".as_bytes().to_vec();
        bytes = EUC_KR.encode(std::str::from_utf8(&bytes).unwrap()).0.into_owned();
        bytes.extend_from_slice(b"\xff\n");
        let korean = open(&mut tmp, &bytes, true);
        assert_eq!(korean.enc, EUC_KR);
        assert_eq!(edited(&korean, 1, 0, "박").unwrap(), format!("박,{}", text::decode(EUC_KR, b"\xff")));
        assert!(edited(&korean, 1, 0, "\u{1F600}").unwrap_err().contains("does not exist"));
        assert!(edited(&korean, 1, 1, "x").unwrap_err().contains("broken"));

        let long = format!("a,b\n1,{}\n", "x".repeat(MAX_RECORD_BYTES));
        let long = open(&mut tmp, long.as_bytes(), false);
        assert!(edited(&long, 1, 0, "2").unwrap_err().contains("too long"));
    }

    #[test]
    fn a_typed_cell_is_saved_and_can_be_undone() {
        let mut tmp = Temp(vec![]);
        let doc = open(&mut tmp, PEOPLE.as_bytes(), true);
        let rec = set_cell(&doc, 3, 1, Some("Busan"), "부산").unwrap();
        let (edits, step) = commit(doc.edits(), vec![(3, rec.into())], 1);
        let new = doc.with_edits(edits);
        assert_eq!(cells(&new)[3], ["park", "부산", "seoul"]);
        let old = new.with_edits(turn(&new, step, 2).0);
        assert_eq!(cells(&old), cells(&doc));
        assert_eq!(old.edits().bytes, 0);
    }
}
