//! Packet framing over a TCP stream, with optional zlib compression and AES/CFB8 encryption.

use std::io::Read;

use aes::cipher::{BlockEncrypt, KeyInit};
use aes::{Aes128, Block};
use anyhow::{Context, Result, bail, ensure};
use bytes::BytesMut;
use flate2::{
    Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status, read::ZlibDecoder,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

use crate::protocol::{Packet, encode_varint, peek_varint};

/// Largest frame the protocol allows (3-byte VarInt length).
pub const MAX_FRAME: usize = 2_097_151;
/// Largest uncompressed packet the vanilla client/server accept (8 MiB, vanilla 1.20.2+).
pub const MAX_UNCOMPRESSED: usize = 8_388_608;
/// Maximum frame length accepted before a client finishes login (Handshake, Status, Login).
pub const PRE_LOGIN_MAX_FRAME: usize = 64 * 1024;
/// Initial/standard post-login read buffer reservation.
const READ_RESERVE: usize = 16 * 1024;
/// Auto-flush threshold for coalesced outgoing frames in [`PacketWriter`].
const WRITE_FLUSH_THRESHOLD: usize = 16 * 1024;
/// Maximum scratch/buffer capacity retained per connection after handling a large frame.
const MAX_RETAINED_BUF: usize = 64 * 1024;
/// Number of payload bytes (after packet ID) cached inline when peeking a zlib frame's ID.
const INLINE_ZLIB_PREFIX_LEN: usize = 16;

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

    pub fn encrypt(&mut self, data: &mut [u8]) {
        if data.is_empty() {
            return;
        }
        // Keep the 16-byte CFB8 shift register in a u128 to avoid per-byte slice copies.
        let mut iv = u128::from_be_bytes(self.iv);
        for b in data.iter_mut() {
            let mut block = Block::from(iv.to_be_bytes());
            self.cipher.encrypt_block(&mut block);
            let c = *b ^ block[0];
            *b = c;
            iv = (iv << 8) | (c as u128);
        }
        self.iv = iv.to_be_bytes();
    }

    pub fn decrypt(&mut self, data: &mut [u8]) {
        if data.is_empty() {
            return;
        }
        // CFB8 decryption depends only on ciphertext bytes, so we prepare up to BATCH
        // consecutive AES input blocks and pipeline them via `encrypt_blocks` (AES-NI / ARMv8).
        const BATCH: usize = 16;
        let mut window = [0u8; 16 + BATCH];
        window[..16].copy_from_slice(&self.iv);
        let mut blocks = [Block::default(); BATCH];

        for chunk in data.chunks_mut(BATCH) {
            let n = chunk.len();
            window[16..16 + n].copy_from_slice(chunk);
            for i in 0..n {
                blocks[i].copy_from_slice(&window[i..i + 16]);
            }
            self.cipher.encrypt_blocks(&mut blocks[..n]);
            for i in 0..n {
                chunk[i] ^= blocks[i][0];
            }
            window.copy_within(n..n + 16, 0);
        }
        self.iv.copy_from_slice(&window[..16]);
    }
}

/// A framed (and already decrypted) packet read from a connection, before full
/// decompression or payload allocation. Can be forwarded directly via
/// [`PacketWriter::write_raw`] when Sweep does not need to inspect or rewrite it,
/// or decoded into a [`Packet`] via [`RawPacket::decode`].
pub struct RawPacket {
    /// Complete plaintext wire frame: `[VarInt: frame_len][frame_body]`.
    frame: BytesMut,
    /// Length in bytes of the leading `frame_len` VarInt.
    header_len: usize,
    /// Length in bytes of the `data_len` VarInt (0 if `!compressed_format`).
    data_len_varint_len: usize,
    /// Length in bytes of the `packet_id` VarInt.
    id_varint_len: usize,
    /// Decoded packet ID.
    pub id: i32,
    /// Whether the source connection had compression enabled (`Set Compression >= 0`).
    compressed_format: bool,
    /// Whether `frame_body` contains a zlib-compressed stream (`data_len > 0`).
    is_zlib: bool,
    /// Uncompressed length of `[VarInt: packet_id][payload]`.
    uncompressed_len: usize,
    /// Length of `payload` (bytes after `packet_id`), for metrics.
    pub payload_len: usize,
    /// For `is_zlib` frames, leading payload bytes (after `packet_id`) already inflated
    /// during header peek, avoiding a second zlib init in [`RawPacket::peek_payload`].
    zlib_prefix: [u8; INLINE_ZLIB_PREFIX_LEN],
    /// Valid byte count in `zlib_prefix`.
    zlib_prefix_len: u8,
}

impl RawPacket {
    /// Returns the payload slice (bytes after `packet_id`) without allocating when this
    /// frame is not zlib-compressed.
    #[inline]
    pub fn uncompressed_payload(&self) -> Option<&[u8]> {
        if self.is_zlib {
            None
        } else {
            let start = self.header_len + self.data_len_varint_len + self.id_varint_len;
            Some(&self.frame[start..])
        }
    }

    /// Fully decodes (and decompresses, if zlib-compressed) this frame into a [`Packet`].
    pub fn decode(&self) -> Result<Packet> {
        if !self.is_zlib {
            let start = self.header_len + self.data_len_varint_len + self.id_varint_len;
            return Ok(Packet::new(self.id, self.frame[start..].to_vec()));
        }
        let mut dec = Decompress::new(true);
        self.decode_with(&mut dec)
    }

    /// Fully decodes this frame into a [`Packet`], reusing `decompress` when zlib-compressed.
    pub fn decode_with(&self, decompress: &mut Decompress) -> Result<Packet> {
        if !self.is_zlib {
            let start = self.header_len + self.data_len_varint_len + self.id_varint_len;
            return Ok(Packet::new(self.id, self.frame[start..].to_vec()));
        }
        let body_slice = &self.frame[self.header_len + self.data_len_varint_len..];
        let mut out = Vec::with_capacity(
            self.uncompressed_len
                .saturating_add(1)
                .min(MAX_RETAINED_BUF),
        );
        decompress_zlib_exact(decompress, body_slice, self.uncompressed_len, &mut out)?;
        // `parse_raw` already validated `id` and `id_varint_len <= uncompressed_len`.
        Ok(Packet::new(self.id, out[self.id_varint_len..].to_vec()))
    }

    /// Fully decodes this frame into a [`Packet`], reusing both `decompress` and `scratch`.
    pub fn decode_with_scratch(
        &self,
        decompress: &mut Decompress,
        scratch: &mut Vec<u8>,
    ) -> Result<Packet> {
        if !self.is_zlib {
            let start = self.header_len + self.data_len_varint_len + self.id_varint_len;
            return Ok(Packet::new(self.id, self.frame[start..].to_vec()));
        }
        let body_slice = &self.frame[self.header_len + self.data_len_varint_len..];
        let res = decompress_zlib_exact(decompress, body_slice, self.uncompressed_len, scratch);
        if let Err(e) = res {
            scratch.clear();
            if scratch.capacity() > MAX_RETAINED_BUF {
                scratch.shrink_to(MAX_RETAINED_BUF);
            }
            return Err(e);
        }
        let payload = scratch[self.id_varint_len..].to_vec();
        scratch.clear();
        if scratch.capacity() > MAX_RETAINED_BUF {
            scratch.shrink_to(MAX_RETAINED_BUF);
        }
        Ok(Packet::new(self.id, payload))
    }

    /// Reads the first `N` bytes of the packet payload (immediately after the packet ID)
    /// without decompressing the remainder of a zlib-compressed frame.
    #[inline]
    pub fn peek_payload<const N: usize>(&self) -> Result<[u8; N]> {
        if !self.is_zlib {
            let start = self.header_len + self.data_len_varint_len + self.id_varint_len;
            ensure!(self.frame.len() >= start + N, "unexpected end of packet");
            return Ok(self.frame[start..start + N].try_into().unwrap());
        }
        if N <= self.zlib_prefix_len as usize {
            return Ok(self.zlib_prefix[..N].try_into().unwrap());
        }
        ensure!(self.payload_len >= N, "unexpected end of packet");
        let zlib_data = &self.frame[self.header_len + self.data_len_varint_len..];
        let mut dec = ZlibDecoder::new(zlib_data);
        let mut skip = [0u8; 5];
        dec.read_exact(&mut skip[..self.id_varint_len])
            .context("zlib header skip")?;
        let mut out = [0u8; N];
        dec.read_exact(&mut out).context("zlib payload prefix")?;
        Ok(out)
    }

