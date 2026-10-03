//! Reads an SSTable produced by `TableBuilder`.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use super::block::Block;
use super::footer::{Footer, FOOTER_LEN};
use super::index::{BlockHandle, Index};
use crate::bloom::BloomFilter;
use crate::error::{Error, Result};
use crate::memtable::Entry;

#[derive(Debug)]
pub struct Table {
    path: PathBuf,
    file: File,
    footer: Footer,
    index: Index,
    bloom: Option<BloomFilter>,
    file_size: u64,
}

impl Table {
    /// Open a table, reading and validating its footer, index and bloom filter.
    pub fn open(path: impl AsRef<Path>) -> Result<Table> {
        let path = path.as_ref().to_path_buf();
        let mut file = File::open(&path)?;
        let file_size = file.metadata()?.len();
        if file_size < FOOTER_LEN as u64 {
            return Err(Error::corruption("sstable smaller than footer"));
        }
        let footer_bytes = read_exact_at(&mut file, file_size - FOOTER_LEN as u64, FOOTER_LEN)?;
        let footer = Footer::decode(&footer_bytes)?;
        footer.validate(file_size)?;

        let index_bytes = read_exact_at(&mut file, footer.index_offset, footer.index_len as usize)?;
        let index = Index::decode(&index_bytes)?;

        let bloom = if footer.bloom_len > 0 {
            let bytes = read_exact_at(&mut file, footer.bloom_offset, footer.bloom_len as usize)?;
            Some(BloomFilter::decode(&bytes)?)
        } else {
            None
        };

        Ok(Table {
            path,
            file,
            footer,
            index,
            bloom,
            file_size,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn num_entries(&self) -> u64 {
        self.footer.num_entries
    }

    pub fn num_blocks(&self) -> usize {
        self.index.len()
    }

    pub fn file_size(&self) -> u64 {
        self.file_size
    }

    pub fn last_key(&self) -> Option<&[u8]> {
        self.index.last_key()
    }

    /// Cheap negative check using the bloom filter.
    pub fn may_contain(&self, key: &[u8]) -> bool {
        match &self.bloom {
            Some(b) => b.may_contain(key),
            None => true,
        }
    }

    fn read_block(&mut self, handle: &BlockHandle) -> Result<Block> {
        let bytes = read_exact_at(&mut self.file, handle.offset, handle.len as usize)?;
        Block::parse(bytes)
    }

    /// Point lookup. `Ok(None)` means the table has no entry for `key`.
    pub fn get(&mut self, key: &[u8]) -> Result<Option<Entry>> {
        if !self.may_contain(key) {
            return Ok(None);
        }
        let handle = match self.index.find(key) {
            Some(h) => h.clone(),
            None => return Ok(None),
        };
        let block = self.read_block(&handle)?;
        block.get(key)
    }

    /// Read every entry in order. Intended for tooling and tests; it loads one
    /// block at a time.
    pub fn scan(&mut self) -> Result<Vec<(Vec<u8>, Entry)>> {
        let handles: Vec<BlockHandle> = self.index.handles().to_vec();
        let mut out = Vec::with_capacity(self.footer.num_entries as usize);
        for h in &handles {
            let block = self.read_block(h)?;
            for item in block.iter() {
                let (k, e) = item?;
                out.push((k.to_vec(), e));
            }
        }
        Ok(out)
    }
}

fn read_exact_at(file: &mut File, offset: u64, len: usize) -> Result<Vec<u8>> {
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf)?;
    Ok(buf)
}
