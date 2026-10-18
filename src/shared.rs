//! A thread-safe database handle with background maintenance.
//!
//! [`SharedDb`] wraps a [`Db`] in a reader-writer lock and hands out cheap
//! clones. Readers run in parallel; writers take the lock briefly. A worker
//! thread owns flushing and compaction so that foreground calls never pay for
//! them:
//!
//! * **Flush** runs under the write lock because the memtable is small and the
//!   WAL must be reset atomically with it.
//! * **Compaction** is split into three phases (see `Db::prepare_compaction`).
//!   Planning and installing take the lock for a moment; the expensive merge
//!   in between runs with no lock held, so reads and writes continue.
//!
//! If a background task fails, the error is kept and writes are refused until
//! [`SharedDb::clear_background_error`] is called. Reads keep working.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::batch::WriteBatch;
use crate::db::{CompactionReport, Db, Stats};
use crate::error::{Error, Result};
use crate::iter::Scan;
use crate::options::Options;
use crate::snapshot::Snapshot;

/// How often an idle worker re-checks for work on its own.
const POLL: Duration = Duration::from_millis(100);

/// Writers flush inline once the memtable is this many times its threshold,
/// so a slow worker cannot let memory grow without bound.
const STALL_FACTOR: usize = 4;

fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|e| e.into_inner())
}

fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|e| e.into_inner())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Default)]
struct Signal {
    work: bool,
    shutdown: bool,
}

#[derive(Debug)]
struct Core {
    db: RwLock<Db>,
    signal: Mutex<Signal>,
    wake: Condvar,
    /// Held for a whole compaction so two never overlap.
    maintenance: Mutex<()>,
    error: Mutex<Option<String>>,
    closed: AtomicBool,
    flush_threshold: usize,
}

impl Core {
    fn notify(&self) {
        lock(&self.signal).work = true;
        self.wake.notify_one();
    }

    fn check_writable(&self) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Error::invalid("database is closed"));
        }
        if let Some(msg) = lock(&self.error).as_ref() {
            return Err(Error::Background(msg.clone()));
        }
        Ok(())
    }

    fn record_error(&self, err: Error) {
        if let Ok(db) = self.db.try_read() {
            db.emit(crate::trace::Event::BackgroundFailed {
                message: err.to_string(),
            });
        }
        let mut slot = lock(&self.error);
        if slot.is_none() {
            *slot = Some(err.to_string());
        }
    }

    /// Wake the worker if the memtable wants flushing; flush inline if the
    /// worker has fallen far behind.
    fn after_write(&self, db: &mut Db) -> Result<()> {
        if db.needs_flush() {
            if db.memtable_bytes() >= self.flush_threshold.saturating_mul(STALL_FACTOR) {
                db.flush()?;
            }
            self.notify();
        }
        Ok(())
    }

    fn is_shutting_down(&self) -> bool {
        lock(&self.signal).shutdown
    }

    /// Flush if due, then run compactions until none is pending.
    fn run_maintenance(&self) -> Result<()> {
        {
            let mut db = write(&self.db);
            if db.needs_flush() {
                db.flush()?;
                db.note_background_flush();
            }
        }
        while !self.is_shutting_down() {
            if self.compact_one(true)?.is_none() {
                break;
            }
        }
        Ok(())
    }

    /// Plan, merge and install one compaction. The merge holds no db lock.
    fn compact_one(&self, background: bool) -> Result<Option<()>> {
        let _guard = lock(&self.maintenance);
        let Some(job) = read(&self.db).plan_compaction()? else {
            return Ok(None);
        };
        let output = job.run()?;
        let mut db = write(&self.db);
        db.install_compaction(&job, output)?;
        if background {
            db.note_background_compaction();
        }
        Ok(Some(()))
    }
}

