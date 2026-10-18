//! Tunables for opening a database.

use std::sync::Arc;

use crate::sstable::TableOptions;
use crate::trace::Tracer;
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
    /// Bytes of decoded blocks kept in the shared cache; 0 disables caching.
    pub block_cache_bytes: usize,
    /// Compact level 0 once it holds this many tables; 0 turns automatic
    /// compaction off (`Db::compact` still works).
    pub l0_compaction_trigger: usize,
    /// Target size of level 1; each deeper level is `level_multiplier` times larger.
    pub level_base_bytes: u64,
    pub level_multiplier: u64,
    /// Compaction output files are split once they reach roughly this size.
    pub target_table_bytes: u64,
    /// Number of levels, counting level 0. The last one is the bottom level.
    pub max_levels: u32,
    /// Receives an event for flushes, compactions, recovery and failures.
    pub tracer: Option<Arc<dyn Tracer>>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            create_if_missing: true,
            memtable_bytes: 4 * 1024 * 1024,
            sync: SyncMode::None,
            table: TableOptions::default(),
            block_cache_bytes: 8 * 1024 * 1024,
            l0_compaction_trigger: 4,
            level_base_bytes: 10 * 1024 * 1024,
            level_multiplier: 10,
            target_table_bytes: 2 * 1024 * 1024,
            max_levels: 4,
            tracer: None,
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

    pub fn block_cache_bytes(mut self, v: usize) -> Self {
        self.block_cache_bytes = v;
        self
    }

    pub fn l0_compaction_trigger(mut self, v: usize) -> Self {
        self.l0_compaction_trigger = v;
        self
    }

    pub fn level_base_bytes(mut self, v: u64) -> Self {
        self.level_base_bytes = v.max(1);
        self
    }

    pub fn level_multiplier(mut self, v: u64) -> Self {
        self.level_multiplier = v.max(2);
        self
    }

    pub fn target_table_bytes(mut self, v: u64) -> Self {
        self.target_table_bytes = v.max(256);
        self
    }

    pub fn max_levels(mut self, v: u32) -> Self {
        self.max_levels = v.clamp(2, 8);
        self
    }

    /// Size limit for `level` (level 0 is governed by table count instead).
    pub fn level_limit_bytes(&self, level: u32) -> u64 {
        let mut limit = self.level_base_bytes;
        for _ in 1..level {
            limit = limit.saturating_mul(self.level_multiplier);
        }
        limit
    }

    /// Observe the engine with `tracer`; see [`crate::trace`].
    pub fn tracer(mut self, tracer: Arc<dyn Tracer>) -> Self {
        self.tracer = Some(tracer);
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
    fn compaction_options_clamp_and_scale() {
        let o = Options::new()
            .level_base_bytes(0)
            .level_multiplier(1)
            .target_table_bytes(1)
            .max_levels(99)
            .l0_compaction_trigger(0)
            .block_cache_bytes(0);
        assert_eq!(
            (o.level_base_bytes, o.level_multiplier, o.target_table_bytes),
            (1, 2, 256)
        );
        assert_eq!(
            (o.max_levels, o.l0_compaction_trigger, o.block_cache_bytes),
            (8, 0, 0)
        );
        let o = Options::new().level_base_bytes(100).level_multiplier(10);
        assert_eq!(
            (
                o.level_limit_bytes(1),
                o.level_limit_bytes(2),
                o.level_limit_bytes(3)
            ),
            (100, 1000, 10_000)
        );
        assert_eq!(Options::new().max_levels(1).max_levels, 2);
    }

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
