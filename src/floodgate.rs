//! Geyser + Floodgate support for Bedrock Edition players.
//!
//! Decrypts and verifies Floodgate data embedded in the Java handshake server address
//! (AES-128-GCM with `key.pem`), derives the player's Java identity and real IP,
//! and optionally re-encrypts Floodgate data for backend servers.

use std::fmt;
use std::net::IpAddr;
use std::path::Path;

use aes::cipher::{BlockEncrypt, KeyInit};
use aes::{Aes128, Block};
use anyhow::{Context, Result};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rand::RngCore;
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

/// ASCII prefix shared by all Floodgate handshake tokens.
pub const PREFIX: &str = "^Floodgate^";
/// Version 0 Floodgate header (`^Floodgate^>`).
pub const HEADER: &str = "^Floodgate^>";
/// Maximum handshake server address length when Floodgate is enabled.
pub const MAX_HANDSHAKE_HOST_LEN: usize = 2048;

const SUPPORTED_VERSION: i32 = 0;
const IV_LEN: usize = 12;
const TAG_LEN: usize = 16;
const EXPECTED_FIELDS: usize = 12;

/// Raw 16-byte AES-128 key read from `key.pem`; redacted in debug output.
#[derive(Clone, PartialEq, Eq)]
pub struct FloodgateKey(pub [u8; 16]);

impl fmt::Debug for FloodgateKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FloodgateKey([REDACTED])")
    }
}

/// `[floodgate]` section in `sweep.toml`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct FloodgateConfig {
    pub enabled: bool,
    pub key_file: String,
    pub username_prefix: String,
    pub replace_spaces: bool,
    pub send_floodgate_data: bool,
    #[serde(skip)]
    pub key: Option<FloodgateKey>,
}

impl Default for FloodgateConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            key_file: "key.pem".into(),
            username_prefix: ".".into(),
            replace_spaces: true,
            send_floodgate_data: false,
            key: None,
        }
    }
}

/// Reads and validates the 16-byte Floodgate AES key from `dir.join(key_file)`.
pub fn load_key(dir: &Path, key_file: &str) -> Result<FloodgateKey> {
    let path = dir.join(key_file);
    let bytes = std::fs::read(&path)
        .with_context(|| format!("reading floodgate key_file {}", path.display()))?;
    let arr: [u8; 16] = bytes.try_into().map_err(|v: Vec<u8>| {
        anyhow::anyhow!(
            "floodgate key_file {} must be 16 bytes, got {}",
            path.display(),
            v.len()
        )
    })?;
    Ok(FloodgateKey(arr))
}

/// Returns the Floodgate format version (`0` for `^Floodgate^>...`), or `-1` if `s`
/// is not a Floodgate token.
pub fn version(s: &str) -> i32 {
    if s.len() <= HEADER.len() || !s.starts_with(PREFIX) {
        return -1;
    }
    match s[PREFIX.len()..].chars().next() {
        Some(ch) => (ch as i32) - 0x3E,
        None => -1,
    }
}

/// Splits a handshake server address on `\0`, removing the first part for which
/// [`version`] is not `-1` and re-joining the remaining parts with `\0`.
pub fn split_handshake_address(raw: &str) -> (String, Option<&str>) {
    let mut found = None;
    let mut remaining = Vec::new();
    for part in raw.split('\0') {
        if found.is_none() && version(part) != -1 {
            found = Some(part);
        } else {
            remaining.push(part);
        }
    }
    (remaining.join("\0"), found)
}

/// Reasons a Floodgate handshake payload can be rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloodgateError {
    InvalidData,
    InvalidLength,
}

impl FloodgateError {
    pub fn client_message(self) -> &'static str {
        match self {
            Self::InvalidData => "Invalid Floodgate data",
            Self::InvalidLength => "Invalid Floodgate data length",
        }
    }
}

/// Linked Java account information carried in Floodgate field 8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedPlayer {
    pub java_name: String,
    pub java_uuid: Uuid,
    pub bedrock_uuid: String,
}

/// Decrypted Floodgate payload for a Bedrock player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FloodgateData {
    pub version: String,
    pub username: String,
    pub xuid: String,
    pub xuid_i64: i64,
    pub device_os: i32,
    pub language_code: String,
    pub ui_profile: i32,
    pub input_mode: i32,
    pub ip: IpAddr,
    pub linked_raw: String,
    pub linked: Option<LinkedPlayer>,
    pub from_proxy: String,
    pub subscribe_id: i32,
    pub verify_code: String,
}

