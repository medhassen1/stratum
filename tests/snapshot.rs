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

#[test]
fn snapshot_scans_are_frozen() {
    let dir = temp_dir("snap-scan");
    let mut db = Db::open(&dir, manual()).unwrap();
    for k in ["a1", "a2", "b1", "b2"] {
        db.put(k.as_bytes(), b"old").unwrap();
    }
    db.flush().unwrap();
    db.put(b"a3", b"mem").unwrap();
    let snap = db.snapshot();

    db.delete(b"a1").unwrap();
    db.put(b"a2", b"changed").unwrap();
    db.put(b"a0", b"added").unwrap();
    db.flush().unwrap();

    let rows = snap.scan_prefix(b"a").unwrap().collect_pairs().unwrap();
    let keys: Vec<&[u8]> = rows.iter().map(|(k, _)| k.as_slice()).collect();
    assert_eq!(keys, vec![b"a1" as &[u8], b"a2", b"a3"]);
    assert_eq!(rows[1].1, b"old");

    let live = db.scan_prefix(b"a").unwrap().collect_pairs().unwrap();
    let keys: Vec<&[u8]> = live.iter().map(|(k, _)| k.as_slice()).collect();
    assert_eq!(keys, vec![b"a0" as &[u8], b"a2", b"a3"]);
}

#[test]
fn snapshot_reverse_scan_dump_and_multi_get() {
    let dir = temp_dir("snap-misc");
    let mut db = Db::open(&dir, manual()).unwrap();
    for (i, k) in ["a", "b", "c"].iter().enumerate() {
        db.put(k.as_bytes(), &[i as u8]).unwrap();
    }
    let snap = db.snapshot();
    db.put(b"d", b"later").unwrap();
    db.delete(b"a").unwrap();

    let rev = snap.scan_reverse(None, None).unwrap();
    let keys: Vec<&[u8]> = rev.iter().map(|(k, _)| k.as_slice()).collect();
    assert_eq!(keys, vec![b"c" as &[u8], b"b", b"a"]);
    assert_eq!(snap.dump().unwrap().len(), 3);
    assert_eq!(
        snap.multi_get(&[b"a", b"d", b"c"]).unwrap(),
        vec![Some(vec![0u8]), None, Some(vec![2u8])]
    );
    assert!(snap.scan(Some(b"z"), Some(b"a")).is_err());
    assert!(snap.get(b"").is_err());
}

#[test]
fn snapshots_record_the_sequence_they_were_taken_at() {
    let dir = temp_dir("snap-seq");
    let mut db = Db::open(&dir, manual()).unwrap();
    let empty = db.snapshot();
    db.put(b"a", b"1").unwrap();
    let one = db.snapshot();
    db.put(b"b", b"2").unwrap();
    db.delete(b"a").unwrap();
    let three = db.snapshot();
    assert_eq!(
        (empty.sequence(), one.sequence(), three.sequence()),
        (0, 1, 3)
    );
    assert!(empty.dump().unwrap().is_empty());
    assert_eq!(one.dump().unwrap().len(), 1);
    assert_eq!(three.dump().unwrap(), vec![(b"b".to_vec(), b"2".to_vec())]);
}

#[test]
fn many_snapshots_stay_independent() {
    let dir = temp_dir("snap-many");
    let mut db = Db::open(
        &dir,
        Options::new().memtable_bytes(1024).l0_compaction_trigger(3),
    )
    .unwrap();
    let mut snaps = Vec::new();
    for round in 0..12u32 {
        for i in 0..30u32 {
            let key = format!("key{i:03}");
            db.put(key.as_bytes(), &round.to_be_bytes()).unwrap();
        }
        snaps.push((round, db.snapshot()));
    }
    db.compact_all().unwrap();
    for (round, snap) in &snaps {
        for i in 0..30u32 {
            let key = format!("key{i:03}");
            assert_eq!(
                snap.get(key.as_bytes()).unwrap(),
                Some(round.to_be_bytes().to_vec())
            );
        }
    }
}
