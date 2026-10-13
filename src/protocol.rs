//! The wire protocol: a small subset of RESP (REdis Serialization Protocol).
//!
//! Every reply is one *value*:
//!
//! ```text
//! +OK\r\n                       simple string
//! -ERR message\r\n              error
//! :42\r\n                       integer
//! $5\r\nhello\r\n               bulk string (binary safe)
//! $-1\r\n                       null
//! *2\r\n$1\r\na\r\n$1\r\nb\r\n  array
//! ```
//!
//! A request is an array of bulk strings (`*3\r\n$3\r\nSET\r\n...`), or, for
//! convenience with `telnet` and `nc`, one inline line of space-separated
//! words with optional quoting. See `docs/PROTOCOL.md`.

use std::io::BufRead;

use crate::error::{Error, Result};

/// Longest header or inline line accepted.
pub const MAX_LINE: usize = 64 * 1024;
/// Largest bulk string accepted.
pub const MAX_BULK: usize = 16 * 1024 * 1024;
/// Most arguments in one command, and most elements in one array reply.
pub const MAX_ARRAY: usize = 1 << 20;
/// Deepest nesting of arrays accepted when parsing replies.
pub const MAX_DEPTH: usize = 8;

/// One protocol value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Simple(String),
    Error(String),
    Integer(i64),
    Bulk(Vec<u8>),
    Null,
    Array(Vec<Value>),
}

impl Value {
    /// The usual success reply.
    pub fn ok() -> Value {
        Value::Simple("OK".into())
    }

    pub fn error(msg: impl Into<String>) -> Value {
        Value::Error(msg.into())
    }

    pub fn bulk(bytes: impl Into<Vec<u8>>) -> Value {
        Value::Bulk(bytes.into())
    }

    /// `Bulk` for `Some`, `Null` for `None`.
    pub fn optional(bytes: Option<Vec<u8>>) -> Value {
        bytes.map_or(Value::Null, Value::Bulk)
    }

    /// Append the wire form of this value to `out`.
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Value::Simple(s) => {
                out.push(b'+');
                push_line(out, s.as_bytes());
            }
            Value::Error(s) => {
                out.push(b'-');
                push_line(out, s.as_bytes());
            }
            Value::Integer(n) => {
                out.push(b':');
                push_line(out, n.to_string().as_bytes());
            }
            Value::Bulk(b) => {
                out.push(b'$');
                push_line(out, b.len().to_string().as_bytes());
                out.extend_from_slice(b);
                out.extend_from_slice(b"\r\n");
            }
            Value::Null => out.extend_from_slice(b"$-1\r\n"),
            Value::Array(items) => {
                out.push(b'*');
                push_line(out, items.len().to_string().as_bytes());
                for item in items {
                    item.encode(out);
                }
            }
        }
    }

    /// The wire form as a fresh buffer.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode(&mut out);
        out
    }
}

/// Read one line, without its terminator. `Ok(None)` is a clean end of stream
/// (no bytes at all); a stream that ends mid-line is a protocol error. Both
/// `\r\n` and a bare `\n` end a line.
pub fn read_line<R: BufRead>(r: &mut R) -> Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    loop {
        let (consumed, found) = {
            let buf = r.fill_buf()?;
            if buf.is_empty() {
                return if line.is_empty() {
                    Ok(None)
                } else {
                    Err(Error::protocol("stream ended in the middle of a line"))
                };
            }
            match buf.iter().position(|&b| b == b'\n') {
                Some(i) => {
                    line.extend_from_slice(&buf[..i]);
                    (i + 1, true)
                }
                None => {
                    line.extend_from_slice(buf);
                    (buf.len(), false)
                }
            }
        };
        r.consume(consumed);
        if line.len() > MAX_LINE {
            return Err(Error::protocol(format!(
                "line longer than {MAX_LINE} bytes"
            )));
        }
        if found {
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(line));
        }
    }
}

fn parse_int(text: &[u8], what: &str) -> Result<i64> {
    std::str::from_utf8(text)
        .ok()
        .and_then(|t| t.parse::<i64>().ok())
        .ok_or_else(|| Error::protocol(format!("bad {what}: {:?}", String::from_utf8_lossy(text))))
}

