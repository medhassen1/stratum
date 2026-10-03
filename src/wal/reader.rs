//! Reads records back from a log file, tolerating a torn tail.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use super::record::Record;
use crate::error::{Error, Result};

/// Outcome of replaying a log.
#[derive(Debug, Default)]
pub struct Replay {
    pub records: Vec<Record>,
    /// Byte offset of the first record that could not be read, if any.
    pub truncated_at: Option<u64>,
    /// Total bytes that decoded cleanly.
    pub valid_bytes: u64,
}

/// Read every intact record from a log file.
///
/// A truncated final record (a crash mid-write) is reported via
/// `truncated_at` rather than as an error, because that is the expected
/// shape of a crash. A checksum failure before the end of the file is a hard
/// error since it means data in the middle of the log was damaged.
pub fn read_all(path: impl AsRef<Path>) -> Result<Replay> {
    let mut file = File::open(path)?;
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    read_from_bytes(&data)
}

pub fn read_from_bytes(data: &[u8]) -> Result<Replay> {
    let mut replay = Replay::default();
    let mut offset = 0usize;
    while offset < data.len() {
        match Record::decode(&data[offset..]) {
            Ok(Some((record, used))) => {
                replay.records.push(record);
                offset += used;
            }
            Ok(None) => {
                replay.truncated_at = Some(offset as u64);
                break;
            }
            Err(Error::Corruption(msg)) => {
                // Damage in the tail of the last record also presents as a
                // checksum error. Treat it as a torn write only if no full
                // record could possibly follow it.
                if is_tail(data, offset) {
                    replay.truncated_at = Some(offset as u64);
                    break;
                }
                return Err(Error::corruption(format!("at offset {offset}: {msg}")));
            }
            Err(e) => return Err(e),
        }
    }
    replay.valid_bytes = offset as u64;
    Ok(replay)
}

/// True if the bytes from `offset` contain at most one record's worth of data
/// according to the length header, meaning nothing follows it.
fn is_tail(data: &[u8], offset: usize) -> bool {
    let rest = &data[offset..];
    if rest.len() < 8 {
        return true;
    }
    let len = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]) as usize;
    rest.len() <= super::record::HEADER_LEN + len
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

    fn encode_all(records: &[Record]) -> Vec<u8> {
        let mut buf = Vec::new();
        for r in records {
            r.encode(&mut buf);
        }
        buf
    }

    #[test]
    fn reads_all_records() {
        let records = vec![
            put("a", "1"),
            Record::Delete { key: b"a".to_vec() },
            put("b", "2"),
        ];
        let replay = read_from_bytes(&encode_all(&records)).unwrap();
        assert_eq!(replay.records, records);
        assert_eq!(replay.truncated_at, None);
    }

    #[test]
    fn torn_tail_is_reported_not_fatal() {
        let records = vec![put("a", "1"), put("b", "2")];
        let buf = encode_all(&records);
        let cut = buf.len() - 3;
        let replay = read_from_bytes(&buf[..cut]).unwrap();
        assert_eq!(replay.records, vec![put("a", "1")]);
        assert_eq!(replay.truncated_at, Some(replay.valid_bytes));
        assert_eq!(replay.valid_bytes as usize, put("a", "1").encoded_len());
    }

    #[test]
    fn damaged_middle_record_is_fatal() {
        let records = vec![put("a", "1"), put("b", "2"), put("c", "3")];
        let mut buf = encode_all(&records);
        let second = put("a", "1").encoded_len();
        buf[second + 10] ^= 0xFF;
        let err = read_from_bytes(&buf).unwrap_err();
        assert!(err.is_corruption());
    }

    #[test]
    fn damaged_last_record_is_truncation() {
        let records = vec![put("a", "1"), put("b", "2")];
        let mut buf = encode_all(&records);
        let last = buf.len() - 1;
        buf[last] ^= 0xFF;
        let replay = read_from_bytes(&buf).unwrap();
        assert_eq!(replay.records, vec![put("a", "1")]);
        assert!(replay.truncated_at.is_some());
    }

    #[test]
    fn empty_log() {
        let replay = read_from_bytes(&[]).unwrap();
        assert!(replay.records.is_empty());
        assert_eq!(replay.truncated_at, None);
    }
}
