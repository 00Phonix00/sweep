//! Connecting to a backend server and logging the player in, with player-info forwarding.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use tokio::net::TcpStream;

use crate::auth::Profile;
use crate::codec::Conn;
use crate::component::json_to_plain;
use crate::config::{Config, Forwarding};
use crate::protocol::{Packet, Writer};

const VELOCITY_CHANNEL: &str = "velocity:player_info";
/// Highest modern-forwarding version we implement (MODERN_LAZY_SESSION; same payload as v1).
const MODERN_MAX_VERSION: u8 = 4;

pub struct Player {
    pub profile: Profile,
    pub addr: SocketAddr,
    pub protocol: i32,
    pub floodgate: Option<crate::floodgate::FloodgateData>,
}

/// Handler for 1.20.5+ backend Login `CookieRequest` (`0x05`) packets.
pub trait CookieFetcher: Send {
    /// Returns either `Ok(Some(raw_response))` (verbatim `CookieResponse` payload:
    /// `key + has_payload + optional bytes` to send back as Login `0x04`) or
    /// `Ok(None)` to reply `false` ("no cookie") for `key`.
    fn fetch(
        &mut self,
        key: String,
    ) -> impl std::future::Future<Output = Result<Option<Vec<u8>>>> + Send;
}

struct NoCookies;

impl CookieFetcher for NoCookies {
    async fn fetch(&mut self, _key: String) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
}

/// Error returned when connecting to or logging into a backend exceeds `timeouts.backend_login_ms`.
#[derive(Debug, Clone, Copy)]
pub struct BackendLoginTimeout;

impl std::fmt::Display for BackendLoginTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("timed out")
    }
}

impl std::error::Error for BackendLoginTimeout {}

/// Returns `true` if `err` represents a backend login/connect timeout.
pub fn is_login_timeout(err: &anyhow::Error) -> bool {
    err.downcast_ref::<BackendLoginTimeout>().is_some()
}

/// Connects to `addr` and completes the login phase without forwarding cookie requests.
/// On success the backend is in the configuration state.
pub async fn connect(cfg: &Config, addr: &str, player: &Player) -> Result<Conn> {
    connect_with_cookies(cfg, addr, player, NoCookies).await
}

/// Connects to `addr` and completes the login phase, delegating any 1.20.5+ Login
/// `CookieRequest` (`0x05`) to `cookies`.
///
/// On success the backend is in the configuration state.
pub async fn connect_with_cookies<C: CookieFetcher>(
    cfg: &Config,
    addr: &str,
    player: &Player,
    cookies: C,
) -> Result<Conn> {
    let ms = cfg.timeouts.backend_login_ms;
    if ms == 0 {
        connect_inner(cfg, addr, player, cookies).await
    } else {
        tokio::time::timeout(
            Duration::from_millis(ms),
            connect_inner(cfg, addr, player, cookies),
        )
        .await
        .map_err(|_| anyhow!(BackendLoginTimeout))?
    }
}

