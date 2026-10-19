# Architecture

Stratum is organised as a stack of small modules. Each layer depends only on
the layers below it.

```
            +-------------------------------------------+
            |  bin/stratum  (CLI)                       |
            +-------------------------------------------+
            |  db     Db, Stats, TableInfo, Scan        |
            +--------------+-------------+--------------+
            |  compaction  |  manifest   |  iter        |
            +--------------+-------------+--------------+
            |  batch       |  lock       |  cache       |
            +--------------+-------------+--------------+
            |  wal         |  sstable    |  memtable | bloom
            +--------------+-------------+-----------+------
            |  encoding    |  checksum   |  files    | error
            +--------------+-------------+-----------+------
```

## Write path

1. `Db::put` validates the key, then appends a `Record::Put` to the WAL.
   With `SyncMode::Always` the append also fsyncs.
2. The same record is applied to the memtable. The memtable is a `BTreeMap`
   so it is always sorted; deletes insert a tombstone.
3. If the memtable's approximate size reaches `Options::memtable_bytes`,
   `Db::flush` runs: a `TableBuilder` streams the memtable into
   `NNNNNN.sst`, syncs it, then the WAL file is deleted and recreated.

`Db::write` does the same for a `WriteBatch`, but appends every record to the
log before applying any of them, so a crash cannot leave half a batch.

## Read path

Point lookups:

1. Check the memtable. A value or tombstone there is authoritative.
2. Walk level 0 newest first, then each deeper level. Deeper levels hold
   non-overlapping tables, so only the table whose key range covers the key
   is consulted. Each consulted table checks its bloom filter, finds the one
   candidate block through the index, and reads that block through the shared
   block cache.
3. The first value or tombstone found wins; running out of tables means the
   key is absent.

Range scans (`Db::scan`) build one sorted source per overlapping table plus a
snapshot of the memtable's range, newest first, and feed them to
`iter::MergeIter`. When several sources hold the same key the earliest
source wins and the rest are skipped. `Scan` then hides tombstones and applies
the optional limit. Table sources are `TableIter`s that own an `Arc` of the
table's state and read with `pread`, so a scan keeps working after a
compaction unlinks the files it is reading.

## Block cache

`cache::BlockCache` is a byte-budgeted LRU of decoded blocks keyed by
`(table number, block offset)` and shared by every table. Hits and misses are
counted and surfaced in `Stats`. When a compaction removes a table its blocks
are evicted. Setting `block_cache_bytes` to 0 disables caching.

## Compaction

`compaction::pick` looks at the manifest and decides what to merge:

- level 0 holds `l0_compaction_trigger` or more tables: merge all of level 0
  with the overlapping tables of level 1;
- otherwise the first level `n >= 1` over its size budget
  (`level_base_bytes * level_multiplier^(n-1)`) pushes its largest table into
  level `n + 1`.

`Db::run_compaction` streams a `MergeIter` over the chosen tables into new
files, then commits through the manifest (see `docs/FORMAT.md` for the safe
ordering). `Db::compact_all` merges everything into the bottom level and is the
only path that is guaranteed to drop every tombstone.

## Recovery

`Db::open` acquires the directory lock (an exclusive `flock` on `LOCK`, released
by the operating system when the process dies, so no crash and no container
restart can leave a stale lock), deletes leftover `*.tmp` files, loads
the manifest (migrating a pre-manifest directory if needed), opens each listed
table and deletes unlisted `*.sst` orphans, then replays `wal.log` into a fresh
memtable. Replaying a log whose records are already in a table is harmless: the
values are identical, so the result is unchanged. A torn final record is cut off
and reported in `Stats::recovered_truncated`; damage anywhere else is a
`Corruption` error because silently skipping it could resurrect deleted data.

## Invariants

- Keys are non-empty and at most 65 535 bytes.
- Within an SSTable, keys are strictly increasing across all blocks.
- Level 0 is ordered by file number (higher is newer); deeper levels are
  older than level 0 and, within a level, cover disjoint key ranges.
- The set of live tables is exactly the manifest's; it changes only through an
  atomic manifest replacement.
- Obsolete files are deleted only after the manifest stops referencing them.
- A tombstone is dropped only when no deeper table could hold an older version.
- The WAL is only reset after the SSTable holding its data is fully synced and
  recorded in the manifest.
- Every on-disk structure that can be read independently carries a checksum.

## Concurrency

`Db` is single-threaded behind `&mut self`. `SharedDb` wraps it in an
`Arc<RwLock<Db>>`: reads run in parallel, writes take the lock briefly. One
background worker thread owns maintenance so foreground calls never pay for it:

- **Flush** runs under the write lock, because the WAL must be reset in step
  with the memtable.
- **Compaction** is planned and installed under the lock, but the expensive
  merge in between runs with no lock held, so reads and writes continue.
- A failed background task is remembered; writes are refused until
  `clear_background_error` is called. Reads keep working.

Dropping the last clone of a `SharedDb` stops and joins the worker.

## Snapshots

Every write carries a sequence number (`SharedDb::sequence`). A `Snapshot`
captures the structure of the database, not its data: an `Arc` of the
memtable plus a handle to every live table.

- The memtable is copy-on-write. A writer that finds a snapshot holding it
  clones it first, so the snapshot's copy never changes.
- Tables are immutable, and a table handle keeps its file open, so compaction
  deleting a file does not invalidate a snapshot that already holds it.

The retention rule follows: a version stays readable exactly as long as a
snapshot holds the table or memtable it lives in. Compaction never needs to
know about snapshots, and disk space returns when the last snapshot using a
file is dropped.

## Server

`Server` accepts TCP connections and runs one thread per connection (capped by
`max_connections`). Each request is parsed by `protocol`, executed by
`commands` against a `SharedDb`, and answered in order, so pipelining works.
`MGET` and `SCAN` run against one snapshot each. See `docs/PROTOCOL.md`.

## Observability and integrity

`metrics` holds lock-free histograms and counters updated on every put, get,
delete, batch, flush and compaction; `Stats` carries a plain snapshot. The
optional `Tracer` receives structured events from the same places. `verify`
re-reads every checksummed structure offline, and `backup` hard-links the
immutable tables, which is why a backup is nearly free. `docs/OPERATIONS.md`
describes the failure model that `tests/crash.rs` and `tests/fuzz.rs` enforce.

## What is deliberately missing (see the roadmap)

Streaming reverse scans (they buffer the range), authentication on the server,
and async I/O.
