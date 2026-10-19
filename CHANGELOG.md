# Changelog

## [Unreleased]

## [0.1.0] - 2026-10-20

First release. Everything below is new in this version; the grouping is by
theme rather than by the order it was built.

### Storage engine
- Write-ahead log with per-record CRC-32C and torn-tail recovery; ordered memtable with tombstones; bloom filters; SSTables with data blocks, block index, footer and a checksummed bloom block (format version 2; version 1 tables are still read).
- `Db`: put, get, delete, atomic `WriteBatch`, flush, recovery on open.
- Range, prefix and reverse scans over a newest-wins merge iterator that hides tombstones.
- `MANIFEST` with atomic replacement, checksum and invariants; automatic migration of directories created before manifests; cleanup of temporary and unreferenced files on open.
- Leveled compaction with a level 0 trigger and per-level budgets, run automatically after flushes or on demand; tombstones are dropped only when no deeper level could hold an older version.
- Shared byte-budgeted LRU block cache.

### Concurrency and server
- `SharedDb`: cloneable, thread-safe handle with a background worker for flushes and compactions; background failures stop writes until cleared.
- `Snapshot`: consistent point-in-time reads that survive later writes, deletes and compactions (immutable tables plus a copy-on-write memtable).
- RESP-style wire protocol (`docs/PROTOCOL.md`), a threaded TCP `Server` with a connection limit and graceful shutdown, and a blocking `Client`.

### Operations and integrity
- `stratum verify` / `verify_dir`: offline checksum and consistency check; exit status 4 when damaged.
- `backup` and `restore`: hard-linked, atomic, verified.
- Metrics (latency histograms, flush and compaction byte counters, write amplification, cache hit rate) and a `Tracer` hook with `--trace`.
- Crash sweeps that truncate and bit-flip the log, manifest and tables at every offset. They found two real bugs now fixed: a flipped bloom bit could make `get` report a stored key as absent (hence the version 2 bloom checksum), and a corrupt footer entry count could request terabytes of memory.
- The directory lock is an OS `flock`, released by the kernel when the process dies. An earlier pid-file scheme could not tell a restarted container's own leftover file from a live lock, because the server is always pid 1 there; a test now reproduces that case.

### Command line
- `put`, `get`, `delete`, `dump`, `keys`, `scan` (`--from`, `--to`, `--prefix`, `--limit`, `--keys-only`, `--reverse`), `flush`, `compact [--full]`, `tables`, `manifest`, `stats`, `import`, `export`, `verify`, `backup`, `restore`, `serve`, `client`; flags `--sync`, `--memtable-bytes`, `--cache-bytes`, `--no-compaction`, `--trace`.

### Packaging and tooling
- Dockerfile (multi-stage, non-root, `tini`, health check) and a compose file with a named volume.
- CI: fmt, clippy, tests, doctests, rustdoc without warnings, minimum Rust version, benchmark smoke run and a Docker build with a restart smoke test; a tag-triggered release workflow.
- Benchmark harness (`make bench`) with in-memory and append-log baselines; results in `docs/BENCHMARKS.md`.
- Documentation: on-disk format, architecture, wire protocol, operations guide, benchmarks.

### Known limitations
- Unix only; minimum Rust 1.89; one process per directory.
- No signal handling, so a stop is abrupt and relies on log recovery.
- The server has no authentication or encryption.
- Reverse scans buffer their range in memory.
- Sequence numbers are an in-memory clock and are not persisted.
