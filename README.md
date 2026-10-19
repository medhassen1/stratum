# Stratum

An embedded, log-structured key-value storage engine written in Rust with
**no dependencies at all** (standard library only, `#![forbid(unsafe_code)]`).
Stratum is an LSM tree: writes go to a checksummed write-ahead log and an
in-memory table, then flush to immutable sorted files that a leveled
compactor merges in the background.

It ships as a library, a command line tool, and a small TCP server with a
client. Everything on disk is checksummed and documented, and the test suite
includes crash sweeps that truncate and bit-flip every file at every offset.

## Features

| area | what you get |
| --- | --- |
| Storage | write-ahead log, ordered memtable with tombstones, SSTables with bloom filters, block index and a shared LRU block cache |
| Reads | point lookups, range scans, prefix scans, reverse scans, atomic multi-key reads |
| Writes | single puts and deletes, atomic `WriteBatch`, optional fsync per write |
| Compaction | leveled, automatic after flushes or on demand; tombstones are dropped only when safe |
| Concurrency | `SharedDb`: a cloneable, thread-safe handle with a background flush and compaction worker |
| Snapshots | cheap point-in-time views that survive later writes and compactions |
| Server | threaded TCP server speaking a RESP-style protocol; a blocking `Client` |
| Operations | `verify`, `backup`, `restore`, latency histograms, write amplification, event tracing |
| Durability | crash recovery from the log; manifest replaced atomically; OS file lock released even by `kill -9` |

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
println!("{}", db.stats()); // counters, latencies, cache and compaction figures
```

Share one database between threads, take snapshots, serve it over TCP, and
back it up while it runs:

```rust
use stratum::{restore, verify_dir, Options, Server, SharedDb, SyncMode};

let db = SharedDb::open("./data", Options::new().sync(SyncMode::Always))?;
db.put(b"k", b"before")?;
let snap = db.snapshot();                // frozen view
db.put(b"k", b"after")?;
assert_eq!(snap.get(b"k")?, Some(b"before".to_vec()));
assert_eq!(db.get(b"k")?, Some(b"after".to_vec()));

let writer = db.clone();                 // clones share one engine
std::thread::spawn(move || writer.put(b"from-thread", b"1").unwrap());

let server = Server::bind("127.0.0.1:7878", db.clone())?;
std::thread::spawn(move || server.serve());

db.backup("/backups/today")?;
assert!(verify_dir("/backups/today")?.is_ok());
restore("/backups/today".as_ref(), "./data-copy".as_ref())?;
db.shutdown()?;                          // flush and stop the worker
```

`Options` controls the memtable size that triggers a flush, WAL sync
behaviour (`SyncMode::None` or `SyncMode::Always`), block size, bloom filter
density, the block cache size, the level 0 compaction trigger, per-level size
budgets, the number of levels and an optional `Tracer`.

## Command line

```bash
cargo install --path .

