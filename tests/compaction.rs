mod common;

use common::temp_dir;
use stratum::{Db, Options};

fn opts() -> Options {
    Options::new()
        .memtable_bytes(1024)
        .block_size(128)
        .l0_compaction_trigger(0)
        .level_base_bytes(8 * 1024)
        .target_table_bytes(2048)
        .max_levels(4)
}

fn sst_files(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".sst"))
        .collect();
    names.sort();
    names
}

fn load(db: &mut Db, range: std::ops::Range<u32>, tag: &str) {
    for i in range {
        db.put(
            format!("key-{i:04}").as_bytes(),
            format!("{tag}-{i}").as_bytes(),
        )
        .unwrap();
    }
}

#[test]
fn compact_all_merges_everything_into_the_bottom_level() {
    let dir = temp_dir("compact-all");
    let mut db = Db::open(&dir, opts()).unwrap();
    load(&mut db, 0..600, "v1");
    let before = db.stats();
    assert!(before.num_tables > 4, "{before}");
    let report = db.compact_all().unwrap().unwrap();
    assert_eq!(report.output_level, 3);
    assert_eq!(report.entries_in, 600);
    assert_eq!(report.entries_out, 600);
    let after = db.stats();
    assert_eq!(after.tables_per_level[..3], [0, 0, 0]);
    assert_eq!(after.table_entries, 600);
    assert_eq!(db.get(b"key-0123").unwrap(), Some(b"v1-123".to_vec()));
    assert_eq!(
        sst_files(&dir).len(),
        after.num_tables,
        "obsolete files must be deleted"
    );
}

#[test]
fn compaction_drops_shadowed_versions() {
    let dir = temp_dir("compact-shadow");
    let mut db = Db::open(&dir, opts()).unwrap();
    for round in 0..4 {
        load(&mut db, 0..100, &format!("round{round}"));
        db.flush().unwrap();
    }
    let report = db.compact_all().unwrap().unwrap();
    assert_eq!(report.entries_in, 400);
    assert_eq!(report.entries_out, 100);
    assert_eq!(db.stats().compaction_entries_dropped, 300);
    assert_eq!(db.get(b"key-0042").unwrap(), Some(b"round3-42".to_vec()));
}

#[test]
fn tombstones_disappear_when_compacted_into_the_bottom_level() {
    let dir = temp_dir("compact-tombstones");
    let mut db = Db::open(&dir, opts()).unwrap();
    load(&mut db, 0..100, "v");
    db.flush().unwrap();
    for i in 0..50 {
        db.delete(format!("key-{i:04}").as_bytes()).unwrap();
    }
    let report = db.compact_all().unwrap().unwrap();
    assert!(report.dropped_tombstones);
    assert_eq!(report.entries_out, 50, "only the survivors are rewritten");
    assert_eq!(db.stats().table_entries, 50);
    assert_eq!(db.get(b"key-0010").unwrap(), None);
    assert_eq!(db.len().unwrap(), 50);
}

#[test]
fn tombstones_are_kept_when_deeper_levels_may_hold_older_data() {
    let dir = temp_dir("compact-keep-tombstones");
    let mut db = Db::open(&dir, opts()).unwrap();
    load(&mut db, 0..100, "old");
    db.compact_all().unwrap(); // the old data now lives at the bottom level (3)
    db.delete(b"key-0005").unwrap();
    db.flush().unwrap();
    db.close().unwrap();

    // Reopen with an eager trigger so the next flush compacts level 0 into level 1.
    let mut db = Db::open(&dir, opts().l0_compaction_trigger(1)).unwrap();
    db.put(b"key-0200", b"trigger").unwrap();
    db.flush().unwrap();
    let s = db.stats();
    assert!(s.compactions >= 1, "{s}");
    assert_eq!(
        db.get(b"key-0005").unwrap(),
        None,
        "the tombstone must still shadow the old value"
    );
    assert!(db.manifest().tables.iter().any(|t| t.level == 3));
}
#[test]
fn automatic_compaction_keeps_level_zero_bounded() {
    let dir = temp_dir("compact-auto");
    let mut db = Db::open(&dir, opts().l0_compaction_trigger(3)).unwrap();
    load(&mut db, 0..800, "v");
    let s = db.stats();
    assert!(s.compactions > 3, "{s}");
    assert!(
        s.tables_per_level[0] < 3,
        "level 0 has {} tables",
        s.tables_per_level[0]
    );
    assert_eq!(db.len().unwrap(), 800);
}

