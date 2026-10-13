mod common;

use common::temp_dir;
use stratum::{Db, Options};

fn opts() -> Options {
    Options::new()
        .memtable_bytes(1024)
        .block_size(128)
        .l0_compaction_trigger(0)
}

fn fill(db: &mut Db, n: u32) {
    for i in 0..n {
        db.put(format!("key-{i:04}").as_bytes(), b"cache-me-please")
            .unwrap();
    }
    db.flush().unwrap();
}

#[test]
fn repeated_reads_are_served_from_the_block_cache() {
    let dir = temp_dir("cache-hits");
    let mut db = Db::open(&dir, opts()).unwrap();
    fill(&mut db, 200);
    db.clear_cache();
    let base = db.cache_stats();
    assert_eq!(
        db.get(b"key-0100").unwrap(),
        Some(b"cache-me-please".to_vec())
    );
    let after_first = db.cache_stats();
    assert!(after_first.misses > base.misses);
    assert_eq!(
        db.get(b"key-0100").unwrap(),
        Some(b"cache-me-please".to_vec())
    );
    let after_second = db.cache_stats();
    assert_eq!(
        after_second.misses, after_first.misses,
        "second read must not miss"
    );
    assert!(after_second.hits > after_first.hits);
    assert!(after_second.hit_rate() > 0.0);
}

#[test]
fn a_disabled_cache_never_holds_blocks() {
    let dir = temp_dir("cache-off");
    let mut db = Db::open(&dir, opts().block_cache_bytes(0)).unwrap();
    fill(&mut db, 100);
    for _ in 0..3 {
        db.get(b"key-0050").unwrap();
    }
    let s = db.cache_stats();
    assert_eq!((s.entries, s.used_bytes), (0, 0));
    assert_eq!(s.hits, 0);
}

#[test]
fn the_cache_respects_its_byte_budget() {
    let dir = temp_dir("cache-budget");
    let mut db = Db::open(&dir, opts().block_cache_bytes(600)).unwrap();
    fill(&mut db, 400);
    for i in 0..400 {
        db.get(format!("key-{i:04}").as_bytes()).unwrap();
    }
    let s = db.cache_stats();
    assert!(s.used_bytes <= 600, "{s:?}");
    assert!(s.entries >= 1);
}

#[test]
fn scans_share_the_cache_with_point_reads() {
    let dir = temp_dir("cache-scan");
    let mut db = Db::open(&dir, opts()).unwrap();
    fill(&mut db, 200);
    db.clear_cache();
    assert_eq!(db.scan(None, None).unwrap().count(), 200);
    let after_scan = db.cache_stats();
    assert!(after_scan.entries > 0);
    let misses = after_scan.misses;
    for i in (0..200).step_by(13) {
        db.get(format!("key-{i:04}").as_bytes()).unwrap();
    }
    assert_eq!(
        db.cache_stats().misses,
        misses,
        "blocks loaded by the scan should satisfy point reads"
    );
}

#[test]
fn compaction_evicts_blocks_of_deleted_tables() {
    let dir = temp_dir("cache-evict");
    let mut db = Db::open(&dir, opts()).unwrap();
    fill(&mut db, 300);
    for i in (0..300).step_by(7) {
        db.get(format!("key-{i:04}").as_bytes()).unwrap();
    }
    assert!(db.cache_stats().entries > 0);
    db.compact_all().unwrap();
    assert_eq!(
        db.cache_stats().entries,
        0,
        "stale blocks of removed tables must go"
    );
    assert_eq!(
        db.get(b"key-0014").unwrap(),
        Some(b"cache-me-please".to_vec())
    );
    assert!(db.cache_stats().entries > 0);
}

#[test]
fn stats_report_cache_counters() {
    let dir = temp_dir("cache-stats");
    let mut db = Db::open(&dir, opts()).unwrap();
    fill(&mut db, 100);
    db.get(b"key-0001").unwrap();
    db.get(b"key-0001").unwrap();
    let s = db.stats();
    assert!(s.cache_hits >= 1 && s.cache_misses >= 1);
    assert!(s.cache_bytes > 0);
    assert!(s.to_string().contains("block cache:"));
}
