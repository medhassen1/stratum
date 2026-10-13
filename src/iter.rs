//! Merging iterators.
//!
//! [`MergeIter`] combines several sorted sources into one sorted stream. When
//! the same key appears in more than one source, the source listed first
//! (the newest) wins and the others are skipped. [`Scan`] sits on top of it
//! and hides tombstones to produce the user-visible view of the database.

use std::fmt;

use crate::error::{Error, Result};
use crate::memtable::Entry;

/// One element of a sorted source.
pub type Item = Result<(Vec<u8>, Entry)>;

/// A boxed sorted source of entries.
pub type Source = Box<dyn Iterator<Item = Item>>;

/// Wrap already-materialised entries as a source.
pub fn source_from_vec(items: Vec<(Vec<u8>, Entry)>) -> Source {
    Box::new(items.into_iter().map(Ok))
}

pub struct MergeIter {
    sources: Vec<Source>,
    heads: Vec<Option<(Vec<u8>, Entry)>>,
    primed: bool,
    failed: bool,
    /// An error hit while advancing past an entry we are about to return;
    /// reported on the following call so that entry is not lost.
    pending: Option<Error>,
}

impl fmt::Debug for MergeIter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MergeIter")
            .field("sources", &self.sources.len())
            .field("primed", &self.primed)
            .field("failed", &self.failed)
            .finish()
    }
}

impl MergeIter {
    /// `sources` must be ordered newest first.
    pub fn new(sources: Vec<Source>) -> Self {
        let heads = sources.iter().map(|_| None).collect();
        MergeIter {
            sources,
            heads,
            primed: false,
            failed: false,
            pending: None,
        }
    }

    fn refill(&mut self, i: usize) -> Result<()> {
        self.heads[i] = match self.sources[i].next() {
            None => None,
            Some(Ok(kv)) => Some(kv),
            Some(Err(e)) => return Err(e),
        };
        Ok(())
    }

    /// Pull the first element of every source.
    fn prime(&mut self) -> Result<()> {
        for i in 0..self.sources.len() {
            self.refill(i)?;
        }
        self.primed = true;
        Ok(())
    }

    /// Index of the head with the smallest key; the lowest index wins ties.
    fn smallest(&self) -> Option<usize> {
        let mut best: Option<usize> = None;
        for (i, head) in self.heads.iter().enumerate() {
            let Some((key, _)) = head else { continue };
            match best {
                None => best = Some(i),
                Some(b) => {
                    let best_key = &self.heads[b].as_ref().expect("best has a head").0;
                    if key < best_key {
                        best = Some(i);
                    }
                }
            }
        }
        best
    }

    // @@MERGE_IMPL
}

impl Iterator for MergeIter {
    type Item = Item;

    fn next(&mut self) -> Option<Item> {
        if self.failed {
            return None;
        }
        if let Some(e) = self.pending.take() {
            self.failed = true;
            return Some(Err(e));
        }
        let step = (|| -> Result<Option<(Vec<u8>, Entry)>> {
            if !self.primed {
                self.prime()?;
            }
            let Some(winner) = self.smallest() else {
                return Ok(None);
            };
            let (key, entry) = self.heads[winner].take().expect("winner has a head");
            // Advance the winner and every older source holding the same key.
            let advance = |this: &mut Self, i: usize| {
                if let Err(e) = this.refill(i) {
                    this.pending.get_or_insert(e);
                }
            };
            advance(self, winner);
            for i in winner + 1..self.heads.len() {
                if self.heads[i].as_ref().is_some_and(|(k, _)| *k == key) {
                    advance(self, i);
                }
            }
            Ok(Some((key, entry)))
        })();
        match step {
            Ok(Some(kv)) => Some(Ok(kv)),
            Ok(None) => None,
            Err(e) => {
                self.failed = true;
                Some(Err(e))
            }
        }
    }
}

/// User-visible range scan: newest version of each key, tombstones removed.
#[derive(Debug)]
pub struct Scan {
    inner: MergeIter,
    remaining: Option<usize>,
}

impl Scan {
    pub fn new(sources: Vec<Source>) -> Self {
        Scan {
            inner: MergeIter::new(sources),
            remaining: None,
        }
    }

    /// Stop after `n` live entries.
    pub fn limit(mut self, n: usize) -> Self {
        self.remaining = Some(n);
        self
    }

    /// Drain the scan into a vector of pairs.
    pub fn collect_pairs(self) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        self.collect()
    }

    /// Drain the scan and return it newest-key-first.
    pub fn collect_reversed(self) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let mut all = self.collect_pairs()?;
        all.reverse();
        Ok(all)
    }
}

