//! The public database handle.
//!
//! Writes are appended to the WAL and applied to the memtable. When the
//! memtable grows past `Options::memtable_bytes` it is written out as a new
//! SSTable and the WAL is reset. Reads consult the memtable first, then
//! SSTables from newest to oldest; the first table with an opinion wins.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use crate::batch::WriteBatch;
use crate::cache::{BlockCache, CacheStats};
use crate::compaction::{self, Task};
use crate::error::{Error, Result};
use crate::files::{list_sst_numbers, sst_path, wal_path};
use crate::iter::{source_from_vec, MergeIter, Scan, Source};
use crate::lock::DirLock;
use crate::manifest::{Manifest, TableMeta, VersionEdit, MANIFEST_TMP_NAME};
use crate::memtable::{Entry, MemTable};
use crate::metrics::{Metrics, MetricsSnapshot};
use crate::options::Options;
use crate::snapshot::Snapshot;
use crate::sstable::{Table, TableBuilder, TableOptions};
use crate::trace::Event;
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
    /// Tables found on disk but absent from the manifest, deleted at open.
    pub orphans_removed: usize,
    /// Leftover `.tmp` files deleted at open.
    pub temp_files_removed: usize,
    /// True if this open created the manifest for a pre-manifest database.
    pub migrated_manifest: bool,
    /// Number of manifest rewrites so far, across the life of the directory.
    pub manifest_generation: u64,
    /// Compactions completed since this handle was opened.
    pub compactions: u64,
    /// Bytes written to new tables by those compactions.
    pub compaction_bytes_written: u64,
    /// Entries discarded by compactions (shadowed versions and dead tombstones).
    pub compaction_entries_dropped: u64,
    /// Live tables at each level, starting from level 0.
    pub tables_per_level: Vec<usize>,
    /// Logical clock: mutations applied since this handle was opened.
    pub sequence: u64,
    /// Memtable flushes done by a background thread.
    pub background_flushes: u64,
    /// Compactions done by a background thread.
    pub background_compactions: u64,
    /// Block cache lookups that were served from memory.
    pub cache_hits: u64,
    /// Block cache lookups that went to disk.
    pub cache_misses: u64,
    /// Bytes of decoded blocks currently cached.
    pub cache_bytes: usize,
    /// Latency histograms and I/O counters; see [`crate::metrics`].
    pub metrics: MetricsSnapshot,
}

/// Description of one live SSTable, for tooling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableInfo {
    pub number: u64,
    pub level: u32,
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
        writeln!(f, "recovered torn wal: {}", self.recovered_truncated)?;
        writeln!(f, "manifest generation:{:>3}", self.manifest_generation)?;
        writeln!(f, "orphans removed:    {}", self.orphans_removed)?;
        writeln!(f, "compactions:        {}", self.compactions)?;
        writeln!(f, "compacted bytes:    {}", self.compaction_bytes_written)?;
        writeln!(f, "entries dropped:    {}", self.compaction_entries_dropped)?;
        writeln!(f, "tables per level:   {:?}", self.tables_per_level)?;
        writeln!(f, "sequence:           {}", self.sequence)?;
        writeln!(
            f,
            "background work:    {} flushes, {} compactions",
            self.background_flushes, self.background_compactions
        )?;
        let lookups = self.cache_hits + self.cache_misses;
        let hit_rate = if lookups == 0 {
            0.0
        } else {
            self.cache_hits as f64 * 100.0 / lookups as f64
        };
        writeln!(
            f,
            "block cache:        {} hits, {} misses ({hit_rate:.1}% hit rate), {} bytes",
            self.cache_hits, self.cache_misses, self.cache_bytes
        )?;
        let m = &self.metrics;
        writeln!(f, "put latency:        {}", m.put)?;
        writeln!(f, "get latency:        {}", m.get)?;
        writeln!(f, "delete latency:     {}", m.delete)?;
        writeln!(f, "batch latency:      {}", m.write_batch)?;
        writeln!(f, "flush latency:      {}", m.flush)?;
        writeln!(f, "compaction latency: {}", m.compaction)?;
        writeln!(f, "bytes flushed:      {}", m.bytes_flushed)?;
        writeln!(f, "compaction read:    {} bytes", m.compaction_bytes_read)?;
        writeln!(
            f,
            "compaction written: {} bytes",
            m.compaction_bytes_written
        )?;
        write!(f, "write amplification:{:>6.2}", m.write_amplification())
    }
}