#[test]
fn oversized_levels_push_tables_down() {
    let dir = temp_dir("compact-deeper");
    let options = opts()
        .l0_compaction_trigger(2)
        .level_base_bytes(3000)
        .level_multiplier(4);
    let mut db = Db::open(&dir, options).unwrap();
    for round in 0..6 {
        load(&mut db, 0..400, &format!("r{round}"));
    }
    let s = db.stats();
    assert!(
        s.tables_per_level.len() >= 3,
        "expected data below level 1: {s}"
    );
    assert!(db.manifest().tables.iter().any(|t| t.level >= 2));
    for i in (0..400).step_by(37) {
        let want = format!("r5-{i}").into_bytes();
        assert_eq!(
            db.get(format!("key-{i:04}").as_bytes()).unwrap(),
            Some(want)
        );
    }
}

#[test]
fn compacted_state_survives_reopen() {
    let dir = temp_dir("compact-reopen");
    let before;
    {
        let mut db = Db::open(&dir, opts().l0_compaction_trigger(3)).unwrap();
        load(&mut db, 0..500, "a");
        for i in (0..500).step_by(5) {
            db.delete(format!("key-{i:04}").as_bytes()).unwrap();
        }
        db.compact_all().unwrap();
        before = db.dump().unwrap();
        db.close().unwrap();
    }
    let mut db = Db::open(&dir, opts()).unwrap();
    assert_eq!(db.dump().unwrap(), before);
    assert_eq!(before.len(), 400);
    let s = db.stats();
    assert_eq!(s.orphans_removed, 0);
    assert!(!s.migrated_manifest);
}

#[test]
fn level_one_and_deeper_tables_never_overlap() {
    let dir = temp_dir("compact-disjoint");
    let mut db = Db::open(&dir, opts().l0_compaction_trigger(2).level_base_bytes(4000)).unwrap();
    for round in 0..5 {
        for i in (0..600).rev() {
            if (i + round) % 3 != 0 {
                db.put(
                    format!("key-{i:04}").as_bytes(),
                    format!("r{round}").as_bytes(),
                )
                .unwrap();
            }
        }
    }
    db.manifest().validate().unwrap();
    for level in 1..4 {
        let tables = db.manifest().level_tables(level);
        for pair in tables.windows(2) {
            assert!(pair[0].largest < pair[1].smallest, "level {level} overlaps");
        }
    }
}

#[test]
fn a_running_scan_survives_the_compaction_that_deletes_its_files() {
    let dir = temp_dir("compact-live-scan");
    let mut db = Db::open(&dir, opts()).unwrap();
    load(&mut db, 0..400, "v");
    db.flush().unwrap();
    let scan = db.scan(None, None).unwrap();
    let files_before = sst_files(&dir);
    db.compact_all().unwrap();
    assert_ne!(
        sst_files(&dir),
        files_before,
        "the old files should be gone"
    );
    assert_eq!(scan.count(), 400);
}

#[test]
fn compact_on_an_empty_or_settled_database_is_a_no_op() {
    let dir = temp_dir("compact-noop");
    let mut db = Db::open(&dir, opts()).unwrap();
    assert_eq!(db.compact().unwrap(), 0);
    assert_eq!(db.compact_all().unwrap(), None);
    load(&mut db, 0..50, "v");
    assert!(db.compact_all().unwrap().is_some());
    assert_eq!(
        db.compact_all().unwrap(),
        None,
        "a single bottom-level table needs no rewrite"
    );
    assert_eq!(db.compact().unwrap(), 0);
}

#[test]
fn output_files_respect_the_target_size() {
    let dir = temp_dir("compact-split");
    let mut db = Db::open(&dir, opts().target_table_bytes(1500)).unwrap();
    load(&mut db, 0..800, "payload-payload");
    let report = db.compact_all().unwrap().unwrap();
    assert!(report.tables_out >= 5, "{report:?}");
    for t in &db.manifest().tables {
        assert!(
            t.file_size < 1500 + 700,
            "table {} is {} bytes",
            t.number,
            t.file_size
        );
    }
}
