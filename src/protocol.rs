//! Minecraft wire primitives: VarInts, strings, UUIDs and packet buffers.

use anyhow::{Result, bail, ensure};
use uuid::Uuid;

/// A decoded (decompressed, decrypted) packet: its id and the payload after the id.
#[derive(Debug, Clone)]
pub struct Packet {
    pub id: i32,
    pub data: Vec<u8>,
}

impl Packet {
    pub fn new(id: i32, data: Vec<u8>) -> Self {
        Self { id, data }
    }

    pub fn reader(&self) -> Reader<'_> {
        Reader::new(&self.data)
    }
}

/// Returns the wire length in bytes of `value` encoded as a VarInt (1..=5).
#[inline]
pub fn varint_len(value: i32) -> usize {
    let v = value as u32;
    if v < 0x80 {
        1
    } else if v < 0x4000 {
        2
    } else if v < 0x0020_0000 {
        3
    } else if v < 0x1000_0000 {
        4
    } else {
        5
    }
}

/// Encodes `value` as a VarInt into a 5-byte stack array, returning `(bytes, len)`.
#[inline]
pub fn encode_varint(value: i32) -> ([u8; 5], usize) {
    let mut out = [0u8; 5];
    let mut v = value as u32;
    let mut i = 0;
    loop {
        if v < 0x80 {
            out[i] = v as u8;
            return (out, i + 1);
        }
        out[i] = (v as u8 & 0x7F) | 0x80;
        v >>= 7;
        i += 1;
    }
}

#[inline]
pub fn write_varint(buf: &mut Vec<u8>, value: i32) {
    let v = value as u32;
    if v < 0x80 {
        buf.push(v as u8);
        return;
    }
    let (bytes, len) = encode_varint(value);
    buf.extend_from_slice(&bytes[..len]);
}

/// Tries to decode a VarInt at the start of `buf`.
/// Returns `Ok(None)` when more bytes are needed, otherwise the value and its length.
#[inline]
pub fn peek_varint(buf: &[u8]) -> Result<Option<(i32, usize)>> {
    let Some(&b0) = buf.first() else {
        return Ok(None);
    };
    if b0 & 0x80 == 0 {
        return Ok(Some((b0 as i32, 1)));
    }
    let Some(&b1) = buf.get(1) else {
        return Ok(None);
    };
    let v = ((b0 & 0x7F) as u32) | (((b1 & 0x7F) as u32) << 7);
    if b1 & 0x80 == 0 {
        return Ok(Some((v as i32, 2)));
    }
    peek_varint_slow(buf, v)
}

#[cold]
fn peek_varint_slow(buf: &[u8], mut value: u32) -> Result<Option<(i32, usize)>> {
    for i in 2..5 {
        let Some(&b) = buf.get(i) else {
            return Ok(None);
        };
        value |= ((b & 0x7F) as u32) << (7 * i);
        if b & 0x80 == 0 {
            return Ok(Some((value as i32, i + 1)));
        }
    }
    bail!("VarInt too long")
}

/// Cursor over a packet payload.
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub fn remaining(&self) -> &'a [u8] {
        &self.buf[self.pos..]
    }

    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        ensure!(self.buf.len() - self.pos >= n, "unexpected end of packet");
        let out = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(out)
    }

    pub fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.bytes(2)?.try_into()?))
    }

    pub fn bool(&mut self) -> Result<bool> {
        Ok(self.bytes(1)?[0] != 0)
    }

    pub fn uuid(&mut self) -> Result<Uuid> {
        Ok(Uuid::from_slice(self.bytes(16)?)?)
    }

    pub fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_be_bytes(self.bytes(4)?.try_into()?))
    }

    pub fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_be_bytes(self.bytes(8)?.try_into()?))
    }

    pub fn varint(&mut self) -> Result<i32> {
        match peek_varint(self.remaining())? {
            Some((v, n)) => {
                self.pos += n;
                Ok(v)
            }
            None => bail!("unexpected end of packet in VarInt"),
        }
    }

    pub fn string(&mut self, max_chars: usize) -> Result<String> {
        let len = self.varint()?;
        ensure!(
            len >= 0 && (len as usize) <= max_chars * 4,
            "string too long"
        );
        let s = std::str::from_utf8(self.bytes(len as usize)?)?.to_owned();
        ensure!(s.chars().count() <= max_chars, "string too long");
        Ok(s)
    }

    pub fn byte_array(&mut self, max: usize) -> Result<&'a [u8]> {
        let len = self.varint()?;
        ensure!(len >= 0 && (len as usize) <= max, "byte array too long");
        self.bytes(len as usize)
    }
}

/// Builder for a packet payload.
#[derive(Default)]
pub struct Writer(pub Vec<u8>);

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn varint(&mut self, v: i32) -> &mut Self {
        write_varint(&mut self.0, v);
        self
    }

    pub fn string(&mut self, s: &str) -> &mut Self {
        self.varint(s.len() as i32);
        self.0.extend_from_slice(s.as_bytes());
        self
    }

    pub fn byte_array(&mut self, b: &[u8]) -> &mut Self {
        self.varint(b.len() as i32);
        self.0.extend_from_slice(b);
        self
    }

    pub fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.0.extend_from_slice(b);
        self
    }

    pub fn bool(&mut self, b: bool) -> &mut Self {
        self.0.push(b as u8);
        self
    }

    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn uuid(&mut self, u: &Uuid) -> &mut Self {
        self.0.extend_from_slice(u.as_bytes());
        self
    }

    pub fn packet(self, id: i32) -> Packet {
        Packet::new(id, self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_roundtrip_lengths_and_malformed() {
        let cases = [
            (0i32, 1usize),
            (1, 1),
            (127, 1),
            (128, 2),
            (255, 2),
            (16_383, 2),
            (16_384, 3),
            (2_097_151, 3),
            (2_097_152, 4),
            (268_435_455, 4),
            (268_435_456, 5),
            (i32::MAX, 5),
            (-1, 5),
            (i32::MIN, 5),
        ];
        for (val, expected_len) in cases {
            assert_eq!(varint_len(val), expected_len, "varint_len({val})");
            let (arr, len) = encode_varint(val);
            assert_eq!(len, expected_len, "encode_varint len({val})");
            let mut vec = Vec::new();
            write_varint(&mut vec, val);
            assert_eq!(vec, &arr[..len], "write_varint({val})");
            assert_eq!(
                peek_varint(&vec).unwrap(),
                Some((val, expected_len)),
                "peek_varint({val})"
            );
            // Every proper prefix must return Ok(None) (incomplete).
            for prefix_len in 0..expected_len {
                assert_eq!(
                    peek_varint(&vec[..prefix_len]).unwrap(),
                    None,
                    "truncated prefix {prefix_len} for {val}"
                );
            }
        }
        // Overlong 6-byte VarInt must return Err, never panic.
        assert!(peek_varint(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x01]).is_err());
    }
}
