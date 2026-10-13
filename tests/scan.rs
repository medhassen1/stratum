mod common;

use common::temp_dir;
use stratum::{Db, Options};

fn small() -> Options {
    Options::new()
        .memtable_bytes(1024)
        .block_size(128)
        .l0_compaction_trigger(0)
}

fn keys(scan: stratum::Scan) -> Vec<String> {
    scan.map(|r| String::from_utf8(r.unwrap().0).unwrap())
        .collect()
}

fn fill(db: &mut Db, n: u32) {
    for i in 0..n {
        db.put(format!("key-{i:04}").as_bytes(), format!("v{i}").as_bytes())
            .unwrap();
    }
}

#[test]
fn scan_all_returns_sorted_live_entries() {
    let dir = temp_dir("scan-all");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    for k in ["delta", "alpha", "charlie", "bravo"] {
        db.put(k.as_bytes(), k.as_bytes()).unwrap();
    }
    assert_eq!(
        keys(db.scan(None, None).unwrap()),
        ["alpha", "bravo", "charlie", "delta"]
    );
}

#[test]
fn scan_respects_half_open_bounds() {
    let dir = temp_dir("scan-bounds");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    fill(&mut db, 20);
    let got = keys(db.scan(Some(b"key-0005"), Some(b"key-0008")).unwrap());
    assert_eq!(got, ["key-0005", "key-0006", "key-0007"]);
    assert_eq!(
        keys(db.scan(Some(b"key-0018"), None).unwrap()),
        ["key-0018", "key-0019"]
    );
    assert_eq!(
        keys(db.scan(None, Some(b"key-0002")).unwrap()),
        ["key-0000", "key-0001"]
    );
    assert!(keys(db.scan(Some(b"key-0005"), Some(b"key-0005")).unwrap()).is_empty());
    assert!(keys(db.scan(Some(b"zzz"), None).unwrap()).is_empty());
}

#[test]
fn scan_rejects_inverted_ranges() {
    let dir = temp_dir("scan-inverted");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    assert!(db.scan(Some(b"b"), Some(b"a")).is_err());
}

#[test]
fn scan_merges_memtable_and_many_tables() {
    let dir = temp_dir("scan-merge");
    let mut db = Db::open(&dir, small()).unwrap();
    fill(&mut db, 800);
    assert!(
        db.stats().num_tables >= 5,
        "need several tables, got {}",
        db.stats().num_tables
    );
    let all = keys(db.scan(None, None).unwrap());
    assert_eq!(all.len(), 800);
    assert!(all.windows(2).all(|w| w[0] < w[1]));
    let mid = keys(db.scan(Some(b"key-0100"), Some(b"key-0110")).unwrap());
    assert_eq!(mid.len(), 10);
    assert_eq!(mid[0], "key-0100");
}

#[test]
fn newer_writes_and_deletes_override_older_tables_in_scans() {
    let dir = temp_dir("scan-shadow");
    let mut db = Db::open(&dir, small()).unwrap();
    fill(&mut db, 50);
    db.flush().unwrap();
    db.put(b"key-0010", b"rewritten").unwrap();
    db.delete(b"key-0011").unwrap();
    db.flush().unwrap();
    db.delete(b"key-0012").unwrap();
    db.put(b"key-0013", b"in-memtable").unwrap();
    let rows: Vec<(String, String)> = db
        .scan(Some(b"key-0009"), Some(b"key-0015"))
        .unwrap()
        .map(|r| {
            let (k, v) = r.unwrap();
            (String::from_utf8(k).unwrap(), String::from_utf8(v).unwrap())
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            ("key-0009".into(), "v9".into()),
            ("key-0010".into(), "rewritten".into()),
            ("key-0013".into(), "in-memtable".into()),
            ("key-0014".into(), "v14".into()),
        ]
    );
}

#[test]
fn scan_limit_stops_early() {
    let dir = temp_dir("scan-limit");
    let mut db = Db::open(&dir, small()).unwrap();
    fill(&mut db, 100);
    db.delete(b"key-0000").unwrap();
    let got = keys(db.scan(None, None).unwrap().limit(3));
    assert_eq!(got, ["key-0001", "key-0002", "key-0003"]);
}

#[test]
fn prefix_scans_use_the_next_prefix_as_bound() {
    let dir = temp_dir("scan-prefix");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    for k in [
        "user:1", "user:2", "user:3", "users", "usev", "uses", "post:1",
    ] {
        db.put(k.as_bytes(), b"x").unwrap();
    }
    assert_eq!(
        keys(db.scan_prefix(b"user:").unwrap()),
        ["user:1", "user:2", "user:3"]
    );
    assert_eq!(
        keys(db.scan_prefix(b"user").unwrap()),
        ["user:1", "user:2", "user:3", "users"]
    );
    assert!(keys(db.scan_prefix(b"nothing").unwrap()).is_empty());
    assert_eq!(keys(db.scan_prefix(b"").unwrap()).len(), 7);
}

#[test]
fn prefix_end_handles_carry_and_unbounded_prefixes() {
    assert_eq!(Db::prefix_end(b"abc"), Some(b"abd".to_vec()));
    assert_eq!(Db::prefix_end(&[0x61, 0xFF]), Some(vec![0x62]));
    assert_eq!(Db::prefix_end(&[0xFF, 0xFF]), None);
    assert_eq!(Db::prefix_end(b""), None);
}

#[test]
fn prefix_scan_with_high_bytes_has_no_upper_bound() {
    let dir = temp_dir("scan-prefix-ff");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    db.put(&[0xFF, 0xFF], b"a").unwrap();
    db.put(&[0xFF, 0xFF, 0x01], b"b").unwrap();
    db.put(&[0xFE], b"c").unwrap();
    assert_eq!(db.scan_prefix(&[0xFF, 0xFF]).unwrap().count(), 2);
}

#[test]
fn reverse_scan_returns_descending_keys() {
    let dir = temp_dir("scan-reverse");
    let mut db = Db::open(&dir, small()).unwrap();
    fill(&mut db, 40);
    db.delete(b"key-0038").unwrap();
    let rows = db.scan_reverse(Some(b"key-0035"), None).unwrap();
    let got: Vec<String> = rows
        .into_iter()
        .map(|(k, _)| String::from_utf8(k).unwrap())
        .collect();
    assert_eq!(got, ["key-0039", "key-0037", "key-0036", "key-0035"]);
}

#[test]
fn a_scan_is_a_snapshot_unaffected_by_later_writes() {
    let dir = temp_dir("scan-snapshot");
    let mut db = Db::open(&dir, small()).unwrap();
    fill(&mut db, 30);
    let scan = db.scan(None, None).unwrap();
    db.put(b"key-9999", b"late").unwrap();
    db.delete(b"key-0000").unwrap();
    db.flush().unwrap();
    let got = keys(scan);
    assert_eq!(got.len(), 30);
    assert_eq!(got[0], "key-0000");
    assert!(!got.contains(&"key-9999".to_string()));
}
