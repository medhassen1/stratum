//! Caches shared across tables.
//!
//! [`LruCache`] is a byte-budgeted least-recently-used map built on a slab of
//! nodes linked into a doubly linked list, so `get`, `insert` and eviction are
//! all O(1). [`BlockCache`] wraps one behind a mutex for sharing between
//! SSTables and keeps hit and miss counters.

use std::collections::HashMap;
use std::fmt;
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::sstable::block::Block;

const NIL: usize = usize::MAX;

struct Node<K, V> {
    key: K,
    value: V,
    charge: usize,
    prev: usize,
    next: usize,
}

/// Least-recently-used cache bounded by the summed charge of its entries.
pub struct LruCache<K, V> {
    map: HashMap<K, usize>,
    nodes: Vec<Option<Node<K, V>>>,
    free: Vec<usize>,
    /// Most recently used.
    head: usize,
    /// Least recently used.
    tail: usize,
    used: usize,
    capacity: usize,
}

impl<K, V> fmt::Debug for LruCache<K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LruCache")
            .field("entries", &self.map.len())
            .field("used", &self.used)
            .field("capacity", &self.capacity)
            .finish()
    }
}

impl<K: Clone + Eq + Hash, V> LruCache<K, V> {
    /// A cache holding at most `capacity` units of charge.
    pub fn new(capacity: usize) -> Self {
        LruCache {
            map: HashMap::new(),
            nodes: Vec::new(),
            free: Vec::new(),
            head: NIL,
            tail: NIL,
            used: 0,
            capacity,
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Sum of the charges of all entries.
    pub fn used(&self) -> usize {
        self.used
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    fn node(&self, idx: usize) -> &Node<K, V> {
        self.nodes[idx].as_ref().expect("live node")
    }

    fn node_mut(&mut self, idx: usize) -> &mut Node<K, V> {
        self.nodes[idx].as_mut().expect("live node")
    }

    /// Unlink a node from the recency list without freeing it.
    fn detach(&mut self, idx: usize) {
        let (prev, next) = {
            let n = self.node(idx);
            (n.prev, n.next)
        };
        if prev != NIL {
            self.node_mut(prev).next = next;
        } else {
            self.head = next;
        }
        if next != NIL {
            self.node_mut(next).prev = prev;
        } else {
            self.tail = prev;
        }
    }

    /// Link a detached node in as the most recently used.
    fn push_front(&mut self, idx: usize) {
        let old_head = self.head;
        {
            let n = self.node_mut(idx);
            n.prev = NIL;
            n.next = old_head;
        }
        if old_head != NIL {
            self.node_mut(old_head).prev = idx;
        } else {
            self.tail = idx;
        }
        self.head = idx;
    }

    /// Look up `key` and mark it most recently used.
    pub fn get(&mut self, key: &K) -> Option<&V> {
        let idx = *self.map.get(key)?;
        self.detach(idx);
        self.push_front(idx);
        Some(&self.node(idx).value)
    }

    /// Look up `key` without changing its recency.
    pub fn peek(&self, key: &K) -> Option<&V> {
        self.map.get(key).map(|&idx| &self.node(idx).value)
    }

    pub fn contains(&self, key: &K) -> bool {
        self.map.contains_key(key)
    }

    fn free_node(&mut self, idx: usize) -> Node<K, V> {
        let node = self.nodes[idx].take().expect("live node");
        self.free.push(idx);
        self.used -= node.charge;
        self.map.remove(&node.key);
        node
    }

    /// Drop least recently used entries until the cache fits its capacity.
    /// Returns how many entries were evicted.
    fn evict_to_fit(&mut self) -> usize {
        let mut evicted = 0;
        while self.used > self.capacity && self.tail != NIL {
            let idx = self.tail;
            self.detach(idx);
            self.free_node(idx);
            evicted += 1;
        }
        evicted
    }

    /// Insert or replace `key`, charging `charge` units. Returns the number
    /// of entries evicted to make room. An entry larger than the whole cache
    /// is not stored.
    pub fn insert(&mut self, key: K, value: V, charge: usize) -> usize {
        self.remove(&key);
        if charge > self.capacity {
            return 0;
        }
        let node = Node {
            key: key.clone(),
            value,
            charge,
            prev: NIL,
            next: NIL,
        };
        let idx = match self.free.pop() {
            Some(i) => {
                self.nodes[i] = Some(node);
                i
            }
            None => {
                self.nodes.push(Some(node));
                self.nodes.len() - 1
            }
        };
        self.map.insert(key, idx);
        self.used += charge;
        self.push_front(idx);
        self.evict_to_fit()
    }

    /// Remove `key`, returning its value if it was present.
    pub fn remove(&mut self, key: &K) -> Option<V> {
        let idx = *self.map.get(key)?;
        self.detach(idx);
        Some(self.free_node(idx).value)
    }

    /// Keep only entries for which `keep` returns true; returns how many were dropped.
    pub fn retain(&mut self, mut keep: impl FnMut(&K, &V) -> bool) -> usize {
        let doomed: Vec<K> = self
            .map
            .iter()
            .filter(|(_, &idx)| {
                let n = self.node(idx);
                !keep(&n.key, &n.value)
            })
            .map(|(k, _)| k.clone())
            .collect();
        let count = doomed.len();
        for k in doomed {
            self.remove(&k);
        }
        count
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.nodes.clear();
        self.free.clear();
        self.head = NIL;
        self.tail = NIL;
        self.used = 0;
    }

    /// Keys from most to least recently used.
    pub fn keys_by_recency(&self) -> Vec<K> {
        let mut out = Vec::with_capacity(self.map.len());
        let mut at = self.head;
        while at != NIL {
            let n = self.node(at);
            out.push(n.key.clone());
            at = n.next;
        }
        out
    }

    // @@LRU_IMPL
}

/// Hit and miss counters plus current occupancy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub entries: usize,
    pub used_bytes: usize,
    pub capacity_bytes: usize,
}

impl CacheStats {
    /// Fraction of lookups that hit, or 0 when there have been none.
    pub fn hit_rate(&self) -> f64 {
        let total = self.hits + self.misses;
        if total == 0 {
            0.0
        } else {
            self.hits as f64 / total as f64
        }
    }
}

type BlockKey = (u64, u64);

struct BlockCacheInner {
    lru: LruCache<BlockKey, Arc<Block>>,
    hits: u64,
    misses: u64,
}

/// Decoded data blocks keyed by `(table number, block offset)`, shared by
/// every table in a database. Cloning is cheap and refers to the same cache.
#[derive(Clone)]
pub struct BlockCache {
    inner: Arc<Mutex<BlockCacheInner>>,
}

impl fmt::Debug for BlockCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BlockCache")
            .field("stats", &self.stats())
            .finish()
    }
}