    #[cfg(test)]
    pub(crate) fn is_zlib(&self) -> bool {
        self.is_zlib
    }

    #[cfg(test)]
    pub(crate) fn raw_frame(&self) -> &[u8] {
        &self.frame
    }
}

fn decompress_zlib_exact(
    decompress: &mut Decompress,
    zlib_data: &[u8],
    expected_len: usize,
    out: &mut Vec<u8>,
) -> Result<()> {
    ensure!(
        expected_len <= MAX_UNCOMPRESSED,
        "bad uncompressed length {expected_len}"
    );
    decompress.reset(true);
    out.clear();
    let initial_cap = expected_len.saturating_add(1).min(MAX_RETAINED_BUF);
    if out.capacity() < initial_cap {
        out.reserve(initial_cap - out.len());
    }
    let mut in_pos = 0usize;
    loop {
        if out.len() == out.capacity() {
            let remaining = expected_len.saturating_add(1).saturating_sub(out.len());
            if remaining == 0 {
                bail!("uncompressed length mismatch");
            }
            out.reserve(remaining.min(MAX_RETAINED_BUF));
        }
        let before_in = decompress.total_in() as usize;
        let before_out = out.len();
        let status = decompress
            .decompress_vec(&zlib_data[in_pos..], out, FlushDecompress::None)
            .context("zlib")?;
        let consumed = decompress.total_in() as usize - before_in;
        let produced = out.len() - before_out;
        in_pos += consumed;
        if out.len() > expected_len {
            bail!("uncompressed length mismatch");
        }
        if status == Status::StreamEnd {
            ensure!(out.len() == expected_len, "uncompressed length mismatch");
            return Ok(());
        }
        if consumed == 0 && produced == 0 {
            bail!("zlib stream truncated");
        }
    }
}

fn compress_two_slices(comp: &mut Compress, a: &[u8], b: &[u8], out: &mut Vec<u8>) -> Result<()> {
    comp.reset();
    out.clear();
    let total_in = a.len() + b.len();
    let initial = (total_in / 2 + 64).max(128);
    if out.capacity() < initial {
        out.reserve(initial);
    }

    let mut pos = 0usize;
    while pos < a.len() {
        if out.capacity() - out.len() < 64 {
            out.reserve(out.len().max(256));
        }
        let before_in = comp.total_in() as usize;
        comp.compress_vec(&a[pos..], out, FlushCompress::None)
            .context("zlib compress")?;
        pos += comp.total_in() as usize - before_in;
    }

    let mut pos = 0usize;
    loop {
        if out.capacity() - out.len() < 64 {
            out.reserve(out.len().max(256));
        }
        let before_in = comp.total_in() as usize;
        let status = comp
            .compress_vec(&b[pos..], out, FlushCompress::Finish)
            .context("zlib compress")?;
        pos += comp.total_in() as usize - before_in;
        if status == Status::StreamEnd {
            return Ok(());
        }
    }
}

fn peek_compressed_header(
    decompress: &mut Decompress,
    zlib_data: &[u8],
) -> Result<(i32, usize, [u8; INLINE_ZLIB_PREFIX_LEN], u8)> {
    decompress.reset(true);
    let mut out = [0u8; 5 + INLINE_ZLIB_PREFIX_LEN];
    let mut out_len = 0usize;
    let mut in_pos = 0usize;
    loop {
        let before_in = decompress.total_in() as usize;
        let before_out = decompress.total_out() as usize;
        let status = decompress
            .decompress(
                &zlib_data[in_pos..],
                &mut out[out_len..],
                FlushDecompress::None,
            )
            .context("zlib")?;
        let consumed = decompress.total_in() as usize - before_in;
        let produced = decompress.total_out() as usize - before_out;
        in_pos += consumed;
        out_len += produced;
        if out_len == out.len() || status == Status::StreamEnd || (consumed == 0 && produced == 0) {
            break;
        }
    }
    let Some((id, id_len)) = peek_varint(&out[..out_len])? else {
        bail!("unexpected end of packet in VarInt");
    };
    let mut prefix = [0u8; INLINE_ZLIB_PREFIX_LEN];
    let avail = (out_len - id_len).min(INLINE_ZLIB_PREFIX_LEN);
    prefix[..avail].copy_from_slice(&out[id_len..id_len + avail]);
    Ok((id, id_len, prefix, avail as u8))
}

pub struct PacketReader {
    inner: OwnedReadHalf,
    buf: BytesMut,
    cipher: Option<Cfb8>,
    compression: bool,
    decompress: Option<Decompress>,
    max_frame: usize,
}

impl PacketReader {
    /// Sets the maximum frame length accepted by this reader (clamped to [`MAX_FRAME`]).
    pub fn set_max_frame(&mut self, max_frame: usize) {
        self.max_frame = max_frame.min(MAX_FRAME);
    }

    /// Returns the currently allocated read buffer capacity in bytes.
    pub fn buffer_capacity(&self) -> usize {
        self.buf.capacity()
    }

    #[cfg(test)]
    pub(crate) fn into_inner(self) -> OwnedReadHalf {
        self.inner
    }

    #[cfg(test)]
    pub(crate) fn has_decompress(&self) -> bool {
        self.decompress.is_some()
    }

    /// Reads the next packet. `Ok(None)` means the peer closed the connection.
    pub async fn read(&mut self) -> Result<Option<Packet>> {
        match self.read_raw().await? {
            Some(raw) => {
                if raw.is_zlib {
                    let dec = self.decompress.get_or_insert_with(|| Decompress::new(true));
                    raw.decode_with(dec).map(Some)
                } else {
                    raw.decode().map(Some)
                }
            }
            None => Ok(None),
        }
    }

    /// Extracts the next already-buffered frame without performing socket I/O.
    /// Returns `Ok(None)` when more bytes need to be read from the socket.
    #[inline]
    pub fn try_read_raw(&mut self) -> Result<Option<RawPacket>> {
        if let Some((len, n)) = peek_varint(&self.buf)? {
            ensure!(
                len >= 0 && (len as usize) <= self.max_frame,
                "bad frame length {len}"
            );
            let total = n + len as usize;
            if self.buf.len() >= total {
                let frame = self.buf.split_to(total);
                return self.parse_raw(frame, n).map(Some);
            }
        }
        Ok(None)
    }

    /// Reads the next framed packet without decompressing its full body.
    /// Cancel-safe: may be polled directly inside `tokio::select!`.
    /// `Ok(None)` means the peer closed the connection.
    pub async fn read_raw(&mut self) -> Result<Option<RawPacket>> {
        loop {
            if let Some(raw) = self.try_read_raw()? {
                return Ok(Some(raw));
            }
            let needed = match peek_varint(&self.buf)? {
                Some((len, n)) => {
                    ensure!(
                        len >= 0 && (len as usize) <= self.max_frame,
                        "bad frame length {len}"
                    );
                    (n + len as usize).saturating_sub(self.buf.len())
                }
                None => 0,
            };
            if self.buf.is_empty() && self.buf.capacity() > MAX_RETAINED_BUF {
                self.buf = BytesMut::with_capacity(READ_RESERVE);
            }
            if self.max_frame <= PRE_LOGIN_MAX_FRAME && self.buf.is_empty() {
                // Keep idle pre-login connections within a 1 KiB read buffer.
                let reserve = self.max_frame.min(1024);
                if self.buf.capacity() < reserve {
                    self.buf.reserve(reserve);
                }
            } else {
                let min_spare = needed.max(4096).min(self.max_frame.saturating_add(5));
                if self.buf.capacity() - self.buf.len() < min_spare {
                    let want = needed
                        .max(READ_RESERVE)
                        .min(self.max_frame.saturating_add(5));
                    self.buf.reserve(want);
                }
            }
            let start = self.buf.len();
            if self.inner.read_buf(&mut self.buf).await? == 0 {
                return Ok(None);
            }
            if let Some(c) = &mut self.cipher {
                c.decrypt(&mut self.buf[start..]);
            }
        }
    }

