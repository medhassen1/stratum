//! Reads an SSTable produced by `TableBuilder`.
//!
//! A [`Table`] is a cheap handle onto shared, immutable state. Reads use
//! positioned I/O (`pread`), so they need no seek position and iterators can
//! keep reading a table after the database has dropped it from its live set.

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::block::Block;
use super::footer::{Footer, FOOTER_LEN};
use super::index::{BlockHandle, Index};
use crate::bloom::BloomFilter;
use crate::cache::BlockCache;
use crate::error::{Error, Result};
use crate::memtable::Entry;

#[derive(Debug)]
struct Inner {
    file: File,
    footer: Footer,
    index: Index,
    bloom: Option<BloomFilter>,
    /// Identifies this table's blocks in the shared cache.
    id: u64,
    cache: Option<BlockCache>,
}

impl Inner {
    /// Fetch a data block, going through the shared cache when there is one.
    fn read_block(&self, handle: &BlockHandle) -> Result<Arc<Block>> {
        if let Some(cache) = &self.cache {
            if let Some(hit) = cache.get(self.id, handle.offset) {
                return Ok(hit);
            }
        }
        let bytes = read_exact_at(&self.file, handle.offset, handle.len as usize)?;
        let block = Arc::new(Block::parse(bytes)?);
        if let Some(cache) = &self.cache {
            cache.insert(self.id, handle.offset, Arc::clone(&block));
        }
        Ok(block)
    }
}

#[derive(Clone, Debug)]
pub struct Table {
    path: PathBuf,
    inner: Arc<Inner>,
    file_size: u64,
}

impl Table {
    /// Open a table, reading and validating its footer, index and bloom filter.
    pub fn open(path: impl AsRef<Path>) -> Result<Table> {
        Self::open_with(path, 0, None)
    }

    /// Open a table whose blocks are cached under `id` in `cache`.
    pub fn open_with(path: impl AsRef<Path>, id: u64, cache: Option<BlockCache>) -> Result<Table> {
        let path = path.as_ref().to_path_buf();
        let file = File::open(&path)?;
        let file_size = file.metadata()?.len();
        if file_size < FOOTER_LEN as u64 {
            return Err(Error::corruption("sstable smaller than footer"));
        }
        let footer_bytes = read_exact_at(&file, file_size - FOOTER_LEN as u64, FOOTER_LEN)?;
        let footer = Footer::decode(&footer_bytes)?;
        footer.validate(file_size)?;

        let index_bytes = read_exact_at(&file, footer.index_offset, footer.index_len as usize)?;
        let index = Index::decode(&index_bytes)?;

        let bloom = if footer.bloom_len > 0 {
            let bytes = read_exact_at(&file, footer.bloom_offset, footer.bloom_len as usize)?;
            Some(BloomFilter::decode(&bytes)?)
        } else {
            None
        };

        let inner = Inner { file, footer, index, bloom, id, cache };
        Ok(Table { path, inner: Arc::new(inner), file_size })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn num_entries(&self) -> u64 {
        self.inner.footer.num_entries
    }

    pub fn num_blocks(&self) -> usize {
        self.inner.index.len()
    }

    pub fn file_size(&self) -> u64 {
        self.file_size
    }

    pub fn last_key(&self) -> Option<&[u8]> {
        self.inner.index.last_key()
    }

    /// Cheap negative check using the bloom filter.
    pub fn may_contain(&self, key: &[u8]) -> bool {
        match &self.inner.bloom {
            Some(b) => b.may_contain(key),
            None => true,
        }
    }

    fn read_block(&self, handle: &BlockHandle) -> Result<Arc<Block>> {
        self.inner.read_block(handle)
    }

    /// Point lookup. `Ok(None)` means the table has no entry for `key`.
    pub fn get(&mut self, key: &[u8]) -> Result<Option<Entry>> {
        if !self.may_contain(key) {
            return Ok(None);
        }
        let handle = match self.inner.index.find(key) {
            Some(h) => h.clone(),
            None => return Ok(None),
        };
        let block = self.read_block(&handle)?;
        block.get(key)
    }

    /// Read every entry in order. Intended for tooling and tests; it loads one
    /// block at a time.
    pub fn scan(&mut self) -> Result<Vec<(Vec<u8>, Entry)>> {
        let handles: Vec<BlockHandle> = self.inner.index.handles().to_vec();
        let mut out = Vec::with_capacity(self.inner.footer.num_entries as usize);
        for h in &handles {
            let block = self.read_block(h)?;
            for item in block.iter() {
                let (k, e) = item?;
                out.push((k.to_vec(), e));
            }
        }
        Ok(out)
    }

    /// Number the cache knows this table by.
    pub fn id(&self) -> u64 {
        self.inner.id
    }

    /// Smallest key in the table, read from its first block.
    pub fn first_key(&self) -> Result<Option<Vec<u8>>> {
        match self.inner.index.handles().first() {
            None => Ok(None),
            Some(h) => {
                let block = self.read_block(h)?;
                Ok(block.entries()?.into_iter().next().map(|(k, _)| k))
            }
        }
    }

    // @@TABLE_IMPL
}

fn read_exact_at(file: &File, offset: u64, len: usize) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; len];
    file.read_exact_at(&mut buf, offset)?;
    Ok(buf)
}
