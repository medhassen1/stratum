//! The MANIFEST: the authoritative list of live SSTables.
//!
//! Before day 2 the set of tables was whatever `*.sst` files happened to be in
//! the directory, which cannot express levels and is unsafe across a crash in
//! the middle of a compaction. The manifest is rewritten atomically (write a
//! temporary file, fsync, rename over `MANIFEST`, fsync the directory) every
//! time the set of live tables changes, so on open the database sees either
//! the old set or the new one, never a mixture. Any `*.sst` file not listed
//! is an orphan from an interrupted flush or compaction and is deleted.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use crate::checksum::{masked_crc32c, unmask};
use crate::encoding::{put_bytes, put_u32, put_u64, put_varint, Reader};
use crate::error::{Error, Result};

pub const MANIFEST_NAME: &str = "MANIFEST";
pub const MANIFEST_TMP_NAME: &str = "MANIFEST.tmp";
pub const MANIFEST_MAGIC: u32 = 0x5354_4D46; // "STMF"
pub const MANIFEST_VERSION: u32 = 1;

/// Everything the database needs to know about one live table without opening it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableMeta {
    pub number: u64,
    pub level: u32,
    pub file_size: u64,
    pub num_entries: u64,
    pub smallest: Vec<u8>,
    pub largest: Vec<u8>,
}

impl TableMeta {
    pub fn new(number: u64, level: u32, smallest: &[u8], largest: &[u8]) -> Self {
        TableMeta {
            number,
            level,
            file_size: 0,
            num_entries: 0,
            smallest: smallest.to_vec(),
            largest: largest.to_vec(),
        }
    }

    /// True if `key` lies within this table's key range.
    pub fn covers(&self, key: &[u8]) -> bool {
        self.smallest.as_slice() <= key && key <= self.largest.as_slice()
    }

    /// True if this table's range intersects the inclusive range `[lo, hi]`.
    pub fn overlaps(&self, lo: &[u8], hi: &[u8]) -> bool {
        self.smallest.as_slice() <= hi && lo <= self.largest.as_slice()
    }

    fn encode(&self, out: &mut Vec<u8>) {
        put_u64(out, self.number);
        put_u32(out, self.level);
        put_u64(out, self.file_size);
        put_u64(out, self.num_entries);
        put_bytes(out, &self.smallest);
        put_bytes(out, &self.largest);
    }

    fn decode(r: &mut Reader<'_>) -> Result<TableMeta> {
        let number = r.u64()?;
        let level = r.u32()?;
        let file_size = r.u64()?;
        let num_entries = r.u64()?;
        let smallest = r.bytes()?.to_vec();
        let largest = r.bytes()?.to_vec();
        if smallest > largest {
            return Err(Error::corruption(format!(
                "table {number} has smallest > largest"
            )));
        }
        Ok(TableMeta {
            number,
            level,
            file_size,
            num_entries,
            smallest,
            largest,
        })
    }

    // @@META_IMPL
}

/// The full set of live tables plus the counters that must survive restarts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Manifest {
    /// Incremented on every save; useful for debugging and tests.
    pub generation: u64,
    pub next_file_number: u64,
    pub tables: Vec<TableMeta>,
}

/// A change to the live set, applied and saved as one unit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VersionEdit {
    pub added: Vec<TableMeta>,
    pub removed: Vec<u64>,
}

impl Manifest {
    pub fn new() -> Self {
        Manifest {
            generation: 0,
            next_file_number: 1,
            tables: Vec::new(),
        }
    }

    /// Serialise as `magic version generation next_file count tables... crc`.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_u32(&mut out, MANIFEST_MAGIC);
        put_u32(&mut out, MANIFEST_VERSION);
        put_u64(&mut out, self.generation);
        put_u64(&mut out, self.next_file_number);
        put_varint(&mut out, self.tables.len() as u64);
        for t in &self.tables {
            t.encode(&mut out);
        }
        let crc = masked_crc32c(&out);
        put_u32(&mut out, crc);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Manifest> {
        if bytes.len() < 4 {
            return Err(Error::corruption("manifest too short"));
        }
        let (body, trailer) = bytes.split_at(bytes.len() - 4);
        let stored = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
        if unmask(stored) != unmask(masked_crc32c(body)) {
            return Err(Error::corruption("manifest checksum mismatch"));
        }
        let mut r = Reader::new(body);
        if r.u32()? != MANIFEST_MAGIC {
            return Err(Error::corruption("bad manifest magic"));
        }
        let version = r.u32()?;
        if version != MANIFEST_VERSION {
            return Err(Error::corruption(format!(
                "unsupported manifest version {version}"
            )));
        }
        let generation = r.u64()?;
        let next_file_number = r.u64()?;
        let count = r.varint()? as usize;
        let mut tables = Vec::with_capacity(count.min(1 << 16));
        for _ in 0..count {
            tables.push(TableMeta::decode(&mut r)?);
        }
        if !r.is_empty() {
            return Err(Error::corruption("trailing bytes in manifest"));
        }
        let m = Manifest {
            generation,
            next_file_number,
            tables,
        };
        m.validate()?;
        Ok(m)
    }

