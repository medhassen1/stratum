//! Offline integrity check of a database directory.
//!
//! [`verify_dir`] reads every byte that has a checksum without opening the
//! database, so it never takes the lock, never modifies a file and can be
//! pointed at a backup. Problems are collected into the report rather than
//! stopping at the first, so one run shows everything that is wrong.

use std::fmt;
use std::path::Path;

use crate::error::{Error, Result};
use crate::files::{list_sst_numbers, sst_path, wal_path};
use crate::manifest::Manifest;
use crate::sstable::Table;
use crate::wal;

/// What [`verify_dir`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VerifyReport {
    /// Tables opened and read end to end.
    pub tables_checked: usize,
    /// Entries (values and tombstones) read from those tables.
    pub entries_checked: u64,
    /// Bytes of table files read.
    pub table_bytes_checked: u64,
    /// Intact records in the write-ahead log.
    pub wal_records: usize,
    /// True when the log ends in a partial record, which recovery discards.
    pub wal_torn_tail: bool,
    /// Things that are odd but harmless, such as orphan files.
    pub warnings: Vec<String>,
    /// Damage that would make the database refuse to open or return wrong data.
    pub errors: Vec<String>,
}

impl VerifyReport {
    /// True when no errors were found. Warnings do not count.
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }
}

impl fmt::Display for VerifyReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "tables checked:  {}", self.tables_checked)?;
        writeln!(f, "entries checked: {}", self.entries_checked)?;
        writeln!(f, "table bytes:     {}", self.table_bytes_checked)?;
        writeln!(f, "wal records:     {}", self.wal_records)?;
        writeln!(f, "wal torn tail:   {}", self.wal_torn_tail)?;
        for w in &self.warnings {
            writeln!(f, "warning: {w}")?;
        }
        for e in &self.errors {
            writeln!(f, "ERROR: {e}")?;
        }
        write!(f, "{}", if self.is_ok() { "ok" } else { "CORRUPT" })
    }
}

/// Check the manifest, every table it lists and the write-ahead log.
///
/// Returns `Err` only when `dir` itself cannot be read.
pub fn verify_dir(dir: impl AsRef<Path>) -> Result<VerifyReport> {
    let dir = dir.as_ref();
    if !dir.is_dir() {
        return Err(Error::invalid(format!(
            "{} is not a directory",
            dir.display()
        )));
    }
    let mut report = VerifyReport::default();

    let on_disk = list_sst_numbers(dir)?;
    let manifest = match Manifest::load(dir) {
        Ok(m) => m,
        Err(e) => {
            report.errors.push(format!("manifest: {e}"));
            None
        }
    };
    let expected: Vec<u64> = match &manifest {
        Some(m) => {
            if let Err(e) = m.validate() {
                report.errors.push(format!("manifest: {e}"));
            }
            m.tables.iter().map(|t| t.number).collect()
        }
        None => {
            if report.errors.is_empty() {
                report
                    .warnings
                    .push("no MANIFEST; tables will be adopted on the next open".into());
            }
            on_disk.clone()
        }
    };

    for number in &on_disk {
        if !expected.contains(number) {
            report.warnings.push(format!(
                "orphan table {number:06}.sst is not in the manifest"
            ));
        }
    }
    for number in &expected {
        check_table(dir, *number, manifest.as_ref(), &mut report);
    }
    check_wal(dir, &mut report);
    Ok(report)
}

fn check_table(dir: &Path, number: u64, manifest: Option<&Manifest>, report: &mut VerifyReport) {
    let path = sst_path(dir, number);
    let label = format!("table {number:06}");
    if !path.exists() {
        report.errors.push(format!("{label}: file is missing"));
        return;
    }
    let mut table = match Table::open(&path) {
        Ok(t) => t,
        Err(e) => {
            report.errors.push(format!("{label}: {e}"));
            return;
        }
    };
    let entries = match table.scan() {
        Ok(entries) => entries,
        Err(e) => {
            report.errors.push(format!("{label}: {e}"));
            return;
        }
    };
    report.tables_checked += 1;
    report.entries_checked += entries.len() as u64;
    report.table_bytes_checked += table.file_size();

    if entries.len() as u64 != table.num_entries() {
        report.errors.push(format!(
            "{label}: footer says {} entries but {} were read",
            table.num_entries(),
            entries.len()
        ));
    }
    if entries.windows(2).any(|w| w[0].0 >= w[1].0) {
        report
            .errors
            .push(format!("{label}: keys are not strictly increasing"));
    }
    if entries.iter().any(|(k, _)| k.is_empty()) {
        report
            .errors
            .push(format!("{label}: contains an empty key"));
    }
    if let Some(meta) = manifest.and_then(|m| m.table(number)) {
        if meta.num_entries != entries.len() as u64 {
            report.errors.push(format!(
                "{label}: manifest says {} entries but {} were read",
                meta.num_entries,
                entries.len()
            ));
        }
        if meta.file_size != table.file_size() {
            report.errors.push(format!(
                "{label}: manifest says {} bytes but the file has {}",
                meta.file_size,
                table.file_size()
            ));
        }
        if let (Some(first), Some(last)) = (entries.first(), entries.last()) {
            if first.0 != meta.smallest || last.0 != meta.largest {
                report
                    .errors
                    .push(format!("{label}: key range differs from the manifest"));
            }
        }
    }
    // Every key the table holds must pass its own bloom filter.
    if let Some((k, _)) = entries.iter().find(|(k, _)| !table.may_contain(k)) {
        report.errors.push(format!(
            "{label}: bloom filter rejects stored key {:?}",
            String::from_utf8_lossy(k)
        ));
    }
}

