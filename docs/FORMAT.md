# On-disk format

All integers are little-endian. `varint` is unsigned LEB128. `bytes` is
`varint(len)` followed by `len` raw bytes. Every checksum is CRC-32C masked
with LevelDB's constant so that embedding a checksum inside checksummed data
is safe.

## Directory

```
<db>/
  wal.log        write-ahead log for the current memtable
  000001.sst     SSTables, numbered in creation order
  000002.sst
```

Higher numbers are newer and shadow lower numbers.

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

`magic` is `0x53545241` ("STRA"); `version` is 1.
