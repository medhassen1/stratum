//! Block index: for each data block, its last key and location.
//!
//! Encoded as `varint(count)` then `bytes(last_key) varint(offset) varint(len)`
//! per block, followed by a masked CRC-32C trailer.

use crate::checksum::{masked_crc32c, unmask};
use crate::encoding::{put_bytes, put_u32, put_varint, Reader};
use crate::error::{Error, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockHandle {
    pub last_key: Vec<u8>,
    pub offset: u64,
    pub len: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Index {
    handles: Vec<BlockHandle>,
}

impl Index {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, last_key: &[u8], offset: u64, len: u64) {
        self.handles.push(BlockHandle {
            last_key: last_key.to_vec(),
            offset,
            len,
        });
    }

    pub fn len(&self) -> usize {
        self.handles.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.handles.is_empty()
    }

    pub fn handles(&self) -> &[BlockHandle] {
        &self.handles
    }

    /// Find the first block whose last key is `>= key`; that is the only
    /// block that could contain `key`.
    pub fn find(&self, key: &[u8]) -> Option<&BlockHandle> {
        let idx = self
            .handles
            .partition_point(|h| h.last_key.as_slice() < key);
        self.handles.get(idx)
    }

    /// Index of the first block whose last key is `>= key`; equals `len()` when none is.
    pub fn position(&self, key: &[u8]) -> usize {
        self.handles
            .partition_point(|h| h.last_key.as_slice() < key)
    }

    /// Smallest key stored anywhere in the table, if known via a caller-supplied first key.
    pub fn last_key(&self) -> Option<&[u8]> {
        self.handles.last().map(|h| h.last_key.as_slice())
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        put_varint(&mut buf, self.handles.len() as u64);
        for h in &self.handles {
            put_bytes(&mut buf, &h.last_key);
            put_varint(&mut buf, h.offset);
            put_varint(&mut buf, h.len);
        }
        let crc = masked_crc32c(&buf);
        put_u32(&mut buf, crc);
        buf
    }

    pub fn decode(bytes: &[u8]) -> Result<Index> {
        if bytes.len() < 4 {
            return Err(Error::corruption("index block too short"));
        }
        let (body, trailer) = bytes.split_at(bytes.len() - 4);
        let stored = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
        if unmask(stored) != unmask(masked_crc32c(body)) {
            return Err(Error::corruption("index checksum mismatch"));
        }
        let mut r = Reader::new(body);
        let count = r.varint()? as usize;
        let mut handles = Vec::with_capacity(count.min(1 << 16));
        for _ in 0..count {
            let last_key = r.bytes()?.to_vec();
            let offset = r.varint()?;
            let len = r.varint()?;
            if let Some(prev) = handles.last() {
                let prev: &BlockHandle = prev;
                if prev.last_key >= last_key {
                    return Err(Error::corruption("index keys not increasing"));
                }
            }
            handles.push(BlockHandle {
                last_key,
                offset,
                len,
            });
        }
        if !r.is_empty() {
            return Err(Error::corruption("trailing bytes in index"));
        }
        Ok(Index { handles })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Index {
        let mut idx = Index::new();
        idx.push(b"c", 0, 10);
        idx.push(b"f", 10, 12);
        idx.push(b"k", 22, 8);
        idx
    }

    #[test]
    fn find_selects_candidate_block() {
        let idx = sample();
        assert_eq!(idx.find(b"a").unwrap().last_key, b"c");
        assert_eq!(idx.find(b"c").unwrap().last_key, b"c");
        assert_eq!(idx.find(b"d").unwrap().last_key, b"f");
        assert_eq!(idx.find(b"k").unwrap().last_key, b"k");
        assert!(idx.find(b"z").is_none());
        assert!(Index::new().find(b"a").is_none());
    }

    #[test]
    fn position_matches_find() {
        let idx = sample();
        assert_eq!(idx.position(b"a"), 0);
        assert_eq!(idx.position(b"c"), 0);
        assert_eq!(idx.position(b"d"), 1);
        assert_eq!(idx.position(b"k"), 2);
        assert_eq!(idx.position(b"z"), 3);
    }

    #[test]
    fn encode_decode_round_trip() {
        let idx = sample();
        let bytes = idx.encode();
        assert_eq!(Index::decode(&bytes).unwrap(), idx);
        assert_eq!(idx.last_key(), Some(b"k" as &[u8]));
        assert_eq!(idx.len(), 3);
    }

    #[test]
    fn detects_corruption_and_disorder() {
        let mut bytes = sample().encode();
        bytes[3] ^= 0x01;
        assert!(Index::decode(&bytes).unwrap_err().is_corruption());

        let mut bad = Index::new();
        bad.push(b"k", 0, 1);
        bad.push(b"a", 1, 1);
        assert!(Index::decode(&bad.encode()).unwrap_err().is_corruption());
        assert!(Index::decode(&[1, 2]).unwrap_err().is_corruption());
    }
}
