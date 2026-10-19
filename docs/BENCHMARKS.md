# Benchmarks

Recorded with `examples/bench.rs`. Each row is the **median of three
consecutive runs**; the "range" column gives the lowest and highest ops/sec
seen. The runs shared the machine with other build jobs (load average about
3 on 10 logical cores), so treat absolute numbers as an order of magnitude
and compare only against runs on the same machine.

```bash
make bench                      # default size
cargo run --release --example bench -- --keys 500000 --sync-keys 1000 --dir target/bench-data
```

Flags: `--keys N`, `--value-size N`, `--threads N`, `--sync-keys N`,
`--dir PATH`. Workloads run in order against one directory, each starting
from the state the previous one left.

## Environment

| item | value |
| --- | --- |
| CPU | 13th Gen Intel Core i5-13420H, 10 logical cores visible |
| Memory | about 9.7 GiB |
| OS | Linux 6.18 (WSL2) |
| Storage | ext4 on a virtual disk (`/dev/sdd`) |
| Compiler | rustc 1.98.1, `--release` with LTO |
| Data | 500 000 keys, 16-byte keys, 100-byte values (about 116 bytes per record) |
| Options | defaults except a 4 MiB memtable; no sync except in the fsync row |

## Results

| workload | ops | seconds | ops/sec | MB/sec | range (ops/sec) | notes |
| --- | ---: | ---: | ---: | ---: | --- | --- |
| fill sequential | 500000 | 1.944 | 257186 | 29.8 | 242252 to 258450 |  |
| overwrite random | 500000 | 4.230 | 118210 | 13.7 | 79811 to 124582 | 45 compactions, write amp 3.92 |
| write batches of 100 | 500000 | 3.672 | 136157 | 15.8 | 104471 to 136270 |  |
| read random (hit) | 200000 | 2.232 | 89620 | 10.4 | 89519 to 90474 | 200000 found; 200000 blocks looked up, 14% cache hits; 29 tables [0, 0, 0, 29] |
| read random (miss) | 200000 | 0.090 | 2217987 | 0.0 | 2039917 to 2374207 | 1727 blocks looked up for 200000 probes |
| scan everything | 500000 | 0.259 | 1930294 | 223.9 | 1886624 to 2041851 |  |
| scan 100 from random key (x1000) | 100000 | 0.100 | 1001373 | 116.2 | 758682 to 1065351 |  |
| fill with fsync per write | 1000 | 4.096 | 244 | 0.0 | 230 to 253 | SyncMode::Always |
| concurrent reads | 200000 | 0.614 | 325524 | 37.8 | 319408 to 336394 | 4 threads, 200000 found |
| concurrent writes | 125000 | 0.365 | 342192 | 39.7 | 299309 to 364196 | 4 threads, background maintenance |
| baseline: BTreeMap fill | 500000 | 0.155 | 3230943 | 374.8 | 2833506 to 3580665 | in memory, no durability |
| baseline: BTreeMap random read | 200000 | 0.193 | 1034970 | 120.1 | 997690 to 1284249 | 200000 found |
| baseline: append log + hash index fill | 500000 | 0.141 | 3556273 | 412.5 | 3213034 to 3749483 | buffered writes, no sync, no checksums |
| baseline: append log + hash index read | 200000 | 0.191 | 1044558 | 121.2 | 983102 to 1074874 | 200000 found; one pread each |

The first ten rows are Stratum. The four `baseline:` rows are reference
points, not storage engines:

- **BTreeMap** is an in-memory `std::collections::BTreeMap`: the ceiling for
  any ordered store, with no durability at all.
- **append log + hash index** is a bitcask-style design: records appended to
  one file through a buffered writer, an in-memory `HashMap` from key to file
  offset, reads by one `pread`. It has no ordering (so no scans), no
  checksums, no compaction, no recovery and no sync, and its index must fit
  in memory.

## Reading the numbers

- **Writes** run at roughly a quarter of a million puts a second. The bare
  append log is about 14 times faster, which is the price of what Stratum
  adds: a checksummed log record per write, an ordered memtable, flushes
  into sorted tables, and compaction. I have not profiled how that splits
  between the pieces, so this document does not claim one.
- **Overwrites** are slower than fills because they trigger compaction: 45
  compactions and a write amplification of 3.9 over the run. This is also the
  noisiest row (range above).
- **fsync per write** costs about 240 writes a second here, which is the
  virtual disk's fsync latency. `WriteBatch`, or `SyncMode::None` with an
  occasional `sync()`, avoids it.
- **Random reads that hit** run at about 90 thousand a second, around a
  tenth of a plain `pread` through a hash index. Each lookup reads and
  verifies one 4 KiB block and searches it; only 14% of block lookups were
  served by the 8 MiB block cache because the data set is far larger. After
  the full compaction the data sits in one level (29 tables), so a hit
  touches exactly one table.
- **Random reads that miss** are about 25 times faster than hits. The probed
  keys sort inside the stored key range (they are real keys with a byte
  appended), so only the bloom filters can rule tables out. Of 200 000
  probes only 1 727 reached a block (0.9%), in line with the roughly 1%
  false-positive rate of 10 bits per key.
- **Scans** are the strongest result: about 1.9 million entries a second for
  a full scan, since a scan reads blocks sequentially. A scan of 100 entries
  from a random key runs at about a million entries a second, so the seek
  cost is small.
- **Concurrent reads** with four threads reach about 3.6 times one thread's
  hit rate: readers share a read lock and a mutex-protected cache. Concurrent
  writes with four threads (while background maintenance runs) are
  comparable to the single-threaded fill, since writes serialize on the log.

## Caveats

- `/tmp` on many Linux systems is tmpfs, where fsync is free. Always pass
  `--dir` pointing at the disk you care about.
- Differences under about 10% are inside the run-to-run noise seen here.
- The harness measures the engine in-process. Over the TCP server, expect
  per-request overhead from the protocol and one thread per connection.
- The baselines are deliberately simple; a tuned engine such as RocksDB would
  beat Stratum on writes and compaction. This repository does not benchmark
  against one because that needs an external dependency.
