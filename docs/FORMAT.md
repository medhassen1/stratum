# On-disk format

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
```

Only tables named in `MANIFEST` are live. Within level 0 higher numbers are
newer and shadow lower numbers; deeper levels are always older than level 0.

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
