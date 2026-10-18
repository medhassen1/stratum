//! Deterministic mutation testing. No external fuzzer: each target is fed
//! thousands of seeded-random and bit-flipped inputs and must never panic,
//! hang or allocate absurdly. Failures print the seed so they reproduce.

mod common;
mod support;

use std::fs;
use std::io::Cursor;

use common::temp_dir;
use stratum::bloom::BloomFilter;
use stratum::encoding::{put_bytes, put_varint, Reader};
use stratum::protocol::{encode_command, read_command, read_value, split_inline, Value};
use stratum::sstable::Table;
use stratum::wal::{read_from_bytes, Record};
use stratum::{verify_dir, Db, Manifest, Options};
use support::{apply, copy_dir, script, Rng};

/// A copy of `seed` with a handful of random byte edits, insertions or cuts.
fn mutate(seed: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut out = seed.to_vec();
    for _ in 0..1 + rng.below(4) {
        if out.is_empty() {
            out.push(rng.next() as u8);
            continue;
        }
        let at = rng.below(out.len() as u64) as usize;
        match rng.below(6) {
            0 => out[at] ^= 1 << rng.below(8),
            1 => out[at] = rng.next() as u8,
            2 => out.insert(at, rng.next() as u8),
            3 => {
                out.remove(at);
            }
            4 => out.truncate(at),
            _ => {
                let end = (at + 1 + rng.below(8) as usize).min(out.len());
                out[at..end].fill(0xFF);
            }
        }
    }
    out
}

const ROUNDS: usize = 3000;

#[test]
fn reader_primitives_never_panic_on_random_bytes() {
    let mut rng = Rng::new(0xA11CE);
    for round in 0..ROUNDS {
        let len = rng.below(40) as usize;
        let data = rng.bytes(len);
        let mut r = Reader::new(&data);
        for _ in 0..8 {
            match rng.below(5) {
                0 => drop(r.u8()),
                1 => drop(r.u32()),
                2 => drop(r.u64()),
                3 => drop(r.varint()),
                _ => drop(r.bytes()),
            }
        }
        assert!(r.position() <= data.len(), "round {round}");
    }
}

#[test]
fn varints_round_trip_for_random_values() {
    let mut rng = Rng::new(7);
    for _ in 0..ROUNDS {
        let v = rng.next() >> rng.below(64);
        let mut buf = Vec::new();
        put_varint(&mut buf, v);
        put_bytes(&mut buf, &rng.junk(20));
        let mut r = Reader::new(&buf);
        assert_eq!(r.varint().unwrap(), v);
        assert!(r.bytes().is_ok());
        assert!(r.is_empty());
    }
}

#[test]
fn bloom_decoders_reject_or_accept_but_never_panic() {
    let mut f = BloomFilter::with_capacity(64, 10);
    for i in 0..64u32 {
        f.insert(&i.to_le_bytes());
    }
    let (mut plain, mut checked) = (Vec::new(), Vec::new());
    f.encode(&mut plain);
    f.encode_checked(&mut checked);
    let mut rng = Rng::new(31);
    let mut accepted_checked = 0;
    for _ in 0..ROUNDS {
        drop(BloomFilter::decode(&mutate(&plain, &mut rng)));
        if let Ok(g) = BloomFilter::decode_checked(&mutate(&checked, &mut rng)) {
            accepted_checked += 1;
            // A checksum-valid mutation can only be a no-op edit.
            assert_eq!(g, f);
        }
        drop(BloomFilter::decode(&rng.junk(64)));
    }
    assert!(accepted_checked < ROUNDS / 4);
}

fn sample_wal() -> (Vec<u8>, Vec<Record>) {
    let mut bytes = Vec::new();
    let mut records = Vec::new();
    for (i, op) in script(30, 3).into_iter().enumerate() {
        let rec = match op {
            support::Op::Put(k, v) => Record::Put { key: k, value: v },
            support::Op::Del(k) => Record::Delete { key: k },
        };
        rec.encode(&mut bytes);
        records.push(rec);
        let _ = i;
    }
    (bytes, records)
}

#[test]
fn wal_replay_survives_mutation_and_only_yields_real_prefixes_when_untouched() {
    let (clean, records) = sample_wal();
    let replay = read_from_bytes(&clean).unwrap();
    assert_eq!(replay.records, records);
    let mut rng = Rng::new(99);
    let mut errors = 0;
    for _ in 0..ROUNDS {
        match read_from_bytes(&mutate(&clean, &mut rng)) {
            Ok(r) => assert!(r.valid_bytes as usize <= clean.len() + 8),
            Err(e) => {
                assert!(e.is_corruption());
                errors += 1;
            }
        }
        drop(read_from_bytes(&rng.junk(200)));
    }
    assert!(errors > 0);
}

#[test]
fn manifest_decoder_survives_mutation() {
    let dir = temp_dir("fuzz-manifest");
    let mut db = Db::open(&dir, Options::new().memtable_bytes(1 << 20)).unwrap();
    for chunk in script(90, 4).chunks(30) {
        apply(&mut db, chunk);
        db.flush().unwrap();
    }
    db.close().unwrap();
    let good = fs::read(dir.join("MANIFEST")).unwrap();
    assert!(Manifest::decode(&good).is_ok());
    let mut rng = Rng::new(5);
    let mut accepted = 0;
    for _ in 0..ROUNDS {
        if Manifest::decode(&mutate(&good, &mut rng)).is_ok() {
            accepted += 1;
        }
        drop(Manifest::decode(&rng.junk(120)));
    }
    // The checksum makes accidental acceptance of a damaged manifest vanishingly rare.
    assert!(accepted < 40, "{accepted} mutated manifests were accepted");
}

