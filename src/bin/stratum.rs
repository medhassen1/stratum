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

use std::io::{self, Read, Write};
use std::process::ExitCode;

use stratum::{Db, Error, Options, SyncMode};

const USAGE: &str = "usage: stratum --path <dir> [--sync] [--memtable-bytes <n>] [--cache-bytes <n>] [--no-compaction] <command> [args]

commands:
  put <key> <value>    store a value
  get <key>            print a value; exits 1 if the key is absent
  delete <key>         remove a key
  dump                 print every live key=value pair
  keys                 print every live key
  stats                print counters and sizes
  flush                write the memtable to an SSTable
  tables               list SSTables with sizes and entry counts
  compact [--full]     run pending compactions, or merge everything with --full
  manifest             show the live table set: level, key range, size
  scan                 print key=value pairs in a range
                       [--from K] [--to K] [--prefix P] [--limit N] [--keys-only] [--reverse]
  import [file]        read key=value lines from a file or stdin
  export [file]        write key=value lines to a file or stdout
  help                 show this message
  version              print the crate version";

#[derive(Debug)]
struct Cli {
    path: String,
    options: Options,
    command: Command,
}

/// Options of the `scan` command.
#[derive(Debug, Default, PartialEq, Eq)]
struct ScanArgs {
    from: Option<String>,
    to: Option<String>,
    prefix: Option<String>,
    limit: Option<usize>,
    keys_only: bool,
    reverse: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Put { key: String, value: String },
    Get { key: String },
    Delete { key: String },
    Dump,
    Keys,
    Stats,
    Flush,
    Tables,
    Scan(ScanArgs),
    Compact { full: bool },
    Manifest,
    Import { file: Option<String> },
    Export { file: Option<String> },
    Help,
    Version,
}

