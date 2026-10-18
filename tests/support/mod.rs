//! Shared helpers for the crash and fuzz tests: directory copies, a tiny
//! operation model, and a seeded random generator.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use stratum::Db;

/// Copy a database directory, leaving the lock file behind.
pub fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() == "LOCK" {
            continue;
        }
        fs::copy(entry.path(), dst.join(entry.file_name())).unwrap();
    }
}

/// One logical write.
#[derive(Clone, Debug)]
pub enum Op {
    Put(Vec<u8>, Vec<u8>),
    Del(Vec<u8>),
}

pub type Model = BTreeMap<Vec<u8>, Vec<u8>>;

/// Apply the first `n` operations to an empty model.
pub fn model_after(ops: &[Op], n: usize) -> Model {
    let mut m = Model::new();
    for op in &ops[..n] {
        match op {
            Op::Put(k, v) => {
                m.insert(k.clone(), v.clone());
            }
            Op::Del(k) => {
                m.remove(k);
            }
        }
    }
    m
}

/// A deterministic mix of puts, overwrites and deletes over a small key space.
pub fn script(count: usize, seed: u64) -> Vec<Op> {
    let mut rng = Rng::new(seed);
    (0..count)
        .map(|i| {
            let key = format!("key-{:03}", rng.below(24)).into_bytes();
            if rng.below(5) == 0 {
                Op::Del(key)
            } else {
                Op::Put(key, format!("value-{i}-{}", rng.below(1000)).into_bytes())
            }
        })
        .collect()
}

/// Run `ops` against `db` one by one.
pub fn apply(db: &mut Db, ops: &[Op]) {
    for op in ops {
        match op {
            Op::Put(k, v) => db.put(k, v).unwrap(),
            Op::Del(k) => db.delete(k).unwrap(),
        }
    }
}

pub fn dump_model(db: &Db) -> stratum::Result<Model> {
    Ok(db.dump()?.into_iter().collect())
}

/// Seeded xorshift generator, so failures reproduce.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }

    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    /// Random bytes of a random length below `max`.
    pub fn junk(&mut self, max: u64) -> Vec<u8> {
        let len = self.below(max) as usize;
        self.bytes(len)
    }

    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next() as u8).collect()
    }
}

pub fn file_named(dir: &Path, suffix: &str) -> PathBuf {
    let mut found: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with(suffix))
        .collect();
    found.sort();
    found.remove(0)
}
