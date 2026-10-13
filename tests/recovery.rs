//! Crash-shaped scenarios: leftover files, partial operations, damaged metadata.

mod common;

use std::fs;
use std::path::Path;

use common::temp_dir;
use stratum::{Db, Options};

fn opts() -> Options {
    Options::new().memtable_bytes(1024).block_size(128).l0_compaction_trigger(0)
}

fn names(dir: &Path, suffix: &str) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(suffix))
        .collect();
    v.sort();
    v
}

fn populate(dir: &Path) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut db = Db::open(dir, opts()).unwrap();
    for i in 0..200u32 {
        db.put(format!("key-{i:04}").as_bytes(), format!("value-{i}").as_bytes()).unwrap();
    }
    db.delete(b"key-0007").unwrap();
    let dump = db.dump().unwrap();
    db.close().unwrap();
    dump
}

#[test]
fn a_database_without_a_manifest_is_migrated() {
    let dir = temp_dir("rec-migrate");
    let expected = populate(&dir);
    fs::remove_file(dir.join("MANIFEST")).unwrap();

    let mut db = Db::open(&dir, opts()).unwrap();
    let s = db.stats();
    assert!(s.migrated_manifest);
    assert_eq!(s.tables_per_level, vec![s.num_tables]);
    assert_eq!(db.dump().unwrap(), expected);
    db.close().unwrap();
    assert!(dir.join("MANIFEST").exists(), "migration must persist the manifest");

    let db = Db::open(&dir, opts()).unwrap();
    assert!(!db.stats().migrated_manifest, "second open reads the saved manifest");
}
