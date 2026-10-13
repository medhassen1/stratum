//! Point-in-time views of the database.
//!
//! A [`Snapshot`] is a frozen copy of the *structure* of the database, not of
//! its data: it holds a reference to the memtable as it was, plus a handle to
//! every table that was live. That is enough for snapshot isolation because
//! of three properties of the engine:
//!
//! * the memtable is copy-on-write: a writer that finds a snapshot still
//!   holding it clones it first, so the snapshot's copy never changes;
//! * tables are immutable once written;
//! * a table handle keeps its file open, so compaction deleting the file
//!   from the directory does not invalidate readers that already have it.
//!
//! The consequence is the retention rule: a version of a key stays readable
//! for exactly as long as some snapshot holds the table or memtable it lives
//! in. Compaction never needs to know about snapshots, and disk space is
//! reclaimed when the last snapshot that references a file is dropped.

use std::sync::Arc;

use crate::db::{lookup, sources_for, LiveTable};
use crate::error::{Error, Result};
use crate::iter::Scan;
use crate::memtable::MemTable;

/// A consistent, read-only view of the database at one moment.
///
/// Snapshots are cheap to take (a few reference-count bumps and one vector
/// of table handles), cheap to clone, and safe to send between threads.
#[derive(Clone, Debug)]
pub struct Snapshot {
    mem: Arc<MemTable>,
    tables: Arc<Vec<LiveTable>>,
    sequence: u64,
}

impl Snapshot {
    pub(crate) fn new(mem: Arc<MemTable>, tables: Vec<LiveTable>, sequence: u64) -> Snapshot {
        Snapshot {
            mem,
            tables: Arc::new(tables),
            sequence,
        }
    }

    /// The database's logical clock when this snapshot was taken. Writes with
    /// a higher sequence are invisible to it.
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Fetch `key` as of the snapshot.
    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        check_key(key)?;
        lookup(&self.mem, &self.tables, key)
    }

    /// True if `key` had a value when the snapshot was taken.
    pub fn contains(&self, key: &[u8]) -> Result<bool> {
        Ok(self.get(key)?.is_some())
    }

    /// Several lookups at once; the answers are mutually consistent.
    pub fn multi_get(&self, keys: &[&[u8]]) -> Result<Vec<Option<Vec<u8>>>> {
        keys.iter().map(|k| self.get(k)).collect()
    }

    /// Iterate entries with `start <= key < end` as of the snapshot.
    pub fn scan(&self, start: Option<&[u8]>, end: Option<&[u8]>) -> Result<Scan> {
        if let (Some(s), Some(e)) = (start, end) {
            if s > e {
                return Err(Error::invalid("scan start is after scan end"));
            }
        }
        Ok(Scan::new(sources_for(&self.mem, &self.tables, start, end)))
    }

    /// Iterate entries whose key starts with `prefix`.
    pub fn scan_prefix(&self, prefix: &[u8]) -> Result<Scan> {
        let end = crate::db::Db::prefix_end(prefix);
        self.scan(Some(prefix), end.as_deref())
    }

    /// Entries in `[start, end)` from largest key to smallest.
    pub fn scan_reverse(
        &self,
        start: Option<&[u8]>,
        end: Option<&[u8]>,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        self.scan(start, end)?.collect_reversed()
    }

    /// Every entry as of the snapshot, in key order.
    pub fn dump(&self) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        self.scan(None, None)?.collect_pairs()
    }

    /// Number of tables the snapshot is keeping alive.
    pub fn table_count(&self) -> usize {
        self.tables.len()
    }
}

fn check_key(key: &[u8]) -> Result<()> {
    if key.is_empty() {
        return Err(Error::invalid("key must not be empty"));
    }
    if key.len() > u16::MAX as usize {
        return Err(Error::invalid("key longer than 65535 bytes"));
    }
    Ok(())
}