impl FloodgateData {
    /// Decrypts and parses a `^Floodgate^><b64(iv)>!<b64(ct+tag)>` token with `key`.
    pub fn decrypt(token: &str, key: &[u8; 16]) -> std::result::Result<Self, FloodgateError> {
        if version(token) != SUPPORTED_VERSION {
            return Err(FloodgateError::InvalidData);
        }
        let after_header = &token[HEADER.len()..];
        let (iv_b64, ct_b64) = after_header
            .split_once('!')
            .ok_or(FloodgateError::InvalidData)?;

        let iv_bytes = STANDARD
            .decode(iv_b64)
            .map_err(|_| FloodgateError::InvalidData)?;
        let iv: [u8; IV_LEN] = iv_bytes
            .try_into()
            .map_err(|_| FloodgateError::InvalidData)?;
        let ct_and_tag = STANDARD
            .decode(ct_b64)
            .map_err(|_| FloodgateError::InvalidData)?;

        let plaintext =
            aes_128_gcm_decrypt(key, &iv, &ct_and_tag).ok_or(FloodgateError::InvalidData)?;
        let text = std::str::from_utf8(&plaintext).map_err(|_| FloodgateError::InvalidData)?;

        let fields: Vec<&str> = text.split('\0').collect();
        if fields.len() != EXPECTED_FIELDS {
            return Err(FloodgateError::InvalidLength);
        }

        let bedrock_version = fields[0].to_owned();
        let username = fields[1];
        if username.is_empty() {
            return Err(FloodgateError::InvalidData);
        }
        let xuid = fields[2];
        let xuid_i64: i64 = xuid.parse().map_err(|_| FloodgateError::InvalidData)?;
        let device_os: i32 = fields[3].parse().map_err(|_| FloodgateError::InvalidData)?;
        let language_code = fields[4].to_owned();
        let ui_profile: i32 = fields[5].parse().map_err(|_| FloodgateError::InvalidData)?;
        let input_mode: i32 = fields[6].parse().map_err(|_| FloodgateError::InvalidData)?;
        let ip: IpAddr = fields[7].parse().map_err(|_| FloodgateError::InvalidData)?;

        let linked_raw = fields[8].to_owned();
        let linked = if linked_raw == "null" {
            None
        } else {
            let mut parts = linked_raw.split(';');
            let (Some(java_name), Some(java_uuid_str), Some(bedrock_uuid), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return Err(FloodgateError::InvalidData);
            };
            if java_name.is_empty() {
                return Err(FloodgateError::InvalidData);
            }
            let java_uuid =
                Uuid::parse_str(java_uuid_str).map_err(|_| FloodgateError::InvalidData)?;
            Some(LinkedPlayer {
                java_name: java_name.to_owned(),
                java_uuid,
                bedrock_uuid: bedrock_uuid.to_owned(),
            })
        };

        let from_proxy = fields[9];
        if !matches!(from_proxy, "0" | "1") {
            return Err(FloodgateError::InvalidData);
        }
        let subscribe_id: i32 = fields[10]
            .parse()
            .map_err(|_| FloodgateError::InvalidData)?;
        let verify_code = fields[11].to_owned();

        Ok(Self {
            version: bedrock_version,
            username: username.to_owned(),
            xuid: xuid.to_owned(),
            xuid_i64,
            device_os,
            language_code,
            ui_profile,
            input_mode,
            ip,
            linked_raw,
            linked,
            from_proxy: from_proxy.to_owned(),
            subscribe_id,
            verify_code,
        })
    }

    /// Java UUID derived from the Xbox XUID: `UUID(most = 0, least = xuid as i64)`.
    pub fn bedrock_uuid(&self) -> Uuid {
        Uuid::from_u64_pair(0, self.xuid_i64 as u64)
    }

    /// Java username derived from `prefix`, gamertag truncated to `16 - prefix.len()` chars,
    /// and optional space replacement (`' ' -> '_'`).
    pub fn bedrock_name(&self, prefix: &str, replace_spaces: bool) -> String {
        let prefix_chars = prefix.chars().count();
        let take = 16usize.saturating_sub(prefix_chars);
        let mut out = String::with_capacity(16);
        for ch in prefix.chars().take(16) {
            out.push(ch);
        }
        for ch in self.username.chars().take(take) {
            out.push(ch);
        }
        if replace_spaces {
            out = out.replace(' ', "_");
        }
        out
    }

