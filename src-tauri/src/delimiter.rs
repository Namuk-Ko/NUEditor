//! Judges whether the delimiter in use fits a file, from its first rows.

use crate::parse::{spans, Delim};
use encoding_rs::{Encoding, EUC_KR};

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

/// Most common column count and how many rows have it.
fn shape(rows: &[&[u8]], delim: &Delim, quote_aware: bool) -> (usize, usize) {
    let mut counts: Vec<usize> = rows.iter().map(|r| spans(r, delim, quote_aware).count()).collect();
    counts.sort_unstable();
    counts.chunk_by(|a, b| a == b).map(|run| (run[0], run.len())).max_by_key(|&(_, n)| n).unwrap_or((1, 0))
}

/// `rows` are the first records of the file, without blank ones.
pub fn check(rows: &[&[u8]], current: &Delim, quote_aware: bool, enc: &'static Encoding) -> Verdict {
    if rows.len() < 2 {
        return Verdict::Fits;
    }
    // One odd row is allowed even in a short file: often a title line.
    let even = |hits: usize| hits >= 2 && rows.len() - hits <= (rows.len() / 10).max(1);
    let (cols, hits) = shape(rows, current, quote_aware);
    let good = cols > 1 && even(hits);
    let best = KNOWN
        .iter()
        .filter_map(|d| {
            let (bytes, _, unmappable) = enc.encode(d);
            if unmappable || bytes == current.bytes() {
                return None;
            }
            let delim = Delim::new(&bytes, enc == EUC_KR);
            let (c, h) = shape(rows, &delim, quote_aware);
            // Lists inside one column can split evenly too, but the header
            // then does not. Only a file that reads badly may have a title.
            let header = !good || spans(rows[0], &delim, quote_aware).count() == c;
            (c > 1 && even(h) && header).then_some((c, *d))
        })
        .max_by_key(|&(c, _)| c);
    match best {
        // A delimiter that already works is only questioned by a much better one.
        Some((c, d)) if !good || c >= cols * 2 => Verdict::Suggest(d.to_string(), c),
        _ if good => Verdict::Fits,
        _ if cols > 1 => {
            if hits * 10 < rows.len() * 7 {
                Verdict::Unclear
            } else {
                Verdict::Fits
            }
        }
        // A single column is normal for a plain list of values.
        _ => {
            let hidden = UNUSUAL.iter().any(|&b| {
                let (c, h) = shape(rows, &Delim::new(&[b], false), quote_aware);
                c > 1 && even(h)
            });
            if hidden { Verdict::Unclear } else { Verdict::Fits }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::UTF_8;

    fn verdict(text: &str, current: &str) -> Verdict {
        let rows: Vec<&[u8]> = text.lines().map(str::as_bytes).collect();
        check(&rows, &Delim::new(current.as_bytes(), false), true, UTF_8)
    }

    #[test]
    fn tsv_read_as_csv_suggests_tab() {
        assert_eq!(verdict("id\tname\tcity\n1\tkim\tSeoul, KR\n2\tlee\tBusan\n", ","), Verdict::Suggest("\t".into(), 3));
        // A title line with commas fools detection on the first line.
        assert_eq!(verdict("report, 2026, draft\nid\tname\n1\tkim\n", ","), Verdict::Suggest("\t".into(), 2));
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
