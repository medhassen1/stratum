mod common;

use common::temp_dir;
use stratum::{Options, SharedDb, WriteBatch};

fn open(name: &str) -> SharedDb {
    SharedDb::open(temp_dir(name), Options::default()).unwrap()
}

#[test]
fn basic_put_get_delete() {
    let db = open("basic");
    assert_eq!(db.get(b"k").unwrap(), None);
    db.put(b"k", b"v").unwrap();
    assert_eq!(db.get(b"k").unwrap(), Some(b"v".to_vec()));
    db.delete(b"k").unwrap();
    assert_eq!(db.get(b"k").unwrap(), None);
    assert!(db.put(b"", b"x").is_err());
}

#[test]
fn clones_share_one_database() {
    let db = open("clones");
    let other = db.clone();
    db.put(b"from-a", b"1").unwrap();
    other.put(b"from-b", b"2").unwrap();
    assert_eq!(other.get(b"from-a").unwrap(), Some(b"1".to_vec()));
    assert_eq!(db.get(b"from-b").unwrap(), Some(b"2".to_vec()));
}

#[test]
fn write_batch_is_applied_together() {
    let db = open("batch");
    db.put(b"old", b"x").unwrap();
    let mut batch = WriteBatch::new();
    batch.put(b"a", b"1").put(b"b", b"2").delete(b"old");
    db.write(&batch).unwrap();
    assert!(db.contains(b"a").unwrap() && db.contains(b"b").unwrap());
    assert!(!db.contains(b"old").unwrap());
    db.write(&WriteBatch::new()).unwrap();
}

#[test]
fn multi_get_returns_one_answer_per_key() {
    let db = open("mget");
    db.put(b"a", b"1").unwrap();
    db.put(b"c", b"3").unwrap();
    let got = db.multi_get(&[b"a", b"b", b"c", b"a"]).unwrap();
    assert_eq!(
        got,
        vec![
            Some(b"1".to_vec()),
            None,
            Some(b"3".to_vec()),
            Some(b"1".to_vec())
        ]
    );
    assert!(db.multi_get(&[]).unwrap().is_empty());
    assert!(db.multi_get(&[b"a", b""]).is_err());
}

#[test]
fn delete_many_counts_only_existing_distinct_keys() {
    let db = open("delmany");
    db.put(b"a", b"1").unwrap();
    db.put(b"b", b"2").unwrap();
    assert_eq!(db.delete_many(&[b"a", b"zzz", b"a", b"b"]).unwrap(), 2);
    assert_eq!(db.delete_many(&[b"a"]).unwrap(), 0);
    assert!(!db.contains(b"a").unwrap() && !db.contains(b"b").unwrap());
}

#[test]
fn scans_and_snapshots_through_the_shared_handle() {
    let db = open("scans");
    for k in ["a1", "a2", "b1"] {
        db.put(k.as_bytes(), b"v").unwrap();
    }
    let snap = db.snapshot();
    db.put(b"a3", b"v").unwrap();
    db.delete(b"a1").unwrap();

    let keys = |rows: Vec<(Vec<u8>, Vec<u8>)>| -> Vec<String> {
        rows.into_iter()
            .map(|(k, _)| String::from_utf8(k).unwrap())
            .collect()
    };
    assert_eq!(
        keys(db.scan_prefix(b"a").unwrap().collect_pairs().unwrap()),
        ["a2", "a3"]
    );
    assert_eq!(
        keys(snap.scan_prefix(b"a").unwrap().collect_pairs().unwrap()),
        ["a1", "a2"]
    );
    assert_eq!(
        keys(db.scan_reverse(None, None).unwrap()),
        ["b1", "a3", "a2"]
    );
    assert_eq!(keys(db.dump().unwrap()), ["a2", "a3", "b1"]);
    let bounded = db
        .scan(Some(b"a2"), Some(b"b1"))
        .unwrap()
        .collect_pairs()
        .unwrap();
    assert_eq!(keys(bounded), ["a2", "a3"]);
}

/// Poll until `cond` holds, failing the test after a generous timeout.
fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !cond() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn background_worker_flushes_a_full_memtable() {
    let db = SharedDb::open(
        temp_dir("bg-flush"),
        Options::new().memtable_bytes(4096).l0_compaction_trigger(0),
    )
    .unwrap();
    for i in 0..200u32 {
        db.put(format!("key{i:05}").as_bytes(), &[7u8; 64]).unwrap();
    }
    wait_for("a background flush", || db.stats().background_flushes > 0);
    let stats = db.stats();
    assert!(stats.num_tables >= 1, "{stats}");
    assert_eq!(stats.sequence, 200);
    for i in 0..200u32 {
        assert!(db.contains(format!("key{i:05}").as_bytes()).unwrap());
    }
}

#[test]
fn background_worker_compacts_level_zero() {
    let db = SharedDb::open(
        temp_dir("bg-compact"),
        Options::new().memtable_bytes(2048).l0_compaction_trigger(3),
    )
    .unwrap();
    for i in 0..600u32 {
        db.put(format!("key{:05}", i % 150).as_bytes(), &[1u8; 48])
            .unwrap();
    }
    wait_for("a background compaction", || {
        db.stats().background_compactions > 0
    });
    wait_for("level 0 to drain", || {
        db.stats().tables_per_level.first().copied().unwrap_or(0) < 3
    });
    for i in 0..150u32 {
        assert_eq!(
            db.get(format!("key{i:05}").as_bytes()).unwrap(),
            Some(vec![1u8; 48])
        );
    }
}

#[test]
fn explicit_flush_compact_and_compact_all() {
    let db = SharedDb::open(
        temp_dir("explicit"),
        Options::new().l0_compaction_trigger(0),
    )
    .unwrap();
    for round in 0..3u8 {
        for i in 0..20u8 {
            db.put(&[b'k', i], &[round]).unwrap();
        }
        db.flush().unwrap();
    }
    assert_eq!(db.stats().num_tables, 3);
    assert_eq!(
        db.compact().unwrap(),
        0,
        "trigger 0 disables automatic planning"
    );
    let report = db.compact_all().unwrap().expect("three tables to merge");
    assert_eq!(report.tables_in, 3);
    assert_eq!(db.stats().num_tables, 1);
    assert_eq!(db.get(&[b'k', 5]).unwrap(), Some(vec![2u8]));
    assert_eq!(db.compact_all().unwrap(), None);
}

#[test]
fn compact_runs_pending_work_on_the_calling_thread() {
    let db = SharedDb::open(
        temp_dir("compact-now"),
        Options::new()
            .memtable_bytes(1 << 30)
            .l0_compaction_trigger(2),
    )
    .unwrap();
    for round in 0..4u8 {
        db.put(b"k", &[round]).unwrap();
        db.put(&[b'x', round], b"filler").unwrap();
        db.flush().unwrap();
    }
    let ran = db.compact().unwrap();
    let stats = db.stats();
    assert!(ran + stats.background_compactions as usize >= 1, "{stats}");
    assert_eq!(db.get(b"k").unwrap(), Some(vec![3u8]));
}
