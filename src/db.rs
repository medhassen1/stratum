//! The public database handle.
//!
//! Writes are appended to the WAL and applied to the memtable. When the
//! memtable grows past `Options::memtable_bytes` it is written out as a new
//! SSTable and the WAL is reset. Reads consult the memtable first, then
//! SSTables from newest to oldest; the first table with an opinion wins.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use crate::batch::WriteBatch;
use crate::error::{Error, Result};
use crate::files::{list_sst_numbers, sst_path, wal_path};
use crate::lock::DirLock;
use crate::memtable::{Entry, MemTable};
use crate::options::Options;
use crate::sstable::{Table, TableBuilder};
use crate::wal::{self, Record, Writer};

/// Counters exposed through [`Db::stats`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub puts: u64,
    pub deletes: u64,
    pub gets: u64,
    pub flushes: u64,
    pub memtable_entries: usize,
    pub memtable_bytes: usize,
    pub wal_bytes: u64,
    pub num_tables: usize,
    pub table_bytes: u64,
    pub table_entries: u64,
    /// Records recovered from the WAL at the last open.
    pub recovered_records: usize,
    /// True if the WAL had a torn tail that was discarded at open.
    pub recovered_truncated: bool,
}

/// Description of one live SSTable, for tooling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableInfo {
    pub path: PathBuf,
    pub file_size: u64,
    pub num_entries: u64,
    pub num_blocks: usize,
    pub last_key: Option<Vec<u8>>,
}

impl std::fmt::Display for Stats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "puts:               {}", self.puts)?;
        writeln!(f, "deletes:            {}", self.deletes)?;
        writeln!(f, "gets:               {}", self.gets)?;
        writeln!(f, "flushes:            {}", self.flushes)?;
        writeln!(f, "memtable entries:   {}", self.memtable_entries)?;
        writeln!(f, "memtable bytes:     {}", self.memtable_bytes)?;
        writeln!(f, "wal bytes:          {}", self.wal_bytes)?;
        writeln!(f, "sstables:           {}", self.num_tables)?;
        writeln!(f, "sstable bytes:      {}", self.table_bytes)?;
        writeln!(f, "sstable entries:    {}", self.table_entries)?;
        writeln!(f, "recovered records:  {}", self.recovered_records)?;
        write!(f, "recovered torn wal: {}", self.recovered_truncated)
    }
}

#[derive(Debug)]
pub struct Db {
    dir: PathBuf,
    options: Options,
    wal: Writer,
    mem: MemTable,
    /// Oldest first.
    tables: Vec<Table>,
    next_file_number: u64,
    stats: Stats,
    /// Held for the lifetime of the handle; released on drop.
    _lock: DirLock,
}

impl Db {
    /// Open a database directory, recovering any unflushed writes from the WAL.
    pub fn open(dir: impl AsRef<Path>, options: Options) -> Result<Db> {
        let dir = dir.as_ref().to_path_buf();
        if !dir.exists() {
            if !options.create_if_missing {
                return Err(Error::invalid(format!("{} does not exist", dir.display())));
            }
            fs::create_dir_all(&dir)?;
        } else if !dir.is_dir() {
            return Err(Error::invalid(format!(
                "{} is not a directory",
                dir.display()
            )));
        }

        let lock = DirLock::acquire(&dir)?;
        let numbers = list_sst_numbers(&dir)?;
        let mut tables = Vec::with_capacity(numbers.len());
        for n in &numbers {
            tables.push(Table::open(sst_path(&dir, *n))?);
        }
        let next_file_number = numbers.last().map_or(1, |n| n + 1);

        let mut stats = Stats::default();
        let mut mem = MemTable::new();
        let wal_file = wal_path(&dir);
        if wal_file.exists() {
            let replay = wal::read_all(&wal_file)?;
            for record in &replay.records {
                match record {
                    Record::Put { key, value } => mem.put(key, value),
                    Record::Delete { key } => mem.delete(key),
                }
            }
            stats.recovered_records = replay.records.len();
            if let Some(at) = replay.truncated_at {
                // Drop the torn tail so future appends start on a clean boundary.
                OpenOptions::new()
                    .write(true)
                    .open(&wal_file)?
                    .set_len(at)?;
                stats.recovered_truncated = true;
            }
        }
        let wal = Writer::open(&wal_file, options.sync)?;

        let mut db = Db {
            dir,
            options,
            wal,
            mem,
            tables,
            next_file_number,
            stats,
            _lock: lock,
        };
        if db.mem.approximate_size() >= db.options.memtable_bytes {
            db.flush()?;
        }
        Ok(db)
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// The options this handle was opened with.
    pub fn options(&self) -> &Options {
        &self.options
    }

    /// Location of the current write-ahead log.
    pub fn wal_path(&self) -> PathBuf {
        wal_path(&self.dir)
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

    /// Store `value` under `key`, replacing any previous value.
    pub fn put(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        Self::check_key(key)?;
        self.wal.append(&Record::Put {
            key: key.to_vec(),
            value: value.to_vec(),
        })?;
        self.mem.put(key, value);
        self.stats.puts += 1;
        self.maybe_flush()
    }

    /// Remove `key`. Deleting an absent key is not an error.
    pub fn delete(&mut self, key: &[u8]) -> Result<()> {
        Self::check_key(key)?;
        self.wal.append(&Record::Delete { key: key.to_vec() })?;
        self.mem.delete(key);
        self.stats.deletes += 1;
        self.maybe_flush()
    }

    /// Apply every operation in `batch` atomically with respect to crashes.
    pub fn write(&mut self, batch: &WriteBatch) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        for record in batch.records() {
            Self::check_key(record.key())?;
        }
        self.wal.append_batch(batch.records())?;
        for record in batch.records() {
            match record {
                Record::Put { key, value } => {
                    self.mem.put(key, value);
                    self.stats.puts += 1;
                }
                Record::Delete { key } => {
                    self.mem.delete(key);
                    self.stats.deletes += 1;
                }
            }
        }
        self.maybe_flush()
    }

    /// Fetch the current value for `key`.
    pub fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        Self::check_key(key)?;
        self.stats.gets += 1;
        if let Some(entry) = self.mem.get(key) {
            return Ok(entry.value().map(|v| v.to_vec()));
        }
        for table in self.tables.iter_mut().rev() {
            if let Some(entry) = table.get(key)? {
                return Ok(match entry {
                    Entry::Value(v) => Some(v),
                    Entry::Tombstone => None,
                });
            }
        }
        Ok(None)
    }

