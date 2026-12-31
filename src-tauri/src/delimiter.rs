//! Judges whether the delimiter in use fits a file, from its first rows.

use crate::index;
use crate::parse::{spans, trim_eol, Delim};
use encoding_rs::{Encoding, EUC_KR};
use std::sync::atomic::{AtomicBool, AtomicU64};

/// Delimiters worth recommending.
const KNOWN: [&str; 7] = ["\t", ",", "|", ";", "\u{b6}", "^", "\u{1}"];
/// Not common enough to recommend, but a sign that the file has columns.
const UNUSUAL: &[u8] = b"~$*`\\\x02\x03\x04\x05\x06\x07\x08\x0b\x0c\x14\x1c\x1d\x1e\x1f";

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Fits,
    /// Another delimiter splits the rows evenly into this many columns.
    Suggest(String, usize),
    /// The rows do not split evenly, and no known delimiter does better.
    Unclear,
}

/// How the first rows split.
struct Shape {
    /// Columns of the first row.
    first: usize,
    /// Most common column count and how many rows have it.
    cols: usize,
    hits: usize,
    rows: usize,
}

impl Shape {
    /// One odd row is allowed even in a short file: often a title line.
    fn is_even(&self) -> bool {
        self.cols > 1 && self.hits >= 2 && self.rows - self.hits <= (self.rows / 10).max(1)
    }
}

/// Where rows end depends on the delimiter too, as it tells which quotes hold a
/// line end. So each one splits `head` itself.
fn shape(head: &[u8], whole: bool, delim: &Delim, quote_aware: bool) -> Shape {
    let index = index::build_record_starts(head, 0, quote_aware, delim, &AtomicU64::new(0), &AtomicBool::new(false));
    let starts = index.map_or(Vec::new(), |i| i.starts);
    let ends = starts.iter().skip(1).map(|&s| s as usize).chain(whole.then_some(head.len()));
    let mut counts: Vec<usize> = starts
        .iter()
        .zip(ends)
        .take(300)
        .map(|(&s, e)| trim_eol(&head[s as usize..e]))
        .filter(|row| !row.is_empty())
        .take(200)
        .map(|row| spans(row, delim, quote_aware).count())
        .collect();
    let (first, rows) = (counts.first().copied().unwrap_or(1), counts.len());
    counts.sort_unstable();
    let (cols, hits) =
        counts.chunk_by(|a, b| a == b).map(|run| (run[0], run.len())).max_by_key(|&(_, n)| n).unwrap_or((1, 0));
    Shape { first, cols, hits, rows }
}

/// `head` is the start of the file, or all of it if `whole`.
pub fn check(head: &[u8], whole: bool, current: &Delim, quote_aware: bool, enc: &'static Encoding) -> Verdict {
    let now = shape(head, whole, current, quote_aware);
    if now.rows < 2 {
        return Verdict::Fits;
    }
    let (cols, good) = (now.cols, now.is_even());
    let best = KNOWN
        .iter()
        .filter_map(|d| {
            let (bytes, _, unmappable) = enc.encode(d);
            if unmappable || bytes == current.bytes() {
                return None;
            }
            let delim = Delim::new(&bytes, enc == EUC_KR);
            let s = shape(head, whole, &delim, quote_aware);
            // Lists inside one column can split evenly too, but the header
            // then does not. Only a file that reads badly may have a title.
            let header = !good || s.first == s.cols;
            (s.is_even() && header).then_some((s.cols, *d))
        })
        .max_by_key(|&(c, _)| c);
    match best {
        // A delimiter that already works is only questioned by a much better one.
        Some((c, d)) if !good || c >= cols * 2 => Verdict::Suggest(d.to_string(), c),
        _ if good => Verdict::Fits,
        _ if cols > 1 => {
            if now.hits * 10 < now.rows * 7 {
                Verdict::Unclear
            } else {
                Verdict::Fits
            }
        }
        // A single column is normal for a plain list of values.
        _ => {
            let hidden = UNUSUAL.iter().any(|&b| shape(head, whole, &Delim::new(&[b], false), quote_aware).is_even());
            if hidden { Verdict::Unclear } else { Verdict::Fits }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::UTF_8;

    fn verdict(text: &str, current: &str) -> Verdict {
        check(text.as_bytes(), true, &Delim::new(current.as_bytes(), false), true, UTF_8)
    }

    #[test]
    fn tsv_read_as_csv_suggests_tab() {
        assert_eq!(verdict("id\tname\tcity\n1\tkim\tSeoul, KR\n2\tlee\tBusan\n", ","), Verdict::Suggest("\t".into(), 3));
        // A title line with commas fools detection on the first line.
        assert_eq!(verdict("report, 2026, draft\nid\tname\n1\tkim\n", ","), Verdict::Suggest("\t".into(), 2));
    }

    #[test]
    fn cells_of_several_lines_do_not_hide_the_delimiter() {
        let t = "report, 2026, draft\nid\tname\tmemo\n1\tkim\t\"a\nb\nc\"\n2\tlee\t\"d\ne\nf\"\n3\tpark\t\"g\nh\ni\"\n";
        assert_eq!(verdict(t, ","), Verdict::Suggest("\t".into(), 3));
        assert_eq!(verdict(t, "\t"), Verdict::Fits);
    }

    #[test]
    fn one_comma_in_every_row_does_not_hide_the_tabs() {
        let t = "a\tb\tc\tx, y\n1\t2\t3\tp, q\n4\t5\t6\tr, s\n";
        assert_eq!(verdict(t, ","), Verdict::Suggest("\t".into(), 4));
    }

    #[test]
    fn right_delimiter_is_left_alone() {
        assert_eq!(verdict("id,tags\n1,\"a|b|c|d\"\n2,\"a|b\"\n3,x\n", ","), Verdict::Fits);
        assert_eq!(verdict("a\tb\n1\t2\n3\t4\n", "\t"), Verdict::Fits);
        assert_eq!(verdict("only one row", ","), Verdict::Fits);
    }

    #[test]
    fn lists_inside_a_column_are_not_the_delimiter() {
        assert_eq!(verdict("id,tags\n1,\"a|b|c|d\"\n2,\"e|f|g|h\"\n3,\"i|j|k|l\"\n", ","), Verdict::Fits);
        assert_eq!(verdict("id,tags\n1,a;b;c;d\n2,e;f;g;h\n3,i;j;k;l\n", ","), Verdict::Fits);
        assert_eq!(verdict("https://y.example/watch?v=a\nhttps://y.example/watch?v=b\nhttps://y.example/watch?v=c\n", ","), Verdict::Fits);
    }

    #[test]
    fn plain_list_is_not_questioned() {
        assert_eq!(verdict("https://a.example/x\nhttps://b.example/y\nhttps://c.example/z\n", ","), Verdict::Fits);
        assert_eq!(verdict("apple\nbanana pie\ncherry\n", ","), Verdict::Fits);
    }

    #[test]
    fn unknown_delimiter_asks_for_a_check() {
        assert_eq!(verdict("id~name~city\n1~kim~Seoul\n2~lee~Busan\n", ","), Verdict::Unclear);
        assert_eq!(verdict("a,b\n1\n1,2,3\n1,2,3,4\n1,2,3,4,5\n", ","), Verdict::Unclear);
    }
}
