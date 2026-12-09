//! Packet framing over a TCP stream, with optional zlib compression and AES/CFB8 encryption.

use std::io::{Read, Write};

use aes::cipher::{BlockEncrypt, KeyInit};
use aes::{Aes128, Block};
use anyhow::{Context, Result, bail, ensure};
use bytes::BytesMut;
use flate2::{
    Compression, Decompress, FlushDecompress, Status, read::ZlibDecoder, write::ZlibEncoder,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

use crate::protocol::{Packet, Reader, peek_varint, write_varint};

/// Largest frame the protocol allows (3-byte VarInt length).
pub const MAX_FRAME: usize = 2_097_151;
/// Largest uncompressed packet the vanilla client/server accept (8 MiB, vanilla 1.20.2+).
pub const MAX_UNCOMPRESSED: usize = 8_388_608;
/// Maximum frame length accepted before a client finishes login (Handshake, Status, Login).
pub const PRE_LOGIN_MAX_FRAME: usize = 64 * 1024;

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
        // Sliding window avoids shifting `iv` on every byte: one 16-byte copy per 64 bytes.
        const BATCH: usize = 64;
        let mut window = [0u8; 16 + BATCH];
        window[..16].copy_from_slice(&self.iv);
        let mut block = Block::default();

        for chunk in data.chunks_mut(BATCH) {
            let n = chunk.len();
            for (i, b) in chunk.iter_mut().enumerate() {
                block.copy_from_slice(&window[i..i + 16]);
                self.cipher.encrypt_block(&mut block);
                let c = *b ^ block[0];
                *b = c;
                window[16 + i] = c;
            }
            window.copy_within(n..n + 16, 0);
        }
        self.iv.copy_from_slice(&window[..16]);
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
}

impl RawPacket {
    /// Fully decodes (and decompresses, if zlib-compressed) this frame into a [`Packet`].
    pub fn decode(&self) -> Result<Packet> {
        let body_slice = &self.frame[self.header_len + self.data_len_varint_len..];
        let decompressed;
        let body = if self.is_zlib {
            ensure!(
                self.uncompressed_len <= MAX_UNCOMPRESSED,
                "bad uncompressed length {}",
                self.uncompressed_len
            );
            let mut out = Vec::with_capacity(self.uncompressed_len.min(64 * 1024));
            ZlibDecoder::new(body_slice)
                .take(self.uncompressed_len as u64 + 1)
                .read_to_end(&mut out)
                .context("zlib")?;
            ensure!(
                out.len() == self.uncompressed_len,
                "uncompressed length mismatch"
            );
            decompressed = out;
            &decompressed[..]
        } else {
            body_slice
        };
        let mut r = Reader::new(body);
        let id = r.varint()?;
        Ok(Packet::new(id, r.remaining().to_vec()))
    }

    /// Reads the first `N` bytes of the packet payload (immediately after the packet ID)
    /// without decompressing the remainder of a zlib-compressed frame.
    pub fn peek_payload<const N: usize>(&self) -> Result<[u8; N]> {
        if !self.is_zlib {
            let start = self.header_len + self.data_len_varint_len + self.id_varint_len;
            ensure!(self.frame.len() >= start + N, "unexpected end of packet");
            return Ok(self.frame[start..start + N].try_into().unwrap());
        }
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

fn peek_compressed_packet_id(
    decompress: &mut Decompress,
    zlib_data: &[u8],
) -> Result<(i32, usize)> {
    decompress.reset(true);
    let mut out = [0u8; 5];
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
        if let Some((id, id_len)) = peek_varint(&out[..out_len])? {
            return Ok((id, id_len));
        }
        if out_len >= 5 || status == Status::StreamEnd || (consumed == 0 && produced == 0) {
            bail!("unexpected end of packet in VarInt");
        }
    }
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
            Some(raw) => raw.decode().map(Some),
            None => Ok(None),
        }
    }

    /// Reads the next framed packet without decompressing its full body.
    /// `Ok(None)` means the peer closed the connection.
    pub async fn read_raw(&mut self) -> Result<Option<RawPacket>> {
        loop {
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
            let start = self.buf.len();
            let reserve = if self.buf.is_empty() {
                self.max_frame.min(1024)
            } else {
                self.max_frame.min(16 * 1024)
            };
            self.buf.reserve(reserve);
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
                })
            } else {
                ensure!(
                    data_len > 0 && (data_len as usize) <= MAX_UNCOMPRESSED,
                    "bad uncompressed length {data_len}"
                );
                let dec = self.decompress.get_or_insert_with(|| Decompress::new(true));
                let (id, id_len) = peek_compressed_packet_id(dec, after_dl)?;
                let uncompressed_len = data_len as usize;
                ensure!(uncompressed_len >= id_len, "uncompressed length mismatch");
                Ok(RawPacket {
                    frame,
                    header_len,
                    data_len_varint_len: dl_len,
                    id_varint_len: id_len,
                    id,
                    compressed_format: true,
                    is_zlib: true,
                    uncompressed_len,
                    payload_len: uncompressed_len - id_len,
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
            })
        }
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

    /// Returns `true` if `raw`'s wire frame can be forwarded verbatim to this writer
    /// without decompressing or recompressing.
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

    /// Writes a [`RawPacket`], forwarding the raw framed bytes directly when compression
    /// settings are compatible, or re-encoding when compression/threshold differs.
    pub async fn write_raw(&mut self, mut raw: RawPacket) -> Result<()> {
        if self.can_passthrough(&raw) {
            if let Some(c) = &mut self.cipher {
                c.encrypt(&mut raw.frame);
            }
            self.inner.write_all(&raw.frame).await?;
            return Ok(());
        }
        if !raw.is_zlib {
            let body = &raw.frame[raw.header_len + raw.data_len_varint_len..];
            match self.threshold {
                None => {
                    if body.len() > MAX_FRAME {
                        bail!("packet 0x{:02X} too large ({} bytes)", raw.id, body.len());
                    }
                    let mut frame = Vec::with_capacity(body.len() + 3);
                    write_varint(&mut frame, body.len() as i32);
                    frame.extend_from_slice(body);
                    if let Some(c) = &mut self.cipher {
                        c.encrypt(&mut frame);
                    }
                    self.inner.write_all(&frame).await?;
                    return Ok(());
                }
                Some(dst_threshold) if body.len() < dst_threshold => {
                    let inner_len = body.len() + 1;
                    if inner_len > MAX_FRAME {
                        bail!("packet 0x{:02X} too large ({} bytes)", raw.id, inner_len);
                    }
                    let mut frame = Vec::with_capacity(inner_len + 3);
                    write_varint(&mut frame, inner_len as i32);
                    frame.push(0);
                    frame.extend_from_slice(body);
                    if let Some(c) = &mut self.cipher {
                        c.encrypt(&mut frame);
                    }
                    self.inner.write_all(&frame).await?;
                    return Ok(());
                }
                _ => {}
            }
        }
        let packet = raw.decode()?;
        self.write(&packet).await
    }

    #[cfg(test)]
    pub(crate) async fn write_raw_test_bytes(&mut self, bytes: &[u8]) {
        self.inner.write_all(bytes).await.unwrap();
    }

    #[cfg(test)]
    pub(crate) fn into_inner(self) -> OwnedWriteHalf {
        self.inner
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
                decompress: None,
                max_frame: MAX_FRAME,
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
}
