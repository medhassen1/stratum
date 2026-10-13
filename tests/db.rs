mod common;

use common::temp_dir;
use stratum::{Db, Options, SyncMode};

fn small() -> Options {
    Options::new().memtable_bytes(1024).block_size(256)
}

#[test]
fn put_get_delete_in_memory() {
    let dir = temp_dir("basic");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    assert_eq!(db.get(b"missing").unwrap(), None);
    db.put(b"name", b"stratum").unwrap();
    assert_eq!(db.get(b"name").unwrap(), Some(b"stratum".to_vec()));
    db.put(b"name", b"updated").unwrap();
    assert_eq!(db.get(b"name").unwrap(), Some(b"updated".to_vec()));
    db.delete(b"name").unwrap();
    assert_eq!(db.get(b"name").unwrap(), None);
    assert!(!db.contains(b"name").unwrap());
    db.delete(b"never-existed").unwrap();
    let s = db.stats();
    assert_eq!(
        (s.puts, s.deletes, s.gets),
        (2, 2, 5),
        "contains() counts as a get"
    );
}

#[test]
fn rejects_empty_keys() {
    let dir = temp_dir("emptykey");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    assert!(db.put(b"", b"v").is_err());
    assert!(db.get(b"").is_err());
    assert!(db.delete(b"").is_err());
    db.put(b"k", b"").unwrap();
    assert_eq!(db.get(b"k").unwrap(), Some(Vec::new()));
}

#[test]
fn survives_reopen_via_wal() {
    let dir = temp_dir("reopen");
    {
        let mut db = Db::open(&dir, Options::default()).unwrap();
        db.put(b"a", b"1").unwrap();
        db.put(b"b", b"2").unwrap();
        db.delete(b"a").unwrap();
        db.close().unwrap();
    }
    let db = Db::open(&dir, Options::default()).unwrap();
    let s = db.stats();
    assert_eq!(s.recovered_records, 3);
    assert_eq!(s.num_tables, 0);
    assert_eq!(db.get(b"a").unwrap(), None);
    assert_eq!(db.get(b"b").unwrap(), Some(b"2".to_vec()));
}

#[test]
fn flush_creates_sstable_and_resets_wal() {
    let dir = temp_dir("flush");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    for i in 0..100u32 {
        db.put(format!("k{i:03}").as_bytes(), &i.to_le_bytes())
            .unwrap();
    }
    assert!(db.stats().wal_bytes > 0);
    db.flush().unwrap();
    let s = db.stats();
    assert_eq!(s.num_tables, 1);
    assert_eq!(s.table_entries, 100);
    assert_eq!(s.memtable_entries, 0);
    assert_eq!(s.wal_bytes, 0);
    assert_eq!(s.flushes, 1);
    assert!(dir.join("000001.sst").exists());
    for i in 0..100u32 {
        assert_eq!(
            db.get(format!("k{i:03}").as_bytes()).unwrap(),
            Some(i.to_le_bytes().to_vec())
        );
    }
    // Flushing an empty memtable is a no-op.
    db.flush().unwrap();
    assert_eq!(db.stats().num_tables, 1);
}

#[test]
fn automatic_flushes_and_multi_table_reads() {
    let dir = temp_dir("auto");
    let mut db = Db::open(&dir, small()).unwrap();
    let value = vec![b'x'; 100];
    for i in 0..500u32 {
        db.put(format!("key-{i:05}").as_bytes(), &value).unwrap();
    }
    let s = db.stats();
    assert!(
        s.num_tables >= 10,
        "expected many flushes, got {}",
        s.num_tables
    );
    for i in 0..500u32 {
        assert_eq!(
            db.get(format!("key-{i:05}").as_bytes()).unwrap().as_deref(),
            Some(value.as_slice())
        );
    }
    assert_eq!(db.get(b"key-00500").unwrap(), None);
}

#[test]
fn newer_tables_shadow_older_ones() {
    let dir = temp_dir("shadow");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    db.put(b"k", b"old").unwrap();
    db.flush().unwrap();
    db.put(b"k", b"new").unwrap();
    db.flush().unwrap();
    assert_eq!(db.stats().num_tables, 2);
    assert_eq!(db.get(b"k").unwrap(), Some(b"new".to_vec()));
    db.delete(b"k").unwrap();
    db.flush().unwrap();
    assert_eq!(
        db.get(b"k").unwrap(),
        None,
        "tombstone in newest table must win"
    );
    db.put(b"k", b"back").unwrap();
    assert_eq!(db.get(b"k").unwrap(), Some(b"back".to_vec()));
}