/// What one compaction did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompactionReport {
    pub input_level: u32,
    pub output_level: u32,
    pub tables_in: usize,
    pub tables_out: usize,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub entries_in: u64,
    pub entries_out: u64,
    /// True if tombstones were discarded because nothing deeper could hold older versions.
    pub dropped_tombstones: bool,
}

/// A table that is part of the current version, with its manifest record.
#[derive(Clone, Debug)]
pub(crate) struct LiveTable {
    pub(crate) meta: TableMeta,
    pub(crate) table: Table,
}

/// Where and how a merge writes its output tables.
#[derive(Clone, Debug)]
pub(crate) struct MergeContext {
    dir: PathBuf,
    table: TableOptions,
    target_bytes: u64,
    numbers: Arc<AtomicU64>,
}

/// A planned compaction that no longer needs the database: it owns handles to
/// its input tables, so it can run while writers and readers carry on.
#[derive(Debug)]
pub(crate) struct CompactionJob {
    task: Task,
    /// In the precedence order of `task.all_tables()`; earlier wins.
    tables: Vec<Table>,
    drop_tombstones: bool,
    ctx: MergeContext,
    /// When planning finished, so the whole job's duration can be reported.
    started: Instant,
}

/// The files a job produced, ready to be installed.
#[derive(Debug)]
pub(crate) struct CompactionOutput {
    written: Vec<(u64, crate::sstable::TableSummary)>,
    bytes_in: u64,
    entries_in: u64,
}

impl CompactionJob {
    /// Merge the input tables into new files. On failure every file this call
    /// created is removed again.
    pub(crate) fn run(&self) -> Result<CompactionOutput> {
        let mut sources: Vec<Source> = Vec::with_capacity(self.tables.len());
        let (mut bytes_in, mut entries_in) = (0, 0);
        for table in &self.tables {
            bytes_in += table.file_size();
            entries_in += table.num_entries();
            sources.push(Box::new(table.iter(None, None)));
        }
        let mut written = Vec::new();
        if let Err(e) = merge_into_tables(
            &self.ctx,
            MergeIter::new(sources),
            self.drop_tombstones,
            &mut written,
        ) {
            for (number, _) in &written {
                let _ = fs::remove_file(sst_path(&self.ctx.dir, *number));
            }
            return Err(e);
        }
        Ok(CompactionOutput {
            written,
            bytes_in,
            entries_in,
        })
    }
}

/// Stream `merged` into one or more new tables, splitting at the target size.
fn merge_into_tables(
    ctx: &MergeContext,
    merged: MergeIter,
    drop_tombstones: bool,
    written: &mut Vec<(u64, crate::sstable::TableSummary)>,
) -> Result<()> {
    let mut current: Option<(u64, TableBuilder)> = None;
    for item in merged {
        let (key, entry) = item?;
        if drop_tombstones && entry.is_tombstone() {
            continue;
        }
        if current.is_none() {
            let number = ctx.numbers.fetch_add(1, Ordering::SeqCst);
            let builder = TableBuilder::create(sst_path(&ctx.dir, number), ctx.table.clone())?;
            current = Some((number, builder));
        }
        let (number, builder) = current.as_mut().expect("builder was just created");
        if let Err(e) = builder.add(&key, &entry) {
            let _ = fs::remove_file(sst_path(&ctx.dir, *number));
            return Err(e);
        }
        if builder.size_estimate() >= ctx.target_bytes {
            let (number, builder) = current.take().expect("builder is open");
            written.push((number, builder.finish()?));
        }
    }
    if let Some((number, builder)) = current {
        written.push((number, builder.finish()?));
    }
    Ok(())
}

#[derive(Debug)]
pub struct Db {
    dir: PathBuf,
    options: Options,
    wal: Writer,
    /// Shared with snapshots; writers copy it first if a snapshot still holds it.
    mem: Arc<MemTable>,
    manifest: Manifest,
    /// Next unused table file number; atomic so merges can name files off-lock.
    file_numbers: Arc<AtomicU64>,
    /// Newest first: level 0 by descending number, then each deeper level by key range.
    tables: Vec<LiveTable>,
    cache: BlockCache,
    stats: Stats,
    /// Point lookups served; atomic so reads need only a shared reference.
    gets: AtomicU64,
    metrics: Arc<Metrics>,
    /// Counts every put and delete applied since open; snapshots record it.
    sequence: u64,
    /// When set, a background worker owns flushing and compaction: writes
    /// never flush or compact inline.
    background: bool,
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
        let mut stats = Stats {
            temp_files_removed: remove_temp_files(&dir)?,
            ..Stats::default()
        };
        let cache = BlockCache::new(options.block_cache_bytes);
        let (manifest, tables) = load_version(&dir, &cache, &mut stats)?;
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