impl BlockCache {
    pub fn new(capacity_bytes: usize) -> Self {
        BlockCache {
            inner: Arc::new(Mutex::new(BlockCacheInner {
                lru: LruCache::new(capacity_bytes),
                hits: 0,
                misses: 0,
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, BlockCacheInner> {
        // A panic while holding the lock cannot leave the cache logically
        // inconsistent, so recover from poisoning instead of propagating it.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Fetch a block, counting a hit or a miss.
    pub fn get(&self, table: u64, offset: u64) -> Option<Arc<Block>> {
        let mut inner = self.lock();
        match inner.lru.get(&(table, offset)).cloned() {
            Some(block) => {
                inner.hits += 1;
                Some(block)
            }
            None => {
                inner.misses += 1;
                None
            }
        }
    }

    pub fn insert(&self, table: u64, offset: u64, block: Arc<Block>) {
        let charge = block.size().max(1);
        self.lock().lru.insert((table, offset), block, charge);
    }

    /// Forget every block of `table`, e.g. after compaction deletes it.
    pub fn evict_table(&self, table: u64) -> usize {
        self.lock().lru.retain(|k, _| k.0 != table)
    }

    pub fn clear(&self) {
        self.lock().lru.clear();
    }

    pub fn stats(&self) -> CacheStats {
        let inner = self.lock();
        CacheStats {
            hits: inner.hits,
            misses: inner.misses,
            entries: inner.lru.len(),
            used_bytes: inner.lru.used(),
            capacity_bytes: inner.lru.capacity(),
        }
    }
}

// @@CACHE_TYPES

#[cfg(test)]
mod tests {
    #[allow(unused_imports)]
    use super::*;

    fn cache(cap: usize) -> LruCache<&'static str, u32> {
        LruCache::new(cap)
    }

    #[test]
    fn insert_and_get() {
        let mut c = cache(10);
        assert!(c.is_empty());
        c.insert("a", 1, 1);
        c.insert("b", 2, 1);
        assert_eq!(c.get(&"a"), Some(&1));
        assert_eq!(c.peek(&"b"), Some(&2));
        assert_eq!(c.get(&"zzz"), None);
        assert_eq!((c.len(), c.used(), c.capacity()), (2, 2, 10));
        assert!(c.contains(&"a") && !c.contains(&"q"));
    }

    #[test]
    fn evicts_least_recently_used_first() {
        let mut c = cache(3);
        c.insert("a", 1, 1);
        c.insert("b", 2, 1);
        c.insert("c", 3, 1);
        c.get(&"a"); // a is now freshest, b is oldest
        assert_eq!(c.insert("d", 4, 1), 1);
        assert!(!c.contains(&"b"));
        assert_eq!(c.keys_by_recency(), vec!["d", "a", "c"]);
    }

    #[test]
    fn peek_does_not_refresh() {
        let mut c = cache(2);
        c.insert("a", 1, 1);
        c.insert("b", 2, 1);
        c.peek(&"a");
        c.insert("c", 3, 1);
        assert!(!c.contains(&"a"), "peek must not protect a from eviction");
    }

    #[test]
    fn charges_are_respected_and_oversize_entries_rejected() {
        let mut c = cache(10);
        c.insert("big", 1, 6);
        c.insert("mid", 2, 4);
        assert_eq!(c.used(), 10);
        assert_eq!(c.insert("new", 3, 5), 1, "evicts only big, freeing 6");
        assert_eq!(c.keys_by_recency(), vec!["new", "mid"]);
        assert_eq!(c.insert("huge", 4, 11), 0);
        assert!(!c.contains(&"huge"));
        assert_eq!(c.used(), 9);
    }

    #[test]
    fn replacing_a_key_updates_charge_and_recency() {
        let mut c = cache(10);
        c.insert("a", 1, 4);
        c.insert("b", 2, 4);
        c.insert("a", 9, 2);
        assert_eq!(c.used(), 6);
        assert_eq!(c.get(&"a"), Some(&9));
        assert_eq!(c.keys_by_recency(), vec!["a", "b"]);
    }

    #[test]
    fn remove_retain_and_clear() {
        let mut c = cache(10);
        for (i, k) in ["a", "b", "c", "d"].into_iter().enumerate() {
            c.insert(k, i as u32, 1);
        }
        assert_eq!(c.remove(&"b"), Some(1));
        assert_eq!(c.remove(&"b"), None);
        assert_eq!(c.retain(|_, v| *v % 2 == 0), 1);
        assert_eq!(c.keys_by_recency(), vec!["c", "a"]);
        c.clear();
        assert!(c.is_empty() && c.used() == 0);
        c.insert("z", 0, 1);
        assert_eq!(c.keys_by_recency(), vec!["z"]);
    }

    #[test]
    fn slots_are_reused_after_eviction() {
        let mut c = cache(2);
        for i in 0..100u32 {
            let key: &'static str = Box::leak(format!("k{i}").into_boxed_str());
            c.insert(key, i, 1);
        }
        assert_eq!(c.len(), 2);
        assert!(c.nodes.len() <= 3, "slab grew to {}", c.nodes.len());
    }

    fn block(n: u8) -> Arc<Block> {
        use crate::memtable::Entry;
        use crate::sstable::block::BlockBuilder;
        let mut b = BlockBuilder::new();
        b.add(&[n], &Entry::Value(vec![n; 10]));
        Arc::new(Block::parse(b.finish()).unwrap())
    }

    #[test]
    fn block_cache_counts_hits_and_misses() {
        let c = BlockCache::new(1000);
        assert!(c.get(1, 0).is_none());
        c.insert(1, 0, block(1));
        assert!(c.get(1, 0).is_some());
        assert!(c.get(1, 0).is_some());
        assert!(c.get(2, 0).is_none());
        let s = c.stats();
        assert_eq!((s.hits, s.misses, s.entries), (2, 2, 1));
        assert!((s.hit_rate() - 0.5).abs() < 1e-9);
        assert!(s.used_bytes > 0 && s.capacity_bytes == 1000);
        assert_eq!(CacheStats::default().hit_rate(), 0.0);
    }

    #[test]
    fn block_cache_is_shared_between_clones_and_evicts_tables() {
        let a = BlockCache::new(1000);
        let b = a.clone();
        a.insert(1, 0, block(1));
        a.insert(1, 64, block(2));
        b.insert(2, 0, block(3));
        assert_eq!(b.stats().entries, 3);
        assert_eq!(a.evict_table(1), 2);
        assert!(b.get(1, 0).is_none() && b.get(2, 0).is_some());
        b.clear();
        assert_eq!(a.stats().entries, 0);
    }

    #[test]
    fn block_cache_respects_its_byte_budget() {
        let size = block(1).size();
        let c = BlockCache::new(size * 2);
        for i in 0..5u8 {
            c.insert(1, i as u64, block(i));
        }
        assert_eq!(c.stats().entries, 2);
        assert!(c.get(1, 4).is_some() && c.get(1, 0).is_none());
    }

    // @@CACHE_TESTS
}
