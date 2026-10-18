# Roadmap

## Day 1 — Storage primitives
- [x] Crate scaffold, CI-friendly Makefile, formatting and lint config
- [x] CRC-32C checksums and varint encoding
- [x] Write-ahead log: append, sync, replay, corruption truncation
- [x] Memtable with tombstones and size accounting
- [x] Bloom filter
- [x] SSTable builder and reader with block index and footer
- [x] `Db` with put / get / delete / flush and recovery on open
- [x] `stratum` CLI: put, get, delete, dump, stats, tables, import, export
- [x] Atomic write batches and a directory lock
- [x] Randomised model-based tests, examples, CI workflow

## Day 2 — Iteration and compaction
- [x] Range scans across memtable and SSTables (merge iterator)
- [x] Manifest file tracking live SSTables and next file number
- [x] Leveled compaction with size thresholds
- [x] Block cache with hit and miss statistics
- [x] Prefix and reverse scans; `scan`, `compact` and `manifest` CLI commands
- [x] Crash-shaped recovery tests and model tests covering scans and compaction

## Day 3 — Concurrency and server
- [x] Thread-safe `Db` with background flush and compaction threads
- [x] Snapshots and MVCC sequence numbers
- [x] TCP server speaking a small RESP-like protocol
- [x] Client library

## Day 4 — Durability and operations
- [ ] Crash-injection tests for the WAL and manifest
- [ ] Backup and restore
- [ ] Metrics and tracing hooks
- [ ] Fuzz tests for the encoders and SSTable reader

## Day 5 — Release
- [ ] Benchmarks against a baseline
- [ ] Docker image and GitHub Actions workflow
- [ ] Documentation of the on-disk format
