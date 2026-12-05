//! Pings every backend's server list status in the background, so the proxy knows which
//! servers are up (for `/server`, the console and choosing where to send joining players).

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::codec::Conn;
use crate::plugins::Event;
use crate::protocol::{Packet, Writer};
use crate::session::Proxy;
use crate::versions;

pub const INTERVAL: Duration = Duration::from_secs(10);
const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Answered the last ping: players it reports, round trip in milliseconds, and status metadata.
    Online {
        players: i32,
        max: i32,
        ping_ms: u64,
        /// Raw JSON `description` component from the backend status response.
        description: Option<serde_json::Value>,
        /// Optional `data:image/png;base64,...` favicon from the backend.
        favicon: Option<String>,
        /// Backend reported `version.name`.
        version_name: Option<String>,
        /// Backend reported `version.protocol`.
        version_protocol: Option<i32>,
        /// Backend reported `players.sample` array.
        sample: Vec<serde_json::Value>,
    },
    /// Did not answer the last ping.
    Offline(String),
}

impl Status {
    pub fn is_offline(&self) -> bool {
        matches!(self, Status::Offline(_))
    }
}

/// Pings the server at `addr` ("host:port") the way the server list does.
pub async fn ping(addr: &str) -> Result<Status> {
    timeout(TIMEOUT, ping_inner(addr))
        .await
        .unwrap_or_else(|_| bail!("timed out"))
}

async fn ping_inner(addr: &str) -> Result<Status> {
    let started = Instant::now();
    let stream = TcpStream::connect(addr)
        .await
        .context("connection refused")?;
    let mut conn = Conn::new(stream);
    let (host, port) = addr.rsplit_once(':').context("bad address")?;
    let mut hs = Writer::new();
    hs.varint(versions::MAX_PROTOCOL)
        .string(host)
        .u16(port.parse()?)
        .varint(1);
    conn.send(&hs.packet(0x00)).await?;
    conn.send(&Packet::new(0x00, vec![])).await?;
    let p = conn.read().await?;
    if p.id != 0x00 {
        bail!("unexpected status packet");
    }
    let json: serde_json::Value = serde_json::from_str(&p.reader().string(32767)?)?;
    let players = &json["players"];
    let description = json.get("description").filter(|v| !v.is_null()).cloned();
    let favicon = json["favicon"]
        .as_str()
        .filter(|f| f.starts_with("data:image/png;base64,") && f.len() <= 64 * 1024)
        .map(str::to_string);
    let version_name = json["version"]["name"].as_str().map(str::to_string);
    let version_protocol = json["version"]["protocol"].as_i64().map(|p| p as i32);
    let sample = players["sample"].as_array().cloned().unwrap_or_default();
    Ok(Status::Online {
        players: players["online"].as_i64().unwrap_or(0) as i32,
        max: players["max"].as_i64().unwrap_or(0) as i32,
        ping_ms: started.elapsed().as_millis() as u64,
        description,
        favicon,
        version_name,
        version_protocol,
        sample,
    })
}

/// Pings every configured server every [`INTERVAL`], forever.
pub async fn run(proxy: Arc<Proxy>) {
    loop {
        ping_all(&proxy).await;
        tokio::time::sleep(INTERVAL).await;
    }
}

/// Pings every configured server once and records the results.
pub async fn ping_all(proxy: &Proxy) {
    let cfg = proxy.cfg();
    let mut set = JoinSet::new();
    for (name, addr) in &cfg.servers {
        let (name, addr) = (name.clone(), addr.clone());
        set.spawn(async move {
            let status = ping(&addr)
                .await
                .unwrap_or_else(|e| Status::Offline(format!("{e:#}")));
            (name, status)
        });
    }
    let mut results = Vec::new();
    while let Some(Ok(r)) = set.join_next().await {
        results.push(r);
    }
    let mut came_online = Vec::new();
    let mut status_events = Vec::new();
    {
        let mut statuses = proxy.statuses.lock().unwrap();
        // Forget servers removed by a reload.
        statuses.retain(|name, _| cfg.servers.contains_key(name));
        for (name, status) in results {
            let was_offline = statuses.get(&name).map(Status::is_offline);
            match (&status, was_offline) {
                (Status::Offline(e), Some(false)) => {
                    tracing::warn!("server {name} is offline: {e}");
                    status_events.push(Event::ServerStatus {
                        server: name.clone(),
                        online: false,
                        players: 0,
                    });
                }
                (Status::Offline(e), None) => {
                    tracing::warn!("server {name} is offline: {e}");
                }
                (Status::Online { players, .. }, Some(true)) => {
                    tracing::info!("server {name} is back online");
                    if let Some(addr) = cfg.servers.get(&name) {
                        came_online.push((name.clone(), addr.clone()));
                    }
                    status_events.push(Event::ServerStatus {
                        server: name.clone(),
                        online: true,
                        players: (*players).max(0) as u32,
                    });
                }
                _ => {}
            }
            statuses.insert(name, status);
        }
    }
    if !status_events.is_empty() {
        let plugins = proxy.plugins();
        for ev in &status_events {
            plugins.dispatch(ev, proxy);
        }
    }
    if !came_online.is_empty() && proxy.limbo_active() {
        if cfg.limbo.probe {
            for (name, addr) in &came_online {
                proxy.spawn_probe_backend(name.clone(), addr.clone());
            }
        }
        if cfg.limbo.reconnect {
            let recovered: Vec<String> = came_online.into_iter().map(|(name, _)| name).collect();
            proxy.spawn_limbo_reconnect(recovered);
        }
    }
}
