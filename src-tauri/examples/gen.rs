//! Generates a test CSV: `cargo run --release --example gen -- <path> <rows>`.
//! Every 1000th row has a quoted field with an embedded newline and comma.

use std::io::{BufWriter, Write};

fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: gen <path> <rows>");
    let rows: u64 = args.next().expect("usage: gen <path> <rows>").parse().expect("rows must be a number");
    let cities = ["서울", "부산", "대구", "인천", "광주", "대전", "울산", "세종"];
    let mut w = BufWriter::with_capacity(1 << 20, std::fs::File::create(&path)?);
    writeln!(w, "id,name,city,amount,created_at,memo")?;
    let mut x: u64 = 0x9e3779b97f4a7c15;
    for i in 1..=rows {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let memo = if i % 1000 == 0 { format!("\"note {i},\nsecond line\"") } else { format!("memo-{}", x % 100_000) };
        writeln!(
            w,
            "{i},user_{:06},{},{}.{:02},2026-{:02}-{:02} {:02}:{:02}:{:02},{memo}",
            x % 1_000_000,
            cities[(x % 8) as usize],
            x % 100_000,
            x % 100,
            1 + x % 12,
            1 + x % 28,
            x % 24,
            x % 60,
            (x >> 8) % 60,
        )?;
    }
    if rows > 0 {
        // Unique marker near the end for search tests.
        writeln!(w, "{},FINDME_LAST,제주,0.00,2026-12-31 23:59:59,end", rows + 1)?;
    }
    w.flush()
}