stratum --path ./data put greeting "hello, world"
stratum --path ./data get greeting
stratum --path ./data delete greeting
stratum --path ./data import pairs.txt     # key=value per line
stratum --path ./data export backup.txt
stratum --path ./data scan --from user:100 --to user:200 --limit 20
stratum --path ./data scan --prefix user: --keys-only --reverse
stratum --path ./data flush
stratum --path ./data compact --full       # merge everything, drop tombstones
stratum --path ./data tables               # also: manifest, stats, dump, keys
```

Check, back up and restore (see [`docs/OPERATIONS.md`](docs/OPERATIONS.md)):

```bash
stratum --path ./data verify                 # exit 4 if any checksum fails
stratum --path ./data backup /backups/today  # consistent, hard-linked
stratum restore /backups/today ./data-copy   # verified, independent copy
stratum --path ./data --trace flush          # engine events on stderr
```

Serve a database over TCP and talk to it (see [`docs/PROTOCOL.md`](docs/PROTOCOL.md)):

```bash
stratum --path ./data serve --addr 127.0.0.1:7878 &
stratum client --addr 127.0.0.1:7878 set greeting hello
stratum client --addr 127.0.0.1:7878 get greeting
stratum client --addr 127.0.0.1:7878 scan PREFIX user: LIMIT 10
printf 'PING\r\n' | nc 127.0.0.1 7878     # plain RESP works too
```

Add `--sync` to fsync after every write, `--memtable-bytes N` to change the
flush threshold, `--cache-bytes N` to size the block cache and
`--no-compaction` to stop flushes from compacting automatically.

## Docker

```bash
docker build -t stratum .
docker run -d --name stratum -p 127.0.0.1:7878:7878 -v stratum-data:/data stratum
stratum client --addr 127.0.0.1:7878 set greeting hello
```

or `docker compose up -d`. The image runs the server as an unprivileged user
under `tini`, keeps data on a volume and has a health check. The server has
**no authentication or encryption**, so bind it to localhost or put it behind
something that provides both. Details, including how to run with `--sync`, are
in [`docs/OPERATIONS.md`](docs/OPERATIONS.md).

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

Snapshots work because tables are immutable and the memtable is copy-on-write;
see [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for the design and
[`docs/FORMAT.md`](docs/FORMAT.md) for every byte on disk.

## Performance

Measured on one laptop (see [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md) for the
method, the full table and the caveats): about 250 thousand sequential puts a
second, 90 thousand random reads that hit, 2.2 million absent-key probes a
second thanks to the bloom filters, and 1.9 million entries a second in a full
scan. Each durable write (fsync) costs about 4 ms on that machine. Run
`make bench` to measure your own.

## Limitations

- **Unix only.** Table reads use `pread` and the directory lock uses `flock`.
  The minimum Rust version is 1.89 (`File::try_lock`).
- **One writer process.** A directory can be open in one process at a time;
  a second open fails with `Busy`.
- **No signal handling.** The crate has no dependencies and forbids `unsafe`,
  so it cannot trap SIGTERM. A stop is abrupt and the next start recovers from
  the log; use `--sync` if no acknowledged write may be lost.
- **Server is unauthenticated** and uses one thread per connection with a
  configurable connection limit.
- **Reverse scans buffer** their range in memory instead of streaming.
- **No compression** and no column families or transactions beyond atomic
  batches and snapshot reads.
- Sequence numbers are an in-memory logical clock and restart at 0 on open.

## Layout

```
src/
  checksum.rs, encoding.rs   CRC-32C, varints, length-prefixed bytes
  wal/                       write-ahead log: record format, writer, reader
  memtable.rs, bloom.rs      ordered in-memory table, bloom filter
  sstable/                   blocks, index, footer, builder, reader, range iterator
  manifest.rs                the atomically replaced list of live tables
  compaction.rs, iter.rs     which tables to merge; merge iterator and Scan
  cache.rs                   byte-budgeted LRU and the shared block cache
  db.rs, options.rs, batch.rs   the engine, its options, atomic batches
  shared.rs, snapshot.rs     thread-safe handle with background worker; snapshots
  protocol.rs, server.rs, client.rs   RESP-style protocol, TCP server, client
  backup.rs, verify.rs       backup/restore and offline integrity check
  metrics.rs, trace.rs       latency histograms and counters; event tracing
  lock.rs, files.rs          directory flock; file naming
  bin/stratum.rs             the command line tool
examples/                    basic, counter, range_scan, server_client, throughput, bench
tests/                       integration, model, crash, fuzz, concurrency, server tests
docs/                        FORMAT, ARCHITECTURE, PROTOCOL, OPERATIONS, BENCHMARKS, ROADMAP
```

## Development

```bash
make check     # fmt-check, clippy -D warnings, tests, rustdoc without warnings
make bench     # benchmark harness
make doc       # open the rustdoc
make docker    # build the container image
```

See [`CONTRIBUTING.md`](CONTRIBUTING.md). Changes are listed in
[`CHANGELOG.md`](CHANGELOG.md).

## License

MIT, see [LICENSE](LICENSE).