    /// Resolved Java `(uuid, name)`: uses linked Java identity when present, otherwise Bedrock-derived.
    pub fn java_identity(&self, prefix: &str, replace_spaces: bool) -> (Uuid, String) {
        match &self.linked {
            Some(linked) => (linked.java_uuid, linked.java_name.clone()),
            None => (
                self.bedrock_uuid(),
                self.bedrock_name(prefix, replace_spaces),
            ),
        }
    }

    /// Serializes the 12-field Floodgate plaintext string, optionally overriding `fromProxy`.
    pub fn encode_plaintext(&self, from_proxy_override: Option<&str>) -> String {
        let from_proxy = from_proxy_override.unwrap_or(&self.from_proxy);
        format!(
            "{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}",
            self.version,
            self.username,
            self.xuid,
            self.device_os,
            self.language_code,
            self.ui_profile,
            self.input_mode,
            self.ip,
            self.linked_raw,
            from_proxy,
            self.subscribe_id,
            self.verify_code,
        )
    }

    /// Encrypts this Floodgate payload using `key` and a caller-supplied 12-byte IV.
    pub fn encrypt_with_iv(
        &self,
        key: &[u8; 16],
        iv: &[u8; IV_LEN],
        from_proxy_override: Option<&str>,
    ) -> String {
        let plaintext = self.encode_plaintext(from_proxy_override);
        encrypt_raw_with_iv(key, iv, plaintext.as_bytes())
    }

    /// Re-encrypts this Floodgate payload with a fresh random IV and `fromProxy = "1"`
    /// for forwarding to a Floodgate-enabled backend server.
    pub fn encrypt_for_backend(&self, key: &[u8; 16]) -> String {
        let mut iv = [0u8; IV_LEN];
        rand::thread_rng().fill_bytes(&mut iv);
        self.encrypt_with_iv(key, &iv, Some("1"))
    }

    /// Serializes Bedrock metadata for the plugin `player.bedrock` JSON field.
    pub fn to_plugin_json(&self) -> Value {
        serde_json::json!({
            "xuid": self.xuid,
            "gamertag": self.username,
            "version": self.version,
            "device_os": self.device_os,
            "language": self.language_code,
            "ui_profile": self.ui_profile,
            "input_mode": self.input_mode,
            "linked": self.linked.is_some(),
        })
    }
}

/// Encrypts arbitrary UTF-8/raw plaintext into `^Floodgate^><b64(iv)>!<b64(ct+tag)>`.
pub fn encrypt_raw_with_iv(key: &[u8; 16], iv: &[u8; IV_LEN], plaintext: &[u8]) -> String {
    let ct = aes_128_gcm_encrypt(key, iv, plaintext);
    format!("{HEADER}{}!{}", STANDARD.encode(iv), STANDARD.encode(ct))
}

// ---------------------------------------------------------------------------
// NIST SP 800-38D AES-128-GCM (12-byte IV, no AAD, 128-bit tag)
// ---------------------------------------------------------------------------

fn gf_mul(mut x: u128, mut y: u128) -> u128 {
    // Reduction polynomial x^128 + x^7 + x^2 + x + 1 -> R = 0xE1 || 0^120.
    const R: u128 = 0xE100_0000_0000_0000_0000_0000_0000_0000;
    let mut z = 0u128;
    for _ in 0..128 {
        let mask = ((x >> 127) as i128).wrapping_neg() as u128;
        z ^= y & mask;
        let lsb = y & 1;
        y >>= 1;
        let r_mask = (lsb as i128).wrapping_neg() as u128;
        y ^= R & r_mask;
        x <<= 1;
    }
    z
}

fn ghash(h: u128, ciphertext: &[u8]) -> [u8; 16] {
    let mut y = 0u128;
    for chunk in ciphertext.chunks(16) {
        let mut block = [0u8; 16];
        block[..chunk.len()].copy_from_slice(chunk);
        y ^= u128::from_be_bytes(block);
        y = gf_mul(y, h);
    }
    let bit_len_c = (ciphertext.len() as u64).wrapping_mul(8);
    let mut len_block = [0u8; 16];
    len_block[8..16].copy_from_slice(&bit_len_c.to_be_bytes());
    y ^= u128::from_be_bytes(len_block);
    y = gf_mul(y, h);
    y.to_be_bytes()
}

