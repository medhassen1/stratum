# Stratum

An embedded, log-structured key-value storage engine written in Rust with no
runtime dependencies. Stratum is built around the classic LSM-tree design:
writes go to a write-ahead log and an in-memory table, then flush to immutable
sorted files on disk that are merged in the background.

## Goals

- Durable: every acknowledged write survives a crash (WAL with checksums).
- Simple on-disk format that can be inspected with the bundled CLI.
- Predictable performance: sequential writes, bloom-filtered reads.
- Small, readable codebase suitable for learning how storage engines work.

## Quick start

```bash
cargo build --release
./target/release/stratum --path ./data put greeting "hello, world"
./target/release/stratum --path ./data get greeting
```

## Layout

```
src/
  checksum.rs   CRC-32C used by the WAL and SSTable blocks
  encoding.rs   varints and length-prefixed byte strings
  wal/          write-ahead log writer, reader and record format
  memtable.rs   in-memory sorted table
  bloom.rs      bloom filter for SSTable lookups
  sstable/      immutable sorted string tables
  db.rs         the public `Db` type tying everything together
  bin/          the `stratum` command line tool
```

## Status

Under active development; see `docs/ROADMAP.md`.