fn check_wal(dir: &Path, report: &mut VerifyReport) {
    let path = wal_path(dir);
    if !path.exists() {
        return;
    }
    match wal::read_all(&path) {
        Ok(replay) => {
            report.wal_records = replay.records.len();
            report.wal_torn_tail = replay.truncated_at.is_some();
            if report.wal_torn_tail {
                report
                    .warnings
                    .push("wal ends in a partial record; recovery will discard it".into());
            }
            if replay.records.iter().any(|r| r.key().is_empty()) {
                report.errors.push("wal: record with an empty key".into());
            }
        }
        Err(e) => report.errors.push(format!("wal: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Db, Options};
    use std::fs;

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("stratum-verify-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn populated(name: &str) -> std::path::PathBuf {
        let d = dir(name);
        let mut db = Db::open(&d, Options::new().l0_compaction_trigger(0)).unwrap();
        for i in 0..50u32 {
            db.put(format!("key-{i:03}").as_bytes(), b"value").unwrap();
        }
        db.flush().unwrap();
        db.put(b"later", b"in the wal").unwrap();
        db.close().unwrap();
        d
    }

    #[test]
    fn a_healthy_directory_verifies() {
        let d = populated("healthy");
        let r = verify_dir(&d).unwrap();
        assert!(r.is_ok(), "{r}");
        assert_eq!(
            (r.tables_checked, r.entries_checked, r.wal_records),
            (1, 50, 1)
        );
        assert!(r.warnings.is_empty(), "{r}");
        assert!(r.to_string().ends_with("ok"));
    }

    #[test]
    fn damage_is_collected_not_fatal() {
        let d = populated("damaged");
        let table = sst_path(&d, 1);
        let mut bytes = fs::read(&table).unwrap();
        bytes[3] ^= 0xFF;
        fs::write(&table, bytes).unwrap();
        let mut wal_bytes = fs::read(wal_path(&d)).unwrap();
        wal_bytes.extend_from_slice(&[1, 2, 3]);
        fs::write(wal_path(&d), wal_bytes).unwrap();
        let r = verify_dir(&d).unwrap();
        assert!(!r.is_ok());
        assert!(r.errors.iter().any(|e| e.contains("table 000001")), "{r}");
        assert!(
            r.wal_torn_tail && r.warnings.iter().any(|w| w.contains("partial")),
            "{r}"
        );
        assert!(r.to_string().ends_with("CORRUPT"));
    }

    #[test]
    fn missing_and_orphan_files_are_reported() {
        let d = populated("files");
        fs::copy(sst_path(&d, 1), sst_path(&d, 9)).unwrap();
        let r = verify_dir(&d).unwrap();
        assert!(r.is_ok());
        assert!(
            r.warnings.iter().any(|w| w.contains("orphan table 000009")),
            "{r}"
        );
        fs::remove_file(sst_path(&d, 1)).unwrap();
        let r = verify_dir(&d).unwrap();
        assert!(
            r.errors.iter().any(|e| e.contains("file is missing")),
            "{r}"
        );
    }

    #[test]
    fn damaged_manifest_and_non_directories() {
        let d = populated("manifest");
        fs::write(d.join("MANIFEST"), b"garbage").unwrap();
        let r = verify_dir(&d).unwrap();
        assert!(r.errors.iter().any(|e| e.starts_with("manifest")), "{r}");
        assert!(verify_dir(d.join("MANIFEST")).is_err());
        assert!(verify_dir(d.join("absent")).is_err());
    }

    #[test]
    fn directory_without_a_manifest_is_a_warning() {
        let d = populated("legacy");
        fs::remove_file(d.join("MANIFEST")).unwrap();
        let r = verify_dir(&d).unwrap();
        assert!(r.is_ok(), "{r}");
        assert!(r.warnings.iter().any(|w| w.contains("no MANIFEST")), "{r}");
        assert_eq!(r.tables_checked, 1);
    }
}