fn parse_args(args: &[String]) -> Result<Cli, String> {
    let mut path: Option<String> = None;
    let mut options = Options::default();
    let mut positional: Vec<&str> = Vec::new();
    let mut scan = ScanArgs::default();
    let mut full = false;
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
            "--from" => {
                i += 1;
                scan.from = Some(args.get(i).ok_or("--from needs a value")?.clone());
            }
            "--to" => {
                i += 1;
                scan.to = Some(args.get(i).ok_or("--to needs a value")?.clone());
            }
            "--prefix" => {
                i += 1;
                scan.prefix = Some(args.get(i).ok_or("--prefix needs a value")?.clone());
            }
            "--limit" => {
                i += 1;
                let raw = args.get(i).ok_or("--limit needs a value")?;
                scan.limit = Some(raw.parse().map_err(|_| format!("bad number: {raw}"))?);
            }
            "--full" => full = true,
            "--no-compaction" => options = options.l0_compaction_trigger(0),
            "--cache-bytes" => {
                i += 1;
                let raw = args.get(i).ok_or("--cache-bytes needs a value")?;
                let n: usize = raw.parse().map_err(|_| format!("bad number: {raw}"))?;
                options = options.block_cache_bytes(n);
            }
            "--keys-only" => scan.keys_only = true,
            "--reverse" => scan.reverse = true,
            "--help" | "-h" => {
                return Ok(Cli {
                    path: String::new(),
                    options,
                    command: Command::Help,
                })
            }
            "--version" | "-V" => {
                return Ok(Cli {
                    path: String::new(),
                    options,
                    command: Command::Version,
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
        ["keys"] => Command::Keys,
        ["stats"] => Command::Stats,
        ["flush"] => Command::Flush,
        ["tables"] => Command::Tables,
        ["scan"] => Command::Scan(scan),
        ["compact"] => Command::Compact { full },
        ["manifest"] => Command::Manifest,
        ["import"] => Command::Import { file: None },
        ["import", file] => Command::Import {
            file: Some(file.to_string()),
        },
        ["export"] => Command::Export { file: None },
        ["export", file] => Command::Export {
            file: Some(file.to_string()),
        },
        ["help"] => Command::Help,
        ["version"] => Command::Version,
        [] => return Err("missing command".into()),
        [cmd, ..] => return Err(format!("unknown command or wrong arguments: {cmd}")),
    };
    if matches!(command, Command::Help | Command::Version) {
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
    if cli.command == Command::Version {
        println!("stratum {}", env!("CARGO_PKG_VERSION"));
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
        Command::Keys => {
            for (k, _) in db.dump()? {
                writeln!(out, "{}", String::from_utf8_lossy(&k))?;
            }
        }
        Command::Stats => {
            writeln!(out, "path:               {}", db.path().display())?;
            writeln!(out, "{}", db.stats())?;
        }
        Command::Flush => db.flush()?,
        Command::Scan(args) => {
            for (k, v) in run_scan(&mut db, &args)? {
                if args.keys_only {
                    writeln!(out, "{}", String::from_utf8_lossy(&k))?;
                } else {
                    writeln!(
                        out,
                        "{}={}",
                        String::from_utf8_lossy(&k),
                        String::from_utf8_lossy(&v)
                    )?;
                }
            }
        }
        Command::Compact { full } => {
            if full {
                match db.compact_all()? {
                    Some(r) => writeln!(
                        out,
                        "merged {} tables ({} bytes) into {} tables ({} bytes) at level {}; dropped {} entries",
                        r.tables_in,
                        r.bytes_in,
                        r.tables_out,
                        r.bytes_out,
                        r.output_level,
                        r.entries_in - r.entries_out
                    )?,
                    None => writeln!(out, "nothing to compact")?,
                }
            } else {
                writeln!(out, "ran {} compactions", db.compact()?)?;
            }
        }
        Command::Manifest => {
            let m = db.manifest();
            writeln!(out, "generation: {}", m.generation)?;
            writeln!(out, "next file:  {}", m.next_file_number)?;
            writeln!(
                out,
                "{:<6} {:<8} {:>9} {:>8}  range",
                "level", "table", "bytes", "entries"
            )?;
            for level in 0..=m.max_level() {
                for t in m.level_tables(level) {
                    writeln!(
                        out,
                        "{:<6} {:06}   {:>9} {:>8}  [{} .. {}]",
                        level,
                        t.number,
                        t.file_size,
                        t.num_entries,
                        String::from_utf8_lossy(&t.smallest),
                        String::from_utf8_lossy(&t.largest)
                    )?;
                }
            }
        }
        Command::Tables => {
            writeln!(
                out,
                "{:<14} {:>10} {:>9} {:>7}  last key",
                "file", "bytes", "entries", "blocks"
            )?;
            for t in db.tables() {
                let name = t
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let last = t
                    .last_key
                    .map(|k| String::from_utf8_lossy(&k).into_owned())
                    .unwrap_or_default();
                writeln!(
                    out,
                    "{name:<14} {:>10} {:>9} {:>7}  {last}",
                    t.file_size, t.num_entries, t.num_blocks
                )?;
            }
        }
        Command::Import { file } => {
            let text = match file {
                Some(f) => std::fs::read_to_string(f)?,
                None => {
                    let mut s = String::new();
                    io::stdin().read_to_string(&mut s)?;
                    s
                }
            };
            let count = import_lines(&mut db, &text)?;
            db.sync()?;
            writeln!(out, "imported {count} entries")?;
        }
        Command::Export { file } => {
            let mut text = String::new();
            for (k, v) in db.dump()? {
                text.push_str(&String::from_utf8_lossy(&k));
                text.push('=');
                text.push_str(&String::from_utf8_lossy(&v));
                text.push('\n');
            }
            match file {
                Some(f) => std::fs::write(f, text)?,
                None => out.write_all(text.as_bytes())?,
            }
        }
        Command::Help | Command::Version => unreachable!(),
    }
    out.flush()?;
    db.close()?;
    Ok(ExitCode::SUCCESS)
}

/// Execute a `scan` command against an open database.
/// A key and its value.
type Row = (Vec<u8>, Vec<u8>);

fn run_scan(db: &mut Db, args: &ScanArgs) -> Result<Vec<Row>, Error> {
    if args.prefix.is_some() && (args.from.is_some() || args.to.is_some()) {
        return Err(Error::InvalidArgument(
            "--prefix cannot be combined with --from or --to".into(),
        ));
    }
    let scan = match &args.prefix {
        Some(p) => db.scan_prefix(p.as_bytes())?,
        None => db.scan(
            args.from.as_deref().map(str::as_bytes),
            args.to.as_deref().map(str::as_bytes),
        )?,
    };
    let mut rows = if args.reverse {
        scan.collect_reversed()?
    } else {
        scan.collect_pairs()?
    };
    if let Some(n) = args.limit {
        rows.truncate(n);
    }
    Ok(rows)
}

/// Parse `key=value` lines, skipping blanks and `#` comments, and write them in one batch.
fn import_lines(db: &mut Db, text: &str) -> Result<usize, Error> {
    let mut batch = stratum::WriteBatch::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(Error::InvalidArgument(format!(
                "line {}: expected key=value",
                n + 1
            )));
        };
        batch.put(k.as_bytes(), v.as_bytes());
    }
    let count = batch.len();
    db.write(&batch)?;
    Ok(count)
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
    fn parses_scan_options() {
        let cli = parse_args(&args(
            "-p d scan --from a --to m --limit 5 --keys-only --reverse",
        ))
        .unwrap();
        assert_eq!(
            cli.command,
            Command::Scan(ScanArgs {
                from: Some("a".into()),
                to: Some("m".into()),
                prefix: None,
                limit: Some(5),
                keys_only: true,
                reverse: true,
            })
        );
        let cli = parse_args(&args("-p d scan --prefix user:")).unwrap();
        assert!(
            matches!(cli.command, Command::Scan(ScanArgs { prefix: Some(p), .. }) if p == "user:")
        );
        assert!(parse_args(&args("-p d scan --limit x")).is_err());
        assert!(parse_args(&args("-p d scan --from")).is_err());
    }

    #[test]
    fn parses_compact_manifest_and_cache_flags() {
        assert_eq!(
            parse_args(&args("-p d compact")).unwrap().command,
            Command::Compact { full: false }
        );
        assert_eq!(
            parse_args(&args("-p d compact --full")).unwrap().command,
            Command::Compact { full: true }
        );
        assert_eq!(
            parse_args(&args("-p d manifest")).unwrap().command,
            Command::Manifest
        );
        let cli = parse_args(&args("-p d --no-compaction --cache-bytes 4096 stats")).unwrap();
        assert_eq!(cli.options.l0_compaction_trigger, 0);
        assert_eq!(cli.options.block_cache_bytes, 4096);
        assert!(parse_args(&args("-p d --cache-bytes lots stats")).is_err());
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