async fn connect_inner<C: CookieFetcher>(
    cfg: &Config,
    addr: &str,
    player: &Player,
    mut cookies: C,
) -> Result<Conn> {
    let stream = TcpStream::connect(addr)
        .await
        .context("connection refused")?;
    configure_keepalive(&stream);
    let mut conn = Conn::new(stream);

    let (host, port) = addr.rsplit_once(':').context("bad address")?;
    let floodgate_token = if cfg.floodgate.enabled && cfg.floodgate.send_floodgate_data {
        match (&player.floodgate, &cfg.floodgate.key) {
            (Some(fg), Some(key)) => Some(fg.encrypt_for_backend(&key.0)),
            _ => None,
        }
    } else {
        None
    };
    let host_field = match (cfg.forwarding, floodgate_token.as_deref()) {
        (Forwarding::Legacy, Some(fg)) => legacy_host_with_floodgate(host, Some(fg), player),
        (Forwarding::Legacy, None) => legacy_host_with_floodgate(host, None, player),
        (_, Some(fg)) => format!("{host}\0{fg}"),
        (_, None) => host.to_owned(),
    };

    let mut hs = Writer::new();
    hs.varint(player.protocol)
        .string(&host_field)
        .u16(port.parse()?)
        .varint(2);
    conn.send(&hs.packet(0x00)).await?;

    let mut start = Writer::new();
    start
        .string(&player.profile.name)
        .uuid(&player.profile.uuid);
    conn.send(&start.packet(0x00)).await?;

    loop {
        let p = conn.read().await?;
        let mut r = p.reader();
        match p.id {
            0x00 => bail!("{}", json_to_plain(&r.string(262144)?)),
            0x01 => bail!("backend is in online mode; set online-mode=false and enable forwarding"),
            0x02 => {
                conn.send(&Packet::new(0x03, vec![])).await?; // Login Acknowledged
                return Ok(conn);
            }
            0x03 => conn.set_compression(r.varint()?),
            0x04 => {
                let message_id = r.varint()?;
                let channel = r.string(32767)?;
                let mut resp = Writer::new();
                resp.varint(message_id);
                if channel == VELOCITY_CHANNEL && cfg.forwarding == Forwarding::Modern {
                    let requested = r.remaining().first().copied().unwrap_or(1);
                    resp.bool(true)
                        .bytes(&modern_payload(cfg, player, requested));
                } else {
                    resp.bool(false);
                }
                conn.send(&resp.packet(0x02)).await?;
            }
            0x05 => {
                // Cookie request (1.20.5+): forward to client when available, otherwise reply none.
                let key = r.string(32767)?;
                if let Some(raw_resp) = cookies.fetch(key.clone()).await? {
                    conn.send(&Packet::new(0x04, raw_resp)).await?;
                } else {
                    let mut resp = Writer::new();
                    resp.string(&key).bool(false);
                    conn.send(&resp.packet(0x04)).await?;
                }
            }
            _ => {}
        }
    }
}

fn configure_keepalive(stream: &TcpStream) {
    let ka = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(30))
        .with_interval(Duration::from_secs(10));
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd"
    ))]
    let ka = ka.with_retries(3);
    if let Err(e) = socket2::SockRef::from(stream).set_tcp_keepalive(&ka) {
        tracing::debug!("failed to enable TCP keepalive on backend socket: {e}");
    }
}

fn properties_json(profile: &Profile) -> String {
    let props: Vec<_> = profile
        .properties
        .iter()
        .map(|p| serde_json::json!({ "name": p.name, "value": p.value, "signature": p.signature }))
        .collect();
    serde_json::Value::Array(props).to_string()
}

/// BungeeCord handshake: `host\0client_ip\0uuid\0properties_json`,
/// with optional Floodgate data placed right after `host` when `send_floodgate_data` is enabled.
fn legacy_host_with_floodgate(host: &str, fg: Option<&str>, player: &Player) -> String {
    match fg {
        Some(fg) => format!(
            "{host}\0{fg}\0{}\0{}\0{}",
            player.addr.ip(),
            player.profile.uuid.simple(),
            properties_json(&player.profile)
        ),
        None => format!(
            "{host}\0{}\0{}\0{}",
            player.addr.ip(),
            player.profile.uuid.simple(),
            properties_json(&player.profile)
        ),
    }
}

/// Velocity modern forwarding: HMAC-SHA256(secret, payload) followed by the payload.
fn modern_payload(cfg: &Config, player: &Player, requested: u8) -> Vec<u8> {
    // Versions 2 and 3 carry 1.19-era chat keys that don't exist for 1.20.2+ clients.
    let version = if requested >= MODERN_MAX_VERSION {
        MODERN_MAX_VERSION
    } else {
        1
    };
    let mut w = Writer::new();
    w.varint(version as i32)
        .string(&player.addr.ip().to_string())
        .uuid(&player.profile.uuid)
        .string(&player.profile.name)
        .varint(player.profile.properties.len() as i32);
    for p in &player.profile.properties {
        w.string(&p.name).string(&p.value);
        match &p.signature {
            Some(sig) => w.bool(true).string(sig),
            None => w.bool(false),
        };
    }
    let mut mac =
        Hmac::<Sha256>::new_from_slice(cfg.forwarding_secret.as_bytes()).expect("any key length");
    mac.update(&w.0);
    let mut out = mac.finalize().into_bytes().to_vec();
    out.extend_from_slice(&w.0);
    out
}
