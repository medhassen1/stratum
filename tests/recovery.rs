//! Crash-shaped scenarios: leftover files, partial operations, damaged metadata.

mod common;

use std::fs;
use std::path::Path;

use common::temp_dir;
use stratum::{Db, Options};

fn opts() -> Options {
    Options::new()
        .memtable_bytes(1024)
        .block_size(128)
        .l0_compaction_trigger(0)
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
        db.put(
            format!("key-{i:04}").as_bytes(),
            format!("value-{i}").as_bytes(),
        )
        .unwrap();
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
    assert!(
        dir.join("MANIFEST").exists(),
        "migration must persist the manifest"
    );

    let db = Db::open(&dir, opts()).unwrap();
    assert!(
        !db.stats().migrated_manifest,
        "second open reads the saved manifest"
    );
}

#[test]
fn leftover_temporary_files_are_removed() {
    let dir = temp_dir("rec-tmp");
    let expected = populate(&dir);
    fs::write(dir.join("MANIFEST.tmp"), b"half a manifest").unwrap();
    fs::write(dir.join("000099.sst.tmp"), b"half a table").unwrap();

    let mut db = Db::open(&dir, opts()).unwrap();
    assert_eq!(db.stats().temp_files_removed, 2);
    assert_eq!(db.dump().unwrap(), expected);
    assert!(names(&dir, ".tmp").is_empty());
}

#[test]
fn orphan_tables_are_deleted_and_never_served() {
    let dir = temp_dir("rec-orphan");
    let expected = populate(&dir);
    let live = names(&dir, ".sst");
    // An unreferenced table, as left by a flush that died before updating the manifest.
    fs::copy(dir.join(&live[0]), dir.join("000500.sst")).unwrap();
    fs::copy(dir.join(&live[1]), dir.join("000501.sst")).unwrap();

    let mut db = Db::open(&dir, opts()).unwrap();
    assert_eq!(db.stats().orphans_removed, 2);
    assert_eq!(names(&dir, ".sst"), live);
    assert_eq!(db.dump().unwrap(), expected);
    db.put(b"fresh", b"x").unwrap();
    db.flush().unwrap();
    let newest = names(&dir, ".sst").pop().unwrap();
    assert!(
        newest.as_str() > "000501.sst",
        "file numbers must not be reused: {newest}"
    );
}

#[test]
fn a_manifest_that_lists_a_missing_table_is_corruption() {
    let dir = temp_dir("rec-missing");
    populate(&dir);
    let victim = names(&dir, ".sst").remove(0);
    fs::remove_file(dir.join(&victim)).unwrap();
    let err = Db::open(&dir, opts()).unwrap_err();
    assert!(err.is_corruption(), "{err}");
    assert!(err.to_string().contains("missing"), "{err}");
}

#[test]
fn a_damaged_manifest_is_reported_not_ignored() {
    let dir = temp_dir("rec-bad-manifest");
    populate(&dir);
    let mut bytes = fs::read(dir.join("MANIFEST")).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xFF;
    fs::write(dir.join("MANIFEST"), bytes).unwrap();
    let err = Db::open(&dir, opts()).unwrap_err();
    assert!(err.is_corruption(), "{err}");
    assert!(
        names(&dir, ".sst").len() > 1,
        "a bad manifest must not delete tables"
    );
}

#[test]
fn a_crash_between_manifest_update_and_wal_reset_replays_harmlessly() {
    let dir = temp_dir("rec-wal-replay");
    let mut db = Db::open(&dir, opts()).unwrap();
    for i in 0..10u32 {
        db.put(format!("k{i}").as_bytes(), b"older").unwrap();
    }
    db.flush().unwrap();
    // The writes of the flush that "crashes": an update, a delete and an insert.
    db.put(b"k5", b"newer").unwrap();
    db.delete(b"k3").unwrap();
    db.put(b"k99", b"added").unwrap();
    db.sync().unwrap();
    let wal_before_flush = fs::read(db.wal_path()).unwrap();
    db.flush().unwrap();
    let expected = db.dump().unwrap();
    db.close().unwrap();

    // The table and manifest are durable, but the WAL still holds the same records.
    fs::write(dir.join("wal.log"), wal_before_flush).unwrap();
    let mut db = Db::open(&dir, opts()).unwrap();
    assert_eq!(db.stats().recovered_records, 3);
    assert_eq!(db.dump().unwrap(), expected);
    assert_eq!(db.get(b"k5").unwrap(), Some(b"newer".to_vec()));
    assert_eq!(db.get(b"k3").unwrap(), None);
}

#[test]
fn old_inputs_left_behind_by_a_finished_compaction_are_cleaned_up() {
    let dir = temp_dir("rec-compaction-leftovers");
    let mut db = Db::open(&dir, opts()).unwrap();
    for i in 0..300u32 {
        db.put(format!("key-{i:04}").as_bytes(), b"payload-payload")
            .unwrap();
    }
    db.flush().unwrap();
    let backup = temp_dir("rec-compaction-backup");
    for name in names(&dir, ".sst") {
        fs::copy(dir.join(&name), backup.join(&name)).unwrap();
    }
    let inputs = names(&backup, ".sst");
    db.compact_all().unwrap();
    let expected = db.dump().unwrap();
    db.close().unwrap();

    // A crash after the manifest swap but before the old files were unlinked.
    for name in &inputs {
        let target = dir.join(name);
        if !target.exists() {
            fs::copy(backup.join(name), target).unwrap();
        }
    }
    let mut db = Db::open(&dir, opts()).unwrap();
    assert_eq!(db.stats().orphans_removed, inputs.len());
    assert_eq!(db.dump().unwrap(), expected);
    assert_eq!(names(&dir, ".sst").len(), db.stats().num_tables);
}

#[test]
fn outputs_of_an_unfinished_compaction_are_discarded() {
    let dir = temp_dir("rec-compaction-outputs");
    let expected = populate(&dir);
    let live = names(&dir, ".sst");
    // The compaction wrote new files but died before committing the manifest.
    for n in 700..704 {
        fs::copy(dir.join(&live[0]), dir.join(format!("{n:06}.sst"))).unwrap();
    }
    let mut db = Db::open(&dir, opts()).unwrap();
    assert_eq!(db.stats().orphans_removed, 4);
    assert_eq!(db.dump().unwrap(), expected);
}

#[test]
fn repeated_open_close_cycles_do_not_accumulate_files_or_generations() {
    let dir = temp_dir("rec-cycles");
    populate(&dir);
    let files = names(&dir, ".sst");
    let mut generation = None;
    for _ in 0..5 {
        let db = Db::open(&dir, opts()).unwrap();
        let g = db.stats().manifest_generation;
        assert_eq!(
            *generation.get_or_insert(g),
            g,
            "opening must not rewrite the manifest"
        );
        db.close().unwrap();
        assert_eq!(names(&dir, ".sst"), files);
    }
}
