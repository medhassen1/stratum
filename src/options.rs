//! Tunables for opening a database.

use crate::sstable::TableOptions;
use crate::wal::SyncMode;

#[derive(Clone, Debug)]
pub struct Options {
    /// Create the directory if it does not exist.
    pub create_if_missing: bool,
    /// Flush the memtable to an SSTable once it holds roughly this many bytes.
    pub memtable_bytes: usize,
    /// Durability of the write-ahead log.
    pub sync: SyncMode,
    /// Layout of SSTables produced by flushes.
    pub table: TableOptions,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            create_if_missing: true,
            memtable_bytes: 4 * 1024 * 1024,
            sync: SyncMode::None,
            table: TableOptions::default(),
        }
    }
}

impl Options {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn create_if_missing(mut self, v: bool) -> Self {
        self.create_if_missing = v;
        self
    }

    pub fn memtable_bytes(mut self, v: usize) -> Self {
        self.memtable_bytes = v.max(1024);
        self
    }

    pub fn sync(mut self, v: SyncMode) -> Self {
        self.sync = v;
        self
    }

    pub fn block_size(mut self, v: usize) -> Self {
        self.table.block_size = v.max(64);
        self
    }

    pub fn bloom_bits_per_key(mut self, v: usize) -> Self {
        self.table.bloom_bits_per_key = v;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_sensible() {
        let o = Options::default();
        assert_eq!(o.memtable_bytes, 4 * 1024 * 1024);
        assert_eq!(o.sync, SyncMode::None);
        assert_eq!(o.table.block_size, 4096);
        assert_eq!(o.table.bloom_bits_per_key, 10);
    }

    #[test]
    fn builder_applies_and_clamps() {
        let o = Options::new()
            .memtable_bytes(1)
            .block_size(1)
            .sync(SyncMode::Always)
            .bloom_bits_per_key(0);
        assert_eq!(o.memtable_bytes, 1024);
        assert_eq!(o.table.block_size, 64);
        assert_eq!(o.sync, SyncMode::Always);
        assert_eq!(o.table.bloom_bits_per_key, 0);
        assert!(o.create_if_missing);
        assert!(!Options::new().create_if_missing(false).create_if_missing);
    }
}
