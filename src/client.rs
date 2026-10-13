//! A blocking client for the [`crate::server`] protocol.
//!
//! ```no_run
//! use stratum::client::Client;
//!
//! let mut client = Client::connect("127.0.0.1:7878")?;
//! client.set(b"greeting", b"hello")?;
//! assert_eq!(client.get(b"greeting")?, Some(b"hello".to_vec()));
//! # Ok::<(), stratum::Error>(())
//! ```
//!
//! Error replies from the server surface as [`Error::Protocol`] carrying the
//! server's message; transport failures are [`Error::Io`].

use std::io::{BufReader, BufWriter, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::error::{Error, Result};
use crate::protocol::{encode_command, read_value, Value};

/// One key and its value.
pub type Row = (Vec<u8>, Vec<u8>);

/// Options for [`Client::scan`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanOptions {
    pub from: Option<Vec<u8>>,
    pub to: Option<Vec<u8>>,
    pub prefix: Option<Vec<u8>>,
    pub limit: Option<usize>,
    pub reverse: bool,
}

impl ScanOptions {
    pub fn new() -> Self {
        Self::default()
    }

    /// First key to include.
    pub fn from(mut self, key: impl Into<Vec<u8>>) -> Self {
        self.from = Some(key.into());
        self
    }

    /// First key to exclude.
    pub fn to(mut self, key: impl Into<Vec<u8>>) -> Self {
        self.to = Some(key.into());
        self
    }

    /// Only keys starting with this prefix. Excludes `from` and `to`.
    pub fn prefix(mut self, prefix: impl Into<Vec<u8>>) -> Self {
        self.prefix = Some(prefix.into());
        self
    }

    pub fn limit(mut self, n: usize) -> Self {
        self.limit = Some(n);
        self
    }

    pub fn reverse(mut self) -> Self {
        self.reverse = true;
        self
    }

    fn args(&self, keys_only: bool) -> Vec<Vec<u8>> {
        let mut args: Vec<Vec<u8>> = vec![b"SCAN".to_vec()];
        let mut option = |name: &str, value: &Option<Vec<u8>>| {
            if let Some(v) = value {
                args.push(name.as_bytes().to_vec());
                args.push(v.clone());
            }
        };
        option("FROM", &self.from);
        option("TO", &self.to);
        option("PREFIX", &self.prefix);
        if let Some(n) = self.limit {
            args.push(b"LIMIT".to_vec());
            args.push(n.to_string().into_bytes());
        }
        if self.reverse {
            args.push(b"REVERSE".to_vec());
        }
        if keys_only {
            args.push(b"KEYS".to_vec());
        }
        args
    }
}

/// A connection to a Stratum server.
#[derive(Debug)]
pub struct Client {
    reader: BufReader<TcpStream>,
    writer: BufWriter<TcpStream>,
}

impl Client {
    /// Connect to `addr`.
    pub fn connect(addr: impl ToSocketAddrs) -> Result<Client> {
        Self::from_stream(TcpStream::connect(addr)?)
    }

    /// Connect, giving up after `timeout`.
    pub fn connect_timeout(addr: &SocketAddr, timeout: Duration) -> Result<Client> {
        Self::from_stream(TcpStream::connect_timeout(addr, timeout)?)
    }

    fn from_stream(stream: TcpStream) -> Result<Client> {
        stream.set_nodelay(true)?;
        Ok(Client {
            reader: BufReader::new(stream.try_clone()?),
            writer: BufWriter::new(stream),
        })
    }

    /// Limit how long a read or write may block. `None` waits forever.
    pub fn set_timeout(&self, timeout: Option<Duration>) -> Result<()> {
        let stream = self.writer.get_ref();
        stream.set_read_timeout(timeout)?;
        stream.set_write_timeout(timeout)?;
        Ok(())
    }

    /// Send one command and return the reply exactly as the server sent it,
    /// including `Value::Error`.
    pub fn raw_command(&mut self, args: &[&[u8]]) -> Result<Value> {
        let mut wire = Vec::new();
        encode_command(args, &mut wire);
        self.writer.write_all(&wire)?;
        self.writer.flush()?;
        self.read_reply()
    }

    fn read_reply(&mut self) -> Result<Value> {
        read_value(&mut self.reader)?.ok_or_else(|| Error::protocol("server closed the connection"))
    }

    /// Send one command; an error reply becomes `Err(Error::Protocol)`.
    pub fn command(&mut self, args: &[&[u8]]) -> Result<Value> {
        match self.raw_command(args)? {
            Value::Error(msg) => Err(Error::protocol(msg)),
            other => Ok(other),
        }
    }

    /// Send every command before reading any reply. Error replies are
    /// returned in place as `Value::Error` so one failure does not hide the rest.
    pub fn pipeline(&mut self, commands: &[Vec<&[u8]>]) -> Result<Vec<Value>> {
        let mut wire = Vec::new();
        for args in commands {
            encode_command(args, &mut wire);
        }
        self.writer.write_all(&wire)?;
        self.writer.flush()?;
        commands.iter().map(|_| self.read_reply()).collect()
    }

    pub fn ping(&mut self) -> Result<()> {
        match self.command(&[b"PING"])? {
            Value::Simple(s) if s == "PONG" => Ok(()),
            other => Err(unexpected("PING", &other)),
        }
    }