        let file_numbers = Arc::new(AtomicU64::new(manifest.next_file_number));
        let mut db = Db {
            dir,
            options,
            wal,
            mem: Arc::new(mem),
            manifest,
            file_numbers,
            tables,
            cache,
            stats,
            gets: AtomicU64::new(0),
            metrics: Arc::new(Metrics::default()),
            sequence: 0,
            background: false,
            _lock: lock,
        };
        db.emit(Event::Opened {
            path: db.dir.clone(),
            tables: db.tables.len(),
            recovered_records: db.stats.recovered_records,
            torn_wal: db.stats.recovered_truncated,
            orphans_removed: db.stats.orphans_removed,
        });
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

    /// The logical clock: how many puts and deletes this handle has applied.
    /// It starts at zero on every open, so it orders operations within one
    /// session, not across restarts.
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// True when the memtable has reached its flush threshold.
    pub(crate) fn needs_flush(&self) -> bool {
        self.mem.approximate_size() >= self.options.memtable_bytes
    }

    /// Bytes buffered in the memtable.
    pub(crate) fn memtable_bytes(&self) -> usize {
        self.mem.approximate_size()
    }

    /// Hand flushing and compaction to a background worker (or take them back).
    pub(crate) fn set_background(&mut self, on: bool) {
        self.background = on;
    }

    pub(crate) fn note_background_flush(&mut self) {
        self.stats.background_flushes += 1;
    }

    pub(crate) fn note_background_compaction(&mut self) {
        self.stats.background_compactions += 1;
    }

