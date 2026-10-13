mod common;

use common::temp_dir;
use stratum::{Db, Options};

fn manual() -> Options {
    Options::new().l0_compaction_trigger(0)
}

#[test]
fn snapshot_ignores_later_writes() {
    let dir = temp_dir("snap-writes");
    let mut db = Db::open(&dir, manual()).unwrap();
    db.put(b"a", b"1").unwrap();
    let snap = db.snapshot();
    db.put(b"a", b"2").unwrap();
    db.put(b"b", b"new").unwrap();
    assert_eq!(snap.get(b"a").unwrap(), Some(b"1".to_vec()));
    assert_eq!(snap.get(b"b").unwrap(), None);
    assert_eq!(db.get(b"a").unwrap(), Some(b"2".to_vec()));
    assert_eq!(db.get(b"b").unwrap(), Some(b"new".to_vec()));
}

#[test]
fn snapshot_ignores_later_deletes() {
    let dir = temp_dir("snap-deletes");
    let mut db = Db::open(&dir, manual()).unwrap();
    db.put(b"keep", b"v").unwrap();
    db.put(b"gone", b"v").unwrap();
    let snap = db.snapshot();
    db.delete(b"gone").unwrap();
    assert_eq!(db.get(b"gone").unwrap(), None);
    assert_eq!(snap.get(b"gone").unwrap(), Some(b"v".to_vec()));
    assert!(snap.contains(b"gone").unwrap());
}

#[test]
fn snapshot_sees_deletes_made_before_it() {
    let dir = temp_dir("snap-before-delete");
    let mut db = Db::open(&dir, manual()).unwrap();
    db.put(b"k", b"v").unwrap();
    db.flush().unwrap();
    db.delete(b"k").unwrap();
    let snap = db.snapshot();
    db.put(b"k", b"back").unwrap();
    assert_eq!(snap.get(b"k").unwrap(), None);
    assert_eq!(db.get(b"k").unwrap(), Some(b"back".to_vec()));
}

#[test]
fn snapshot_survives_flush() {
    let dir = temp_dir("snap-flush");
    let mut db = Db::open(&dir, manual()).unwrap();
    db.put(b"a", b"1").unwrap();
    let snap = db.snapshot();
    db.put(b"a", b"2").unwrap();
    db.flush().unwrap();
    assert_eq!(snap.get(b"a").unwrap(), Some(b"1".to_vec()));
    assert_eq!(db.get(b"a").unwrap(), Some(b"2".to_vec()));
}

#[test]
fn snapshot_survives_compaction_deleting_its_files() {
    let dir = temp_dir("snap-compact");
    let mut db = Db::open(&dir, manual()).unwrap();
    for round in 0..3u8 {
        for i in 0..20u8 {
            db.put(&[b'k', i], &[round]).unwrap();
        }
        db.flush().unwrap();
    }
    let snap = db.snapshot();
    let before: Vec<_> = db.tables().iter().map(|t| t.path.clone()).collect();
    assert_eq!(before.len(), 3);

    for i in 0..20u8 {
        db.put(&[b'k', i], b"latest").unwrap();
    }
    db.compact_all().unwrap();
    for path in &before {
        assert!(!path.exists(), "{} should be deleted", path.display());
    }
    // The files are gone from the directory but the snapshot still reads them.
    for i in 0..20u8 {
        assert_eq!(snap.get(&[b'k', i]).unwrap(), Some(vec![2u8]));
        assert_eq!(db.get(&[b'k', i]).unwrap(), Some(b"latest".to_vec()));
    }
    assert_eq!(snap.table_count(), 3);
}
