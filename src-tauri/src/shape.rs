//! Which rows and columns a document has after some were deleted or added. The
//! file and the changed rows keep every byte. A row keeps its number in the
//! file as its name, here called an id, while its place counts the rows there
//! are now. Added rows get ids after those of the file.

use crate::parse::{self, Delim};
use crate::save;
use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

/// Rows and columns that differ from the file; None where they do not.
#[derive(Clone, Default)]
pub(crate) struct Shape {
    pub order: Option<Arc<Order>>,
    pub cols: Option<Arc<Columns>>,
}

impl Shape {
    pub fn is_file(&self) -> bool {
        self.order.is_none() && self.cols.is_none()
    }

    pub fn bytes(&self) -> usize {
        self.order_bytes() + self.cols.as_ref().map_or(0, |c| c.bytes())
    }

    pub fn order_bytes(&self) -> usize {
        self.order.as_ref().map_or(0, |o| o.bytes_after(0))
    }
}

/// Rows with neighbouring ids, from place `pos` up to the next run.
struct Run {
    pos: usize,
    id: usize,
}

/// Rows `ids` from place `pos` on.
pub(crate) struct Part {
    pub pos: usize,
    pub ids: Range<usize>,
}

/// The rows there are, in order.
pub(crate) struct Order {
    runs: Vec<Run>,
    /// The runs by id. Empty while `runs` has them in that order, which it
    /// does until rows are added.
    by_id: Vec<u32>,
    len: usize,
}

impl Order {
    /// Every row of a file.
    pub fn all(len: usize) -> Self {
        let mut out = Self::empty(1);
        out.push(0..len);
        out
    }

    fn empty(runs: usize) -> Self {
        Self { runs: Vec::with_capacity(runs), by_id: Vec::new(), len: 0 }
    }

    /// Makes `by_id` once every run is there.
    fn indexed(mut self) -> Self {
        if !self.runs.is_sorted_by_key(|r| r.id) {
            self.by_id = (0..self.runs.len() as u32).collect();
            self.by_id.sort_unstable_by_key(|&k| self.runs[k as usize].id);
        }
        self
    }

    /// Whether ids rise with the places, as they do in a file.
    pub fn rises(&self) -> bool {
        self.by_id.is_empty()
    }

    /// Whether these are the rows of a file with `len` rows, in order.
    pub fn is_file(&self, len: usize) -> bool {
        self.len == len && (len == 0 || self.runs.len() == 1 && self.runs[0].id == 0)
    }

    /// Bytes this can take after deleting or adding `parts` stretches of rows.
    pub fn bytes_after(&self, parts: usize) -> usize {
        (self.runs.len() + parts) * (size_of::<Run>() + size_of::<u32>())
    }

    fn push(&mut self, ids: Range<usize>) {
        if ids.is_empty() {
            return;
        }
        // Rows that follow on belong to the same run.
        if self.runs.last().is_none_or(|r| r.id + self.len - r.pos != ids.start) {
            self.runs.push(Run { pos: self.len, id: ids.start });
        }
        self.len += ids.len();
    }

    /// The rows at the places in `gone`, for `with`.
    pub fn parts(&self, gone: &[Range<usize>]) -> Vec<Part> {
        let mut out = Vec::with_capacity(gone.len());
        for places in gone {
            let mut pos = places.start;
            for ids in self.ids(places.clone()) {
                let count = ids.len();
                out.push(Part { pos, ids });
                pos += count;
            }
        }
        out
    }

    /// These rows and `parts`, which are in order and name the places they
    /// have afterwards.
    pub fn with(&self, parts: &[Part]) -> Self {
        let mut out = Self::empty(self.runs.len() + parts.len());
        let mut parts = parts.iter().peekable();
        for k in 0..self.runs.len() {
            let mut id = self.runs[k].id;
            let end = id + self.end_of(k) - self.runs[k].pos;
            while id < end {
                while let Some(p) = parts.next_if(|p| p.pos == out.len) {
                    out.push(p.ids.clone());
                }
                let stop = parts.peek().map_or(end, |p| end.min(id + p.pos - out.len));
                out.push(id..stop);
                id = stop;
            }
        }
        parts.for_each(|p| out.push(p.ids.clone()));
        out.indexed()
    }