    /// Freeze the current state for repeatable reads. Later writes, flushes
    /// and compactions do not change what the snapshot sees.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot::new(Arc::clone(&self.mem), self.tables.clone(), self.sequence)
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
        let started = Instant::now();
        Self::check_key(key)?;
        self.wal.append(&Record::Put {
            key: key.to_vec(),
            value: value.to_vec(),
        })?;
        self.mem_mut().put(key, value);
        self.stats.puts += 1;
        self.sequence += 1;
        let result = self.maybe_flush();
        self.metrics.put.record(started.elapsed());
        result
    }

    /// Remove `key`. Deleting an absent key is not an error.
    pub fn delete(&mut self, key: &[u8]) -> Result<()> {
        let started = Instant::now();
        Self::check_key(key)?;
        self.wal.append(&Record::Delete { key: key.to_vec() })?;
        self.mem_mut().delete(key);
        self.stats.deletes += 1;
        self.sequence += 1;
        let result = self.maybe_flush();
        self.metrics.delete.record(started.elapsed());
        result
    }

    /// Apply every operation in `batch` atomically with respect to crashes.
    pub fn write(&mut self, batch: &WriteBatch) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let started = Instant::now();
        for record in batch.records() {
            Self::check_key(record.key())?;
        }
        self.wal.append_batch(batch.records())?;
        for record in batch.records() {
            match record {
                Record::Put { key, value } => {
                    self.mem_mut().put(key, value);
                    self.stats.puts += 1;
                }
                Record::Delete { key } => {
                    self.mem_mut().delete(key);
                    self.stats.deletes += 1;
                }
            }
            self.sequence += 1;
        }
        let result = self.maybe_flush();
        self.metrics.write_batch.record(started.elapsed());
        result
    }

    fn mem_mut(&mut self) -> &mut MemTable {
        Arc::make_mut(&mut self.mem)
    }

    /// Fetch the current value for `key`.
    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        Self::check_key(key)?;
        let started = Instant::now();
        self.gets.fetch_add(1, Ordering::Relaxed);
        let found = lookup(&self.mem, &self.tables, key);
        self.metrics.get.record(started.elapsed());
        found
    }

    /// True if `key` currently has a value.
    pub fn contains(&self, key: &[u8]) -> Result<bool> {
        Ok(self.get(key)?.is_some())
    }

    fn maybe_flush(&mut self) -> Result<()> {
        if !self.background && self.needs_flush() {
            self.flush()?;
        }
        Ok(())
    }

    /// Write the memtable to a new level 0 SSTable, record it in the manifest
    /// and reset the WAL.
    pub fn flush(&mut self) -> Result<()> {
        if self.mem.is_empty() {
            return Ok(());
        }
        let started = Instant::now();
        let number = self.alloc_file_number();
        let path = sst_path(&self.dir, number);
        let mut builder = TableBuilder::create(&path, self.options.table.clone())?;
        for (key, entry) in self.mem.iter() {
            if let Err(e) = builder.add(key, entry) {
                builder.abandon();
                return Err(e);
            }
        }
        let summary = match builder.finish() {
            Ok(summary) => summary,
            Err(e) => {
                let _ = fs::remove_file(&path);
                return Err(e);
            }
        };
        let meta = TableMeta {
            number,
            level: 0,
            file_size: summary.file_size,
            num_entries: summary.num_entries,
            smallest: summary.first_key.clone().unwrap_or_default(),
            largest: summary.last_key.clone().unwrap_or_default(),
        };
        let table = Table::open_with(&path, number, Some(self.cache.clone()))?;
        self.commit(&VersionEdit {
            added: vec![meta.clone()],
            removed: vec![],
        })?;
        self.tables.push(LiveTable { meta, table });
        self.sort_tables();
        self.mem = Arc::new(MemTable::new());
        self.reset_wal()?;
        self.stats.flushes += 1;
        let elapsed = started.elapsed();
        self.metrics.flush.record(elapsed);
        Metrics::add(&self.metrics.bytes_flushed, summary.file_size);
        self.emit(Event::Flushed {
            table: number,
            entries: summary.num_entries,
            bytes: summary.file_size,
            micros: elapsed.as_micros() as u64,
        });
        if !self.background {
            self.maybe_compact()?;
        }
        Ok(())
    }

    /// Reserve a table file number. Numbers are never reused, even if the
    /// file that used one is abandoned.
    fn alloc_file_number(&self) -> u64 {
        self.file_numbers.fetch_add(1, Ordering::SeqCst)
    }

    /// Persist `edit` to the manifest. In-memory state changes only if the save succeeds.
    fn commit(&mut self, edit: &VersionEdit) -> Result<()> {
        let mut next = self.manifest.clone();
        next.apply(edit)?;
        next.next_file_number = next
            .next_file_number
            .max(self.file_numbers.load(Ordering::SeqCst));
        next.save(&self.dir)?;
        self.manifest = next;
        Ok(())
    }

    /// Restore the newest-first order that reads rely on.
    fn sort_tables(&mut self) {
        sort_live(&mut self.tables);
    }

    fn reset_wal(&mut self) -> Result<()> {
        let path = wal_path(&self.dir);
        // The table holding this data is already synced, so losing the log is safe.
        fs::remove_file(&path)?;
        self.wal = Writer::open(&path, self.options.sync)?;
        Ok(())
    }

    /// Hand buffered log writes to the operating system without forcing them
    /// to disk. They then survive the process dying, though not power loss.
    pub fn flush_log(&mut self) -> Result<()> {
        self.wal.flush()
    }

    /// Write a consistent copy of the database to `dest`, which must not exist
    /// or be an empty directory. Tables are hard-linked where possible, so a
    /// backup is cheap and the result opens like any database. See
    /// [`crate::backup`].
    pub fn backup(&mut self, dest: impl AsRef<Path>) -> Result<crate::backup::BackupReport> {
        self.wal.sync()?;
        let report =
            crate::backup::create(&self.dir, &self.manifest, self.sequence, dest.as_ref())?;
        self.emit(Event::BackedUp {
            dest: dest.as_ref().to_path_buf(),
            tables: report.tables,
        });
        Ok(report)
    }

    /// Force buffered log writes to disk regardless of the configured sync mode.
    pub fn sync(&mut self) -> Result<()> {
        self.wal.sync()
    }

    /// Every live key and value in key order. Loads everything into memory,
    /// so it is meant for tooling and small databases.
    pub fn dump(&self) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        self.scan(None, None)?.collect_pairs()
    }

    /// Live SSTables, oldest first.
    pub fn tables(&self) -> Vec<TableInfo> {
        let mut infos: Vec<TableInfo> = self
            .tables
            .iter()
            .map(|l| TableInfo {
                number: l.meta.number,
                level: l.meta.level,
                path: l.table.path().to_path_buf(),
                file_size: l.table.file_size(),
                num_entries: l.table.num_entries(),
                num_blocks: l.table.num_blocks(),
                last_key: l.table.last_key().map(|k| k.to_vec()),
            })
            .collect();
        infos.sort_by_key(|i| (i.level, i.number));
        infos
    }

    /// Number of live keys. Walks everything, so it is O(n).
    pub fn len(&self) -> Result<usize> {
        Ok(self.dump()?.len())
    }

    /// True when no live keys exist.
    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.len()? == 0)
    }

    /// Snapshot of counters and sizes.
    pub fn stats(&self) -> Stats {
        let mut s = self.stats.clone();
        s.gets = self.gets.load(Ordering::Relaxed);
        s.memtable_entries = self.mem.len();
        s.memtable_bytes = self.mem.approximate_size();
        s.wal_bytes = self.wal.len();
        s.num_tables = self.tables.len();
        s.table_bytes = self.tables.iter().map(|t| t.table.file_size()).sum();
        s.table_entries = self.tables.iter().map(|t| t.table.num_entries()).sum();
        s.manifest_generation = self.manifest.generation;
        s.sequence = self.sequence;
        let levels = self.manifest.max_level() as usize + 1;
        s.tables_per_level = (0..levels as u32)
            .map(|l| self.manifest.level_tables(l).len())
            .collect();
        let cache = self.cache.stats();
        s.cache_hits = cache.hits;
        s.cache_misses = cache.misses;
        s.cache_bytes = cache.used_bytes;
        s.metrics = self.metrics.snapshot();
        s
    }

    /// Tell the installed tracer, if any, about `event`.
    pub(crate) fn emit(&self, event: Event) {
        if let Some(tracer) = &self.options.tracer {
            tracer.event(&event);
        }
    }

    /// The live metrics, shared with background threads.
    pub fn metrics(&self) -> Arc<Metrics> {
        Arc::clone(&self.metrics)
    }

    /// Iterate live entries with `start <= key < end` in key order. `None`
    /// leaves that side of the range open. The returned scan is independent of
    /// the database handle: it sees the data as of this call.
    pub fn scan(&self, start: Option<&[u8]>, end: Option<&[u8]>) -> Result<Scan> {
        if let (Some(s), Some(e)) = (start, end) {
            if s > e {
                return Err(Error::invalid("scan start is after scan end"));
            }
        }
        Ok(Scan::new(sources_for(&self.mem, &self.tables, start, end)))
    }

    /// Smallest key greater than every key starting with `prefix`, or `None`
    /// when the prefix is all `0xFF` bytes (no upper bound exists).
    pub fn prefix_end(prefix: &[u8]) -> Option<Vec<u8>> {
        let mut end = prefix.to_vec();
        while let Some(last) = end.pop() {
            if last < 0xFF {
                end.push(last + 1);
                return Some(end);
            }
        }
        None
    }

    /// Iterate live entries whose key starts with `prefix`.
    pub fn scan_prefix(&self, prefix: &[u8]) -> Result<Scan> {
        let end = Self::prefix_end(prefix);
        self.scan(Some(prefix), end.as_deref())
    }

    /// Live entries in `[start, end)` from largest key to smallest. Collects
    /// the whole range into memory first, so bound the range when it is large.
    pub fn scan_reverse(
        &self,
        start: Option<&[u8]>,
        end: Option<&[u8]>,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        self.scan(start, end)?.collect_reversed()
    }

    /// Block cache occupancy and hit rate.
    pub fn cache_stats(&self) -> CacheStats {
        self.cache.stats()
    }

    /// Drop every cached block, e.g. to measure cold reads.
    pub fn clear_cache(&self) {
        self.cache.clear();
    }

    /// The current manifest: which tables are live, at which level.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn live_table(&self, number: u64) -> Result<&LiveTable> {
        self.tables
            .iter()
            .find(|l| l.meta.number == number)
            .ok_or_else(|| Error::corruption(format!("table {number} is in a task but not live")))
    }

    /// What a merge needs to name and size its output files.
    fn merge_context(&self) -> MergeContext {
        MergeContext {
            dir: self.dir.clone(),
            table: self.options.table.clone(),
            target_bytes: self.options.target_table_bytes,
            numbers: Arc::clone(&self.file_numbers),
        }
    }

    /// Capture everything needed to run `task` without touching the database:
    /// handles to the input tables and the output settings. The result can be
    /// run on any thread while the database keeps serving reads and writes.
    pub(crate) fn prepare_compaction(&self, task: Task) -> Result<CompactionJob> {
        let Some((lo, hi)) = task.key_range() else {
            return Err(Error::invalid("compaction task has no tables"));
        };
        let drop_tombstones =
            compaction::is_bottommost(&self.manifest, task.output_level, &lo, &hi);
        let mut tables = Vec::new();
        for meta in task.all_tables() {
            tables.push(self.live_table(meta.number)?.table.clone());
        }
        Ok(CompactionJob {
            task,
            tables,
            drop_tombstones,
            ctx: self.merge_context(),
            started: Instant::now(),
        })
    }

    /// Ask the planner for the next compaction and prepare it.
    pub(crate) fn plan_compaction(&self) -> Result<Option<CompactionJob>> {
        match compaction::pick(&self.manifest, &self.options) {
            Some(task) => self.prepare_compaction(task).map(Some),
            None => Ok(None),
        }
    }

    /// Swap the tables of a finished job into the live set.
    ///
    /// Safe ordering: the new files are fully written and synced before this
    /// is called; here the manifest swaps old for new atomically, and only
    /// afterwards are the old files deleted. A crash at any point leaves either
    /// the old version or the new one live, plus at worst orphan files that the
    /// next open removes. Snapshots that still hold the old tables keep their
    /// open files, so deleting them from the directory is harmless.
    pub(crate) fn install_compaction(
        &mut self,
        job: &CompactionJob,
        output: CompactionOutput,
    ) -> Result<CompactionReport> {
        let task = &job.task;
        let mut report = CompactionReport {
            input_level: task.level,
            output_level: task.output_level,
            tables_in: job.tables.len(),
            bytes_in: output.bytes_in,
            entries_in: output.entries_in,
            dropped_tombstones: job.drop_tombstones,
            ..CompactionReport::default()
        };
        let discard = |written: &[(u64, crate::sstable::TableSummary)], dir: &Path| {
            for (number, _) in written {
                let _ = fs::remove_file(sst_path(dir, *number));
            }
        };

        let mut added = Vec::with_capacity(output.written.len());
        let mut fresh = Vec::with_capacity(output.written.len());
        for (number, summary) in &output.written {
            let meta = TableMeta {
                number: *number,
                level: task.output_level,
                file_size: summary.file_size,
                num_entries: summary.num_entries,
                smallest: summary.first_key.clone().unwrap_or_default(),
                largest: summary.last_key.clone().unwrap_or_default(),
            };
            let table = match Table::open_with(&summary.path, *number, Some(self.cache.clone())) {
                Ok(t) => t,
                Err(e) => {
                    discard(&output.written, &self.dir);
                    return Err(e);
                }
            };
            report.bytes_out += summary.file_size;
            report.entries_out += summary.num_entries;
            added.push(meta.clone());
            fresh.push(LiveTable { meta, table });
        }
        report.tables_out = fresh.len();

        let obsolete = task.obsolete_numbers();
        if let Err(e) = self.commit(&VersionEdit {
            added,
            removed: obsolete.clone(),
        }) {
            discard(&output.written, &self.dir);
            return Err(e);
        }
        self.tables.retain(|l| !obsolete.contains(&l.meta.number));
        self.tables.extend(fresh);
        self.sort_tables();
        for number in &obsolete {
            self.cache.evict_table(*number);
            match fs::remove_file(sst_path(&self.dir, *number)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }

        self.stats.compactions += 1;
        self.stats.compaction_bytes_written += report.bytes_out;
        self.stats.compaction_entries_dropped += report.entries_in - report.entries_out;
        let elapsed = job.started.elapsed();
        self.metrics.compaction.record(elapsed);
        Metrics::add(&self.metrics.compaction_bytes_read, report.bytes_in);
        Metrics::add(&self.metrics.compaction_bytes_written, report.bytes_out);
        self.emit(Event::Compacted {
            input_level: report.input_level,
            output_level: report.output_level,
            tables_in: report.tables_in,
            tables_out: report.tables_out,
            bytes_in: report.bytes_in,
            bytes_out: report.bytes_out,
            micros: elapsed.as_micros() as u64,
        });
        Ok(report)
    }

    /// Merge the tables of `task` into new tables at its output level, all
    /// while holding the database exclusively.
    fn run_compaction(&mut self, task: Task) -> Result<CompactionReport> {
        let job = self.prepare_compaction(task)?;
        let output = job.run()?;
        self.install_compaction(&job, output)
    }

    /// Run compactions until the planner has nothing left to do (bounded, so
    /// a misconfiguration cannot loop forever). Returns how many ran.
    fn maybe_compact(&mut self) -> Result<usize> {
        let mut ran = 0;
        while ran < 64 {
            let Some(job) = self.plan_compaction()? else {
                break;
            };
            let output = job.run()?;
            self.install_compaction(&job, output)?;
            ran += 1;
        }
        Ok(ran)
    }

    /// Run any compactions the size and count thresholds call for.
    /// Returns how many ran. Flushes call this automatically unless
    /// `Options::l0_compaction_trigger` is 0.
    pub fn compact(&mut self) -> Result<usize> {
        self.maybe_compact()
    }

    /// Flush the memtable, then merge every table into the bottom level,
    /// discarding shadowed versions and tombstones. `None` if the database
    /// has no tables.
    pub fn compact_all(&mut self) -> Result<Option<CompactionReport>> {
        self.flush()?;
        let Some(task) = compaction::pick_full(&self.manifest, &self.options) else {
            return Ok(None);
        };
        // A lone table already at the bottom needs no rewrite.
        if task.inputs.is_empty() && task.overlaps.len() == 1 {
            return Ok(None);
        }
        self.run_compaction(task).map(Some)
    }

    /// Flush buffered writes; called automatically on drop.
    pub fn close(mut self) -> Result<()> {
        self.wal.flush()
    }
}

