//! Writes a document, or its filter/sort result, to a new file with another
//! delimiter and/or encoding. The original file is never written to.

use crate::doc::Document;
use crate::parse::{self, Delim};
use crate::replace::Replacer;
use encoding_rs::{Encoding, EUC_KR, UTF_8};
use rayon::prelude::*;
use serde::Deserialize;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// Input bytes converted in parallel before each write, and per parallel part.
/// Bounds memory use, except that a single longer record is never split.
const BATCH_BYTES: usize = 64 << 20;
const PART_BYTES: usize = 1 << 20;
/// A longer record needs several times its size in memory. In practice it is
/// the rest of a file after a stray quote.
pub(crate) const MAX_RECORD: usize = 256 << 20;

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    Utf8,
    /// With a byte order mark, which Excel needs to recognise UTF-8.
    Utf8Bom,
    Cp949,
}

pub struct Options<'a> {
    pub delimiter: &'a str,
    pub target: Target,
    /// Write substitutes for characters that cannot be converted. Without it
    /// nothing is saved when there are any.
    pub allow_lossy: bool,
    /// Replace while writing, in every row but the one given (a header).
    pub replace: Option<(&'a Replacer, Option<usize>)>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub saved: bool,
    pub rows: u64,
    pub lossy_rows: u64,
    /// Id of the first row with a character that cannot be converted.
    pub first_lossy: Option<u64>,
}

/// Deletes the temporary file unless the save finished.
struct TempFile(Option<PathBuf>);

impl Drop for TempFile {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

struct Converter<'a> {
    doc: &'a Document,
    /// Delimiter in the source encoding.
    delim: Delim,
    /// The delimiter stays, so records can be copied as they are.
    copy: bool,
    text: Transcoder,
    /// For rows without a line end of their own.
    eol: &'static [u8],
    replace: Option<(&'a Replacer, Option<usize>)>,
}

impl Converter<'_> {
    /// Appends row `i`; returns false if a character had to be substituted.
    /// `last` is true for the row that ends the new file.
    fn write_row(&self, i: usize, last: bool, out: &mut Vec<u8>) -> bool {
        let replaced = match self.replace {
            Some((r, head)) if head != Some(i) => r.rewrite(self.doc, &self.doc.full_record(i)),
            _ => None,
        };
        let rec = &*replaced.map_or_else(|| self.doc.full_record(i), |c| c.rec.into());
        // Rows keep the line ends they have. A row that was last in the file may
        // have none, which only the last row can do without.
        let eol = match self.doc.line_end(i) {
            Some(own) if own.ends_with(b"\n") || last => own,
            _ => self.eol,
        };
        let mut joined = Vec::new();
        // A record with an unclosed quote is last in the file, but sorting can
        // move it up, where a plain copy would swallow the rows after it.
        let unclosed = || {
            self.doc.quote_aware
                && memchr::memchr(b'"', rec).is_some()
                && self.doc.cell_spans(rec).last().is_some_and(|(s, e)| !parse::is_closed(&rec[s..e]))
        };
        // A CR at the end of the last cell would become part of another line end.
        let row = if self.copy && (!rec.ends_with(b"\r") || eol == b"\r\n") && (last || !unclosed()) {
            rec
        } else {
            for (k, (s, e)) in self.doc.cell_spans(rec).enumerate() {
                if k > 0 {
                    joined.extend_from_slice(self.delim.bytes());
                }
                write_cell(&rec[s..e], self.doc.quote_aware, &self.delim, &mut joined);
            }
            &joined
        };
        let clean = self.text.write(row, out);
        // An empty row without a line end would be gone.
        out.extend_from_slice(if row.is_empty() && eol.is_empty() { self.eol } else { eol });
        clean
    }
}

/// Converts text between encodings.
pub(crate) struct Transcoder {
    from: &'static Encoding,
    to: &'static Encoding,
    substitute: u8,
}

