# Roadmap

## Day 1 — Storage primitives
- [x] Crate scaffold, CI-friendly Makefile, formatting and lint config
- [ ] CRC-32C checksums and varint encoding
- [ ] Write-ahead log: append, sync, replay, corruption truncation
- [ ] Memtable with tombstones and size accounting
- [ ] Bloom filter
- [ ] SSTable builder and reader with block index and footer
- [ ] `Db` with put / get / delete / flush and recovery on open
- [ ] `stratum` CLI: put, get, delete, dump, stats

## Day 2 — Iteration and compaction
- [ ] Range scans across memtable and SSTables (merge iterator)
- [ ] Manifest file tracking live SSTables and sequence numbers
- [ ] Leveled compaction with size thresholds
- [ ] Block cache

## Day 3 — Concurrency and server
- [ ] Thread-safe `Db` with background flush and compaction threads
- [ ] Snapshots and MVCC sequence numbers
- [ ] TCP server speaking a small RESP-like protocol
- [ ] Client library

## Day 4 — Durability and operations
- [ ] Crash-injection tests for the WAL and manifest
- [ ] Backup and restore
- [ ] Metrics and tracing hooks
- [ ] Fuzz tests for the encoders and SSTable reader

## Day 5 — Release
- [ ] Benchmarks against a baseline
- [ ] Docker image and GitHub Actions workflow
- [ ] Documentation of the on-disk format