/// Read `len` bytes followed by the CRLF that closes a bulk string.
fn read_bulk_body<R: BufRead>(r: &mut R, len: usize) -> Result<Vec<u8>> {
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)
        .map_err(|_| Error::protocol("stream ended inside a bulk string"))?;
    let mut crlf = [0u8; 2];
    r.read_exact(&mut crlf)
        .map_err(|_| Error::protocol("stream ended inside a bulk string"))?;
    if &crlf != b"\r\n" {
        return Err(Error::protocol("bulk string is not followed by CRLF"));
    }
    Ok(body)
}

/// Parse a bulk header's length: `Some(n)` for a string, `None` for null.
fn bulk_len(text: &[u8]) -> Result<Option<usize>> {
    let n = parse_int(text, "bulk length")?;
    if n == -1 {
        return Ok(None);
    }
    if n < 0 {
        return Err(Error::protocol("negative bulk length"));
    }
    if n as u64 > MAX_BULK as u64 {
        return Err(Error::protocol(format!(
            "bulk string larger than {MAX_BULK} bytes"
        )));
    }
    Ok(Some(n as usize))
}

/// Read one complete value, as a client does with a reply. `Ok(None)` means
/// the peer closed the connection cleanly before sending anything.
pub fn read_value<R: BufRead>(r: &mut R) -> Result<Option<Value>> {
    match read_line(r)? {
        None => Ok(None),
        Some(line) => parse_value(r, &line, 0).map(Some),
    }
}

fn parse_value<R: BufRead>(r: &mut R, line: &[u8], depth: usize) -> Result<Value> {
    let Some((&tag, rest)) = line.split_first() else {
        return Err(Error::protocol("empty reply line"));
    };
    match tag {
        b'+' => Ok(Value::Simple(String::from_utf8_lossy(rest).into_owned())),
        b'-' => Ok(Value::Error(String::from_utf8_lossy(rest).into_owned())),
        b':' => Ok(Value::Integer(parse_int(rest, "integer")?)),
        b'$' => match bulk_len(rest)? {
            None => Ok(Value::Null),
            Some(len) => Ok(Value::Bulk(read_bulk_body(r, len)?)),
        },
        b'*' => {
            let n = parse_int(rest, "array length")?;
            if n == -1 {
                return Ok(Value::Null);
            }
            if n < 0 || n as u64 > MAX_ARRAY as u64 {
                return Err(Error::protocol("array length out of range"));
            }
            if depth >= MAX_DEPTH {
                return Err(Error::protocol("arrays nested too deeply"));
            }
            let mut items = Vec::with_capacity((n as usize).min(1024));
            for _ in 0..n {
                let line =
                    read_line(r)?.ok_or_else(|| Error::protocol("stream ended inside an array"))?;
                items.push(parse_value(r, &line, depth + 1)?);
            }
            Ok(Value::Array(items))
        }
        other => Err(Error::protocol(format!(
            "unknown type byte {:?}",
            other as char
        ))),
    }
}

/// Append `args` to `out` as a command: an array of bulk strings.
pub fn encode_command(args: &[&[u8]], out: &mut Vec<u8>) {
    out.push(b'*');
    push_line(out, args.len().to_string().as_bytes());
    for arg in args {
        out.push(b'$');
        push_line(out, arg.len().to_string().as_bytes());
        out.extend_from_slice(arg);
        out.extend_from_slice(b"\r\n");
    }
}

