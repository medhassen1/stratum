//! Randomised operations checked against a BTreeMap model.

mod common;

use std::collections::BTreeMap;

use common::temp_dir;
use stratum::{Db, Options, WriteBatch};

/// Tiny deterministic xorshift generator so failures are reproducible.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn key(rng: &mut Rng, space: u64) -> Vec<u8> {
    format!("k{:04}", rng.below(space)).into_bytes()
}

fn value(rng: &mut Rng) -> Vec<u8> {
    let len = rng.below(64) as usize;
    (0..len).map(|_| rng.below(256) as u8).collect()
}

fn check_all(db: &mut Db, model: &BTreeMap<Vec<u8>, Vec<u8>>, space: u64) {
    for i in 0..space {
        let k = format!("k{i:04}").into_bytes();
        assert_eq!(
            db.get(&k).unwrap(),
            model.get(&k).cloned(),
            "key {}",
            String::from_utf8_lossy(&k)
        );
    }
    let dump = db.dump().unwrap();
    let expected: Vec<(Vec<u8>, Vec<u8>)> =
        model.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    assert_eq!(dump, expected);
}

#[test]
fn random_ops_match_model_with_frequent_flushes() {
    let dir = temp_dir("model");
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let space = 200;
    let mut db = Db::open(
        &dir,
        Options::new()
            .memtable_bytes(2048)
            .block_size(128)
            .l0_compaction_trigger(0),
    )
    .unwrap();

    for step in 0..3000 {
        match rng.below(10) {
            0..=5 => {
                let k = key(&mut rng, space);
                let v = value(&mut rng);
                db.put(&k, &v).unwrap();
                model.insert(k, v);
            }
            6..=7 => {
                let k = key(&mut rng, space);
                db.delete(&k).unwrap();
                model.remove(&k);
            }
            8 => {
                let mut batch = WriteBatch::new();
                for _ in 0..rng.below(8) {
                    let k = key(&mut rng, space);
                    if rng.below(3) == 0 {
                        batch.delete(&k);
                        model.remove(&k);
                    } else {
                        let v = value(&mut rng);
                        batch.put(&k, &v);
                        model.insert(k, v);
                    }
                }
                db.write(&batch).unwrap();
            }
            _ => {
                let k = key(&mut rng, space);
                assert_eq!(db.get(&k).unwrap(), model.get(&k).cloned(), "step {step}");
            }
        }
    }
    assert!(db.stats().num_tables > 5, "expected several flushes");
    check_all(&mut db, &model, space);
}

#[test]
fn model_holds_across_reopens() {
    let dir = temp_dir("model-reopen");
    let mut rng = Rng(42);
    let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let space = 100;
    for round in 0..5 {
        let mut db = Db::open(&dir, Options::new().memtable_bytes(4096)).unwrap();
        check_all(&mut db, &model, space);
        for _ in 0..300 {
            let k = key(&mut rng, space);
            if rng.below(4) == 0 {
                db.delete(&k).unwrap();
                model.remove(&k);
            } else {
                let v = value(&mut rng);
                db.put(&k, &v).unwrap();
                model.insert(k, v);
            }
        }
        if round % 2 == 0 {
            db.flush().unwrap();
        }
        db.close().unwrap();
    }
    let mut db = Db::open(&dir, Options::default()).unwrap();
    check_all(&mut db, &model, space);
}

/// Compare a bounded scan against the model's range view.
fn check_scan(db: &mut Db, model: &BTreeMap<Vec<u8>, Vec<u8>>, rng: &mut Rng, space: u64) {
    let a = key(rng, space + 5);
    let b = key(rng, space + 5);
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let got: Vec<(Vec<u8>, Vec<u8>)> = db
        .scan(Some(&lo), Some(&hi))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    let expected: Vec<(Vec<u8>, Vec<u8>)> = model
        .range(lo.clone()..hi.clone())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(
        got,
        expected,
        "scan [{:?}, {:?})",
        String::from_utf8_lossy(&lo),
        String::from_utf8_lossy(&hi)
    );
}

fn compacting() -> Options {
    Options::new()
        .memtable_bytes(1024)
        .block_size(128)
        .l0_compaction_trigger(3)
        .level_base_bytes(4096)
        .level_multiplier(4)
        .target_table_bytes(1500)
        .max_levels(4)
        .block_cache_bytes(8 * 1024)
}

#[test]
fn random_ops_with_compaction_scans_and_reopens_match_model() {
    let dir = temp_dir("model-compact");
    let mut rng = Rng(0xDEAD_BEEF_CAFE_F00D);
    let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let space = 150;
    let mut db = Db::open(&dir, compacting()).unwrap();
    // Counters reset when the handle is reopened, so accumulate them here.
    let mut compactions_seen = 0u64;

    for step in 0..4000 {
        match rng.below(100) {
            0..=44 => {
                let k = key(&mut rng, space);
                let v = value(&mut rng);
                db.put(&k, &v).unwrap();
                model.insert(k, v);
            }
            45..=62 => {
                let k = key(&mut rng, space);
                db.delete(&k).unwrap();
                model.remove(&k);
            }
            63..=66 => {
                let mut batch = WriteBatch::new();
                for _ in 0..rng.below(6) {
                    let k = key(&mut rng, space);
                    if rng.below(3) == 0 {
                        batch.delete(&k);
                        model.remove(&k);
                    } else {
                        let v = value(&mut rng);
                        batch.put(&k, &v);
                        model.insert(k, v);
                    }
                }
                db.write(&batch).unwrap();
            }
            67..=84 => {
                let k = key(&mut rng, space);
                assert_eq!(db.get(&k).unwrap(), model.get(&k).cloned(), "step {step}");
            }
            85..=92 => check_scan(&mut db, &model, &mut rng, space),
            93..=94 => {
                db.compact().unwrap();
            }
            95 => {
                db.compact_all().unwrap();
                assert!(db.stats().tables_per_level.iter().take(3).all(|&n| n == 0));
            }
            96..=97 => {
                compactions_seen += db.stats().compactions;
                db.close().unwrap();
                db = Db::open(&dir, compacting()).unwrap();
            }
            _ => db.flush().unwrap(),
        }
        if step % 500 == 499 {
            check_all(&mut db, &model, space);
        }
    }
    let stats = db.stats();
    assert!(
        stats.compactions + compactions_seen > 3,
        "compaction never ran: {stats}"
    );
    check_all(&mut db, &model, space);
    db.close().unwrap();
    let mut db = Db::open(&dir, compacting()).unwrap();
    check_all(&mut db, &model, space);
}

#[test]
fn compact_all_preserves_the_model_and_empties_upper_levels() {
    let dir = temp_dir("model-compact-all");
    let mut rng = Rng(7);
    let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let mut db = Db::open(&dir, compacting().l0_compaction_trigger(0)).unwrap();
    for _ in 0..1500 {
        let k = key(&mut rng, 120);
        if rng.below(3) == 0 {
            db.delete(&k).unwrap();
            model.remove(&k);
        } else {
            let v = value(&mut rng);
            db.put(&k, &v).unwrap();
            model.insert(k, v);
        }
    }
    let before = db.stats().num_tables;
    assert!(before > 5);
    let report = db.compact_all().unwrap().expect("tables existed");
    assert_eq!(report.output_level, 3);
    assert!(report.dropped_tombstones);
    let s = db.stats();
    assert!(s.num_tables < before);
    assert_eq!(s.tables_per_level, vec![0, 0, 0, s.num_tables]);
    assert_eq!(
        s.table_entries as usize,
        model.len(),
        "no tombstones or shadowed entries remain"
    );
    check_all(&mut db, &model, 120);
}
