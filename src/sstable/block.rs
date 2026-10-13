//! Data blocks: a run of sorted entries followed by a checksum.
//!
//! ```text
//! entry*  := kind:u8  bytes(key)  [bytes(value) if kind == Value]
//! block   := entry*  crc:u32 (masked, over all entries)
//! ```

use crate::checksum::{masked_crc32c, unmask};
use crate::encoding::{put_bytes, put_u32, Reader};
use crate::error::{Error, Result};
use crate::memtable::Entry;

const KIND_VALUE: u8 = 1;
const KIND_TOMBSTONE: u8 = 2;
pub const TRAILER_LEN: usize = 4;

/// Accumulates sorted entries into one block.
#[derive(Debug, Default)]
pub struct BlockBuilder {
    buf: Vec<u8>,
    count: usize,
    first_key: Vec<u8>,
    last_key: Vec<u8>,
}

impl BlockBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Keys must be added in strictly increasing order.
    pub fn add(&mut self, key: &[u8], entry: &Entry) {
        debug_assert!(
            self.count == 0 || key > self.last_key.as_slice(),
            "keys out of order"
        );
        if self.count == 0 {
            self.first_key = key.to_vec();
        }
        match entry {
            Entry::Value(v) => {
                self.buf.push(KIND_VALUE);
                put_bytes(&mut self.buf, key);
                put_bytes(&mut self.buf, v);
            }
            Entry::Tombstone => {
                self.buf.push(KIND_TOMBSTONE);
                put_bytes(&mut self.buf, key);
            }
        }
        self.last_key.clear();
        self.last_key.extend_from_slice(key);
        self.count += 1;
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Entries added since the last `finish`.
    #[allow(dead_code)] // used by iterators arriving with range scans
    pub fn count(&self) -> usize {
        self.count
    }

    /// Bytes the finished block would occupy.
    pub fn size_estimate(&self) -> usize {
        self.buf.len() + TRAILER_LEN
    }

    #[allow(dead_code)] // used by iterators arriving with range scans
    pub fn first_key(&self) -> &[u8] {
        &self.first_key
    }

    pub fn last_key(&self) -> &[u8] {
        &self.last_key
    }

    /// Append the checksum and return the finished block bytes, resetting the builder.
    pub fn finish(&mut self) -> Vec<u8> {
        let crc = masked_crc32c(&self.buf);
        let mut out = std::mem::take(&mut self.buf);
        put_u32(&mut out, crc);
        self.count = 0;
        self.first_key.clear();
        self.last_key.clear();
        out
    }
}

/// A decoded, verified block.
#[derive(Debug)]
pub struct Block {
    data: Vec<u8>,
}

impl Block {
    /// Verify the trailer checksum and wrap the block.
    pub fn parse(bytes: Vec<u8>) -> Result<Block> {
        if bytes.len() < TRAILER_LEN {
            return Err(Error::corruption("block shorter than its trailer"));
        }
        let (body, trailer) = bytes.split_at(bytes.len() - TRAILER_LEN);
        let stored = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
        if unmask(stored) != unmask(masked_crc32c(body)) {
            return Err(Error::corruption("block checksum mismatch"));
        }
        let mut data = bytes;
        data.truncate(data.len() - TRAILER_LEN);
        Ok(Block { data })
    }

    /// Bytes of entry data held, excluding the trailer. Used as a cache charge.
    pub fn size(&self) -> usize {
        self.data.len()
    }

    /// Decode every entry into owned pairs.
    pub fn entries(&self) -> Result<Vec<(Vec<u8>, Entry)>> {
        self.iter()
            .map(|item| item.map(|(k, e)| (k.to_vec(), e)))
            .collect()
    }

    /// Iterate entries in order.
    pub fn iter(&self) -> BlockIter<'_> {
        BlockIter {
            reader: Reader::new(&self.data),
        }
    }

    /// Linear search for `key`.
    pub fn get(&self, key: &[u8]) -> Result<Option<Entry>> {
        for item in self.iter() {
            let (k, entry) = item?;
            match k.cmp(key) {
                std::cmp::Ordering::Equal => return Ok(Some(entry)),
                std::cmp::Ordering::Greater => return Ok(None),
                std::cmp::Ordering::Less => {}
            }
        }
        Ok(None)
    }
}