/// Point lookup over a memtable and a newest-first table list.
///
/// The memtable is authoritative when it has an entry (value or tombstone);
/// otherwise tables are consulted newest first, and deeper levels, which hold
/// one sorted run, are skipped when their key range cannot contain `key`.
pub(crate) fn lookup(mem: &MemTable, tables: &[LiveTable], key: &[u8]) -> Result<Option<Vec<u8>>> {
    if let Some(entry) = mem.get(key) {
        return Ok(entry.value().map(|v| v.to_vec()));
    }
    for live in tables {
        if live.meta.level > 0 && !live.meta.covers(key) {
            continue;
        }
        if let Some(entry) = live.table.get(key)? {
            return Ok(match entry {
                Entry::Value(v) => Some(v),
                Entry::Tombstone => None,
            });
        }
    }
    Ok(None)
}

/// Every source for a range scan, newest first: a copy of the memtable's
/// slice of the range (so the scan does not borrow the database), then each
/// table whose key range can intersect the request.
pub(crate) fn sources_for(
    mem: &MemTable,
    tables: &[LiveTable],
    start: Option<&[u8]>,
    end: Option<&[u8]>,
) -> Vec<Source> {
    let mut sources: Vec<Source> = Vec::with_capacity(tables.len() + 1);
    let copy: Vec<(Vec<u8>, Entry)> = mem
        .range(start, end)
        .map(|(k, e)| (k.to_vec(), e.clone()))
        .collect();
    sources.push(source_from_vec(copy));
    for live in tables {
        if start.is_some_and(|s| live.meta.largest.as_slice() < s) {
            continue;
        }
        if end.is_some_and(|e| live.meta.smallest.as_slice() >= e) {
            continue;
        }
        sources.push(Box::new(live.table.iter(start, end)));
    }
    sources
}

