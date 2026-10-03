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
