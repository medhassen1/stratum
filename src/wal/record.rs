//! Write-ahead log record format.
//!
//! Each record on disk is:
//!
//! ```text
//! +----------+----------+---------+------------------+
//! | crc: u32 | len: u32 | kind:u8 | payload[len]     |
//! +----------+----------+---------+------------------+
//! ```
//!
//! The CRC covers `kind` and `payload` and is stored masked. The payload of a
//! `Put` is `varint(key_len) key varint(value_len) value`; a `Delete` carries
//! only the key.

use crate::checksum::{masked_crc32c, unmask};
use crate::encoding::{put_bytes, put_u32, Reader};
use crate::error::{Error, Result};

pub const HEADER_LEN: usize = 4 + 4 + 1;

/// A logical operation stored in the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record {
    Put { key: Vec<u8>, value: Vec<u8> },
    Delete { key: Vec<u8> },
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Put = 1,
    Delete = 2,
}

impl Kind {
    fn from_u8(v: u8) -> Result<Kind> {
        match v {
            1 => Ok(Kind::Put),
            2 => Ok(Kind::Delete),
            other => Err(Error::corruption(format!(
                "unknown wal record kind {other}"
            ))),
        }
    }
}

impl Record {
    pub fn key(&self) -> &[u8] {
        match self {
            Record::Put { key, .. } | Record::Delete { key } => key,
        }
    }

    fn kind(&self) -> Kind {
        match self {
            Record::Put { .. } => Kind::Put,
            Record::Delete { .. } => Kind::Delete,
        }
    }

    fn payload(&self, out: &mut Vec<u8>) {
        match self {
            Record::Put { key, value } => {
                put_bytes(out, key);
                put_bytes(out, value);
            }
            Record::Delete { key } => put_bytes(out, key),
        }
    }

    /// Serialise the record, including header and checksum, into `out`.
    pub fn encode(&self, out: &mut Vec<u8>) {
        let start = out.len();
        out.resize(start + HEADER_LEN, 0);
        self.payload(out);
        let body_start = start + 8; // kind byte onwards
        let payload_len = (out.len() - start - HEADER_LEN) as u32;
        out[body_start] = self.kind() as u8;
        let crc = masked_crc32c(&out[body_start..]);
        out[start..start + 4].copy_from_slice(&crc.to_le_bytes());
        out[start + 4..start + 8].copy_from_slice(&payload_len.to_le_bytes());
    }

    /// Encoded byte length of this record.
    pub fn encoded_len(&self) -> usize {
        let mut v = Vec::new();
        self.payload(&mut v);
        HEADER_LEN + v.len()
    }

    /// Parse one record from the front of `buf`.
    ///
    /// Returns the record and the number of bytes consumed. `Ok(None)` means
    /// `buf` holds a truncated record (not enough bytes yet), which the reader
    /// treats as the end of the log.
    pub fn decode(buf: &[u8]) -> Result<Option<(Record, usize)>> {
        if buf.len() < HEADER_LEN {
            return Ok(None);
        }
        let mut hdr = Reader::new(buf);
        let stored_crc = hdr.u32()?;
        let len = hdr.u32()? as usize;
        let total = HEADER_LEN + len;
        if buf.len() < total {
            return Ok(None);
        }
        let body = &buf[8..total];
        let actual = unmask(masked_crc32c(body));
        if unmask(stored_crc) != actual {
            return Err(Error::corruption("wal record checksum mismatch"));
        }
        let kind = Kind::from_u8(body[0])?;
        let mut r = Reader::new(&body[1..]);
        let record = match kind {
            Kind::Put => {
                let key = r.bytes()?.to_vec();
                let value = r.bytes()?.to_vec();
                Record::Put { key, value }
            }
            Kind::Delete => Record::Delete {
                key: r.bytes()?.to_vec(),
            },
        };
        if !r.is_empty() {
            return Err(Error::corruption("trailing bytes in wal record"));
        }
        Ok(Some((record, total)))
    }
}

/// Encode a u32 helper kept for symmetry with `encoding`.
#[allow(dead_code)]
fn put_len(out: &mut Vec<u8>, v: u32) {
    put_u32(out, v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(k: &str, v: &str) -> Record {
        Record::Put {
            key: k.into(),
            value: v.into(),
        }
    }

    #[test]
    fn round_trips_put_and_delete() {
        for rec in [
            put("k", "v"),
            put("", ""),
            Record::Delete {
                key: b"gone".to_vec(),
            },
        ] {
            let mut buf = Vec::new();
            rec.encode(&mut buf);
            assert_eq!(buf.len(), rec.encoded_len());
            let (decoded, used) = Record::decode(&buf).unwrap().unwrap();
            assert_eq!(decoded, rec);
            assert_eq!(used, buf.len());
        }
    }

    #[test]
    fn decodes_consecutive_records() {
        let mut buf = Vec::new();
        put("a", "1").encode(&mut buf);
        put("b", "2").encode(&mut buf);
        let (first, n) = Record::decode(&buf).unwrap().unwrap();
        let (second, m) = Record::decode(&buf[n..]).unwrap().unwrap();
        assert_eq!(first, put("a", "1"));
        assert_eq!(second, put("b", "2"));
        assert_eq!(n + m, buf.len());
    }

    #[test]
    fn truncated_is_none() {
        let mut buf = Vec::new();
        put("key", "value").encode(&mut buf);
        for cut in 0..buf.len() {
            assert!(
                Record::decode(&buf[..cut]).unwrap().is_none(),
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn bit_flip_is_corruption() {
        let mut buf = Vec::new();
        put("key", "value").encode(&mut buf);
        for i in 0..buf.len() {
            let mut copy = buf.clone();
            copy[i] ^= 0x01;
            // A flip in the length field may look like truncation, which is fine;
            // anything that decodes must have been rejected by the checksum.
            if let Ok(Some(_)) = Record::decode(&copy) {
                panic!("flip at {i} went undetected");
            }
        }
    }

    #[test]
    fn unknown_kind_is_corruption() {
        let mut buf = Vec::new();
        put("k", "v").encode(&mut buf);
        buf[8] = 9;
        let crc = masked_crc32c(&buf[8..]);
        buf[0..4].copy_from_slice(&crc.to_le_bytes());
        assert!(Record::decode(&buf).unwrap_err().is_corruption());
    }
}
