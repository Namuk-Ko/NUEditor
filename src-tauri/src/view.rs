//! Filtering and sorting without a database. Both scan the memory map in
//! parallel and return row ids, so nothing is copied up front.

use crate::doc::{Document, RowTest};
use crate::matcher::Matcher;
use crate::{parse, text};
use encoding_rs::{Encoding, UTF_8};
use rayon::prelude::*;
use serde::Deserialize;
use std::cmp::Ordering;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Rows per step; cancellation and progress are checked between steps.
const CHUNK: usize = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Contains,
    Regex,
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
}

/// One condition. `column: None` tests the whole row text; comparisons need
/// a column.
#[derive(Clone, PartialEq, Debug, Deserialize)]
pub struct Filter {
    pub column: Option<usize>,
    pub op: Op,
    pub value: String,
    /// For every operator except the ordering ones.
    #[serde(default)]
    pub match_case: bool,
}

/// Conditions applied together: a row passes if all of them hold or, with
/// `any`, if at least one does.
#[derive(Clone, PartialEq, Debug, Deserialize)]
pub struct Filters {
    pub conditions: Vec<Filter>,
    pub any: bool,
}

enum Pattern {
    Literal(Box<Matcher>),
    RegexBytes(Box<regex::bytes::Regex>),
    RegexText(Box<regex::Regex>),
    /// Equal (or, if true, not equal): as numbers when both are, else as text.
    Same(bool, Option<f64>, Box<Matcher>),
    Num(Op, f64, Vec<u8>),
    Text(Op, String),
}

impl Pattern {
    fn new(enc: &'static Encoding, f: &Filter) -> Result<Self, String> {
        Ok(match f.op {
            Op::Contains => Pattern::Literal(Box::new(Matcher::new(enc, &f.value, f.match_case)?)),
            Op::Regex if enc == UTF_8 => Pattern::RegexBytes(Box::new(
                regex::bytes::RegexBuilder::new(&f.value)
                    .case_insensitive(!f.match_case)
                    .build()
                    .map_err(|e| format!("invalid regex: {e}"))?,
            )),
            Op::Regex => Pattern::RegexText(Box::new(
                regex::RegexBuilder::new(&f.value)
                    .case_insensitive(!f.match_case)
                    .build()
                    .map_err(|e| format!("invalid regex: {e}"))?,
            )),
            op => {
                if f.column.is_none() {
                    return Err("choose a column to compare".into());
                }
                let num = parse_num(f.value.as_bytes());
                if matches!(op, Op::Eq | Op::Ne) {
                    let num = num.filter(|_| !is_code(f.value.as_bytes()));
                    let text = Matcher::whole(enc, &f.value, f.match_case)?;
                    return Ok(Pattern::Same(op == Op::Ne, num, Box::new(text)));
                }
                match num {
                    Some(v) => Pattern::Num(op, v, f.value.clone().into_bytes()),
                    None => Pattern::Text(op, f.value.clone()),
                }
            }
        })
    }

    fn matches(&self, enc: &'static Encoding, bytes: &[u8]) -> bool {
        match self {
            Pattern::Literal(m) => m.is_match(bytes),
            Pattern::RegexBytes(re) => re.is_match(bytes),
            Pattern::RegexText(re) => re.is_match(&text::decode(enc, bytes)),
            Pattern::Same(negate, num, text) => {
                let same = match (num, parse_num(bytes)) {
                    (Some(v), Some(x)) if !is_code(bytes) => {
                        order(x, bytes, *v, text.value().as_bytes()) == Ordering::Equal
                    }
                    _ => text.is_match(bytes),
                };
                same != *negate
            }
            // A cell that is not a number is neither more nor less.
            Pattern::Num(op, v, s) => parse_num(bytes).is_some_and(|x| holds(*op, order(x, bytes, *v, s))),
            Pattern::Text(op, s) => {
                let ord = if enc == UTF_8 {
                    bytes.cmp(s.as_bytes())
                } else {
                    text::decode(enc, bytes).as_str().cmp(s.as_str())
                };
                holds(*op, ord)
            }
        }
    }
}