#[derive(Debug)]
pub struct BlockIter<'a> {
    reader: Reader<'a>,
}

impl<'a> Iterator for BlockIter<'a> {
    type Item = Result<(&'a [u8], Entry)>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.reader.is_empty() {
            return None;
        }
        Some(self.read_one())
    }
}

impl<'a> BlockIter<'a> {
    fn read_one(&mut self) -> Result<(&'a [u8], Entry)> {
        let kind = self.reader.u8()?;
        let key = self.reader.bytes()?;
        let entry = match kind {
            KIND_VALUE => Entry::Value(self.reader.bytes()?.to_vec()),
            KIND_TOMBSTONE => Entry::Tombstone,
            other => {
                return Err(Error::corruption(format!(
                    "unknown block entry kind {other}"
                )))
            }
        };
        Ok((key, entry))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(entries: &[(&str, Option<&str>)]) -> Vec<u8> {
        let mut b = BlockBuilder::new();
        for (k, v) in entries {
            let e = match v {
                Some(v) => Entry::Value(v.as_bytes().to_vec()),
                None => Entry::Tombstone,
            };
            b.add(k.as_bytes(), &e);
        }
        b.finish()
    }

    #[test]
    fn round_trip_entries() {
        let bytes = build(&[("a", Some("1")), ("b", None), ("c", Some("333"))]);
        let block = Block::parse(bytes).unwrap();
        let items: Vec<(Vec<u8>, Entry)> = block
            .iter()
            .map(|r| r.map(|(k, e)| (k.to_vec(), e)))
            .collect::<Result<_>>()
            .unwrap();
        assert_eq!(
            items,
            vec![
                (b"a".to_vec(), Entry::Value(b"1".to_vec())),
                (b"b".to_vec(), Entry::Tombstone),
                (b"c".to_vec(), Entry::Value(b"333".to_vec())),
            ]
        );
    }

    #[test]
    fn get_finds_present_and_absent() {
        let block =
            Block::parse(build(&[("b", Some("2")), ("d", None), ("f", Some("6"))])).unwrap();
        assert_eq!(block.get(b"b").unwrap(), Some(Entry::Value(b"2".to_vec())));
        assert_eq!(block.get(b"d").unwrap(), Some(Entry::Tombstone));
        assert_eq!(block.get(b"a").unwrap(), None);
        assert_eq!(block.get(b"c").unwrap(), None);
        assert_eq!(block.get(b"z").unwrap(), None);
    }

    #[test]
    fn builder_tracks_keys_and_resets() {
        let mut b = BlockBuilder::new();
        assert!(b.is_empty());
        b.add(b"k1", &Entry::Value(b"v".to_vec()));
        b.add(b"k2", &Entry::Tombstone);
        assert_eq!(b.first_key(), b"k1");
        assert_eq!(b.last_key(), b"k2");
        assert_eq!(b.count(), 2);
        let bytes = b.finish();
        assert_eq!(bytes.len(), 1 + 1 + 2 + 1 + 1 + 1 + 1 + 2 + TRAILER_LEN);
        assert!(b.is_empty());
        assert_eq!(b.size_estimate(), TRAILER_LEN);
    }

    #[test]
    fn corruption_is_detected() {
        let mut bytes = build(&[("a", Some("1"))]);
        bytes[2] ^= 0xFF;
        assert!(Block::parse(bytes).unwrap_err().is_corruption());
        assert!(Block::parse(vec![1, 2]).unwrap_err().is_corruption());
    }

    #[test]
    fn size_and_entries_helpers() {
        let block = Block::parse(build(&[("a", Some("1")), ("b", None)])).unwrap();
        assert_eq!(block.size(), 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1);
        let entries = block.entries().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0], (b"a".to_vec(), Entry::Value(b"1".to_vec())));
        assert_eq!(entries[1], (b"b".to_vec(), Entry::Tombstone));
    }

    #[test]
    fn empty_block_is_valid() {
        let block = Block::parse(BlockBuilder::new().finish()).unwrap();
        assert_eq!(block.iter().count(), 0);
        assert_eq!(block.get(b"x").unwrap(), None);
    }
}
