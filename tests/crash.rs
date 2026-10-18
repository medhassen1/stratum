//! Crash injection: damage the files a crash could damage, at every offset,
//! and check the database either refuses to open, reports corruption, or
//! recovers a state that really existed.

mod common;
mod support;

use std::fs;
use std::path::Path;

use common::temp_dir;
use stratum::{Db, Options};
use support::{apply, copy_dir, dump_model, file_named, model_after, script, Op};

fn opts() -> Options {
    Options::new()
        .memtable_bytes(1 << 20)
        .l0_compaction_trigger(0)
}

/// A directory holding only a WAL (nothing flushed), plus the operations in it.
fn wal_only(count: usize, seed: u64) -> (std::path::PathBuf, Vec<Op>) {
    let dir = temp_dir("crash-wal");
    let ops = script(count, seed);
    let mut db = Db::open(&dir, opts()).unwrap();
    apply(&mut db, &ops);
    db.close().unwrap();
    (dir, ops)
}

fn open_copy(src: &Path, mutate: impl FnOnce(&Path)) -> (std::path::PathBuf, stratum::Result<Db>) {
    let dst = temp_dir("crash-copy");
    copy_dir(src, &dst);
    mutate(&dst);
    let db = Db::open(&dst, opts());
    (dst, db)
}

#[test]
fn wal_truncated_at_every_offset_recovers_a_prefix() {
    let (dir, ops) = wal_only(40, 7);
    let wal = fs::read(dir.join("wal.log")).unwrap();
    let mut seen = std::collections::BTreeSet::new();
    for len in 0..=wal.len() {
        let (dst, db) = open_copy(&dir, |d| {
            fs::write(d.join("wal.log"), &wal[..len]).unwrap();
        });
        let db = db.unwrap_or_else(|e| panic!("open failed at len {len}: {e}"));
        let recovered = db.stats().recovered_records;
        assert_eq!(
            dump_model(&db).unwrap(),
            model_after(&ops, recovered),
            "len {len}"
        );
        assert_eq!(
            db.stats().recovered_truncated,
            len > 0 && !seen_boundary(&wal, len),
            "len {len}"
        );
        seen.insert(recovered);
        drop(db);
        let _ = fs::remove_dir_all(dst);
    }
    assert_eq!(
        seen.len(),
        ops.len() + 1,
        "every prefix length is reachable"
    );
}

/// True when `len` falls exactly between two records of `wal`.
fn seen_boundary(wal: &[u8], len: usize) -> bool {
    let mut offset = 0;
    while offset < len {
        let body = u32::from_le_bytes(wal[offset + 4..offset + 8].try_into().unwrap()) as usize;
        offset += 9 + body;
    }
    offset == len
}

#[test]
fn wal_bit_flip_at_every_offset_never_yields_a_foreign_state() {
    let (dir, ops) = wal_only(30, 11);
    let wal = fs::read(dir.join("wal.log")).unwrap();
    let mut errors = 0;
    for at in 0..wal.len() {
        let (dst, db) = open_copy(&dir, |d| {
            let mut bytes = wal.clone();
            bytes[at] ^= 0x10;
            fs::write(d.join("wal.log"), bytes).unwrap();
        });
        match db {
            Err(e) => {
                assert!(e.is_corruption(), "offset {at}: {e}");
                errors += 1;
            }
            Ok(db) => {
                let recovered = db.stats().recovered_records;
                assert_eq!(
                    dump_model(&db).unwrap(),
                    model_after(&ops, recovered),
                    "offset {at} produced a state that never existed"
                );
            }
        }
        let _ = fs::remove_dir_all(dst);
    }
    assert!(errors > 0, "damage before the last record must be reported");
}