fn holds(op: Op, ord: Ordering) -> bool {
    match op {
        Op::Gt => ord == Ordering::Greater,
        Op::Ge => ord != Ordering::Less,
        Op::Lt => ord == Ordering::Less,
        Op::Le => ord != Ordering::Greater,
        Op::Contains | Op::Regex | Op::Eq | Op::Ne => false,
    }
}

/// Whether a number has a leading zero, as in `007`: an identifier rather than
/// an amount, so it only equals the same text.
pub(crate) fn is_code(bytes: &[u8]) -> bool {
    let b = bytes.trim_ascii();
    b.len() > 1 && b[0] == b'0' && b[1].is_ascii_digit()
}

/// Orders two numbers given with their text. Beyond 2^53 neighbouring
/// integers share one f64, so those are compared digit by digit.
fn order(x: f64, x_text: &[u8], y: f64, y_text: &[u8]) -> Ordering {
    // Finite numbers only, so this never fails; -0 equals 0.
    let ord = x.partial_cmp(&y).unwrap_or(Ordering::Equal);
    if ord != Ordering::Equal || x.abs() < (1u64 << 53) as f64 {
        return ord;
    }
    // Every number gets an integer, so that this orders any mix of notations.
    let exact = |v: f64, t: &[u8]| {
        let t = std::str::from_utf8(t).unwrap_or("").trim().replace(',', "");
        t.split('.').next().and_then(|t| t.parse().ok()).filter(|&i: &i128| i as f64 == v).unwrap_or(v as i128)
    };
    exact(x, x_text).cmp(&exact(y, y_text))
}

/// Parses a cell as a finite number. Accepts surrounding spaces and
/// thousands separators in the `1,234,567.8` form.
pub fn parse_num(bytes: &[u8]) -> Option<f64> {
    let s = std::str::from_utf8(bytes).ok()?.trim();
    if s.is_empty() {
        return None;
    }
    let v = match s.parse::<f64>() {
        Ok(v) => v,
        Err(_) if is_grouped(s) => s.replace(',', "").parse().ok()?,
        Err(_) => return None,
    };
    v.is_finite().then_some(v)
}

fn is_grouped(s: &str) -> bool {
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    if !frac.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let int = int.strip_prefix(['-', '+']).unwrap_or(int);
    let mut groups = int.split(',');
    let digits = |g: &str| g.bytes().all(|b| b.is_ascii_digit());
    let first = groups.next().unwrap_or("");
    if first.is_empty() || first.len() > 3 || !digits(first) {
        return false;
    }
    let mut n = 0;
    for g in groups {
        if g.len() != 3 || !digits(g) {
            return false;
        }
        n += 1;
    }
    n > 0
}

/// Whether an ordering condition has a value such as `500,000 won` for a column
/// of numbers. By their text, 58,000 would come after it.
fn compares_numbers_with_text(doc: &Document, first: usize, f: &Filter) -> bool {
    const SAMPLE: usize = 1000;
    let Some(column) = f.column else { return false };
    if !matches!(f.op, Op::Gt | Op::Ge | Op::Lt | Op::Le) || f.value.trim().is_empty() || parse_num(f.value.as_bytes()).is_some() {
        return false;
    }
    let step = (doc.row_count().saturating_sub(first) / SAMPLE).max(1);
    let (mut filled, mut numbers) = (0, 0);
    for p in (first..doc.row_count()).step_by(step) {
        let raw = doc.cell_raw(doc.id_at(p), column).unwrap_or(b"");
        let value = parse::cell_value(raw, doc.quote_aware);
        if !value.trim_ascii().is_empty() {
            filled += 1;
            numbers += usize::from(parse_num(&value).is_some());
        }
    }
    numbers * 2 > filled
}

/// One condition, ready to test rows of `doc`.
struct Condition<'a> {
    doc: &'a Document,
    column: Option<usize>,
    pattern: &'a Pattern,
    /// Tests the whole row for a text in one go.
    row: Option<RowTest<'a>>,
}

