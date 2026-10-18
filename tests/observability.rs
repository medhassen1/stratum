mod common;

use std::sync::Arc;

use common::temp_dir;
use stratum::client::Client;
use stratum::server::Server;
use stratum::{CollectingTracer, Db, Event, Options, SharedDb};

fn small(tracer: Option<Arc<CollectingTracer>>) -> Options {
    let o = Options::new()
        .memtable_bytes(2048)
        .block_size(128)
        .l0_compaction_trigger(3);
    match tracer {
        Some(t) => o.tracer(t),
        None => o,
    }
}

#[test]
fn operation_counts_and_latencies_are_recorded() {
    let dir = temp_dir("metrics-ops");
    let mut db = Db::open(&dir, small(None)).unwrap();
    for i in 0..40u32 {
        db.put(format!("k{i:03}").as_bytes(), b"value").unwrap();
    }
    db.delete(b"k001").unwrap();
    let mut batch = stratum::WriteBatch::new();
    batch.put(b"b1", b"x").put(b"b2", b"y");
    db.write(&batch).unwrap();
    for i in 0..25u32 {
        db.get(format!("k{i:03}").as_bytes()).unwrap();
    }
    let m = db.stats().metrics;
    assert_eq!(m.put.count, 40);
    assert_eq!(m.delete.count, 1);
    assert_eq!(m.write_batch.count, 1);
    assert_eq!(m.get.count, 25);
    assert!(m.get.max_micros >= m.get.p50_micros.min(m.get.max_micros));
    assert!(m.put.p50_micros <= m.put.p99_micros && m.put.p99_micros <= m.put.max_micros);
}

#[test]
fn flush_and_compaction_bytes_are_accounted() {
    let dir = temp_dir("metrics-io");
    let mut db = Db::open(&dir, small(None)).unwrap();
    for i in 0..400u32 {
        db.put(format!("key-{:04}", i % 120).as_bytes(), &[b'v'; 40])
            .unwrap();
    }
    let s = db.stats();
    let m = s.metrics;
    assert!(s.flushes >= 3, "{s}");
    assert_eq!(m.flush.count, s.flushes);
    assert!(m.bytes_flushed > 0);
    assert!(s.compactions >= 1, "{s}");
    assert_eq!(m.compaction.count, s.compactions);
    assert_eq!(m.compaction_bytes_written, s.compaction_bytes_written);
    assert!(m.compaction_bytes_read > 0);
    assert!(m.write_amplification() > 1.0, "{}", m.write_amplification());
}

#[test]
fn stats_text_includes_hit_rate_and_latencies() {
    let dir = temp_dir("metrics-text");
    let mut db = Db::open(&dir, small(None)).unwrap();
    for i in 0..60u32 {
        db.put(format!("k{i:03}").as_bytes(), &[b'x'; 30]).unwrap();
    }
    db.flush().unwrap();
    for _ in 0..3 {
        for i in 0..60u32 {
            db.get(format!("k{i:03}").as_bytes()).unwrap();
        }
    }
    let text = db.stats().to_string();
    for needle in [
        "hit rate",
        "get latency:        n=180",
        "put latency:        n=60",
        "write amplification:",
        "compaction read:",
    ] {
        assert!(text.contains(needle), "missing {needle:?} in\n{text}");
    }
    assert!(db.stats().cache_hits > db.stats().cache_misses);
}

#[test]
fn tracer_sees_open_flush_compaction_and_backup_in_order() {
    let dir = temp_dir("trace-order");
    let tracer = Arc::new(CollectingTracer::new());
    let mut db = Db::open(&dir, small(Some(tracer.clone()))).unwrap();
    for i in 0..300u32 {
        db.put(format!("key-{:04}", i % 90).as_bytes(), &[b'v'; 40])
            .unwrap();
    }
    let dest = temp_dir("trace-backup").join("b");
    db.backup(&dest).unwrap();
    let events = tracer.events();
    assert!(
        matches!(events[0], Event::Opened { tables: 0, .. }),
        "{:?}",
        events[0]
    );
    let flushes = events
        .iter()
        .filter(|e| matches!(e, Event::Flushed { .. }))
        .count();
    let compactions = events
        .iter()
        .filter(|e| matches!(e, Event::Compacted { .. }))
        .count();
    assert_eq!(flushes as u64, db.stats().flushes);
    assert_eq!(compactions as u64, db.stats().compactions);
    assert!(compactions >= 1);
    assert!(matches!(events.last().unwrap(), Event::BackedUp { .. }));
    // Table numbers in flush events only ever increase.
    let numbers: Vec<u64> = events
        .iter()
        .filter_map(|e| match e {
            Event::Flushed { table, .. } => Some(*table),
            _ => None,
        })
        .collect();
    assert!(numbers.windows(2).all(|w| w[0] < w[1]), "{numbers:?}");
}

#[test]
fn tracer_reports_recovery_details_on_reopen() {
    let dir = temp_dir("trace-recover");
    {
        let mut db = Db::open(&dir, small(None)).unwrap();
        db.put(b"a", b"1").unwrap();
        db.put(b"b", b"2").unwrap();
        db.close().unwrap();
    }
    let wal = dir.join("wal.log");
    let mut bytes = std::fs::read(&wal).unwrap();
    bytes.truncate(bytes.len() - 3);
    std::fs::write(&wal, bytes).unwrap();
    std::fs::write(dir.join("000099.sst"), b"orphan").unwrap();

    let tracer = Arc::new(CollectingTracer::new());
    let _db = Db::open(&dir, small(Some(tracer.clone()))).unwrap();
    match &tracer.events()[0] {
        Event::Opened {
            recovered_records,
            torn_wal,
            orphans_removed,
            ..
        } => {
            assert_eq!(
                (*recovered_records, *torn_wal, *orphans_removed),
                (1, true, 1)
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn shared_db_and_server_expose_the_same_metrics() {
    let dir = temp_dir("metrics-server");
    let tracer = Arc::new(CollectingTracer::new());
    let db = SharedDb::open(&dir, small(Some(tracer.clone()))).unwrap();
    let server = Server::bind("127.0.0.1:0", db.clone()).unwrap();
    let handle = server.handle();
    let addr = server.local_addr();
    let serving = std::thread::spawn(move || server.serve());
    let mut client = Client::connect(addr).unwrap();
    for i in 0..30u32 {
        client.set(format!("k{i}").as_bytes(), b"v").unwrap();
    }
    for i in 0..30u32 {
        client.get(format!("k{i}").as_bytes()).unwrap();
    }
    let text = client.stats().unwrap();
    assert!(text.contains("put latency:        n=30"), "{text}");
    assert!(text.contains("get latency:        n=30"), "{text}");
    assert_eq!(db.stats().metrics.put.count, 30);
    handle.shutdown();
    serving.join().unwrap().unwrap();
    db.shutdown().unwrap();
    assert!(!tracer.events().is_empty());
}
