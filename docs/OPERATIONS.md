# Operating Stratum

## Backups

```bash
stratum --path ./data backup /backups/2026-10-19
stratum --path /backups/2026-10-19 verify
stratum restore /backups/2026-10-19 ./data-restored
```

`backup` is consistent: it flushes the log, then hard-links every live table
into the destination (tables are immutable) and copies `MANIFEST` and
`wal.log`. A backup therefore costs almost no extra disk space while the
source still holds the same tables, and it is an ordinary database directory
that opens as-is. If the destination is on another file system the tables are
copied instead.

The destination must not exist or must be empty. It is built under a
`.partial-<pid>` name and renamed into place, so an interrupted backup never
looks complete.

`restore` verifies the backup first, copies (never links) the files into a
new directory, verifies the copy, then renames it into place. The restored
database is independent of the backup.

From code: `Db::backup(dest)`, `SharedDb::backup(dest)` and
`stratum::restore(backup, dest)`. `SharedDb::backup` blocks writers and
maintenance for the duration of the copy but not readers.

## Verifying

`stratum --path DIR verify` reads every checksummed byte without opening the
database: it takes no lock and changes nothing, so it is safe on a live
directory and on backups. It checks:

- the manifest decodes, its checksum matches and its invariants hold;
- each listed table exists, every block checksum matches, keys are strictly
  increasing, the bloom filter accepts every stored key, and entry count,
  size and key range agree with the manifest;
- the log's records all decode (a partial final record is a warning);
- stray `.sst` files not in the manifest (warning).

Exit status is 0 when clean and 4 when damaged. Library form:
`stratum::verify_dir(dir)` returns a `VerifyReport`.

## What survives a crash

| failure                               | outcome on next open |
| ------------------------------------- | -------------------- |
| process killed mid-append             | log truncated to the last whole record; earlier writes kept |
| power loss, `SyncMode::None`          | writes since the last OS flush may be lost; state is still a prefix of history |
| power loss, `SyncMode::Always`        | every acknowledged write survives |
| crash after a table is written, before the manifest names it | table is an orphan and is deleted |
| crash mid-manifest write              | `MANIFEST.tmp` is deleted; the old manifest is intact (atomic rename) |
| crash during compaction               | old tables stay live; half-written outputs are orphans |
| a bit flips in a table block, index or bloom block | the checksum catches it; reads return an error, never a wrong value |
| a bit flips in the middle of the log  | open fails with a corruption error (data after it cannot be trusted) |

`tests/crash.rs` checks these by truncating and bit-flipping the log, the
manifest and a table at every offset, and `tests/fuzz.rs` throws seeded
mutations at every decoder.

## Metrics

`stats` (and the server's `STATS`) print latency summaries for puts, gets,
deletes, batches, flushes and compactions: count, mean, p50, p99 and max in
microseconds. Percentiles come from power-of-two buckets, so they are upper
bounds accurate to a factor of two. Also reported: bytes flushed, bytes read
and written by compaction, write amplification
(`(flushed + compaction written) / flushed`) and the block cache hit rate.
Counters start at zero each time a database is opened.

## Tracing

```rust
use std::sync::Arc;
use stratum::{CollectingTracer, Options};

let tracer = Arc::new(CollectingTracer::new());
let options = Options::new().tracer(tracer.clone());
```

A `Tracer` receives `Event::Opened`, `Flushed`, `Compacted`, `BackedUp` and
`BackgroundFailed` on the thread that did the work. Keep it quick and never
call back into the database from it. `--trace` on the CLI prints the same
events to standard error with `StderrTracer`.

## Background failures

If the worker thread's flush or compaction fails (disk full, permissions),
`SharedDb` refuses further writes and keeps serving reads.
`background_error()` shows why; fix the cause, then call
`clear_background_error()`.

## Running in a container

```bash
docker build -t stratum .
docker run -d --name stratum -p 127.0.0.1:7878:7878 -v stratum-data:/data stratum
stratum client --addr 127.0.0.1:7878 set greeting hello
```

Or `docker compose up -d`, which does the same with a named volume.

- The image runs `stratum --path /data/db serve --addr 0.0.0.0:7878` as the
  unprivileged `stratum` user, under `tini` as process 1. Keep the data on a
  volume; the container's own file system disappears with the container.
- The server has no authentication or encryption. Bind it to localhost, as
  above, or put it behind something that provides both; do not publish the
  port to an untrusted network.
- Stratum does not trap signals (the crate forbids `unsafe` and has no signal
  dependency). `docker stop` ends the process at once and the next start
  recovers from the log, so writes since the last log flush can be lost.
  For zero loss on a hard stop, start the server with the global `--sync`
  flag, at the cost of one `fsync` per write (see `docs/BENCHMARKS.md`):

  ```bash
  docker run -d -v stratum-data:/data --entrypoint tini stratum -- \
    stratum --path /data/db --sync serve --addr 0.0.0.0:7878
  ```

- The directory lock is an OS file lock, so restarting or killing the
  container never leaves a lock behind.
- The health check runs `stratum client PING` against the local port.