    fn parse_raw(&mut self, frame: BytesMut, header_len: usize) -> Result<RawPacket> {
        let body_slice = &frame[header_len..];
        if self.compression {
            let (data_len, dl_len) =
                peek_varint(body_slice)?.context("unexpected end of packet in VarInt")?;
            let after_dl = &body_slice[dl_len..];
            if data_len == 0 {
                let (id, id_len) =
                    peek_varint(after_dl)?.context("unexpected end of packet in VarInt")?;
                let uncompressed_len = after_dl.len();
                Ok(RawPacket {
                    frame,
                    header_len,
                    data_len_varint_len: dl_len,
                    id_varint_len: id_len,
                    id,
                    compressed_format: true,
                    is_zlib: false,
                    uncompressed_len,
                    payload_len: uncompressed_len - id_len,
                    zlib_prefix: [0u8; INLINE_ZLIB_PREFIX_LEN],
                    zlib_prefix_len: 0,
                })
            } else {
                ensure!(
                    data_len > 0 && (data_len as usize) <= MAX_UNCOMPRESSED,
                    "bad uncompressed length {data_len}"
                );
                let dec = self.decompress.get_or_insert_with(|| Decompress::new(true));
                let (id, id_len, zlib_prefix, zlib_prefix_len) =
                    peek_compressed_header(dec, after_dl)?;
                let uncompressed_len = data_len as usize;
                ensure!(uncompressed_len >= id_len, "uncompressed length mismatch");
                let payload_len = uncompressed_len - id_len;
                let clamped_prefix = (zlib_prefix_len as usize).min(payload_len) as u8;
                Ok(RawPacket {
                    frame,
                    header_len,
                    data_len_varint_len: dl_len,
                    id_varint_len: id_len,
                    id,
                    compressed_format: true,
                    is_zlib: true,
                    uncompressed_len,
                    payload_len,
                    zlib_prefix,
                    zlib_prefix_len: clamped_prefix,
                })
            }
        } else {
            let (id, id_len) =
                peek_varint(body_slice)?.context("unexpected end of packet in VarInt")?;
            let uncompressed_len = body_slice.len();
            Ok(RawPacket {
                frame,
                header_len,
                data_len_varint_len: 0,
                id_varint_len: id_len,
                id,
                compressed_format: false,
                is_zlib: false,
                uncompressed_len,
                payload_len: uncompressed_len - id_len,
                zlib_prefix: [0u8; INLINE_ZLIB_PREFIX_LEN],
                zlib_prefix_len: 0,
            })
        }
    }
}

#[derive(Debug)]
pub(crate) enum NonBlockingWriteErr {
    BufferExceeded { queued: usize, limit: usize },
    Closed(String),
}

pub struct PacketWriter {
    inner: OwnedWriteHalf,
    cipher: Option<Cfb8>,
    threshold: Option<usize>,
    write_buf: Vec<u8>,
    write_pos: usize,
    backpressured: bool,
    scratch: Vec<u8>,
    compress: Option<Compress>,
    decompress: Option<Decompress>,
}

impl PacketWriter {
    /// Returns the number of encoded bytes currently buffered awaiting socket write.
    #[inline]
    pub(crate) fn buffered_bytes(&self) -> usize {
        self.write_buf.len() - self.write_pos
    }

    /// Returns `true` if there are unsent bytes in the coalescing / backpressure buffer.
    #[inline]
    pub(crate) fn has_pending(&self) -> bool {
        self.write_pos < self.write_buf.len()
    }

    /// Returns `true` if the most recent non-blocking write hit `WouldBlock` and bytes remain queued.
    #[inline]
    pub(crate) fn is_backpressured(&self) -> bool {
        self.backpressured
    }

    /// Discards all pending buffered bytes and shrinks oversized capacity.
    pub(crate) fn clear_pending(&mut self) {
        self.write_buf.clear();
        self.write_pos = 0;
        self.backpressured = false;
        if self.write_buf.capacity() > MAX_RETAINED_BUF {
            self.write_buf.shrink_to(MAX_RETAINED_BUF);
        }
    }

    #[inline]
    fn compact_write_buf(&mut self) {
        if self.write_pos >= WRITE_FLUSH_THRESHOLD && self.write_pos * 2 >= self.write_buf.len() {
            let rem = self.write_buf.len() - self.write_pos;
            self.write_buf.copy_within(self.write_pos.., 0);
            self.write_buf.truncate(rem);
            self.write_pos = 0;
        }
    }

