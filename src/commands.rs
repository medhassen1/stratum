//! Command execution: turns a parsed request into a reply.
//!
//! This layer knows the command set but nothing about sockets, so it can be
//! tested directly against a [`SharedDb`]. See `docs/PROTOCOL.md` for the
//! command reference.

use crate::batch::WriteBatch;
use crate::error::Error;
use crate::protocol::Value;
use crate::shared::SharedDb;

/// One key and its value.
type Row = (Vec<u8>, Vec<u8>);

/// The outcome of one command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub value: Value,
    /// True when the connection should close after this reply is sent.
    pub close: bool,
}

impl Reply {
    fn ok(value: Value) -> Reply {
        Reply {
            value,
            close: false,
        }
    }

    fn error(msg: impl Into<String>) -> Reply {
        Reply::ok(Value::error(format!("ERR {}", msg.into())))
    }
}

impl From<Error> for Reply {
    fn from(e: Error) -> Reply {
        Reply::error(e.to_string())
    }
}

fn wrong_arity(name: &str) -> Reply {
    Reply::error(format!(
        "wrong number of arguments for '{}' command",
        name.to_ascii_lowercase()
    ))
}

/// Run one command. `args[0]` is the command name, matched case-insensitively.
pub fn execute(db: &SharedDb, args: &[Vec<u8>]) -> Reply {
    let Some((name, rest)) = args.split_first() else {
        return Reply::error("empty command");
    };
    let upper = String::from_utf8_lossy(name).to_ascii_uppercase();
    match upper.as_str() {
        "PING" => ping(rest),
        "GET" => get(db, rest),
        "SET" => set(db, rest),
        "DEL" => del(db, rest),
        "EXISTS" => exists(db, rest),
        "MGET" => mget(db, rest),
        "MSET" => mset(db, rest),
        "SCAN" => scan(db, rest),
        "STATS" => stats(db, rest),
        "FLUSH" => flush(db, rest),
        "COMPACT" => compact(db, rest),
        "SEQ" => seq(db, rest),
        "QUIT" => Reply {
            value: Value::ok(),
            close: true,
        },
        _ => Reply::error(format!(
            "unknown command '{}'",
            String::from_utf8_lossy(name)
                .chars()
                .take(64)
                .collect::<String>()
        )),
    }
}

fn ping(args: &[Vec<u8>]) -> Reply {
    match args {
        [] => Reply::ok(Value::Simple("PONG".into())),
        [msg] => Reply::ok(Value::bulk(msg.clone())),
        _ => wrong_arity("ping"),
    }
}

fn get(db: &SharedDb, args: &[Vec<u8>]) -> Reply {
    let [key] = args else {
        return wrong_arity("get");
    };
    match db.get(key) {
        Ok(v) => Reply::ok(Value::optional(v)),
        Err(e) => e.into(),
    }
}

fn set(db: &SharedDb, args: &[Vec<u8>]) -> Reply {
    let [key, value] = args else {
        return wrong_arity("set");
    };
    match db.put(key, value) {
        Ok(()) => Reply::ok(Value::ok()),
        Err(e) => e.into(),
    }
}

fn as_slices(args: &[Vec<u8>]) -> Vec<&[u8]> {
    args.iter().map(|a| a.as_slice()).collect()
}

fn del(db: &SharedDb, args: &[Vec<u8>]) -> Reply {
    if args.is_empty() {
        return wrong_arity("del");
    }
    match db.delete_many(&as_slices(args)) {
        Ok(n) => Reply::ok(Value::Integer(n as i64)),
        Err(e) => e.into(),
    }
}

fn exists(db: &SharedDb, args: &[Vec<u8>]) -> Reply {
    if args.is_empty() {
        return wrong_arity("exists");
    }
    match db.multi_get(&as_slices(args)) {
        Ok(found) => Reply::ok(Value::Integer(found.iter().flatten().count() as i64)),
        Err(e) => e.into(),
    }
}

fn mget(db: &SharedDb, args: &[Vec<u8>]) -> Reply {
    if args.is_empty() {
        return wrong_arity("mget");
    }
    match db.multi_get(&as_slices(args)) {
        Ok(found) => Reply::ok(Value::Array(
            found.into_iter().map(Value::optional).collect(),
        )),
        Err(e) => e.into(),
    }
}