/// A database with several flushed tables and a non-empty WAL.
fn with_tables() -> (std::path::PathBuf, Vec<Op>) {
    let dir = temp_dir("crash-tables");
    let ops = script(120, 21);
    let mut db = Db::open(
        &dir,
        Options::new()
            .memtable_bytes(1 << 20)
            .block_size(128)
            .l0_compaction_trigger(0),
    )
    .unwrap();
    for chunk in ops.chunks(30).take(3) {
        apply(&mut db, chunk);
        db.flush().unwrap();
    }
    apply(&mut db, &ops[90..]);
    db.close().unwrap();
    (dir, ops)
}

#[test]
fn manifest_truncated_or_flipped_is_always_rejected() {
    let (dir, _) = with_tables();
    let manifest = fs::read(dir.join("MANIFEST")).unwrap();
    for len in 0..manifest.len() {
        let (dst, db) = open_copy(&dir, |d| {
            fs::write(d.join("MANIFEST"), &manifest[..len]).unwrap();
        });
        assert!(db.is_err(), "truncation to {len} bytes was accepted");
        let _ = fs::remove_dir_all(dst);
    }
    for at in 0..manifest.len() {
        let (dst, db) = open_copy(&dir, |d| {
            let mut bytes = manifest.clone();
            bytes[at] ^= 0x04;
            fs::write(d.join("MANIFEST"), bytes).unwrap();
        });
        assert!(db.is_err(), "flip at {at} was accepted");
        let _ = fs::remove_dir_all(dst);
    }
}

#[test]
fn sstable_bit_flip_at_every_offset_is_detected_or_harmless() {
    let (dir, ops) = with_tables();
    let expected = model_after(&ops, ops.len());
    let table = file_named(&dir, ".sst");
    let name = table.file_name().unwrap().to_owned();
    let bytes = fs::read(&table).unwrap();
    let mut detected = 0;
    for at in 0..bytes.len() {
        let (dst, db) = open_copy(&dir, |d| {
            let mut copy = bytes.clone();
            copy[at] ^= 0x20;
            fs::write(d.join(&name), copy).unwrap();
        });
        let outcome = db.and_then(|db| {
            let all = dump_model(&db)?;
            for k in expected.keys().chain(all.keys()) {
                db.get(k)?;
            }
            // Point reads must agree with the scan, or fail loudly.
            for k in 0..24 {
                let key = format!("key-{k:03}").into_bytes();
                let got = db.get(&key)?;
                assert_eq!(got.as_ref(), all.get(&key), "get disagrees with scan");
            }
            Ok(all)
        });
        match outcome {
            Err(_) => detected += 1,
            Ok(state) => assert_eq!(
                state,
                expected,
                "flip at offset {at} of {} silently changed the data",
                bytes.len()
            ),
        }
        let _ = fs::remove_dir_all(dst);
    }
    assert!(detected > bytes.len() / 2, "only {detected} flips detected");
}

#[test]
fn sstable_truncated_at_every_length_is_rejected() {
    let (dir, _) = with_tables();
    let table = file_named(&dir, ".sst");
    let name = table.file_name().unwrap().to_owned();
    let bytes = fs::read(&table).unwrap();
    for len in 0..bytes.len() {
        let (dst, db) = open_copy(&dir, |d| {
            fs::write(d.join(&name), &bytes[..len]).unwrap();
        });
        let accepted = db.is_ok_and(|db| db.dump().is_ok());
        assert!(
            !accepted,
            "truncation to {len} of {} bytes accepted",
            bytes.len()
        );
        let _ = fs::remove_dir_all(dst);
    }
}

#[test]
fn missing_table_listed_in_the_manifest_is_corruption() {
    let (dir, _) = with_tables();
    let table = file_named(&dir, ".sst");
    let name = table.file_name().unwrap().to_owned();
    let (dst, db) = open_copy(&dir, |d| fs::remove_file(d.join(&name)).unwrap());
    let err = db.expect_err("a missing table must fail the open");
    assert!(
        err.is_corruption() || matches!(err, stratum::Error::Io(_)),
        "{err}"
    );
    let _ = fs::remove_dir_all(dst);
}
