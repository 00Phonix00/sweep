//! Headless 1.21.11 test client for exercising Sweep against real servers (offline mode).
//!
//!   cargo run --example bot -- 127.0.0.1:25565 BotName "wait:5" "/server" "/server survival" "wait:40"
//!
//! Steps run one per second; `wait:N` pauses N seconds. Events are printed with timestamps.

use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use sweep::codec::Conn;
use sweep::protocol::{Packet, Writer};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::sleep_until;

const PROTO: i32 = 774; // 1.21.11

mod id {
    // configuration, clientbound
    pub const CFG_DISCONNECT: i32 = 0x02;
    pub const CFG_FINISH: i32 = 0x03;
    pub const CFG_KEEPALIVE: i32 = 0x04;
    pub const CFG_PING: i32 = 0x05;
    pub const CFG_KNOWN_PACKS: i32 = 0x0E;
    pub const CFG_CODE_OF_CONDUCT: i32 = 0x13;
    // configuration, serverbound
    pub const CFG_SB_CLIENT_INFO: i32 = 0x00;
    pub const CFG_SB_PLUGIN: i32 = 0x02;
    pub const CFG_SB_FINISH_ACK: i32 = 0x03;
    pub const CFG_SB_KEEPALIVE: i32 = 0x04;
    pub const CFG_SB_PONG: i32 = 0x05;
    pub const CFG_SB_KNOWN_PACKS: i32 = 0x07;
    pub const CFG_SB_ACCEPT_COC: i32 = 0x09;
    // play
    pub const PLAY_DISCONNECT: i32 = 0x20;
    pub const PLAY_KEEPALIVE: i32 = 0x2B;
    pub const PLAY_LOGIN: i32 = 0x30;
    pub const PLAY_START_CONFIG: i32 = 0x74;
    pub const PLAY_SYSTEM_CHAT: i32 = 0x77;
    pub const PLAY_SB_COMMAND: i32 = 0x06;
    pub const PLAY_SB_CONFIG_ACK: i32 = 0x0F;
    pub const PLAY_SB_KEEPALIVE: i32 = 0x1B;
    pub const PLAY_COMMANDS: i32 = 0x10;
    pub const PLAY_SUGGESTIONS: i32 = 0x0F;
    pub const PLAY_SB_SUGGEST: i32 = 0x0E;
    pub const PLAY_ENTITY_STATUS: i32 = 0x22;
    pub const PLAY_MAP_CHUNK: i32 = 0x2C;
    pub const PLAY_UNLOAD_CHUNK: i32 = 0x25;
    pub const PLAY_ENTITY_DESTROY: i32 = 0x4B;
    pub const PLAY_POSITION: i32 = 0x46;
    pub const PLAY_SB_TELEPORT_CONFIRM: i32 = 0x00;
    pub const PLAY_TITLE_TEXT: i32 = 0x70;
    pub const PLAY_TEAMS: i32 = 0x6B;
    pub const PLAY_SB_CHAT: i32 = 0x08;
    pub const PLAY_SUBTITLE: i32 = 0x6E;
    pub const PLAY_ACTION_BAR: i32 = 0x55;
    pub const PLAY_ENTITY_SOUND: i32 = 0x72;
    pub const PLAY_OPEN_SCREEN: i32 = 0x39;
    pub const PLAY_CONTAINER_CONTENT: i32 = 0x12;
    pub const PLAY_CONTAINER_CLOSE: i32 = 0x11;
    pub const PLAY_SB_CONTAINER_CLICK: i32 = 0x11;
    pub const PLAY_SB_CONTAINER_CLOSE: i32 = 0x12;
    pub const PLAY_SPAWN_ENTITY: i32 = 0x01;
    pub const PLAY_ENTITY_METADATA: i32 = 0x61;
    pub const PLAY_HEAD_ROTATION: i32 = 0x51;
    pub const PLAY_SB_INTERACT: i32 = 0x19;
    pub const PLAY_SB_MOVE_POS: i32 = 0x1D;
}

