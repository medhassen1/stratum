# Stratum

An embedded, log-structured key-value storage engine written in Rust with no
runtime dependencies. Stratum follows the classic LSM-tree design: writes go
to a write-ahead log and an in-memory table, then flush to immutable sorted
files on disk.

## Goals

- **Durable.** Every acknowledged write survives a crash; the WAL is
  checksummed and torn tails are detected and discarded on recovery.
- **Inspectable.** The on-disk format is small and documented in
  [`docs/FORMAT.md`](docs/FORMAT.md); the bundled CLI can dump any database.
- **Predictable.** Sequential writes, bloom-filtered point reads, one block
  read per lookup.
- **Readable.** The codebase is organised bottom-up so each layer can be
  understood on its own.

## Library

```rust
use stratum::{Db, Options, WriteBatch};

let mut db = Db::open("./data", Options::default())?;
db.put(b"greeting", b"hello")?;
assert_eq!(db.get(b"greeting")?, Some(b"hello".to_vec()));

let mut batch = WriteBatch::new();
batch.put(b"a", b"1").put(b"b", b"2").delete(b"greeting");
db.write(&batch)?;          // all or nothing with respect to crashes

db.flush()?;                // write the memtable to an SSTable

// Range scans: start inclusive, end exclusive, newest version of each key.
for row in db.scan(Some(b"a"), Some(b"m"))?.limit(10) {
    let (key, value) = row?;
    println!("{:?} = {:?}", key, value);
}
let users = db.scan_prefix(b"user:")?.count();

db.compact_all()?;          // merge every table into the bottom level
println!("{}", db.stats()); // includes compaction and cache counters
```

`Options` controls the memtable size that triggers a flush, WAL sync
behaviour (`SyncMode::None` or `SyncMode::Always`), block size, bloom filter
density, the block cache size, the level 0 compaction trigger, per-level size
budgets and the number of levels.

## Command line

```bash
cargo install --path .

stratum --path ./data put greeting "hello, world"
stratum --path ./data get greeting
stratum --path ./data delete greeting
stratum --path ./data import pairs.txt     # key=value per line
stratum --path ./data export backup.txt
stratum --path ./data dump
stratum --path ./data scan --from user:100 --to user:200 --limit 20
stratum --path ./data scan --prefix user: --keys-only --reverse
stratum --path ./data flush
stratum --path ./data compact            # run pending compactions
stratum --path ./data compact --full     # merge everything, drop tombstones
stratum --path ./data tables
stratum --path ./data manifest
stratum --path ./data stats
```

Check, back up and restore (see `docs/OPERATIONS.md`):

```bash
stratum --path ./data verify                 # exit 4 if any checksum fails
stratum --path ./data backup /backups/today  # consistent, hard-linked
stratum restore /backups/today ./data-copy   # verified, independent copy
stratum --path ./data --trace flush          # engine events on stderr
```

Serve a database over TCP and talk to it (see `docs/PROTOCOL.md`):

```bash
stratum --path ./data serve --addr 127.0.0.1:7878 &
stratum client --addr 127.0.0.1:7878 set greeting hello
stratum client --addr 127.0.0.1:7878 get greeting
printf 'PING\r\n' | nc 127.0.0.1 7878     # plain RESP works too
```

Add `--sync` to fsync after every write, `--memtable-bytes N` to change the
flush threshold, `--cache-bytes N` to size the block cache and
`--no-compaction` to stop flushes from compacting automatically.

## How it works

```
 put/delete ──► wal.log ──► memtable ──(flush)──► level 0 ──► level 1 ──► ... ──► level 3
 get ─────────► memtable ─► L0 newest first ─► one table per deeper level
 scan ────────► merge of memtable snapshot + every overlapping table (newest wins)
```

1. A write is appended to `wal.log` with a CRC-32C, then applied to the
   in-memory sorted table. Deletes become tombstones.
2. When the memtable exceeds its budget it is written as a level 0 SSTable and
   recorded in the atomically replaced `MANIFEST`; then the log is reset.
3. When level 0 has enough tables, they are merged with the overlapping tables
   of level 1. Deeper levels are pushed down when they outgrow their budget.
   Shadowed versions disappear, and tombstones disappear once nothing deeper
   could hold an older version.
4. A read checks the memtable, level 0 newest first, then at most one table
   per deeper level, with bloom filters, the block index and a shared LRU
   block cache keeping the work to about one block read.
5. On open, the manifest says which tables are live; leftover temporary files
   and unreferenced tables from interrupted operations are deleted, then the
   log is replayed.

## Layout

```
src/
  checksum.rs   CRC-32C used by the WAL and SSTable blocks
  encoding.rs   varints and length-prefixed byte strings
  wal/          write-ahead log writer, reader and record format
  memtable.rs   in-memory sorted table with tombstones
  bloom.rs      bloom filter for SSTable lookups
  sstable/      block, index, footer, builder, reader and range iterator
  manifest.rs   the atomically replaced list of live tables
  compaction.rs which tables to merge next
  iter.rs       merge iterator and the tombstone-hiding Scan
  cache.rs      byte-budgeted LRU and the shared block cache
  batch.rs      atomic write batches
  lock.rs       directory lock
  db.rs         the public `Db` type tying everything together
  bin/          the `stratum` command line tool
examples/       runnable samples (basic, counter, throughput)
tests/          integration and model-based tests
docs/           format specification, architecture and roadmap
```

## Development

```bash
make check     # fmt, clippy with -D warnings, tests
cargo run --release --example throughput -- 200000
```

## License

MIT, see [LICENSE](LICENSE).
