//! Packet framing over a TCP stream, with optional zlib compression and AES/CFB8 encryption.

use std::io::{Read, Write};

use aes::cipher::{BlockEncrypt, KeyInit};
use aes::{Aes128, Block};
use anyhow::{Context, Result, bail, ensure};
use bytes::BytesMut;
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

use crate::protocol::{Packet, Reader, peek_varint, write_varint};

/// Largest frame the protocol allows (3-byte VarInt length).
const MAX_FRAME: usize = 2_097_151;
/// Largest uncompressed packet the vanilla client/server accept.
const MAX_UNCOMPRESSED: usize = 8_388_608;

/// AES-128 in CFB8 mode, as used by Minecraft (key == IV).
pub struct Cfb8 {
    cipher: Aes128,
    iv: [u8; 16],
}

impl Cfb8 {
    pub fn new(key: &[u8; 16]) -> Self {
        Self {
            cipher: Aes128::new(key.into()),
            iv: *key,
        }
    }

    fn keystream_byte(&self) -> u8 {
        let mut block = Block::clone_from_slice(&self.iv);
        self.cipher.encrypt_block(&mut block);
        block[0]
    }

    fn shift(&mut self, cipher_byte: u8) {
        self.iv.copy_within(1.., 0);
        self.iv[15] = cipher_byte;
    }

    pub fn encrypt(&mut self, data: &mut [u8]) {
        for b in data {
            let c = *b ^ self.keystream_byte();
            self.shift(c);
            *b = c;
        }
    }

    pub fn decrypt(&mut self, data: &mut [u8]) {
        for b in data {
            let c = *b;
            *b = c ^ self.keystream_byte();
            self.shift(c);
        }
    }
}

pub struct PacketReader {
    inner: OwnedReadHalf,
    buf: BytesMut,
    cipher: Option<Cfb8>,
    compression: bool,
}

impl PacketReader {
    /// Reads the next packet. `Ok(None)` means the peer closed the connection.
    pub async fn read(&mut self) -> Result<Option<Packet>> {
        loop {
            if let Some((len, n)) = peek_varint(&self.buf)? {
                ensure!(
                    len >= 0 && (len as usize) <= MAX_FRAME,
                    "bad frame length {len}"
                );
                let total = n + len as usize;
                if self.buf.len() >= total {
                    let frame = self.buf.split_to(total);
                    return self.decode(&frame[n..]).map(Some);
                }
            }
            let start = self.buf.len();
            self.buf.reserve(16 * 1024);
            if self.inner.read_buf(&mut self.buf).await? == 0 {
                return Ok(None);
            }
            if let Some(c) = &mut self.cipher {
                c.decrypt(&mut self.buf[start..]);
            }
        }
    }

    fn decode(&self, frame: &[u8]) -> Result<Packet> {
        let decompressed;
        let body = if self.compression {
            let mut r = Reader::new(frame);
            let data_len = r.varint()?;
            if data_len == 0 {
                r.remaining()
            } else {
                ensure!(
                    data_len > 0 && (data_len as usize) <= MAX_UNCOMPRESSED,
                    "bad uncompressed length {data_len}"
                );
                let mut out = Vec::with_capacity(data_len as usize);
                ZlibDecoder::new(r.remaining())
                    .take(MAX_UNCOMPRESSED as u64 + 1)
                    .read_to_end(&mut out)
                    .context("zlib")?;
                ensure!(
                    out.len() == data_len as usize,
                    "uncompressed length mismatch"
                );
                decompressed = out;
                &decompressed[..]
            }
        } else {
            frame
        };
        let mut r = Reader::new(body);
        let id = r.varint()?;
        Ok(Packet::new(id, r.remaining().to_vec()))
    }
}

pub struct PacketWriter {
    inner: OwnedWriteHalf,
    cipher: Option<Cfb8>,
    threshold: Option<usize>,
}

impl PacketWriter {
    pub async fn write(&mut self, packet: &Packet) -> Result<()> {
        let mut frame = self.encode(packet)?;
        if let Some(c) = &mut self.cipher {
            c.encrypt(&mut frame);
        }
        self.inner.write_all(&frame).await?;
        Ok(())
    }

    fn encode(&self, packet: &Packet) -> Result<Vec<u8>> {
        let mut body = Vec::with_capacity(packet.data.len() + 5);
        write_varint(&mut body, packet.id);
        body.extend_from_slice(&packet.data);

        let inner = match self.threshold {
            Some(threshold) if body.len() >= threshold => {
                let mut out = Vec::with_capacity(body.len() / 2 + 8);
                write_varint(&mut out, body.len() as i32);
                // Level 3: much cheaper than the default (6) for a few percent more bytes;
                // this runs for every compressed packet of every player.
                let mut enc = ZlibEncoder::new(out, Compression::new(3));
                enc.write_all(&body)?;
                enc.finish()?
            }
            Some(_) => {
                let mut out = Vec::with_capacity(body.len() + 1);
                out.push(0);
                out.extend_from_slice(&body);
                out
            }
            None => body,
        };
        if inner.len() > MAX_FRAME {
            bail!(
                "packet 0x{:02X} too large ({} bytes)",
                packet.id,
                inner.len()
            );
        }
        let mut frame = Vec::with_capacity(inner.len() + 3);
        write_varint(&mut frame, inner.len() as i32);
        frame.extend_from_slice(&inner);
        Ok(frame)
    }
}

/// A framed connection, used directly during handshake/login, then split for relaying.
pub struct Conn {
    pub reader: PacketReader,
    pub writer: PacketWriter,
}

impl Conn {
    pub fn new(stream: TcpStream) -> Self {
        let _ = stream.set_nodelay(true);
        let (r, w) = stream.into_split();
        Self {
            reader: PacketReader {
                inner: r,
                buf: BytesMut::new(),
                cipher: None,
                compression: false,
            },
            writer: PacketWriter {
                inner: w,
                cipher: None,
                threshold: None,
            },
        }
    }

    pub async fn read(&mut self) -> Result<Packet> {
        self.reader.read().await?.context("connection closed")
    }

    pub async fn send(&mut self, packet: &Packet) -> Result<()> {
        self.writer.write(packet).await
    }

    /// A negative threshold disables compression.
    pub fn set_compression(&mut self, threshold: i32) {
        self.reader.compression = threshold >= 0;
        self.writer.threshold = (threshold >= 0).then_some(threshold as usize);
    }

    pub fn enable_encryption(&mut self, key: &[u8; 16]) {
        let mut dec = Cfb8::new(key);
        // Bytes already buffered past the last packet arrived encrypted.
        dec.decrypt(&mut self.reader.buf[..]);
        self.reader.cipher = Some(dec);
        self.writer.cipher = Some(Cfb8::new(key));
    }
}
