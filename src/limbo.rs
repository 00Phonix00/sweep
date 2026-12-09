//! Integrated limbo: virtual proxy-hosted server with no backend connection.
//!
//! Holds limbo configuration, captured backend configuration/Login packets (persisted per
//! protocol under `<data dir>/limbo/protocol-<P>.bin`), packet builders for empty chunks,
//! positions, abilities, game events, and startup/recovery backend probing.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::auth::{self, Profile};
use crate::backend::{self, Player};
use crate::codec::Conn;
use crate::commands;
use crate::config::Config;
use crate::protocol::{Packet, Reader, Writer};
use crate::seamless::Dimension;
use crate::versions::{self, Ids, p};

/// Fixed entity id used for players while in limbo (chosen to avoid proxy NPC ids >= 0x7E00_0000).
pub const PROXY_ENTITY_ID: i32 = 1;

/// Default overworld section count (384 blocks / 16).
pub const DEFAULT_SECTIONS: usize = 24;

/// Default keep-alive send interval in limbo.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);

/// Default keep-alive timeout before dropping an unresponsive limbo client.
pub const KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(30);

const CAPTURE_MAGIC: &[u8; 4] = b"SWL1";
const MAX_CAPTURED_PACKETS: usize = 4096;
const MAX_PACKET_BYTES: usize = 16 * 1024 * 1024;
const PROBE_PLAYER_NAME: &str = "SweepLimbo";
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_CLOSE_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_PROBE_DRAIN_PACKETS: usize = 1024;
const MAX_PROBE_DRAIN_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LimboGamemode {
    Survival,
    Creative,
    Adventure,
    #[default]
    Spectator,
}

impl LimboGamemode {
    pub fn id(self) -> u8 {
        match self {
            Self::Survival => 0,
            Self::Creative => 1,
            Self::Adventure => 2,
            Self::Spectator => 3,
        }
    }

    fn abilities_flags(self) -> u8 {
        match self {
            Self::Spectator => 0x07, // invulnerable | flying | allow flying
            Self::Creative => 0x0D,  // invulnerable | allow flying | instant break
            Self::Survival | Self::Adventure => 0x00,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LimboConfig {
    pub enabled: bool,
    pub name: String,
    pub gamemode: LimboGamemode,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
    pub fallback: bool,
    pub join_when_down: bool,
    pub probe: bool,
    pub listed: bool,
    /// Automatically reconnect fallback-limbo players when their backend or a `try` server recovers.
    pub reconnect: bool,
    /// Stagger delay in milliseconds between reconnecting each player on backend recovery.
    pub reconnect_delay_ms: u64,
}

impl Default for LimboConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            name: "limbo".into(),
            gamemode: LimboGamemode::Spectator,
            x: 0.5,
            y: 100.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
            fallback: false,
            join_when_down: false,
            probe: true,
            listed: false,
            reconnect: true,
            reconnect_delay_ms: 250,
        }
    }
}

impl LimboConfig {
    /// Block coordinates converted to chunk column `(chunk_x, chunk_z)`.
    pub fn chunk_coords(&self) -> (i32, i32) {
        ((self.x.floor() as i32) >> 4, (self.z.floor() as i32) >> 4)
    }
}

/// Captured backend configuration packets and Play Login payload for one protocol.
#[derive(Debug, Clone)]
pub struct Capture {
    pub protocol: i32,
    pub config_packets: Vec<Packet>,
    pub login_packet: Vec<u8>,
    pub dimension_heights: HashMap<Vec<u8>, usize>,
}

impl Capture {
    pub fn new(protocol: i32, config_packets: Vec<Packet>, login_packet: Vec<u8>) -> Self {
        let dimension_heights = parse_dimension_heights(protocol, &config_packets);
        Self {
            protocol,
            config_packets,
            login_packet,
            dimension_heights,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(CAPTURE_MAGIC);
        out.extend_from_slice(&self.protocol.to_be_bytes());
        out.extend_from_slice(&(self.config_packets.len() as u32).to_be_bytes());
        for pk in &self.config_packets {
            out.extend_from_slice(&pk.id.to_be_bytes());
            out.extend_from_slice(&(pk.data.len() as u32).to_be_bytes());
            out.extend_from_slice(&pk.data);
        }
        out.extend_from_slice(&(self.login_packet.len() as u32).to_be_bytes());
        out.extend_from_slice(&self.login_packet);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut cur = bytes;
        let magic = take_slice(&mut cur, 4)?;
        ensure!(magic == CAPTURE_MAGIC, "invalid limbo capture magic");
        let protocol = take_i32(&mut cur)?;
        ensure!(
            versions::ids(protocol).is_some(),
            "unsupported protocol {protocol} in limbo capture"
        );
        let cfg_count = take_u32(&mut cur)? as usize;
        ensure!(
            cfg_count <= MAX_CAPTURED_PACKETS,
            "too many packets in limbo capture"
        );
        let mut config_packets = Vec::with_capacity(cfg_count);
        for _ in 0..cfg_count {
            let id = take_i32(&mut cur)?;
            let len = take_u32(&mut cur)? as usize;
            ensure!(len <= MAX_PACKET_BYTES, "limbo capture packet too large");
            let data = take_slice(&mut cur, len)?.to_vec();
            config_packets.push(Packet::new(id, data));
        }
        let login_len = take_u32(&mut cur)? as usize;
        ensure!(
            login_len <= MAX_PACKET_BYTES,
            "limbo login packet too large"
        );
        let login_packet = take_slice(&mut cur, login_len)?.to_vec();
        ensure!(cur.is_empty(), "trailing bytes in limbo capture");
        Ok(Self::new(protocol, config_packets, login_packet))
    }
}

fn take_slice<'a>(cur: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    ensure!(cur.len() >= n, "unexpected EOF in limbo capture");
    let (head, tail) = cur.split_at(n);
    *cur = tail;
    Ok(head)
}

