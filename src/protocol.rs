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
}
