# Benchmarks

Recorded with `examples/bench.rs`. One run, not an average, on a laptop under
WSL2, so treat the absolute numbers as an order of magnitude and compare only
against runs on the same machine.

```bash
cargo run --release --example bench -- --keys 500000 --sync-keys 1000 --dir target/bench-data
```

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

| workload | ops | seconds | ops/sec | MB/sec | notes |
| --- | ---: | ---: | ---: | ---: | --- |
| fill sequential | 500000 | 1.970 | 253843 | 29.4 |  |
| overwrite random | 500000 | 3.976 | 125741 | 14.6 | 45 compactions, write amp 3.92 |
| write batches of 100 | 500000 | 3.555 | 140636 | 16.3 |  |
| read random (hit) | 200000 | 2.015 | 99280 | 11.5 | 200000 found; 29 tables [0, 0, 0, 29] |
| read random (miss) | 200000 | 0.044 | 4497170 | 0.0 | 0 false hits (bloom filters) |
| scan everything | 500000 | 0.242 | 2068747 | 240.0 |  |
| scan 100 from random key (x1000) | 100000 | 0.094 | 1066690 | 123.7 |  |
| fill with fsync per write | 1000 | 3.853 | 260 | 0.0 | SyncMode::Always |
| concurrent reads | 200000 | 0.666 | 300427 | 34.8 | 4 threads, 200000 found |
| concurrent writes | 125000 | 0.367 | 340454 | 39.5 | 4 threads, background maintenance |

## Reading the numbers

- **Writes** are bound by CPU, not disk: each put appends to a buffered log
  and inserts into a `BTreeMap`. Overwrites cost more because they trigger
  flushes and compaction (write amplification 3.9 over the run).
- **fsync per write** shows what durability costs: about 260 writes a second
  here, entirely the virtual disk's fsync latency. Batching (`WriteBatch`) or
  `SyncMode::None` with an occasional `sync()` avoids it.
- **Missing keys** are 45 times faster than present keys because the bloom
  filters (10 bits per key, about 1% false positives) skip nearly every table;
  zero of 200 000 probes reached disk.
- **Hits** read one block per table that passes the bloom filter. After
  `compact_all` the data sits in one level, so a hit touches a single table,
  but each lookup still decodes a 4 KiB block; the 8 MiB block cache holds a
  small fraction of this data set, so most hits go to the file system cache.
- **Concurrent reads** scale because readers share a read lock and a
  mutex-protected cache; four threads gave about 3x one thread's rate.

## Caveats

- `/tmp` on many Linux systems is tmpfs, where fsync is free. Always pass
  `--dir` pointing at the disk you care about.
- Numbers include process-level noise; run several times before drawing
  conclusions from differences under about 10%.
- The harness measures the engine in-process. Over the TCP server, expect
  per-request overhead from the protocol and one thread per connection.