fn inc32(counter: &mut [u8; 16]) {
    let c = u32::from_be_bytes(counter[12..16].try_into().unwrap()).wrapping_add(1);
    counter[12..16].copy_from_slice(&c.to_be_bytes());
}

fn gctr(cipher: &Aes128, icb: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut cb = *icb;
    for chunk in data.chunks(16) {
        let mut keystream = Block::clone_from_slice(&cb);
        cipher.encrypt_block(&mut keystream);
        for (b, k) in chunk.iter().zip(keystream.iter()) {
            out.push(b ^ k);
        }
        inc32(&mut cb);
    }
    out
}

fn aes_128_gcm_encrypt(key: &[u8; 16], iv: &[u8; IV_LEN], plaintext: &[u8]) -> Vec<u8> {
    let cipher = Aes128::new(key.into());
    let mut h_block = Block::default();
    cipher.encrypt_block(&mut h_block);
    let h = u128::from_be_bytes(h_block.into());

    let mut j0 = [0u8; 16];
    j0[..IV_LEN].copy_from_slice(iv);
    j0[15] = 1;

    let mut icb = j0;
    inc32(&mut icb);
    let mut out = gctr(&cipher, &icb, plaintext);

    let s = ghash(h, &out);
    let mut enc_j0 = Block::clone_from_slice(&j0);
    cipher.encrypt_block(&mut enc_j0);
    let mut tag = [0u8; TAG_LEN];
    for i in 0..TAG_LEN {
        tag[i] = s[i] ^ enc_j0[i];
    }
    out.extend_from_slice(&tag);
    out
}

