# Wire protocol

`stratum serve` speaks a small subset of RESP (the Redis serialization
protocol), so `redis-cli`-style tooling and plain `nc` both work.

## Values

```
+OK\r\n                       simple string
-ERR message\r\n              error
:42\r\n                       integer
$5\r\nhello\r\n               bulk string (binary safe)
$-1\r\n                       null
*2\r\n$1\r\na\r\n$1\r\nb\r\n  array
```

## Requests

A request is an array of bulk strings:

```
*3\r\n$3\r\nSET\r\n$5\r\ngreet\r\n$5\r\nhello\r\n
```

For use with `nc` or `telnet`, a single line of space-separated words is also
accepted. Words may be quoted with `"..."` (supporting `\n \r \t \\ \" \xNN`)
or `'...'`.

Requests may be pipelined: send several without waiting. Replies come back in
order.

## Limits

| item                      | limit       |
| ------------------------- | ----------- |
| header or inline line     | 64 KiB      |
| bulk string               | 16 MiB      |
| arguments / array length  | 1 048 576   |
| reply nesting (client)    | 8 levels    |
| concurrent connections    | 256 (configurable) |

A violation of the framing rules gets an error reply and closes only that
connection. A command-level error (`-ERR ...`) keeps the connection open.

## Commands

Command names are case-insensitive. Keys and values are binary safe; keys
must be non-empty and at most 65 535 bytes.

| command | reply |
| ------- | ----- |
| `PING` | `+PONG` |
| `GET key` | bulk value, or null when absent |
| `SET key value` | `+OK` |
| `DEL key [key ...]` | integer: how many keys existed |
| `EXISTS key [key ...]` | integer: how many exist |
| `MGET key [key ...]` | array of bulk or null, from one consistent snapshot |
| `MSET key value [key value ...]` | `+OK`, applied atomically |
| `SCAN [FROM k] [TO k] [PREFIX p] [LIMIT n] [REVERSE] [KEYS]` | array; keys only with `KEYS`, otherwise alternating key and value |
| `STATS` | bulk text of counters, one per line |
| `FLUSH` | `+OK` after the memtable is written to a table |
| `COMPACT [FULL]` | integer: compactions run |
| `SEQ` | integer: the current sequence number |
| `QUIT` | `+OK`, then the server closes the connection |

`SCAN` returns at most `LIMIT` rows (default 1000, maximum 100 000). `FROM` is
inclusive, `TO` exclusive, and `PREFIX` cannot be combined with either.

## Consistency

`MGET` and `SCAN` each run against a single snapshot, so they never mix
versions of an `MSET`. Every successful write is visible to every connection
as soon as the reply is sent.

## Shutdown

Stopping the server (SIGINT or `ServerHandle::shutdown`) stops accepting
connections, lets in-flight requests finish, joins all connection threads and
flushes the log.