fn take_i32(cur: &mut &[u8]) -> Result<i32> {
    Ok(i32::from_be_bytes(take_slice(cur, 4)?.try_into()?))
}

fn take_u32(cur: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_be_bytes(take_slice(cur, 4)?.try_into()?))
}

/// Thread-safe in-memory store for captured protocol registries and probe deduplication.
#[derive(Default)]
pub struct CaptureStore {
    captures: Mutex<HashMap<i32, Arc<Capture>>>,
    probing: Mutex<HashSet<String>>,
    save_seq: AtomicU64,
}

impl CaptureStore {
    pub fn load_from_dir(&self, dir: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut loaded = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some(proto_str) = name
                .strip_prefix("protocol-")
                .and_then(|s| s.strip_suffix(".bin"))
            else {
                continue;
            };
            let Ok(expected_proto) = proto_str.parse::<i32>() else {
                continue;
            };
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) => {
                    tracing::debug!("failed to read {}: {e}", path.display());
                    continue;
                }
            };
            match Capture::decode(&bytes) {
                Ok(cap) if cap.protocol == expected_proto => {
                    loaded.push(cap);
                }
                Ok(cap) => {
                    tracing::debug!(
                        "ignoring {}: header protocol {} != filename {}",
                        path.display(),
                        cap.protocol,
                        expected_proto
                    );
                }
                Err(e) => {
                    tracing::debug!("ignoring invalid capture {}: {e:#}", path.display());
                }
            }
        }
        if !loaded.is_empty() {
            let mut map = self.captures.lock().unwrap();
            for cap in loaded {
                map.insert(cap.protocol, Arc::new(cap));
            }
        }
    }

    pub fn get(&self, protocol: i32) -> Option<Arc<Capture>> {
        self.captures.lock().unwrap().get(&protocol).cloned()
    }

    pub fn has(&self, protocol: i32) -> bool {
        self.captures.lock().unwrap().contains_key(&protocol)
    }

    pub fn insert(&self, capture: Capture) -> Arc<Capture> {
        let arc = Arc::new(capture);
        self.captures
            .lock()
            .unwrap()
            .insert(arc.protocol, Arc::clone(&arc));
        arc
    }

    pub async fn save_to_dir(&self, dir: &Path, capture: &Capture) -> Result<()> {
        tokio::fs::create_dir_all(dir)
            .await
            .with_context(|| format!("creating {}", dir.display()))?;
        let seq = self.save_seq.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!("protocol-{}.{seq}.tmp", capture.protocol));
        let final_path = dir.join(format!("protocol-{}.bin", capture.protocol));
        let encoded = capture.encode();
        tokio::fs::write(&tmp, encoded)
            .await
            .with_context(|| format!("writing {}", tmp.display()))?;
        if let Err(e) = tokio::fs::rename(&tmp, &final_path).await {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e).with_context(|| format!("renaming to {}", final_path.display()));
        }
        Ok(())
    }

    pub fn try_begin_probe<'a>(&'a self, server: &str) -> Option<ProbeGuard<'a>> {
        let mut probing = self.probing.lock().unwrap();
        if !probing.insert(server.to_string()) {
            return None;
        }
        Some(ProbeGuard {
            store: self,
            server: server.to_string(),
        })
    }
}

pub struct ProbeGuard<'a> {
    store: &'a CaptureStore,
    server: String,
}

impl Drop for ProbeGuard<'_> {
    fn drop(&mut self) {
        self.store.probing.lock().unwrap().remove(&self.server);
    }
}

/// Returns `true` if `packet_id` is one of the clientbound configuration packets captured for limbo.
pub fn is_captured_config_packet(ids: &Ids, packet_id: i32) -> bool {
    packet_id == ids.cfg_cb_feature_flags
        || Some(packet_id) == ids.cfg_cb_known_packs
        || packet_id == ids.cfg_cb_registry
        || packet_id == ids.cfg_cb_tags
}