impl Transcoder {
    /// Characters that cannot be converted become one that is not part of
    /// `delimiter`.
    pub fn new(from: &'static Encoding, to: &'static Encoding, delimiter: &str) -> Self {
        let substitute = *b"?_#*-.".iter().find(|&&b| !delimiter.contains(b as char)).unwrap_or(&b'?');
        Self { from, to, substitute }
    }

    /// Appends `bytes`; returns false if a character had to be substituted.
    pub fn write(&self, bytes: &[u8], out: &mut Vec<u8>) -> bool {
        // Same encoding: bytes go through untouched. Invalid UTF-8 does not, as
        // it would make the new file look like CP949 when opened.
        let same = self.to == self.from && (self.to != UTF_8 || std::str::from_utf8(bytes).is_ok());
        if same || bytes.is_ascii() {
            out.extend_from_slice(bytes);
            return true;
        }
        let (text, broken) = self.from.decode_without_bom_handling(bytes);
        let (encoded, _, unmappable) = self.to.encode(&text);
        if !unmappable {
            out.extend_from_slice(&encoded);
            return !broken;
        }
        let mut buf = [0; 4];
        for c in text.chars() {
            let (b, _, bad) = self.to.encode(c.encode_utf8(&mut buf));
            if bad {
                out.push(self.substitute);
            } else {
                out.extend_from_slice(&b);
            }
        }
        false
    }
}

/// Appends one raw cell, quoted if it would otherwise not read back the same.
pub(crate) fn write_cell(raw: &[u8], quote_aware: bool, delim: &Delim, out: &mut Vec<u8>) {
    let value = parse::cell_value(raw, quote_aware);
    if !(value.contains(&b'"') || value.contains(&b'\n') || value.contains(&b'\r') || delim.clashes(&value)) {
        // Quotes that were there stay, e.g. around "001".
        let quoted = quote_aware && raw.first() == Some(&b'"') && raw.ends_with(b"\"") && raw.len() == value.len() + 2;
        out.extend_from_slice(if quoted { raw } else { &value });
        return;
    }
    out.push(b'"');
    for &b in value.iter() {
        if b == b'"' {
            out.push(b'"');
        }
        out.push(b);
    }
    out.push(b'"');
}

/// Splits the rows from `start` into parts of about `PART_BYTES` each, up to
/// `BATCH_BYTES` in total.
pub(crate) fn batch(start: usize, rows: usize, mut len: impl FnMut(usize) -> usize) -> Vec<Range<usize>> {
    let mut parts = Vec::new();
    let (mut from, mut size, mut total) = (start, 0, 0);
    for i in start..rows {
        let n = len(i);
        if i > from && size + n > PART_BYTES {
            parts.push(from..i);
            (from, size) = (i, 0);
        }
        if i > start && total + n > BATCH_BYTES {
            if i > from {
                parts.push(from..i);
            }
            return parts;
        }
        size += n;
        total += n;
    }
    parts.push(from..rows);
    parts
}