#[test]
fn reopen_loads_tables_and_wal_together() {
    let dir = temp_dir("reopen-tables");
    {
        let mut db = Db::open(&dir, Options::default()).unwrap();
        db.put(b"flushed", b"1").unwrap();
        db.put(b"deleted-later", b"x").unwrap();
        db.flush().unwrap();
        db.put(b"unflushed", b"2").unwrap();
        db.delete(b"deleted-later").unwrap();
        db.close().unwrap();
    }
    let mut db = Db::open(&dir, Options::default()).unwrap();
    let s = db.stats();
    assert_eq!(s.num_tables, 1);
    assert_eq!(s.recovered_records, 2);
    assert_eq!(db.get(b"flushed").unwrap(), Some(b"1".to_vec()));
    assert_eq!(db.get(b"unflushed").unwrap(), Some(b"2".to_vec()));
    assert_eq!(db.get(b"deleted-later").unwrap(), None);
    db.flush().unwrap();
    assert!(
        dir.join("000002.sst").exists(),
        "file numbers continue after reopen"
    );
}

#[test]
fn recovers_from_torn_wal_tail() {
    let dir = temp_dir("torn");
    {
        let mut db = Db::open(&dir, Options::default().sync(SyncMode::Always)).unwrap();
        db.put(b"complete", b"yes").unwrap();
        db.put(b"partial", b"this record will be cut").unwrap();
        db.close().unwrap();
    }
    let wal = dir.join("wal.log");
    let mut bytes = std::fs::read(&wal).unwrap();
    bytes.truncate(bytes.len() - 4);
    std::fs::write(&wal, &bytes).unwrap();

    let mut db = Db::open(&dir, Options::default()).unwrap();
    let s = db.stats();
    assert!(s.recovered_truncated);
    assert_eq!(s.recovered_records, 1);
    assert_eq!(db.get(b"complete").unwrap(), Some(b"yes".to_vec()));
    assert_eq!(db.get(b"partial").unwrap(), None);

    // Appending after truncation must produce a log that replays cleanly.
    db.put(b"after", b"ok").unwrap();
    db.close().unwrap();
    let db = Db::open(&dir, Options::default()).unwrap();
    assert!(!db.stats().recovered_truncated);
    assert_eq!(db.stats().recovered_records, 2);
    assert_eq!(db.get(b"after").unwrap(), Some(b"ok".to_vec()));
}

#[test]
fn dump_merges_tables_and_memtable() {
    let dir = temp_dir("dump");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    db.put(b"b", b"2").unwrap();
    db.put(b"a", b"1").unwrap();
    db.put(b"gone", b"x").unwrap();
    db.flush().unwrap();
    db.put(b"c", b"3").unwrap();
    db.put(b"a", b"one").unwrap();
    db.delete(b"gone").unwrap();
    let dump = db.dump().unwrap();
    let as_strings: Vec<(String, String)> = dump
        .into_iter()
        .map(|(k, v)| (String::from_utf8(k).unwrap(), String::from_utf8(v).unwrap()))
        .collect();
    assert_eq!(
        as_strings,
        vec![
            ("a".into(), "one".into()),
            ("b".into(), "2".into()),
            ("c".into(), "3".into())
        ]
    );
}

#[test]
fn open_respects_create_if_missing() {
    let dir = temp_dir("missing").join("nested");
    assert!(Db::open(&dir, Options::new().create_if_missing(false)).is_err());
    assert!(Db::open(&dir, Options::new().create_if_missing(true)).is_ok());
    let file = temp_dir("notdir").join("file");
    std::fs::write(&file, b"").unwrap();
    assert!(Db::open(&file, Options::default()).is_err());
}

#[test]
fn large_values_and_binary_keys() {
    let dir = temp_dir("binary");
    let mut db = Db::open(&dir, small()).unwrap();
    let big = vec![0xABu8; 64 * 1024];
    db.put(&[0u8, 0xFF, 1], &big).unwrap();
    db.put(&[0u8], b"zero").unwrap();
    db.flush().unwrap();
    assert_eq!(db.get(&[0u8, 0xFF, 1]).unwrap(), Some(big));
    assert_eq!(db.get(&[0u8]).unwrap(), Some(b"zero".to_vec()));
    assert_eq!(db.get(&[0u8, 0xFF]).unwrap(), None);
}

#[test]
fn write_batch_applies_all_operations() {
    let dir = temp_dir("batch");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    db.put(b"to-delete", b"x").unwrap();
    let mut batch = stratum::WriteBatch::new();
    batch.put(b"a", b"1").put(b"b", b"2").delete(b"to-delete");
    db.write(&batch).unwrap();
    assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
    assert_eq!(db.get(b"b").unwrap(), Some(b"2".to_vec()));
    assert_eq!(db.get(b"to-delete").unwrap(), None);
    let s = db.stats();
    assert_eq!((s.puts, s.deletes), (3, 1));
    db.write(&stratum::WriteBatch::new()).unwrap();
}