    /// These rows less the places in `gone`, which are in order and apart.
    pub fn without(&self, gone: &[Range<usize>]) -> Self {
        let mut out = Self::empty(0);
        let mut gone = gone.iter().peekable();
        for (k, run) in self.runs.iter().enumerate() {
            let end = self.end_of(k);
            let mut at = run.pos;
            while at < end {
                while gone.next_if(|r| r.end <= at).is_some() {}
                let stop = gone.peek().map_or(end, |r| r.start.clamp(at, end));
                if stop > at {
                    out.push(run.id + at - run.pos..run.id + stop - run.pos);
                }
                at = gone.peek().map_or(end, |r| if stop < end { r.end } else { end });
            }
        }
        out.indexed()
    }

    fn end_of(&self, k: usize) -> usize {
        self.runs.get(k + 1).map_or(self.len, |r| r.pos)
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// The row at place `pos`, which must be one.
    pub fn id_at(&self, pos: usize) -> usize {
        let run = &self.runs[self.runs.partition_point(|r| r.pos <= pos) - 1];
        run.id + pos - run.pos
    }

    /// Where row `id` is, or None if it was deleted.
    pub fn pos_of(&self, id: usize) -> Option<usize> {
        let k = self.nth_by_id(self.up_to(id).checked_sub(1)?)?;
        let pos = self.runs[k].pos + id - self.runs[k].id;
        (pos < self.end_of(k)).then_some(pos)
    }

    /// How many runs start at or before `id`.
    fn up_to(&self, id: usize) -> usize {
        if self.rises() {
            return self.runs.partition_point(|r| r.id <= id);
        }
        self.by_id.partition_point(|&k| self.runs[k as usize].id <= id)
    }

    fn nth_by_id(&self, n: usize) -> Option<usize> {
        if self.rises() { (n < self.runs.len()).then_some(n) } else { self.by_id.get(n).map(|&k| k as usize) }
    }

    /// The first row with an id below `end` at place `pos` or later.
    pub fn first_below(&self, end: usize, pos: usize) -> Option<usize> {
        self.ids(pos..self.len).map(|run| run.start).find(|&id| id < end)
    }

    /// The first id at or after `id` that is still there.
    pub fn next_id(&self, id: usize) -> Option<usize> {
        if self.pos_of(id).is_some() {
            return Some(id);
        }
        self.nth_by_id(self.up_to(id)).map(|k| self.runs[k].id)
    }

    /// The rows at `places` as runs of ids.
    pub fn ids(&self, places: Range<usize>) -> impl Iterator<Item = Range<usize>> + '_ {
        let first = self.runs.partition_point(|r| r.pos <= places.start).saturating_sub(1);
        (first..self.runs.len()).map_while(move |k| {
            let run = &self.runs[k];
            let (from, to) = (run.pos.max(places.start), self.end_of(k).min(places.end));
            (from < to).then(|| run.id + from - run.pos..run.id + to - run.pos)
        })
    }
}

/// Columns by their number in the file: those in `head`, then every one from
/// `tail` on, as rows can have any number of cells. Added columns have numbers
/// from `ADDED` on and are always in `head`.
pub(crate) struct Layout {
    head: Vec<usize>,
    tail: usize,
}

/// More than any row can have cells.
const ADDED: usize = 1 << 40;

impl Layout {
    fn at(&self, c: usize) -> usize {
        self.head.get(c).copied().unwrap_or_else(|| self.tail + c - self.head.len())
    }

    /// Where the columns of `now` are here.
    fn map_to(&self, now: &Layout) -> Map {
        let known: HashMap<usize, usize> = self.head.iter().enumerate().map(|(c, &col)| (col, c)).collect();
        // None if the column was added later.
        let find = |col: usize| {
            known.get(&col).copied().or_else(|| (col < ADDED).then(|| self.head.len() + col - self.tail))
        };
        Map {
            head: now.head.iter().map(|&col| find(col)).collect(),
            tail: find(now.tail).expect("the tail is a column of the file"),
        }
    }
}