/// Split an inline command line into words. Words are separated by spaces or
/// tabs; `"double"` quotes allow `\n \r \t \\ \"` and `\xNN` escapes, and
/// `'single'` quotes take everything literally.
pub fn split_inline(line: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut words = Vec::new();
    let mut i = 0;
    while i < line.len() {
        while i < line.len() && (line[i] == b' ' || line[i] == b'\t') {
            i += 1;
        }
        if i >= line.len() {
            break;
        }
        let mut word = Vec::new();
        match line[i] {
            b'"' => {
                i += 1;
                loop {
                    let Some(&b) = line.get(i) else {
                        return Err(Error::protocol("unbalanced double quotes"));
                    };
                    i += 1;
                    match b {
                        b'"' => break,
                        b'\\' => {
                            let Some(&e) = line.get(i) else {
                                return Err(Error::protocol("unbalanced double quotes"));
                            };
                            i += 1;
                            match e {
                                b'n' => word.push(b'\n'),
                                b'r' => word.push(b'\r'),
                                b't' => word.push(b'\t'),
                                b'\\' => word.push(b'\\'),
                                b'"' => word.push(b'"'),
                                b'x' => {
                                    let hex = line.get(i..i + 2).ok_or_else(|| {
                                        Error::protocol("\\x needs two hex digits")
                                    })?;
                                    let byte = std::str::from_utf8(hex)
                                        .ok()
                                        .and_then(|h| u8::from_str_radix(h, 16).ok())
                                        .ok_or_else(|| {
                                            Error::protocol("\\x needs two hex digits")
                                        })?;
                                    word.push(byte);
                                    i += 2;
                                }
                                other => word.extend_from_slice(&[b'\\', other]),
                            }
                        }
                        other => word.push(other),
                    }
                }
            }
            b'\'' => {
                i += 1;
                loop {
                    let Some(&b) = line.get(i) else {
                        return Err(Error::protocol("unbalanced single quotes"));
                    };
                    i += 1;
                    if b == b'\'' {
                        break;
                    }
                    word.push(b);
                }
            }
            _ => {
                while i < line.len() && line[i] != b' ' && line[i] != b'\t' {
                    word.push(line[i]);
                    i += 1;
                }
            }
        }
        // A closing quote must end the word.
        if i < line.len() && line[i] != b' ' && line[i] != b'\t' {
            return Err(Error::protocol("closing quote must be followed by a space"));
        }
        words.push(word);
        if words.len() > MAX_ARRAY {
            return Err(Error::protocol("too many arguments"));
        }
    }
    Ok(words)
}

/// Read one command as a server does. `Ok(None)` is a clean end of stream.
/// An empty vector means a blank line, which callers should ignore.
///
/// A leading `*` starts a bulk-string array; anything else is an inline line.
pub fn read_command<R: BufRead>(r: &mut R) -> Result<Option<Vec<Vec<u8>>>> {
    let first = {
        let buf = r.fill_buf()?;
        match buf.first() {
            None => return Ok(None),
            Some(&b) => b,
        }
    };
    let Some(line) = read_line(r)? else {
        return Ok(None);
    };
    if first != b'*' {
        return split_inline(&line).map(Some);
    }
    let n = parse_int(&line[1..], "argument count")?;
    if n < 0 || n as u64 > MAX_ARRAY as u64 {
        return Err(Error::protocol("argument count out of range"));
    }
    let mut args = Vec::with_capacity((n as usize).min(64));
    for _ in 0..n {
        let header =
            read_line(r)?.ok_or_else(|| Error::protocol("stream ended inside a command"))?;
        if header.first() != Some(&b'$') {
            return Err(Error::protocol("command arguments must be bulk strings"));
        }
        match bulk_len(&header[1..])? {
            None => return Err(Error::protocol("null argument in command")),
            Some(len) => args.push(read_bulk_body(r, len)?),
        }
    }
    Ok(Some(args))
}

