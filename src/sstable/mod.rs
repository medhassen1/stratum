//! Sorted string tables: immutable, sorted key-value files.
//!
//! ```text
//! +------------------+------------------+-----+-------+-------+--------+
//! | data block 0     | data block 1     | ... | bloom | index | footer |
//! +------------------+------------------+-----+-------+-------+--------+
//! ```

pub(crate) mod block;
mod builder;
mod footer;
mod index;
mod reader;

pub use builder::{TableBuilder, TableOptions, TableSummary};
pub use footer::{FOOTER_LEN, MAGIC, VERSION};
pub use reader::{Table, TableIter};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memtable::Entry;
    use std::fs;
    use std::path::PathBuf;

    fn temp_file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("stratum-sst-{}-{}", std::process::id(), name));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.join("000001.sst")
    }

    fn build(path: &PathBuf, n: usize, opts: TableOptions) -> TableSummary {
        let mut b = TableBuilder::create(path, opts).unwrap();
        for i in 0..n {
            let key = format!("key-{i:06}");
            let entry = if i % 10 == 3 {
                Entry::Tombstone
            } else {
                Entry::Value(format!("value-{i}").into_bytes())
            };
            b.add(key.as_bytes(), &entry).unwrap();
        }
        b.finish().unwrap()
    }

    #[test]
    fn build_and_read_back_every_key() {
        let path = temp_file("roundtrip");
        let summary = build(
            &path,
            1000,
            TableOptions {
                block_size: 512,
                bloom_bits_per_key: 10,
            },
        );
        assert_eq!(summary.num_entries, 1000);
        assert!(
            summary.num_blocks > 10,
            "expected many blocks, got {}",
            summary.num_blocks
        );
        assert_eq!(summary.first_key.as_deref(), Some(b"key-000000" as &[u8]));
        assert_eq!(summary.last_key.as_deref(), Some(b"key-000999" as &[u8]));

        let mut t = Table::open(&path).unwrap();
        assert_eq!(t.num_entries(), 1000);
        assert_eq!(t.num_blocks(), summary.num_blocks);
        assert_eq!(t.file_size(), summary.file_size);
        for i in 0..1000 {
            let key = format!("key-{i:06}");
            let got = t
                .get(key.as_bytes())
                .unwrap()
                .unwrap_or_else(|| panic!("missing {key}"));
            if i % 10 == 3 {
                assert_eq!(got, Entry::Tombstone);
            } else {
                assert_eq!(got, Entry::Value(format!("value-{i}").into_bytes()));
            }
        }
        assert_eq!(t.get(b"key-001000").unwrap(), None);
        assert_eq!(t.get(b"a").unwrap(), None);
        assert_eq!(t.get(b"key-000500x").unwrap(), None);
    }

    #[test]
    fn scan_returns_sorted_entries() {
        let path = temp_file("scan");
        build(&path, 100, TableOptions::default());
        let mut t = Table::open(&path).unwrap();
        let all = t.scan().unwrap();
        assert_eq!(all.len(), 100);
        assert!(all.windows(2).all(|w| w[0].0 < w[1].0));
        assert_eq!(t.last_key(), Some(b"key-000099" as &[u8]));
    }

    #[test]
    fn works_without_bloom_filter() {
        let path = temp_file("nobloom");
        build(
            &path,
            50,
            TableOptions {
                block_size: 4096,
                bloom_bits_per_key: 0,
            },
        );
        let mut t = Table::open(&path).unwrap();
        assert!(t.may_contain(b"anything"));
        assert_eq!(
            t.get(b"key-000007").unwrap(),
            Some(Entry::Value(b"value-7".to_vec()))
        );
        assert_eq!(t.get(b"nope").unwrap(), None);
    }

    #[test]
    fn bloom_filter_rejects_absent_keys() {
        let path = temp_file("bloom");
        build(&path, 500, TableOptions::default());
        let t = Table::open(&path).unwrap();
        assert!(t.may_contain(b"key-000123"));
        let misses = (0..1000)
            .filter(|i| !t.may_contain(format!("absent-{i}").as_bytes()))
            .count();
        assert!(misses > 950, "bloom rejected only {misses}/1000");
    }

    #[test]
    fn first_and_last_key() {
        let path = temp_file("firstlast");
        build(&path, 40, TableOptions { block_size: 128, bloom_bits_per_key: 10 });
        let t = Table::open(&path).unwrap();
        assert_eq!(t.first_key().unwrap(), Some(b"key-000000".to_vec()));
        assert_eq!(t.last_key(), Some(b"key-000039" as &[u8]));
        let empty = temp_file("firstlast-empty");
        TableBuilder::create(&empty, TableOptions::default()).unwrap().finish().unwrap();
        assert_eq!(Table::open(&empty).unwrap().first_key().unwrap(), None);
    }

    #[test]
    fn cached_reads_hit_after_the_first_miss() {
        use crate::cache::BlockCache;
        let path = temp_file("cached");
        build(&path, 300, TableOptions { block_size: 256, bloom_bits_per_key: 10 });
        let cache = BlockCache::new(1 << 20);
        let mut t = Table::open_with(&path, 7, Some(cache.clone())).unwrap();
        assert_eq!(t.id(), 7);
        let first = t.get(b"key-000100").unwrap();
        assert_eq!(cache.stats().misses, 1);
        assert_eq!(t.get(b"key-000100").unwrap(), first);
        assert_eq!(t.get(b"key-000101").unwrap().is_some(), true);
        let s = cache.stats();
        assert_eq!((s.hits, s.misses), (2, 1));
        assert_eq!(cache.evict_table(7), 1);
    }

    #[test]
    fn empty_table() {
        let path = temp_file("empty");
        let summary = TableBuilder::create(&path, TableOptions::default())
            .unwrap()
            .finish()
            .unwrap();
        assert_eq!(summary.num_entries, 0);
        assert_eq!(summary.first_key, None);
        let mut t = Table::open(&path).unwrap();
        assert_eq!(t.get(b"x").unwrap(), None);
        assert!(t.scan().unwrap().is_empty());
    }

    #[test]
    fn rejects_out_of_order_and_empty_keys() {
        let path = temp_file("order");
        let mut b = TableBuilder::create(&path, TableOptions::default()).unwrap();
        b.add(b"b", &Entry::Tombstone).unwrap();
        assert!(b.add(b"a", &Entry::Tombstone).is_err());
        assert!(b.add(b"b", &Entry::Tombstone).is_err());
        assert!(b.add(b"", &Entry::Tombstone).is_err());
        b.abandon();
        assert!(!path.exists());
    }

    #[test]
    fn refuses_to_overwrite_existing_file() {
        let path = temp_file("exists");
        build(&path, 1, TableOptions::default());
        assert!(TableBuilder::create(&path, TableOptions::default()).is_err());
    }

    #[test]
    fn detects_truncated_and_corrupted_files() {
        let path = temp_file("corrupt");
        build(
            &path,
            200,
            TableOptions {
                block_size: 256,
                bloom_bits_per_key: 10,
            },
        );
        let original = fs::read(&path).unwrap();

        fs::write(&path, &original[..original.len() - 1]).unwrap();
        assert!(Table::open(&path).is_err());

        fs::write(&path, &original[..10]).unwrap();
        assert!(Table::open(&path).unwrap_err().is_corruption());

        let mut flipped = original.clone();
        flipped[5] ^= 0xFF; // inside the first data block
        fs::write(&path, &flipped).unwrap();
        let mut t = Table::open(&path).unwrap();
        assert!(t.get(b"key-000000").unwrap_err().is_corruption());
    }
}