    /// Check structural invariants: unique numbers below `next_file_number`,
    /// and non-overlapping, sorted tables within every level above 0.
    pub fn validate(&self) -> Result<()> {
        let mut seen = std::collections::HashSet::new();
        for t in &self.tables {
            if !seen.insert(t.number) {
                return Err(Error::corruption(format!(
                    "table {} listed twice",
                    t.number
                )));
            }
            if t.number >= self.next_file_number {
                return Err(Error::corruption(format!(
                    "table {} is not below next file number {}",
                    t.number, self.next_file_number
                )));
            }
        }
        let max_level = self.tables.iter().map(|t| t.level).max().unwrap_or(0);
        for level in 1..=max_level {
            let at = self.level_tables(level);
            for pair in at.windows(2) {
                if pair[0].largest >= pair[1].smallest {
                    return Err(Error::corruption(format!(
                        "tables {} and {} overlap at level {level}",
                        pair[0].number, pair[1].number
                    )));
                }
            }
        }
        Ok(())
    }

    /// Tables at `level`: level 0 newest first, deeper levels by key range.
    pub fn level_tables(&self, level: u32) -> Vec<&TableMeta> {
        let mut at: Vec<&TableMeta> = self.tables.iter().filter(|t| t.level == level).collect();
        if level == 0 {
            at.sort_by_key(|t| std::cmp::Reverse(t.number));
        } else {
            at.sort_by(|a, b| a.smallest.cmp(&b.smallest));
        }
        at
    }

    pub fn level_bytes(&self, level: u32) -> u64 {
        self.tables
            .iter()
            .filter(|t| t.level == level)
            .map(|t| t.file_size)
            .sum()
    }

    pub fn max_level(&self) -> u32 {
        self.tables.iter().map(|t| t.level).max().unwrap_or(0)
    }

    pub fn table(&self, number: u64) -> Option<&TableMeta> {
        self.tables.iter().find(|t| t.number == number)
    }

    /// Reserve and return a fresh file number.
    pub fn allocate_file_number(&mut self) -> u64 {
        let n = self.next_file_number;
        self.next_file_number += 1;
        n
    }

    /// Apply `edit` in memory, failing without changes if it removes unknown tables.
    pub fn apply(&mut self, edit: &VersionEdit) -> Result<()> {
        for n in &edit.removed {
            if self.table(*n).is_none() {
                return Err(Error::corruption(format!("edit removes unknown table {n}")));
            }
        }
        let mut next = self.clone();
        next.tables.retain(|t| !edit.removed.contains(&t.number));
        next.tables.extend(edit.added.iter().cloned());
        next.next_file_number = next
            .next_file_number
            .max(edit.added.iter().map(|t| t.number + 1).max().unwrap_or(0));
        next.validate()?;
        *self = next;
        Ok(())
    }

    /// Atomically replace the manifest in `dir` with this one.
    pub fn save(&mut self, dir: &Path) -> Result<()> {
        self.generation += 1;
        let bytes = self.encode();
        let tmp = dir.join(MANIFEST_TMP_NAME);
        let mut file = File::create(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, dir.join(MANIFEST_NAME))?;
        sync_dir(dir)?;
        Ok(())
    }

