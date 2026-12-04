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
}

/// Connects to `addr` and completes the login phase.
/// On success the backend is in the configuration state.
pub async fn connect(cfg: &Config, addr: &str, player: &Player) -> Result<Conn> {
    tokio::time::timeout(Duration::from_secs(10), connect_inner(cfg, addr, player))
        .await
        .map_err(|_| anyhow!("timed out"))?
}

async fn connect_inner(cfg: &Config, addr: &str, player: &Player) -> Result<Conn> {
    let stream = TcpStream::connect(addr)
        .await
        .context("connection refused")?;
    let mut conn = Conn::new(stream);

    let (host, port) = addr.rsplit_once(':').context("bad address")?;
    let host_field = match cfg.forwarding {
        Forwarding::Legacy => legacy_host(host, player),
        _ => host.to_owned(),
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
                // Cookie request (1.20.5+): we store no cookies.
                let key = r.string(32767)?;
                let mut resp = Writer::new();
                resp.string(&key).bool(false);
                conn.send(&resp.packet(0x04)).await?;
            }
            _ => {}
        }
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

/// BungeeCord handshake: `host\0client_ip\0uuid\0properties_json`.
fn legacy_host(host: &str, player: &Player) -> String {
    format!(
        "{host}\0{}\0{}\0{}",
        player.addr.ip(),
        player.profile.uuid.simple(),
        properties_json(&player.profile)
    )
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
