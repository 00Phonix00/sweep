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

pub fn write_varint(buf: &mut Vec<u8>, value: i32) {
    let mut v = value as u32;
    loop {
        if v & !0x7F == 0 {
            buf.push(v as u8);
            return;
        }
        buf.push((v as u8 & 0x7F) | 0x80);
        v >>= 7;
    }
}

/// Tries to decode a VarInt at the start of `buf`.
/// Returns `Ok(None)` when more bytes are needed, otherwise the value and its length.
pub fn peek_varint(buf: &[u8]) -> Result<Option<(i32, usize)>> {
    let mut value: u32 = 0;
    for i in 0..5 {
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
