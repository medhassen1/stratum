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
