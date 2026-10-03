//! Command line tool for inspecting and editing a Stratum database.
//!
//! ```text
//! stratum --path DIR [--sync] <command> [args]
//!
//!   put <key> <value>     store a value
//!   get <key>             print a value (exit 1 if absent)
//!   delete <key>          remove a key
//!   dump                  print every key=value pair
//!   stats                 print counters and sizes
//!   flush                 write the memtable to an SSTable
//! ```

use std::io::{self, Write};
use std::process::ExitCode;

use stratum::{Db, Error, Options, SyncMode};

const USAGE: &str = "usage: stratum --path <dir> [--sync] [--memtable-bytes <n>] <command> [args]

commands:
  put <key> <value>    store a value
  get <key>            print a value; exits 1 if the key is absent
  delete <key>         remove a key
  dump                 print every live key=value pair
  stats                print counters and sizes
  flush                write the memtable to an SSTable
  help                 show this message";

#[derive(Debug)]
struct Cli {
    path: String,
    options: Options,
    command: Command,
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Put { key: String, value: String },
    Get { key: String },
    Delete { key: String },
    Dump,
    Stats,
    Flush,
    Help,
}

fn parse_args(args: &[String]) -> Result<Cli, String> {
    let mut path: Option<String> = None;
    let mut options = Options::default();
    let mut positional: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--path" | "-p" => {
                i += 1;
                path = Some(args.get(i).ok_or("--path needs a value")?.clone());
            }
            "--sync" => options = options.sync(SyncMode::Always),
            "--memtable-bytes" => {
                i += 1;
                let raw = args.get(i).ok_or("--memtable-bytes needs a value")?;
                let n: usize = raw.parse().map_err(|_| format!("bad number: {raw}"))?;
                options = options.memtable_bytes(n);
            }
            "--help" | "-h" => {
                return Ok(Cli {
                    path: String::new(),
                    options,
                    command: Command::Help,
                })
            }
            _ if a.starts_with('-') => return Err(format!("unknown flag {a}")),
            _ => positional.push(a),
        }
        i += 1;
    }

    let command = match positional.as_slice() {
        ["put", key, value] => Command::Put {
            key: key.to_string(),
            value: value.to_string(),
        },
        ["get", key] => Command::Get {
            key: key.to_string(),
        },
        ["delete", key] | ["del", key] | ["rm", key] => Command::Delete {
            key: key.to_string(),
        },
        ["dump"] => Command::Dump,
        ["stats"] => Command::Stats,
        ["flush"] => Command::Flush,
        ["help"] => Command::Help,
        [] => return Err("missing command".into()),
        [cmd, ..] => return Err(format!("unknown command or wrong arguments: {cmd}")),
    };
    if command == Command::Help {
        return Ok(Cli {
            path: String::new(),
            options,
            command,
        });
    }
    let path = path.ok_or("--path is required")?;
    Ok(Cli {
        path,
        options,
        command,
    })
}

fn run(cli: Cli) -> Result<ExitCode, Error> {
    if cli.command == Command::Help {
        println!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    let mut db = Db::open(&cli.path, cli.options)?;
    let stdout = io::stdout();
    let mut out = stdout.lock();
    match cli.command {
        Command::Put { key, value } => {
            db.put(key.as_bytes(), value.as_bytes())?;
            db.sync()?;
        }
        Command::Get { key } => match db.get(key.as_bytes())? {
            Some(v) => {
                out.write_all(&v)?;
                out.write_all(b"\n")?;
            }
            None => return Ok(ExitCode::from(1)),
        },
        Command::Delete { key } => {
            db.delete(key.as_bytes())?;
            db.sync()?;
        }
        Command::Dump => {
            for (k, v) in db.dump()? {
                writeln!(
                    out,
                    "{}={}",
                    String::from_utf8_lossy(&k),
                    String::from_utf8_lossy(&v)
                )?;
            }
        }
        Command::Stats => {
            let s = db.stats();
            writeln!(out, "path:               {}", db.path().display())?;
            writeln!(out, "memtable entries:   {}", s.memtable_entries)?;
            writeln!(out, "memtable bytes:     {}", s.memtable_bytes)?;
            writeln!(out, "wal bytes:          {}", s.wal_bytes)?;
            writeln!(out, "sstables:           {}", s.num_tables)?;
            writeln!(out, "sstable bytes:      {}", s.table_bytes)?;
            writeln!(out, "sstable entries:    {}", s.table_entries)?;
            writeln!(out, "recovered records:  {}", s.recovered_records)?;
            writeln!(out, "recovered torn wal: {}", s.recovered_truncated)?;
        }
        Command::Flush => db.flush()?,
        Command::Help => unreachable!(),
    }
    out.flush()?;
    db.close()?;
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cli = match parse_args(&args) {
        Ok(cli) => cli,
        Err(msg) => {
            eprintln!("error: {msg}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(3)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn parses_commands() {
        let cli = parse_args(&args("--path /tmp/x put k v")).unwrap();
        assert_eq!(cli.path, "/tmp/x");
        assert_eq!(
            cli.command,
            Command::Put {
                key: "k".into(),
                value: "v".into()
            }
        );
        assert_eq!(
            parse_args(&args("-p d get k")).unwrap().command,
            Command::Get { key: "k".into() }
        );
        assert_eq!(
            parse_args(&args("-p d rm k")).unwrap().command,
            Command::Delete { key: "k".into() }
        );
        assert_eq!(
            parse_args(&args("-p d dump")).unwrap().command,
            Command::Dump
        );
        assert_eq!(
            parse_args(&args("-p d stats")).unwrap().command,
            Command::Stats
        );
        assert_eq!(
            parse_args(&args("-p d flush")).unwrap().command,
            Command::Flush
        );
        assert_eq!(parse_args(&args("help")).unwrap().command, Command::Help);
        assert_eq!(parse_args(&args("--help")).unwrap().command, Command::Help);
    }

    #[test]
    fn parses_flags() {
        let cli = parse_args(&args("--path d --sync --memtable-bytes 2048 stats")).unwrap();
        assert_eq!(cli.options.sync, SyncMode::Always);
        assert_eq!(cli.options.memtable_bytes, 2048);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse_args(&args("put k v")).is_err());
        assert!(parse_args(&args("--path d")).is_err());
        assert!(parse_args(&args("--path d put k")).is_err());
        assert!(parse_args(&args("--path d frobnicate")).is_err());
        assert!(parse_args(&args("--path d --bogus stats")).is_err());
        assert!(parse_args(&args("--path d --memtable-bytes x stats")).is_err());
        assert!(parse_args(&args("--path")).is_err());
    }
}
