//! Which rows and columns a document has after some were deleted. The file
//! and the changed rows keep every byte. A row keeps its number in the file as
//! its name, here called an id, while its place counts the rows still there.

use crate::parse::{self, Delim};
use std::borrow::Cow;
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
        self.order.as_ref().map_or(0, |o| o.runs.len() * size_of::<Run>())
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

/// The rows that are left, in order.
pub(crate) struct Order {
    runs: Vec<Run>,
    len: usize,
}

impl Order {
    /// Every row of a file.
    pub fn all(len: usize) -> Self {
        Self { runs: if len > 0 { vec![Run { pos: 0, id: 0 }] } else { Vec::new() }, len }
    }

    /// Whether these are the rows of a file with `len` rows, in order.
    pub fn is_file(&self, len: usize) -> bool {
        self.len == len && (len == 0 || self.runs.len() == 1 && self.runs[0].id == 0)
    }

    /// Bytes this can take after deleting `parts` stretches of rows.
    pub fn bytes_after(&self, parts: usize) -> usize {
        (self.runs.len() + parts) * size_of::<Run>()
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
        let mut out = Self { runs: Vec::with_capacity(self.runs.len() + parts.len()), len: 0 };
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
        out
    }

    /// These rows less the places in `gone`, which are in order and apart.
    pub fn without(&self, gone: &[Range<usize>]) -> Self {
        let mut out = Self { runs: Vec::new(), len: 0 };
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
        out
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
        let k = self.runs.partition_point(|r| r.id <= id).checked_sub(1)?;
        let pos = self.runs[k].pos + id - self.runs[k].id;
        (pos < self.end_of(k)).then_some(pos)
    }

    /// The first row left at or after `id`.
    pub fn next_id(&self, id: usize) -> Option<usize> {
        if self.pos_of(id).is_some() {
            return Some(id);
        }
        self.runs.get(self.runs.partition_point(|r| r.id <= id)).map(|r| r.id)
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
/// `tail` on, as rows can have any number of cells.
struct Layout {
    head: Vec<usize>,
    tail: usize,
}

impl Layout {
    fn at(&self, c: usize) -> usize {
        self.head.get(c).copied().unwrap_or_else(|| self.tail + c - self.head.len())
    }

    fn find(&self, col: usize) -> usize {
        self.head.iter().position(|&c| c == col).unwrap_or_else(|| self.head.len() + col - self.tail)
    }
}

/// Where the cells of the current columns are in a row kept with older ones.
pub(crate) struct Map {
    head: Vec<usize>,
    tail: usize,
}

impl Map {
    pub fn get(&self, c: usize) -> usize {
        self.head.get(c).copied().unwrap_or_else(|| self.tail + c - self.head.len())
    }

    /// `rec`, kept with older columns, with the current ones.
    pub fn apply<'a>(&self, rec: &'a [u8], delim: &Delim, quote_aware: bool) -> Cow<'a, [u8]> {
        if rec.is_empty() {
            return Cow::Borrowed(rec);
        }
        let mut out = Vec::with_capacity(rec.len());
        let mut cells = parse::spans(rec, delim, quote_aware).enumerate();
        for c in 0.. {
            let from = self.get(c);
            let Some((_, (s, e))) = cells.find(|&(k, _)| k == from) else { break };
            if c > 0 {
                out.extend_from_slice(delim.bytes());
            }
            out.extend_from_slice(&rec[s..e]);
        }
        // Many programs skip a line with nothing in it.
        if out.is_empty() && quote_aware {
            out.extend_from_slice(b"\"\"");
        }
        Cow::Owned(out)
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

    fn new(layouts: Vec<Arc<Layout>>) -> Self {
        let now = &layouts[layouts.len() - 1];
        let map = |old: &Arc<Layout>| Map {
            head: now.head.iter().map(|&c| old.find(c)).collect(),
            tail: old.find(now.tail),
        };
        Self { maps: layouts.iter().map(map).collect(), layouts }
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
