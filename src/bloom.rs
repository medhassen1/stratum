//! Bloom filter used to skip SSTables that cannot contain a key.
//!
//! Uses the double-hashing scheme from Kirsch and Mitzenmacher: two 64-bit
//! hashes `h1` and `h2` are combined as `h1 + i * h2` to derive `k` probe
//! positions. The filter serialises to `varint(k) varint(bits) bytes...`.

use crate::encoding::{put_varint, Reader};
use crate::error::{Error, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BloomFilter {
    bits: Vec<u8>,
    num_bits: u64,
    hashes: u32,
}

/// FNV-1a over the key; cheap and good enough when paired with a second hash.
fn fnv1a(key: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in key {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// A murmur-style finaliser applied to the FNV hash with a different seed so
/// the two hashes are not simply correlated.
fn mix(mut h: u64) -> u64 {
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^= h >> 33;
    h
}

impl BloomFilter {
    /// Build a filter sized for `expected_items` with roughly `bits_per_key`
    /// bits each. Ten bits per key gives about a 1% false-positive rate.
    pub fn with_capacity(expected_items: usize, bits_per_key: usize) -> Self {
        let expected = expected_items.max(1);
        let bits_per_key = bits_per_key.clamp(1, 64);
        let num_bits = (expected * bits_per_key).max(64) as u64;
        // Optimal k = ln2 * bits_per_key, rounded; keep it in a sane range.
        let hashes = ((bits_per_key as f64 * 0.69) as u32).clamp(1, 30);
        BloomFilter {
            bits: vec![0u8; num_bits.div_ceil(8) as usize],
            num_bits,
            hashes,
        }
    }

    fn positions(&self, key: &[u8]) -> impl Iterator<Item = u64> + '_ {
        let h1 = fnv1a(key);
        let h2 = mix(h1 ^ 0x9e37_79b9_7f4a_7c15) | 1; // odd so it cycles through all positions
        (0..self.hashes as u64).map(move |i| h1.wrapping_add(i.wrapping_mul(h2)) % self.num_bits)
    }

    pub fn insert(&mut self, key: &[u8]) {
        let num_bits = self.num_bits;
        let positions: Vec<u64> = self.positions(key).collect();
        for p in positions {
            debug_assert!(p < num_bits);
            self.bits[(p / 8) as usize] |= 1 << (p % 8);
        }
    }

    /// False means "definitely absent"; true means "possibly present".
    pub fn may_contain(&self, key: &[u8]) -> bool {
        self.positions(key)
            .all(|p| self.bits[(p / 8) as usize] & (1 << (p % 8)) != 0)
    }

    pub fn num_hashes(&self) -> u32 {
        self.hashes
    }

    pub fn num_bits(&self) -> u64 {
        self.num_bits
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        put_varint(out, self.hashes as u64);
        put_varint(out, self.num_bits);
        out.extend_from_slice(&self.bits);
    }

    /// Like [`encode`](Self::encode) but followed by a masked CRC-32C of the
    /// encoded bytes, so damage to the filter is detected rather than turning
    /// into false negatives.
    pub fn encode_checked(&self, out: &mut Vec<u8>) {
        let start = out.len();
        self.encode(out);
        let crc = crate::checksum::masked_crc32c(&out[start..]);
        crate::encoding::put_u32(out, crc);
    }

    /// Inverse of [`encode_checked`](Self::encode_checked).
    pub fn decode_checked(data: &[u8]) -> Result<Self> {
        if data.len() < 4 {
            return Err(Error::corruption("bloom block shorter than its checksum"));
        }
        let (body, trailer) = data.split_at(data.len() - 4);
        let stored = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
        if crate::checksum::unmask(stored) != crate::checksum::crc32c(body) {
            return Err(Error::corruption("bloom block checksum mismatch"));
        }
        Self::decode(body)
    }

    pub fn decode(data: &[u8]) -> Result<Self> {
        let mut r = Reader::new(data);
        let hashes = r.varint()? as u32;
        let num_bits = r.varint()?;
        if hashes == 0 || hashes > 64 || num_bits == 0 {
            return Err(Error::corruption("bloom filter header out of range"));
        }
        let expected_len = num_bits.div_ceil(8) as usize;
        let bits = r.fixed(expected_len)?.to_vec();
        if !r.is_empty() {
            return Err(Error::corruption("trailing bytes after bloom filter"));
        }
        Ok(BloomFilter {
            bits,
            num_bits,
            hashes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserted_keys_are_found() {
        let mut f = BloomFilter::with_capacity(1000, 10);
        for i in 0..1000u32 {
            f.insert(&i.to_be_bytes());
        }
        for i in 0..1000u32 {
            assert!(f.may_contain(&i.to_be_bytes()), "missing {i}");
        }
    }

    #[test]
    fn false_positive_rate_is_low() {
        let mut f = BloomFilter::with_capacity(10_000, 10);
        for i in 0..10_000u32 {
            f.insert(format!("key-{i}").as_bytes());
        }
        let mut hits = 0;
        let trials = 20_000;
        for i in 0..trials {
            if f.may_contain(format!("other-{i}").as_bytes()) {
                hits += 1;
            }
        }
        let rate = hits as f64 / trials as f64;
        assert!(rate < 0.03, "false positive rate too high: {rate}");
    }

    #[test]
    fn empty_filter_rejects_everything() {
        let f = BloomFilter::with_capacity(100, 10);
        assert!(!f.may_contain(b"anything"));
        assert!(!f.may_contain(b""));
    }

    #[test]
    fn encode_decode_round_trip() {
        let mut f = BloomFilter::with_capacity(50, 8);
        for k in ["a", "b", "stratum"] {
            f.insert(k.as_bytes());
        }
        let mut buf = Vec::new();
        f.encode(&mut buf);
        let g = BloomFilter::decode(&buf).unwrap();
        assert_eq!(f, g);
        assert!(g.may_contain(b"stratum"));
    }

    #[test]
    fn checked_encoding_detects_every_single_bit_flip() {
        let mut f = BloomFilter::with_capacity(20, 10);
        for k in ["a", "b", "c"] {
            f.insert(k.as_bytes());
        }
        let mut buf = Vec::new();
        f.encode_checked(&mut buf);
        assert_eq!(BloomFilter::decode_checked(&buf).unwrap(), f);
        for byte in 0..buf.len() {
            for bit in 0..8 {
                let mut bad = buf.clone();
                bad[byte] ^= 1 << bit;
                assert!(BloomFilter::decode_checked(&bad).is_err(), "{byte}/{bit}");
            }
        }
        assert!(BloomFilter::decode_checked(&buf[..2]).is_err());
    }

    #[test]
    fn decode_rejects_garbage() {
        assert!(BloomFilter::decode(&[]).is_err());
        assert!(BloomFilter::decode(&[0, 0]).is_err());
        let mut f = BloomFilter::with_capacity(10, 10);
        f.insert(b"x");
        let mut buf = Vec::new();
        f.encode(&mut buf);
        buf.push(0xAA);
        assert!(BloomFilter::decode(&buf).unwrap_err().is_corruption());
        assert!(BloomFilter::decode(&buf[..buf.len() - 5])
            .unwrap_err()
            .is_corruption());
    }

    #[test]
    fn encoded_size_is_close_to_bits_per_key() {
        let f = BloomFilter::with_capacity(8000, 10);
        let mut buf = Vec::new();
        f.encode(&mut buf);
        // 8000 keys * 10 bits = 10000 bytes plus a few header bytes.
        assert!(buf.len() >= 10_000 && buf.len() < 10_010, "{}", buf.len());
    }

    #[test]
    fn parameters_scale_with_bits_per_key() {
        let a = BloomFilter::with_capacity(100, 4);
        let b = BloomFilter::with_capacity(100, 16);
        assert!(b.num_bits() > a.num_bits());
        assert!(b.num_hashes() > a.num_hashes());
        assert!(BloomFilter::with_capacity(0, 10).num_bits() >= 64);
    }
}
