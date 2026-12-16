//! Splits a single record into cells and detects the delimiter.

use std::borrow::Cow;

/// Strips one trailing `\n` and an optional `\r` before it.
pub fn trim_eol(rec: &[u8]) -> &[u8] {
    let rec = rec.strip_suffix(b"\n").unwrap_or(rec);
    rec.strip_suffix(b"\r").unwrap_or(rec)
}

/// Splits a record into cell values. Quotes only open a quoted field at the
/// start of a cell; `""` inside a quoted field is an escaped quote.
pub fn split_record(rec: &[u8], delim: u8, quote_aware: bool) -> Vec<Vec<u8>> {
    spans(rec, delim, quote_aware)
        .map(|(s, e)| cell_value(&rec[s..e], quote_aware).into_owned())
        .collect()
}

/// Byte ranges of the raw cells in a record, quotes included. Always yields
/// at least one (possibly empty) cell.
pub fn spans(rec: &[u8], delim: u8, quote_aware: bool) -> impl Iterator<Item = (usize, usize)> + '_ {
    let mut start = Some(0);
    std::iter::from_fn(move || {
        let s = start?;
        let e = cell_end(rec, s, delim, quote_aware);
        start = (e < rec.len()).then_some(e + 1);
        Some((s, e))
    })
}

/// Raw bytes of cell `n`, or `None` if the record has fewer cells.
pub fn nth_cell(rec: &[u8], delim: u8, quote_aware: bool, n: usize) -> Option<&[u8]> {
    spans(rec, delim, quote_aware).nth(n).map(|(s, e)| &rec[s..e])
}

/// End of the cell starting at `start`: the next delimiter outside quotes, or
/// the end of the record.
fn cell_end(rec: &[u8], start: usize, delim: u8, quote_aware: bool) -> usize {
    let mut i = start;
    if quote_aware && rec.get(i) == Some(&b'"') {
        i += 1;
        loop {
            match memchr::memchr(b'"', &rec[i..]) {
                None => return rec.len(),
                Some(p) => {
                    i += p + 1;
                    if rec.get(i) == Some(&b'"') {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
        }
    }
    memchr::memchr(delim, &rec[i..]).map_or(rec.len(), |p| i + p)
}

/// Value of a raw cell: surrounding quotes removed and `""` unescaped. Text
/// after the closing quote is kept as is. Borrows unless unescaping is needed.
pub fn cell_value(raw: &[u8], quote_aware: bool) -> Cow<'_, [u8]> {
    if !quote_aware || raw.first() != Some(&b'"') {
        return Cow::Borrowed(raw);
    }
    let body = &raw[1..];
    match memchr::memchr(b'"', body) {
        None => return Cow::Borrowed(body),
        Some(p) if p + 1 == body.len() => return Cow::Borrowed(&body[..p]),
        _ => {}
    }
    let mut out = Vec::with_capacity(body.len());
    let mut i = 0;
    loop {
        match memchr::memchr(b'"', &body[i..]) {
            None => {
                out.extend_from_slice(&body[i..]);
                break;
            }
            Some(p) => {
                out.extend_from_slice(&body[i..i + p]);
                i += p + 1;
                if body.get(i) == Some(&b'"') {
                    out.push(b'"');
                    i += 1;
                } else {
                    out.extend_from_slice(&body[i..]);
                    break;
                }
            }
        }
    }
    Cow::Owned(out)
}

/// Picks the most frequent candidate delimiter (outside quotes) in the first
/// record. Defaults to comma.
pub fn detect_delimiter(first_record: &[u8]) -> u8 {
    const CANDIDATES: [u8; 4] = *b",\t;|";
    let mut counts = [0usize; 4];
    let mut in_quote = false;
    for &b in first_record {
        if b == b'"' {
            in_quote = !in_quote;
        } else if !in_quote {
            if let Some(k) = CANDIDATES.iter().position(|&c| c == b) {
                counts[k] += 1;
            }
        }
    }
    let best = (0..4).max_by_key(|&k| (counts[k], std::cmp::Reverse(k))).unwrap_or(0);
    if counts[best] == 0 {
        b','
    } else {
        CANDIDATES[best]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cells(rec: &str, delim: u8) -> Vec<String> {
        split_record(rec.as_bytes(), delim, true)
            .into_iter()
            .map(|c| String::from_utf8(c).unwrap())
            .collect()
    }

    #[test]
    fn trims_crlf_and_lf() {
        assert_eq!(trim_eol(b"a,b\r\n"), b"a,b");
        assert_eq!(trim_eol(b"a,b\n"), b"a,b");
        assert_eq!(trim_eol(b"a,b"), b"a,b");
    }

    #[test]
    fn splits_plain_cells() {
        assert_eq!(cells("a,b,,c", b','), vec!["a", "b", "", "c"]);
    }

    #[test]
    fn quoted_cell_with_delimiter_and_newline() {
        assert_eq!(cells("1,\"x, y\nz\",2", b','), vec!["1", "x, y\nz", "2"]);
    }

    #[test]
    fn escaped_quote_inside_quoted_cell() {
        assert_eq!(cells("\"say \"\"hi\"\"\"", b','), vec!["say \"hi\""]);
    }

    #[test]
    fn mid_cell_quote_is_literal() {
        assert_eq!(cells("5\" screen,ok", b','), vec!["5\" screen", "ok"]);
    }

    #[test]
    fn quote_unaware_keeps_quotes() {
        let got = split_record(b"\"a,b\"", b',', false);
        assert_eq!(got, vec![b"\"a".to_vec(), b"b\"".to_vec()]);
    }

    #[test]
    fn text_after_closing_quote_is_kept() {
        assert_eq!(cells("\"a\"b,c", b','), vec!["ab", "c"]);
        assert_eq!(cells("\"open, never closed", b','), vec!["open, never closed"]);
        assert_eq!(cells("a,", b','), vec!["a", ""]);
        assert_eq!(cells("", b','), vec![""]);
    }

    #[test]
    fn nth_cell_returns_raw_bytes() {
        let rec = b"1,\"x, \"\"y\"\"\",3";
        assert_eq!(nth_cell(rec, b',', true, 1), Some(&b"\"x, \"\"y\"\"\""[..]));
        assert_eq!(cell_value(nth_cell(rec, b',', true, 1).unwrap(), true).as_ref(), b"x, \"y\"");
        assert_eq!(nth_cell(rec, b',', true, 2), Some(&b"3"[..]));
        assert_eq!(nth_cell(rec, b',', true, 3), None);
    }

    #[test]
    fn detects_tab_and_ignores_quoted_commas() {
        assert_eq!(detect_delimiter(b"\"a,b,c\"\tx\ty"), b'\t');
        assert_eq!(detect_delimiter(b"a;b;c"), b';');
        assert_eq!(detect_delimiter(b"single"), b',');
    }
}
