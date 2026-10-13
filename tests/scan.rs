mod common;

use common::temp_dir;
use stratum::{Db, Options};

fn small() -> Options {
    Options::new().memtable_bytes(1024).block_size(128).l0_compaction_trigger(0)
}

fn keys(scan: stratum::Scan) -> Vec<String> {
    scan.map(|r| String::from_utf8(r.unwrap().0).unwrap()).collect()
}

fn fill(db: &mut Db, n: u32) {
    for i in 0..n {
        db.put(format!("key-{i:04}").as_bytes(), format!("v{i}").as_bytes()).unwrap();
    }
}

#[test]
fn scan_all_returns_sorted_live_entries() {
    let dir = temp_dir("scan-all");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    for k in ["delta", "alpha", "charlie", "bravo"] {
        db.put(k.as_bytes(), k.as_bytes()).unwrap();
    }
    assert_eq!(keys(db.scan(None, None).unwrap()), ["alpha", "bravo", "charlie", "delta"]);
}

#[test]
fn scan_respects_half_open_bounds() {
    let dir = temp_dir("scan-bounds");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    fill(&mut db, 20);
    let got = keys(db.scan(Some(b"key-0005"), Some(b"key-0008")).unwrap());
    assert_eq!(got, ["key-0005", "key-0006", "key-0007"]);
    assert_eq!(keys(db.scan(Some(b"key-0018"), None).unwrap()), ["key-0018", "key-0019"]);
    assert_eq!(keys(db.scan(None, Some(b"key-0002")).unwrap()), ["key-0000", "key-0001"]);
    assert!(keys(db.scan(Some(b"key-0005"), Some(b"key-0005")).unwrap()).is_empty());
    assert!(keys(db.scan(Some(b"zzz"), None).unwrap()).is_empty());
}

#[test]
fn scan_rejects_inverted_ranges() {
    let dir = temp_dir("scan-inverted");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    assert!(db.scan(Some(b"b"), Some(b"a")).is_err());
}