/// Where the cells of the current columns are in a row kept with older ones.
pub(crate) struct Map {
    head: Vec<Option<usize>>,
    tail: usize,
}

impl Map {
    /// None if the row is older than the column.
    pub fn get(&self, c: usize) -> Option<usize> {
        self.head.get(c).copied().unwrap_or_else(|| Some(self.tail + c - self.head.len()))
    }

    /// `rec`, kept with older columns, with the current ones.
    pub fn apply<'a>(&self, rec: &'a [u8], delim: &Delim, quote_aware: bool) -> Cow<'a, [u8]> {
        if rec.is_empty() {
            return Cow::Borrowed(rec);
        }
        let mut out = Vec::with_capacity(rec.len());
        let mut cells = parse::spans(rec, delim, quote_aware).enumerate();
        // Where the last cell of the row begins in `out`.
        let mut last = None;
        for c in 0.. {
            // An added column is empty in rows that reach it.
            let cell = match self.get(c) {
                None => &[][..],
                Some(from) => match cells.find(|&(k, _)| k == from) {
                    Some((_, (s, e))) => &rec[s..e],
                    None => break,
                },
            };
            if let Some(at) = last.take() {
                end_cell(&mut out, at, delim, quote_aware);
            }
            if c > 0 {
                out.extend_from_slice(delim.bytes());
            }
            if self.get(c).is_some() && cell.as_ptr_range().end == rec.as_ptr_range().end {
                last = Some(out.len());
            }
            out.extend_from_slice(cell);
        }
        // Many programs skip a line with nothing in it.
        if out.is_empty() && quote_aware {
            out.extend_from_slice(b"\"\"");
        }
        Cow::Owned(out)
    }
}

/// Rewrites the cell from `at` on, which ended its row, if a delimiter after it
/// would read as part of it.
fn end_cell(out: &mut Vec<u8>, at: usize, delim: &Delim, quote_aware: bool) {
    // Without quotes there is no other way to write it; `add_column` checks.
    if !quote_aware {
        return;
    }
    let len = out.len() - at;
    out.extend_from_slice(delim.bytes());
    let intact = parse::spans(&out[at..], delim, true).next() == Some((0, len));
    out.truncate(at + len);
    if !intact {
        let raw = out.split_off(at);
        save::write_cell(&raw, true, delim, out);
    }
}

/// Every set of columns the document has had since the file was opened. A
/// changed row is kept with the columns of its time.
pub(crate) struct Columns {
    layouts: Vec<Arc<Layout>>,
    /// From each layout to the last one.
    maps: Vec<Map>,
}

impl Columns {
    /// The columns of a file.
    pub fn all() -> Self {
        Self::new(vec![Arc::new(Layout { head: Vec::new(), tail: 0 })])
    }

    /// These columns less those in `gone`, which are in order.
    pub fn without(&self, gone: &[usize]) -> Self {
        let now = &self.layouts[self.current()];
        let known = now.head.len().max(gone.last().map_or(0, |&c| c + 1));
        let head = (0..known).filter(|c| gone.binary_search(c).is_err()).map(|c| now.at(c)).collect();
        let mut layouts = self.layouts.clone();
        layouts.push(Arc::new(Layout { head, tail: now.at(known) }));
        Self::new(layouts)
    }

    /// These columns and an empty one before column `at`.
    pub fn with(&self, at: usize) -> Self {
        let now = &self.layouts[self.current()];
        let known = now.head.len().max(at);
        let mut head: Vec<_> = (0..known).map(|c| now.at(c)).collect();
        let used = self.layouts.iter().flat_map(|l| &l.head).copied().max().unwrap_or(0);
        head.insert(at, ADDED.max(used + 1));
        let mut layouts = self.layouts.clone();
        layouts.push(Arc::new(Layout { head, tail: now.at(known) }));
        Self::new(layouts)
    }

