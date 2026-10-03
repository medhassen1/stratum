//! Fixed-size footer at the end of every SSTable.
//!
//! ```text
//! index_offset:u64 index_len:u64 bloom_offset:u64 bloom_len:u64
//! num_entries:u64  version:u32  magic:u32
//! ```

use crate::encoding::{put_u32, put_u64, Reader};
use crate::error::{Error, Result};

pub const FOOTER_LEN: usize = 8 * 5 + 4 + 4;
pub const MAGIC: u32 = 0x5354_5241; // "STRA"
pub const VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Footer {
    pub index_offset: u64,
    pub index_len: u64,
    pub bloom_offset: u64,
    pub bloom_len: u64,
    pub num_entries: u64,
}

impl Footer {
    pub fn encode(&self, out: &mut Vec<u8>) {
        put_u64(out, self.index_offset);
        put_u64(out, self.index_len);
        put_u64(out, self.bloom_offset);
        put_u64(out, self.bloom_len);
        put_u64(out, self.num_entries);
        put_u32(out, VERSION);
        put_u32(out, MAGIC);
    }

    pub fn decode(bytes: &[u8]) -> Result<Footer> {
        if bytes.len() != FOOTER_LEN {
            return Err(Error::corruption(format!(
                "footer must be {FOOTER_LEN} bytes"
            )));
        }
        let mut r = Reader::new(bytes);
        let footer = Footer {
            index_offset: r.u64()?,
            index_len: r.u64()?,
            bloom_offset: r.u64()?,
            bloom_len: r.u64()?,
            num_entries: r.u64()?,
        };
        let version = r.u32()?;
        let magic = r.u32()?;
        if magic != MAGIC {
            return Err(Error::corruption("bad sstable magic"));
        }
        if version != VERSION {
            return Err(Error::corruption(format!(
                "unsupported sstable version {version}"
            )));
        }
        Ok(footer)
    }

    /// Check the sections lie inside a file of `file_len` bytes.
    pub fn validate(&self, file_len: u64) -> Result<()> {
        let end = file_len - FOOTER_LEN as u64;
        let in_range = |off: u64, len: u64| off.checked_add(len).is_some_and(|e| e <= end);
        if !in_range(self.index_offset, self.index_len) {
            return Err(Error::corruption("index block out of range"));
        }
        if !in_range(self.bloom_offset, self.bloom_len) {
            return Err(Error::corruption("bloom block out of range"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let f = Footer {
            index_offset: 100,
            index_len: 20,
            bloom_offset: 120,
            bloom_len: 30,
            num_entries: 7,
        };
        let mut buf = Vec::new();
        f.encode(&mut buf);
        assert_eq!(buf.len(), FOOTER_LEN);
        assert_eq!(Footer::decode(&buf).unwrap(), f);
    }

    #[test]
    fn rejects_bad_magic_version_and_length() {
        let f = Footer {
            index_offset: 0,
            index_len: 0,
            bloom_offset: 0,
            bloom_len: 0,
            num_entries: 0,
        };
        let mut buf = Vec::new();
        f.encode(&mut buf);
        let mut bad_magic = buf.clone();
        bad_magic[FOOTER_LEN - 1] ^= 1;
        assert!(Footer::decode(&bad_magic).unwrap_err().is_corruption());
        let mut bad_version = buf.clone();
        bad_version[FOOTER_LEN - 8] = 9;
        assert!(Footer::decode(&bad_version).unwrap_err().is_corruption());
        assert!(Footer::decode(&buf[1..]).unwrap_err().is_corruption());
    }

    #[test]
    fn validates_ranges() {
        let f = Footer {
            index_offset: 100,
            index_len: 20,
            bloom_offset: 120,
            bloom_len: 30,
            num_entries: 1,
        };
        assert!(f.validate(150 + FOOTER_LEN as u64).is_ok());
        assert!(f.validate(149 + FOOTER_LEN as u64).is_err());
        let overflow = Footer {
            index_offset: u64::MAX,
            index_len: 1,
            ..f
        };
        assert!(overflow.validate(1000).is_err());
    }
}
