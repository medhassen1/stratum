//! Benchmark harness. Prints a markdown table.
//!
//! ```text
//! cargo run --release --example bench -- [--keys N] [--value-size N] [--threads N]
//!                                         [--sync-keys N] [--dir PATH]
//! ```
//!
//! Workloads run in order against one database directory, each starting from
//! the state the previous one left, like db_bench. Numbers depend heavily on
//! the machine and file system; see `docs/BENCHMARKS.md` for a recorded run.

use std::time::{Duration, Instant};

use stratum::{Db, Options, SharedDb, SyncMode, WriteBatch};

struct Args {
    keys: usize,
    value_size: usize,
    threads: usize,
    sync_keys: usize,
    dir: Option<std::path::PathBuf>,
}

fn parse_args() -> Args {
    let mut a = Args {
        keys: 200_000,
        value_size: 100,
        threads: 4,
        sync_keys: 2_000,
        dir: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        if flag == "--dir" {
            a.dir = Some(it.next().expect("--dir needs a path").into());
            continue;
        }
        let mut value = |name: &str| -> usize {
            it.next()
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(|| panic!("{name} needs a number"))
        };
        match flag.as_str() {
            "--keys" => a.keys = value("--keys"),
            "--value-size" => a.value_size = value("--value-size"),
            "--threads" => a.threads = value("--threads"),
            "--sync-keys" => a.sync_keys = value("--sync-keys"),
            other => panic!("unknown flag {other}"),
        }
    }
    a
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

fn key(i: usize) -> Vec<u8> {
    format!("key-{i:012}").into_bytes()
}

struct Row {
    name: &'static str,
    ops: usize,
    elapsed: Duration,
    bytes: usize,
    note: String,
}

fn row(
    name: &'static str,
    ops: usize,
    elapsed: Duration,
    bytes: usize,
    note: impl Into<String>,
) -> Row {
    Row {
        name,
        ops,
        elapsed,
        bytes,
        note: note.into(),
    }
}

fn print(rows: &[Row]) {
    println!("| workload | ops | seconds | ops/sec | MB/sec | notes |");
    println!("| --- | ---: | ---: | ---: | ---: | --- |");
    for r in rows {
        let secs = r.elapsed.as_secs_f64().max(1e-9);
        println!(
            "| {} | {} | {:.3} | {:.0} | {:.1} | {} |",
            r.name,
            r.ops,
            secs,
            r.ops as f64 / secs,
            r.bytes as f64 / secs / 1e6,
            r.note
        );
    }
}

fn main() -> stratum::Result<()> {
    let args = parse_args();
    // fsync is free on tmpfs, so point --dir at a real disk for honest numbers.
    let base = args.dir.clone().unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("stratum-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let value = vec![b'v'; args.value_size];
    let record = 16 + args.value_size;
    let mut rows = Vec::new();

    let options = Options::new().memtable_bytes(4 << 20);
    let mut db = Db::open(&dir, options.clone())?;

    // 1. Sequential fill.
    let t = Instant::now();
    for i in 0..args.keys {
        db.put(&key(i), &value)?;
    }
    rows.push(row(
        "fill sequential",
        args.keys,
        t.elapsed(),
        args.keys * record,
        "",
    ));

    // 2. Overwrite in random order.
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let t = Instant::now();
    for _ in 0..args.keys {
        db.put(&key(rng.next() as usize % args.keys), &value)?;
    }
    let s = db.stats();
    rows.push(row(
        "overwrite random",
        args.keys,
        t.elapsed(),
        args.keys * record,
        format!(
            "{} compactions, write amp {:.2}",
            s.compactions,
            s.metrics.write_amplification()
        ),
    ));

    // 3. Batched writes, 100 per batch.
    let batches = args.keys / 100;
    let t = Instant::now();
    for b in 0..batches {
        let mut batch = WriteBatch::new();
        for j in 0..100 {
            batch.put(&key(b * 100 + j), &value);
        }
        db.write(&batch)?;
    }
    rows.push(row(
        "write batches of 100",
        batches * 100,
        t.elapsed(),
        batches * 100 * record,
        "",
    ));

    db.flush()?;
    db.compact_all()?;
    let s = db.stats();
    let shape = format!("{} tables {:?}", s.num_tables, s.tables_per_level);

    // 4. Random reads that hit, then misses.
    let reads = args.keys.min(200_000);
    let t = Instant::now();
    let mut found = 0;
    for _ in 0..reads {
        if db.get(&key(rng.next() as usize % args.keys))?.is_some() {
            found += 1;
        }
    }
    rows.push(row(
        "read random (hit)",
        reads,
        t.elapsed(),
        reads * record,
        format!("{found} found; {shape}"),
    ));

    let t = Instant::now();
    let mut hits = 0;
    for _ in 0..reads {
        if db
            .get(&key(args.keys + rng.next() as usize % args.keys))?
            .is_some()
        {
            hits += 1;
        }
    }
    rows.push(row(
        "read random (miss)",
        reads,
        t.elapsed(),
        0,
        format!("{hits} false hits (bloom filters)"),
    ));

    // 5. Scans.
    let t = Instant::now();
    let mut n = 0;
    for row_ in db.scan(None, None)? {
        row_?;
        n += 1;
    }
    rows.push(row("scan everything", n, t.elapsed(), n * record, ""));

    let t = Instant::now();
    let mut total = 0;
    for _ in 0..1000 {
        let from = key(rng.next() as usize % args.keys);
        total += db.scan(Some(&from), None)?.take(100).count();
    }
    rows.push(row(
        "scan 100 from random key (x1000)",
        total,
        t.elapsed(),
        total * record,
        "",
    ));

    // 6. Durable writes.
    drop(db);
    let sync_dir = dir.join("sync");
    let mut sdb = Db::open(&sync_dir, Options::new().sync(SyncMode::Always))?;
    let t = Instant::now();
    for i in 0..args.sync_keys {
        sdb.put(&key(i), &value)?;
    }
    rows.push(row(
        "fill with fsync per write",
        args.sync_keys,
        t.elapsed(),
        args.sync_keys * record,
        "SyncMode::Always",
    ));
    drop(sdb);

    // 7. Concurrent readers on a shared handle, plus one writer.
    let shared = SharedDb::open(&dir, options)?;
    let per_thread = reads / args.threads.max(1);
    let t = Instant::now();
    let handles: Vec<_> = (0..args.threads)
        .map(|id| {
            let db = shared.clone();
            let keys = args.keys;
            std::thread::spawn(move || {
                let mut rng = Rng(0xABCDEF + id as u64 * 7919);
                let mut found = 0usize;
                for _ in 0..per_thread {
                    if db.get(&key(rng.next() as usize % keys)).unwrap().is_some() {
                        found += 1;
                    }
                }
                found
            })
        })
        .collect();
    let found: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
    rows.push(row(
        "concurrent reads",
        per_thread * args.threads,
        t.elapsed(),
        per_thread * args.threads * record,
        format!("{} threads, {found} found", args.threads),
    ));

    let writers = args.threads.max(1);
    let per_writer = args.keys / 4 / writers;
    let t = Instant::now();
    let handles: Vec<_> = (0..writers)
        .map(|id| {
            let db = shared.clone();
            let value = value.clone();
            std::thread::spawn(move || {
                for i in 0..per_writer {
                    db.put(&key(id * per_writer + i), &value).unwrap();
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    rows.push(row(
        "concurrent writes",
        per_writer * writers,
        t.elapsed(),
        per_writer * writers * record,
        format!("{writers} threads, background maintenance"),
    ));
    shared.shutdown()?;

    println!(
        "keys={} value_size={} record~{}B threads={}\n",
        args.keys, args.value_size, record, args.threads
    );
    print(&rows);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
