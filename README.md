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
for (key, value) in db.dump()? {
    println!("{:?} = {:?}", key, value);
}
```

`Options` controls the memtable size that triggers a flush, WAL sync
behaviour (`SyncMode::None` or `SyncMode::Always`), block size and bloom
filter density.

## Command line

```bash
cargo install --path .

stratum --path ./data put greeting "hello, world"
stratum --path ./data get greeting
stratum --path ./data delete greeting
stratum --path ./data import pairs.txt     # key=value per line
stratum --path ./data export backup.txt
stratum --path ./data dump
stratum --path ./data flush
stratum --path ./data tables
stratum --path ./data stats
```

Add `--sync` to fsync after every write and `--memtable-bytes N` to change
the flush threshold.

## How it works

```
 put/delete ──► wal.log ──► memtable ──(flush)──► 000003.sst
                                                  000002.sst
 get ─────────► memtable ─► newest sst ─► ... ─► 000001.sst
```

1. A write is appended to `wal.log` with a CRC-32C, then applied to the
   in-memory sorted table. Deletes become tombstones.
2. When the memtable exceeds its budget it is written as an SSTable: sorted
   data blocks, a bloom filter, an index of block last-keys and a footer.
   Once the file is synced the log is reset.
3. A read checks the memtable, then each SSTable from newest to oldest. The
   bloom filter skips tables that cannot hold the key; the index selects the
   single block to read.
4. On open, SSTables are discovered by file number and the log is replayed.

Compaction, range scans and a manifest are on the roadmap.

## Layout

```
src/
  checksum.rs   CRC-32C used by the WAL and SSTable blocks
  encoding.rs   varints and length-prefixed byte strings
  wal/          write-ahead log writer, reader and record format
  memtable.rs   in-memory sorted table with tombstones
  bloom.rs      bloom filter for SSTable lookups
  sstable/      block, index, footer, builder and reader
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