/// Order tables the way reads need them: level 0 newest first, then deeper levels by range.
fn sort_live(tables: &mut [LiveTable]) {
    tables.sort_by(|a, b| {
        a.meta.level.cmp(&b.meta.level).then_with(|| {
            if a.meta.level == 0 {
                b.meta.number.cmp(&a.meta.number)
            } else {
                a.meta.smallest.cmp(&b.meta.smallest)
            }
        })
    });
}

/// Delete leftovers of interrupted atomic writes (`*.tmp`).
fn remove_temp_files(dir: &Path) -> Result<usize> {
    let mut removed = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.ends_with(".tmp") || name == MANIFEST_TMP_NAME {
            fs::remove_file(entry.path())?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Work out which tables are live: from the manifest if there is one,
/// otherwise by adopting every `*.sst` file as level 0 and writing a manifest.
fn load_version(
    dir: &Path,
    cache: &BlockCache,
    stats: &mut Stats,
) -> Result<(Manifest, Vec<LiveTable>)> {
    let on_disk = list_sst_numbers(dir)?;
    let mut tables = Vec::new();
    let manifest = match Manifest::load(dir)? {
        Some(mut manifest) => {
            for meta in &manifest.tables {
                let path = sst_path(dir, meta.number);
                if !path.exists() {
                    return Err(Error::corruption(format!(
                        "manifest lists table {} but {} is missing",
                        meta.number,
                        path.display()
                    )));
                }
                let table = Table::open_with(&path, meta.number, Some(cache.clone()))?;
                tables.push(LiveTable {
                    meta: meta.clone(),
                    table,
                });
            }
            for n in &on_disk {
                if manifest.table(*n).is_none() {
                    fs::remove_file(sst_path(dir, *n))?;
                    stats.orphans_removed += 1;
                }
            }
            if let Some(max) = on_disk.last() {
                manifest.next_file_number = manifest.next_file_number.max(max + 1);
            }
            manifest
        }
        None => {
            let mut manifest = Manifest::new();
            for n in &on_disk {
                let path = sst_path(dir, *n);
                let table = Table::open_with(&path, *n, Some(cache.clone()))?;
                let (Some(first), Some(last)) =
                    (table.first_key()?, table.last_key().map(|k| k.to_vec()))
                else {
                    // An empty table carries no data; drop it rather than adopt it.
                    fs::remove_file(&path)?;
                    stats.orphans_removed += 1;
                    continue;
                };
                let meta = TableMeta {
                    number: *n,
                    level: 0,
                    file_size: table.file_size(),
                    num_entries: table.num_entries(),
                    smallest: first,
                    largest: last,
                };
                manifest.tables.push(meta.clone());
                tables.push(LiveTable { meta, table });
            }
            manifest.next_file_number = on_disk.last().map_or(1, |n| n + 1);
            manifest.save(dir)?;
            stats.migrated_manifest = true;
            manifest
        }
    };
    sort_live(&mut tables);
    Ok((manifest, tables))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("stratum-db-{}-{}", std::process::id(), name));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn manual() -> Options {
        Options::new().l0_compaction_trigger(2)
    }

    fn fill(db: &mut Db, round: u8) {
        for i in 0..30u8 {
            db.put(&[b'k', i], &[round]).unwrap();
        }
        db.flush().unwrap();
    }

    #[test]
    fn plan_is_none_below_the_trigger() {
        let mut db = Db::open(temp_dir("plan-none"), manual()).unwrap();
        fill(&mut db, 0);
        assert!(db.plan_compaction().unwrap().is_none());
    }

    #[test]
    fn phases_produce_the_same_result_as_a_synchronous_compaction() {
        let mut db = Db::open(temp_dir("phases"), Options::new().l0_compaction_trigger(0)).unwrap();
        fill(&mut db, 0);
        fill(&mut db, 1);
        db.options.l0_compaction_trigger = 2;
        let job = db
            .plan_compaction()
            .unwrap()
            .expect("two L0 tables trigger a job");
        let output = job.run().unwrap();
        let report = db.install_compaction(&job, output).unwrap();
        assert_eq!(
            (report.tables_in, report.input_level, report.output_level),
            (2, 0, 1)
        );
        assert_eq!(report.entries_in, 60);
        assert_eq!(report.entries_out, 30);
        assert_eq!(db.stats().tables_per_level, vec![0, 1]);
        for i in 0..30u8 {
            assert_eq!(db.get(&[b'k', i]).unwrap(), Some(vec![1u8]));
        }
    }

    #[test]
    fn a_flush_between_planning_and_installing_survives() {
        let mut db = Db::open(
            temp_dir("interleave"),
            Options::new().l0_compaction_trigger(0),
        )
        .unwrap();
        fill(&mut db, 0);
        fill(&mut db, 1);
        db.options.l0_compaction_trigger = 2;
        let job = db.plan_compaction().unwrap().unwrap();
        let output = job.run().unwrap();

        // New data lands after the plan was made but before it is installed.
        for i in 0..30u8 {
            db.put(&[b'k', i], &[9u8]).unwrap();
        }
        db.options.l0_compaction_trigger = 0;
        db.flush().unwrap();
        db.install_compaction(&job, output).unwrap();

        assert_eq!(db.stats().tables_per_level, vec![1, 1]);
        for i in 0..30u8 {
            assert_eq!(
                db.get(&[b'k', i]).unwrap(),
                Some(vec![9u8]),
                "newer L0 must still win"
            );
        }
    }

    #[test]
    fn file_numbers_are_never_reused() {
        let mut db =
            Db::open(temp_dir("numbers"), Options::new().l0_compaction_trigger(0)).unwrap();
        let a = db.alloc_file_number();
        fill(&mut db, 0);
        let b = db.alloc_file_number();
        assert!(b > a + 1, "the flush consumed a number between {a} and {b}");
        let numbers: Vec<u64> = db.tables().iter().map(|t| t.number).collect();
        assert!(numbers.iter().all(|n| *n != a && *n != b));
    }

    #[test]
    fn lookup_prefers_the_memtable_then_newer_tables() {
        let mut db = Db::open(temp_dir("lookup"), Options::new().l0_compaction_trigger(0)).unwrap();
        db.put(b"k", b"old").unwrap();
        db.flush().unwrap();
        db.put(b"k", b"newer").unwrap();
        db.flush().unwrap();
        assert_eq!(
            lookup(&MemTable::new(), &db.tables, b"k").unwrap(),
            Some(b"newer".to_vec())
        );
        let mut mem = MemTable::new();
        mem.delete(b"k");
        assert_eq!(lookup(&mem, &db.tables, b"k").unwrap(), None);
        mem.put(b"k", b"mem");
        assert_eq!(
            lookup(&mem, &db.tables, b"k").unwrap(),
            Some(b"mem".to_vec())
        );
    }
}
