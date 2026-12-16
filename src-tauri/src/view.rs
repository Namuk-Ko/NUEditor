//! Filtering and sorting without a database. Both scan the memory map in
//! parallel and return file rows, so nothing is copied up front.

use crate::doc::Document;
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
    /// For `Contains` only; the other operators always match case.
    #[serde(default)]
    pub match_case: bool,
}

enum Pattern {
    RegexBytes(Box<regex::bytes::Regex>),
    /// For CP949: an optional quick test on the bytes, then the decoded text.
    RegexText(Option<Box<regex::bytes::Regex>>, Box<regex::Regex>),
    Num(Op, f64),
    Text(Op, String),
}

impl Pattern {
    fn new(enc: &'static Encoding, f: &Filter) -> Result<Self, String> {
        Ok(match f.op {
            Op::Contains => {
                let flags = if f.match_case { "" } else { "(?i)" };
                let literal = format!("{flags}{}", regex::escape(&f.value));
                if enc == UTF_8 {
                    Pattern::RegexBytes(Box::new(regex::bytes::Regex::new(&literal).map_err(|e| e.to_string())?))
                } else {
                    Pattern::RegexText(
                        byte_test(enc, &f.value, f.match_case).map(Box::new),
                        Box::new(regex::Regex::new(&literal).map_err(|e| e.to_string())?),
                    )
                }
            }
            Op::Regex if enc == UTF_8 => Pattern::RegexBytes(Box::new(
                regex::bytes::Regex::new(&f.value).map_err(|e| format!("invalid regex: {e}"))?,
            )),
            Op::Regex => Pattern::RegexText(
                None,
                Box::new(regex::Regex::new(&f.value).map_err(|e| format!("invalid regex: {e}"))?),
            ),
            op => {
                if f.column.is_none() {
                    return Err("choose a column to compare".into());
                }
                match parse_num(f.value.as_bytes()) {
                    Some(v) => Pattern::Num(op, v),
                    None => Pattern::Text(op, f.value.clone()),
                }
            }
        })
    }