/// Simple strings and errors are single lines, so line breaks cannot appear in them.
fn push_line(out: &mut Vec<u8>, text: &[u8]) {
    out.extend(
        text.iter()
            .map(|&b| if b == b'\r' || b == b'\n' { b' ' } else { b }),
    );
    out.extend_from_slice(b"\r\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_each_kind() {
        assert_eq!(Value::ok().to_bytes(), b"+OK\r\n");
        assert_eq!(Value::error("ERR nope").to_bytes(), b"-ERR nope\r\n");
        assert_eq!(Value::Integer(-42).to_bytes(), b":-42\r\n");
        assert_eq!(Value::bulk("hello").to_bytes(), b"$5\r\nhello\r\n");
        assert_eq!(Value::bulk("").to_bytes(), b"$0\r\n\r\n");
        assert_eq!(Value::Null.to_bytes(), b"$-1\r\n");
        assert_eq!(
            Value::Array(vec![Value::bulk("a"), Value::Integer(1)]).to_bytes(),
            b"*2\r\n$1\r\na\r\n:1\r\n"
        );
        assert_eq!(Value::Array(vec![]).to_bytes(), b"*0\r\n");
    }

    #[test]
    fn bulk_strings_are_binary_safe() {
        let payload = vec![0u8, b'\r', b'\n', 255, b'$'];
        let wire = Value::bulk(payload.clone()).to_bytes();
        assert_eq!(wire, [b"$5\r\n".as_slice(), &payload, b"\r\n"].concat());
    }

    #[test]
    fn line_values_cannot_inject_extra_lines() {
        assert_eq!(
            Value::Simple("a\r\n+EVIL".into()).to_bytes(),
            b"+a  +EVIL\r\n"
        );
        assert_eq!(Value::error("x\ny").to_bytes(), b"-x y\r\n");
    }

    #[test]
    fn optional_maps_none_to_null() {
        assert_eq!(Value::optional(None), Value::Null);
        assert_eq!(Value::optional(Some(b"x".to_vec())), Value::bulk("x"));
    }

    use std::io::Cursor;

    fn parse(bytes: &[u8]) -> Result<Option<Value>> {
        read_value(&mut Cursor::new(bytes.to_vec()))
    }

    fn roundtrip(v: Value) {
        assert_eq!(parse(&v.to_bytes()).unwrap(), Some(v));
    }

    #[test]
    fn values_survive_an_encode_decode_round_trip() {
        roundtrip(Value::ok());
        roundtrip(Value::error("ERR bad"));
        roundtrip(Value::Integer(i64::MIN));
        roundtrip(Value::Integer(7));
        roundtrip(Value::Null);
        roundtrip(Value::bulk(""));
        roundtrip(Value::bulk(vec![0, 13, 10, 255, 36, 42]));
        roundtrip(Value::Array(vec![]));
        roundtrip(Value::Array(vec![
            Value::bulk("k"),
            Value::Null,
            Value::Array(vec![Value::Integer(1), Value::Array(vec![Value::ok()])]),
        ]));
    }

    #[test]
    fn clean_eof_is_none_and_mid_line_eof_is_an_error() {
        assert_eq!(parse(b"").unwrap(), None);
        assert!(parse(b"+OK").unwrap_err().is_protocol());
    }

    #[test]
    fn bare_newlines_are_accepted_as_line_ends() {
        assert_eq!(parse(b"+OK\n").unwrap(), Some(Value::ok()));
        assert_eq!(parse(b":5\n").unwrap(), Some(Value::Integer(5)));
    }

    #[test]
    fn read_value_leaves_following_values_unread() {
        let mut cur = Cursor::new(b"+A\r\n:2\r\n$1\r\nx\r\n".to_vec());
        assert_eq!(
            read_value(&mut cur).unwrap(),
            Some(Value::Simple("A".into()))
        );
        assert_eq!(read_value(&mut cur).unwrap(), Some(Value::Integer(2)));
        assert_eq!(read_value(&mut cur).unwrap(), Some(Value::bulk("x")));
        assert_eq!(read_value(&mut cur).unwrap(), None);
    }

    #[test]
    fn malformed_replies_are_protocol_errors() {
        for bad in [
            b"?what\r\n".as_slice(),
            b":abc\r\n",
            b":\r\n",
            b"$-2\r\n",
            b"$3\r\nabcd\r\n",
            b"$3\r\nab",
            b"$3\r\nabc",
            b"*-2\r\n",
            b"*2\r\n:1\r\n",
            b"\r\n",
        ] {
            let err = parse(bad).unwrap_err();
            assert!(
                err.is_protocol(),
                "{:?} gave {err}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn limits_are_enforced() {
        let huge = format!("${}\r\n", MAX_BULK + 1);
        assert!(parse(huge.as_bytes()).unwrap_err().is_protocol());
        let long_line = vec![b'+'; MAX_LINE + 10];
        assert!(parse(&long_line).unwrap_err().is_protocol());
        let too_many = format!("*{}\r\n", MAX_ARRAY + 1);
        assert!(parse(too_many.as_bytes()).unwrap_err().is_protocol());
        let mut deep = Vec::new();
        for _ in 0..=MAX_DEPTH + 1 {
            deep.extend_from_slice(b"*1\r\n");
        }
        deep.extend_from_slice(b":1\r\n");
        assert!(parse(&deep).unwrap_err().is_protocol());
    }

    #[test]
    fn null_array_decodes_as_null() {
        assert_eq!(parse(b"*-1\r\n").unwrap(), Some(Value::Null));
    }

    fn command(bytes: &[u8]) -> Result<Option<Vec<Vec<u8>>>> {
        read_command(&mut Cursor::new(bytes.to_vec()))
    }

    fn words(list: &[&str]) -> Vec<Vec<u8>> {
        list.iter().map(|w| w.as_bytes().to_vec()).collect()
    }

    #[test]
    fn reads_a_bulk_array_command() {
        let wire = b"*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$5\r\nhello\r\n";
        assert_eq!(command(wire).unwrap(), Some(words(&["SET", "k", "hello"])));
        assert_eq!(command(b"*0\r\n").unwrap(), Some(vec![]));
    }

    #[test]
    fn encode_command_round_trips_through_read_command() {
        let args: Vec<&[u8]> = vec![b"SET", b"key with space", b"\r\n\x00binary"];
        let mut wire = Vec::new();
        encode_command(&args, &mut wire);
        let got = command(&wire).unwrap().unwrap();
        assert_eq!(got, args.iter().map(|a| a.to_vec()).collect::<Vec<_>>());
    }

    #[test]
    fn reads_inline_commands() {
        assert_eq!(command(b"PING\r\n").unwrap(), Some(words(&["PING"])));
        assert_eq!(
            command(b"GET   a\tb\n").unwrap(),
            Some(words(&["GET", "a", "b"]))
        );
        assert_eq!(command(b"\r\n").unwrap(), Some(vec![]));
        assert_eq!(command(b"   \r\n").unwrap(), Some(vec![]));
        assert_eq!(command(b"").unwrap(), None);
    }

    #[test]
    fn inline_quoting() {
        let split = |s: &str| split_inline(s.as_bytes()).unwrap();
        assert_eq!(split(r#"SET "a b" 'c d'"#), words(&["SET", "a b", "c d"]));
        assert_eq!(
            split(r#"SET k "line\nbreak\t\"q\" \\""#),
            words(&["SET", "k", "line\nbreak\t\"q\" \\"])
        );
        assert_eq!(
            split_inline(br#""\x00\xff""#).unwrap(),
            vec![vec![0u8, 255]]
        );
        assert_eq!(split(r#"'no \n escapes'"#), words(&[r"no \n escapes"]));
        assert_eq!(split(r#""" ''"#), words(&["", ""]));
    }

    #[test]
    fn inline_quoting_errors() {
        for bad in [
            r#"SET "open"#,
            "SET 'open",
            r#"SET "a"b"#,
            r#""\x1""#,
            r#""\xzz""#,
            r#""trail\"#,
        ] {
            assert!(
                split_inline(bad.as_bytes()).unwrap_err().is_protocol(),
                "{bad}"
            );
        }
    }

    #[test]
    fn malformed_commands_are_protocol_errors() {
        for bad in [
            b"*2\r\n$1\r\na\r\n".as_slice(),
            b"*1\r\n+OK\r\n",
            b"*1\r\n:1\r\n",
            b"*1\r\n$-1\r\n",
            b"*-1\r\n",
            b"*x\r\n",
            b"*1\r\n$2\r\nabc\r\n",
        ] {
            let err = command(bad).unwrap_err();
            assert!(
                err.is_protocol(),
                "{:?} gave {err}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn pipelined_commands_are_read_one_at_a_time() {
        let mut wire = Vec::new();
        encode_command(&[b"SET", b"a", b"1"], &mut wire);
        wire.extend_from_slice(b"PING\r\n");
        encode_command(&[b"GET", b"a"], &mut wire);
        let mut cur = Cursor::new(wire);
        assert_eq!(
            read_command(&mut cur).unwrap(),
            Some(words(&["SET", "a", "1"]))
        );
        assert_eq!(read_command(&mut cur).unwrap(), Some(words(&["PING"])));
        assert_eq!(read_command(&mut cur).unwrap(), Some(words(&["GET", "a"])));
        assert_eq!(read_command(&mut cur).unwrap(), None);
    }
}