/// Determines the chunk section count for `dimension` using extracted dimension heights,
/// falling back to known vanilla heights or 24 (overworld).
pub fn section_count_for(
    heights: &HashMap<Vec<u8>, usize>,
    dimension: Option<&Dimension>,
) -> usize {
    let Some(dim) = dimension else {
        return DEFAULT_SECTIONS;
    };
    if let Some(&sections) = heights.get(&dim.kind) {
        return sections;
    }
    default_sections_for_name(&dim.name)
}

fn default_sections_for_name(name: &str) -> usize {
    match name {
        "minecraft:the_nether" | "minecraft:the_end" => 16,
        _ => DEFAULT_SECTIONS,
    }
}

/// Extracts `(dimension.kind -> section_count)` from captured `registry_data` packets.
pub fn parse_dimension_heights(protocol: i32, cfg_packets: &[Packet]) -> HashMap<Vec<u8>, usize> {
    let Some(ids) = versions::ids(protocol) else {
        return HashMap::new();
    };
    let mut heights = HashMap::new();
    for pk in cfg_packets {
        if pk.id != ids.cfg_cb_registry {
            continue;
        }
        if protocol < p::V1_20_5 {
            let _ = parse_legacy_registry_heights(&pk.data, &mut heights);
        } else {
            let _ = parse_modern_registry_heights(&pk.data, &mut heights);
        }
    }
    heights
}

fn parse_legacy_registry_heights(data: &[u8], out: &mut HashMap<Vec<u8>, usize>) -> Result<()> {
    let mut r = Reader::new(data);
    let root_tag = r.bytes(1)?[0];
    ensure!(root_tag == 0x0A, "expected NBT compound");
    loop {
        let tag = r.bytes(1)?[0];
        if tag == 0 {
            break;
        }
        let key = read_nbt_str(&mut r)?;
        if key == "minecraft:dimension_type" && tag == 0x0A {
            parse_legacy_dim_type_compound(&mut r, out)?;
        } else {
            skip_nbt_payload(&mut r, tag, 1)?;
        }
    }
    Ok(())
}

fn parse_legacy_dim_type_compound(
    r: &mut Reader<'_>,
    out: &mut HashMap<Vec<u8>, usize>,
) -> Result<()> {
    loop {
        let tag = r.bytes(1)?[0];
        if tag == 0 {
            break;
        }
        let key = read_nbt_str(r)?;
        if key == "value" && tag == 0x09 {
            let elem_tag = r.bytes(1)?[0];
            let count = r.i32()?.max(0);
            for _ in 0..count {
                if elem_tag == 0x0A {
                    parse_legacy_dim_entry(r, out)?;
                } else {
                    skip_nbt_payload(r, elem_tag, 2)?;
                }
            }
        } else {
            skip_nbt_payload(r, tag, 2)?;
        }
    }
    Ok(())
}

fn parse_legacy_dim_entry(r: &mut Reader<'_>, out: &mut HashMap<Vec<u8>, usize>) -> Result<()> {
    let mut name: Option<String> = None;
    let mut height: Option<i32> = None;
    loop {
        let tag = r.bytes(1)?[0];
        if tag == 0 {
            break;
        }
        let key = read_nbt_str(r)?;
        match (key.as_str(), tag) {
            ("name", 0x08) => name = Some(read_nbt_str(r)?),
            ("element", 0x0A) => height = read_height_from_compound(r)?,
            _ => skip_nbt_payload(r, tag, 3)?,
        }
    }
    if let (Some(name), Some(h)) = (name, height)
        && h > 0
    {
        let mut w = Writer::new();
        w.string(&name);
        out.insert(w.0, (h as usize).div_ceil(16));
    }
    Ok(())
}

fn parse_modern_registry_heights(data: &[u8], out: &mut HashMap<Vec<u8>, usize>) -> Result<()> {
    let mut r = Reader::new(data);
    let registry_id = r.string(32767)?;
    if registry_id != "minecraft:dimension_type" {
        return Ok(());
    }
    let count = r.varint()?.max(0);
    for idx in 0..count {
        let key = r.string(32767)?;
        let has_data = r.bool()?;
        let sections = if has_data {
            let tag = r.bytes(1)?[0];
            if tag == 0x0A {
                read_height_from_compound(&mut r)?
                    .filter(|&h| h > 0)
                    .map(|h| (h as usize).div_ceil(16))
                    .unwrap_or_else(|| default_sections_for_name(&key))
            } else {
                skip_nbt_payload(&mut r, tag, 1)?;
                default_sections_for_name(&key)
            }
        } else {
            default_sections_for_name(&key)
        };
        let mut w = Writer::new();
        w.varint(idx);
        out.insert(w.0, sections);
    }
    Ok(())
}

fn read_height_from_compound(r: &mut Reader<'_>) -> Result<Option<i32>> {
    let mut height = None;
    loop {
        let tag = r.bytes(1)?[0];
        if tag == 0 {
            break;
        }
        let key = read_nbt_str(r)?;
        if key == "height" && tag == 0x03 {
            height = Some(r.i32()?);
        } else {
            skip_nbt_payload(r, tag, 4)?;
        }
    }
    Ok(height)
}