fn aes_128_gcm_decrypt(key: &[u8; 16], iv: &[u8; IV_LEN], ct_and_tag: &[u8]) -> Option<Vec<u8>> {
    if ct_and_tag.len() < TAG_LEN {
        return None;
    }
    let (ct, tag) = ct_and_tag.split_at(ct_and_tag.len() - TAG_LEN);
    let cipher = Aes128::new(key.into());
    let mut h_block = Block::default();
    cipher.encrypt_block(&mut h_block);
    let h = u128::from_be_bytes(h_block.into());

    let mut j0 = [0u8; 16];
    j0[..IV_LEN].copy_from_slice(iv);
    j0[15] = 1;

    let s = ghash(h, ct);
    let mut enc_j0 = Block::clone_from_slice(&j0);
    cipher.encrypt_block(&mut enc_j0);
    let mut diff = 0u8;
    for i in 0..TAG_LEN {
        diff |= (s[i] ^ enc_j0[i]) ^ tag[i];
    }
    if diff != 0 {
        return None;
    }

    let mut icb = j0;
    inc32(&mut icb);
    Some(gctr(&cipher, &icb, ct))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn sample_data() -> FloodgateData {
        FloodgateData {
            version: "1.21.50".into(),
            username: "Steve Bed".into(),
            xuid: "2535412345678901".into(),
            xuid_i64: 2_535_412_345_678_901,
            device_os: 7,
            language_code: "en_US".into(),
            ui_profile: 0,
            input_mode: 1,
            ip: "198.51.100.42".parse().unwrap(),
            linked_raw: "null".into(),
            linked: None,
            from_proxy: "0".into(),
            subscribe_id: 0,
            verify_code: "verify123".into(),
        }
    }

    #[test]
    fn aes_128_gcm_matches_nist_sp_800_38d_vectors() {
        // NIST SP 800-38D Test Case 1 (empty plaintext, 96-bit zero IV, empty AAD)
        let key1 = [0u8; 16];
        let iv1 = [0u8; 12];
        let out1 = aes_128_gcm_encrypt(&key1, &iv1, b"");
        assert_eq!(out1, decode_hex("58e2fccefa7e3061367f1d57a4e7455a"));
        assert_eq!(aes_128_gcm_decrypt(&key1, &iv1, &out1).unwrap(), b"");

        // NIST SP 800-38D Test Case 3 (128-bit key, 96-bit IV, 60-byte plaintext, empty AAD)
        let key3: [u8; 16] = decode_hex("feffe9928665731c6d6a8f9467308308")
            .try_into()
            .unwrap();
        let iv3: [u8; 12] = decode_hex("cafebabefacedbaddecaf888").try_into().unwrap();
        let pt3 = decode_hex(
            "d9313225f88406e5a55909c5aff5269a\
             86a7a9531534f7da2e4c303d8a318a72\
             1c3c0c95956809532fcf0e2449a6b525\
             b16aedf5aa0de657ba637b391aafd255",
        );
        let expected_ct3 = decode_hex(
            "42831ec2217774244b7221b784d0d49c\
             e3aa212f2c02a4e035c17e2329aca12e\
             21d514b25466931c7d8f6a5aac84aa05\
             1ba30b396a0aac973d58e091473f5985",
        );
        let expected_tag3 = decode_hex("4d5c2af327cd64a62cf35abd2ba6fab4");

        let out3 = aes_128_gcm_encrypt(&key3, &iv3, &pt3);
        assert_eq!(&out3[..pt3.len()], expected_ct3.as_slice());
        assert_eq!(&out3[pt3.len()..], expected_tag3.as_slice());
        assert_eq!(aes_128_gcm_decrypt(&key3, &iv3, &out3).unwrap(), pt3);
    }

    #[test]
    fn round_trip_encrypt_decrypt_and_identity() {
        let key = *b"0123456789abcdef";
        let iv = *b"twelvebyteiv";
        let data = sample_data();
        let token = data.encrypt_with_iv(&key, &iv, None);
        assert!(token.starts_with(HEADER));

        let parsed = FloodgateData::decrypt(&token, &key).unwrap();
        assert_eq!(parsed, data);

        let (uuid, name) = parsed.java_identity(".", true);
        assert_eq!(
            uuid.to_string(),
            format!(
                "00000000-0000-0000-{:04x}-{:012x}",
                0x0009, 0x01f1_b039_2c35u64
            )
        );
        assert_eq!(uuid, Uuid::from_u64_pair(0, 2_535_412_345_678_901));
        assert_eq!(name, ".Steve_Bed");
        assert_eq!(parsed.bedrock_name(".", false), ".Steve Bed");

        let json = parsed.to_plugin_json();
        assert_eq!(
            json,
            serde_json::json!({
                "xuid": "2535412345678901",
                "gamertag": "Steve Bed",
                "version": "1.21.50",
                "device_os": 7,
                "language": "en_US",
                "ui_profile": 0,
                "input_mode": 1,
                "linked": false,
            })
        );
    }

    #[test]
    fn username_truncates_to_16_minus_prefix_chars() {
        let mut data = sample_data();
        data.username = "VeryLongGamertag123".into();
        let (_, name) = data.java_identity(".", true);
        assert_eq!(name, ".VeryLongGamerta");
        assert_eq!(name.chars().count(), 16);

        let (_, no_prefix) = data.java_identity("", true);
        assert_eq!(no_prefix, "VeryLongGamertag");
        assert_eq!(no_prefix.chars().count(), 16);
    }

    #[test]
    fn linked_player_overrides_identity_and_preserves_raw() {
        let key = *b"fedcba9876543210";
        let iv = *b"iv12bytes___";
        let linked_uuid = Uuid::parse_str("069a79f4-44e9-4726-a5be-fca90e38aaf5").unwrap();
        let mut data = sample_data();
        data.linked_raw = format!("Notch;{linked_uuid};00000000-0000-0000-0009-01f8c3d3f735");
        let token = data.encrypt_with_iv(&key, &iv, None);
        let parsed = FloodgateData::decrypt(&token, &key).unwrap();

        let (uuid, name) = parsed.java_identity(".", true);
        assert_eq!(uuid, linked_uuid);
        assert_eq!(name, "Notch");
        assert_eq!(parsed.to_plugin_json()["linked"], true);

        let reencrypted = parsed.encrypt_for_backend(&key);
        let reparsed = FloodgateData::decrypt(&reencrypted, &key).unwrap();
        assert_eq!(reparsed.from_proxy, "1");
        assert_eq!(reparsed.linked_raw, data.linked_raw);
        assert_eq!(reparsed.linked, parsed.linked);
    }

    #[test]
    fn tamper_short_wrong_field_count_and_malformed_cases() {
        let key = *b"0123456789abcdef";
        let iv = *b"123456789012";
        let data = sample_data();
        let token = data.encrypt_with_iv(&key, &iv, None);

        // Wrong key
        assert_eq!(
            FloodgateData::decrypt(&token, b"wrongkey01234567"),
            Err(FloodgateError::InvalidData)
        );

        // Tamper ciphertext/tag byte
        let (iv_part, ct_part) = token[HEADER.len()..].split_once('!').unwrap();
        let mut ct_bytes = STANDARD.decode(ct_part).unwrap();
        ct_bytes[0] ^= 0x01;
        let tampered_ct = format!("{HEADER}{iv_part}!{}", STANDARD.encode(&ct_bytes));
        assert_eq!(
            FloodgateData::decrypt(&tampered_ct, &key),
            Err(FloodgateError::InvalidData)
        );

        // Tamper tag byte
        ct_bytes[0] ^= 0x01;
        let last = ct_bytes.len() - 1;
        ct_bytes[last] ^= 0x80;
        let tampered_tag = format!("{HEADER}{iv_part}!{}", STANDARD.encode(&ct_bytes));
        assert_eq!(
            FloodgateData::decrypt(&tampered_tag, &key),
            Err(FloodgateError::InvalidData)
        );

        // Short ciphertext (< 16 bytes)
        let short_ct = format!("{HEADER}{iv_part}!{}", STANDARD.encode(b"short"));
        assert_eq!(
            FloodgateData::decrypt(&short_ct, &key),
            Err(FloodgateError::InvalidData)
        );

        // Wrong IV length (11 bytes)
        let short_iv = format!("{HEADER}{}!{ct_part}", STANDARD.encode(b"elevenbytes"));
        assert_eq!(
            FloodgateData::decrypt(&short_iv, &key),
            Err(FloodgateError::InvalidData)
        );

        // Missing '!' separator
        assert_eq!(
            FloodgateData::decrypt(&format!("{HEADER}{iv_part}{ct_part}"), &key),
            Err(FloodgateError::InvalidData)
        );

        // Bad base64
        assert_eq!(
            FloodgateData::decrypt(&format!("{HEADER}!!!bad!b64"), &key),
            Err(FloodgateError::InvalidData)
        );

        // Unsupported version (1 = '?') and bad header
        assert_eq!(
            FloodgateData::decrypt(&format!("^Floodgate^?{iv_part}!{ct_part}"), &key),
            Err(FloodgateError::InvalidData)
        );
        assert_eq!(
            FloodgateData::decrypt("^Floodgate^>", &key),
            Err(FloodgateError::InvalidData)
        );

        // Wrong field count: 11 fields
        let too_few = [
            "1.21.50",
            "Steve",
            "2535412345678901",
            "7",
            "en_US",
            "0",
            "1",
            "1.2.3.4",
            "null",
            "0",
            "0",
        ]
        .join("\0");
        let tok_few = encrypt_raw_with_iv(&key, &iv, too_few.as_bytes());
        assert_eq!(
            FloodgateData::decrypt(&tok_few, &key),
            Err(FloodgateError::InvalidLength)
        );

        // Wrong field count: 13 fields
        let too_many = [
            "1.21.50",
            "Steve",
            "2535412345678901",
            "7",
            "en_US",
            "0",
            "1",
            "1.2.3.4",
            "null",
            "0",
            "0",
            "code",
            "extra",
        ]
        .join("\0");
        let tok_many = encrypt_raw_with_iv(&key, &iv, too_many.as_bytes());
        assert_eq!(
            FloodgateData::decrypt(&tok_many, &key),
            Err(FloodgateError::InvalidLength)
        );
    }

    #[test]
    fn split_handshake_address_removes_first_floodgate_part() {
        assert_eq!(
            split_handshake_address("localhost"),
            ("localhost".into(), None)
        );
        assert_eq!(
            split_handshake_address("play.example.com\0^Floodgate^>iv!ct\0FML3\0"),
            ("play.example.com\0FML3\0".into(), Some("^Floodgate^>iv!ct"))
        );
        assert_eq!(
            split_handshake_address("^Floodgate^>iv!ct\0survival.example.com"),
            ("survival.example.com".into(), Some("^Floodgate^>iv!ct"))
        );
        assert_eq!(
            split_handshake_address("host\0^Floodgate^>"),
            ("host\0^Floodgate^>".into(), None)
        );
        assert_eq!(version("^Floodgate^?x"), 1);
        assert_eq!(version("^Floodgate^="), -1);
    }

    #[test]
    fn key_is_redacted_in_debug() {
        let cfg = FloodgateConfig {
            enabled: true,
            key: Some(FloodgateKey(*b"SUPERSECRETKEY16")),
            ..Default::default()
        };
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("SUPERSECRETKEY16"));
        assert!(dbg.contains("[REDACTED]"));
    }
}
