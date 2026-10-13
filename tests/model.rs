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