impl<'a> Condition<'a> {
    fn new(doc: &'a Document, column: Option<usize>, pattern: &'a Pattern) -> Self {
        let row = match pattern {
            Pattern::Literal(m) if column.is_none() => Some(doc.row_test(m)),
            _ => None,
        };
        Condition { doc, column, pattern, row }
    }

    fn matches(&self, r: usize) -> bool {
        let doc = self.doc;
        let test = |raw: &[u8]| self.pattern.matches(doc.enc, &parse::cell_value(raw, doc.quote_aware));
        match (self.column, &self.row) {
            (Some(c), _) => test(doc.cell_raw(r, c).unwrap_or(b"")),
            (None, Some(t)) => t.matches(r),
            // The whole row matches if any of its cells does.
            (None, None) => {
                let rec = doc.record(r);
                let found = doc.cell_spans(&rec).any(|(s, e)| test(&rec[s..e]));
                found
            }
        }
    }
}

/// Rows at the places `[first, row_count)` that pass `f`, in order.
pub fn filter(
    doc: &Document,
    first: usize,
    f: &Filters,
    done: &AtomicU64,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<u32>, String> {
    let n = doc.row_count();
    if doc.id_end() > u32::MAX as usize {
        return Err("too many rows to filter".into());
    }
    if let Some(c) = f.conditions.iter().find(|c| compares_numbers_with_text(doc, first, c)) {
        return Err(format!("not a number: {}", c.value));
    }
    let patterns = f.conditions.iter().map(|c| Pattern::new(doc.enc, c)).collect::<Result<Vec<_>, _>>()?;
    let conditions: Vec<_> =
        f.conditions.iter().zip(&patterns).map(|(c, p)| Condition::new(doc, c.column, p)).collect();
    let test = |r: usize| {
        if f.any {
            conditions.iter().any(|c| c.matches(r))
        } else {
            conditions.iter().all(|c| c.matches(r))
        }
    };
    let mut out = Vec::new();
    let mut lo = first;
    while lo < n {
        if cancelled() {
            return Err("cancelled".into());
        }
        let hi = (lo + CHUNK).min(n);
        out.par_extend(doc.ids(lo..hi).into_par_iter().filter(|&r| test(r as usize)));
        done.store((hi - first) as u64, Relaxed);
        lo = hi;
    }
    Ok(out)
}

/// Sort key (24 bytes): a number, an empty cell, or a text cell located by its raw bytes
/// in the map. `prefix` holds a text value's first 8 bytes, which settles most
/// comparisons without touching the map.
struct Key {
    prefix: u64,
    a: u64,
    /// Raw length of a text cell, with `QUOTED` set if it starts with a
    /// quote and `EDITED` if it is not in the map; `NUM` or `EMPTY` otherwise.
    len: u32,
    row: u32,
}

/// Raw cells are cut at 1 MiB, so these bits are never part of a length.
const QUOTED: u32 = 1 << 30;
/// The row was changed: `a` points into a copy of the changed cells, as the
/// row is not in the map.
const EDITED: u32 = 1 << 29;

fn prefix(value: &[u8]) -> u64 {
    let mut b = [0u8; 8];
    let n = value.len().min(8);
    b[..n].copy_from_slice(&value[..n]);
    u64::from_be_bytes(b)
}

const NUM: u32 = u32::MAX;
const EMPTY: u32 = u32::MAX - 1;

/// Orders `rows` by column `col`: numbers by value, then text by bytes, with
/// empty cells always last. Ties keep the order of `rows`.
pub fn sort(
    doc: &Document,
    rows: &[u32],
    col: usize,
    desc: bool,
    done: &AtomicU64,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<u32>, String> {
    let data = doc.data();
    let base = data.as_ptr() as usize;
    let qa = doc.quote_aware;
    // Changed rows live outside the map, so their cells are copied once.
    let mut edited_cells = Vec::new();
    let mut edited = std::collections::HashMap::new();
    for &r in doc.edits().rows.keys() {
        if let Ok(r) = u32::try_from(r) {
            edited.insert(r, edited_cells.len() as u64);
            edited_cells.extend_from_slice(doc.cell_raw(r as usize, col).unwrap_or(b""));
        }
    }
    // `row` is the place in `rows`, which settles ties.
    let key = |row: u32| {
        let r = rows[row as usize];
        let raw = doc.cell_raw(r as usize, col).unwrap_or(b"");
        let value = parse::cell_value(raw, qa);
        if value.is_empty() {
            Key { prefix: 0, a: 0, len: EMPTY, row }
        } else if let Some(v) = parse_num(&value) {
            Key { prefix: 0, a: v.to_bits(), len: NUM, row }
        } else {
            let copy = edited.get(&r);
            Key {
                prefix: prefix(&value),
                a: copy.copied().unwrap_or((raw.as_ptr() as usize).wrapping_sub(base) as u64),
                len: raw.len() as u32
                    | if raw.first() == Some(&b'"') { QUOTED } else { 0 }
                    | if copy.is_some() { EDITED } else { 0 },
                row,
            }
        }
    };
    let mut keys = Vec::with_capacity(rows.len());
    for (k, chunk) in rows.chunks(CHUNK).enumerate() {
        if cancelled() {
            return Err("cancelled".into());
        }
        keys.par_extend((0..chunk.len()).into_par_iter().map(|i| key((k * CHUNK + i) as u32)));
        done.store((k * CHUNK + chunk.len()) as u64, Relaxed);
    }
    if cancelled() {
        return Err("cancelled".into());
    }
    let text = |k: &Key| {
        let (a, len) = (k.a as usize, (k.len & !(QUOTED | EDITED)) as usize);
        let raw = if k.len & EDITED != 0 { &edited_cells[a..a + len] } else { &data[a..a + len] };
        parse::cell_value(raw, qa)
    };
    let rank = |k: &Key| match k.len {
        NUM => 0,
        EMPTY => 2,
        _ => 1,
    };
    keys.par_sort_unstable_by(|x, y| {
        let (rx, ry) = (rank(x), rank(y));
        let ord = if rx == 2 || ry == 2 {
            // Empty cells stay last in both directions.
            return rx.cmp(&ry).then(x.row.cmp(&y.row));
        } else if rx != ry {
            rx.cmp(&ry)
        } else if rx == 0 {
            let (a, b) = (f64::from_bits(x.a), f64::from_bits(y.a));
            if a == b && a.abs() >= (1u64 << 53) as f64 {
                let cell = |k: &Key| parse::cell_value(doc.cell_raw(rows[k.row as usize] as usize, col).unwrap_or(b""), qa);
                order(a, &cell(x), b, &cell(y))
            } else {
                a.partial_cmp(&b).unwrap_or(Ordering::Equal)
            }
        } else {
            // An unquoted raw cell is its value, so one of at most 8 bytes sits
            // wholly in its prefix; length then settles trailing NUL bytes.
            x.prefix.cmp(&y.prefix).then_with(|| {
                // A quoted or edited length has a high bit set, so it never
                // passes this test.
                if x.len <= 8 && y.len <= 8 {
                    x.len.cmp(&y.len)
                } else {
                    text(x).cmp(&text(y))
                }
            })
        };
        let ord = if desc { ord.reverse() } else { ord };
        ord.then(x.row.cmp(&y.row))
    });
    Ok(keys.into_par_iter().map(|k| rows[k.row as usize]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::AtomicBool;

    struct TempDoc(Document, std::path::PathBuf);
    impl Drop for TempDoc {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.1);
        }
    }

    fn open(bytes: &[u8]) -> TempDoc {
        static N: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "nueditor_view_{}_{}.csv",
            std::process::id(),
            N.fetch_add(1, Relaxed)
        ));
        std::fs::File::create(&path).unwrap().write_all(bytes).unwrap();
        let doc = Document::open(path.to_str().unwrap(), true, &AtomicU64::new(0), &AtomicBool::new(false))
            .unwrap();
        TempDoc(doc, path)
    }

    fn one(f: Filter) -> Filters {
        Filters { conditions: vec![f], any: false }
    }

    fn run(d: &TempDoc, column: Option<usize>, op: Op, value: &str) -> Result<Vec<u32>, String> {
        let f = Filter { column, op, value: value.into(), match_case: false };
        filter(&d.0, 1, &one(f), &AtomicU64::new(0), &|| false)
    }

    fn sorted(d: &TempDoc, col: usize, desc: bool) -> Vec<u32> {
        let rows: Vec<u32> = (1..d.0.row_count() as u32).collect();
        sort(&d.0, &rows, col, desc, &AtomicU64::new(0), &|| false).unwrap()
    }

    const PEOPLE: &[u8] = b"name,city,amount\nkim,Seoul,1200\nlee,Busan,90\npark,seoul,\"1,500\"\nchoi,Seoul,abc\n";

    #[test]
    fn a_column_of_numbers_is_not_compared_as_text() {
        let d = open(b"n,date,mixed\n\"58,000\",2026-01-02,1\n\"600,000\",2026-02-03,x\n,2026-03-04,y\n");
        for value in ["500,000won", "50 k"] {
            assert!(run(&d, Some(0), Op::Ge, value).unwrap_err().starts_with("not a number"), "{value}");
        }
        assert_eq!(run(&d, Some(0), Op::Ge, "500,000").unwrap(), vec![2]);
        assert_eq!(run(&d, Some(1), Op::Ge, "2026-02").unwrap(), vec![2, 3]);
        assert_eq!(run(&d, Some(2), Op::Ge, "x").unwrap(), vec![2, 3]);
        assert!(run(&d, Some(0), Op::Eq, "58,000won").unwrap().is_empty());
    }

    #[test]
    fn conditions_hold_together_or_one_at_a_time() {
        let d = open(PEOPLE);
        let go = |any, conditions: &[(Option<usize>, Op, &str)]| {
            let conditions = conditions
                .iter()
                .map(|&(column, op, value)| Filter { column, op, value: value.into(), match_case: false })
                .collect();
            filter(&d.0, 1, &Filters { conditions, any }, &AtomicU64::new(0), &|| false)
        };
        let seoul = (Some(1), Op::Eq, "seoul");
        let big = (Some(2), Op::Gt, "1000");
        let busan = (None, Op::Contains, "busan");
        assert_eq!(go(false, &[seoul, big]).unwrap(), vec![1, 3]);
        assert_eq!(go(true, &[big, busan]).unwrap(), vec![1, 2, 3]);
        assert_eq!(go(false, &[seoul, busan]).unwrap(), Vec::<u32>::new());
        // The same column twice: a range, and either of two values.
        assert_eq!(go(false, &[big, (Some(2), Op::Lt, "1500")]).unwrap(), vec![1]);
        assert_eq!(go(true, &[(Some(0), Op::Eq, "kim"), (Some(0), Op::Regex, "^l")]).unwrap(), vec![1, 2]);
        // One wrong condition fails the filter, even when the others decide.
        assert!(go(true, &[seoul, (Some(0), Op::Regex, "(")]).is_err());
        assert!(go(false, &[seoul, (None, Op::Gt, "1")]).is_err());
    }

    #[test]
    fn contains_whole_row_and_column() {
        let d = open(PEOPLE);
        assert_eq!(run(&d, None, Op::Contains, "Seoul").unwrap(), vec![1, 3, 4]);
        assert_eq!(run(&d, Some(0), Op::Contains, "e").unwrap(), vec![2]);
        // The header row is never part of the result.
        assert_eq!(run(&d, None, Op::Contains, "name").unwrap(), Vec::<u32>::new());
    }

    #[test]
    fn contains_ignores_case_and_takes_symbols_literally() {
        let d = open("h\nBATTERY\nbattery\na.c (x)\nabc\nÉTÉ\n서울\n".as_bytes());
        assert_eq!(run(&d, None, Op::Contains, "Battery").unwrap(), vec![1, 2]);
        assert_eq!(run(&d, None, Op::Contains, "A.C (").unwrap(), vec![3]);
        assert_eq!(run(&d, None, Op::Contains, "été").unwrap(), vec![5]);
        assert_eq!(run(&d, None, Op::Contains, "서울").unwrap(), vec![6]);
    }

    #[test]
    fn contains_ignores_case_in_cp949() {
        // The trail byte of 갂 is an ASCII "A", which must not count as a match.
        let d = open(&text::encode(encoding_rs::EUC_KR, "h\n갂\nA\n서울a\nБ\n"));
        assert_eq!(run(&d, None, Op::Contains, "a").unwrap(), vec![2, 3]);
        assert_eq!(run(&d, None, Op::Contains, "서울A").unwrap(), vec![3]);
        assert_eq!(run(&d, None, Op::Contains, "б").unwrap(), vec![4]);
        // An undecodable byte shows as U+FFFD and can be filtered by it.
        let mut bytes = text::encode(encoding_rs::EUC_KR, "h\n서울\n").to_vec();
        bytes.extend(b"\xFFa\n");
        assert_eq!(run(&open(&bytes), None, Op::Contains, "\u{fffd}").unwrap(), vec![2]);
    }

    #[test]
    fn contains_matches_case_on_request() {
        let exact = |d: &TempDoc, value: &str| {
            let f = Filter { column: None, op: Op::Contains, value: value.into(), match_case: true };
            filter(&d.0, 1, &one(f), &AtomicU64::new(0), &|| false).unwrap()
        };
        let d = open("h\nBATTERY\nbattery\nÉTÉ\n".as_bytes());
        assert_eq!(exact(&d, "battery"), vec![2]);
        assert_eq!(exact(&d, "été"), Vec::<u32>::new());
        let d = open(&text::encode(encoding_rs::EUC_KR, "h\n갂\nA\na\nБ\nб\n"));
        assert_eq!(exact(&d, "A"), vec![2]);
        assert_eq!(exact(&d, "б"), vec![5]);
    }

    #[test]
    fn case_choice_covers_regex_and_equality() {
        let d = open(PEOPLE);
        let go = |op, value: &str, match_case| {
            let f = Filter { column: Some(1), op, value: value.into(), match_case };
            filter(&d.0, 1, &one(f), &AtomicU64::new(0), &|| false).unwrap()
        };
        assert_eq!(go(Op::Regex, "^seoul$", false), vec![1, 3, 4]);
        assert_eq!(go(Op::Regex, "^seoul$", true), vec![3]);
        assert_eq!(go(Op::Eq, "SEOUL", false), vec![1, 3, 4]);
        assert_eq!(go(Op::Eq, "Seoul", true), vec![1, 4]);
        assert_eq!(go(Op::Ne, "Seoul", true), vec![2, 3]);
        assert_eq!(go(Op::Eq, "Seou", false), Vec::<u32>::new());
    }

    #[test]
    fn long_numbers_and_codes_are_not_mixed_up() {
        let d = open(b"v\n12345678901234569\n12345678901234567\n12345678901234568\n001\n1\n1.0\n");
        assert_eq!(run(&d, Some(0), Op::Eq, "12345678901234567").unwrap(), vec![2]);
        assert_eq!(run(&d, Some(0), Op::Gt, "12345678901234567").unwrap(), vec![1, 3]);
        assert_eq!(sorted(&d, 0, false), vec![4, 5, 6, 2, 3, 1]);
        assert_eq!(run(&d, Some(0), Op::Eq, "001").unwrap(), vec![4]);
        assert_eq!(run(&d, Some(0), Op::Eq, "1").unwrap(), vec![5, 6]);
        assert_eq!(run(&d, Some(0), Op::Ne, "1").unwrap(), vec![1, 2, 3, 4]);
        let d = open(b"v\n9007199254740993\n9007199254740992.0\n9007199254740992\n9.007199254740992e15\n");
        assert_eq!(sorted(&d, 0, false), vec![2, 3, 4, 1]);
        assert_eq!(run(&d, Some(0), Op::Eq, "9007199254740993").unwrap(), vec![1]);
    }

    #[test]
    fn whole_row_means_any_cell() {
        let d = open(b"a,b\nx,user_1\n\"say \"\"hi\"\"\",z\n");
        assert_eq!(run(&d, None, Op::Regex, "^user_1$").unwrap(), vec![1]);
        assert_eq!(run(&d, None, Op::Contains, "x,user").unwrap(), Vec::<u32>::new());
        assert_eq!(run(&d, None, Op::Contains, "say \"hi\"").unwrap(), vec![2]);
    }

    #[test]
    fn bad_regex_is_reported() {
        let d = open(PEOPLE);
        assert!(run(&d, Some(1), Op::Regex, "(").unwrap_err().contains("invalid regex"));
    }

    #[test]
    fn numeric_comparison_reads_grouped_numbers() {
        let d = open(PEOPLE);
        assert_eq!(run(&d, Some(2), Op::Gt, "1000").unwrap(), vec![1, 3]);
        assert_eq!(run(&d, Some(2), Op::Le, "90").unwrap(), vec![2]);
        // A non-number is only "not equal".
        assert_eq!(run(&d, Some(2), Op::Ne, "90").unwrap(), vec![1, 3, 4]);
        assert!(run(&d, None, Op::Gt, "1").is_err());
    }

    #[test]
    fn text_comparison_when_value_is_not_a_number() {
        let d = open(PEOPLE);
        assert_eq!(run(&d, Some(1), Op::Eq, "Seoul").unwrap(), vec![1, 3, 4]);
        assert_eq!(run(&d, Some(0), Op::Lt, "l").unwrap(), vec![1, 4]);
    }

    #[test]
    fn cp949_filter_checks_decoded_text() {
        let bytes = text::encode(encoding_rs::EUC_KR, "h\n갂\nA\n서울,1\n");
        let d = open(&bytes);
        assert_eq!(run(&d, None, Op::Contains, "A").unwrap(), vec![2]);
        assert_eq!(run(&d, None, Op::Regex, "^서").unwrap(), vec![3]);
    }

    #[test]
    fn sort_numbers_then_text_with_empty_last() {
        let d = open(b"v\n10\nb\n\n9\na\n-1.5\n");
        assert_eq!(sorted(&d, 0, false), vec![6, 4, 1, 5, 2, 3]);
        // Descending flips numbers and text but keeps empty cells last.
        assert_eq!(sorted(&d, 0, true), vec![2, 5, 1, 4, 6, 3]);
    }

    #[test]
    fn sort_is_stable_and_handles_quotes_and_missing_cells() {
        let d = open(b"k,v\nx,\"b\"\"\"\ny,a\nz\nw,a\n");
        assert_eq!(sorted(&d, 1, false), vec![2, 4, 1, 3]);
    }

    #[test]
    fn minus_zero_equals_zero_and_nul_ties_are_ordered() {
        let d = open(b"v\n-0\n0\n");
        assert_eq!(run(&d, Some(0), Op::Eq, "0").unwrap(), vec![1, 2]);
        let d = open(b"v\nabcdefg\x00\nabcdefg\n\"abcdefg\"\n");
        assert_eq!(sorted(&d, 0, false), vec![2, 3, 1]);
    }

    #[test]
    fn cancelled_scan_stops() {
        let d = open(PEOPLE);
        let f = Filter { column: None, op: Op::Contains, value: "x".into(), match_case: false };
        assert!(filter(&d.0, 1, &one(f), &AtomicU64::new(0), &|| true).is_err());
    }

    #[test]
    fn number_parsing_rules() {
        assert_eq!(parse_num(b" 42 "), Some(42.0));
        assert_eq!(parse_num(b"-1,234,567.5"), Some(-1_234_567.5));
        assert_eq!(parse_num(b"1,23"), None);
        assert_eq!(parse_num(b"1,234.5,6"), None);
        assert_eq!(parse_num(b"-0"), Some(-0.0));
        assert_eq!(parse_num(b"inf"), None);
        assert_eq!(parse_num(b"NaN"), None);
        assert_eq!(parse_num(b""), None);
    }
}
