//! Consistent backups and restores.
//!
//! Tables are immutable, so a backup does not copy them when it can avoid it:
//! it hard-links each live table into the destination (falling back to a copy
//! across file systems) and copies the small `MANIFEST` and `wal.log`. The
//! result is an ordinary database directory, openable as-is.
//!
//! The destination is built under a temporary name and renamed into place, so
//! an interrupted backup never leaves something that looks complete.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::files::{sst_path, wal_path};
use crate::manifest::{sync_dir, Manifest, MANIFEST_NAME};
use crate::verify::verify_dir;

/// Name of the note written into every backup.
pub const BACKUP_INFO_NAME: &str = "BACKUP_INFO";

/// What a backup contained.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackupReport {
    pub tables: usize,
    /// Tables shared with the source through hard links.
    pub linked: usize,
    /// Tables that had to be copied.
    pub copied: usize,
    pub wal_bytes: u64,
    /// The source's logical clock at the moment of the backup.
    pub sequence: u64,
}

/// What a restore produced.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RestoreReport {
    pub tables: usize,
    pub bytes: u64,
}

fn tmp_name(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".partial-{}", std::process::id()));
    dest.with_file_name(name)
}

/// The destination must not exist, or be an empty directory.
fn check_destination(dest: &Path) -> Result<()> {
    match fs::read_dir(dest) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                return Err(Error::invalid(format!(
                    "{} already exists and is not empty",
                    dest.display()
                )));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) if dest.exists() => Err(Error::invalid(format!(
            "{} exists and is not a directory",
            dest.display()
        ))),
        Err(e) => Err(e.into()),
    }
}

fn publish(partial: &Path, dest: &Path) -> Result<()> {
    if dest.is_dir() {
        // An empty directory is allowed; rename needs it gone on some systems.
        fs::remove_dir(dest)?;
    }
    fs::rename(partial, dest)?;
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            sync_dir(parent)?;
        }
    }
    Ok(())
}

/// Write a backup of the database in `dir` to `dest`.
///
/// The caller must guarantee nothing changes `dir` while this runs and that
/// buffered log writes have been handed to the operating system.
pub fn create(dir: &Path, manifest: &Manifest, sequence: u64, dest: &Path) -> Result<BackupReport> {
    check_destination(dest)?;
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let partial = tmp_name(dest);
    let _ = fs::remove_dir_all(&partial);
    fs::create_dir(&partial)?;
    match fill_backup(dir, manifest, sequence, &partial) {
        Ok(report) => {
            publish(&partial, dest)?;
            Ok(report)
        }
        Err(e) => {
            let _ = fs::remove_dir_all(&partial);
            Err(e)
        }
    }
}

fn fill_backup(
    dir: &Path,
    manifest: &Manifest,
    sequence: u64,
    into: &Path,
) -> Result<BackupReport> {
    let mut report = BackupReport {
        sequence,
        ..BackupReport::default()
    };
    for meta in &manifest.tables {
        let from = sst_path(dir, meta.number);
        let to = sst_path(into, meta.number);
        if fs::hard_link(&from, &to).is_ok() {
            report.linked += 1;
        } else {
            fs::copy(&from, &to)?;
            report.copied += 1;
        }
        report.tables += 1;
    }
    fs::copy(dir.join(MANIFEST_NAME), into.join(MANIFEST_NAME))?;
    let wal = wal_path(dir);
    if wal.exists() {
        report.wal_bytes = fs::copy(&wal, wal_path(into))?;
    }
    fs::write(
        into.join(BACKUP_INFO_NAME),
        format!(
            "stratum backup\nsequence: {sequence}\ntables: {}\nwal_bytes: {}\n",
            report.tables, report.wal_bytes
        ),
    )?;
    sync_dir(into)?;
    Ok(report)
}

/// Copy a backup into a new database directory and verify the result.
///
/// The backup is verified first so a damaged one is rejected before anything
/// is written, and the restored copy is always a real copy, never a link, so
/// it can be modified without touching the backup.
pub fn restore(backup: &Path, dest: &Path) -> Result<RestoreReport> {
    let before = verify_dir(backup)?;
    if !before.is_ok() {
        return Err(Error::corruption(format!(
            "backup {} failed verification: {}",
            backup.display(),
            before.errors.join("; ")
        )));
    }
    check_destination(dest)?;
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let partial = tmp_name(dest);
    let _ = fs::remove_dir_all(&partial);
    fs::create_dir(&partial)?;
    let result = (|| {
        let mut report = RestoreReport::default();
        for entry in fs::read_dir(backup)? {
            let entry = entry?;
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str == "LOCK" || name_str == BACKUP_INFO_NAME || name_str.ends_with(".tmp") {
                continue;
            }
            if entry.file_type()?.is_file() {
                report.bytes += fs::copy(entry.path(), partial.join(&name))?;
                if name_str.ends_with(".sst") {
                    report.tables += 1;
                }
            }
        }
        let after = verify_dir(&partial)?;
        if !after.is_ok() {
            return Err(Error::corruption(format!(
                "restored copy failed verification: {}",
                after.errors.join("; ")
            )));
        }
        sync_dir(&partial)?;
        Ok(report)
    })();
    match result {
        Ok(report) => {
            publish(&partial, dest)?;
            Ok(report)
        }
        Err(e) => {
            let _ = fs::remove_dir_all(&partial);
            Err(e)
        }
    }
}
