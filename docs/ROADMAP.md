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
- [x] Crash-injection tests for the WAL and manifest
- [x] Backup and restore
- [x] Metrics and tracing hooks
- [x] Fuzz tests for the encoders and SSTable reader

## Day 5 — Release
- [x] Benchmarks against a baseline (`examples/bench.rs`, `docs/BENCHMARKS.md`; in-memory and append-log baselines)
- [x] Docker image and compose file, verified by building, running, stopping and restarting a container
- [x] GitHub Actions: fmt, clippy, tests, rustdoc, minimum Rust, benchmark smoke run, docker smoke test, tag release
- [x] Documentation of the on-disk format finalized (`docs/FORMAT.md`), README rewritten, 0.1.0 release notes

## Beyond 0.1.0
Ideas that were deliberately left out of the first release:
- [ ] Streaming reverse scans (today the range is buffered in memory)
- [ ] Signal handling for a graceful stop (needs a decision on `unsafe` or a dependency)
- [ ] Authentication and TLS for the server
- [ ] Block compression
- [ ] Persisted sequence numbers, if cross-restart snapshot ordering is ever needed
- [ ] Windows and macOS support (needs a non-`pread` fallback and a locking review)