    fn new(layouts: Vec<Arc<Layout>>) -> Self {
        let now = &layouts[layouts.len() - 1];
        Self { maps: layouts.iter().map(|old| old.map_to(now)).collect(), layouts }
    }

    /// These columns and then `layout`, which followed them before.
    pub fn and(&self, layout: Arc<Layout>) -> Self {
        let mut layouts = self.layouts.clone();
        layouts.push(layout);
        Self::new(layouts)
    }

    /// The columns in use.
    pub fn last(&self) -> Arc<Layout> {
        self.layouts[self.current()].clone()
    }

    /// The columns before the last change; None for those of the file.
    pub fn before(&self) -> Option<Self> {
        let layouts = &self.layouts[..self.current()];
        (layouts.len() > 1).then(|| Self::new(layouts.to_vec()))
    }

    fn bytes(&self) -> usize {
        let layouts: usize = self.layouts.iter().map(|l| l.head.len() * size_of::<usize>()).sum();
        layouts + self.maps.iter().map(|m| m.head.len() * size_of::<Option<usize>>()).sum::<usize>()
    }

    /// The number of the layout in use.
    pub fn current(&self) -> usize {
        self.layouts.len() - 1
    }

    /// How to read a row kept with `layout`; None if as it is.
    pub fn map(&self, layout: usize) -> Option<&Map> {
        (layout != self.current()).then(|| &self.maps[layout])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places(o: &Order) -> Vec<usize> {
        o.ids(0..o.len()).flatten().collect()
    }

    #[test]
    fn deleting_rows_matches_a_plain_list() {
        let mut order = Order::all(200);
        let mut list: Vec<usize> = (0..200).collect();
        let mut seed = 7usize;
        let mut random = |n: usize| {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345) & 0x7fff_ffff;
            (seed >> 8) % n
        };
        for _ in 0..12 {
            let mut gone = Vec::new();
            let mut at = random(5);
            while at < list.len() {
                let end = (at + 1 + random(4)).min(list.len());
                gone.push(at..end);
                at = end + 1 + random(20);
            }
            let left = order.without(&gone);
            let back = left.with(&order.parts(&gone));
            assert_eq!(places(&back), list);
            assert_eq!(back.runs.len(), order.runs.len());
            order = left;
            list = (0..list.len()).filter(|i| !gone.iter().any(|r| r.contains(i))).map(|i| list[i]).collect();
            assert_eq!(order.len(), list.len());
            assert_eq!(places(&order), list);
            for id in 0..200 {
                assert_eq!(order.pos_of(id), list.iter().position(|&x| x == id));
                assert_eq!(order.next_id(id), list.iter().copied().find(|&x| x >= id));
            }
            for (i, &id) in list.iter().enumerate() {
                assert_eq!(order.id_at(i), id);
                assert_eq!(order.ids(i..list.len().min(i + 9)).flatten().collect::<Vec<_>>(), list[i..list.len().min(i + 9)]);
            }
        }
        let none = order.without(std::slice::from_ref(&(0..order.len())));
        assert_eq!((none.len(), none.pos_of(3), none.next_id(0)), (0, None, None));
        assert_eq!(places(&none), Vec::<usize>::new());
        let all = std::slice::from_ref(&(0..order.len())).to_vec();
        assert_eq!(places(&none.with(&order.parts(&all))), list);
        assert!(Order::all(5).without(&all[..0]).is_file(5) && !order.is_file(200));
    }