/// `MSET k1 v1 k2 v2 ...` applies every pair as one atomic batch.
fn mset(db: &SharedDb, args: &[Vec<u8>]) -> Reply {
    if args.is_empty() || !args.len().is_multiple_of(2) {
        return wrong_arity("mset");
    }
    let mut batch = WriteBatch::new();
    for pair in args.chunks(2) {
        batch.put(&pair[0], &pair[1]);
    }
    match db.write(&batch) {
        Ok(()) => Reply::ok(Value::ok()),
        Err(e) => e.into(),
    }
}

fn stats(db: &SharedDb, args: &[Vec<u8>]) -> Reply {
    if !args.is_empty() {
        return wrong_arity("stats");
    }
    Reply::ok(Value::bulk(db.stats().to_string()))
}

fn flush(db: &SharedDb, args: &[Vec<u8>]) -> Reply {
    if !args.is_empty() {
        return wrong_arity("flush");
    }
    match db.flush() {
        Ok(()) => Reply::ok(Value::ok()),
        Err(e) => e.into(),
    }
}

/// `COMPACT [FULL]`: replies with how many compactions ran. `FULL` merges
/// everything into the bottom level and replies 1, or 0 if nothing needed it.
fn compact(db: &SharedDb, args: &[Vec<u8>]) -> Reply {
    let full = match args {
        [] => false,
        [opt] if opt.eq_ignore_ascii_case(b"FULL") => true,
        _ => return wrong_arity("compact"),
    };
    let result = if full {
        db.compact_all().map(|report| usize::from(report.is_some()))
    } else {
        db.compact()
    };
    match result {
        Ok(n) => Reply::ok(Value::Integer(n as i64)),
        Err(e) => e.into(),
    }
}

/// The database's logical clock, handy for checking that writes landed.
fn seq(db: &SharedDb, args: &[Vec<u8>]) -> Reply {
    if !args.is_empty() {
        return wrong_arity("seq");
    }
    Reply::ok(Value::Integer(db.sequence() as i64))
}

/// Rows returned by `SCAN` when no `LIMIT` is given.
pub const DEFAULT_SCAN_LIMIT: usize = 1000;
/// The most rows one `SCAN` may return.
pub const MAX_SCAN_LIMIT: usize = 100_000;

