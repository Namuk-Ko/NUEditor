//! Splits a single record into cells and detects the delimiter.

use std::borrow::Cow;

/// Cell delimiter: one or more bytes in the file's encoding.
#[derive(Clone)]
pub struct Delim {
    bytes: Vec<u8>,
    /// In CP949 the second byte of a character can equal a letter, or pair up
    /// with the next character to look like another one. Matches must then
    /// start on a character.
    by_char: bool,
}

impl Delim {
    /// `bytes` must not be empty.
    pub fn new(bytes: &[u8], cp949: bool) -> Self {
        let by_char = cp949 && bytes.iter().any(|b| b.is_ascii_alphabetic() || !b.is_ascii());
        Self { bytes: bytes.to_vec(), by_char }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Whether an unquoted cell with this value would be split or read back
    /// shifted: it contains the delimiter, or ends with the start of one or
    /// with half a character that would pair up with it.
    pub fn clashes(&self, value: &[u8]) -> bool {
        self.find(value).is_some()
            || self.by_char && cut_char(value)
            || (1..self.bytes.len()).any(|k| value.ends_with(&self.bytes[..k]))
    }

    /// Whether an unquoted cell can end in a way that `clashes`.
    pub fn can_clash(&self) -> bool {
        self.by_char || self.bytes.len() > 1
    }

    /// Whether `before`, the text of the file up to some place outside quotes,
    /// ends with a delimiter that `find` would stop at. The last bytes alone do
    /// not tell: `|||` with the delimiter `||` ends one byte after it.
    pub fn ends(&self, before: &[u8]) -> bool {
        if !before.ends_with(&self.bytes) {
            return false;
        }
        if self.bytes.len() == 1 && !self.by_char {
            return true;
        }
        // Neither can be part of a delimiter, so matches start anew after them.
        let mut at = memchr::memrchr2(b'\n', b'"', before).map_or(0, |p| p + 1);
        while at < before.len() {
            match self.find(&before[at..]) {
                Some(p) => at += p + self.bytes.len(),
                None => return false,
            }
        }
        true
    }

    /// First delimiter in `hay`, which must start on a character.
    fn find(&self, hay: &[u8]) -> Option<usize> {
        let first = self.bytes[0];
        if self.by_char {
            let mut i = 0;
            while i < hay.len() {
                if hay[i..].starts_with(&self.bytes) {
                    return Some(i);
                }
                i += if hay[i] > 0x80 { 2 } else { 1 };
            }
            return None;
        }
        if self.bytes.len() == 1 {
            return memchr::memchr(first, hay);
        }
        memchr::memchr_iter(first, hay).find(|&p| hay[p..].starts_with(&self.bytes))
    }
}

/// Whether CP949 bytes end in the middle of a character.
fn cut_char(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        i += if bytes[i] > 0x80 { 2 } else { 1 };
    }
    i > bytes.len()
}

/// Strips one trailing `\n` and an optional `\r` before it.
pub fn trim_eol(rec: &[u8]) -> &[u8] {
    let rec = rec.strip_suffix(b"\n").unwrap_or(rec);
    rec.strip_suffix(b"\r").unwrap_or(rec)
}

/// Splits a record into cell values. Quotes only open a quoted field at the
/// start of a cell; `""` inside a quoted field is an escaped quote.
pub fn split_record(rec: &[u8], delim: &Delim, quote_aware: bool) -> Vec<Vec<u8>> {
    spans(rec, delim, quote_aware)
        .map(|(s, e)| cell_value(&rec[s..e], quote_aware).into_owned())
        .collect()
}

/// Byte ranges of the raw cells in a record, quotes included. Always yields
/// at least one (possibly empty) cell.
pub fn spans<'a>(
    rec: &'a [u8],
    delim: &'a Delim,
    quote_aware: bool,
) -> impl Iterator<Item = (usize, usize)> + 'a {
    let mut start = Some(0);
    std::iter::from_fn(move || {
        let s = start?;
        let e = cell_end(rec, s, delim, quote_aware);
        start = (e < rec.len()).then_some(e + delim.bytes.len());
        Some((s, e))
    })
}

/// Raw bytes of cell `n`, or `None` if the record has fewer cells.
pub fn nth_cell<'a>(rec: &'a [u8], delim: &Delim, quote_aware: bool, n: usize) -> Option<&'a [u8]> {
    spans(rec, delim, quote_aware).nth(n).map(|(s, e)| &rec[s..e])
}

/// End of the cell starting at `start`: the next delimiter outside quotes, or
/// the end of the record.
fn cell_end(rec: &[u8], start: usize, delim: &Delim, quote_aware: bool) -> usize {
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
    delim.find(&rec[i..]).map_or(rec.len(), |p| i + p)
}

/// Whether a raw cell does not go on past its end because of an open quote.
pub fn is_closed(raw: &[u8]) -> bool {
    let Some(mut rest) = raw.strip_prefix(b"\"") else { return true };
    while let Some(p) = memchr::memchr(b'"', rest) {
        rest = &rest[p + 1..];
        match rest.strip_prefix(b"\"") {
            Some(after) => rest = after,
            None => return true,
        }
    }
    false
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

    fn one(b: u8) -> Delim {
        Delim::new(&[b], false)
    }

    fn cells(rec: &str, delim: u8) -> Vec<String> {
        split_record(rec.as_bytes(), &one(delim), true)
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
        let got = split_record(b"\"a,b\"", &one(b','), false);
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
        assert_eq!(nth_cell(rec, &one(b','), true, 1), Some(&b"\"x, \"\"y\"\"\""[..]));
        assert_eq!(cell_value(nth_cell(rec, &one(b','), true, 1).unwrap(), true).as_ref(), b"x, \"y\"");
        assert_eq!(nth_cell(rec, &one(b','), true, 2), Some(&b"3"[..]));
        assert_eq!(nth_cell(rec, &one(b','), true, 3), None);
    }

    #[test]
    fn multi_byte_delimiters() {
        let split = |rec: &[u8], d: &[u8], cp949| split_record(rec, &Delim::new(d, cp949), true);
        let pilcrow = "\u{b6}".as_bytes();
        // U+00B5 shares its first byte with the pilcrow.
        assert_eq!(split("a\u{b6}\u{b5}\u{b6}\"x\u{b6}y\"\u{b6}".as_bytes(), pilcrow, false), vec![b"a".to_vec(), "\u{b5}".into(), "x\u{b6}y".into(), b"".to_vec()]);
        assert_eq!(split(b"a||b|c||", b"||", false), vec![&b"a"[..], b"b|c", b""]);
    }

    #[test]
    fn cp949_delimiter_only_matches_whole_characters() {
        // A2 D2 is the pilcrow; here it also straddles two other characters.
        let rec = [0xB0, 0xA2, 0xD2, 0xA1, 0xA2, 0xD2, b'b'];
        assert_eq!(split_record(&rec, &Delim::new(&[0xA2, 0xD2], true), true), vec![rec[..4].to_vec(), b"b".to_vec()]);
        // The second byte of this character is the letter A.
        let rec = [0x81, b'A', b'A', b'x'];
        assert_eq!(split_record(&rec, &Delim::new(b"A", true), true), vec![vec![0x81, b'A'], b"x".to_vec()]);
    }

    #[test]
    fn detects_tab_and_ignores_quoted_commas() {
        assert_eq!(detect_delimiter(b"\"a,b,c\"\tx\ty"), b'\t');
        assert_eq!(detect_delimiter(b"a;b;c"), b';');
        assert_eq!(detect_delimiter(b"single"), b',');
    }
}
