//! Atomic groups of writes.
//!
//! A [`WriteBatch`] is applied with [`crate::Db::write`]: all of its records
//! reach the log before any is applied to the memtable, so a crash either
//! keeps the whole batch or none of it.

use crate::wal::Record;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WriteBatch {
    records: Vec<Record>,
    approximate_bytes: usize,
}

impl WriteBatch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn put(&mut self, key: &[u8], value: &[u8]) -> &mut Self {
        self.approximate_bytes += key.len() + value.len();
        self.records.push(Record::Put {
            key: key.to_vec(),
            value: value.to_vec(),
        });
        self
    }

    pub fn delete(&mut self, key: &[u8]) -> &mut Self {
        self.approximate_bytes += key.len();
        self.records.push(Record::Delete { key: key.to_vec() });
        self
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Bytes of keys and values held, ignoring framing.
    pub fn approximate_bytes(&self) -> usize {
        self.approximate_bytes
    }

    pub fn clear(&mut self) {
        self.records.clear();
        self.approximate_bytes = 0;
    }

    pub(crate) fn records(&self) -> &[Record] {
        &self.records
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_records_in_order() {
        let mut b = WriteBatch::new();
        assert!(b.is_empty());
        b.put(b"a", b"1").delete(b"b").put(b"c", b"333");
        assert_eq!(b.len(), 3);
        assert_eq!(b.approximate_bytes(), 2 + 1 + 4);
        assert_eq!(b.records()[1], Record::Delete { key: b"b".to_vec() });
        b.clear();
        assert!(b.is_empty());
        assert_eq!(b.approximate_bytes(), 0);
    }
}