/// Pulls every `text` string out of an NBT text component.
fn nbt_text(data: &[u8]) -> String {
    let pat = [0x08, 0x00, 0x04, b't', b'e', b'x', b't'];
    let mut out = String::new();
    let mut i = 0;
    while i + pat.len() + 2 <= data.len() {
        if data[i..].starts_with(&pat) {
            let p = i + pat.len();
            let len = u16::from_be_bytes([data[p], data[p + 1]]) as usize;
            if let Some(s) = data.get(p + 2..p + 2 + len) {
                out.push_str(&String::from_utf8_lossy(s));
            }
            i = p + 2 + len;
        } else {
            i += 1;
        }
    }
    out
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (addr, name, steps) = (&args[0], &args[1], &args[2..]);
    let t0 = Instant::now();
    let log = |s: String| println!("[{:6.2}s] {s}", t0.elapsed().as_secs_f32());

    let mut stream = TcpStream::connect(addr).await?;
    if let Ok(ip) = std::env::var("PROXY_FROM")
        && !ip.is_empty()
    {
        let header = format!("PROXY TCP4 {ip} 127.0.0.1 40000 25565\r\n");
        stream.write_all(header.as_bytes()).await?;
    }
    let mut c = Conn::new(stream);
    let (addr_host, port) = addr.rsplit_once(':').unwrap();
    let host = std::env::var("HOST")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| addr_host.to_string());
    let mut w = Writer::new();
    w.varint(PROTO).string(&host).u16(port.parse()?).varint(2);
    c.send(&w.packet(0x00)).await?;
    let mut w = Writer::new();
    w.string(name).uuid(&uuid::Uuid::nil());
    c.send(&w.packet(0x00)).await?;
    loop {
        let p = c.read().await?;
        match p.id {
            0x00 => bail!("login disconnect: {}", p.reader().string(32767)?),
            0x01 => bail!("proxy wants encryption: run it with online_mode = false"),
            0x03 => c.set_compression(p.reader().varint()?),
            0x02 => break,
            _ => {}
        }
    }
    c.send(&Packet::new(0x03, vec![])).await?;
    log("login ok, entering configuration".into());

    let mut w = Writer::new();
    w.string("en_us")
        .bytes(&[2])
        .varint(0)
        .bytes(&[1, 0x7f])
        .varint(1)
        .bytes(&[0, 1])
        .varint(0);
    c.send(&w.packet(id::CFG_SB_CLIENT_INFO)).await?;
    let mut w = Writer::new();
    w.string("minecraft:brand").string("sweepbot");
    c.send(&w.packet(id::CFG_SB_PLUGIN)).await?;

    let Conn {
        mut reader,
        mut writer,
    } = c;
    let (tx, mut rx) = mpsc::channel::<Packet>(1024);
    tokio::spawn(async move {
        while let Ok(Some(p)) = reader.read().await {
            if tx.send(p).await.is_err() {
                break;
            }
        }
    });

    let mut play = false;
    let mut joins = 0;
    let mut my_id: Option<i32> = None;
    let (mut chunks, mut unloads, mut destroys, mut self_status, mut other_status) =
        (0, 0, 0, 0, 0);
    let mut step = 0;
    let mut next = tokio::time::Instant::now() + Duration::from_secs(1);
    loop {
        tokio::select! {
            p = rx.recv() => {
                let Some(p) = p else { log("connection closed".into()); return Ok(()); };
                let reply = |id: i32| Packet::new(id, p.data.clone());
                if !play {
                    match p.id {
                        id::CFG_DISCONNECT => { log(format!("DISCONNECTED (config): {}", nbt_text(&p.data))); return Ok(()); }
                        id::CFG_KEEPALIVE => writer.write(&reply(id::CFG_SB_KEEPALIVE)).await?,
                        id::CFG_PING => writer.write(&reply(id::CFG_SB_PONG)).await?,
                        id::CFG_KNOWN_PACKS => {
                            // FULL_REGISTRIES=1 claims no known packs, so servers send full registry data.
                            let answer = if std::env::var("FULL_REGISTRIES").is_ok() { Packet::new(id::CFG_SB_KNOWN_PACKS, vec![0]) } else { reply(id::CFG_SB_KNOWN_PACKS) };
                            writer.write(&answer).await?
                        }
                        id::CFG_CODE_OF_CONDUCT => writer.write(&Packet::new(id::CFG_SB_ACCEPT_COC, vec![])).await?,
                        id::CFG_FINISH => {
                            writer.write(&Packet::new(id::CFG_SB_FINISH_ACK, vec![])).await?;
                            play = true;
                        }
                        _ => {}
                    }
                } else {
                    match p.id {
                        id::PLAY_LOGIN => {
                            joins += 1;
                            let eid = i32::from_be_bytes(p.data[..4].try_into()?);
                            my_id = Some(eid);
                            log(format!("JOINED world (join #{joins}), entity id {eid}"));
                        }
                        id::PLAY_MAP_CHUNK => chunks += 1,
                        id::PLAY_UNLOAD_CHUNK => unloads += 1,
                        id::PLAY_ENTITY_DESTROY => {
                            destroys += 1;
                            let mut r = p.reader();
                            let n = r.varint()?;
                            let ids: Vec<i32> = (0..n).map(|_| r.varint()).collect::<Result<_, _>>()?;
                            if ids.iter().any(|&e| e >= 0x7E00_0000) { log(format!("REMOVE ENTITIES {ids:x?}")); }
                        }
                        id::PLAY_SPAWN_ENTITY => {
                            let mut r = p.reader();
                            let eid = r.varint()?;
                            if eid >= 0x7E00_0000 {
                                r.bytes(16)?;
                                let kind = r.varint()?;
                                let f = |b: &[u8]| f64::from_be_bytes(b.try_into().unwrap());
                                let (x, y, z) = (f(r.bytes(8)?), f(r.bytes(8)?), f(r.bytes(8)?));
                                log(format!("SPAWN entity {eid:#x} type {kind} at {x} {y} {z}"));
                            }
                        }
                        id::PLAY_ENTITY_METADATA => {
                            let eid = p.reader().varint()?;
                            if eid >= 0x7E00_0000 { log(format!("METADATA entity {eid:#x} ({} bytes) {}", p.data.len(), nbt_text(&p.data))); }
                        }
                        id::PLAY_HEAD_ROTATION => {
                            let mut r = p.reader();
                            let eid = r.varint()?;
                            if eid >= 0x7E00_0000 { log(format!("HEAD ROTATION entity {eid:#x} yaw byte {}", r.bytes(1)?[0] as i8)); }
                        }
                        id::PLAY_ENTITY_STATUS => {
                            let eid = i32::from_be_bytes(p.data[..4].try_into()?);
                            if Some(eid) == my_id { self_status += 1 } else { other_status += 1 }
                        }
                        id::PLAY_POSITION => {
                            let tp = p.reader().varint()?;
                            let mut w = Writer::new();
                            w.varint(tp);
                            writer.write(&w.packet(id::PLAY_SB_TELEPORT_CONFIRM)).await?;
                            log(format!("position sync (teleport {tp}) | chunks {chunks}, unloads {unloads}, destroy pkts {destroys}, status for me {self_status}, for others {other_status}"));
                            (chunks, unloads, destroys, self_status, other_status) = (0, 0, 0, 0, 0);
                        }
                        id::PLAY_KEEPALIVE => { writer.write(&reply(id::PLAY_SB_KEEPALIVE)).await?; log("keep-alive answered".into()); }
                        id::PLAY_COMMANDS => {
                            let injected = p.data.windows(20).any(|w| w == b"minecraft:ask_server");
                            log(format!("command tree received ({} bytes), /server injected: {injected}", p.data.len()));
                        }
                        id::PLAY_SUGGESTIONS => {
                            let mut r = p.reader();
                            let (_, start, len, n) = (r.varint()?, r.varint()?, r.varint()?, r.varint()?);
                            let mut names = vec![];
                            for _ in 0..n {
                                names.push(r.string(64)?);
                                if r.bytes(1)?[0] == 1 { break; } // tooltip follows; stop (first is enough)
                            }
                            log(format!("SUGGESTIONS start={start} len={len} count={n} first={names:?}"));
                        }
                        id::PLAY_TEAMS => {
                            let mut r = p.reader();
                            let (team, mode) = (r.string(64)?, r.bytes(1)?[0]);
                            if team.starts_with('~') {
                                let rest = r.remaining();
                                let names: Vec<String> = String::from_utf8_lossy(rest).split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '[' && c != ']').filter(|w| w.len() > 2).map(str::to_owned).collect();
                                log(format!("TEAM {team} mode {mode} words {names:?}"));
                            }
                        }
                        id::PLAY_TITLE_TEXT => log(format!("TITLE: {}", nbt_text(&p.data))),
                        id::PLAY_SUBTITLE => log(format!("SUBTITLE: {}", nbt_text(&p.data))),
                        id::PLAY_ACTION_BAR => log(format!("ACTIONBAR: {}", nbt_text(&p.data))),
                        id::PLAY_ENTITY_SOUND => {
                            let mut r = p.reader();
                            let name = if r.varint()? == 0 { r.string(256)? } else { "<registry id>".into() };
                            log(format!("SOUND: {name}"));
                        }
                        id::PLAY_OPEN_SCREEN => {
                            let mut r = p.reader();
                            let (wid, kind) = (r.varint()?, r.varint()?);
                            log(format!("OPEN SCREEN window {wid} type {kind}: {}", nbt_text(r.remaining())));
                        }
                        id::PLAY_CONTAINER_CONTENT => {
                            let mut r = p.reader();
                            let (wid, state, n) = (r.varint()?, r.varint()?, r.varint()?);
                            if wid != 0 { log(format!("CONTAINER CONTENT window {wid} state {state} slots {n} ({} bytes)", p.data.len())); }
                        }
                        id::PLAY_CONTAINER_CLOSE => log(format!("CONTAINER CLOSE window {}", p.reader().varint()?)),
                        id::PLAY_SYSTEM_CHAT => log(format!("CHAT: {}", nbt_text(&p.data))),
                        id::PLAY_START_CONFIG => {
                            writer.write(&Packet::new(id::PLAY_SB_CONFIG_ACK, vec![])).await?;
                            play = false;
                            log("server asked to reconfigure (switching)".into());
                        }
                        id::PLAY_DISCONNECT => { log(format!("DISCONNECTED: {}", nbt_text(&p.data))); return Ok(()); }
                        _ => {}
                    }
                }
            }
            _ = sleep_until(next), if step < steps.len() => {
                let s = &steps[step];
                step += 1;
                if let Some(secs) = s.strip_prefix("wait:") {
                    next = tokio::time::Instant::now() + Duration::from_secs(secs.parse()?);
                } else if let Some(text) = s.strip_prefix("tab:") {
                    log(format!("> [tab] {text:?}"));
                    let mut w = Writer::new();
                    w.varint(1).string(text);
                    writer.write(&w.packet(id::PLAY_SB_SUGGEST)).await?;
                    next = tokio::time::Instant::now() + Duration::from_secs(1);
                } else if let Some(spec) = s.strip_prefix("click:") {
                    // click:<slot>[:<mode>:<button>] on the proxy menu window (127).
                    let v: Vec<i32> = spec.split(':').map(|x| x.parse()).collect::<Result<_, _>>()?;
                    let (slot, mode, button) = (v[0], v.get(1).copied().unwrap_or(0), v.get(2).copied().unwrap_or(0));
                    log(format!("> click slot {slot} mode {mode} button {button}"));
                    let mut w = Writer::new();
                    w.varint(127).varint(0).bytes(&(slot as i16).to_be_bytes()).bytes(&[button as u8]).varint(mode).varint(0).bytes(&[0]);
                    writer.write(&w.packet(id::PLAY_SB_CONTAINER_CLICK)).await?;
                    next = tokio::time::Instant::now() + Duration::from_secs(1);
                } else if let Some(text) = s.strip_prefix("say:") {
                    log(format!("> say {text:?}"));
                    let mut w = Writer::new();
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as i64;
                    // Unsigned chat (offline-mode bot): no signature, nothing acknowledged.
                    w.string(text).bytes(&now.to_be_bytes()).bytes(&0i64.to_be_bytes()).bool(false).varint(0).bytes(&[0, 0, 0, 0]);
                    writer.write(&w.packet(id::PLAY_SB_CHAT)).await?;
                    next = tokio::time::Instant::now() + Duration::from_secs(1);
                } else if let Some(spec) = s.strip_prefix("move:") {
                    // move:<x>:<y>:<z> (position only, on ground)
                    let v: Vec<f64> = spec.split(':').map(|x| x.parse()).collect::<Result<_, _>>()?;
                    log(format!("> move {v:?}"));
                    let mut w = Writer::new();
                    for c in &v { w.bytes(&c.to_be_bytes()); }
                    w.bytes(&[1]);
                    writer.write(&w.packet(id::PLAY_SB_MOVE_POS)).await?;
                    next = tokio::time::Instant::now() + Duration::from_secs(1);
                } else if let Some(spec) = s.strip_prefix("use:").map(|e| (e, false)).or_else(|| s.strip_prefix("hit:").map(|e| (e, true))) {
                    // use:<entity id> (right click) / hit:<entity id> (left click); ids may be 0x hex
                    let eid = match spec.0.strip_prefix("0x") { Some(h) => i32::from_str_radix(h, 16)?, None => spec.0.parse()? };
                    log(format!("> {} entity {eid:#x}", if spec.1 { "hit" } else { "use" }));
                    let mut w = Writer::new();
                    if spec.1 { w.varint(eid).varint(1).bool(false); } else { w.varint(eid).varint(0).varint(0).bool(false); }
                    writer.write(&w.packet(id::PLAY_SB_INTERACT)).await?;
                    next = tokio::time::Instant::now() + Duration::from_secs(1);
                } else if s == "close" {
                    log("> close menu".into());
                    let mut w = Writer::new();
                    w.varint(127);
                    writer.write(&w.packet(id::PLAY_SB_CONTAINER_CLOSE)).await?;
                    next = tokio::time::Instant::now() + Duration::from_secs(1);
                } else if let Some(cmd) = s.strip_prefix('/') {
                    log(format!("> /{cmd}"));
                    let mut w = Writer::new();
                    w.string(cmd);
                    writer.write(&w.packet(id::PLAY_SB_COMMAND)).await?;
                    next = tokio::time::Instant::now() + Duration::from_secs(1);
                }
            }
            _ = std::future::pending::<()>(), if step >= steps.len() => {}
        }
        if step >= steps.len() && tokio::time::Instant::now() >= next {
            log("script done".into());
            return Ok(());
        }
    }
}
