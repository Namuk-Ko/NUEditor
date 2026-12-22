//! Times open/index, random row reads and search on a file:
//! `cargo run --release --example bench -- <path>`.

use nueditor_lib::doc::Document;
use nueditor_lib::matcher::Matcher;
use nueditor_lib::view::{self, Filter, Filters, Op};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::Instant;

fn main() {
    let path = std::env::args().nth(1).expect("usage: bench <path>");
    let t = Instant::now();
    let doc = Document::open(&path, true, &AtomicU64::new(0), &AtomicBool::new(false)).expect("open failed");
    let n = doc.row_count();
    println!("index: {n} rows in {:.2}s", t.elapsed().as_secs_f64());

    let exact = |v: &str| Matcher::new(doc.enc, v, true).expect("bad text");
    for &r in &[0, n / 2, n.saturating_sub(40)] {
        let t = Instant::now();
        let rows = doc.rows(r, 40, 2000);
        println!("rows({r}, 40): {} rows in {:.3}ms, first = {:?}", rows.len(), t.elapsed().as_secs_f64() * 1e3, rows.first());
    }

    let t = Instant::now();
    let hit = doc.find(&exact("FINDME_LAST"), 0);
    println!("find FINDME_LAST: {hit:?} in {:.2}s", t.elapsed().as_secs_f64());
    if let Some(h) = hit {
        println!("  row = {:?}", doc.rows(h, 1, 200));
    }
    let t = Instant::now();
    println!("find 제주 from 1: {:?} in {:.2}s", doc.find(&exact("제주"), 1), t.elapsed().as_secs_f64());
    let t = Instant::now();
    println!("find missing: {:?} in {:.2}s", doc.find(&exact("NO_SUCH_TEXT_XYZ"), 0), t.elapsed().as_secs_f64());

    if std::env::args().nth(2).as_deref() != Some("--view") {
        return;
    }
    let done = AtomicU64::new(0);
    let never = || false;
    let filters = [
        ("city contains 서울", Filter { column: Some(2), op: Op::Contains, value: "서울".into(), match_case: true }),
        ("row contains 서울", Filter { column: None, op: Op::Contains, value: "서울".into(), match_case: true }),
        ("name regex ^FINDME", Filter { column: Some(1), op: Op::Regex, value: "^FINDME".into(), match_case: true }),
        ("amount > 99990", Filter { column: Some(3), op: Op::Gt, value: "99990".into(), match_case: true }),
    ];
    let mut seoul = Vec::new();
    for (label, f) in filters {
        let t = Instant::now();
        let f = Filters { conditions: vec![f], any: false };
        let rows = view::filter(&doc, 1, &f, &done, &never).expect("filter failed");
        println!("filter {label}: {} rows in {:.2}s", rows.len(), t.elapsed().as_secs_f64());
        if label.starts_with("city") {
            seoul = rows;
        }
    }
    let bad = seoul.iter().step_by(1000).filter(|&&r| doc.rows_at(&[r], 100)[0][2] != "서울").count();
    println!("mapping check: {} sampled, {bad} mismatched", seoul.len().div_ceil(1000));

    let all: Vec<u32> = (1..n as u32).collect();
    for (label, col, desc) in [("amount asc", 3, false), ("name desc", 1, true), ("city asc", 2, false)] {
        let t = Instant::now();
        let rows = view::sort(&doc, &all, col, desc, &done, &never).expect("sort failed");
        let firsts: Vec<_> = rows.iter().take(3).map(|&r| doc.rows_at(&[r], 40)[0][col].clone()).collect();
        println!("sort {label} (all {} rows): {:.2}s, first = {firsts:?}", rows.len(), t.elapsed().as_secs_f64());
    }
    let t = Instant::now();
    let rows = view::sort(&doc, &seoul, 3, true, &done, &never).expect("sort failed");
    println!("sort seoul by amount desc ({} rows): {:.2}s", rows.len(), t.elapsed().as_secs_f64());
}