fn worker(core: Arc<Core>) {
    loop {
        {
            let mut signal = lock(&core.signal);
            while !signal.work && !signal.shutdown {
                let (guard, timeout) = core
                    .wake
                    .wait_timeout(signal, POLL)
                    .unwrap_or_else(|e| e.into_inner());
                signal = guard;
                if timeout.timed_out() {
                    // Idle tick: push buffered log bytes to the OS so a killed
                    // process loses at most one tick of writes.
                    drop(signal);
                    let _ = write(&core.db).flush_log();
                    signal = lock(&core.signal);
                    break;
                }
            }
            if signal.shutdown {
                return;
            }
            signal.work = false;
        }
        if let Err(e) = core.run_maintenance() {
            core.record_error(e);
        }
    }
}

/// Stops the worker when the last [`SharedDb`] clone goes away.
#[derive(Debug)]
struct Guard {
    core: Arc<Core>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Guard {
    fn stop(&self) {
        lock(&self.core.signal).shutdown = true;
        self.core.wake.notify_all();
        if let Some(handle) = lock(&self.worker).take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A cloneable, thread-safe handle to one database.
#[derive(Clone, Debug)]
pub struct SharedDb {
    core: Arc<Core>,
    guard: Arc<Guard>,
}

impl SharedDb {
    /// Open a database directory and start its background worker.
    pub fn open(dir: impl AsRef<Path>, options: Options) -> Result<SharedDb> {
        Self::from_db(Db::open(dir, options)?)
    }

    /// Take over an already open database.
    pub fn from_db(mut db: Db) -> Result<SharedDb> {
        db.set_background(true);
        let core = Arc::new(Core {
            flush_threshold: db.options().memtable_bytes,
            db: RwLock::new(db),
            signal: Mutex::new(Signal::default()),
            wake: Condvar::new(),
            maintenance: Mutex::new(()),
            error: Mutex::new(None),
            closed: AtomicBool::new(false),
        });
        let handle = thread::Builder::new()
            .name("stratum-background".into())
            .spawn({
                let core = Arc::clone(&core);
                move || worker(core)
            })?;
        let guard = Arc::new(Guard {
            core: Arc::clone(&core),
            worker: Mutex::new(Some(handle)),
        });
        // A database reopened with a full memtable should start flushing at once.
        core.notify();
        Ok(SharedDb { core, guard })
    }

    /// Store `value` under `key`.
    pub fn put(&self, key: &[u8], value: &[u8]) -> Result<()> {
        self.core.check_writable()?;
        let mut db = write(&self.core.db);
        db.put(key, value)?;
        self.core.after_write(&mut db)
    }

    /// Remove `key`.
    pub fn delete(&self, key: &[u8]) -> Result<()> {
        self.core.check_writable()?;
        let mut db = write(&self.core.db);
        db.delete(key)?;
        self.core.after_write(&mut db)
    }

    /// Apply a batch atomically with respect to crashes and to other threads:
    /// no reader sees half of it.
    pub fn write(&self, batch: &WriteBatch) -> Result<()> {
        self.core.check_writable()?;
        let mut db = write(&self.core.db);
        db.write(batch)?;
        self.core.after_write(&mut db)
    }

    /// Fetch the current value for `key`.
    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        read(&self.core.db).get(key)
    }

    /// True if `key` currently has a value.
    pub fn contains(&self, key: &[u8]) -> Result<bool> {
        read(&self.core.db).contains(key)
    }

    /// Look up several keys under one lock: the answers are mutually consistent.
    pub fn multi_get(&self, keys: &[&[u8]]) -> Result<Vec<Option<Vec<u8>>>> {
        let db = read(&self.core.db);
        keys.iter().map(|k| db.get(k)).collect()
    }

    /// Delete every key in `keys` that exists, as one atomic batch, and say how
    /// many did. Absent keys are skipped rather than logged as deletes.
    pub fn delete_many(&self, keys: &[&[u8]]) -> Result<usize> {
        self.core.check_writable()?;
        let mut db = write(&self.core.db);
        let mut batch = WriteBatch::new();
        let mut seen: Vec<&[u8]> = Vec::new();
        for key in keys {
            if !seen.contains(key) && db.contains(key)? {
                batch.delete(key);
            }
            seen.push(key);
        }
        let count = batch.len();
        db.write(&batch)?;
        self.core.after_write(&mut db)?;
        Ok(count)
    }

    /// Freeze the current state for repeatable reads on any thread.
    pub fn snapshot(&self) -> Snapshot {
        read(&self.core.db).snapshot()
    }

    /// Iterate entries with `start <= key < end`. The scan is independent of
    /// the lock: it sees the data as of this call and never blocks writers.
    pub fn scan(&self, start: Option<&[u8]>, end: Option<&[u8]>) -> Result<Scan> {
        read(&self.core.db).scan(start, end)
    }

    /// Iterate entries whose key starts with `prefix`.
    pub fn scan_prefix(&self, prefix: &[u8]) -> Result<Scan> {
        read(&self.core.db).scan_prefix(prefix)
    }

    /// Entries in `[start, end)` from largest key to smallest.
    pub fn scan_reverse(
        &self,
        start: Option<&[u8]>,
        end: Option<&[u8]>,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        read(&self.core.db).scan_reverse(start, end)
    }

    /// Every entry in key order.
    pub fn dump(&self) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        read(&self.core.db).dump()
    }

    /// Write the memtable to a level 0 table now, then let the worker compact.
    pub fn flush(&self) -> Result<()> {
        self.core.check_writable()?;
        write(&self.core.db).flush()?;
        self.core.notify();
        Ok(())
    }

    /// Run every pending compaction on the calling thread; returns how many
    /// ran. The merges themselves do not block readers or writers.
    pub fn compact(&self) -> Result<usize> {
        self.core.check_writable()?;
        let mut ran = 0;
        while self.core.compact_one(false)?.is_some() {
            ran += 1;
        }
        Ok(ran)
    }

    /// Flush, then merge everything into the bottom level. Unlike
    /// [`SharedDb::compact`] this holds the write lock for the whole merge.
    pub fn compact_all(&self) -> Result<Option<CompactionReport>> {
        self.core.check_writable()?;
        let _guard = lock(&self.core.maintenance);
        write(&self.core.db).compact_all()
    }

    /// Back the database up to `dest` without stopping readers. Writers and
    /// background maintenance wait until the copy has been taken.
    pub fn backup(&self, dest: impl AsRef<Path>) -> Result<crate::backup::BackupReport> {
        let _guard = lock(&self.core.maintenance);
        write(&self.core.db).backup(dest)
    }

    /// Counters and sizes, including the background worker's.
    pub fn stats(&self) -> Stats {
        read(&self.core.db).stats()
    }

    /// The database's logical clock.
    pub fn sequence(&self) -> u64 {
        read(&self.core.db).sequence()
    }

    /// Force buffered log writes to disk.
    pub fn sync(&self) -> Result<()> {
        write(&self.core.db).sync()
    }

    /// The message of the first background failure, if one is outstanding.
    /// While it is set, writes return [`Error::Background`].
    pub fn background_error(&self) -> Option<String> {
        lock(&self.core.error).clone()
    }

    /// Forget an outstanding background failure and let the worker retry.
    pub fn clear_background_error(&self) {
        *lock(&self.core.error) = None;
        self.core.notify();
    }

    /// Stop the background worker and make buffered writes durable. Further
    /// writes fail; reads still work. Safe to call more than once.
    pub fn shutdown(&self) -> Result<()> {
        self.core.closed.store(true, Ordering::SeqCst);
        self.guard.stop();
        write(&self.core.db).sync()
    }

    /// True once [`SharedDb::shutdown`] has run.
    pub fn is_closed(&self) -> bool {
        self.core.closed.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn handles_can_cross_threads() {
        assert_send_sync::<SharedDb>();
        assert_send_sync::<crate::Snapshot>();
    }
}
