mod common;
mod support;

use std::fs;

use common::temp_dir;
use stratum::{restore, verify_dir, Db, Error, Options, SharedDb};
use support::{apply, dump_model, model_after, script};

fn opts() -> Options {
    Options::new()
        .memtable_bytes(1 << 20)
        .block_size(128)
        .l0_compaction_trigger(0)
}

/// A source database with two tables and unflushed writes in its log.
fn source() -> (std::path::PathBuf, Vec<support::Op>) {
    let dir = temp_dir("backup-src");
    let ops = script(150, 5);
    let mut db = Db::open(&dir, opts()).unwrap();
    apply(&mut db, &ops[..50]);
    db.flush().unwrap();
    apply(&mut db, &ops[50..100]);
    db.flush().unwrap();
    apply(&mut db, &ops[100..]);
    db.close().unwrap();
    (dir, ops)
}

#[test]
fn backup_opens_with_the_same_contents() {
    let (dir, ops) = source();
    let mut db = Db::open(&dir, opts()).unwrap();
    let dest = temp_dir("backup-dest").join("b1");
    let report = db.backup(&dest).unwrap();
    assert_eq!(report.tables, 2);
    assert_eq!(report.linked + report.copied, 2);
    assert!(report.wal_bytes > 0);
    assert!(dest.join("BACKUP_INFO").exists());
    assert!(!dest.join("LOCK").exists());
    drop(db);

    let copy = Db::open(&dest, opts()).unwrap();
    assert_eq!(dump_model(&copy).unwrap(), model_after(&ops, ops.len()));
}

#[test]
fn backup_is_a_point_in_time_even_if_the_source_keeps_changing() {
    let (dir, ops) = source();
    let mut db = Db::open(&dir, opts()).unwrap();
    let dest = temp_dir("backup-pit").join("b");
    db.backup(&dest).unwrap();
    db.put(b"after-backup", b"x").unwrap();
    db.compact_all().unwrap();
    db.delete(b"key-001").unwrap();
    db.flush().unwrap();

    let copy = Db::open(&dest, opts()).unwrap();
    assert_eq!(dump_model(&copy).unwrap(), model_after(&ops, ops.len()));
    assert_eq!(copy.get(b"after-backup").unwrap(), None);
}

#[test]
fn linked_tables_survive_compaction_in_the_source() {
    let (dir, ops) = source();
    let mut db = Db::open(&dir, opts()).unwrap();
    let dest = temp_dir("backup-link").join("b");
    db.backup(&dest).unwrap();
    db.compact_all().unwrap();
    db.close().unwrap();
    assert!(verify_dir(&dest).unwrap().is_ok());
    let copy = Db::open(&dest, opts()).unwrap();
    assert_eq!(dump_model(&copy).unwrap(), model_after(&ops, ops.len()));
}

#[test]
fn backup_refuses_a_non_empty_destination_and_leaves_no_partial_files() {
    let (dir, _) = source();
    let mut db = Db::open(&dir, opts()).unwrap();
    let dest = temp_dir("backup-busy");
    fs::write(dest.join("precious"), b"keep me").unwrap();
    let err = db.backup(&dest).unwrap_err();
    assert!(matches!(err, Error::InvalidArgument(_)), "{err}");
    assert_eq!(fs::read(dest.join("precious")).unwrap(), b"keep me");
    // Only look at leftovers of *this* backup: the parent is the shared temp
    // directory, which other tests and other processes also write to.
    let prefix = format!("{}.partial-", dest.file_name().unwrap().to_string_lossy());
    let siblings: Vec<_> = fs::read_dir(dest.parent().unwrap())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .collect();
    assert!(siblings.is_empty(), "left behind: {siblings:?}");
}

#[test]
fn backup_into_an_empty_existing_directory_works() {
    let (dir, _) = source();
    let mut db = Db::open(&dir, opts()).unwrap();
    let dest = temp_dir("backup-empty");
    db.backup(&dest).unwrap();
    assert!(dest.join("MANIFEST").exists());
}

#[test]
fn restore_produces_an_independent_verified_copy() {
    let (dir, ops) = source();
    let mut db = Db::open(&dir, opts()).unwrap();
    let backup = temp_dir("restore-b").join("b");
    db.backup(&backup).unwrap();
    drop(db);

    let target = temp_dir("restore-t").join("restored");
    let report = restore(&backup, &target).unwrap();
    assert_eq!(report.tables, 2);
    assert!(report.bytes > 0);
    assert!(!target.join("BACKUP_INFO").exists());

    let mut db = Db::open(&target, opts()).unwrap();
    assert_eq!(dump_model(&db).unwrap(), model_after(&ops, ops.len()));
    db.put(b"only-in-restore", b"1").unwrap();
    db.compact_all().unwrap();
    db.close().unwrap();
    // The backup itself is untouched.
    let original = Db::open(&backup, opts()).unwrap();
    assert_eq!(original.get(b"only-in-restore").unwrap(), None);
}

#[test]
fn restore_rejects_a_damaged_backup_before_writing_anything() {
    let (dir, _) = source();
    let mut db = Db::open(&dir, opts()).unwrap();
    let backup = temp_dir("restore-bad").join("b");
    db.backup(&backup).unwrap();
    drop(db);
    let table = fs::read_dir(&backup)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "sst"))
        .unwrap();
    // Break the copy, not the hard-linked original: rewrite via a fresh file.
    let mut bytes = fs::read(&table).unwrap();
    bytes[10] ^= 0xFF;
    fs::remove_file(&table).unwrap();
    fs::write(&table, bytes).unwrap();

    let target = temp_dir("restore-bad-t").join("t");
    let err = restore(&backup, &target).unwrap_err();
    assert!(err.is_corruption(), "{err}");
    assert!(!target.exists());
}

#[test]
fn restore_refuses_to_overwrite() {
    let (dir, _) = source();
    let mut db = Db::open(&dir, opts()).unwrap();
    let backup = temp_dir("restore-ow").join("b");
    db.backup(&backup).unwrap();
    drop(db);
    let target = temp_dir("restore-ow-t");
    fs::write(target.join("x"), b"1").unwrap();
    assert!(restore(&backup, &target).is_err());
    assert!(restore(&target.join("absent"), &temp_dir("elsewhere")).is_err());
}

#[test]
fn shared_backup_runs_while_other_threads_read() {
    let (dir, ops) = source();
    let db = SharedDb::open(&dir, opts()).unwrap();
    let reader = {
        let db = db.clone();
        std::thread::spawn(move || {
            for _ in 0..200 {
                db.get(b"key-001").unwrap();
            }
        })
    };
    let dest = temp_dir("backup-shared").join("b");
    db.backup(&dest).unwrap();
    reader.join().unwrap();
    db.shutdown().unwrap();
    let copy = Db::open(&dest, opts()).unwrap();
    assert_eq!(dump_model(&copy).unwrap(), model_after(&ops, ops.len()));
}