/// `SCAN [FROM key] [TO key] [PREFIX p] [LIMIT n] [REVERSE] [KEYS]`
///
/// Replies with an array of `[key, value]` pairs, or of bare keys with `KEYS`.
/// `FROM` is inclusive, `TO` exclusive. `PREFIX` cannot be combined with
/// `FROM` or `TO`.
fn scan(db: &SharedDb, args: &[Vec<u8>]) -> Reply {
    let mut from: Option<&[u8]> = None;
    let mut to: Option<&[u8]> = None;
    let mut prefix: Option<&[u8]> = None;
    let mut limit = DEFAULT_SCAN_LIMIT;
    let (mut reverse, mut keys_only) = (false, false);
    let mut i = 0;
    while i < args.len() {
        let option = String::from_utf8_lossy(&args[i]).to_ascii_uppercase();
        let mut value = |what: &str| -> Result<&[u8], Reply> {
            i += 1;
            args.get(i)
                .map(|v| v.as_slice())
                .ok_or_else(|| Reply::error(format!("{what} needs a value")))
        };
        match option.as_str() {
            "FROM" => match value("FROM") {
                Ok(v) => from = Some(v),
                Err(r) => return r,
            },
            "TO" => match value("TO") {
                Ok(v) => to = Some(v),
                Err(r) => return r,
            },
            "PREFIX" => match value("PREFIX") {
                Ok(v) => prefix = Some(v),
                Err(r) => return r,
            },
            "LIMIT" => {
                let raw = match value("LIMIT") {
                    Ok(v) => v,
                    Err(r) => return r,
                };
                match std::str::from_utf8(raw)
                    .ok()
                    .and_then(|t| t.parse::<usize>().ok())
                {
                    Some(n) if (1..=MAX_SCAN_LIMIT).contains(&n) => limit = n,
                    _ => return Reply::error(format!("LIMIT must be 1 to {MAX_SCAN_LIMIT}")),
                }
            }
            "REVERSE" => reverse = true,
            "KEYS" => keys_only = true,
            other => return Reply::error(format!("unknown SCAN option '{other}'")),
        }
        i += 1;
    }
    if prefix.is_some() && (from.is_some() || to.is_some()) {
        return Reply::error("PREFIX cannot be combined with FROM or TO");
    }

    let (start, end) = match prefix {
        Some(p) => (Some(p), crate::db::Db::prefix_end(p)),
        None => (from, to.map(|t| t.to_vec())),
    };
    let rows: Result<Vec<Row>, Error> = if reverse {
        db.scan_reverse(start, end.as_deref()).map(|mut rows| {
            rows.truncate(limit);
            rows
        })
    } else {
        db.scan(start, end.as_deref())
            .and_then(|scan| scan.take(limit).collect())
    };
    match rows {
        Ok(rows) => Reply::ok(Value::Array(
            rows.into_iter()
                .map(|(k, v)| {
                    if keys_only {
                        Value::Bulk(k)
                    } else {
                        Value::Array(vec![Value::Bulk(k), Value::Bulk(v)])
                    }
                })
                .collect(),
        )),
        Err(e) => e.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::Options;

    fn db(name: &str) -> SharedDb {
        let dir = std::env::temp_dir().join(format!("stratum-cmd-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        SharedDb::open(dir, Options::default()).unwrap()
    }

    fn run(db: &SharedDb, line: &str) -> Value {
        let args: Vec<Vec<u8>> = line.split(' ').map(|w| w.as_bytes().to_vec()).collect();
        execute(db, &args).value
    }

    fn err_text(v: &Value) -> &str {
        match v {
            Value::Error(m) => m,
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[test]
    fn ping_with_and_without_a_message() {
        let db = db("ping");
        assert_eq!(run(&db, "PING"), Value::Simple("PONG".into()));
        assert_eq!(run(&db, "ping hello"), Value::bulk("hello"));
        assert!(err_text(&run(&db, "PING a b")).contains("wrong number"));
    }

    #[test]
    fn set_get_del_exists() {
        let db = db("basic");
        assert_eq!(run(&db, "GET k"), Value::Null);
        assert_eq!(run(&db, "SET k v"), Value::ok());
        assert_eq!(run(&db, "get k"), Value::bulk("v"));
        assert_eq!(run(&db, "EXISTS k nope k"), Value::Integer(2));
        assert_eq!(run(&db, "DEL k nope"), Value::Integer(1));
        assert_eq!(run(&db, "DEL k"), Value::Integer(0));
        assert_eq!(run(&db, "GET k"), Value::Null);
    }

    #[test]
    fn arity_and_unknown_command_errors() {
        let db = db("errors");
        for line in ["GET", "GET a b", "SET a", "SET a b c", "DEL", "EXISTS"] {
            assert!(
                err_text(&run(&db, line)).contains("wrong number of arguments"),
                "{line}"
            );
        }
        assert_eq!(err_text(&run(&db, "FROB x")), "ERR unknown command 'FROB'");
        assert_eq!(execute(&db, &[]).value, Value::error("ERR empty command"));
    }

    #[test]
    fn engine_errors_become_error_replies() {
        let db = db("engine-errors");
        assert!(
            err_text(&execute(&db, &[b"SET".to_vec(), vec![], b"v".to_vec()]).value)
                .starts_with("ERR invalid argument")
        );
        db.shutdown().unwrap();
        assert!(err_text(&run(&db, "SET a b")).contains("closed"));
    }

    #[test]
    fn quit_closes_the_connection() {
        let db = db("quit");
        let reply = execute(&db, &[b"quit".to_vec()]);
        assert_eq!(
            reply,
            Reply {
                value: Value::ok(),
                close: true
            }
        );
        assert!(!execute(&db, &[b"PING".to_vec()]).close);
    }

    #[test]
    fn mget_returns_values_and_nulls_in_order() {
        let db = db("mget");
        run(&db, "SET a 1");
        run(&db, "SET c 3");
        assert_eq!(
            run(&db, "MGET a b c a"),
            Value::Array(vec![
                Value::bulk("1"),
                Value::Null,
                Value::bulk("3"),
                Value::bulk("1")
            ])
        );
        assert!(err_text(&run(&db, "MGET")).contains("wrong number"));
    }

    #[test]
    fn mset_is_all_or_nothing() {
        let db = db("mset");
        assert_eq!(run(&db, "MSET a 1 b 2 c 3"), Value::ok());
        assert_eq!(run(&db, "EXISTS a b c"), Value::Integer(3));
        assert!(err_text(&run(&db, "MSET a 1 b")).contains("wrong number"));
        assert!(err_text(&run(&db, "MSET")).contains("wrong number"));
        // An invalid key (empty) rejects the whole batch.
        let args = vec![
            b"MSET".to_vec(),
            b"ok".to_vec(),
            b"1".to_vec(),
            vec![],
            b"2".to_vec(),
        ];
        assert!(matches!(execute(&db, &args).value, Value::Error(_)));
        assert_eq!(run(&db, "GET ok"), Value::Null);
    }

    fn seed_scan(db: &SharedDb) {
        for (k, v) in [
            ("a1", "1"),
            ("a2", "2"),
            ("b1", "3"),
            ("b2", "4"),
            ("c1", "5"),
        ] {
            run(db, &format!("SET {k} {v}"));
        }
    }

    fn pairs(v: Value) -> Vec<(String, String)> {
        let Value::Array(rows) = v else {
            panic!("expected array, got {v:?}")
        };
        rows.into_iter()
            .map(|row| {
                let Value::Array(kv) = row else {
                    panic!("expected pair")
                };
                let (Value::Bulk(k), Value::Bulk(v)) = (&kv[0], &kv[1]) else {
                    panic!("bulk pair")
                };
                (
                    String::from_utf8_lossy(k).into_owned(),
                    String::from_utf8_lossy(v).into_owned(),
                )
            })
            .collect()
    }

    fn keys(v: Value) -> Vec<String> {
        let Value::Array(items) = v else {
            panic!("expected array, got {v:?}")
        };
        items
            .into_iter()
            .map(|i| match i {
                Value::Bulk(k) => String::from_utf8_lossy(&k).into_owned(),
                other => panic!("expected bulk, got {other:?}"),
            })
            .collect()
    }

    #[test]
    fn scan_everything_in_order() {
        let db = db("scan-all");
        seed_scan(&db);
        let rows = pairs(run(&db, "SCAN"));
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0], ("a1".into(), "1".into()));
        assert_eq!(rows[4], ("c1".into(), "5".into()));
    }

    #[test]
    fn scan_bounds_prefix_limit_reverse_and_keys() {
        let db = db("scan-opts");
        seed_scan(&db);
        assert_eq!(
            keys(run(&db, "SCAN FROM a2 TO c1 KEYS")),
            ["a2", "b1", "b2"]
        );
        assert_eq!(keys(run(&db, "scan prefix b keys")), ["b1", "b2"]);
        assert_eq!(keys(run(&db, "SCAN LIMIT 2 KEYS")), ["a1", "a2"]);
        assert_eq!(keys(run(&db, "SCAN REVERSE LIMIT 2 KEYS")), ["c1", "b2"]);
        assert_eq!(
            keys(run(&db, "SCAN FROM b1 REVERSE KEYS")),
            ["c1", "b2", "b1"]
        );
        assert_eq!(pairs(run(&db, "SCAN PREFIX zzz")), vec![]);
    }

    #[test]
    fn scan_option_errors() {
        let db = db("scan-errors");
        for line in [
            "SCAN LIMIT",
            "SCAN LIMIT 0",
            "SCAN LIMIT x",
            "SCAN LIMIT 100001",
            "SCAN FROM",
            "SCAN BOGUS",
            "SCAN PREFIX a FROM b",
            "SCAN FROM z TO a",
        ] {
            assert!(matches!(run(&db, line), Value::Error(_)), "{line}");
        }
    }

    #[test]
    fn stats_flush_seq_and_compact() {
        let db = db("maintenance");
        run(&db, "SET a 1");
        run(&db, "SET b 2");
        assert_eq!(run(&db, "SEQ"), Value::Integer(2));
        let Value::Bulk(text) = run(&db, "STATS") else {
            panic!("stats is a bulk string")
        };
        let text = String::from_utf8(text).unwrap();
        assert!(text.contains("puts:               2"), "{text}");
        assert_eq!(run(&db, "FLUSH"), Value::ok());
        assert_eq!(db.stats().num_tables, 1);
        assert_eq!(run(&db, "COMPACT"), Value::Integer(0));
        assert_eq!(
            run(&db, "COMPACT FULL"),
            Value::Integer(1),
            "moves the level 0 table to the bottom"
        );
        assert_eq!(
            run(&db, "COMPACT FULL"),
            Value::Integer(0),
            "a lone bottom table needs no rewrite"
        );
        run(&db, "SET c 3");
        run(&db, "FLUSH");
        assert_eq!(run(&db, "compact full"), Value::Integer(1));
        assert_eq!(db.stats().num_tables, 1);
        for line in [
            "STATS x",
            "FLUSH x",
            "SEQ x",
            "COMPACT NOW",
            "COMPACT FULL x",
        ] {
            assert!(matches!(run(&db, line), Value::Error(_)), "{line}");
        }
    }
}
