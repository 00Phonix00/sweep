//! Player profiles, Mojang session authentication and offline UUIDs.

use std::net::IpAddr;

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

const MOJANG_HAS_JOINED_URL: &str = "https://sessionserver.mojang.com/session/minecraft/hasJoined";

pub fn format_has_joined_url(
    base: &str,
    username: &str,
    hash: &str,
    client_ip: Option<IpAddr>,
) -> String {
    // username and hash are [A-Za-z0-9_-], so no URL escaping is needed.
    match client_ip {
        Some(ip) => {
            let ip = match ip {
                IpAddr::V6(v6) => v6
                    .to_ipv4_mapped()
                    .map(IpAddr::V4)
                    .unwrap_or(IpAddr::V6(v6)),
                v4 => v4,
            };
            let ip_str = ip.to_string().replace(':', "%3A");
            format!("{base}?username={username}&serverId={hash}&ip={ip_str}")
        }
        None => format!("{base}?username={username}&serverId={hash}"),
    }
}

pub async fn has_joined(
    http: &reqwest::Client,
    username: &str,
    hash: &str,
    client_ip: Option<IpAddr>,
) -> Result<Profile> {
    has_joined_with_base(http, MOJANG_HAS_JOINED_URL, username, hash, client_ip).await
}

pub async fn has_joined_with_base(
    http: &reqwest::Client,
    base: &str,
    username: &str,
    hash: &str,
    client_ip: Option<IpAddr>,
) -> Result<Profile> {
    let url = format_has_joined_url(base, username, hash, client_ip);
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

    #[test]
    fn has_joined_url_includes_ip_only_when_some() {
        let base = "https://sessionserver.mojang.com/session/minecraft/hasJoined";
        assert_eq!(
            format_has_joined_url(base, "Notch", "abc123", None),
            "https://sessionserver.mojang.com/session/minecraft/hasJoined?username=Notch&serverId=abc123"
        );
        assert_eq!(
            format_has_joined_url(
                base,
                "Notch",
                "abc123",
                Some("203.0.113.5".parse().unwrap())
            ),
            "https://sessionserver.mojang.com/session/minecraft/hasJoined?username=Notch&serverId=abc123&ip=203.0.113.5"
        );
        assert_eq!(
            format_has_joined_url(
                base,
                "Notch",
                "abc123",
                Some("::ffff:203.0.113.5".parse().unwrap())
            ),
            "https://sessionserver.mojang.com/session/minecraft/hasJoined?username=Notch&serverId=abc123&ip=203.0.113.5"
        );
        assert_eq!(
            format_has_joined_url(
                base,
                "Notch",
                "abc123",
                Some("2001:db8::1".parse().unwrap())
            ),
            "https://sessionserver.mojang.com/session/minecraft/hasJoined?username=Notch&serverId=abc123&ip=2001%3Adb8%3A%3A1"
        );
    }

    #[tokio::test]
    async fn has_joined_sends_ip_query_param_to_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut request_lines = Vec::new();
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or_default().to_string();
                request_lines.push(first_line);
                let body =
                    r#"{"id":"069a79f444e94726a5befca90e38aaf5","name":"Notch","properties":[]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
            request_lines
        });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{addr}/hasJoined");

        let p1 = has_joined_with_base(&http, &base, "Notch", "h1", None)
            .await
            .unwrap();
        assert_eq!(p1.name, "Notch");

        let p2 = has_joined_with_base(
            &http,
            &base,
            "Notch",
            "h2",
            Some("198.51.100.9".parse().unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(p2.name, "Notch");

        let lines = server.await.unwrap();
        assert_eq!(
            lines[0],
            "GET /hasJoined?username=Notch&serverId=h1 HTTP/1.1"
        );
        assert_eq!(
            lines[1],
            "GET /hasJoined?username=Notch&serverId=h2&ip=198.51.100.9 HTTP/1.1"
        );
    }
}
