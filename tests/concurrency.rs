//! Stress tests: many threads against one `SharedDb` while the background
//! worker flushes and compacts, checked against per-thread models and
//! atomicity invariants.

mod common;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use common::temp_dir;
use stratum::{Options, SharedDb, WriteBatch};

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

fn busy_options() -> Options {
    // Small tables and a low trigger keep flushes and compactions constant.
    Options::new()
        .memtable_bytes(4096)
        .l0_compaction_trigger(3)
        .target_table_bytes(8 * 1024)
}

fn key(tid: usize, i: u64) -> Vec<u8> {
    format!("t{tid}-k{i:03}").into_bytes()
}

/// Values carry their own key and a per-thread version, so a reader can tell
/// if it was ever handed another key's data or an older version than before.
fn value(key: &[u8], version: u64) -> Vec<u8> {
    format!("{}@{version:08}", String::from_utf8_lossy(key)).into_bytes()
}

fn parse_value(v: &[u8]) -> (String, u64) {
    let text = String::from_utf8(v.to_vec()).expect("values are utf-8");
    let (k, ver) = text.rsplit_once('@').expect("value has a version");
    (k.to_string(), ver.parse().expect("numeric version"))
}

#[test]
fn writers_match_their_models_while_readers_check_invariants() {
    const WRITERS: usize = 4;
    const READERS: usize = 3;
    const OPS: u64 = 1500;
    const KEYS: u64 = 60;

    let db = SharedDb::open(temp_dir("stress"), busy_options()).unwrap();
    let done = Arc::new(AtomicBool::new(false));

    let readers: Vec<_> = (0..READERS)
        .map(|r| {
            let db = db.clone();
            let done = Arc::clone(&done);
            thread::spawn(move || {
                let mut rng = Rng(0xABCD_0000 + r as u64);
                let mut last_seen: BTreeMap<Vec<u8>, u64> = BTreeMap::new();
                let mut checks = 0u64;
                while !done.load(Ordering::SeqCst) {
                    // Point reads: right key, and versions never go backwards.
                    for _ in 0..50 {
                        let k = key(rng.below(WRITERS as u64) as usize, rng.below(KEYS));
                        if let Some(v) = db.get(&k).unwrap() {
                            let (embedded, ver) = parse_value(&v);
                            assert_eq!(
                                embedded.as_bytes(),
                                k.as_slice(),
                                "value belongs to another key"
                            );
                            let prev = last_seen.insert(k.clone(), ver).unwrap_or(0);
                            assert!(
                                ver >= prev,
                                "version went backwards for {:?}",
                                String::from_utf8_lossy(&k)
                            );
                        }
                        checks += 1;
                    }
                    // A full scan must be sorted, unique and self-consistent.
                    let rows = db.scan(None, None).unwrap().collect_pairs().unwrap();
                    assert!(
                        rows.windows(2).all(|w| w[0].0 < w[1].0),
                        "scan not strictly sorted"
                    );
                    for (k, v) in &rows {
                        assert_eq!(parse_value(v).0.as_bytes(), k.as_slice());
                    }
                    checks += rows.len() as u64;
                }
                checks
            })
        })
        .collect();

    // A maintenance thread keeps poking explicit flushes and compactions.
    let poker = {
        let db = db.clone();
        let done = Arc::clone(&done);
        thread::spawn(move || {
            let mut n = 0u64;
            while !done.load(Ordering::SeqCst) {
                db.flush().unwrap();
                db.compact().unwrap();
                if n.is_multiple_of(7) {
                    db.compact_all().unwrap();
                }
                n += 1;
                thread::sleep(std::time::Duration::from_millis(2));
            }
        })
    };

    let writers: Vec<_> = (0..WRITERS)
        .map(|tid| {
            let db = db.clone();
            thread::spawn(move || {
                let mut rng = Rng(0x1234_5678 + tid as u64 * 7919);
                let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
                let mut version = 0u64;
                for _ in 0..OPS {
                    version += 1;
                    match rng.below(10) {
                        0..=5 => {
                            let k = key(tid, rng.below(KEYS));
                            let v = value(&k, version);
                            db.put(&k, &v).unwrap();
                            model.insert(k, v);
                        }
                        6..=7 => {
                            let k = key(tid, rng.below(KEYS));
                            db.delete(&k).unwrap();
                            model.remove(&k);
                        }
                        _ => {
                            let mut batch = WriteBatch::new();
                            for _ in 0..rng.below(6) {
                                let k = key(tid, rng.below(KEYS));
                                if rng.below(3) == 0 {
                                    batch.delete(&k);
                                    model.remove(&k);
                                } else {
                                    let v = value(&k, version);
                                    batch.put(&k, &v);
                                    model.insert(k, v);
                                }
                            }
                            db.write(&batch).unwrap();
                        }
                    }
                }
                model
            })
        })
        .collect();

    let models: Vec<BTreeMap<Vec<u8>, Vec<u8>>> =
        writers.into_iter().map(|w| w.join().unwrap()).collect();
    done.store(true, Ordering::SeqCst);
    poker.join().unwrap();
    let checks: u64 = readers.into_iter().map(|r| r.join().unwrap()).sum();
    assert!(checks > 0, "readers never ran");

    for (tid, model) in models.iter().enumerate() {
        let prefix = format!("t{tid}-");
        let actual: BTreeMap<Vec<u8>, Vec<u8>> = db
            .scan_prefix(prefix.as_bytes())
            .unwrap()
            .collect_pairs()
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(&actual, model, "thread {tid} diverged from its model");
    }
    assert!(
        db.background_error().is_none(),
        "{:?}",
        db.background_error()
    );
    let stats = db.stats();
    assert!(stats.flushes > 5, "expected plenty of flushes\n{stats}");
}

