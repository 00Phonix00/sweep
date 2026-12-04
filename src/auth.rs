//! Player profiles, Mojang session authentication and offline UUIDs.

use anyhow::{Context, Result, bail};
use md5::{Digest as _, Md5};
use num_bigint::BigInt;
use rsa::pkcs8::EncodePublicKey;
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey};
use serde::Deserialize;
use sha1::Sha1;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Property {
    pub name: String,
    pub value: String,
    pub signature: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Profile {
    pub uuid: Uuid,
    pub name: String,
    pub properties: Vec<Property>,
}

#[derive(Deserialize)]
struct HasJoined {
    id: String,
    name: String,
    #[serde(default)]
    properties: Vec<Property>,
}

pub struct KeyPair {
    pub private: RsaPrivateKey,
    pub public_der: Vec<u8>,
}

impl KeyPair {
    pub fn generate() -> Result<Self> {
        let private = RsaPrivateKey::new(&mut rand::thread_rng(), 1024)?;
        let public_der = private
            .to_public_key()
            .to_public_key_der()?
            .as_bytes()
            .to_vec();
        Ok(Self {
            private,
            public_der,
        })
    }

    pub fn decrypt(&self, data: &[u8]) -> Result<Vec<u8>> {
        Ok(self.private.decrypt(Pkcs1v15Encrypt, data)?)
    }
}

/// The "server hash" sent to the session server: a signed hex SHA-1 digest.
pub fn server_hash(shared_secret: &[u8], public_der: &[u8]) -> String {
    let mut h = Sha1::new();
    h.update(b""); // server id is empty since 1.7
    h.update(shared_secret);
    h.update(public_der);
    BigInt::from_signed_bytes_be(&h.finalize()).to_str_radix(16)
}

pub async fn has_joined(http: &reqwest::Client, username: &str, hash: &str) -> Result<Profile> {
    // Both values are [A-Za-z0-9_-], so no URL escaping is needed.
    let url = format!(
        "https://sessionserver.mojang.com/session/minecraft/hasJoined?username={username}&serverId={hash}"
    );
    let resp = http
        .get(url)
        .send()
        .await
        .context("contacting Mojang session server")?;
    if resp.status().as_u16() == 204 {
        bail!("not authenticated with Minecraft.net");
    }
    if !resp.status().is_success() {
        bail!("session server returned {}", resp.status());
    }
    let body: HasJoined = resp.json().await?;
    Ok(Profile {
        uuid: Uuid::parse_str(&body.id)?,
        name: body.name,
        properties: body.properties,
    })
}

/// Same as Java's `UUID.nameUUIDFromBytes("OfflinePlayer:" + name)`.
pub fn offline_uuid(name: &str) -> Uuid {
    let mut b: [u8; 16] = Md5::digest(format!("OfflinePlayer:{name}").as_bytes()).into();
    b[6] = (b[6] & 0x0f) | 0x30;
    b[8] = (b[8] & 0x3f) | 0x80;
    Uuid::from_bytes(b)
}

pub fn valid_username(name: &str) -> bool {
    (1..=16).contains(&name.len()) && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha_hex(s: &str) -> String {
        let h = Sha1::digest(s.as_bytes());
        BigInt::from_signed_bytes_be(&h).to_str_radix(16)
    }

    #[test]
    fn minecraft_hex_digest() {
        // Known values from wiki.vg
        assert_eq!(sha_hex("Notch"), "4ed1f46bbe04bc756bcb17c0c7ce3e4632f06a48");
        assert_eq!(sha_hex("jeb_"), "-7c9d5b0044c130109a5d7b5fb5c317c02b4e28c1");
        assert_eq!(sha_hex("simon"), "88e16a1019277b15d58faf0541e11910eb756f6");
    }

    #[test]
    fn offline_uuid_matches_java() {
        assert_eq!(
            offline_uuid("Notch").to_string(),
            "b50ad385-829d-3141-a216-7e7d7539ba7f"
        );
    }
}