#[test]
fn protocol_parsers_never_panic_and_stay_bounded() {
    let mut rng = Rng::new(1234);
    let mut valid = Vec::new();
    encode_command(&[b"SET", b"key", b"value"], &mut valid);
    encode_command(&[b"SCAN", b"PREFIX", b"user:", b"LIMIT", b"5"], &mut valid);
    let mut reply = Vec::new();
    Value::Array(vec![
        Value::Bulk(b"a".to_vec()),
        Value::Null,
        Value::Integer(-3),
        Value::Error("ERR x".into()),
    ])
    .encode(&mut reply);

    for _ in 0..ROUNDS {
        for seed in [&valid, &reply] {
            let input = mutate(seed, &mut rng);
            let mut cur = Cursor::new(input.clone());
            for _ in 0..6 {
                if read_command(&mut cur).unwrap_or(None).is_none() {
                    break;
                }
            }
            let mut cur = Cursor::new(input);
            for _ in 0..6 {
                if read_value(&mut cur).unwrap_or(None).is_none() {
                    break;
                }
            }
        }
        let junk = rng.junk(80);
        drop(split_inline(&junk));
        drop(read_command(&mut Cursor::new(junk.clone())));
        drop(read_value(&mut Cursor::new(junk)));
    }
}

#[test]
fn protocol_rejects_hostile_headers_without_allocating_them() {
    for header in [
        &b"*99999999999\r\n"[..],
        b"*3\r\n$99999999999\r\nabc\r\n",
        b"$-5\r\n",
        b"$18446744073709551616\r\n",
        b"*1\r\n*1\r\n*1\r\n*1\r\n*1\r\n*1\r\n*1\r\n*1\r\n*1\r\n*1\r\n:1\r\n",
    ] {
        assert!(
            read_value(&mut Cursor::new(header.to_vec())).is_err(),
            "{header:?}"
        );
    }
}

fn flushed_table_dir() -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = temp_dir("fuzz-table");
    let mut db = Db::open(&dir, Options::new().block_size(96)).unwrap();
    apply(&mut db, &script(150, 8));
    db.flush().unwrap();
    db.close().unwrap();
    let table = dir.join("000001.sst");
    (dir, table)
}

#[test]
fn table_reader_survives_mutated_files() {
    let (dir, table) = flushed_table_dir();
    let good = fs::read(&table).unwrap();
    let mut rng = Rng::new(77);
    let scratch = dir.join("fuzzed.sst");
    let mut opened = 0;
    for round in 0..ROUNDS {
        fs::write(&scratch, mutate(&good, &mut rng)).unwrap();
        let Ok(mut t) = Table::open(&scratch) else {
            continue;
        };
        opened += 1;
        for i in 0..24 {
            drop(t.get(format!("key-{i:03}").as_bytes()));
        }
        drop(t.scan());
        drop(t.first_key());
        let mut count = 0;
        for row in t.iter(Some(b"key-005"), Some(b"key-020")) {
            drop(row);
            count += 1;
            assert!(count < 100_000, "iterator runaway at round {round}");
        }
    }
    assert!(
        opened > 0,
        "no mutation survived opening; the test proves nothing"
    );
}

#[test]
fn verify_reports_instead_of_panicking_on_mutated_directories() {
    let (dir, _) = flushed_table_dir();
    let mut db = Db::open(&dir, Options::new()).unwrap();
    db.put(b"in-wal", b"1").unwrap();
    db.close().unwrap();
    let files: Vec<_> = ["000001.sst", "MANIFEST", "wal.log"]
        .iter()
        .map(|n| (n.to_string(), fs::read(dir.join(n)).unwrap()))
        .collect();
    let mut rng = Rng::new(2024);
    // Per file: (mutations tried, mutations that changed the bytes, flagged).
    let mut tally = [(0u32, 0u32, 0u32); 3];
    for _ in 0..450 {
        let work = temp_dir("fuzz-verify");
        copy_dir(&dir, &work);
        let which = rng.below(files.len() as u64) as usize;
        let (name, bytes) = &files[which];
        let mutated = mutate(bytes, &mut rng);
        fs::write(work.join(name), &mutated).unwrap();
        let report = verify_dir(&work).unwrap();
        tally[which].0 += 1;
        if &mutated != bytes {
            tally[which].1 += 1;
            if !report.is_ok() {
                tally[which].2 += 1;
            }
        }
        let _ = fs::remove_dir_all(&work);
    }
    // Tables and the manifest are checksummed end to end: every real change shows up.
    for which in [0, 1] {
        let (_, changed, flagged) = tally[which];
        assert_eq!(changed, flagged, "{}: {tally:?}", files[which].0);
    }
    // A damaged log tail is a torn write, which recovery tolerates; it only
    // has to be reported without panicking.
    assert!(tally[2].0 > 50);
}
