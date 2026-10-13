//! Merging iterators.
//!
//! [`MergeIter`] combines several sorted sources into one sorted stream. When
//! the same key appears in more than one source, the source listed first
//! (the newest) wins and the others are skipped. [`Scan`] sits on top of it
//! and hides tombstones to produce the user-visible view of the database.

use std::fmt;

use crate::error::Result;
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
        MergeIter { sources, heads, primed: false, failed: false }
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
        let step = (|| -> Result<Option<(Vec<u8>, Entry)>> {
            if !self.primed {
                self.prime()?;
            }
            let Some(winner) = self.smallest() else { return Ok(None) };
            let (key, entry) = self.heads[winner].take().expect("winner has a head");
            // Advance the winner and every older source holding the same key.
            self.refill(winner)?;
            for i in winner + 1..self.heads.len() {
                if self.heads[i].as_ref().is_some_and(|(k, _)| *k == key) {
                    self.refill(i)?;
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
        Scan { inner: MergeIter::new(sources), remaining: None }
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

    // @@ITER_TESTS
}