fn read_nbt_str(r: &mut Reader<'_>) -> Result<String> {
    let len = r.u16()? as usize;
    Ok(String::from_utf8_lossy(r.bytes(len)?).into_owned())
}

fn skip_nbt_payload(r: &mut Reader<'_>, tag: u8, depth: usize) -> Result<()> {
    ensure!(depth <= 64, "NBT too deep");
    match tag {
        0 => {}
        1 => drop(r.bytes(1)?),
        2 => drop(r.bytes(2)?),
        3 | 5 => drop(r.bytes(4)?),
        4 | 6 => drop(r.bytes(8)?),
        7 => {
            let n = r.i32()?;
            ensure!(n >= 0, "negative NBT length");
            r.bytes(n as usize)?;
        }
        8 => {
            let n = r.u16()? as usize;
            r.bytes(n)?;
        }
        9 => {
            let elem = r.bytes(1)?[0];
            let n = r.i32()?;
            ensure!(n >= 0, "negative NBT length");
            for _ in 0..n {
                skip_nbt_payload(r, elem, depth + 1)?;
            }
        }
        10 => loop {
            let t = r.bytes(1)?[0];
            if t == 0 {
                break;
            }
            let n = r.u16()? as usize;
            r.bytes(n)?;
            skip_nbt_payload(r, t, depth + 1)?;
        },
        11 => {
            let n = r.i32()?;
            ensure!(n >= 0, "negative NBT length");
            r.bytes(n as usize * 4)?;
        }
        12 => {
            let n = r.i32()?;
            ensure!(n >= 0, "negative NBT length");
            r.bytes(n as usize * 8)?;
        }
        t => bail!("unknown NBT tag {t}"),
    }
    Ok(())
}

/// Rewrites a captured Play `login` payload: sets `entity_id`, clears `is_hardcore`, and sets
/// `game_mode`, keeping dimension/registry and remaining fields verbatim.
pub fn rewrite_login_packet(
    ids: &Ids,
    protocol: i32,
    captured_login: &[u8],
    entity_id: i32,
    gamemode: LimboGamemode,
) -> Result<Packet> {
    let mut r = Reader::new(captured_login);
    let _old_entity_id = r.i32()?;
    let _old_hardcore = r.bool()?;
    let mid_start = r.remaining();
    for _ in 0..r.varint()? {
        r.string(32767)?; // dimension names
    }
    r.varint()?; // max players
    r.varint()?; // view distance
    r.varint()?; // simulation distance
    r.bool()?; // reduced debug info
    r.bool()?; // enable respawn screen
    r.bool()?; // do limited crafting
    // Skip dimension kind + name and hashed seed to locate game_mode.
    if protocol >= p::V1_20_5 {
        r.varint()?;
    } else {
        r.string(32767)?;
    }
    r.string(32767)?;
    r.i64()?; // hashed seed
    let mid_len = mid_start.len() - r.remaining().len();
    if protocol >= p::V26_3 {
        let _old_gamemode = r.varint()?;
    } else {
        let _old_gamemode = r.bytes(1)?[0];
    }
    let tail = r.remaining();

    let mut out = Vec::with_capacity(captured_login.len());
    out.extend_from_slice(&entity_id.to_be_bytes());
    out.push(0); // is_hardcore = false
    out.extend_from_slice(&mid_start[..mid_len]);
    if protocol >= p::V26_3 {
        let mut gm = Writer::new();
        gm.varint(i32::from(gamemode.id()));
        out.extend_from_slice(&gm.0);
    } else {
        out.push(gamemode.id());
    }
    out.extend_from_slice(tail);
    Ok(Packet::new(ids.play_cb_login, out))
}

pub fn game_mode_packet(ids: &Ids, gamemode: LimboGamemode) -> Packet {
    let mut w = Writer::new();
    w.bytes(&[3u8]).bytes(&(gamemode.id() as f32).to_be_bytes());
    w.packet(ids.play_cb_game_state_change)
}

pub fn start_waiting_for_chunks_packet(ids: &Ids, protocol: i32) -> Option<Packet> {
    (protocol >= p::V1_20_3).then(|| {
        let mut w = Writer::new();
        w.bytes(&[13u8]).bytes(&0.0f32.to_be_bytes());
        w.packet(ids.play_cb_game_state_change)
    })
}

pub fn update_view_position_packet(ids: &Ids, chunk_x: i32, chunk_z: i32) -> Packet {
    let mut w = Writer::new();
    w.varint(chunk_x).varint(chunk_z);
    w.packet(ids.play_cb_update_view_position)
}