/// Saves `rows` (ids, in order) to `path`. The data goes to a temporary
/// file next to it first, so a failed or cancelled save leaves nothing behind
/// and an existing file is only replaced by a complete one.
pub fn save<R>(
    doc: &Document,
    path: &Path,
    rows: usize,
    row_at: R,
    options: &Options,
    done: &AtomicU64,
    cancel: &AtomicBool,
) -> Result<Outcome, String>
where
    R: Fn(usize) -> usize + Sync,
{
    let to = if options.target == Target::Cp949 { EUC_KR } else { UTF_8 };
    if options.delimiter.is_empty() || options.delimiter.contains(['"', '\n', '\r']) {
        return Err("unsupported delimiter".into());
    }
    let (bytes, _, missing) = doc.enc.encode(options.delimiter);
    if missing {
        return Err("the delimiter does not exist in the encoding of the open file".into());
    }
    if to.encode(options.delimiter).2 {
        return Err("the delimiter does not exist in this encoding".into());
    }
    let converter = Converter {
        doc,
        delim: Delim::new(&bytes, doc.enc == EUC_KR),
        copy: options.delimiter == doc.delimiter(),
        text: Transcoder::new(doc.enc, to, options.delimiter),
        eol: if doc.uses_crlf() { b"\r\n" } else { b"\n" },
        replace: options.replace,
    };
    // A replace can make rows longer than measured here, so smaller batches
    // keep the memory in bounds for all but extreme replacements.
    let shrink = if options.replace.is_some() { 16 } else { 1 };
    let parts = |next| {
        let ranges = batch(next, rows, |i| doc.record_len(row_at(i)) * shrink);
        if ranges.iter().any(|r| doc.record_len(row_at(r.start)) > MAX_RECORD) {
            return Err("a row is too long".into());
        }
        Ok(ranges)
    };
    let write = |range: Range<usize>, out: &mut Vec<u8>| {
        let (mut lossy, mut first) = (0, None);
        for i in range {
            if cancel.load(Relaxed) {
                break;
            }
            let row = row_at(i);
            if !converter.write_row(row, i + 1 == rows, out) {
                lossy += 1;
                first.get_or_insert(row as u64);
            }
        }
        (lossy, first)
    };
    let bom = options.target == Target::Utf8Bom;
    write_file(path, rows, bom, options.allow_lossy, parts, write, done, cancel)
}

