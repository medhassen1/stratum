//! Rough write and read throughput numbers for a local build.
//!
//! Run with `cargo run --release --example throughput -- 200000`.

use std::time::Instant;

use stratum::{Db, Options, SyncMode};

fn main() -> stratum::Result<()> {
    let n: usize = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(100_000);
    let dir = std::env::temp_dir().join("stratum-example-throughput");
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::open(
        &dir,
        Options::new().sync(SyncMode::None).memtable_bytes(8 << 20),
    )?;

    let value = vec![7u8; 100];
    let start = Instant::now();
    for i in 0..n {
        db.put(format!("key-{i:010}").as_bytes(), &value)?;
    }
    db.flush()?;
    let write = start.elapsed();

    let start = Instant::now();
    let mut found = 0usize;
    for i in (0..n).step_by(7) {
        if db.get(format!("key-{i:010}").as_bytes())?.is_some() {
            found += 1;
        }
    }
    let read = start.elapsed();

    let start = Instant::now();
    let scanned = db.scan(None, None)?.count();
    let scan = start.elapsed();

    let start = Instant::now();
    let report = db.compact_all()?;
    let compact = start.elapsed();

    let stats = db.stats();
    println!(
        "writes: {n} in {:.2?} ({:.0}/s)",
        write,
        n as f64 / write.as_secs_f64()
    );
    println!(
        "reads:  {found} in {:.2?} ({:.0}/s)",
        read,
        found as f64 / read.as_secs_f64()
    );
    println!(
        "scan:   {scanned} entries in {:.2?} ({:.0}/s)",
        scan,
        scanned as f64 / scan.as_secs_f64()
    );
    if let Some(r) = report {
        println!(
            "compact_all: {} -> {} tables in {:.2?}",
            r.tables_in, r.tables_out, compact
        );
    }
    println!(
        "cache:  {:.1}% hit rate",
        db.cache_stats().hit_rate() * 100.0
    );
    println!(
        "tables: {} totalling {} bytes",
        stats.num_tables, stats.table_bytes
    );
    Ok(())
}
