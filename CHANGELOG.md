# Changelog

## [Unreleased]

### Added
- Crate scaffold with formatting, lint and build configuration.
- CRC-32C checksums, varint encoding and a checked byte reader.
- Write-ahead log with per-record checksums and torn-tail recovery.
- Memtable with tombstones; bloom filter with double hashing.
- SSTable format: data blocks, bloom block, block index, footer; builder and reader.
- `Db` with put, get, delete, atomic write batches, flush, recovery on open and a directory lock.
- `stratum` CLI with put, get, delete, dump, stats, flush, tables, import and export.
- Integration, CLI and randomised model-based tests; examples; CI workflow; format documentation.
- Range scans: `Db::scan`, `scan_prefix`, `scan_reverse`, a `MergeIter` with newest-wins semantics and a `Scan` iterator that hides tombstones and supports limits.
- `TableIter` for streaming key ranges out of one SSTable using positioned reads.
- MANIFEST file with atomic replacement, checksum, invariants and automatic migration of pre-manifest directories; orphan and temp file cleanup on open.
- Leveled compaction: level 0 trigger, per-level size budgets, `Db::compact` and `Db::compact_all`, tombstone dropping only when safe.
- Shared byte-budgeted LRU block cache with hit and miss counters in `Stats`.
- CLI: `scan` (`--from`, `--to`, `--prefix`, `--limit`, `--keys-only`, `--reverse`), `compact [--full]`, `manifest`, `--cache-bytes`, `--no-compaction`.
- Model tests with scans, compaction and reopen; recovery tests for leftover and orphan files; cache and compaction integration tests; `range_scan` example.

### Changed
- Table state is shared behind an `Arc`; reads use `pread` instead of seeking.
- `TableInfo` reports the table number and level; `Stats` reports compaction, cache and manifest counters.