/// Writes `rows` rows to `path` by way of a temporary file. `parts` splits the
/// rows from a given one on into ranges to write in parallel, a batch at a
/// time. `write` appends one range and returns how many of its rows have
/// characters that cannot be converted, and the id of the first of them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_file(
    path: &Path,
    rows: usize,
    bom: bool,
    allow_lossy: bool,
    parts: impl Fn(usize) -> Result<Vec<Range<usize>>, String>,
    write: impl Fn(Range<usize>, &mut Vec<u8>) -> (u64, Option<u64>) + Sync,
    done: &AtomicU64,
    cancel: &AtomicBool,
) -> Result<Outcome, String> {
    // A short name of its own, since `path` may already be as long as allowed.
    static SAVES: AtomicU64 = AtomicU64::new(0);
    let id = SAVES.fetch_add(1, Relaxed);
    let tmp = path.with_file_name(format!("nueditor-{}-{id}.tmp", std::process::id()));
    let file = File::create(&tmp).map_err(|e| format!("cannot create file: {e}"))?;
    let mut guard = TempFile(Some(tmp.clone()));
    let mut w = BufWriter::with_capacity(1 << 20, file);
    let failed = |e: std::io::Error| format!("cannot write file: {e}");
    if bom {
        w.write_all(b"\xEF\xBB\xBF").map_err(failed)?;
    }

    let mut outcome = Outcome { rows: rows as u64, ..Outcome::default() };
    let mut next = 0;
    while next < rows {
        let ranges = parts(next)?;
        next = ranges.last().map_or(rows, |r| r.end);
        let written: Vec<(Vec<u8>, u64, Option<u64>)> = ranges
            .into_par_iter()
            .map(|range| {
                let mut out = Vec::new();
                let (lossy, first) = write(range, &mut out);
                (out, lossy, first)
            })
            .collect();
        if cancel.load(Relaxed) {
            return Err("cancelled".into());
        }
        for (out, lossy, first) in written {
            // Once the save is known to be refused, only the count matters.
            if allow_lossy || outcome.lossy_rows + lossy == 0 {
                w.write_all(&out).map_err(failed)?;
            }
            outcome.lossy_rows += lossy;
            outcome.first_lossy = outcome.first_lossy.or(first);
        }
        done.store(next as u64, Relaxed);
    }
    if outcome.lossy_rows > 0 && !allow_lossy {
        return Ok(outcome);
    }
    let file = w.into_inner().map_err(|e| failed(e.into_error()))?;
    file.sync_all().map_err(failed)?;
    drop(file); // Windows cannot rename an open file.
    if cancel.load(Relaxed) {
        return Err("cancelled".into());
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("cannot replace file: {e}"))?;
    guard.0 = None;
    outcome.saved = true;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let d = std::env::temp_dir().join(format!("nu_save_{}_{}", std::process::id(), N.fetch_add(1, Relaxed)));
            std::fs::create_dir_all(&d).unwrap();
            Self(d)
        }
        fn open(&self, name: &str, quote_aware: bool) -> Document {
            Document::open(self.0.join(name).to_str().unwrap(), quote_aware, &AtomicU64::new(0), &AtomicBool::new(false)).unwrap()
        }
        fn source(&self, bytes: &[u8], quote_aware: bool) -> Document {
            std::fs::write(self.0.join("in"), bytes).unwrap();
            self.open("in", quote_aware)
        }
        fn read(&self) -> Vec<u8> {
            std::fs::read(self.0.join("out")).unwrap()
        }
        fn save(&self, doc: &Document, delimiter: &str, target: Target, allow_lossy: bool) -> Result<Outcome, String> {
            let o = Options { delimiter, target, allow_lossy, replace: None };
            save(doc, &self.0.join("out"), doc.row_count(), |i| i, &o, &AtomicU64::new(0), &AtomicBool::new(false))
        }
        fn files(&self) -> usize {
            std::fs::read_dir(&self.0).unwrap().count()
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const TRICKY: &str = "id,text\r\n001,\"a\tb, c\"\r\n\"002\",\"say \"\"hi\"\"\r\nline 2\"\r\n3,\r\n\r\n4,\"x\"y\r\n";

    #[test]
    fn delimiter_change_quotes_only_what_needs_it() {
        let d = Dir::new();
        let doc = d.source(TRICKY.as_bytes(), true);
        assert!(d.save(&doc, "\t", Target::Utf8, false).unwrap().saved);
        let want = "id\ttext\r\n001\t\"a\tb, c\"\r\n\"002\"\t\"say \"\"hi\"\"\r\nline 2\"\r\n3\t\r\n\r\n4\txy\r\n";
        assert_eq!(String::from_utf8(d.read()).unwrap(), want);
        assert_eq!(d.files(), 2);
    }

    #[test]
    fn every_delimiter_reads_back_the_same_cells() {
        let text = "a|,|b,c||d\n\u{b6}x,y\u{b5}\u{b6},\"\"\n^,\u{1},가\n";
        for enc in [UTF_8, EUC_KR] {
            let d = Dir::new();
            let text = if enc == EUC_KR { text.replace('\u{b5}', "각") } else { text.into() };
            let mut doc = d.source(&enc.encode(&text).0, true);
            doc.set_delimiter(",").unwrap();
            for delim in ["\t", "|", "||", "\u{b6}", "^", "\u{1}", "x", ";"] {
                for target in [Target::Utf8, Target::Utf8Bom, Target::Cp949] {
                    if enc == UTF_8 && target == Target::Cp949 {
                        continue; // U+00B5 is not in CP949.
                    }
                    assert!(d.save(&doc, delim, target, false).unwrap().saved);
                    let mut back = d.open("out", true);
                    back.set_delimiter(delim).unwrap();
                    assert_eq!(back.row_count(), doc.row_count());
                    for i in 0..doc.row_count() {
                        assert_eq!(back.full_cells(i), doc.full_cells(i), "{delim:?} row {i}");
                    }
                }
            }
        }
    }

    #[test]
    fn same_delimiter_and_encoding_keeps_the_bytes() {
        let d = Dir::new();
        for quote_aware in [true, false] {
            let doc = d.source(b"a,\" b\"\n\"5\"\" x\",\xff\n", quote_aware);
            let target = if doc.enc == UTF_8 { Target::Utf8 } else { Target::Cp949 };
            d.save(&doc, ",", target, false).unwrap();
            assert_eq!(d.read(), b"a,\" b\"\n\"5\"\" x\",\xff\n");
        }
    }

    #[test]
    fn an_open_quote_does_not_swallow_the_rows_after_it() {
        let d = Dir::new();
        for last in ["9,\"open", "9,5\" pipe,\"open", "9,\"\"\"open"] {
            let doc = d.source(format!("1,a\n2,b\n{last}").as_bytes(), true);
            let o = Options { delimiter: ",", target: Target::Utf8, allow_lossy: false, replace: None };
            save(&doc, &d.0.join("out"), 3, |i| 2 - i, &o, &AtomicU64::new(0), &AtomicBool::new(false)).unwrap();
            let back = d.open("out", true);
            assert_eq!(back.row_count(), 3, "{last}");
            for i in 0..3 {
                assert_eq!(back.full_cells(i), doc.full_cells(2 - i), "{last}");
            }
        }
    }

    #[test]
    fn line_ends_stay_as_they_are() {
        let d = Dir::new();
        let files: [&[u8]; 6] = [
            b"a,b\r\n1,x\r\n2,y\n3,z", b"a,b\n1,\"p\r\nq\"\r\n2,y\r\n", b"a\r\r\n\r\n\nb\r", b"a\nb\n\n", b"a", b"1,\"p\nq\"\r\n",
        ];
        for bytes in files {
            for quote_aware in [true, false] {
                let doc = d.source(bytes, quote_aware);
                d.save(&doc, ",", Target::Utf8, false).unwrap();
                assert_eq!(String::from_utf8_lossy(&d.read()), String::from_utf8_lossy(bytes), "{quote_aware}");
            }
        }
        let doc = d.source(b"h,i\n\"", true);
        d.save(&doc, "\t", Target::Utf8, false).unwrap();
        assert_eq!(d.read(), b"h\ti\n\n");
        drop(doc); // Windows does not replace a file that is mapped
        // The row without a line end gets one when it is not the last.
        let doc = d.source(files[0], true);
        let o = Options { delimiter: "\t", target: Target::Utf8, allow_lossy: false, replace: None };
        save(&doc, &d.0.join("out"), 3, |i| [0, 3, 2][i], &o, &AtomicU64::new(0), &AtomicBool::new(false)).unwrap();
        assert_eq!(d.read(), b"a\tb\r\n3\tz\r\n2\ty\n");
    }

    #[test]
    fn unconvertible_characters_are_reported_before_saving() {
        let d = Dir::new();
        let doc = d.source("이름,메모\n가,ok\n나,\u{1F600}\n다,\u{1F600}!\n".as_bytes(), true);
        std::fs::write(d.0.join("out"), b"old").unwrap();
        let o = d.save(&doc, ",", Target::Cp949, false).unwrap();
        assert_eq!(o, Outcome { saved: false, rows: 4, lossy_rows: 2, first_lossy: Some(2) });
        assert_eq!((d.read(), d.files()), (b"old".to_vec(), 2));
        assert!(d.save(&doc, ",", Target::Cp949, true).unwrap().saved);
        assert_eq!(d.read(), EUC_KR.encode("이름,메모\n가,ok\n나,?\n다,?!\n").0.as_ref());
    }

    #[test]
    fn saves_rows_in_view_order_and_cancels_cleanly() {
        let d = Dir::new();
        let doc = d.source(b"h\n1\n2\n3\n", true);
        let o = Options { delimiter: ",", target: Target::Utf8Bom, allow_lossy: false, replace: None };
        let rows = [0usize, 3, 1];
        let out = d.0.join("out");
        save(&doc, &out, 3, |i| rows[i], &o, &AtomicU64::new(0), &AtomicBool::new(false)).unwrap();
        assert_eq!(d.read(), b"\xEF\xBB\xBFh\n3\n1\n");
        let r = save(&doc, &out, 3, |i| rows[i], &o, &AtomicU64::new(0), &AtomicBool::new(true));
        assert_eq!((r, d.files()), (Err("cancelled".into()), 2));
    }

    #[test]
    fn unclosed_quote_moved_up_does_not_swallow_rows() {
        let d = Dir::new();
        let doc = d.source(b"id,v\n1,z\n2,y\n3,5\" a\n", true);
        let o = Options { delimiter: ",", target: Target::Utf8, allow_lossy: false, replace: None };
        let rows = [0usize, 3, 2, 1];
        save(&doc, &d.0.join("out"), 4, |i| rows[i], &o, &AtomicU64::new(0), &AtomicBool::new(false)).unwrap();
        let back = d.open("out", true);
        assert_eq!(back.row_count(), 4);
        assert_eq!(back.full_cells(1), vec!["3", "5\" a"]);
    }

    #[test]
    fn invalid_utf8_is_reported_as_the_file_would_open_as_cp949() {
        let d = Dir::new();
        let doc = d.source(b"\xEF\xBB\xBFa\n\xb0\xa1\n", true);
        assert_eq!(d.save(&doc, ",", Target::Utf8Bom, false).unwrap().first_lossy, Some(1));
        assert_eq!(d.save(&doc, ",", Target::Utf8, false).unwrap().first_lossy, Some(1));
        assert!(d.save(&doc, ",", Target::Utf8, true).unwrap().saved);
        assert!(d.open("out", true).enc == UTF_8);
    }

    #[test]
    fn half_characters_and_stray_marks_keep_their_cells() {
        let d = Dir::new();
        // Half a CP949 character would pair up with the first byte of the pilcrow.
        let doc = d.source(b"\xb0,\xb0\xa1\n", true);
        assert!(doc.enc == EUC_KR);
        d.save(&doc, "\u{b6}", Target::Cp949, true).unwrap();
        let mut back = d.open("out", true);
        back.set_delimiter("\u{b6}").unwrap();
        assert_eq!(back.full_cells(0), doc.full_cells(0));
        let d = Dir::new();
        // An unclosed quote at the very end stays as it is.
        let doc = d.source(b"a,b\n3,\"abc\n", true);
        d.save(&doc, ",", Target::Utf8, false).unwrap();
        assert_eq!(d.read(), b"a,b\n3,\"abc\n");
        let d = Dir::new();
        // A CR that belongs to the value is not taken for a line end.
        let doc = d.source(b"a\nb\r\r\n", true);
        d.save(&doc, ",", Target::Utf8, false).unwrap();
        assert_eq!(d.open("out", true).full_cells(1), doc.full_cells(1));
    }

    #[test]
    fn the_substitute_is_never_part_of_the_delimiter() {
        let d = Dir::new();
        let doc = d.source("a,\u{1F600}\n".as_bytes(), true);
        d.save(&doc, "?_", Target::Cp949, true).unwrap();
        assert_eq!(d.read(), b"a?_#\n");
    }

    #[test]
    fn batches_cover_every_row_within_the_limits() {
        let len = |i: usize| if i % 1000 < 900 { 4 } else { 300_000 + (i == 950) as usize * (100 << 20) };
        let (mut next, rows) = (0, 5000);
        while next < rows {
            let parts = batch(next, rows, len);
            let mut total = 0;
            for p in parts {
                assert_eq!(p.start, next);
                let size: usize = p.clone().map(len).sum();
                assert!(p.len() == 1 || size <= PART_BYTES);
                total += size;
                next = p.end;
                assert!(total <= BATCH_BYTES || size > BATCH_BYTES);
            }
        }
        assert_eq!(next, rows);
    }

    #[test]
    fn long_records_are_not_cut() {
        let d = Dir::new();
        let long = "x".repeat(3 << 20);
        let doc = d.source(format!("a,{long}\n").as_bytes(), true);
        d.save(&doc, "\t", Target::Utf8, false).unwrap();
        assert_eq!(d.read(), format!("a\t{long}\n").as_bytes());
    }
}
