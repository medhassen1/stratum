//! Writes a complete SSTable from sorted entries.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use super::block::BlockBuilder;
use super::footer::{Footer, VERSION};
use super::index::Index;
use crate::bloom::BloomFilter;
use crate::error::{Error, Result};
use crate::memtable::Entry;

#[derive(Clone, Debug)]
pub struct TableOptions {
    /// Target uncompressed size of each data block.
    pub block_size: usize,
    /// Bits per key in the bloom filter; 0 disables it.
    pub bloom_bits_per_key: usize,
}

impl Default for TableOptions {
    fn default() -> Self {
        TableOptions {
            block_size: 4096,
            bloom_bits_per_key: 10,
        }
    }
}

#[derive(Debug)]
pub struct TableBuilder {
    path: PathBuf,
    file: BufWriter<File>,
    options: TableOptions,
    block: BlockBuilder,
    index: Index,
    keys: Vec<Vec<u8>>,
    offset: u64,
    num_entries: u64,
    last_key: Option<Vec<u8>>,
    first_key: Option<Vec<u8>>,
}

/// Summary returned once a table is finished.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableSummary {
    pub path: PathBuf,
    pub file_size: u64,
    pub num_entries: u64,
    pub num_blocks: usize,
    pub first_key: Option<Vec<u8>>,
    pub last_key: Option<Vec<u8>>,
}

impl TableBuilder {
    /// Create a new table file. Fails if the file already exists.
    pub fn create(path: impl AsRef<Path>, options: TableOptions) -> Result<TableBuilder> {
        let path = path.as_ref().to_path_buf();
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(TableBuilder {
            path,
            file: BufWriter::with_capacity(256 * 1024, file),
            options,
            block: BlockBuilder::new(),
            index: Index::new(),
            keys: Vec::new(),
            offset: 0,
            num_entries: 0,
            last_key: None,
            first_key: None,
        })
    }

    /// Add an entry. Keys must arrive in strictly increasing order.
    pub fn add(&mut self, key: &[u8], entry: &Entry) -> Result<()> {
        if key.is_empty() {
            return Err(Error::invalid("empty key"));
        }
        if let Some(last) = &self.last_key {
            if key <= last.as_slice() {
                return Err(Error::invalid("keys must be added in increasing order"));
            }
        }
        if self.first_key.is_none() {
            self.first_key = Some(key.to_vec());
        }
        self.block.add(key, entry);
        if self.options.bloom_bits_per_key > 0 {
            self.keys.push(key.to_vec());
        }
        self.last_key = Some(key.to_vec());
        self.num_entries += 1;
        if self.block.size_estimate() >= self.options.block_size {
            self.flush_block()?;
        }
        Ok(())
    }

    fn flush_block(&mut self) -> Result<()> {
        if self.block.is_empty() {
            return Ok(());
        }
        let last_key = self.block.last_key().to_vec();
        let bytes = self.block.finish();
        self.file.write_all(&bytes)?;
        self.index.push(&last_key, self.offset, bytes.len() as u64);
        self.offset += bytes.len() as u64;
        Ok(())
    }

    pub fn num_entries(&self) -> u64 {
        self.num_entries
    }

    /// Approximate bytes written so far.
    pub fn size_estimate(&self) -> u64 {
        self.offset + self.block.size_estimate() as u64
    }

    /// Write the bloom filter, index and footer, then sync the file.
    pub fn finish(mut self) -> Result<TableSummary> {
        self.flush_block()?;

        let bloom_offset = self.offset;
        let mut bloom_bytes = Vec::new();
        if self.options.bloom_bits_per_key > 0 {
            let mut bloom =
                BloomFilter::with_capacity(self.keys.len(), self.options.bloom_bits_per_key);
            for k in &self.keys {
                bloom.insert(k);
            }
            bloom.encode_checked(&mut bloom_bytes);
        }
        self.file.write_all(&bloom_bytes)?;
        self.offset += bloom_bytes.len() as u64;

        let index_offset = self.offset;
        let index_bytes = self.index.encode();
        self.file.write_all(&index_bytes)?;
        self.offset += index_bytes.len() as u64;

        let footer = Footer {
            index_offset,
            index_len: index_bytes.len() as u64,
            bloom_offset,
            bloom_len: bloom_bytes.len() as u64,
            num_entries: self.num_entries,
            version: VERSION,
        };
        let mut footer_bytes = Vec::new();
        footer.encode(&mut footer_bytes);
        self.file.write_all(&footer_bytes)?;
        self.offset += footer_bytes.len() as u64;

        self.file.flush()?;
        self.file.get_ref().sync_all()?;

        Ok(TableSummary {
            path: self.path,
            file_size: self.offset,
            num_entries: self.num_entries,
            num_blocks: self.index.len(),
            first_key: self.first_key,
            last_key: self.last_key,
        })
    }

    /// Abandon the table and remove the partial file.
    pub fn abandon(self) {
        let path = self.path.clone();
        drop(self);
        let _ = std::fs::remove_file(path);
    }
}
