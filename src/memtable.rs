//! In-memory sorted table of recent writes.
//!
//! The memtable holds every mutation since the last flush. Deletes are stored
//! as tombstones so that a delete can shadow an older value living in an
//! SSTable. Keys are kept sorted so a flush can stream them straight into an
//! SSTable builder.

use std::collections::BTreeMap;
use std::ops::Bound;

/// A value or a deletion marker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Value(Vec<u8>),
    Tombstone,
}

impl Entry {
    pub fn is_tombstone(&self) -> bool {
        matches!(self, Entry::Tombstone)
    }

    pub fn value(&self) -> Option<&[u8]> {
        match self {
            Entry::Value(v) => Some(v),
            Entry::Tombstone => None,
        }
    }

    fn size(&self) -> usize {
        match self {
            Entry::Value(v) => v.len(),
            Entry::Tombstone => 0,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct MemTable {
    map: BTreeMap<Vec<u8>, Entry>,
    /// Approximate bytes of keys and values held.
    approximate_size: usize,
}

impl MemTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert or overwrite a value.
    pub fn put(&mut self, key: &[u8], value: &[u8]) {
        self.insert(key, Entry::Value(value.to_vec()));
    }

    /// Record a deletion. The tombstone must be kept until it is compacted
    /// past any older SSTable that may still contain the key.
    pub fn delete(&mut self, key: &[u8]) {
        self.insert(key, Entry::Tombstone);
    }

    fn insert(&mut self, key: &[u8], entry: Entry) {
        let added = key.len() + entry.size();
        if let Some(old) = self.map.insert(key.to_vec(), entry) {
            self.approximate_size -= key.len() + old.size();
        }
        self.approximate_size += added;
    }

    /// Look a key up. `Some(Tombstone)` means "definitely deleted"; `None`
    /// means the memtable has no opinion and older data must be consulted.
    pub fn get(&self, key: &[u8]) -> Option<&Entry> {
        self.map.get(key)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn approximate_size(&self) -> usize {
        self.approximate_size
    }

    /// Iterate all entries in key order.
    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &Entry)> + '_ {
        self.map.iter().map(|(k, v)| (k.as_slice(), v))
    }

    /// Iterate entries whose key lies in `[start, end)`; `None` bounds are open.
    pub fn range<'a>(
        &'a self,
        start: Option<&'a [u8]>,
        end: Option<&'a [u8]>,
    ) -> impl Iterator<Item = (&'a [u8], &'a Entry)> + 'a {
        let lower = match start {
            Some(s) => Bound::Included(s),
            None => Bound::Unbounded,
        };
        let upper = match end {
            Some(e) => Bound::Excluded(e),
            None => Bound::Unbounded,
        };
        self.map
            .range::<[u8], _>((lower, upper))
            .map(|(k, v)| (k.as_slice(), v))
    }

    pub fn first_key(&self) -> Option<&[u8]> {
        self.map.keys().next().map(|k| k.as_slice())
    }

    pub fn last_key(&self) -> Option<&[u8]> {
        self.map.keys().next_back().map(|k| k.as_slice())
    }

    /// Remove everything, keeping allocated capacity where possible.
    pub fn clear(&mut self) {
        self.map.clear();
        self.approximate_size = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_get_delete() {
        let mut m = MemTable::new();
        assert!(m.get(b"a").is_none());
        m.put(b"a", b"1");
        assert_eq!(m.get(b"a"), Some(&Entry::Value(b"1".to_vec())));
        m.delete(b"a");
        assert_eq!(m.get(b"a"), Some(&Entry::Tombstone));
        assert!(m.get(b"a").unwrap().is_tombstone());
        assert_eq!(m.len(), 1);
    }

    #[test]
    fn overwrite_adjusts_size() {
        let mut m = MemTable::new();
        m.put(b"key", b"12345");
        assert_eq!(m.approximate_size(), 8);
        m.put(b"key", b"1");
        assert_eq!(m.approximate_size(), 4);
        m.delete(b"key");
        assert_eq!(m.approximate_size(), 3);
        m.clear();
        assert_eq!(m.approximate_size(), 0);
        assert!(m.is_empty());
    }

    #[test]
    fn iterates_in_key_order() {
        let mut m = MemTable::new();
        for k in ["delta", "alpha", "charlie", "bravo"] {
            m.put(k.as_bytes(), b"x");
        }
        let keys: Vec<&[u8]> = m.iter().map(|(k, _)| k).collect();
        assert_eq!(
            keys,
            vec![b"alpha" as &[u8], b"bravo", b"charlie", b"delta"]
        );
        assert_eq!(m.first_key(), Some(b"alpha" as &[u8]));
        assert_eq!(m.last_key(), Some(b"delta" as &[u8]));
    }

    #[test]
    fn range_bounds() {
        let mut m = MemTable::new();
        for k in ["a", "b", "c", "d", "e"] {
            m.put(k.as_bytes(), b"x");
        }
        let collect = |s: Option<&[u8]>, e: Option<&[u8]>| -> Vec<String> {
            m.range(s, e)
                .map(|(k, _)| String::from_utf8(k.to_vec()).unwrap())
                .collect()
        };
        assert_eq!(collect(Some(b"b"), Some(b"d")), vec!["b", "c"]);
        assert_eq!(collect(None, Some(b"b")), vec!["a"]);
        assert_eq!(collect(Some(b"d"), None), vec!["d", "e"]);
        assert_eq!(collect(None, None).len(), 5);
        assert!(collect(Some(b"x"), None).is_empty());
    }

    #[test]
    fn iteration_includes_tombstones() {
        let mut m = MemTable::new();
        m.put(b"keep", b"v");
        m.delete(b"drop");
        let entries: Vec<(&[u8], bool)> = m.iter().map(|(k, e)| (k, e.is_tombstone())).collect();
        assert_eq!(
            entries,
            vec![(b"drop" as &[u8], true), (b"keep" as &[u8], false)]
        );
        assert_eq!(m.get(b"keep").unwrap().value(), Some(b"v" as &[u8]));
        assert_eq!(m.get(b"drop").unwrap().value(), None);
    }

    #[test]
    fn binary_keys_sort_bytewise() {
        let mut m = MemTable::new();
        m.put(&[0xFF], b"hi");
        m.put(&[0x00, 0x01], b"lo");
        m.put(&[0x00], b"lowest");
        let keys: Vec<Vec<u8>> = m.iter().map(|(k, _)| k.to_vec()).collect();
        assert_eq!(keys, vec![vec![0x00], vec![0x00, 0x01], vec![0xFF]]);
    }
}