impl Iterator for Scan {
    type Item = Result<(Vec<u8>, Vec<u8>)>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == Some(0) {
            return None;
        }
        loop {
            match self.inner.next()? {
                Err(e) => return Some(Err(e)),
                Ok((key, Entry::Value(value))) => {
                    if let Some(n) = &mut self.remaining {
                        *n -= 1;
                    }
                    return Some(Ok((key, value)));
                }
                Ok((_, Entry::Tombstone)) => continue,
            }
        }
    }
}

// @@ITER_TYPES

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Entry {
        Entry::Value(s.as_bytes().to_vec())
    }

    fn src(items: &[(&str, Option<&str>)]) -> Source {
        source_from_vec(
            items
                .iter()
                .map(|(k, val)| (k.as_bytes().to_vec(), val.map_or(Entry::Tombstone, v)))
                .collect(),
        )
    }

    fn merged(sources: Vec<Source>) -> Vec<(String, Option<String>)> {
        MergeIter::new(sources)
            .map(|r| {
                let (k, e) = r.unwrap();
                let val = e.value().map(|b| String::from_utf8(b.to_vec()).unwrap());
                (String::from_utf8(k).unwrap(), val)
            })
            .collect()
    }

    fn pair(k: &str, val: Option<&str>) -> (String, Option<String>) {
        (k.to_string(), val.map(String::from))
    }

    #[test]
    fn merges_disjoint_sources_in_key_order() {
        let out = merged(vec![
            src(&[("b", Some("2")), ("d", Some("4"))]),
            src(&[("a", Some("1")), ("c", Some("3"))]),
        ]);
        let keys: Vec<&str> = out.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["a", "b", "c", "d"]);
    }

    #[test]
    fn newest_source_wins_duplicates() {
        let out = merged(vec![
            src(&[("a", Some("new")), ("c", None)]),
            src(&[("a", Some("mid")), ("b", Some("mid"))]),
            src(&[("a", Some("old")), ("c", Some("old")), ("d", Some("old"))]),
        ]);
        assert_eq!(
            out,
            vec![
                pair("a", Some("new")),
                pair("b", Some("mid")),
                pair("c", None),
                pair("d", Some("old"))
            ]
        );
    }

    #[test]
    fn empty_and_single_sources() {
        assert!(merged(vec![]).is_empty());
        assert!(merged(vec![src(&[]), src(&[])]).is_empty());
        assert_eq!(
            merged(vec![src(&[]), src(&[("x", Some("1"))])]),
            vec![pair("x", Some("1"))]
        );
    }

    #[test]
    fn errors_are_reported_once_then_the_stream_ends() {
        let failing: Source =
            Box::new(vec![Ok((b"a".to_vec(), v("1"))), Err(Error::corruption("boom"))].into_iter());
        let mut it = MergeIter::new(vec![failing, src(&[("b", Some("2"))])]);
        assert!(it.next().unwrap().is_ok());
        assert!(it.next().unwrap().unwrap_err().is_corruption());
        assert!(it.next().is_none());
    }

    #[test]
    fn scan_hides_tombstones_and_shadowed_values() {
        let scan = Scan::new(vec![
            src(&[("a", None), ("b", Some("new"))]),
            src(&[("a", Some("old")), ("b", Some("old")), ("c", Some("c"))]),
        ]);
        let out = scan.collect_pairs().unwrap();
        assert_eq!(
            out,
            vec![
                (b"b".to_vec(), b"new".to_vec()),
                (b"c".to_vec(), b"c".to_vec())
            ]
        );
    }

    #[test]
    fn scan_limit_counts_only_live_entries() {
        let sources = || {
            vec![src(&[
                ("a", None),
                ("b", Some("1")),
                ("c", None),
                ("d", Some("2")),
                ("e", Some("3")),
            ])]
        };
        let keys = |s: Scan| -> Vec<Vec<u8>> { s.map(|r| r.unwrap().0).collect() };
        assert_eq!(
            keys(Scan::new(sources()).limit(2)),
            vec![b"b".to_vec(), b"d".to_vec()]
        );
        assert!(keys(Scan::new(sources()).limit(0)).is_empty());
        assert_eq!(keys(Scan::new(sources()).limit(99)).len(), 3);
    }

    #[test]
    fn scan_can_be_reversed() {
        let scan = Scan::new(vec![src(&[
            ("a", Some("1")),
            ("b", Some("2")),
            ("c", Some("3")),
        ])]);
        let keys: Vec<Vec<u8>> = scan
            .collect_reversed()
            .unwrap()
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(keys, vec![b"c".to_vec(), b"b".to_vec(), b"a".to_vec()]);
    }

    // @@ITER_TESTS
}