#[test]
fn write_batch_rejects_bad_keys_before_writing_anything() {
    let dir = temp_dir("batch-bad");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    let mut batch = stratum::WriteBatch::new();
    batch.put(b"ok", b"1").put(b"", b"bad");
    assert!(db.write(&batch).is_err());
    assert_eq!(db.get(b"ok").unwrap(), None);
    assert_eq!(db.stats().wal_bytes, 0);
}

#[test]
fn write_batch_survives_reopen() {
    let dir = temp_dir("batch-reopen");
    {
        let mut db = Db::open(&dir, Options::default()).unwrap();
        let mut batch = stratum::WriteBatch::new();
        for i in 0..20u8 {
            batch.put(&[i], &[i, i]);
        }
        db.write(&batch).unwrap();
        db.close().unwrap();
    }
    let db = Db::open(&dir, Options::default()).unwrap();
    assert_eq!(db.stats().recovered_records, 20);
    assert_eq!(db.get(&[7]).unwrap(), Some(vec![7, 7]));
}

#[test]
fn second_open_of_same_directory_is_busy() {
    let dir = temp_dir("lock");
    let db = Db::open(&dir, Options::default()).unwrap();
    match Db::open(&dir, Options::default()) {
        Err(stratum::Error::Busy(_)) => {}
        other => panic!("expected Busy, got {:?}", other.map(|_| ())),
    }
    drop(db);
    assert!(Db::open(&dir, Options::default()).is_ok());
}

#[test]
fn tables_report_each_sstable() {
    let dir = temp_dir("tables");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    assert!(db.tables().is_empty());
    assert!(db.is_empty().unwrap());
    db.put(b"a", b"1").unwrap();
    db.put(b"b", b"2").unwrap();
    db.flush().unwrap();
    db.put(b"c", b"3").unwrap();
    db.flush().unwrap();
    let tables = db.tables();
    assert_eq!(tables.len(), 2);
    assert_eq!(tables[0].num_entries, 2);
    assert_eq!(tables[0].last_key.as_deref(), Some(b"b" as &[u8]));
    assert_eq!(tables[1].num_entries, 1);
    assert!(tables[1].path.ends_with("000002.sst"));
    assert_eq!(db.len().unwrap(), 3);
}

#[test]
fn accessors_describe_the_handle() {
    let dir = temp_dir("accessors");
    let db = Db::open(&dir, Options::new().memtable_bytes(8192)).unwrap();
    assert_eq!(db.path(), dir.as_path());
    assert_eq!(db.options().memtable_bytes, 8192);
    assert_eq!(db.wal_path(), dir.join("wal.log"));
    assert!(db.wal_path().exists());
}

#[test]
fn rejects_oversized_keys() {
    let dir = temp_dir("bigkey");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    let max = vec![b'k'; 65_535];
    db.put(&max, b"ok").unwrap();
    assert_eq!(db.get(&max).unwrap(), Some(b"ok".to_vec()));
    let too_big = vec![b'k'; 65_536];
    assert!(db.put(&too_big, b"no").is_err());
    assert!(db.get(&too_big).is_err());
}

#[test]
fn counters_reset_on_reopen_but_sizes_persist() {
    let dir = temp_dir("counters");
    {
        let mut db = Db::open(&dir, Options::default()).unwrap();
        db.put(b"a", b"1").unwrap();
        db.flush().unwrap();
        db.put(b"b", b"2").unwrap();
        db.close().unwrap();
    }
    let db = Db::open(&dir, Options::default()).unwrap();
    let s = db.stats();
    assert_eq!((s.puts, s.flushes), (0, 0));
    assert_eq!(s.num_tables, 1);
    assert_eq!(s.memtable_entries, 1);
    assert!(s.wal_bytes > 0);
    let text = s.to_string();
    assert!(text.contains("sstables:           1"), "{text}");
}

#[test]
fn sequence_counts_every_mutation() {
    let dir = temp_dir("sequence");
    let mut db = Db::open(&dir, Options::default()).unwrap();
    assert_eq!(db.sequence(), 0);
    db.put(b"a", b"1").unwrap();
    db.delete(b"a").unwrap();
    assert_eq!(db.sequence(), 2);
    let mut batch = stratum::WriteBatch::new();
    batch.put(b"b", b"2").put(b"c", b"3").delete(b"b");
    db.write(&batch).unwrap();
    assert_eq!(db.sequence(), 5);
    db.get(b"a").unwrap();
    db.flush().unwrap();
    assert_eq!(
        db.sequence(),
        5,
        "reads and flushes do not advance the clock"
    );
    assert_eq!(db.stats().sequence, 5);
}

#[test]
fn sequence_restarts_at_zero_after_reopen() {
    let dir = temp_dir("sequence-reopen");
    {
        let mut db = Db::open(&dir, Options::default()).unwrap();
        db.put(b"a", b"1").unwrap();
        db.close().unwrap();
    }
    let db = Db::open(&dir, Options::default()).unwrap();
    assert_eq!(db.sequence(), 0);
}
