//! Text of a block of cells for the clipboard: tab-separated, as spreadsheets
//! expect it.

use crate::doc::Document;
use crate::{parse, text};
use rayon::prelude::*;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// Rows read by one task.
const CHUNK: usize = 256;
/// Tasks between two checks of the size.
const BATCH: usize = 64;

/// The cells of `cols`, in that order, for `count` rows named by `row_at`.
/// With `rest`, cells from that column on follow in the rows that have them.
/// Fails once the text is longer than `max` bytes.
pub fn block(
    doc: &Document,
    count: usize,
    row_at: impl Fn(usize) -> usize + Sync,
    cols: &[usize],
    rest: Option<usize>,
    max: usize,
) -> Result<String, String> {
    let size = AtomicUsize::new(0);
    let part = |chunk: usize| {
        let mut out = String::new();
        for i in chunk * CHUNK..count.min((chunk + 1) * CHUNK) {
            let row = row_at(i);
            if !doc.can_copy(row) {
                return Err("the row is too long to copy".to_string());
            }
            let from = out.len();
            if i > 0 {
                out.push('\n');
            }
            push_row(doc, row, cols, rest, &mut out);
            let added = out.len() - from;
            if size.fetch_add(added, Relaxed) + added > max {
                return Err("too much to copy".into());
            }
        }
        Ok(out)
    };
    let chunks: Vec<usize> = (0..count.div_ceil(CHUNK)).collect();
    let mut out = String::new();
    for batch in chunks.chunks(BATCH) {
        let parts: Vec<String> = batch.par_iter().map(|&c| part(c)).collect::<Result<_, _>>()?;
        parts.iter().for_each(|p| out.push_str(p));
    }
    Ok(out)
}

fn push_row(doc: &Document, row: usize, cols: &[usize], rest: Option<usize>, out: &mut String) {
    let rec = doc.full_record(row);
    let needed = if rest.is_some() { usize::MAX } else { cols.iter().max().map_or(0, |&c| c + 1) };
    let spans: Vec<(usize, usize)> = doc.cell_spans(&rec).take(needed).collect();
    let more = rest.map_or(0..0, |c| c..spans.len());
    for (i, c) in cols.iter().copied().chain(more).enumerate() {
        if i > 0 {
            out.push('\t');
        }
        let Some(&(from, to)) = spans.get(c) else { continue };
        let value = text::decode(doc.enc, &parse::cell_value(&rec[from..to], doc.quote_aware));
        if value.contains(['\t', '\n', '\r', '"']) {
            out.push('"');
            out.push_str(&value.replace('"', "\"\""));
            out.push('"');
        } else {
            out.push_str(&value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64};

    fn open(name: &str, content: &str) -> Document {
        let path = std::env::temp_dir().join(format!("nue_copy_{}_{name}.csv", std::process::id()));
        std::fs::write(&path, content).unwrap();
        Document::open(path.to_str().unwrap(), true, &AtomicU64::new(0), &AtomicBool::new(false)).unwrap()
    }

    #[test]
    fn copies_the_chosen_cells_in_order() {
        let doc = open("order", "a,b,c\n1,\"x\ty\",3\n4\n7,\"say \"\"hi\"\"\",\"l1\r\nl2\"\n");
        assert_eq!(block(&doc, 1, |i| i + 1, &[2, 0], None, 100).unwrap(), "3\t1");
        assert_eq!(
            block(&doc, 3, |i| i + 1, &[1, 2], None, 100).unwrap(),
            "\"x\ty\"\t3\n\t\n\"say \"\"hi\"\"\"\t\"l1\r\nl2\""
        );
        let view = [3usize, 0];
        assert_eq!(block(&doc, 2, |i| view[i], &[0], None, 100).unwrap(), "7\na");
    }

    #[test]
    fn rows_longer_than_the_known_columns_keep_their_cells() {
        let doc = open("rest", "a,b\n1,2\n3,4,5,6\n7\n");
        assert_eq!(block(&doc, 4, |i| i, &[1], Some(2), 100).unwrap(), "b\n2\n4\t5\t6\n");
    }

    #[test]
    fn keeps_every_row_across_tasks_and_stops_at_the_limit() {
        let n = CHUNK * BATCH * 2 + 7;
        let rows: Vec<String> = (0..n).map(|i| i.to_string()).collect();
        let doc = open("many", &format!("{}\n", rows.join("\n")));
        let want = rows.join("\n");
        assert_eq!(block(&doc, n, |i| i, &[0], None, want.len()).unwrap(), want);
        assert_eq!(block(&doc, n, |i| i, &[0], None, want.len() - 1).unwrap_err(), "too much to copy");
    }
}