    pub fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        match self.command(&[b"GET", key])? {
            Value::Bulk(v) => Ok(Some(v)),
            Value::Null => Ok(None),
            other => Err(unexpected("GET", &other)),
        }
    }

    pub fn set(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        expect_ok("SET", self.command(&[b"SET", key, value])?)
    }

    /// Delete keys; returns how many existed.
    pub fn delete(&mut self, keys: &[&[u8]]) -> Result<usize> {
        let mut args: Vec<&[u8]> = vec![b"DEL"];
        args.extend_from_slice(keys);
        expect_count("DEL", self.command(&args)?)
    }

    /// How many of `keys` exist (a key repeated counts each time).
    pub fn exists(&mut self, keys: &[&[u8]]) -> Result<usize> {
        let mut args: Vec<&[u8]> = vec![b"EXISTS"];
        args.extend_from_slice(keys);
        expect_count("EXISTS", self.command(&args)?)
    }

    pub fn multi_get(&mut self, keys: &[&[u8]]) -> Result<Vec<Option<Vec<u8>>>> {
        let mut args: Vec<&[u8]> = vec![b"MGET"];
        args.extend_from_slice(keys);
        match self.command(&args)? {
            Value::Array(items) => items
                .into_iter()
                .map(|item| match item {
                    Value::Bulk(v) => Ok(Some(v)),
                    Value::Null => Ok(None),
                    other => Err(unexpected("MGET", &other)),
                })
                .collect(),
            other => Err(unexpected("MGET", &other)),
        }
    }

    /// Write every pair as one atomic batch.
    pub fn multi_set(&mut self, pairs: &[(&[u8], &[u8])]) -> Result<()> {
        let mut args: Vec<&[u8]> = vec![b"MSET"];
        for (k, v) in pairs {
            args.push(k);
            args.push(v);
        }
        expect_ok("MSET", self.command(&args)?)
    }

    /// Fetch key-value pairs in a range.
    pub fn scan(&mut self, options: &ScanOptions) -> Result<Vec<Row>> {
        let args = options.args(false);
        let refs: Vec<&[u8]> = args.iter().map(|a| a.as_slice()).collect();
        match self.command(&refs)? {
            Value::Array(rows) => rows
                .into_iter()
                .map(|row| match row {
                    Value::Array(mut kv) if kv.len() == 2 => match (kv.remove(0), kv.remove(0)) {
                        (Value::Bulk(k), Value::Bulk(v)) => Ok((k, v)),
                        _ => Err(Error::protocol("SCAN row is not a pair of strings")),
                    },
                    other => Err(unexpected("SCAN", &other)),
                })
                .collect(),
            other => Err(unexpected("SCAN", &other)),
        }
    }

    /// Fetch only the keys in a range.
    pub fn scan_keys(&mut self, options: &ScanOptions) -> Result<Vec<Vec<u8>>> {
        let args = options.args(true);
        let refs: Vec<&[u8]> = args.iter().map(|a| a.as_slice()).collect();
        match self.command(&refs)? {
            Value::Array(keys) => keys
                .into_iter()
                .map(|k| match k {
                    Value::Bulk(k) => Ok(k),
                    other => Err(unexpected("SCAN", &other)),
                })
                .collect(),
            other => Err(unexpected("SCAN", &other)),
        }
    }

    /// The server's statistics, as text.
    pub fn stats(&mut self) -> Result<String> {
        match self.command(&[b"STATS"])? {
            Value::Bulk(text) => Ok(String::from_utf8_lossy(&text).into_owned()),
            other => Err(unexpected("STATS", &other)),
        }
    }

    pub fn flush(&mut self) -> Result<()> {
        expect_ok("FLUSH", self.command(&[b"FLUSH"])?)
    }

    /// Run pending compactions (or `full` to merge everything); returns how many ran.
    pub fn compact(&mut self, full: bool) -> Result<usize> {
        let args: Vec<&[u8]> = if full {
            vec![b"COMPACT", b"FULL"]
        } else {
            vec![b"COMPACT"]
        };
        expect_count("COMPACT", self.command(&args)?)
    }

    /// The server database's logical clock.
    pub fn sequence(&mut self) -> Result<u64> {
        expect_count("SEQ", self.command(&[b"SEQ"])?).map(|n| n as u64)
    }

    /// Say goodbye and close the connection.
    pub fn quit(mut self) -> Result<()> {
        expect_ok("QUIT", self.command(&[b"QUIT"])?)
    }
}

fn unexpected(command: &str, got: &Value) -> Error {
    Error::protocol(format!("unexpected reply to {command}: {got:?}"))
}

fn expect_ok(command: &str, reply: Value) -> Result<()> {
    match reply {
        Value::Simple(s) if s == "OK" => Ok(()),
        other => Err(unexpected(command, &other)),
    }
}

fn expect_count(command: &str, reply: Value) -> Result<usize> {
    match reply {
        Value::Integer(n) if n >= 0 => Ok(n as usize),
        other => Err(unexpected(command, &other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_options_build_the_expected_arguments() {
        let strings = |o: &ScanOptions, keys| -> Vec<String> {
            o.args(keys)
                .into_iter()
                .map(|a| String::from_utf8(a).unwrap())
                .collect()
        };
        assert_eq!(strings(&ScanOptions::new(), false), ["SCAN"]);
        assert_eq!(
            strings(
                &ScanOptions::new().from("a").to("z").limit(5).reverse(),
                true
            ),
            ["SCAN", "FROM", "a", "TO", "z", "LIMIT", "5", "REVERSE", "KEYS"]
        );
        assert_eq!(
            strings(&ScanOptions::new().prefix("user:"), false),
            ["SCAN", "PREFIX", "user:"]
        );
    }

    #[test]
    fn reply_helpers_reject_the_wrong_shape() {
        assert!(expect_ok("X", Value::ok()).is_ok());
        assert!(expect_ok("X", Value::Integer(1)).unwrap_err().is_protocol());
        assert_eq!(expect_count("X", Value::Integer(3)).unwrap(), 3);
        assert!(expect_count("X", Value::Integer(-1)).is_err());
        assert!(expect_count("X", Value::Null).is_err());
    }
}
