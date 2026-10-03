# Architecture

Stratum is organised as a stack of small modules. Each layer depends only on
the layers below it.

```
            +-----------------------------+
            |  bin/stratum  (CLI)         |
            +-----------------------------+
            |  db       Db, Stats, Tables |
            +-------------+---------------+
            |  batch      |  lock         |
            +-------------+---------------+
            |  wal        |  sstable      |  memtable  |  bloom
            +-------------+---------------+------------+-------
            |  encoding   |  checksum     |  files     |  error
            +-------------+---------------+------------+-------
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

1. Check the memtable. A value or tombstone there is authoritative.
2. Otherwise walk SSTables newest to oldest. For each: consult the bloom
   filter, find the one candidate block through the index, read and verify
   that block, scan it.
3. The first value or tombstone found wins; running out of tables means the
   key is absent.

## Recovery

`Db::open` acquires the directory lock, opens every `*.sst` in numeric order,
then replays `wal.log` into a fresh memtable. A torn final record is cut off
and reported in `Stats::recovered_truncated`; damage anywhere else is a
`Corruption` error because silently skipping it could resurrect deleted data.

## Invariants

- Keys are non-empty and at most 65 535 bytes.
- Within an SSTable, keys are strictly increasing across all blocks.
- Higher-numbered tables are newer and shadow lower-numbered ones.
- The WAL is only reset after the SSTable holding its data is fully synced.
- Every on-disk structure that can be read independently carries a checksum.

## What is deliberately missing (see the roadmap)

Range iteration, compaction, a manifest, concurrency and a block cache. The
current design keeps each of these additive: the manifest replaces directory
scanning, compaction adds a merge over `Table::scan`-style iterators, and the
block cache sits inside `Table::read_block`.