    #[test]
    fn adding_and_deleting_rows_matches_a_plain_list() {
        let mut order = Order::all(60);
        let mut list: Vec<usize> = (0..60).collect();
        let mut seed = 3usize;
        let mut random = |n: usize| {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345) & 0x7fff_ffff;
            (seed >> 8) % n
        };
        let mut id = 60;
        for step in 0..60 {
            let at = random(list.len() + 1);
            let count = 1 + random(4);
            if step % 3 == 2 && at + count <= list.len() {
                let gone = std::slice::from_ref(&(at..at + count)).to_vec();
                let left = order.without(&gone);
                let was = std::mem::replace(&mut order, left);
                assert_eq!(places(&order.with(&was.parts(&gone))), list);
                list.drain(at..at + count);
            } else {
                let more = order.with(&[Part { pos: at, ids: id..id + count }]);
                assert_eq!(places(&more.without(std::slice::from_ref(&(at..at + count)))), list);
                order = more;
                list.splice(at..at, id..id + count);
                id += count;
            }
            assert_eq!(places(&order), list);
            assert!(!order.rises() || list.is_sorted());
            for id in 0..id {
                assert_eq!(order.pos_of(id), list.iter().position(|&x| x == id));
                assert_eq!(order.next_id(id), list.iter().copied().filter(|&x| x >= id).min());
            }
            for pos in 0..=list.len() {
                assert_eq!(order.first_below(60, pos), list[pos..].iter().copied().find(|&x| x < 60));
            }
        }
    }

    #[test]
    fn added_columns_are_empty_in_the_rows_that_reach_them() {
        let delim = Delim::new(b",", false);
        let read = |c: &Columns, layout: usize, rec: &str| {
            let map = c.map(layout).unwrap();
            String::from_utf8(map.apply(rec.as_bytes(), &delim, true).into_owned()).unwrap()
        };
        let one = Columns::all().with(2);
        assert_eq!(read(&one, 0, "a,b,c"), "a,b,,c");
        assert_eq!(read(&one, 0, "a,b"), "a,b,");
        assert_eq!(read(&one, 0, "a"), "a");
        assert_eq!(read(&one, 0, ""), "");
        // A quote that never closes would take in what follows.
        assert_eq!(read(&one, 0, "a,\"b,x"), "a,\"b,x\",");
        assert_eq!(read(&one, 0, "a,\"b\"\"\""), "a,\"b\"\"\",");
        // So would a cell that ends like a delimiter begins.
        let bars = Delim::new(b"||", false);
        let read_bars = |rec: &str| {
            String::from_utf8(one.map(0).unwrap().apply(rec.as_bytes(), &bars, true).into_owned()).unwrap()
        };
        assert_eq!(read_bars("a||b|"), "a||\"b|\"||");
        assert_eq!(read_bars("a||\"b\"x|"), "a||\"bx|\"||");
        assert_eq!((one.map(0).unwrap().get(2), one.map(0).unwrap().get(3)), (None, Some(2)));
        // Then one in front, and less the old second column.
        let two = one.with(0).without(&[2]);
        assert_eq!(read(&two, 0, "a,b,c"), ",a,,c");
        assert_eq!(read(&two, 1, "a,b,new,c"), ",a,new,c");
        assert_eq!(read(&two, 2, "x,a,b,new,c,d"), "x,a,new,c,d");
        // Less the added ones again.
        let back = two.without(&[0, 2]);
        assert_eq!(read(&back, 0, "a,b,c,d"), "a,c,d");
    }

    #[test]
    fn deleted_columns_leave_the_rest_of_each_row() {
        let delim = Delim::new(b",", false);
        let read = |c: &Columns, layout: usize, rec: &str| {
            let map = c.map(layout).unwrap();
            String::from_utf8(map.apply(rec.as_bytes(), &delim, true).into_owned()).unwrap()
        };
        let one = Columns::all().without(&[1, 3]);
        assert_eq!(read(&one, 0, "a,\"b,b\",\"c\"\"\",d,e,f"), "a,\"c\"\"\",e,f");
        assert_eq!(read(&one, 0, "a,b"), "a");
        assert_eq!(read(&one, 0, ""), "");
        // Then the third of a, c, e, f; a row changed in between has only those.
        let two = one.without(&[0, 2]);
        assert_eq!(read(&two, 0, "a,b,c,d,e,f,g"), "c,f,g");
        assert_eq!(read(&two, 1, "A,C,E,F,G"), "C,F,G");
        assert_eq!(read(&two, 0, "a"), "\"\"");
        assert!(two.map(2).is_none());
    }
}