    /// True if `key` currently has a value.
    pub fn contains(&mut self, key: &[u8]) -> Result<bool> {
        Ok(self.get(key)?.is_some())
    }

    fn maybe_flush(&mut self) -> Result<()> {
        if self.mem.approximate_size() >= self.options.memtable_bytes {
            self.flush()?;
        }
        Ok(())
    }

    /// Write the memtable to a new SSTable and reset the WAL.
    pub fn flush(&mut self) -> Result<()> {
        if self.mem.is_empty() {
            return Ok(());
        }
        let number = self.next_file_number;
        let path = sst_path(&self.dir, number);
        let mut builder = TableBuilder::create(&path, self.options.table.clone())?;
        for (key, entry) in self.mem.iter() {
            if let Err(e) = builder.add(key, entry) {
                builder.abandon();
                return Err(e);
            }
        }
        if let Err(e) = builder.finish() {
            let _ = fs::remove_file(&path);
            return Err(e);
        }
        let table = Table::open(&path)?;
        self.tables.push(table);
        self.next_file_number = number + 1;
        self.mem.clear();
        self.reset_wal()?;
        self.stats.flushes += 1;
        Ok(())
    }

    fn reset_wal(&mut self) -> Result<()> {
        let path = wal_path(&self.dir);
        // The table holding this data is already synced, so losing the log is safe.
        fs::remove_file(&path)?;
        self.wal = Writer::open(&path, self.options.sync)?;
        Ok(())
    }

    /// Force buffered log writes to disk regardless of the configured sync mode.
    pub fn sync(&mut self) -> Result<()> {
        self.wal.sync()
    }

    /// Every live key and value in key order. Loads everything into memory,
    /// so it is meant for tooling and small databases.
    pub fn dump(&mut self) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let mut merged: std::collections::BTreeMap<Vec<u8>, Entry> =
            std::collections::BTreeMap::new();
        for table in self.tables.iter_mut() {
            for (k, e) in table.scan()? {
                merged.insert(k, e);
            }
        }
        for (k, e) in self.mem.iter() {
            merged.insert(k.to_vec(), e.clone());
        }
        Ok(merged
            .into_iter()
            .filter_map(|(k, e)| match e {
                Entry::Value(v) => Some((k, v)),
                Entry::Tombstone => None,
            })
            .collect())
    }

    /// Live SSTables, oldest first.
    pub fn tables(&self) -> Vec<TableInfo> {
        self.tables
            .iter()
            .map(|t| TableInfo {
                path: t.path().to_path_buf(),
                file_size: t.file_size(),
                num_entries: t.num_entries(),
                num_blocks: t.num_blocks(),
                last_key: t.last_key().map(|k| k.to_vec()),
            })
            .collect()
    }

    /// Number of live keys. Walks everything, so it is O(n).
    pub fn len(&mut self) -> Result<usize> {
        Ok(self.dump()?.len())
    }

    /// True when no live keys exist.
    pub fn is_empty(&mut self) -> Result<bool> {
        Ok(self.len()? == 0)
    }

    /// Snapshot of counters and sizes.
    pub fn stats(&self) -> Stats {
        let mut s = self.stats.clone();
        s.memtable_entries = self.mem.len();
        s.memtable_bytes = self.mem.approximate_size();
        s.wal_bytes = self.wal.len();
        s.num_tables = self.tables.len();
        s.table_bytes = self.tables.iter().map(|t| t.file_size()).sum();
        s.table_entries = self.tables.iter().map(|t| t.num_entries()).sum();
        s
    }

    /// Flush buffered writes; called automatically on drop.
    pub fn close(mut self) -> Result<()> {
        self.wal.flush()
    }
}