/// Builds a `Chunk Data and Update Light` packet containing `sections` all-air sections.
pub fn empty_chunk_packet(
    ids: &Ids,
    protocol: i32,
    chunk_x: i32,
    chunk_z: i32,
    sections: usize,
) -> Packet {
    let mut data = Vec::with_capacity(sections * 8);
    for _ in 0..sections {
        // non-air block count = 0
        data.extend_from_slice(&0i16.to_be_bytes());
        // 26.1+ (775+) LevelChunkSection.write serializes fluidCount (short) after nonEmptyBlockCount.
        if protocol >= p::V26_1 {
            data.extend_from_slice(&0i16.to_be_bytes());
        }
        // block states: single-valued palette (bits=0, value=0 air)
        data.push(0);
        data.push(0);
        if protocol < p::V1_21_5 {
            data.push(0); // empty data array length
        }
        // biomes: single-valued palette (bits=0, value=0)
        data.push(0);
        data.push(0);
        if protocol < p::V1_21_5 {
            data.push(0); // empty data array length
        }
    }

    let mut w = Writer::new();
    w.bytes(&chunk_x.to_be_bytes())
        .bytes(&chunk_z.to_be_bytes());
    if protocol < p::V1_21_5 {
        w.bytes(&[0x0A, 0x00]); // empty NBT compound
    } else {
        w.varint(0); // empty heightmaps array
    }
    w.byte_array(&data);
    w.varint(0); // block entities
    // Light data: 4 empty BitSets + 0 sky arrays + 0 block arrays.
    w.varint(0)
        .varint(0)
        .varint(0)
        .varint(0)
        .varint(0)
        .varint(0);
    w.packet(ids.play_cb_map_chunk)
}

pub fn position_packet(ids: &Ids, protocol: i32, cfg: &LimboConfig, teleport_id: i32) -> Packet {
    let mut w = Writer::new();
    if protocol < p::V1_21_2 {
        w.bytes(&cfg.x.to_be_bytes())
            .bytes(&cfg.y.to_be_bytes())
            .bytes(&cfg.z.to_be_bytes())
            .bytes(&cfg.yaw.to_be_bytes())
            .bytes(&cfg.pitch.to_be_bytes())
            .bytes(&[0u8])
            .varint(teleport_id);
    } else {
        w.varint(teleport_id)
            .bytes(&cfg.x.to_be_bytes())
            .bytes(&cfg.y.to_be_bytes())
            .bytes(&cfg.z.to_be_bytes())
            .bytes(&0.0f64.to_be_bytes())
            .bytes(&0.0f64.to_be_bytes())
            .bytes(&0.0f64.to_be_bytes())
            .bytes(&cfg.yaw.to_be_bytes())
            .bytes(&cfg.pitch.to_be_bytes())
            .bytes(&0u32.to_be_bytes());
    }
    w.packet(ids.play_cb_position)
}

pub fn abilities_packet(ids: &Ids, gamemode: LimboGamemode) -> Packet {
    let mut w = Writer::new();
    w.bytes(&[gamemode.abilities_flags()])
        .bytes(&0.05f32.to_be_bytes())
        .bytes(&0.1f32.to_be_bytes());
    w.packet(ids.play_cb_abilities)
}

pub fn empty_command_tree() -> Vec<u8> {
    let mut w = Writer::new();
    w.varint(1).bytes(&[0x00]).varint(0).varint(0);
    w.0
}

pub fn commands_packet(ids: &Ids, cmds: &[String]) -> Packet {
    let empty = empty_command_tree();
    let data = commands::inject_commands(&empty, cmds).unwrap_or(empty);
    Packet::new(ids.play_cb_commands, data)
}

/// Builds the play packets that initialize the player's limbo world after login / world clear.
pub fn enter_play_packets(
    ids: &Ids,
    protocol: i32,
    cfg: &LimboConfig,
    sections: usize,
    teleport_id: i32,
    cmds: &[String],
) -> Vec<Packet> {
    let (cx, cz) = cfg.chunk_coords();
    let mut pkts = Vec::with_capacity(7);
    pkts.push(game_mode_packet(ids, cfg.gamemode));
    pkts.push(update_view_position_packet(ids, cx, cz));
    pkts.push(empty_chunk_packet(ids, protocol, cx, cz, sections));
    if let Some(wait) = start_waiting_for_chunks_packet(ids, protocol) {
        pkts.push(wait);
    }
    pkts.push(position_packet(ids, protocol, cfg, teleport_id));
    pkts.push(abilities_packet(ids, cfg.gamemode));
    pkts.push(commands_packet(ids, cmds));
    pkts
}

/// Pings `addr` to discover its Minecraft protocol version.
async fn ping_protocol(addr: &str) -> Result<i32> {
    timeout(PROBE_TIMEOUT, async {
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
        ensure!(p.id == 0x00, "unexpected status packet 0x{:02X}", p.id);
        let json: serde_json::Value = serde_json::from_str(&p.reader().string(32767)?)?;
        let proto = json["version"]["protocol"]
            .as_i64()
            .context("missing version.protocol")?;
        Ok(proto as i32)
    })
    .await
    .map_err(|_| anyhow::anyhow!("probe ping timed out"))?
}

