//! Low-level binary encoding helpers.
//!
//! Integers are little-endian. Variable-length integers use the LEB128 scheme
//! (7 data bits per byte, high bit set on every byte but the last).

use crate::error::{Error, Result};

pub const MAX_VARINT_LEN: usize = 10;

pub fn put_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}

pub fn put_u64(buf: &mut Vec<u8>, v: u64) {
    buf.extend_from_slice(&v.to_le_bytes());
}

pub fn put_varint(buf: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        buf.push((v as u8) | 0x80);
        v >>= 7;
    }
    buf.push(v as u8);
}

/// Append a length-prefixed byte string.
pub fn put_bytes(buf: &mut Vec<u8>, bytes: &[u8]) {
    put_varint(buf, bytes.len() as u64);
    buf.extend_from_slice(bytes);
}

/// Number of bytes `put_varint` would write for `v`.
pub fn varint_len(mut v: u64) -> usize {
    let mut n = 1;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

/// Cursor over a byte slice with checked decoders.
#[derive(Clone, Copy, Debug)]
pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Reader { data, pos: 0 }
    }

    pub fn position(&self) -> usize {
        self.pos
    }

    pub fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    pub fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    pub fn rest(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.remaining() < n {
            return Err(Error::corruption(format!(
                "unexpected end of input: wanted {n} bytes, {} remain",
                self.remaining()
            )));
        }
        let out = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(out)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn u64(&mut self) -> Result<u64> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    pub fn varint(&mut self) -> Result<u64> {
        let mut result: u64 = 0;
        let mut shift = 0;
        for i in 0..MAX_VARINT_LEN {
            let byte = self.u8()?;
            if i == 9 && byte > 1 {
                return Err(Error::corruption("varint overflows u64"));
            }
            result |= ((byte & 0x7F) as u64) << shift;
            if byte & 0x80 == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err(Error::corruption("varint longer than 10 bytes"))
    }

    /// Read a length-prefixed byte string.
    pub fn bytes(&mut self) -> Result<&'a [u8]> {
        let len = self.varint()?;
        let len = usize::try_from(len).map_err(|_| Error::corruption("length too large"))?;
        self.take(len)
    }

    pub fn fixed(&mut self, n: usize) -> Result<&'a [u8]> {
        self.take(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_width_round_trip() {
        let mut buf = Vec::new();
        put_u32(&mut buf, 0xDEAD_BEEF);
        put_u64(&mut buf, u64::MAX - 1);
        let mut r = Reader::new(&buf);
        assert_eq!(r.u32().unwrap(), 0xDEAD_BEEF);
        assert_eq!(r.u64().unwrap(), u64::MAX - 1);
        assert!(r.is_empty());
    }

    #[test]
    fn varint_round_trip_and_lengths() {
        let values = [
            0u64,
            1,
            127,
            128,
            300,
            16_383,
            16_384,
            u32::MAX as u64,
            u64::MAX,
        ];
        for &v in &values {
            let mut buf = Vec::new();
            put_varint(&mut buf, v);
            assert_eq!(buf.len(), varint_len(v), "len for {v}");
            let mut r = Reader::new(&buf);
            assert_eq!(r.varint().unwrap(), v);
            assert!(r.is_empty());
        }
    }

    #[test]
    fn varint_known_encodings() {
        let mut buf = Vec::new();
        put_varint(&mut buf, 300);
        assert_eq!(buf, vec![0xAC, 0x02]);
    }

    #[test]
    fn bytes_round_trip() {
        let mut buf = Vec::new();
        put_bytes(&mut buf, b"hello");
        put_bytes(&mut buf, b"");
        put_bytes(&mut buf, &[0u8; 200]);
        let mut r = Reader::new(&buf);
        assert_eq!(r.bytes().unwrap(), b"hello");
        assert_eq!(r.bytes().unwrap(), b"");
        assert_eq!(r.bytes().unwrap().len(), 200);
        assert!(r.is_empty());
    }

    #[test]
    fn truncated_input_is_corruption() {
        let mut buf = Vec::new();
        put_bytes(&mut buf, b"hello");
        let mut r = Reader::new(&buf[..3]);
        assert!(r.bytes().unwrap_err().is_corruption());
        let mut r = Reader::new(&[0x80, 0x80]);
        assert!(r.varint().unwrap_err().is_corruption());
        let mut r = Reader::new(&[1, 2, 3]);
        assert!(r.u32().unwrap_err().is_corruption());
    }

    #[test]
    fn reader_tracks_position_and_rest() {
        let mut buf = Vec::new();
        put_u32(&mut buf, 1);
        put_bytes(&mut buf, b"xyz");
        let mut r = Reader::new(&buf);
        assert_eq!(r.position(), 0);
        assert_eq!(r.remaining(), buf.len());
        r.u32().unwrap();
        assert_eq!(r.position(), 4);
        assert_eq!(r.rest(), &buf[4..]);
        assert_eq!(r.fixed(1).unwrap(), &[3]);
        assert_eq!(r.rest(), b"xyz");
    }

    #[test]
    fn overlong_varint_is_corruption() {
        let eleven = [0xFFu8; 11];
        let mut r = Reader::new(&eleven);
        assert!(r.varint().unwrap_err().is_corruption());
        let overflow = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x02];
        let mut r = Reader::new(&overflow);
        assert!(r.varint().unwrap_err().is_corruption());
    }
}