#[test]
fn batches_are_atomic_for_snapshots_and_multi_get() {
    const ROUNDS: u64 = 2000;
    let db = SharedDb::open(temp_dir("atomic-batch"), busy_options()).unwrap();
    let mut seed = WriteBatch::new();
    seed.put(b"left", &0u64.to_be_bytes())
        .put(b"right", &0u64.to_be_bytes());
    db.write(&seed).unwrap();
    let done = Arc::new(AtomicBool::new(false));

    let readers: Vec<_> = (0..3)
        .map(|_| {
            let db = db.clone();
            let done = Arc::clone(&done);
            thread::spawn(move || {
                let mut seen = 0u64;
                while !done.load(Ordering::SeqCst) {
                    let snap = db.snapshot();
                    let a = snap.get(b"left").unwrap().unwrap();
                    thread::yield_now();
                    let b = snap.get(b"right").unwrap().unwrap();
                    assert_eq!(a, b, "snapshot saw half of a batch");

                    let pair = db.multi_get(&[b"left", b"right"]).unwrap();
                    assert_eq!(pair[0], pair[1], "multi_get saw half of a batch");
                    seen += 1;
                }
                seen
            })
        })
        .collect();

    for n in 1..=ROUNDS {
        let mut batch = WriteBatch::new();
        batch
            .put(b"left", &n.to_be_bytes())
            .put(b"right", &n.to_be_bytes());
        // Unrelated churn so flushes and compactions interleave with the pair.
        batch.put(format!("filler{:04}", n % 97).as_bytes(), &[0u8; 48]);
        db.write(&batch).unwrap();
    }
    done.store(true, Ordering::SeqCst);
    let seen: u64 = readers.into_iter().map(|r| r.join().unwrap()).sum();
    assert!(seen > 0);
    assert_eq!(
        db.get(b"left").unwrap(),
        Some(ROUNDS.to_be_bytes().to_vec())
    );
}

#[test]
fn scans_see_whole_batches_only() {
    const KEYS: u32 = 40;
    const ROUNDS: u32 = 400;
    let db = SharedDb::open(temp_dir("scan-batch"), busy_options()).unwrap();
    let mut seed = WriteBatch::new();
    for i in 0..KEYS {
        seed.put(format!("row{i:03}").as_bytes(), &0u32.to_be_bytes());
    }
    db.write(&seed).unwrap();
    let done = Arc::new(AtomicBool::new(false));

    let readers: Vec<_> = (0..3)
        .map(|_| {
            let db = db.clone();
            let done = Arc::clone(&done);
            thread::spawn(move || {
                let mut scans = 0u64;
                while !done.load(Ordering::SeqCst) {
                    let rows = db.scan_prefix(b"row").unwrap().collect_pairs().unwrap();
                    assert_eq!(rows.len(), KEYS as usize);
                    let first = &rows[0].1;
                    assert!(
                        rows.iter().all(|(_, v)| v == first),
                        "scan mixed two versions"
                    );
                    scans += 1;
                }
                scans
            })
        })
        .collect();

    for round in 1..=ROUNDS {
        let mut batch = WriteBatch::new();
        for i in 0..KEYS {
            batch.put(format!("row{i:03}").as_bytes(), &round.to_be_bytes());
        }
        db.write(&batch).unwrap();
    }
    done.store(true, Ordering::SeqCst);
    let scans: u64 = readers.into_iter().map(|r| r.join().unwrap()).sum();
    assert!(scans > 0);
}

#[test]
fn a_long_lived_snapshot_is_unchanged_by_churn_and_compaction() {
    let db = SharedDb::open(temp_dir("long-snapshot"), busy_options()).unwrap();
    for i in 0..200u32 {
        db.put(format!("stable{i:04}").as_bytes(), &i.to_be_bytes())
            .unwrap();
    }
    db.flush().unwrap();
    let snap = db.snapshot();
    let frozen = snap.dump().unwrap();
    assert_eq!(frozen.len(), 200);

    let writers: Vec<_> = (0..3)
        .map(|t| {
            let db = db.clone();
            thread::spawn(move || {
                for round in 0..400u32 {
                    let k = format!("stable{:04}", (round * 7 + t) % 200);
                    if round % 5 == 0 {
                        db.delete(k.as_bytes()).unwrap();
                    } else {
                        db.put(k.as_bytes(), &round.to_be_bytes()).unwrap();
                    }
                    db.put(format!("noise{t}-{round:04}").as_bytes(), &[9u8; 40])
                        .unwrap();
                }
            })
        })
        .collect();
    for w in writers {
        w.join().unwrap();
    }
    db.compact_all().unwrap();
    assert_eq!(snap.dump().unwrap(), frozen, "the snapshot must not change");
    assert_ne!(db.dump().unwrap(), frozen);
}