    fn matches(&self, enc: &'static Encoding, bytes: &[u8]) -> bool {
        match self {
            Pattern::RegexBytes(re) => re.is_match(bytes),
            Pattern::RegexText(quick, re) => {
                quick.as_ref().is_none_or(|q| q.is_match(bytes)) && re.is_match(&text::decode(enc, bytes))
            }
            Pattern::Num(op, v) => match parse_num(bytes) {
                // Finite numbers only, so this never fails; -0 equals 0.
                Some(x) => holds(*op, x.partial_cmp(v).unwrap_or(Ordering::Equal)),
                // Not a number: only "not equal" is true.
                None => *op == Op::Ne,
            },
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

/// A byte pattern that every cell containing `value` passes, to skip decoding
/// the rest. It can also pass others: a CP949 trail byte can equal an ASCII
/// letter. None if case is ignored and `value` has a non-ASCII letter with
/// case, whose other case has unrelated bytes, or if it has U+FFFD, which
/// stands for any invalid byte.
fn byte_test(enc: &'static Encoding, value: &str, match_case: bool) -> Option<regex::bytes::Regex> {
    let has_case = |c: char| !c.to_lowercase().eq([c]) || !c.to_uppercase().eq([c]);
    if value.contains('\u{fffd}') || !match_case && value.chars().any(|c| !c.is_ascii() && has_case(c)) {
        return None;
    }
    let bytes: String = text::encode(enc, value).iter().map(|b| format!("\\x{b:02x}")).collect();
    let flags = if match_case { "(?-u)" } else { "(?i-u)" };
    regex::bytes::Regex::new(&format!("{flags}{bytes}")).ok()
}

fn holds(op: Op, ord: Ordering) -> bool {
    match op {
        Op::Eq => ord == Ordering::Equal,
        Op::Ne => ord != Ordering::Equal,
        Op::Gt => ord == Ordering::Greater,
        Op::Ge => ord != Ordering::Less,
        Op::Lt => ord == Ordering::Less,
        Op::Le => ord != Ordering::Greater,
        Op::Contains | Op::Regex => false,
    }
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

/// File rows in `[first, row_count)` that pass `f`, in file order.
pub fn filter(
    doc: &Document,
    first: usize,
    f: &Filter,
    done: &AtomicU64,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<u32>, String> {
    let n = doc.row_count();
    if n > u32::MAX as usize {
        return Err("too many rows to filter".into());
    }
    let pattern = Pattern::new(doc.enc, f)?;
    let test = |r: usize| match f.column {
        None => pattern.matches(doc.enc, doc.record(r)),
        Some(c) => {
            let raw = doc.cell_raw(r, c).unwrap_or(b"");
            pattern.matches(doc.enc, &parse::cell_value(raw, doc.quote_aware))
        }
    };
    let mut out = Vec::new();
    let mut lo = first;
    while lo < n {
        if cancelled() {
            return Err("cancelled".into());
        }
        let hi = (lo + CHUNK).min(n);
        out.par_extend((lo..hi).into_par_iter().filter(|&r| test(r)).map(|r| r as u32));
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
    /// quote; `NUM` or `EMPTY` otherwise.
    len: u32,
    row: u32,
}

/// Raw cells are cut at 1 MiB, so this bit is never part of a length.
const QUOTED: u32 = 1 << 30;

fn prefix(value: &[u8]) -> u64 {
    let mut b = [0u8; 8];
    let n = value.len().min(8);
    b[..n].copy_from_slice(&value[..n]);
    u64::from_be_bytes(b)
}

const NUM: u32 = u32::MAX;
const EMPTY: u32 = u32::MAX - 1;

/// Orders `rows` by column `col`: numbers by value, then text by bytes, with
/// empty cells always last. Ties keep file order.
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
    let key = |r: u32| {
        let raw = doc.cell_raw(r as usize, col).unwrap_or(b"");
        let value = parse::cell_value(raw, qa);
        if value.is_empty() {
            Key { prefix: 0, a: 0, len: EMPTY, row: r }
        } else if let Some(v) = parse_num(&value) {
            Key { prefix: 0, a: v.to_bits(), len: NUM, row: r }
        } else {
            Key {
                prefix: prefix(&value),
                a: (raw.as_ptr() as usize - base) as u64,
                len: raw.len() as u32 | if raw.first() == Some(&b'"') { QUOTED } else { 0 },
                row: r,
            }
        }
    };
    let mut keys = Vec::with_capacity(rows.len());
    for (k, chunk) in rows.chunks(CHUNK).enumerate() {
        if cancelled() {
            return Err("cancelled".into());
        }
        keys.par_extend(chunk.par_iter().map(|&r| key(r)));
        done.store((k * CHUNK + chunk.len()) as u64, Relaxed);
    }
    if cancelled() {
        return Err("cancelled".into());
    }
    let text = |k: &Key| {
        let raw = &data[k.a as usize..k.a as usize + (k.len & !QUOTED) as usize];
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
            f64::from_bits(x.a).partial_cmp(&f64::from_bits(y.a)).unwrap_or(Ordering::Equal)
        } else {
            // An unquoted raw cell is its value, so one of at most 8 bytes sits
            // wholly in its prefix; length then settles trailing NUL bytes.
            x.prefix.cmp(&y.prefix).then_with(|| {
                // A quoted length has bit 30 set, so it never passes this test.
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
    Ok(keys.into_iter().map(|k| k.row).collect())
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

    fn run(d: &TempDoc, column: Option<usize>, op: Op, value: &str) -> Result<Vec<u32>, String> {
        let f = Filter { column, op, value: value.into(), match_case: false };
        filter(&d.0, 1, &f, &AtomicU64::new(0), &|| false)
    }

    fn sorted(d: &TempDoc, col: usize, desc: bool) -> Vec<u32> {
        let rows: Vec<u32> = (1..d.0.row_count() as u32).collect();
        sort(&d.0, &rows, col, desc, &AtomicU64::new(0), &|| false).unwrap()
    }

    const PEOPLE: &[u8] = b"name,city,amount\nkim,Seoul,1200\nlee,Busan,90\npark,seoul,\"1,500\"\nchoi,Seoul,abc\n";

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
            filter(&d.0, 1, &f, &AtomicU64::new(0), &|| false).unwrap()
        };
        let d = open("h\nBATTERY\nbattery\nÉTÉ\n".as_bytes());
        assert_eq!(exact(&d, "battery"), vec![2]);
        assert_eq!(exact(&d, "été"), Vec::<u32>::new());
        let d = open(&text::encode(encoding_rs::EUC_KR, "h\n갂\nA\na\nБ\nб\n"));
        assert_eq!(exact(&d, "A"), vec![2]);
        assert_eq!(exact(&d, "б"), vec![5]);
    }

    #[test]
    fn regex_is_case_insensitive_on_request() {
        let d = open(PEOPLE);
        assert_eq!(run(&d, Some(1), Op::Regex, "(?i)^seoul$").unwrap(), vec![1, 3, 4]);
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
        assert_eq!(run(&d, Some(1), Op::Eq, "Seoul").unwrap(), vec![1, 4]);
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
        assert!(filter(&d.0, 1, &f, &AtomicU64::new(0), &|| true).is_err());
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