    /// Read the manifest from `dir`; `Ok(None)` if the database predates manifests.
    pub fn load(dir: &Path) -> Result<Option<Manifest>> {
        match fs::read(dir.join(MANIFEST_NAME)) {
            Ok(bytes) => Manifest::decode(&bytes).map(Some),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    // @@MANIFEST_IMPL
}

/// Make a rename or file creation in `dir` durable.
pub fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(number: u64, level: u32, lo: &str, hi: &str) -> TableMeta {
        TableMeta {
            number,
            level,
            file_size: 100 * number,
            num_entries: number,
            smallest: lo.as_bytes().to_vec(),
            largest: hi.as_bytes().to_vec(),
        }
    }

    fn sample() -> Manifest {
        Manifest {
            generation: 3,
            next_file_number: 10,
            tables: vec![
                meta(4, 0, "a", "z"),
                meta(5, 0, "c", "m"),
                meta(2, 1, "a", "f"),
                meta(3, 1, "g", "p"),
            ],
        }
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("stratum-manifest-{}-{}", std::process::id(), name));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn encode_decode_round_trip() {
        let m = sample();
        assert_eq!(Manifest::decode(&m.encode()).unwrap(), m);
        let empty = Manifest::new();
        assert_eq!(Manifest::decode(&empty.encode()).unwrap(), empty);
    }

    #[test]
    fn decode_rejects_damage() {
        let bytes = sample().encode();
        for i in 0..bytes.len() {
            let mut bad = bytes.clone();
            bad[i] ^= 0x04;
            assert!(Manifest::decode(&bad).is_err(), "flip at {i} accepted");
        }
        assert!(Manifest::decode(&bytes[..bytes.len() - 1]).is_err());
        assert!(Manifest::decode(&[]).is_err());
    }

    #[test]
    fn validate_catches_duplicates_overlaps_and_bad_numbers() {
        let mut m = sample();
        assert!(m.validate().is_ok());
        m.tables.push(meta(5, 2, "a", "b"));
        assert!(m.validate().unwrap_err().is_corruption());
        let mut m = sample();
        m.tables.push(meta(6, 1, "f", "h")); // overlaps level 1 tables
        assert!(m.validate().is_err());
        let mut m = sample();
        m.tables.push(meta(10, 0, "a", "b")); // not below next_file_number
        assert!(m.validate().is_err());
    }

    #[test]
    fn level_queries() {
        let m = sample();
        let l0: Vec<u64> = m.level_tables(0).iter().map(|t| t.number).collect();
        assert_eq!(l0, vec![5, 4], "level 0 is newest first");
        let l1: Vec<u64> = m.level_tables(1).iter().map(|t| t.number).collect();
        assert_eq!(l1, vec![2, 3], "deeper levels are by key range");
        assert_eq!(m.level_bytes(1), 200 + 300);
        assert_eq!(m.max_level(), 1);
        assert!(m.table(3).is_some() && m.table(99).is_none());
        assert!(m.level_tables(7).is_empty());
    }

    #[test]
    fn table_meta_range_predicates() {
        let t = meta(1, 1, "d", "k");
        assert!(t.covers(b"d") && t.covers(b"k") && t.covers(b"f"));
        assert!(!t.covers(b"c") && !t.covers(b"l"));
        assert!(t.overlaps(b"a", b"d") && t.overlaps(b"k", b"z") && t.overlaps(b"e", b"f"));
        assert!(!t.overlaps(b"a", b"c") && !t.overlaps(b"l", b"z"));
        assert_eq!(TableMeta::new(2, 0, b"a", b"b").num_entries, 0);
    }

    #[test]
    fn apply_adds_removes_and_advances_the_file_counter() {
        let mut m = sample();
        let edit = VersionEdit {
            added: vec![meta(12, 2, "a", "z")],
            removed: vec![4, 5],
        };
        m.apply(&edit).unwrap();
        let numbers: Vec<u64> = m.tables.iter().map(|t| t.number).collect();
        assert_eq!(numbers, vec![2, 3, 12]);
        assert_eq!(m.next_file_number, 13);
    }

    #[test]
    fn failed_apply_leaves_the_manifest_untouched() {
        let mut m = sample();
        let before = m.clone();
        assert!(m
            .apply(&VersionEdit {
                added: vec![],
                removed: vec![99]
            })
            .is_err());
        assert!(m
            .apply(&VersionEdit {
                added: vec![meta(6, 1, "b", "c")],
                removed: vec![]
            })
            .is_err());
        assert_eq!(m, before);
    }

    #[test]
    fn allocate_file_number_is_monotonic() {
        let mut m = Manifest::new();
        assert_eq!((m.allocate_file_number(), m.allocate_file_number()), (1, 2));
        assert_eq!(m.next_file_number, 3);
    }

    #[test]
    fn save_then_load_round_trips_and_bumps_generation() {
        let dir = temp_dir("save");
        assert_eq!(Manifest::load(&dir).unwrap(), None);
        let mut m = sample();
        m.save(&dir).unwrap();
        assert_eq!(m.generation, 4);
        assert_eq!(Manifest::load(&dir).unwrap(), Some(m.clone()));
        assert!(
            !dir.join(MANIFEST_TMP_NAME).exists(),
            "temporary file must be renamed away"
        );
        m.save(&dir).unwrap();
        assert_eq!(Manifest::load(&dir).unwrap().unwrap().generation, 5);
    }

    #[test]
    fn a_stale_temporary_file_does_not_affect_load() {
        let dir = temp_dir("stale-tmp");
        let mut m = sample();
        m.save(&dir).unwrap();
        fs::write(dir.join(MANIFEST_TMP_NAME), b"half written garbage").unwrap();
        assert_eq!(Manifest::load(&dir).unwrap(), Some(m));
    }

    #[test]
    fn load_reports_a_corrupt_manifest() {
        let dir = temp_dir("corrupt");
        sample().clone().save(&dir).unwrap();
        let mut bytes = fs::read(dir.join(MANIFEST_NAME)).unwrap();
        bytes[10] ^= 0xFF;
        fs::write(dir.join(MANIFEST_NAME), bytes).unwrap();
        assert!(Manifest::load(&dir).unwrap_err().is_corruption());
    }

    // @@MANIFEST_TESTS
}