fn default_client_info(protocol: i32) -> Vec<u8> {
    let mut w = Writer::new();
    w.string("en_US")
        .bytes(&[8u8]) // view distance
        .varint(0) // chat mode: enabled
        .bool(true) // chat colors
        .bytes(&[0x7Fu8]) // displayed skin parts
        .varint(1) // main hand: right
        .bool(false) // text filtering
        .bool(true); // allow server listings
    if protocol >= p::V1_21_2 {
        w.varint(0); // particle status: all
    }
    w.0
}

/// Connects to `addr` as fake player `SweepLimbo`, captures configuration packets and Play Login
/// if no capture exists for its protocol yet, persists to `limbo_dir`, and disconnects politely.
pub async fn probe_backend(
    cfg: &Config,
    store: &CaptureStore,
    limbo_dir: &Path,
    name: &str,
    addr: &str,
) {
    let Some(_guard) = store.try_begin_probe(name) else {
        return;
    };
    if let Err(e) = probe_backend_inner(cfg, store, limbo_dir, addr).await {
        tracing::debug!("limbo probe for {name} ({addr}) failed: {e:#}");
    }
}

async fn probe_backend_inner(
    cfg: &Config,
    store: &CaptureStore,
    limbo_dir: &Path,
    addr: &str,
) -> Result<()> {
    let protocol = ping_protocol(addr).await?;
    let Some(ids) = versions::ids(protocol) else {
        bail!("unsupported protocol {protocol}");
    };
    if store.has(protocol) {
        return Ok(());
    }

    let player = Player {
        profile: Profile {
            uuid: auth::offline_uuid(PROBE_PLAYER_NAME),
            name: PROBE_PLAYER_NAME.to_string(),
            properties: Vec::new(),
        },
        addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        protocol,
        floodgate: None,
    };
    let mut conn = backend::connect(cfg, addr, &player).await?;

    let mut cfg_packets = Vec::new();
    let cap = timeout(PROBE_TIMEOUT, async {
        conn.send(&Packet::new(
            ids.cfg_sb_client_info,
            default_client_info(protocol),
        ))
        .await?;
        loop {
            let p = conn.read().await?;
            if p.id == ids.cfg_cb_keepalive {
                conn.send(&Packet::new(ids.cfg_sb_keepalive, p.data))
                    .await?;
            } else if p.id == ids.cfg_cb_ping {
                conn.send(&Packet::new(ids.cfg_sb_pong, p.data)).await?;
            } else if Some(p.id) == ids.cfg_cb_cookie_request {
                let key = p.reader().string(32767)?;
                let mut resp = Writer::new();
                resp.string(&key).bool(false);
                conn.send(&resp.packet(ids.cfg_sb_cookie_response.unwrap()))
                    .await?;
            } else if Some(p.id) == ids.cfg_cb_known_packs {
                ensure!(
                    cfg_packets.len() < MAX_CAPTURED_PACKETS,
                    "too many config packets during probe"
                );
                cfg_packets.push(p);
                let mut resp = Writer::new();
                resp.varint(0);
                conn.send(&resp.packet(ids.cfg_sb_known_packs.unwrap()))
                    .await?;
            } else if is_captured_config_packet(&ids, p.id) {
                ensure!(
                    cfg_packets.len() < MAX_CAPTURED_PACKETS,
                    "too many config packets during probe"
                );
                cfg_packets.push(p);
            } else if p.id == ids.cfg_cb_finish {
                conn.send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
                    .await?;
                break;
            } else if p.id == ids.cfg_cb_disconnect {
                bail!("backend disconnected probe during configuration");
            }
        }

        loop {
            let p = conn.read().await?;
            if p.id == ids.play_cb_keepalive {
                conn.send(&Packet::new(ids.play_sb_keepalive, p.data))
                    .await?;
            } else if p.id == ids.play_cb_login {
                return Ok(Capture::new(protocol, cfg_packets, p.data));
            } else if p.id == ids.play_cb_disconnect {
                bail!("backend disconnected probe before play login");
            }
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("probe timed out"))??;

    store.insert(cap.clone());
    close_politely(conn).await;
    if let Err(e) = store.save_to_dir(limbo_dir, &cap).await {
        tracing::debug!("failed to persist limbo capture for {protocol}: {e:#}");
    }
    Ok(())
}

/// Half-closes the write side (`TCP FIN`) and drains in-flight packets briefly until the
/// peer closes its side, preventing a `TCP RST` caused by closing a socket with unread bytes
/// in its receive buffer.
async fn close_politely(conn: Conn) {
    close_politely_with(conn, PROBE_CLOSE_TIMEOUT).await;
}

async fn close_politely_with(conn: Conn, drain_timeout: Duration) {
    let Conn { mut reader, writer } = conn;
    // Dropping Tokio's OwnedWriteHalf calls shutdown(Shutdown::Write) and sends a clean FIN.
    drop(writer);
    let _ = timeout(drain_timeout, async {
        let mut packets = 0usize;
        let mut bytes = 0usize;
        while packets < MAX_PROBE_DRAIN_PACKETS && bytes < MAX_PROBE_DRAIN_BYTES {
            match reader.read_raw().await {
                Ok(Some(raw)) => {
                    packets += 1;
                    bytes = bytes.saturating_add(raw.payload_len);
                }
                Ok(None) | Err(_) => break,
            }
        }
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seamless;

    #[test]
    fn capture_roundtrip_encode_decode() {
        let cap = Capture::new(
            767,
            vec![
                Packet::new(0x0C, vec![1, 2, 3]),
                Packet::new(0x07, vec![4, 5]),
                Packet::new(0x0D, vec![6]),
            ],
            vec![10, 20, 30, 40],
        );
        let bytes = cap.encode();
        let decoded = Capture::decode(&bytes).unwrap();
        assert_eq!(decoded.protocol, 767);
        assert_eq!(decoded.config_packets.len(), 3);
        assert_eq!(decoded.config_packets[0].id, 0x0C);
        assert_eq!(decoded.config_packets[0].data, vec![1, 2, 3]);
        assert_eq!(decoded.login_packet, vec![10, 20, 30, 40]);
    }

    #[test]
    fn empty_chunk_layout_differs_across_770_boundary() {
        let ids_769 = versions::ids(769).unwrap();
        let p_769 = empty_chunk_packet(&ids_769, 769, 1, -2, 24);
        assert_eq!(p_769.id, ids_769.play_cb_map_chunk);
        let mut r = p_769.reader();
        assert_eq!(r.i32().unwrap(), 1);
        assert_eq!(r.i32().unwrap(), -2);
        // NBT empty compound 0x0A 0x00
        assert_eq!(r.bytes(2).unwrap(), &[0x0A, 0x00]);
        let chunk_data = r.byte_array(1024 * 1024).unwrap();
        // 24 sections * (2 bytes block count + 3 bytes block palette + 3 bytes biome palette) = 24 * 8 = 192
        assert_eq!(chunk_data.len(), 24 * 8);
        assert_eq!(r.varint().unwrap(), 0); // block entities
        for _ in 0..6 {
            assert_eq!(r.varint().unwrap(), 0);
        }
        assert!(r.remaining().is_empty());

        let ids_770 = versions::ids(770).unwrap();
        let p_770 = empty_chunk_packet(&ids_770, 770, 1, -2, 16);
        assert_eq!(p_770.id, ids_770.play_cb_map_chunk);
        let mut r = p_770.reader();
        assert_eq!(r.i32().unwrap(), 1);
        assert_eq!(r.i32().unwrap(), -2);
        assert_eq!(r.varint().unwrap(), 0); // empty heightmaps array
        let chunk_data = r.byte_array(1024 * 1024).unwrap();
        // 16 sections * (2 + 2 + 2) = 96
        assert_eq!(chunk_data.len(), 16 * 6);
        assert_eq!(r.varint().unwrap(), 0);
        for _ in 0..6 {
            assert_eq!(r.varint().unwrap(), 0);
        }
        assert!(r.remaining().is_empty());

        // 26.1+ (775..=777) includes 2-byte fluidCount short after nonEmptyBlockCount.
        for proto in [p::V26_1, p::V26_2, p::V26_3] {
            let ids_p = versions::ids(proto).unwrap();
            let pkt = empty_chunk_packet(&ids_p, proto, 1, -2, 24);
            assert_eq!(pkt.id, ids_p.play_cb_map_chunk);
            let mut r = pkt.reader();
            assert_eq!(r.i32().unwrap(), 1);
            assert_eq!(r.i32().unwrap(), -2);
            assert_eq!(r.varint().unwrap(), 0); // empty heightmaps array
            let chunk_data = r.byte_array(1024 * 1024).unwrap();
            // 24 sections * (2 nonEmptyBlockCount + 2 fluidCount + 2 block palette + 2 biome palette) = 24 * 8
            assert_eq!(chunk_data.len(), 24 * 8, "proto {proto}");
            assert_eq!(r.varint().unwrap(), 0);
            for _ in 0..6 {
                assert_eq!(r.varint().unwrap(), 0);
            }
            assert!(r.remaining().is_empty());
        }
    }

    #[test]
    fn empty_chunk_parses_with_anticheat_world_for_all_protocols() {
        use crate::anticheat::world::World;

        for proto in versions::MIN_PROTOCOL..=versions::MAX_PROTOCOL {
            let ids_p = versions::ids(proto).unwrap();
            let pkt = empty_chunk_packet(&ids_p, proto, 2, -3, 24);
            let mut world = World::new(proto);
            assert!(world.is_supported(), "proto {proto}");
            world.on_login(None, None);
            world.on_chunk_data(&pkt.data);
            assert_eq!(
                world.chunk_count(),
                1,
                "limbo empty_chunk_packet failed to parse for proto {proto}"
            );
            assert_eq!(
                world.solid_below(2.0 * 16.0 + 5.5, 64.0, -3.0 * 16.0 + 7.5, 0.3),
                Some(false),
                "expected empty air chunk at (37, 64, -41) for proto {proto}"
            );
        }
    }

    #[test]
    fn position_packet_handles_768_layout_change() {
        let cfg = LimboConfig {
            x: 1.5,
            y: 64.0,
            z: -2.5,
            yaw: 90.0,
            pitch: -15.0,
            ..Default::default()
        };
        let ids_767 = versions::ids(767).unwrap();
        let p_767 = position_packet(&ids_767, 767, &cfg, 7);
        assert_eq!(p_767.data.len(), 8 * 3 + 4 * 2 + 1 + 1);

        let ids_768 = versions::ids(768).unwrap();
        let p_768 = position_packet(&ids_768, 768, &cfg, 7);
        let mut r = p_768.reader();
        assert_eq!(r.varint().unwrap(), 7);
        assert_eq!(r.bytes(8 * 6 + 4 * 2 + 4).unwrap().len(), 60);
        assert!(r.remaining().is_empty());
    }

    #[test]
    fn rewrites_login_packet_for_legacy_and_modern() {
        // 767 (modern SpawnInfo)
        let mut w = Writer::new();
        w.bytes(&99i32.to_be_bytes())
            .bool(true) // hardcore
            .varint(1)
            .string("minecraft:overworld")
            .varint(20)
            .varint(10)
            .varint(8)
            .bool(false)
            .bool(true)
            .bool(false)
            .varint(0)
            .string("minecraft:overworld")
            .bytes(&42i64.to_be_bytes())
            .bytes(&[0u8]) // survival
            .bytes(&[255u8, 0, 0, 0]); // trailing fields
        let ids_767 = versions::ids(767).unwrap();
        let rewritten =
            rewrite_login_packet(&ids_767, 767, &w.0, 1, LimboGamemode::Spectator).unwrap();
        assert_eq!(rewritten.id, ids_767.play_cb_login);
        let parsed = seamless::parse_login(&rewritten.data, 767).unwrap();
        assert_eq!(parsed.entity_id, 1);
        assert_eq!(parsed.game_mode, 3);
        assert_eq!(rewritten.data[4], 0); // hardcore cleared
        assert!(rewritten.data.ends_with(&[255u8, 0, 0, 0]));
    }

    #[test]
    fn extracts_dimension_heights_from_modern_registry() {
        let mut w = Writer::new();
        w.string("minecraft:dimension_type").varint(2);
        // Entry 0: custom overworld with height 512 (32 sections)
        w.string("minecraft:overworld").bool(true);
        w.bytes(&[0x0A, 0x03]) // compound -> TAG_Int
            .u16(6)
            .bytes(b"height")
            .bytes(&512i32.to_be_bytes())
            .bytes(&[0x00]); // end compound
        // Entry 1: builtin nether (has_data = false) -> 16 sections
        w.string("minecraft:the_nether").bool(false);

        let ids = versions::ids(767).unwrap();
        let heights = parse_dimension_heights(767, &[w.packet(ids.cfg_cb_registry)]);
        assert_eq!(heights.get(&vec![0]).copied(), Some(32));
        assert_eq!(heights.get(&vec![1]).copied(), Some(16));
    }

    #[tokio::test]
    async fn close_politely_avoids_rst_with_unread_packets() {
        let mut listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        for _ in 0..10 {
            let server_task = tokio::spawn(async move {
                let (s, _) = listener.accept().await.unwrap();
                let mut srv = Conn::new(s);
                for i in 0..8u8 {
                    srv.send(&Packet::new(i32::from(i), vec![i; 512]))
                        .await
                        .unwrap();
                }
                let eof = srv.reader.read().await.unwrap();
                assert!(eof.is_none(), "expected clean EOF, not a packet");
                listener
            });

            let mut cli = Conn::new(TcpStream::connect(addr).await.unwrap());
            let first = cli.read().await.unwrap();
            assert_eq!(first.id, 0);
            close_politely(cli).await;
            listener = server_task.await.unwrap();
        }
    }

    #[tokio::test]
    async fn close_politely_is_bounded_when_peer_keeps_writing() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let mut srv = Conn::new(s);
            for _ in 0..(MAX_PROBE_DRAIN_PACKETS + 16) {
                if srv.send(&Packet::new(0x01, vec![0u8; 32])).await.is_err() {
                    break;
                }
            }
            // Hold the socket open without closing until dropped by the test.
            srv
        });

        let cli = Conn::new(TcpStream::connect(addr).await.unwrap());
        // Should hit MAX_PROBE_DRAIN_PACKETS and return immediately without waiting for timeout.
        timeout(
            Duration::from_secs(2),
            close_politely_with(cli, Duration::from_secs(30)),
        )
        .await
        .expect("close_politely must stop at packet cap");
        let _srv = server_task.await.unwrap();
    }

    #[tokio::test]
    async fn close_politely_respects_drain_timeout() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            // Never close or send anything.
            s
        });

        let cli = Conn::new(TcpStream::connect(addr).await.unwrap());
        timeout(
            Duration::from_secs(2),
            close_politely_with(cli, Duration::ZERO),
        )
        .await
        .expect("close_politely must honor drain_timeout");
        let _srv = server_task.await.unwrap();
    }
}