    /// Non-blocking flush using `try_write`. Returns `Ok(true)` when the buffer is
    /// completely drained, `Ok(false)` when `WouldBlock` was observed (bytes remain pending
    /// and [`PacketWriter::flush_ready`] should be polled), or `Err` on socket I/O failure.
    pub(crate) fn try_flush(&mut self) -> std::io::Result<bool> {
        while self.write_pos < self.write_buf.len() {
            match self.inner.try_write(&self.write_buf[self.write_pos..]) {
                Ok(0) => {
                    self.clear_pending();
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "write zero byte into writer",
                    ));
                }
                Ok(n) => {
                    self.write_pos += n;
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    self.backpressured = true;
                    self.compact_write_buf();
                    return Ok(false);
                }
                Err(e) => {
                    self.clear_pending();
                    return Err(e);
                }
            }
        }
        self.clear_pending();
        Ok(true)
    }

    /// Waits for socket writability and drains pending bytes with [`PacketWriter::try_flush`].
    /// Cancel-safe: only awaits `OwnedWriteHalf::writable()`, then drains synchronously.
    pub(crate) async fn flush_ready(&mut self) -> std::io::Result<bool> {
        self.inner.writable().await?;
        self.try_flush()
    }

    /// Encodes a packet into the bounded outgoing buffer without ever blocking the caller.
    /// Automatically calls [`PacketWriter::try_flush`] at [`WRITE_FLUSH_THRESHOLD`] or before
    /// failing with [`NonBlockingWriteErr::BufferExceeded`].
    pub(crate) fn queue_bounded(
        &mut self,
        packet: &Packet,
        max_bytes: usize,
    ) -> std::result::Result<(), NonBlockingWriteErr> {
        if max_bytes > 0 && self.buffered_bytes() >= max_bytes {
            self.try_flush()
                .map_err(|e| NonBlockingWriteErr::Closed(e.to_string()))?;
            if self.buffered_bytes() >= max_bytes {
                let queued = self
                    .buffered_bytes()
                    .saturating_add(packet.data.len().saturating_add(16));
                self.clear_pending();
                return Err(NonBlockingWriteErr::BufferExceeded {
                    queued,
                    limit: max_bytes,
                });
            }
        }
        self.encode_into_write_buf(packet)
            .map_err(|e| NonBlockingWriteErr::Closed(format!("{e:#}")))?;
        if self.buffered_bytes() >= WRITE_FLUSH_THRESHOLD
            || (max_bytes > 0 && self.buffered_bytes() > max_bytes)
        {
            self.try_flush()
                .map_err(|e| NonBlockingWriteErr::Closed(e.to_string()))?;
        }
        if max_bytes > 0 && self.buffered_bytes() > max_bytes {
            let queued = self.buffered_bytes();
            self.clear_pending();
            return Err(NonBlockingWriteErr::BufferExceeded {
                queued,
                limit: max_bytes,
            });
        }
        Ok(())
    }

    /// Queues a [`RawPacket`] into the bounded outgoing buffer without blocking, using
    /// zero-copy `try_write` for large passthrough frames when no earlier bytes are pending.
    pub(crate) fn queue_raw_bounded(
        &mut self,
        mut raw: RawPacket,
        max_bytes: usize,
    ) -> std::result::Result<(), NonBlockingWriteErr> {
        if self.can_passthrough(&raw) {
            if raw.frame.len() >= WRITE_FLUSH_THRESHOLD {
                if self.has_pending() {
                    self.try_flush()
                        .map_err(|e| NonBlockingWriteErr::Closed(e.to_string()))?;
                }
                if !self.has_pending() {
                    if let Some(c) = &mut self.cipher {
                        c.encrypt(&mut raw.frame);
                    }
                    let mut written = 0usize;
                    while written < raw.frame.len() {
                        match self.inner.try_write(&raw.frame[written..]) {
                            Ok(0) => {
                                return Err(NonBlockingWriteErr::Closed(
                                    "write zero byte into writer".into(),
                                ));
                            }
                            Ok(n) => written += n,
                            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                let rem = &raw.frame[written..];
                                if max_bytes > 0 && rem.len() > max_bytes {
                                    return Err(NonBlockingWriteErr::BufferExceeded {
                                        queued: rem.len(),
                                        limit: max_bytes,
                                    });
                                }
                                self.write_buf.extend_from_slice(rem);
                                self.backpressured = true;
                                return Ok(());
                            }
                            Err(e) => {
                                return Err(NonBlockingWriteErr::Closed(e.to_string()));
                            }
                        }
                    }
                    return Ok(());
                }
            }
            if max_bytes > 0 && self.buffered_bytes().saturating_add(raw.frame.len()) > max_bytes {
                self.try_flush()
                    .map_err(|e| NonBlockingWriteErr::Closed(e.to_string()))?;
                let queued = self.buffered_bytes().saturating_add(raw.frame.len());
                if queued > max_bytes {
                    self.clear_pending();
                    return Err(NonBlockingWriteErr::BufferExceeded {
                        queued,
                        limit: max_bytes,
                    });
                }
            }
            let start = self.write_buf.len();
            self.write_buf.extend_from_slice(&raw.frame);
            if let Some(c) = &mut self.cipher {
                c.encrypt(&mut self.write_buf[start..]);
            }
            if self.buffered_bytes() >= WRITE_FLUSH_THRESHOLD {
                self.try_flush()
                    .map_err(|e| NonBlockingWriteErr::Closed(e.to_string()))?;
            }
            return Ok(());
        }

        if max_bytes > 0 && self.buffered_bytes() >= max_bytes {
            self.try_flush()
                .map_err(|e| NonBlockingWriteErr::Closed(e.to_string()))?;
            if self.buffered_bytes() >= max_bytes {
                let queued = self
                    .buffered_bytes()
                    .saturating_add(raw.payload_len.saturating_add(16));
                self.clear_pending();
                return Err(NonBlockingWriteErr::BufferExceeded {
                    queued,
                    limit: max_bytes,
                });
            }
        }
        self.encode_raw_non_passthrough_into_write_buf(&raw)
            .map_err(|e| NonBlockingWriteErr::Closed(format!("{e:#}")))?;
        if self.buffered_bytes() >= WRITE_FLUSH_THRESHOLD
            || (max_bytes > 0 && self.buffered_bytes() > max_bytes)
        {
            self.try_flush()
                .map_err(|e| NonBlockingWriteErr::Closed(e.to_string()))?;
        }
        if max_bytes > 0 && self.buffered_bytes() > max_bytes {
            let queued = self.buffered_bytes();
            self.clear_pending();
            return Err(NonBlockingWriteErr::BufferExceeded {
                queued,
                limit: max_bytes,
            });
        }
        Ok(())
    }

    /// Encodes and immediately writes a single packet to the socket.
    pub async fn write(&mut self, packet: &Packet) -> Result<()> {
        self.encode_into_write_buf(packet)?;
        self.flush().await
    }

    /// Encodes a packet into the outgoing coalescing buffer, flushing automatically
    /// once the buffer reaches [`WRITE_FLUSH_THRESHOLD`]. Call [`PacketWriter::flush`]
    /// at the end of a burst to guarantee transmission.
    pub async fn queue(&mut self, packet: &Packet) -> Result<()> {
        self.encode_into_write_buf(packet)?;
        if self.buffered_bytes() >= WRITE_FLUSH_THRESHOLD {
            self.flush().await?;
        }
        Ok(())
    }

    /// Flushes any buffered outgoing frames until drained. Cancel-safe.
    pub async fn flush(&mut self) -> Result<()> {
        if !self.has_pending() {
            return Ok(());
        }
        if self.try_flush()? {
            return Ok(());
        }
        while self.has_pending() {
            self.flush_ready().await?;
        }
        Ok(())
    }

    /// Returns `true` if `raw`'s wire frame can be forwarded verbatim to this writer
    /// without decompressing or recompressing.
    #[inline]
    pub fn can_passthrough(&self, raw: &RawPacket) -> bool {
        match self.threshold {
            None => !raw.compressed_format,
            Some(dst_threshold) => {
                raw.compressed_format
                    && if raw.is_zlib {
                        raw.uncompressed_len >= dst_threshold
                    } else {
                        raw.uncompressed_len < dst_threshold
                    }
            }
        }
    }

    /// Queues a [`RawPacket`] into the coalescing buffer (or writes large passthrough
    /// frames directly after flushing), forwarding raw bytes when compression settings
    /// are compatible or re-encoding without per-packet allocations otherwise.
    pub async fn queue_raw(&mut self, mut raw: RawPacket) -> Result<()> {
        if self.can_passthrough(&raw) {
            if raw.frame.len() >= WRITE_FLUSH_THRESHOLD {
                self.flush().await?;
                if let Some(c) = &mut self.cipher {
                    c.encrypt(&mut raw.frame);
                }
                self.inner.write_all(&raw.frame).await?;
                return Ok(());
            }
            let start = self.write_buf.len();
            self.write_buf.extend_from_slice(&raw.frame);
            if let Some(c) = &mut self.cipher {
                c.encrypt(&mut self.write_buf[start..]);
            }
        } else {
            self.encode_raw_non_passthrough_into_write_buf(&raw)?;
        }
        if self.buffered_bytes() >= WRITE_FLUSH_THRESHOLD {
            self.flush().await?;
        }
        Ok(())
    }

    /// Writes a [`RawPacket`] immediately, forwarding raw framed bytes directly when
    /// compression settings are compatible, or re-encoding when compression/threshold differs.
    pub async fn write_raw(&mut self, mut raw: RawPacket) -> Result<()> {
        if self.can_passthrough(&raw) && !self.has_pending() {
            if let Some(c) = &mut self.cipher {
                c.encrypt(&mut raw.frame);
            }
            self.inner.write_all(&raw.frame).await?;
            return Ok(());
        }
        self.queue_raw(raw).await?;
        self.flush().await
    }

    #[cfg(test)]
    pub(crate) async fn write_raw_test_bytes(&mut self, bytes: &[u8]) {
        self.flush().await.unwrap();
        self.inner.write_all(bytes).await.unwrap();
    }

    #[cfg(test)]
    pub(crate) fn into_inner(self) -> OwnedWriteHalf {
        self.inner
    }

    fn shrink_scratch(&mut self) {
        self.scratch.clear();
        if self.scratch.capacity() > MAX_RETAINED_BUF {
            self.scratch.shrink_to(MAX_RETAINED_BUF);
        }
    }

    fn encode_raw_non_passthrough_into_write_buf(&mut self, raw: &RawPacket) -> Result<()> {
        if !raw.is_zlib {
            let body = &raw.frame[raw.header_len + raw.data_len_varint_len..];
            return self.encode_uncompressed_body(raw.id, body);
        }
        // `raw.is_zlib && !can_passthrough` means the destination expects an
        // uncompressed frame (`threshold == None` or `uncompressed_len < dst_threshold`).
        let zlib_data = &raw.frame[raw.header_len + raw.data_len_varint_len..];
        let dec = self.decompress.get_or_insert_with(|| Decompress::new(true));
        if let Err(e) =
            decompress_zlib_exact(dec, zlib_data, raw.uncompressed_len, &mut self.scratch)
        {
            self.shrink_scratch();
            return Err(e);
        }
        let body_len = self.scratch.len();
        let start = self.write_buf.len();
        match self.threshold {
            None => {
                if body_len > MAX_FRAME {
                    self.shrink_scratch();
                    bail!("packet 0x{:02X} too large ({body_len} bytes)", raw.id);
                }
                let (fl_bytes, fl_len) = encode_varint(body_len as i32);
                self.write_buf.reserve(fl_len + body_len);
                self.write_buf.extend_from_slice(&fl_bytes[..fl_len]);
                self.write_buf.extend_from_slice(&self.scratch);
            }
            Some(_) => {
                let inner_len = 1 + body_len;
                if inner_len > MAX_FRAME {
                    self.shrink_scratch();
                    bail!("packet 0x{:02X} too large ({inner_len} bytes)", raw.id);
                }
                let (fl_bytes, fl_len) = encode_varint(inner_len as i32);
                self.write_buf.reserve(fl_len + inner_len);
                self.write_buf.extend_from_slice(&fl_bytes[..fl_len]);
                self.write_buf.push(0);
                self.write_buf.extend_from_slice(&self.scratch);
            }
        }
        self.shrink_scratch();
        if let Some(c) = &mut self.cipher {
            c.encrypt(&mut self.write_buf[start..]);
        }
        Ok(())
    }

    /// Encodes an already-assembled `[VarInt: packet_id][payload]` slice into `self.write_buf`
    /// and encrypts the newly appended frame in-place.
    fn encode_uncompressed_body(&mut self, id: i32, body: &[u8]) -> Result<()> {
        let body_len = body.len();
        let start = self.write_buf.len();
        match self.threshold {
            Some(threshold) if body_len >= threshold => {
                let comp = self
                    .compress
                    .get_or_insert_with(|| Compress::new(Compression::new(3), true));
                compress_two_slices(comp, body, &[], &mut self.scratch)?;
                let (dl_bytes, dl_len) = encode_varint(body_len as i32);
                let inner_len = dl_len + self.scratch.len();
                if inner_len > MAX_FRAME {
                    self.shrink_scratch();
                    bail!("packet 0x{:02X} too large ({inner_len} bytes)", id);
                }
                let (fl_bytes, fl_len) = encode_varint(inner_len as i32);
                self.write_buf.reserve(fl_len + inner_len);
                self.write_buf.extend_from_slice(&fl_bytes[..fl_len]);
                self.write_buf.extend_from_slice(&dl_bytes[..dl_len]);
                self.write_buf.extend_from_slice(&self.scratch);
                self.shrink_scratch();
            }
            Some(_) => {
                let inner_len = 1 + body_len;
                if inner_len > MAX_FRAME {
                    bail!("packet 0x{:02X} too large ({inner_len} bytes)", id);
                }
                let (fl_bytes, fl_len) = encode_varint(inner_len as i32);
                self.write_buf.reserve(fl_len + inner_len);
                self.write_buf.extend_from_slice(&fl_bytes[..fl_len]);
                self.write_buf.push(0);
                self.write_buf.extend_from_slice(body);
            }
            None => {
                if body_len > MAX_FRAME {
                    bail!("packet 0x{:02X} too large ({body_len} bytes)", id);
                }
                let (fl_bytes, fl_len) = encode_varint(body_len as i32);
                self.write_buf.reserve(fl_len + body_len);
                self.write_buf.extend_from_slice(&fl_bytes[..fl_len]);
                self.write_buf.extend_from_slice(body);
            }
        }
        if let Some(c) = &mut self.cipher {
            c.encrypt(&mut self.write_buf[start..]);
        }
        Ok(())
    }

    fn encode_into_write_buf(&mut self, packet: &Packet) -> Result<()> {
        let (id_bytes, id_len) = encode_varint(packet.id);
        let body_len = id_len + packet.data.len();
        let start = self.write_buf.len();

        match self.threshold {
            Some(threshold) if body_len >= threshold => {
                // Level 3: much cheaper than the default (6) for a few percent more bytes;
                // this runs for every compressed packet of every player.
                let comp = self
                    .compress
                    .get_or_insert_with(|| Compress::new(Compression::new(3), true));
                compress_two_slices(comp, &id_bytes[..id_len], &packet.data, &mut self.scratch)?;
                let (dl_bytes, dl_len) = encode_varint(body_len as i32);
                let inner_len = dl_len + self.scratch.len();
                if inner_len > MAX_FRAME {
                    self.shrink_scratch();
                    bail!("packet 0x{:02X} too large ({inner_len} bytes)", packet.id);
                }
                let (fl_bytes, fl_len) = encode_varint(inner_len as i32);
                self.write_buf.reserve(fl_len + inner_len);
                self.write_buf.extend_from_slice(&fl_bytes[..fl_len]);
                self.write_buf.extend_from_slice(&dl_bytes[..dl_len]);
                self.write_buf.extend_from_slice(&self.scratch);
                self.shrink_scratch();
            }
            Some(_) => {
                let inner_len = 1 + body_len;
                if inner_len > MAX_FRAME {
                    bail!("packet 0x{:02X} too large ({inner_len} bytes)", packet.id);
                }
                let (fl_bytes, fl_len) = encode_varint(inner_len as i32);
                self.write_buf.reserve(fl_len + inner_len);
                self.write_buf.extend_from_slice(&fl_bytes[..fl_len]);
                self.write_buf.push(0);
                self.write_buf.extend_from_slice(&id_bytes[..id_len]);
                self.write_buf.extend_from_slice(&packet.data);
            }
            None => {
                if body_len > MAX_FRAME {
                    bail!("packet 0x{:02X} too large ({body_len} bytes)", packet.id);
                }
                let (fl_bytes, fl_len) = encode_varint(body_len as i32);
                self.write_buf.reserve(fl_len + body_len);
                self.write_buf.extend_from_slice(&fl_bytes[..fl_len]);
                self.write_buf.extend_from_slice(&id_bytes[..id_len]);
                self.write_buf.extend_from_slice(&packet.data);
            }
        }
        if let Some(c) = &mut self.cipher {
            c.encrypt(&mut self.write_buf[start..]);
        }
        Ok(())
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
                decompress: None,
                max_frame: MAX_FRAME,
            },
            writer: PacketWriter {
                inner: w,
                cipher: None,
                threshold: None,
                write_buf: Vec::new(),
                write_pos: 0,
                backpressured: false,
                scratch: Vec::new(),
                compress: None,
                decompress: None,
            },
        }
    }

    pub async fn read(&mut self) -> Result<Packet> {
        self.reader.read().await?.context("connection closed")
    }

    pub async fn send(&mut self, packet: &Packet) -> Result<()> {
        self.writer.write(packet).await
    }

    /// Sets the maximum frame length accepted by the reader (clamped to [`MAX_FRAME`]).
    pub fn set_max_frame(&mut self, max_frame: usize) {
        self.reader.set_max_frame(max_frame);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::write_varint;
    use flate2::write::ZlibEncoder;
    use std::io::Write;
    use tokio::net::TcpListener;

    /// Reference byte-at-a-time CFB8 implementation for bit-exactness verification.
    struct RefCfb8 {
        cipher: Aes128,
        iv: [u8; 16],
    }

    impl RefCfb8 {
        fn new(key: &[u8; 16], iv: [u8; 16]) -> Self {
            Self {
                cipher: Aes128::new(key.into()),
                iv,
            }
        }

        fn keystream_byte(&self) -> u8 {
            let mut block = Block::clone_from_slice(&self.iv);
            self.cipher.encrypt_block(&mut block);
            block[0]
        }

        fn shift(&mut self, c: u8) {
            self.iv.copy_within(1.., 0);
            self.iv[15] = c;
        }

        fn encrypt(&mut self, data: &mut [u8]) {
            for b in data {
                let c = *b ^ self.keystream_byte();
                self.shift(c);
                *b = c;
            }
        }

        fn decrypt(&mut self, data: &mut [u8]) {
            for b in data {
                let c = *b;
                *b = c ^ self.keystream_byte();
                self.shift(c);
            }
        }
    }

    #[test]
    fn cfb8_nist_sp800_38a_vector() {
        // NIST SP 800-38A F.3.7 (CFB8-AES128.Encrypt) / F.3.8 (CFB8-AES128.Decrypt)
        let key: [u8; 16] = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        let iv: [u8; 16] = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f,
        ];
        let plaintext: [u8; 18] = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93,
            0x17, 0x2a, 0xae, 0x2d,
        ];
        let expected_ct: [u8; 18] = [
            0x3b, 0x79, 0x42, 0x4c, 0x9c, 0x0d, 0xd4, 0x36, 0xba, 0xce, 0x9e, 0x0e, 0xd4, 0x58,
            0x6a, 0x4f, 0x32, 0xb9,
        ];

        let mut enc = Cfb8 {
            cipher: Aes128::new(&key.into()),
            iv,
        };
        let mut buf = plaintext;
        enc.encrypt(&mut buf);
        assert_eq!(buf, expected_ct);

        let mut dec = Cfb8 {
            cipher: Aes128::new(&key.into()),
            iv,
        };
        dec.decrypt(&mut buf);
        assert_eq!(buf, plaintext);
    }

    #[test]
    fn cfb8_matches_reference_across_sizes() {
        let keys: [[u8; 16]; 3] = [
            [0u8; 16],
            [
                0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54,
                0x32, 0x10,
            ],
            [0xff; 16],
        ];
        let sizes = [
            0, 1, 2, 7, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129, 255, 1024, 4099,
        ];

        for key in &keys {
            for &size in &sizes {
                let plain: Vec<u8> = (0..size).map(|i| ((i * 73 + 19) & 0xff) as u8).collect();
                let mut ref_ct = plain.clone();
                let mut opt_ct = plain.clone();

                RefCfb8::new(key, *key).encrypt(&mut ref_ct);
                Cfb8::new(key).encrypt(&mut opt_ct);
                assert_eq!(opt_ct, ref_ct, "encrypt mismatch for size={size}");

                let mut ref_pt = ref_ct.clone();
                let mut opt_pt = opt_ct.clone();
                RefCfb8::new(key, *key).decrypt(&mut ref_pt);
                Cfb8::new(key).decrypt(&mut opt_pt);
                assert_eq!(opt_pt, ref_pt, "decrypt mismatch for size={size}");
                assert_eq!(opt_pt, plain, "round-trip mismatch for size={size}");
            }
        }
    }

    #[test]
    fn cfb8_streaming_irregular_chunks_bit_exact() {
        let key: [u8; 16] = [
            0xde, 0xad, 0xbe, 0xef, 0xca, 0xfe, 0xba, 0xbe, 0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc,
            0xde, 0xf0,
        ];
        let plain: Vec<u8> = (0..1027).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
        let mut expected_ct = plain.clone();
        RefCfb8::new(&key, key).encrypt(&mut expected_ct);

        let mut enc = Cfb8::new(&key);
        let mut ct = plain.clone();
        let enc_chunks = [1, 0, 3, 15, 16, 17, 63, 64, 65, 128, 200, 1000];
        let mut pos = 0;
        for &c in &enc_chunks {
            if pos >= ct.len() {
                break;
            }
            let end = (pos + c).min(ct.len());
            enc.encrypt(&mut ct[pos..end]);
            pos = end;
        }
        assert_eq!(pos, ct.len());
        assert_eq!(ct, expected_ct);

        let mut dec = Cfb8::new(&key);
        let mut pt = ct;
        let dec_chunks = [2, 5, 11, 16, 19, 37, 15, 17, 100, 1000];
        let mut pos = 0;
        for &c in &dec_chunks {
            if pos >= pt.len() {
                break;
            }
            let end = (pos + c).min(pt.len());
            dec.decrypt(&mut pt[pos..end]);
            pos = end;
        }
        assert_eq!(pos, pt.len());
        assert_eq!(pt, plain);
    }

    async fn tcp_pair() -> (Conn, Conn) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (a, b) = tokio::join!(TcpStream::connect(addr), listener.accept());
        (Conn::new(a.unwrap()), Conn::new(b.unwrap().0))
    }

    #[tokio::test]
    async fn passthrough_preserves_compressed_bytes_verbatim() {
        let (mut sender, mut proxy_in) = tcp_pair().await;
        let (mut proxy_out, mut receiver) = tcp_pair().await;

        sender.set_compression(256);
        proxy_in.set_compression(256);
        proxy_out.set_compression(256);
        receiver.set_compression(256);

        // Build a large packet compressed at zlib level 9 (distinct from PacketWriter's level 3)
        // so we can prove byte-for-byte that it is NOT decompressed and recompressed.
        let pkt_id = 0x42;
        let payload: Vec<u8> = (0..4096).map(|i| ((i / 16) ^ (i % 7)) as u8).collect();
        let mut body = Vec::with_capacity(payload.len() + 5);
        write_varint(&mut body, pkt_id);
        body.extend_from_slice(&payload);

        let mut inner = Vec::new();
        write_varint(&mut inner, body.len() as i32);
        let mut enc = ZlibEncoder::new(inner, Compression::best());
        enc.write_all(&body).unwrap();
        let inner = enc.finish().unwrap();

        let mut wire = Vec::new();
        write_varint(&mut wire, inner.len() as i32);
        wire.extend_from_slice(&inner);

        sender.writer.inner.write_all(&wire).await.unwrap();

        let raw = proxy_in.reader.read_raw().await.unwrap().unwrap();
        assert_eq!(raw.id, pkt_id);
        assert!(raw.is_zlib());
        assert_eq!(raw.payload_len, payload.len());
        assert!(proxy_out.writer.can_passthrough(&raw));
        assert_eq!(raw.raw_frame(), &wire[..]);

        proxy_out.writer.write_raw(raw).await.unwrap();

        let got_raw = receiver.reader.read_raw().await.unwrap().unwrap();
        assert_eq!(
            got_raw.raw_frame(),
            &wire[..],
            "compressed frame must be forwarded verbatim without recompression"
        );
        let decoded = got_raw.decode().unwrap();
        assert_eq!(decoded.id, pkt_id);
        assert_eq!(decoded.data, payload);
    }

    #[tokio::test]
    async fn passthrough_handles_threshold_and_compression_combinations() {
        let combos = [
            (-1, -1),
            (256, 256),
            (256, 512),
            (512, 256),
            (-1, 256),
            (256, -1),
            (0, 0),
            (0, 256),
            (256, 0),
        ];

        let packets = vec![
            Packet::new(0x00, vec![]), // zero-length payload (e.g. bundle delimiter)
            Packet::new(0x12, b"small".to_vec()), // below 256
            Packet::new(0x27, vec![0xAB; 300]), // between 256 and 512
            Packet::new(0x35, vec![0xCD; 2048]), // above 512
            Packet::new(0x7F, vec![1, 2, 3, 4]), // 1-byte VarInt max
            Packet::new(0x80, vec![5, 6, 7, 8]), // 2-byte VarInt packet ID
        ];

        for &(src_thresh, dst_thresh) in &combos {
            let (mut sender, mut proxy_in) = tcp_pair().await;
            let (mut proxy_out, mut receiver) = tcp_pair().await;

            sender.set_compression(src_thresh);
            proxy_in.set_compression(src_thresh);
            proxy_out.set_compression(dst_thresh);
            receiver.set_compression(dst_thresh);

            for pkt in &packets {
                sender.send(pkt).await.unwrap();
                let raw = proxy_in.reader.read_raw().await.unwrap().unwrap();
                assert_eq!(raw.id, pkt.id);
                assert_eq!(raw.payload_len, pkt.data.len());
                proxy_out.writer.write_raw(raw).await.unwrap();
                let got = receiver.read().await.unwrap();
                assert_eq!(
                    (got.id, got.data),
                    (pkt.id, pkt.data.clone()),
                    "mismatch for src={src_thresh}, dst={dst_thresh}, id=0x{:02X}",
                    pkt.id
                );
            }
        }
    }

    #[tokio::test]
    async fn passthrough_with_cfb8_encryption() {
        let (mut sender, mut proxy_in) = tcp_pair().await;
        let (mut proxy_out, mut receiver) = tcp_pair().await;

        let k1 = [0x11u8; 16];
        let k2 = [0x22u8; 16];
        sender.set_compression(256);
        proxy_in.set_compression(256);
        proxy_out.set_compression(256);
        receiver.set_compression(256);

        sender.enable_encryption(&k1);
        proxy_in.enable_encryption(&k1);
        proxy_out.enable_encryption(&k2);
        receiver.enable_encryption(&k2);

        let packets = [
            Packet::new(0x00, vec![]),
            Packet::new(0x10, b"hello encrypted".to_vec()),
            Packet::new(0x28, vec![0x5A; 1500]),
        ];

        for pkt in &packets {
            sender.send(pkt).await.unwrap();
            let raw = proxy_in.reader.read_raw().await.unwrap().unwrap();
            assert!(proxy_out.writer.can_passthrough(&raw));
            proxy_out.writer.write_raw(raw).await.unwrap();
            let got = receiver.read().await.unwrap();
            assert_eq!(got.id, pkt.id);
            assert_eq!(got.data, pkt.data);
        }
    }

    #[tokio::test]
    async fn raw_packet_peek_payload_uncompressed_and_zlib() {
        for &thresh in &[-1, 256] {
            let (mut sender, mut reader_conn) = tcp_pair().await;
            sender.set_compression(thresh);
            reader_conn.set_compression(thresh);

            let mut data = Vec::with_capacity(4096);
            data.extend_from_slice(&(-42i32).to_be_bytes());
            data.extend_from_slice(&1337i32.to_be_bytes());
            data.resize(4096, 0xEE);

            let pkt = Packet::new(0x28, data);
            sender.send(&pkt).await.unwrap();
            let raw = reader_conn.reader.read_raw().await.unwrap().unwrap();
            assert_eq!(raw.is_zlib(), thresh >= 0);

            let prefix = raw.peek_payload::<8>().unwrap();
            let x = i32::from_be_bytes(prefix[0..4].try_into().unwrap());
            let z = i32::from_be_bytes(prefix[4..8].try_into().unwrap());
            assert_eq!((x, z), (-42, 1337));
        }
    }

    /// Reference pre-optimization encoder (original `PacketWriter::encode` logic)
    /// used to verify exact byte-for-byte wire compatibility.
    fn ref_encode_frame(packet: &Packet, threshold: Option<usize>) -> Vec<u8> {
        let mut body = Vec::with_capacity(packet.data.len() + 5);
        write_varint(&mut body, packet.id);
        body.extend_from_slice(&packet.data);

        let inner = match threshold {
            Some(threshold) if body.len() >= threshold => {
                let mut out = Vec::with_capacity(body.len() / 2 + 8);
                write_varint(&mut out, body.len() as i32);
                let mut enc = ZlibEncoder::new(out, Compression::new(3));
                enc.write_all(&body).unwrap();
                enc.finish().unwrap()
            }
            Some(_) => {
                let mut out = Vec::with_capacity(body.len() + 1);
                out.push(0);
                out.extend_from_slice(&body);
                out
            }
            None => body,
        };
        let mut frame = Vec::with_capacity(inner.len() + 3);
        write_varint(&mut frame, inner.len() as i32);
        frame.extend_from_slice(&inner);
        frame
    }

    fn corpus_packets() -> Vec<Packet> {
        let mut pseudo_random = Vec::with_capacity(1024);
        let mut state: u32 = 0xDEAD_BEEF;
        for _ in 0..1024 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            pseudo_random.push((state >> 24) as u8);
        }
        let mut chunk_like = Vec::with_capacity(24 * 1024);
        chunk_like.extend_from_slice(&(-17i32).to_be_bytes());
        chunk_like.extend_from_slice(&42i32.to_be_bytes());
        for i in 8..24 * 1024 {
            chunk_like.push(((i / 11) ^ (i % 13)) as u8);
        }
        vec![
            Packet::new(0x00, vec![]),
            Packet::new(0x12, vec![1, 2, 3]),
            Packet::new(0x2E, vec![0x42; 254]), // body_len = 255 (< 256)
            Packet::new(0x2E, vec![0x43; 255]), // body_len = 256 (== 256, compressed!)
            Packet::new(0x7F, vec![0x11; 64]),
            Packet::new(0x80, vec![0x22; 253]), // 2-byte id -> body_len = 255 (< 256)
            Packet::new(0x80, vec![0x23; 254]), // 2-byte id -> body_len = 256 (== 256)
            Packet::new(0x3FFF, vec![0x77; 12]),
            Packet::new(0x27, chunk_like),
            Packet::new(0x55, pseudo_random),
        ]
    }

    #[tokio::test]
    async fn encode_and_queue_byte_identical_to_reference_plain_and_encrypted() {
        let corpus = corpus_packets();
        let key: [u8; 16] = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];

        for &threshold in &[-1i32, 0, 64, 256] {
            for &encrypted in &[false, true] {
                let thresh_opt = (threshold >= 0).then_some(threshold as usize);
                let mut expected_wire = Vec::new();
                for pkt in &corpus {
                    expected_wire.extend_from_slice(&ref_encode_frame(pkt, thresh_opt));
                }
                if encrypted {
                    RefCfb8::new(&key, key).encrypt(&mut expected_wire);
                }

                // Test both immediate `write` and coalesced `queue` + `flush`.
                for &batched in &[false, true] {
                    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                    let addr = listener.local_addr().unwrap();
                    let (a, b) = tokio::join!(TcpStream::connect(addr), listener.accept());
                    let mut sender = Conn::new(a.unwrap());
                    let mut raw_rx = b.unwrap().0;
                    sender.set_compression(threshold);
                    if encrypted {
                        sender.enable_encryption(&key);
                    }

                    let expected_len = expected_wire.len();
                    let read_task = tokio::spawn(async move {
                        let mut got = vec![0u8; expected_len];
                        raw_rx.read_exact(&mut got).await.unwrap();
                        got
                    });

                    for pkt in &corpus {
                        if batched {
                            sender.writer.queue(pkt).await.unwrap();
                        } else {
                            sender.writer.write(pkt).await.unwrap();
                        }
                    }
                    if batched {
                        sender.writer.flush().await.unwrap();
                    }

                    let got = read_task.await.unwrap();
                    assert_eq!(
                        got, expected_wire,
                        "wire bytes diverged for threshold={threshold}, encrypted={encrypted}, batched={batched}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn queue_raw_byte_identical_across_threshold_combinations_and_encryption() {
        let corpus = corpus_packets();
        let key_in = [0x33u8; 16];
        let key_out = [0x77u8; 16];
        let combos = [
            (-1, -1),
            (256, 256),
            (64, 256),
            (256, 64),
            (-1, 256),
            (256, -1),
        ];

        for &(src_thresh, dst_thresh) in &combos {
            for &encrypted in &[false, true] {
                let dst_opt = (dst_thresh >= 0).then_some(dst_thresh as usize);
                let mut expected_wire = Vec::new();
                for pkt in &corpus {
                    expected_wire.extend_from_slice(&ref_encode_frame(pkt, dst_opt));
                }
                if encrypted {
                    RefCfb8::new(&key_out, key_out).encrypt(&mut expected_wire);
                }

                let (mut sender, mut proxy_in) = tcp_pair().await;
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap();
                let (out_sock, rx_res) = tokio::join!(TcpStream::connect(addr), listener.accept());
                let mut proxy_out = Conn::new(out_sock.unwrap());
                let mut raw_rx = rx_res.unwrap().0;

                sender.set_compression(src_thresh);
                proxy_in.set_compression(src_thresh);
                proxy_out.set_compression(dst_thresh);
                if encrypted {
                    sender.enable_encryption(&key_in);
                    proxy_in.enable_encryption(&key_in);
                    proxy_out.enable_encryption(&key_out);
                }

                let expected_len = expected_wire.len();
                let rx_task = tokio::spawn(async move {
                    let mut got = vec![0u8; expected_len];
                    raw_rx.read_exact(&mut got).await.unwrap();
                    got
                });

                let corpus_clone = corpus.clone();
                let tx_task = tokio::spawn(async move {
                    for pkt in &corpus_clone {
                        sender.writer.queue(pkt).await.unwrap();
                    }
                    sender.writer.flush().await.unwrap();
                });

                for _ in 0..corpus.len() {
                    let raw = proxy_in.reader.read_raw().await.unwrap().unwrap();
                    proxy_out.writer.queue_raw(raw).await.unwrap();
                }
                proxy_out.writer.flush().await.unwrap();

                tx_task.await.unwrap();
                let got = rx_task.await.unwrap();
                assert_eq!(
                    got, expected_wire,
                    "forwarded wire bytes diverged for src={src_thresh}, dst={dst_thresh}, enc={encrypted}"
                );
                // Verify retained scratch/write buffers stay bounded after a 24 KiB chunk.
                assert!(proxy_out.writer.write_buf.capacity() <= MAX_RETAINED_BUF);
                assert!(proxy_out.writer.scratch.capacity() <= MAX_RETAINED_BUF);
            }
        }
    }

    #[tokio::test]
    async fn raw_packet_decode_with_peek_and_malformed_inputs() {
        // 1. Valid compressed packets: tiny (threshold=0) and large (peek <= 16 inline and > 16 fallback).
        let (mut sender, mut reader_conn) = tcp_pair().await;
        sender.set_compression(0);
        reader_conn.set_compression(0);

        let tiny = Packet::new(0x05, vec![0xAA, 0xBB, 0xCC]);
        let large_payload: Vec<u8> = (0..512).map(|i| (i & 0xFF) as u8).collect();
        let large = Packet::new(0x28, large_payload.clone());

        sender.send(&tiny).await.unwrap();
        sender.send(&large).await.unwrap();

        let mut dec = Decompress::new(true);
        let mut scratch = Vec::new();

        let raw_tiny = reader_conn.reader.read_raw().await.unwrap().unwrap();
        assert!(raw_tiny.is_zlib());
        assert!(raw_tiny.uncompressed_payload().is_none());
        assert_eq!(raw_tiny.peek_payload::<3>().unwrap(), [0xAA, 0xBB, 0xCC]);
        assert!(raw_tiny.peek_payload::<4>().is_err());
        let decoded_tiny = raw_tiny
            .decode_with_scratch(&mut dec, &mut scratch)
            .unwrap();
        assert_eq!((decoded_tiny.id, decoded_tiny.data), (tiny.id, tiny.data));

        let raw_large = reader_conn.reader.read_raw().await.unwrap().unwrap();
        assert_eq!(raw_large.peek_payload::<16>().unwrap(), large_payload[..16]);
        assert_eq!(raw_large.peek_payload::<24>().unwrap(), large_payload[..24]);
        let decoded_large = raw_large
            .decode_with_scratch(&mut dec, &mut scratch)
            .unwrap();
        assert_eq!(
            (decoded_large.id, decoded_large.data),
            (large.id, large.data)
        );

        // 2. Malformed zlib stream and uncompressed-length mismatch must error cleanly without panic.
        let (mut bad_tx, mut bad_rx) = tcp_pair().await;
        bad_rx.set_compression(0);
        // Craft a frame claiming data_len=100 but containing valid zlib for only 10 bytes.
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&[0x01, 1, 2, 3, 4, 5, 6, 7, 8, 9]).unwrap();
        let zbytes = enc.finish().unwrap();
        let mut inner = Vec::new();
        write_varint(&mut inner, 100);
        inner.extend_from_slice(&zbytes);
        let mut wire = Vec::new();
        write_varint(&mut wire, inner.len() as i32);
        wire.extend_from_slice(&inner);
        bad_tx.writer.write_raw_test_bytes(&wire).await;

        let raw_mismatch = bad_rx.reader.read_raw().await.unwrap().unwrap();
        assert!(raw_mismatch.decode().is_err());
        assert!(raw_mismatch.decode_with(&mut dec).is_err());

        // Craft a frame claiming data_len=4 (smaller than actual 10-byte zlib stream: zip-bomb guard).
        let mut inner2 = Vec::new();
        write_varint(&mut inner2, 4);
        inner2.extend_from_slice(&zbytes);
        let mut wire2 = Vec::new();
        write_varint(&mut wire2, inner2.len() as i32);
        wire2.extend_from_slice(&inner2);
        bad_tx.writer.write_raw_test_bytes(&wire2).await;

        let raw_bomb = bad_rx.reader.read_raw().await.unwrap().unwrap();
        assert!(raw_bomb.decode().is_err());
        assert!(raw_bomb.decode_with(&mut dec).is_err());
    }

    #[tokio::test]
    async fn queue_bounded_enforces_limit_and_drains_when_peer_reads() {
        let (mut sender, receiver) = tcp_pair().await;
        let max_bytes = 32 * 1024;
        let pkt = Packet::new(0x55, vec![0xAB; 4096]);

        // Fill kernel send buffer + userspace bounded buffer without reading on receiver.
        let mut hit_exceeded = false;
        for _ in 0..512 {
            match sender.writer.queue_bounded(&pkt, max_bytes) {
                Ok(()) => assert!(sender.writer.buffered_bytes() <= max_bytes),
                Err(NonBlockingWriteErr::BufferExceeded { queued, limit }) => {
                    assert!(queued > limit);
                    assert_eq!(limit, max_bytes);
                    assert_eq!(sender.writer.buffered_bytes(), 0);
                    hit_exceeded = true;
                    break;
                }
                Err(e) => panic!("unexpected error: {e:?}"),
            }
        }
        assert!(hit_exceeded, "expected BufferExceeded against stalled peer");

        // Now verify transient backpressure drains cleanly via `flush_ready` once peer reads.
        let (mut tx, mut rx) = tcp_pair().await;
        let mut queued_count = 0usize;
        for _ in 0..512 {
            tx.writer.queue_bounded(&pkt, 256 * 1024).unwrap();
            queued_count += 1;
            if tx.writer.has_pending() {
                break;
            }
        }
        assert!(tx.writer.has_pending(), "expected WouldBlock backpressure");

        let rx_task = tokio::spawn(async move {
            for _ in 0..queued_count {
                let got = rx.read().await.unwrap();
                assert_eq!(got.id, 0x55);
                assert_eq!(got.data.len(), 4096);
            }
        });

        while tx.writer.has_pending() {
            tx.writer.flush_ready().await.unwrap();
        }
        rx_task.await.unwrap();
        assert!(!tx.writer.has_pending());
        assert!(!tx.writer.is_backpressured());
        assert!(tx.writer.write_buf.capacity() <= MAX_RETAINED_BUF);
        drop(receiver);

        // Coalesced small `queue_raw_bounded` frames (< WRITE_FLUSH_THRESHOLD) must also count
        // toward `max_bytes` and trip `BufferExceeded` once the stalled socket fills.
        let (mut src_tx, mut proxy_in) = tcp_pair().await;
        let (mut proxy_out, _stalled_rx) = tcp_pair().await;
        let small_pkt = Packet::new(0x10, vec![0xCD; 2048]);
        let small_limit = 8 * 1024;
        let mut raw_exceeded = false;
        for _ in 0..1024 {
            src_tx.send(&small_pkt).await.unwrap();
            let raw = proxy_in.reader.read_raw().await.unwrap().unwrap();
            match proxy_out.writer.queue_raw_bounded(raw, small_limit) {
                Ok(()) => assert!(proxy_out.writer.buffered_bytes() <= small_limit),
                Err(NonBlockingWriteErr::BufferExceeded { queued, limit }) => {
                    assert!(queued > limit);
                    assert_eq!(limit, small_limit);
                    assert_eq!(proxy_out.writer.buffered_bytes(), 0);
                    raw_exceeded = true;
                    break;
                }
                Err(e) => panic!("unexpected error: {e:?}"),
            }
        }
        assert!(
            raw_exceeded,
            "coalesced queue_raw_bounded frames must enforce max_bytes against a stalled peer"
        );
    }
}
