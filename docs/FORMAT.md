# On-disk format

This document describes everything Stratum writes to disk as of release
0.1.0: the directory layout, the write-ahead log, SSTables (format version 2,
version 1 still readable), the manifest, and the backup note. The network
protocol is separate (`docs/PROTOCOL.md`).

All integers are little-endian. `varint` is unsigned LEB128. `bytes` is
`varint(len)` followed by `len` raw bytes. Every checksum is CRC-32C masked
with LevelDB's constant so that embedding a checksum inside checksummed data
is safe.

## Directory

```
<db>/
  LOCK           advisory flock held by the open process (contents are a note: its pid)
  MANIFEST       the authoritative list of live SSTables
  wal.log        write-ahead log for the current memtable
  000001.sst     SSTables, numbered in creation order
  000002.sst
  BACKUP_INFO    only in backups: a short text note (see "Backups")
```

Transient names that recovery deletes: `*.tmp` (interrupted atomic writes)
and `*.sst` files the manifest does not list. A backup being built lives
under `<dest>.partial-<pid>` until it is renamed into place.

Only tables named in `MANIFEST` are live. Within level 0 higher numbers are
newer and shadow lower numbers; deeper levels are always older than level 0.

## Sequence numbers

Sequence numbers are **not stored on disk**. The `sequence` reported by
`stats`, `SharedDb::sequence` and `Snapshot::sequence` is a logical clock that
starts at 0 each time a database is opened and increases by one per write,
delete or batch entry. It orders snapshots taken by one open handle and is
written into the `BACKUP_INFO` note, but it does not survive a restart and no
record or table carries a version. Snapshot isolation comes from immutable
tables and a copy-on-write memtable instead (see `docs/ARCHITECTURE.md`), so
compaction needs no version information and keeps exactly one version of
each key.

## Write-ahead log (`wal.log`)

A sequence of records:

```
crc:u32  len:u32  kind:u8  payload[len]
```

| kind | payload                  |
| ---- | ------------------------ |
| 1    | `bytes(key) bytes(value)` (put) |
| 2    | `bytes(key)` (delete)    |

The CRC covers `kind` and `payload`. On open, records are replayed in order.
A final record that is truncated or fails its checksum is treated as a torn
write: the file is cut back to the last good boundary. A bad checksum with
more data after it is reported as corruption.

## SSTable (`NNNNNN.sst`)

```
+----------------+----------------+-----+-------------+-------------+--------+
| data block 0   | data block 1   | ... | bloom block | index block | footer |
+----------------+----------------+-----+-------------+-------------+--------+
```

### Data block

```
entry*   crc:u32
entry := kind:u8 bytes(key) [bytes(value) if kind == 1]
```

Entries are sorted by key, strictly increasing. Blocks target
`TableOptions::block_size` bytes (default 4 KiB) before the trailer.

### Bloom block

`varint(num_hashes) varint(num_bits) bitmap[ceil(num_bits / 8)]`. Absent when
`bloom_bits_per_key` is zero. Probe positions are `h1 + i * h2 mod num_bits`
with `h1 = FNV-1a(key)` and `h2` a mixed variant of `h1`, forced odd.

From table version 2 the block ends with a masked CRC-32C (`crc:u32`) over the
bytes before it. Without it a flipped bit could clear a filter bit and make
`get` report a present key as absent, so the crash sweep tests insist on it.
Version 1 tables, which have no trailer, are still read.

### Index block

```
varint(count)  { bytes(last_key) varint(offset) varint(len) } * count  crc:u32
```

One handle per data block, holding the block's last key. A lookup picks the
first handle whose `last_key >= key` and reads only that block.

### Footer (52 bytes)

```
index_offset:u64 index_len:u64 bloom_offset:u64 bloom_len:u64
num_entries:u64 version:u32 magic:u32
```

`magic` is `0x53545241` ("STRA"). `version` is 2 for tables written by this
release (checksummed bloom block) and 1 for older ones. `num_entries` is
informational and is cross-checked by `stratum verify`.

## Manifest (`MANIFEST`)

```
magic:u32  version:u32  generation:u64  next_file_number:u64
varint(count)  table*  crc:u32
table := number:u64 level:u32 file_size:u64 num_entries:u64
         bytes(smallest) bytes(largest)
```

`magic` is `0x53544D46` ("STMF") and `version` is 1. The CRC covers every
preceding byte. `generation` increases by one on every save.

Invariants checked on load:

- table numbers are unique and below `next_file_number`;
- within each level above 0, tables sorted by `smallest` have strictly
  increasing, non-overlapping ranges;
- `smallest <= largest` for every table.

### Updating the manifest

The manifest is replaced atomically: write `MANIFEST.tmp`, `fsync` it, `rename`
it over `MANIFEST`, then `fsync` the directory. A reader therefore sees the
old set of tables or the new one, never a mixture.

### Open-time recovery

1. Delete `*.tmp` files (interrupted atomic writes).
2. Load `MANIFEST`. Every listed table must exist, otherwise the database is
   reported as corrupt. A damaged manifest is also an error; Stratum never
   guesses.
3. Delete `*.sst` files that are not listed. They are outputs of a flush or
   compaction that died before committing, or inputs of one that died before
   cleaning up.
4. `next_file_number` is raised above the highest file number found on disk so
   numbers are never reused.
5. A directory with no `MANIFEST` (created before manifests existed) is
   migrated: every `*.sst` becomes a level 0 table and a manifest is written.

## Levels

Level 0 holds freshly flushed tables, whose key ranges may overlap. Every
deeper level is one sorted run of non-overlapping tables. A key's newest
version is found by checking the memtable, level 0 newest first, then at most
one table per deeper level.

### Compaction

A compaction merges chosen tables from level `n` with every overlapping table
in level `n + 1` and writes the result into level `n + 1`, splitting output
files at `target_table_bytes`. Entries shadowed by a newer version are
dropped. A tombstone is dropped only when no deeper level holds a table that
overlaps the compacted key range, because otherwise an older value would
become visible again.

Order of effects, which is what makes a crash at any point safe:

1. write and `fsync` every output table;
2. atomically replace `MANIFEST` with the version that swaps inputs for outputs;
3. delete the input files.

## Backups

A backup is an ordinary database directory (`MANIFEST`, the tables the
manifest lists, and `wal.log`) plus a text note:

```
stratum backup
sequence: <logical clock of the source at backup time>
tables: <number of tables>
wal_bytes: <size of the copied log>
```

Tables are hard-linked when the destination is on the same file system,
copied otherwise; `LOCK` is never copied. `stratum verify` accepts a backup
directory unchanged, and `restore` writes a fresh directory without a
`BACKUP_INFO`.

## Compatibility

| change | status |
| --- | --- |
| table version 1 (no bloom trailer) | still read; new tables are version 2 |
| directory without `MANIFEST` | migrated on open (every `*.sst` becomes level 0) |
| unknown magic or version in a table, manifest or log record | reported as corruption, never skipped |

There is no downgrade path from a directory that has a `MANIFEST` to a build
that predates it.
