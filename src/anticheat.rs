//! Integrated, lightweight proxy-level anti-cheat.
//!
//! Inspects player movement, combat, and server state packets in Play to detect
//! blatant anomalies (`bad_packets`, `fly`, `nofall`, `speed`, `clicktp`, `blink`,
//! `timer`, `highjump`, `step`, `spider`, `reach`, `killaura`, `hitboxes`) with
//! zero overhead when disabled, bypassed, or skipped for Bedrock players.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use serde::Deserialize;

use crate::protocol::{Packet, Reader, Writer};
use crate::versions::p;

const MAX_COORD: f64 = 3.0e7;
const JOIN_GRACE: Duration = Duration::from_secs(3);
const TELEPORT_GRACE: Duration = Duration::from_secs(2);
const VELOCITY_GRACE: Duration = Duration::from_secs(2);
const TIMER_TICK_MS: f64 = 50.0;
const TIMER_DRIFT_MS: f64 = 120.0;
const TIMER_THRESHOLD_MS: f64 = 120.0;
const MAX_PENDING_SETBACKS: usize = 32;
const MAX_TRACKED_ENTITIES: usize = 2048;
const ENTITY_POS_HISTORY: usize = 4;
const KILLAURA_WINDOW: Duration = Duration::from_millis(100);
const MAX_RECENT_ATTACKS: usize = 32;

/// Starting teleport ID for Sweep-synthesized anti-cheat setback packets.
pub const SETBACK_TELEPORT_ID_BASE: i32 = 0x4000_0000;

/// `[anticheat]` in `sweep.toml`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AntiCheatConfig {
    /// Enable proxy-level anti-cheat checks (default `false`).
    pub enabled: bool,
    /// Action on violation threshold: `"alert"` (default) or `"kick"`.
    pub action: String,
    /// Rubberband players to their last valid position and drop cheated movement packets (default `true`).
    pub setback: bool,
    /// Kick reason when `action = "kick"` and `vl >= vl_kick`. Supports `&` color codes and `<check>`.
    pub kick_message: String,
    /// Violation level threshold before kicking when `action = "kick"`.
    pub vl_kick: u32,
    /// Interval in seconds to decay 1 violation level (0 disables decay).
    pub vl_decay_secs: u64,
    /// Skip checks for Bedrock (Floodgate) players to avoid Geyser false positives.
    pub ignore_bedrock: bool,
    /// Players with this permission bypass all anti-cheat checks.
    pub bypass_permission: String,
    /// Online staff with this permission receive in-game anti-cheat alerts.
    pub alert_permission: String,
    /// Detect impossible pitch (`|pitch| > 90`), `NaN`/infinite values, and out-of-bounds coordinates.
    pub bad_packets: bool,
    /// Detect sustained airborne hovering or climbing without flight/grace.
    pub fly: bool,
    /// Detect spoofed `on_ground = true` while falling.
    pub nofall: bool,
    /// Detect horizontal movement exceeding `max_horizontal_speed` blocks/tick or sustained high speed outside grace.
    pub speed: bool,
    /// Single-tick horizontal speed limit in blocks per movement packet.
    pub max_horizontal_speed: f64,
    /// Detect sudden client-side teleports (ClickTP) without a server teleport.
    pub click_tp: bool,
    /// Maximum 3D distance (blocks) allowed in a single movement packet outside grace.
    pub max_teleport_distance: f64,
    /// Detect Blink (withholding movement packets then bursting position updates).
    pub blink: bool,
    /// Detect sustained movement packet rates exceeding `max_packets_per_sec`.
    pub timer: bool,
    /// Maximum allowed movement packets within a 1-second sliding window.
    pub max_packets_per_sec: u32,
    /// Detect impossible jump takeoff velocity or mid-air jump height exceeding Jump Boost II.
    pub high_jump: bool,
    /// Detect instant ground-to-ground vertical steps exceeding vanilla step height (`0.62` blocks).
    pub step: bool,
    /// Detect sustained straight-up wall climbing faster than vanilla ladders/vines.
    pub spider: bool,
    /// Detect melee attacks exceeding `max_reach` blocks (creative mode exempt).
    pub reach: bool,
    /// Maximum allowed eye-to-hitbox attack reach in blocks.
    pub max_reach: f64,
    /// Detect multi-target aura (>= 3 distinct entities in 100ms) and back-attacks.
    pub killaura: bool,
    /// Detect attacks whose look ray misses the target entity's generously expanded hitbox.
    pub hitboxes: bool,
}

impl Default for AntiCheatConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            action: "alert".into(),
            setback: true,
            kick_message: "&cKicked for unfair advantage (<check>)".into(),
            vl_kick: 15,
            vl_decay_secs: 60,
            ignore_bedrock: true,
            bypass_permission: "sweep.anticheat.bypass".into(),
            alert_permission: "sweep.anticheat.alerts".into(),
            bad_packets: true,
            fly: true,
            nofall: true,
            speed: true,
            max_horizontal_speed: 0.95,
            click_tp: true,
            max_teleport_distance: 4.0,
            blink: true,
            timer: true,
            max_packets_per_sec: 26,
            high_jump: true,
            step: true,
            spider: true,
            reach: true,
            max_reach: 3.4,
            killaura: true,
            hitboxes: true,
        }
    }
}

impl AntiCheatConfig {
    pub fn validate(&self) -> Result<()> {
        if self.action != "alert" && self.action != "kick" {
            bail!(
                "anticheat.action must be \"alert\" or \"kick\", got {:?}",
                self.action
            );
        }
        if self.vl_kick == 0 {
            bail!("anticheat.vl_kick must be at least 1");
        }
        if !self.max_horizontal_speed.is_finite() || self.max_horizontal_speed <= 0.0 {
            bail!("anticheat.max_horizontal_speed must be a positive finite number");
        }
        if !self.max_teleport_distance.is_finite() || self.max_teleport_distance <= 0.0 {
            bail!("anticheat.max_teleport_distance must be a positive finite number");
        }
        if self.max_packets_per_sec == 0 {
            bail!("anticheat.max_packets_per_sec must be at least 1");
        }
        if !self.max_reach.is_finite() || self.max_reach <= 0.0 {
            bail!("anticheat.max_reach must be a positive finite number");
        }
        Ok(())
    }

    pub fn kick_reason(&self, check: &str) -> String {
        self.kick_message.replace("<check>", check)
    }

    pub fn should_kick_action(&self) -> bool {
        self.action == "kick"
    }
}

/// Synthesized setback target sent back to the client via `play_cb_position`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Setback {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
    pub teleport_id: i32,
}

/// A flagged anti-cheat violation.
#[derive(Debug, Clone, PartialEq)]
pub struct Violation {
    pub check: &'static str,
    pub detail: String,
    pub vl: u32,
    pub should_kick: bool,
    pub setback: Option<Setback>,
}

/// Decoded serverbound movement packet payload.
#[derive(Debug, Clone, Copy)]
pub struct MovePacket {
    pub pos: Option<(f64, f64, f64)>,
    pub rot: Option<(f32, f32)>,
    pub on_ground: bool,
}

/// Decoded clientbound Synchronize Player Position (`play_cb_position`) payload.
#[derive(Debug, Clone, Copy)]
pub struct ServerPosition {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub rel_x: bool,
    pub rel_y: bool,
    pub rel_z: bool,
}

/// Parses the `on_ground` bit from a movement packet's trailing byte.
///
/// Protocol 768+ (1.21.2+) packs movement flags into a bitfield where bit 0 is `on_ground`;
/// earlier versions send a plain boolean byte.
pub fn parse_on_ground(byte: u8, protocol: i32) -> bool {
    if protocol >= p::V1_21_2 {
        (byte & 0x01) != 0
    } else {
        byte != 0
    }
}

/// Parses `play_sb_move_pos` (`x, y, z, on_ground/flags`).
pub fn parse_move_pos(data: &[u8], protocol: i32) -> Option<MovePacket> {
    if data.len() < 25 {
        return None;
    }
    let x = f64::from_be_bytes(data[0..8].try_into().ok()?);
    let y = f64::from_be_bytes(data[8..16].try_into().ok()?);
    let z = f64::from_be_bytes(data[16..24].try_into().ok()?);
    let on_ground = parse_on_ground(data[24], protocol);
    Some(MovePacket {
        pos: Some((x, y, z)),
        rot: None,
        on_ground,
    })
}

/// Parses `play_sb_move_pos_rot` (`x, y, z, yaw, pitch, on_ground/flags`).
pub fn parse_move_pos_rot(data: &[u8], protocol: i32) -> Option<MovePacket> {
    if data.len() < 33 {
        return None;
    }
    let x = f64::from_be_bytes(data[0..8].try_into().ok()?);
    let y = f64::from_be_bytes(data[8..16].try_into().ok()?);
    let z = f64::from_be_bytes(data[16..24].try_into().ok()?);
    let yaw = f32::from_be_bytes(data[24..28].try_into().ok()?);
    let pitch = f32::from_be_bytes(data[28..32].try_into().ok()?);
    let on_ground = parse_on_ground(data[32], protocol);
    Some(MovePacket {
        pos: Some((x, y, z)),
        rot: Some((yaw, pitch)),
        on_ground,
    })
}

/// Parses `play_sb_move_rot` (`yaw, pitch, on_ground/flags`).
pub fn parse_move_rot(data: &[u8], protocol: i32) -> Option<MovePacket> {
    if data.len() < 9 {
        return None;
    }
    let yaw = f32::from_be_bytes(data[0..4].try_into().ok()?);
    let pitch = f32::from_be_bytes(data[4..8].try_into().ok()?);
    let on_ground = parse_on_ground(data[8], protocol);
    Some(MovePacket {
        pos: None,
        rot: Some((yaw, pitch)),
        on_ground,
    })
}

/// Parses `play_sb_move_ground` (`on_ground/flags`).
pub fn parse_move_ground(data: &[u8], protocol: i32) -> Option<MovePacket> {
    let &byte = data.first()?;
    Some(MovePacket {
        pos: None,
        rot: None,
        on_ground: parse_on_ground(byte, protocol),
    })
}

/// Parses `play_cb_position` across 1.20.2–1.21.1 and 1.21.2+ layouts.
pub fn parse_cb_position(data: &[u8], protocol: i32) -> Option<ServerPosition> {
    let mut r = Reader::new(data);
    if protocol < p::V1_21_2 {
        let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let _yaw = r.bytes(4).ok()?;
        let _pitch = r.bytes(4).ok()?;
        let flags = r.bytes(1).ok()?[0];
        Some(ServerPosition {
            x,
            y,
            z,
            rel_x: (flags & 0x01) != 0,
            rel_y: (flags & 0x02) != 0,
            rel_z: (flags & 0x04) != 0,
        })
    } else {
        let _teleport_id = r.varint().ok()?;
        let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let _dx = r.bytes(8).ok()?;
        let _dy = r.bytes(8).ok()?;
        let _dz = r.bytes(8).ok()?;
        let _yaw = r.bytes(4).ok()?;
        let _pitch = r.bytes(4).ok()?;
        let flags = u32::from_be_bytes(r.bytes(4).ok()?.try_into().ok()?);
        Some(ServerPosition {
            x,
            y,
            z,
            rel_x: (flags & 0x01) != 0,
            rel_y: (flags & 0x02) != 0,
            rel_z: (flags & 0x04) != 0,
        })
    }
}

/// Parses the `teleport_id` VarInt from `play_sb_teleport_confirm`.
pub fn parse_sb_teleport_confirm(data: &[u8]) -> Option<i32> {
    Reader::new(data).varint().ok()
}

/// Parses the `teleport_id` from `play_cb_position` across 1.20.2–1.21.1 and 1.21.2+ layouts.
pub fn parse_cb_position_teleport_id(data: &[u8], protocol: i32) -> Option<i32> {
    let mut r = Reader::new(data);
    if protocol < p::V1_21_2 {
        let _x = r.bytes(8).ok()?;
        let _y = r.bytes(8).ok()?;
        let _z = r.bytes(8).ok()?;
        let _yaw = r.bytes(4).ok()?;
        let _pitch = r.bytes(4).ok()?;
        let _flags = r.bytes(1).ok()?;
        r.varint().ok()
    } else {
        r.varint().ok()
    }
}

/// Encodes a clientbound Synchronize Player Position (`play_cb_position`) packet
/// for both 1.20.2–1.21.1 and 1.21.2+ protocol layouts.
#[allow(clippy::too_many_arguments)]
pub fn encode_cb_position(
    packet_id: i32,
    protocol: i32,
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
    teleport_id: i32,
) -> Packet {
    let mut w = Writer::new();
    if protocol < p::V1_21_2 {
        w.bytes(&x.to_be_bytes())
            .bytes(&y.to_be_bytes())
            .bytes(&z.to_be_bytes())
            .bytes(&yaw.to_be_bytes())
            .bytes(&pitch.to_be_bytes())
            .bytes(&[0u8])
            .varint(teleport_id);
    } else {
        w.varint(teleport_id)
            .bytes(&x.to_be_bytes())
            .bytes(&y.to_be_bytes())
            .bytes(&z.to_be_bytes())
            .bytes(&0.0f64.to_be_bytes())
            .bytes(&0.0f64.to_be_bytes())
            .bytes(&0.0f64.to_be_bytes())
            .bytes(&yaw.to_be_bytes())
            .bytes(&pitch.to_be_bytes())
            .bytes(&0u32.to_be_bytes());
    }
    w.packet(packet_id)
}

/// Parses `play_cb_abilities` and returns whether flight is allowed (`flying | allow_flying | creative`).
pub fn parse_cb_abilities(data: &[u8]) -> Option<bool> {
    let &flags = data.first()?;
    Some((flags & (0x02 | 0x04 | 0x08)) != 0)
}

/// Parses `play_cb_game_state_change` (`game_event`), returning `Some(gamemode)` for event 3.
pub fn parse_cb_game_event_gamemode(data: &[u8]) -> Option<u8> {
    if data.len() < 5 || data[0] != 3 {
        return None;
    }
    let val = f32::from_be_bytes(data[1..5].try_into().ok()?);
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    Some(val.round() as u8)
}

/// Parses the leading `entity_id` VarInt from `play_cb_entity_velocity`.
pub fn parse_cb_entity_velocity_id(data: &[u8]) -> Option<i32> {
    Reader::new(data).varint().ok()
}

/// Parses `game_mode` from `play_cb_respawn`.
pub fn parse_cb_respawn_gamemode(data: &[u8], protocol: i32) -> Option<u8> {
    let mut r = Reader::new(data);
    if protocol >= p::V1_20_5 {
        r.varint().ok()?;
    } else {
        r.string(32767).ok()?;
    }
    r.string(32767).ok()?; // dimension name
    r.i64().ok()?; // hashed seed
    if protocol >= p::V26_3 {
        u8::try_from(r.varint().ok()?).ok()
    } else {
        Some(r.bytes(1).ok()?[0])
    }
}

/// Parses `(entity_id, x, y, z)` from `play_cb_spawn_entity`.
pub fn parse_cb_spawn_entity(data: &[u8]) -> Option<(i32, f64, f64, f64)> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let _uuid = r.bytes(16).ok()?;
    let _entity_type = r.varint().ok()?;
    let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    Some((entity_id, x, y, z))
}

/// Parses `(entity_id, dx, dy, dz)` in blocks from `play_cb_rel_entity_move` or `play_cb_entity_move_look`.
pub fn parse_cb_entity_rel_move(data: &[u8]) -> Option<(i32, f64, f64, f64)> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let dx = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
    let dy = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
    let dz = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
    Some((entity_id, dx, dy, dz))
}

/// Parses `(entity_id, pos)` from `play_cb_entity_teleport` across 1.20.2–1.21.1 and 1.21.2+ layouts.
pub fn parse_cb_entity_teleport(data: &[u8], protocol: i32) -> Option<(i32, ServerPosition)> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    if protocol < p::V1_21_2 {
        Some((
            entity_id,
            ServerPosition {
                x,
                y,
                z,
                rel_x: false,
                rel_y: false,
                rel_z: false,
            },
        ))
    } else {
        let _vx = r.bytes(8).ok()?;
        let _vy = r.bytes(8).ok()?;
        let _vz = r.bytes(8).ok()?;
        let _yaw = r.bytes(4).ok()?;
        let _pitch = r.bytes(4).ok()?;
        let flags = u32::from_be_bytes(r.bytes(4).ok()?.try_into().ok()?);
        Some((
            entity_id,
            ServerPosition {
                x,
                y,
                z,
                rel_x: (flags & 0x01) != 0,
                rel_y: (flags & 0x02) != 0,
                rel_z: (flags & 0x04) != 0,
            },
        ))
    }
}

/// Parses `(entity_id, x, y, z)` from 1.21.2+ `play_cb_entity_position_sync`.
pub fn parse_cb_entity_position_sync(data: &[u8]) -> Option<(i32, f64, f64, f64)> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    Some((entity_id, x, y, z))
}

/// Parses entity IDs from `play_cb_remove_entities`.
pub fn parse_cb_remove_entities(data: &[u8]) -> Option<Vec<i32>> {
    let mut r = Reader::new(data);
    let count = r.varint().ok()?;
    if !(0..=65536).contains(&count) {
        return None;
    }
    let mut ids = Vec::with_capacity(count as usize);
    for _ in 0..count {
        ids.push(r.varint().ok()?);
    }
    Some(ids)
}

/// Parses the target `entity_id` from a pre-26.1 `play_sb_interact` packet when `action == 1` (Attack).
pub fn parse_sb_interact_attack(data: &[u8], protocol: i32) -> Option<i32> {
    if protocol >= p::V26_1 {
        return None;
    }
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let action = r.varint().ok()?;
    (action == 1).then_some(entity_id)
}

/// Parses the target `entity_id` from a 26.1+ `play_sb_attack` packet.
pub fn parse_sb_attack(data: &[u8]) -> Option<i32> {
    Reader::new(data).varint().ok()
}

#[derive(Debug, Clone)]
struct EntityTrack {
    positions: VecDeque<(f64, f64, f64)>,
}

impl EntityTrack {
    fn new(x: f64, y: f64, z: f64) -> Self {
        let mut positions = VecDeque::with_capacity(ENTITY_POS_HISTORY);
        positions.push_back((x, y, z));
        Self { positions }
    }

    fn current(&self) -> (f64, f64, f64) {
        *self.positions.back().unwrap_or(&(0.0, 0.0, 0.0))
    }

    fn push(&mut self, x: f64, y: f64, z: f64) {
        if self.positions.len() >= ENTITY_POS_HISTORY {
            self.positions.pop_front();
        }
        self.positions.push_back((x, y, z));
    }
}

fn look_vector(yaw_deg: f32, pitch_deg: f32) -> (f64, f64, f64) {
    let yaw = (yaw_deg as f64).to_radians();
    let pitch = (pitch_deg as f64).to_radians();
    let cos_p = pitch.cos();
    (-yaw.sin() * cos_p, -pitch.sin(), yaw.cos() * cos_p)
}

fn point_to_aabb_dist(p: (f64, f64, f64), min: (f64, f64, f64), max: (f64, f64, f64)) -> f64 {
    let cx = p.0.clamp(min.0, max.0);
    let cy = p.1.clamp(min.1, max.1);
    let cz = p.2.clamp(min.2, max.2);
    let dx = p.0 - cx;
    let dy = p.1 - cy;
    let dz = p.2 - cz;
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn ray_intersects_aabb(
    origin: (f64, f64, f64),
    dir: (f64, f64, f64),
    min: (f64, f64, f64),
    max: (f64, f64, f64),
) -> bool {
    let mut tmin = 0.0_f64;
    let mut tmax = f64::INFINITY;
    for (o, d, bmin, bmax) in [
        (origin.0, dir.0, min.0, max.0),
        (origin.1, dir.1, min.1, max.1),
        (origin.2, dir.2, min.2, max.2),
    ] {
        if d.abs() < 1e-12 {
            if o < bmin || o > bmax {
                return false;
            }
        } else {
            let inv = 1.0 / d;
            let mut t1 = (bmin - o) * inv;
            let mut t2 = (bmax - o) * inv;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
            }
            tmin = tmin.max(t1);
            tmax = tmax.min(t2);
            if tmin > tmax {
                return false;
            }
        }
    }
    tmax >= 0.0
}

/// Per-session anti-cheat state.
pub struct AntiCheatState {
    entity_id: Option<i32>,
    last_pos: Option<(f64, f64, f64)>,
    last_valid_pos: Option<(f64, f64, f64)>,
    last_rot: (f32, f32),
    on_ground: bool,
    prev_dy: f64,
    prev_horiz: f64,
    air_ticks: u32,
    air_launch_y: Option<f64>,
    hover_ticks: u32,
    gravity_violations: u32,
    air_speed_violations: u32,
    spider_ticks: u32,
    nofall_ticks: u32,
    speed_ticks: u32,
    timer_balance_ms: f64,
    timer_last_at: Option<Instant>,
    last_move_at: Option<Instant>,
    blink_burst_start: Option<Instant>,
    blink_burst_packets: u32,
    blink_burst_dist: f64,
    flying_allowed: bool,
    gamemode: u8,
    grace_until: Option<Instant>,
    pending_teleports: u32,
    next_setback_id: i32,
    pending_setback_ids: VecDeque<i32>,
    entities: HashMap<i32, EntityTrack>,
    recent_attacks: VecDeque<(Instant, i32)>,
    vl: u32,
    last_vl_decay: Instant,
}

impl Default for AntiCheatState {
    fn default() -> Self {
        Self::new(Instant::now())
    }
}

impl AntiCheatState {
    pub fn new(now: Instant) -> Self {
        Self {
            entity_id: None,
            last_pos: None,
            last_valid_pos: None,
            last_rot: (0.0, 0.0),
            on_ground: true,
            prev_dy: 0.0,
            prev_horiz: 0.0,
            air_ticks: 0,
            air_launch_y: None,
            hover_ticks: 0,
            gravity_violations: 0,
            air_speed_violations: 0,
            spider_ticks: 0,
            nofall_ticks: 0,
            speed_ticks: 0,
            timer_balance_ms: 0.0,
            timer_last_at: None,
            last_move_at: None,
            blink_burst_start: None,
            blink_burst_packets: 0,
            blink_burst_dist: 0.0,
            flying_allowed: false,
            gamemode: 0,
            grace_until: Some(now + JOIN_GRACE),
            pending_teleports: 0,
            next_setback_id: SETBACK_TELEPORT_ID_BASE,
            pending_setback_ids: VecDeque::with_capacity(8),
            entities: HashMap::new(),
            recent_attacks: VecDeque::new(),
            vl: 0,
            last_vl_decay: now,
        }
    }

    pub fn entity_id(&self) -> Option<i32> {
        self.entity_id
    }

    pub fn vl(&self) -> u32 {
        self.vl
    }

    /// Resets transient movement tracking and grants join/switch grace.
    pub fn on_reset(&mut self, now: Instant) {
        self.last_pos = None;
        self.last_valid_pos = None;
        self.on_ground = true;
        self.prev_dy = 0.0;
        self.prev_horiz = 0.0;
        self.air_ticks = 0;
        self.air_launch_y = None;
        self.hover_ticks = 0;
        self.gravity_violations = 0;
        self.air_speed_violations = 0;
        self.spider_ticks = 0;
        self.nofall_ticks = 0;
        self.speed_ticks = 0;
        self.timer_balance_ms = 0.0;
        self.timer_last_at = None;
        self.last_move_at = None;
        self.blink_burst_start = None;
        self.blink_burst_packets = 0;
        self.blink_burst_dist = 0.0;
        self.pending_teleports = 0;
        self.pending_setback_ids.clear();
        self.entities.clear();
        self.recent_attacks.clear();
        self.grant_grace(now, JOIN_GRACE);
    }

    /// Updates state on backend `play_cb_login`.
    pub fn on_login(&mut self, entity_id: i32, gamemode: u8, now: Instant) {
        self.entity_id = Some(entity_id);
        self.gamemode = gamemode;
        self.flying_allowed = matches!(gamemode, 1 | 3);
        self.on_reset(now);
    }

    /// Updates state on backend `play_cb_respawn`.
    pub fn on_respawn(&mut self, gamemode: Option<u8>, now: Instant) {
        if let Some(gm) = gamemode {
            self.gamemode = gm;
            if matches!(gm, 1 | 3) {
                self.flying_allowed = true;
            }
        }
        self.on_reset(now);
    }

    /// Updates flight allowance from `play_cb_abilities`.
    pub fn on_abilities(&mut self, flying_allowed: bool) {
        self.flying_allowed = flying_allowed;
        if flying_allowed {
            self.air_ticks = 0;
            self.air_launch_y = None;
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
            self.spider_ticks = 0;
            self.nofall_ticks = 0;
        }
    }

    /// Updates gamemode from `play_cb_game_state_change` event 3.
    pub fn on_gamemode(&mut self, gamemode: u8, now: Instant) {
        self.gamemode = gamemode;
        if matches!(gamemode, 1 | 3) {
            self.flying_allowed = true;
            self.air_ticks = 0;
            self.air_launch_y = None;
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
            self.spider_ticks = 0;
            self.nofall_ticks = 0;
        } else {
            // Brief grace when leaving creative/spectator so a player mid-air can fall safely.
            self.grant_grace(now, TELEPORT_GRACE);
        }
    }

    /// Records a server-initiated teleport (`play_cb_position`).
    pub fn on_server_position(&mut self, pos: ServerPosition, now: Instant) {
        let (px, py, pz) = self.last_pos.unwrap_or((0.0, 0.0, 0.0));
        let nx = if pos.rel_x { px + pos.x } else { pos.x };
        let ny = if pos.rel_y { py + pos.y } else { pos.y };
        let nz = if pos.rel_z { pz + pos.z } else { pos.z };
        if nx.is_finite() && ny.is_finite() && nz.is_finite() {
            self.last_pos = Some((nx, ny, nz));
            self.last_valid_pos = Some((nx, ny, nz));
        } else {
            self.last_pos = None;
            self.last_valid_pos = None;
        }
        self.prev_dy = 0.0;
        self.prev_horiz = 0.0;
        self.air_ticks = 0;
        self.air_launch_y = None;
        self.hover_ticks = 0;
        self.gravity_violations = 0;
        self.air_speed_violations = 0;
        self.spider_ticks = 0;
        self.nofall_ticks = 0;
        self.pending_teleports = self.pending_teleports.saturating_add(1);
        self.grant_grace(now, TELEPORT_GRACE);
    }

    /// Records a client teleport confirmation (`play_sb_teleport_confirm`).
    ///
    /// Returns `true` if `teleport_id` matches a Sweep-synthesized setback teleport and
    /// should be absorbed (dropped) at the proxy rather than forwarded to the backend.
    pub fn on_teleport_confirm(&mut self, teleport_id: Option<i32>, now: Instant) -> bool {
        if let Some(tid) = teleport_id
            && let Some(pos) = self.pending_setback_ids.iter().position(|&id| id == tid)
        {
            self.pending_setback_ids.remove(pos);
            return true;
        }
        self.pending_teleports = self.pending_teleports.saturating_sub(1);
        self.grant_grace(now, TELEPORT_GRACE);
        false
    }

    /// Records knockback/velocity applied to the player (`play_cb_entity_velocity`).
    pub fn on_velocity(&mut self, now: Instant) {
        self.prev_dy = 0.0;
        self.prev_horiz = 0.0;
        self.air_ticks = 0;
        self.air_launch_y = None;
        self.hover_ticks = 0;
        self.gravity_violations = 0;
        self.air_speed_violations = 0;
        self.spider_ticks = 0;
        self.nofall_ticks = 0;
        self.grant_grace(now, VELOCITY_GRACE);
    }

    /// Tracks a newly spawned entity (`play_cb_spawn_entity`).
    pub fn on_entity_spawn(&mut self, entity_id: i32, x: f64, y: f64, z: f64) {
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            return;
        }
        if !self.entities.contains_key(&entity_id) && self.entities.len() >= MAX_TRACKED_ENTITIES {
            return;
        }
        self.entities.insert(entity_id, EntityTrack::new(x, y, z));
    }

    /// Updates a tracked entity's position via relative delta (`play_cb_rel_entity_move` / `play_cb_entity_move_look`).
    pub fn on_entity_rel_move(&mut self, entity_id: i32, dx: f64, dy: f64, dz: f64) {
        if !dx.is_finite() || !dy.is_finite() || !dz.is_finite() {
            return;
        }
        if let Some(track) = self.entities.get_mut(&entity_id) {
            let (cx, cy, cz) = track.current();
            track.push(cx + dx, cy + dy, cz + dz);
        }
    }

    /// Updates a tracked entity's position via teleport (`play_cb_entity_teleport`).
    pub fn on_entity_teleport(&mut self, entity_id: i32, pos: ServerPosition) {
        if let Some(track) = self.entities.get_mut(&entity_id) {
            let (cx, cy, cz) = track.current();
            let nx = if pos.rel_x { cx + pos.x } else { pos.x };
            let ny = if pos.rel_y { cy + pos.y } else { pos.y };
            let nz = if pos.rel_z { cz + pos.z } else { pos.z };
            if nx.is_finite() && ny.is_finite() && nz.is_finite() {
                track.push(nx, ny, nz);
            }
        } else if !pos.rel_x
            && !pos.rel_y
            && !pos.rel_z
            && pos.x.is_finite()
            && pos.y.is_finite()
            && pos.z.is_finite()
            && self.entities.len() < MAX_TRACKED_ENTITIES
        {
            self.entities
                .insert(entity_id, EntityTrack::new(pos.x, pos.y, pos.z));
        }
    }

    /// Updates a tracked entity's absolute position (`play_cb_entity_position_sync`).
    pub fn on_entity_position_sync(&mut self, entity_id: i32, x: f64, y: f64, z: f64) {
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            return;
        }
        if let Some(track) = self.entities.get_mut(&entity_id) {
            track.push(x, y, z);
        } else if self.entities.len() < MAX_TRACKED_ENTITIES {
            self.entities.insert(entity_id, EntityTrack::new(x, y, z));
        }
    }

    /// Removes despawned entities (`play_cb_remove_entities`).
    pub fn on_entities_remove(&mut self, entity_ids: &[i32]) {
        for &eid in entity_ids {
            self.entities.remove(&eid);
        }
    }

    /// Evaluates a serverbound melee attack (`play_sb_interact` action 1 or 26.1+ `play_sb_attack`).
    pub fn check_attack(
        &mut self,
        cfg: &AntiCheatConfig,
        entity_id: i32,
        now: Instant,
    ) -> Option<Violation> {
        self.decay_vl(cfg, now);
        if !cfg.reach && !cfg.killaura && !cfg.hitboxes {
            return None;
        }
        let (px, py, pz) = self.last_pos?;
        let track = self.entities.get(&entity_id)?;

        let eye = (px, py + 1.62, pz);
        let look = look_vector(self.last_rot.0, self.last_rot.1);

        let mut min_dist = f64::INFINITY;
        for &(tx, ty, tz) in &track.positions {
            let d = point_to_aabb_dist(
                eye,
                (tx - 0.6, ty, tz - 0.6),
                (tx + 0.6, ty + 2.0, tz + 0.6),
            );
            if d < min_dist {
                min_dist = d;
            }
        }

        // 1. Reach check (creative mode exempt).
        if cfg.reach && self.gamemode != 1 && min_dist > cfg.max_reach {
            return Some(self.flag(
                cfg,
                "reach",
                format!(
                    "dist={min_dist:.2} max={:.2} entity={entity_id}",
                    cfg.max_reach
                ),
                3,
            ));
        }

        // 2. KillAura check: multi-target aura (>= 3 distinct entities in 100ms) + back-attack.
        if cfg.killaura {
            while let Some(&(t, _)) = self.recent_attacks.front() {
                if now.saturating_duration_since(t) > KILLAURA_WINDOW {
                    self.recent_attacks.pop_front();
                } else {
                    break;
                }
            }
            if self.recent_attacks.len() >= MAX_RECENT_ATTACKS {
                self.recent_attacks.pop_front();
            }
            self.recent_attacks.push_back((now, entity_id));

            let mut distinct_ids = [0i32; 3];
            let mut distinct_count = 0usize;
            for &(_, eid) in &self.recent_attacks {
                if !distinct_ids[..distinct_count].contains(&eid) {
                    if distinct_count < distinct_ids.len() {
                        distinct_ids[distinct_count] = eid;
                    }
                    distinct_count += 1;
                    if distinct_count >= 3 {
                        break;
                    }
                }
            }
            if distinct_count >= 3 {
                return Some(self.flag(
                    cfg,
                    "killaura",
                    format!("multi-aura targets={distinct_count} in 100ms"),
                    4,
                ));
            }

            if min_dist > 1.5 {
                let all_behind = track.positions.iter().all(|&(tx, ty, tz)| {
                    let vx = tx - eye.0;
                    let vy = (ty + 1.0) - eye.1;
                    let vz = tz - eye.2;
                    let len = (vx * vx + vy * vy + vz * vz).sqrt();
                    if len <= 1e-6 {
                        return false;
                    }
                    let dot = (look.0 * vx + look.1 * vy + look.2 * vz) / len;
                    dot < -0.15
                });
                if all_behind {
                    return Some(self.flag(
                        cfg,
                        "killaura",
                        format!("back-attack dist={min_dist:.2} entity={entity_id}"),
                        3,
                    ));
                }
            }
        }

        // 3. Hitboxes check: look ray must intersect generously expanded AABB at some recent position.
        if cfg.hitboxes && min_dist > 1.2 {
            let ray_hits = track.positions.iter().any(|&(tx, ty, tz)| {
                ray_intersects_aabb(
                    eye,
                    look,
                    (tx - 0.75, ty - 0.35, tz - 0.75),
                    (tx + 0.75, ty + 2.35, tz + 0.75),
                )
            });
            if !ray_hits {
                return Some(self.flag(
                    cfg,
                    "hitboxes",
                    format!("ray miss dist={min_dist:.2} entity={entity_id}"),
                    3,
                ));
            }
        }

        None
    }

    /// Evaluates a serverbound movement packet against the enabled checks.
    pub fn check_move(
        &mut self,
        cfg: &AntiCheatConfig,
        mv: MovePacket,
        now: Instant,
    ) -> Option<Violation> {
        self.decay_vl(cfg, now);

        // 1. Bad packets (always checked regardless of grace or gamemode).
        if cfg.bad_packets {
            if let Some((x, y, z)) = mv.pos {
                if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                    return Some(self.flag(
                        cfg,
                        "bad_packets",
                        format!("non-finite position ({x}, {y}, {z})"),
                        5,
                    ));
                }
                if x.abs() > MAX_COORD || y.abs() > MAX_COORD || z.abs() > MAX_COORD {
                    return Some(self.flag(
                        cfg,
                        "bad_packets",
                        format!("out-of-bounds position ({x:.1}, {y:.1}, {z:.1})"),
                        5,
                    ));
                }
            }
            if let Some((yaw, pitch)) = mv.rot {
                if !yaw.is_finite() || !pitch.is_finite() {
                    return Some(self.flag(
                        cfg,
                        "bad_packets",
                        format!("non-finite rotation (yaw={yaw}, pitch={pitch})"),
                        5,
                    ));
                }
                if pitch.abs() > 90.0 {
                    return Some(self.flag(
                        cfg,
                        "bad_packets",
                        format!("impossible pitch ({pitch:.2})"),
                        5,
                    ));
                }
            }
        }

        if let Some((yaw, pitch)) = mv.rot
            && yaw.is_finite()
            && pitch.is_finite()
            && pitch.abs() <= 90.0
        {
            self.last_rot = (yaw, pitch);
        }

        let in_grace = self.in_grace(now);

        // 2. Grim-style TimerBalance (TimerA + TimerLimit 50ms balance clock).
        if cfg.timer {
            if in_grace {
                self.timer_balance_ms = 0.0;
                self.timer_last_at = Some(now);
            } else {
                if let Some(prev_at) = self.timer_last_at {
                    let dt_ms = now.saturating_duration_since(prev_at).as_secs_f64() * 1000.0;
                    self.timer_balance_ms =
                        (self.timer_balance_ms + (TIMER_TICK_MS - dt_ms)).max(-TIMER_DRIFT_MS);
                }
                self.timer_last_at = Some(now);
                if self.timer_balance_ms > TIMER_THRESHOLD_MS {
                    let balance = self.timer_balance_ms;
                    self.timer_balance_ms = 0.0;
                    if !cfg.setback {
                        if let Some(pos) = mv.pos {
                            self.last_pos = Some(pos);
                        }
                        self.on_ground = mv.on_ground;
                    }
                    return Some(self.flag_movement(
                        cfg,
                        "timer",
                        format!("balance={balance:.1}ms max={TIMER_THRESHOLD_MS:.0}ms"),
                        2,
                    ));
                }
            }
        }

        let prev_on_ground = self.on_ground;
        let Some((x, y, z)) = mv.pos else {
            self.on_ground = mv.on_ground;
            self.last_move_at = Some(now);
            self.prev_dy = 0.0;
            self.prev_horiz = 0.0;
            self.speed_ticks = self.speed_ticks.saturating_sub(1);
            self.air_speed_violations = 0;
            if in_grace || self.is_exempt_flight() || mv.on_ground {
                self.air_ticks = 0;
                self.hover_ticks = 0;
                self.gravity_violations = 0;
                self.spider_ticks = 0;
                if in_grace || self.is_exempt_flight() {
                    self.air_launch_y = None;
                    self.nofall_ticks = 0;
                }
                return None;
            }
            self.spider_ticks = self.spider_ticks.saturating_sub(1);
            // Stationary mid-air hover (client sends MoveGround/MoveRot with on_ground = false).
            if cfg.fly {
                self.air_ticks = self.air_ticks.saturating_add(1);
                if self.air_ticks > 10 {
                    self.hover_ticks = self.hover_ticks.saturating_add(1);
                    if self.hover_ticks >= 4 {
                        return Some(self.flag_movement(
                            cfg,
                            "fly",
                            format!(
                                "stationary hover air_ticks={} hover_ticks={}",
                                self.air_ticks, self.hover_ticks
                            ),
                            2,
                        ));
                    }
                }
            }
            return None;
        };

        let Some((px, py, pz)) = self.last_pos else {
            self.last_pos = Some((x, y, z));
            self.last_valid_pos = Some((x, y, z));
            self.on_ground = mv.on_ground;
            self.air_launch_y = mv.on_ground.then_some(y);
            self.last_move_at = Some(now);
            return None;
        };

        self.last_pos = Some((x, y, z));
        self.on_ground = mv.on_ground;

        if in_grace || self.is_exempt_flight() {
            self.last_valid_pos = Some((x, y, z));
            self.prev_dy = 0.0;
            self.prev_horiz = 0.0;
            self.air_ticks = 0;
            self.air_launch_y = None;
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
            self.spider_ticks = 0;
            self.nofall_ticks = 0;
            self.speed_ticks = 0;
            self.last_move_at = Some(now);
            self.blink_burst_start = None;
            self.blink_burst_packets = 0;
            self.blink_burst_dist = 0.0;
            return None;
        }

        let dx = x - px;
        let dy = y - py;
        let dz = z - pz;
        let horiz = (dx * dx + dz * dz).sqrt();
        let dist_3d = (dx * dx + dy * dy + dz * dz).sqrt();
        let prev_dy = self.prev_dy;
        let prev_horiz = self.prev_horiz;
        self.prev_dy = dy;
        self.prev_horiz = horiz;

        // 2b. ClickTP check: sudden large 3D teleport without a server teleport.
        if cfg.click_tp && dist_3d > cfg.max_teleport_distance {
            self.last_move_at = Some(now);
            return Some(self.flag_movement(
                cfg,
                "clicktp",
                format!(
                    "dist={dist_3d:.2} max={:.2} (dx={dx:.2}, dy={dy:.2}, dz={dz:.2})",
                    cfg.max_teleport_distance
                ),
                5,
            ));
        }

        // 2c. Blink check: silence gap (>= 600ms) followed by a rapid movement burst covering > 3 blocks.
        if cfg.blink {
            if let Some(prev_at) = self.last_move_at {
                let gap = now.saturating_duration_since(prev_at);
                if gap >= Duration::from_millis(600) {
                    self.blink_burst_start = Some(now);
                    self.blink_burst_packets = 1;
                    self.blink_burst_dist = horiz;
                } else if let Some(burst_start) = self.blink_burst_start {
                    if now.saturating_duration_since(burst_start) <= Duration::from_millis(250) {
                        self.blink_burst_packets = self.blink_burst_packets.saturating_add(1);
                        self.blink_burst_dist += horiz;
                        if self.blink_burst_packets >= 6 && self.blink_burst_dist > 3.0 {
                            let pkts = self.blink_burst_packets;
                            let dist = self.blink_burst_dist;
                            self.blink_burst_start = None;
                            self.blink_burst_packets = 0;
                            self.blink_burst_dist = 0.0;
                            self.last_move_at = Some(now);
                            return Some(self.flag_movement(
                                cfg,
                                "blink",
                                format!("burst={pkts} packets dist={dist:.2}b in <=250ms"),
                                4,
                            ));
                        }
                    } else {
                        self.blink_burst_start = None;
                        self.blink_burst_packets = 0;
                        self.blink_burst_dist = 0.0;
                    }
                }
            }
            self.last_move_at = Some(now);
        }

        // 3. NoFall / Grim-style 1/64 GroundSpoof check.
        if cfg.nofall {
            if mv.on_ground && dy < -0.05 {
                let rem = (y * 64.0).fract().abs();
                if rem > 1e-3 && (1.0 - rem) > 1e-3 {
                    return Some(self.flag(
                        cfg,
                        "nofall",
                        format!("groundspoof (y={y:.4} off 1/64 grid, dy={dy:.3})"),
                        2,
                    ));
                }
            }
            if mv.on_ground && dy < -0.5 {
                if prev_on_ground {
                    return Some(self.flag(
                        cfg,
                        "nofall",
                        format!("steep fall claiming on_ground (dy={dy:.3})"),
                        2,
                    ));
                }
                // Single steep landing tick from air can be legitimate; require repeated claims.
                self.nofall_ticks = self.nofall_ticks.saturating_add(2);
                if self.nofall_ticks >= 3 {
                    return Some(self.flag(
                        cfg,
                        "nofall",
                        format!("repeated steep fall claiming on_ground (dy={dy:.3})"),
                        2,
                    ));
                }
            } else if mv.on_ground && dy < -0.15 {
                self.nofall_ticks = self.nofall_ticks.saturating_add(1);
                if self.nofall_ticks >= 3 {
                    return Some(self.flag(
                        cfg,
                        "nofall",
                        format!(
                            "sustained fall claiming on_ground (dy={dy:.3}, ticks={})",
                            self.nofall_ticks
                        ),
                        1,
                    ));
                }
            } else {
                self.nofall_ticks = 0;
            }
        }

        if mv.on_ground {
            self.air_ticks = 0;
            self.air_launch_y = Some(y);
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
            self.spider_ticks = 0;
        } else {
            if prev_on_ground {
                self.air_launch_y = Some(py);
            }
            self.air_ticks = self.air_ticks.saturating_add(1);
        }

        // 3b. HighJump check: impossible takeoff velocity or mid-air height exceeding Jump Boost II.
        if cfg.high_jump && !mv.on_ground {
            if prev_on_ground && dy > 0.65 {
                return Some(self.flag_movement(
                    cfg,
                    "highjump",
                    format!("takeoff dy={dy:.3} max=0.65"),
                    3,
                ));
            }
            if dy > 0.0
                && let Some(launch_y) = self.air_launch_y
                && y - launch_y > 2.65
            {
                return Some(self.flag_movement(
                    cfg,
                    "highjump",
                    format!("height={:.3} max=2.65", y - launch_y),
                    3,
                ));
            }
        }

        // 3c. Step check: instant ground-to-ground vertical climb exceeding vanilla 0.6 step height.
        if cfg.step && mv.on_ground && prev_on_ground && dy > 0.62 {
            return Some(self.flag_movement(cfg, "step", format!("step dy={dy:.3} max=0.62"), 2));
        }

        // 3d. Spider check: sustained straight-up wall climb faster than vanilla ladders/vines (0.1176 b/tick).
        if cfg.spider {
            if !mv.on_ground && horiz < 0.15 && dy > 0.14 && dy < 0.45 {
                self.spider_ticks = self.spider_ticks.saturating_add(1);
                if self.spider_ticks >= 6 {
                    return Some(self.flag_movement(
                        cfg,
                        "spider",
                        format!(
                            "wall climb dy={dy:.3} horiz={horiz:.3} ticks={}",
                            self.spider_ticks
                        ),
                        2,
                    ));
                }
            } else {
                self.spider_ticks = self.spider_ticks.saturating_sub(1);
            }
        }

        // 4. Speed check: single-tick spike, sustained high speed, and Grim-style horizontal air-drag prediction.
        if cfg.speed {
            if horiz > cfg.max_horizontal_speed {
                return Some(self.flag_movement(
                    cfg,
                    "speed",
                    format!("horiz={horiz:.2} max={:.2}", cfg.max_horizontal_speed),
                    2,
                ));
            }
            if horiz > 0.62 {
                self.speed_ticks = self.speed_ticks.saturating_add(1);
                if self.speed_ticks >= 8 {
                    return Some(self.flag_movement(
                        cfg,
                        "speed",
                        format!("sustained horiz={horiz:.2} ticks={}", self.speed_ticks),
                        2,
                    ));
                }
            } else {
                self.speed_ticks = self.speed_ticks.saturating_sub(1);
            }
            if !mv.on_ground && !prev_on_ground && self.air_ticks >= 2 {
                let max_air_horiz = prev_horiz * 0.91 + 0.032;
                if horiz > 0.36 && horiz > max_air_horiz {
                    self.air_speed_violations = self.air_speed_violations.saturating_add(1);
                    if self.air_speed_violations >= 4 {
                        return Some(self.flag_movement(
                            cfg,
                            "speed",
                            format!(
                                "air-drag violation horiz={horiz:.3} max={max_air_horiz:.3} ticks={}",
                                self.air_speed_violations
                            ),
                            2,
                        ));
                    }
                } else {
                    self.air_speed_violations = self.air_speed_violations.saturating_sub(1);
                }
            }
        }

        // 5. Fly check: Grim-style vertical gravity prediction + ground-spoofed vertical climb.
        if cfg.fly {
            if mv.on_ground {
                if prev_on_ground && dy > 0.65 {
                    return Some(self.flag_movement(
                        cfg,
                        "fly",
                        format!("ground-spoofed vertical climb (dy={dy:.3})"),
                        2,
                    ));
                }
            } else if !prev_on_ground && self.air_ticks >= 3 {
                let predicted_dy = (prev_dy - 0.08) * 0.98;
                if dy > predicted_dy + 0.08 && dy > 0.22 {
                    return Some(self.flag_movement(
                        cfg,
                        "fly",
                        format!(
                            "gravity violation air_ticks={} dy={dy:.3} predicted={predicted_dy:.3}",
                            self.air_ticks
                        ),
                        2,
                    ));
                } else if dy > predicted_dy + 0.05 && dy > -0.15 {
                    self.gravity_violations = self.gravity_violations.saturating_add(1);
                    if self.gravity_violations >= 5 {
                        return Some(self.flag_movement(
                            cfg,
                            "fly",
                            format!(
                                "sustained gravity violation air_ticks={} dy={dy:.3} predicted={predicted_dy:.3} ticks={}",
                                self.air_ticks, self.gravity_violations
                            ),
                            2,
                        ));
                    }
                } else {
                    self.gravity_violations = self.gravity_violations.saturating_sub(1);
                }
            }
        }

        if self.gravity_violations == 0
            && self.air_speed_violations == 0
            && self.hover_ticks == 0
            && self.speed_ticks == 0
            && self.spider_ticks == 0
        {
            self.last_valid_pos = Some((x, y, z));
        }

        None
    }

    fn is_exempt_flight(&self) -> bool {
        self.flying_allowed || matches!(self.gamemode, 1 | 3)
    }

    fn in_grace(&self, now: Instant) -> bool {
        self.pending_teleports > 0 || self.grace_until.is_some_and(|t| now < t)
    }

    fn grant_grace(&mut self, now: Instant, duration: Duration) {
        let until = now + duration;
        self.grace_until = Some(match self.grace_until {
            Some(existing) if existing > until => existing,
            _ => until,
        });
    }

    fn decay_vl(&mut self, cfg: &AntiCheatConfig, now: Instant) {
        if self.vl == 0 {
            self.last_vl_decay = now;
            return;
        }
        if cfg.vl_decay_secs == 0 {
            return;
        }
        let elapsed = now.saturating_duration_since(self.last_vl_decay).as_secs();
        let steps = elapsed / cfg.vl_decay_secs;
        if steps > 0 {
            let dec = steps.min(u64::from(u32::MAX)) as u32;
            self.vl = self.vl.saturating_sub(dec);
            if self.vl == 0 {
                self.last_vl_decay = now;
            } else {
                self.last_vl_decay += Duration::from_secs(steps * cfg.vl_decay_secs);
            }
        }
    }

    fn flag(
        &mut self,
        cfg: &AntiCheatConfig,
        check: &'static str,
        detail: String,
        add_vl: u32,
    ) -> Violation {
        self.vl = self.vl.saturating_add(add_vl);
        let should_kick = cfg.should_kick_action() && self.vl >= cfg.vl_kick;
        Violation {
            check,
            detail,
            vl: self.vl,
            should_kick,
            setback: None,
        }
    }

    fn flag_movement(
        &mut self,
        cfg: &AntiCheatConfig,
        check: &'static str,
        detail: String,
        add_vl: u32,
    ) -> Violation {
        let mut v = self.flag(cfg, check, detail, add_vl);
        if cfg.setback
            && !v.should_kick
            && matches!(
                check,
                "fly" | "speed" | "clicktp" | "blink" | "timer" | "highjump" | "step" | "spider"
            )
            && let Some((x, y, z)) = self.last_valid_pos
        {
            self.last_pos = Some((x, y, z));
            self.prev_dy = 0.0;
            self.prev_horiz = 0.0;
            self.air_ticks = 0;
            self.air_launch_y = None;
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
            self.spider_ticks = 0;
            let teleport_id = self.next_setback_id;
            self.next_setback_id = if self.next_setback_id == i32::MAX {
                SETBACK_TELEPORT_ID_BASE
            } else {
                self.next_setback_id + 1
            };
            if self.pending_setback_ids.len() >= MAX_PENDING_SETBACKS {
                self.pending_setback_ids.pop_front();
            }
            self.pending_setback_ids.push_back(teleport_id);
            v.setback = Some(Setback {
                x,
                y,
                z,
                yaw: self.last_rot.0,
                pitch: self.last_rot.1,
                teleport_id,
            });
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled_cfg() -> AntiCheatConfig {
        AntiCheatConfig {
            enabled: true,
            action: "kick".into(),
            vl_kick: 10,
            ..Default::default()
        }
    }

    fn after_join(base: Instant) -> Instant {
        base + JOIN_GRACE + Duration::from_secs(1)
    }

    fn pos_move(x: f64, y: f64, z: f64, on_ground: bool) -> MovePacket {
        MovePacket {
            pos: Some((x, y, z)),
            rot: None,
            on_ground,
        }
    }

    #[test]
    fn config_validation() {
        let mut cfg = AntiCheatConfig::default();
        assert!(!cfg.enabled);
        assert!(cfg.validate().is_ok());

        cfg.action = "ban".into();
        assert!(cfg.validate().is_err());

        cfg.action = "kick".into();
        cfg.vl_kick = 0;
        assert!(cfg.validate().is_err());

        cfg.vl_kick = 15;
        cfg.max_horizontal_speed = 0.0;
        assert!(cfg.validate().is_err());

        cfg.max_horizontal_speed = f64::NAN;
        assert!(cfg.validate().is_err());

        cfg.max_horizontal_speed = 1.25;
        cfg.max_packets_per_sec = 0;
        assert!(cfg.validate().is_err());

        cfg.max_packets_per_sec = 26;
        cfg.max_reach = 0.0;
        assert!(cfg.validate().is_err());

        cfg.max_reach = f64::NAN;
        assert!(cfg.validate().is_err());

        cfg.max_reach = 3.4;
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn bad_packets_pitch_nan_and_bounds() {
        let cfg = enabled_cfg();
        let now = Instant::now();
        let mut ac = AntiCheatState::new(now);

        // Impossible pitch flags even during join grace.
        let v = ac
            .check_move(
                &cfg,
                MovePacket {
                    pos: Some((0.0, 64.0, 0.0)),
                    rot: Some((0.0, 95.0)),
                    on_ground: true,
                },
                now,
            )
            .expect("pitch > 90 should flag");
        assert_eq!(v.check, "bad_packets");

        // NaN coordinate flags.
        let v = ac
            .check_move(&cfg, pos_move(f64::NAN, 64.0, 0.0, true), now)
            .expect("NaN pos should flag");
        assert_eq!(v.check, "bad_packets");
        assert!(v.should_kick); // 5 + 5 >= 10

        // Out of bounds coordinate flags.
        let v = ac
            .check_move(&cfg, pos_move(3.1e7, 64.0, 0.0, true), now)
            .expect("out-of-bounds pos should flag");
        assert_eq!(v.check, "bad_packets");
    }

    #[test]
    fn fly_detected_and_creative_exempt() {
        let cfg = enabled_cfg();
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let mut t = after_join(base);

        // Initial grounded position.
        assert!(
            ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), t)
                .is_none()
        );

        // Hover airborne for 20 ticks after a normal takeoff -> should flag fly.
        let mut flagged = false;
        for i in 1..=20 {
            t += Duration::from_millis(50);
            if let Some(v) = ac.check_move(&cfg, pos_move(i as f64 * 0.2, 64.42, 0.0, false), t) {
                assert_eq!(v.check, "fly");
                flagged = true;
                break;
            }
        }
        assert!(flagged, "sustained hovering should flag fly");

        // Creative / allow_flying must never flag fly.
        let mut ac_fly = AntiCheatState::new(base);
        ac_fly.on_abilities(true);
        let mut t = after_join(base);
        assert!(
            ac_fly
                .check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), t)
                .is_none()
        );
        for i in 1..=30 {
            t += Duration::from_millis(50);
            assert!(
                ac_fly
                    .check_move(
                        &cfg,
                        pos_move(i as f64 * 0.5, 64.0 + i as f64 * 0.3, 0.0, false),
                        t
                    )
                    .is_none()
            );
        }
    }

    #[test]
    fn nofall_detected_without_false_positive_on_landing() {
        let cfg = enabled_cfg();
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let mut t = after_join(base);

        // Legitimate fall from cliff and single landing tick with dy = -1.0 onto a 1/64-aligned block (78.0).
        assert!(
            ac.check_move(&cfg, pos_move(0.0, 80.0, 0.0, false), t)
                .is_none()
        );
        t += Duration::from_millis(50);
        assert!(
            ac.check_move(&cfg, pos_move(0.0, 79.0, 0.0, false), t)
                .is_none()
        );
        t += Duration::from_millis(50);
        assert!(
            ac.check_move(&cfg, pos_move(0.0, 78.0, 0.0, true), t)
                .is_none()
        );
        t += Duration::from_millis(50);
        assert!(
            ac.check_move(&cfg, pos_move(0.0, 78.0, 0.0, true), t)
                .is_none()
        );

        // NoFall: steep fall while claiming on_ground = true across ticks.
        t += Duration::from_millis(50);
        let v = ac
            .check_move(&cfg, pos_move(0.0, 77.0, 0.0, true), t)
            .expect("steep fall claiming on_ground should flag");
        assert_eq!(v.check, "nofall");

        // Sustained moderate fall (dy = -0.25) claiming on_ground = true.
        let mut ac2 = AntiCheatState::new(base);
        let mut t2 = after_join(base);
        assert!(
            ac2.check_move(&cfg, pos_move(0.0, 80.0, 0.0, true), t2)
                .is_none()
        );
        let mut flagged = false;
        for step in 1..=4 {
            t2 += Duration::from_millis(50);
            if let Some(v) = ac2.check_move(
                &cfg,
                pos_move(0.0, 80.0 - step as f64 * 0.25, 0.0, true),
                t2,
            ) {
                assert_eq!(v.check, "nofall");
                flagged = true;
                break;
            }
        }
        assert!(
            flagged,
            "sustained falling with on_ground=true should flag nofall"
        );
    }

    #[test]
    fn speed_detected_and_grace_protects_teleport_and_velocity() {
        let cfg = enabled_cfg();
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let mut t = after_join(base);

        assert!(
            ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), t)
                .is_none()
        );
        t += Duration::from_millis(50);
        let v = ac
            .check_move(&cfg, pos_move(2.5, 64.0, 0.0, true), t)
            .expect("2.5 blocks/tick should flag speed");
        assert_eq!(v.check, "speed");

        // Teleport grace prevents false flag.
        ac.on_server_position(
            ServerPosition {
                x: 100.0,
                y: 64.0,
                z: 100.0,
                rel_x: false,
                rel_y: false,
                rel_z: false,
            },
            t,
        );
        assert!(!ac.on_teleport_confirm(Some(1), t));
        t += Duration::from_millis(50);
        assert!(
            ac.check_move(&cfg, pos_move(105.0, 64.0, 100.0, false), t)
                .is_none()
        );

        // Velocity grace prevents false flag on knockback.
        t += Duration::from_secs(3);
        ac.on_velocity(t);
        t += Duration::from_millis(50);
        assert!(
            ac.check_move(&cfg, pos_move(108.0, 65.5, 100.0, false), t)
                .is_none()
        );
    }

    #[test]
    fn timer_detected_and_normal_20tps_passes() {
        let cfg = enabled_cfg();
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let mut t = after_join(base);

        // Normal 20 packets/sec passes cleanly.
        for _ in 0..40 {
            t += Duration::from_millis(50);
            assert!(
                ac.check_move(
                    &cfg,
                    MovePacket {
                        pos: None,
                        rot: None,
                        on_ground: true,
                    },
                    t,
                )
                .is_none()
            );
        }

        // Burst of 30 packets within 300ms flags timer.
        let mut flagged = false;
        for _ in 0..30 {
            t += Duration::from_millis(10);
            if let Some(v) = ac.check_move(
                &cfg,
                MovePacket {
                    pos: None,
                    rot: None,
                    on_ground: true,
                },
                t,
            ) {
                assert_eq!(v.check, "timer");
                flagged = true;
                break;
            }
        }
        assert!(flagged, "30 packets in 300ms should flag timer");
    }

    #[test]
    fn normal_sprint_jump_never_flags() {
        let cfg = enabled_cfg();
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let mut t = after_join(base);

        let mut x = 0.0;
        let mut y = 64.0;
        assert!(ac.check_move(&cfg, pos_move(x, y, 0.0, true), t).is_none());

        // Simulate 3 consecutive vanilla sprint-jumps (~12 ticks each):
        // horizontal speed boosts to ~0.612 on jump then decays by 0.91 + 0.026 per air tick.
        let dy_curve = [
            0.42, 0.3332, 0.2481, 0.1647, 0.0830, 0.0030, -0.0755, -0.1524, -0.2278, -0.3016,
            -0.3740, -0.1207,
        ];
        for _jump in 0..3 {
            let mut horiz = 0.612;
            for (idx, &dy) in dy_curve.iter().enumerate() {
                t += Duration::from_millis(50);
                if idx > 0 {
                    horiz = horiz * 0.91 + 0.026;
                }
                x += horiz;
                y = if idx == dy_curve.len() - 1 {
                    64.0
                } else {
                    y + dy
                };
                let on_ground = idx == dy_curve.len() - 1;
                let res = ac.check_move(&cfg, pos_move(x, y, 0.0, on_ground), t);
                assert!(
                    res.is_none(),
                    "normal sprint-jump tick {idx} should not flag: {res:?}"
                );
            }
        }
    }

    #[test]
    fn vl_decay_reduces_violation_level() {
        let mut cfg = enabled_cfg();
        cfg.vl_decay_secs = 10;
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);

        let v = ac
            .check_move(
                &cfg,
                MovePacket {
                    pos: None,
                    rot: Some((0.0, 91.0)),
                    on_ground: true,
                },
                base,
            )
            .unwrap();
        assert_eq!(v.vl, 5);

        // After 35 seconds, 3 VL should decay (5 -> 2).
        let later = base + Duration::from_secs(35);
        assert!(
            ac.check_move(
                &cfg,
                MovePacket {
                    pos: None,
                    rot: Some((0.0, 0.0)),
                    on_ground: true,
                },
                later,
            )
            .is_none()
        );
        assert_eq!(ac.vl(), 2);
    }

    #[test]
    fn protocol_on_ground_bit_and_cb_position_layouts() {
        // 1.21.1 (767): plain bool byte.
        assert!(!parse_on_ground(0x00, p::V1_21));
        assert!(parse_on_ground(0x01, p::V1_21));
        // 1.21.2 (768): flags byte (bit 0 = on_ground, bit 1 = horizontal_collision).
        assert!(!parse_on_ground(0x02, p::V1_21_2));
        assert!(parse_on_ground(0x03, p::V1_21_2));

        // 1.20.2-1.21.1 cb_position layout: x, y, z, yaw, pitch, flags(u8), teleport_id(varint)
        let mut old = Vec::new();
        old.extend_from_slice(&10.0f64.to_be_bytes());
        old.extend_from_slice(&70.0f64.to_be_bytes());
        old.extend_from_slice(&(-5.0f64).to_be_bytes());
        old.extend_from_slice(&0.0f32.to_be_bytes());
        old.extend_from_slice(&0.0f32.to_be_bytes());
        old.push(0x02); // rel_y = true
        old.push(1); // teleport_id = 1
        let parsed = parse_cb_position(&old, p::V1_21).unwrap();
        assert_eq!((parsed.x, parsed.y, parsed.z), (10.0, 70.0, -5.0));
        assert!(!parsed.rel_x && parsed.rel_y && !parsed.rel_z);

        // 1.21.2+ cb_position layout: teleport_id(varint), x, y, z, dx, dy, dz, yaw, pitch, flags(u32)
        let mut modern = Vec::new();
        modern.push(7); // teleport_id = 7
        modern.extend_from_slice(&12.5f64.to_be_bytes());
        modern.extend_from_slice(&64.0f64.to_be_bytes());
        modern.extend_from_slice(&3.5f64.to_be_bytes());
        modern.extend_from_slice(&0.0f64.to_be_bytes());
        modern.extend_from_slice(&0.0f64.to_be_bytes());
        modern.extend_from_slice(&0.0f64.to_be_bytes());
        modern.extend_from_slice(&0.0f32.to_be_bytes());
        modern.extend_from_slice(&0.0f32.to_be_bytes());
        modern.extend_from_slice(&0x05u32.to_be_bytes()); // rel_x & rel_z
        let parsed = parse_cb_position(&modern, p::V1_21_2).unwrap();
        assert_eq!((parsed.x, parsed.y, parsed.z), (12.5, 64.0, 3.5));
        assert!(parsed.rel_x && !parsed.rel_y && parsed.rel_z);
    }

    #[test]
    fn flags_stationary_hover_antikick_bobbing_and_ground_spoof_climb() {
        let cfg = enabled_cfg();
        let base = Instant::now();
        let after_grace = base + Duration::from_secs(5);

        // 1. Stationary mid-air hover (MoveGround with pos=None, on_ground=false)
        let mut ac = AntiCheatState::new(base);
        let mut flagged = false;
        for i in 0..16u64 {
            let t = after_grace + Duration::from_millis(50 * i);
            if let Some(v) = ac.check_move(
                &cfg,
                MovePacket {
                    pos: None,
                    rot: None,
                    on_ground: false,
                },
                t,
            ) {
                assert_eq!(v.check, "fly");
                flagged = true;
                break;
            }
        }
        assert!(flagged, "stationary mid-air hover should flag fly");

        // 2. Anti-kick slow-glide bobbing (dy = -0.07)
        let mut ac = AntiCheatState::new(base);
        let mut y = 80.0;
        let mut flagged = false;
        for i in 0..18u64 {
            let t = after_grace + Duration::from_millis(50 * i);
            y -= 0.07;
            if let Some(v) = ac.check_move(
                &cfg,
                MovePacket {
                    pos: Some((0.0, y, 0.0)),
                    rot: None,
                    on_ground: false,
                },
                t,
            ) {
                assert_eq!(v.check, "fly");
                flagged = true;
                break;
            }
        }
        assert!(flagged, "anti-kick slow-glide fly should flag fly");

        // 3. Ground-spoofed vertical climb fallback to fly when step is disabled (on_ground = true, dy = 0.8)
        let mut fly_only_cfg = enabled_cfg();
        fly_only_cfg.step = false;
        let mut ac = AntiCheatState::new(base);
        assert!(
            ac.check_move(
                &fly_only_cfg,
                MovePacket {
                    pos: Some((0.0, 64.0, 0.0)),
                    rot: None,
                    on_ground: true,
                },
                after_grace,
            )
            .is_none()
        );
        let v = ac
            .check_move(
                &fly_only_cfg,
                MovePacket {
                    pos: Some((0.0, 64.8, 0.0)),
                    rot: None,
                    on_ground: true,
                },
                after_grace + Duration::from_millis(50),
            )
            .expect("ground-spoofed climb should flag fly when step is disabled");
        assert_eq!(v.check, "fly");
    }

    #[test]
    fn flags_sustained_speed_clicktp_and_blink() {
        let cfg = enabled_cfg();
        let base = Instant::now();
        let after_grace = base + Duration::from_secs(5);

        // 1. Sustained speed hack (0.70 blocks/tick, below single-tick 0.95 spike)
        let mut ac = AntiCheatState::new(base);
        let mut x = 0.0;
        let mut flagged = false;
        for i in 0..12u64 {
            let t = after_grace + Duration::from_millis(50 * i);
            x += 0.70;
            if let Some(v) = ac.check_move(
                &cfg,
                MovePacket {
                    pos: Some((x, 64.0, 0.0)),
                    rot: None,
                    on_ground: true,
                },
                t,
            ) {
                assert_eq!(v.check, "speed");
                flagged = true;
                break;
            }
        }
        assert!(flagged, "sustained 0.70 b/tick speed should flag speed");

        // 2. ClickTP (10 blocks in 1 tick without server teleport)
        let mut ac = AntiCheatState::new(base);
        assert!(
            ac.check_move(
                &cfg,
                MovePacket {
                    pos: Some((0.0, 64.0, 0.0)),
                    rot: None,
                    on_ground: true,
                },
                after_grace,
            )
            .is_none()
        );
        let v = ac
            .check_move(
                &cfg,
                MovePacket {
                    pos: Some((10.0, 64.0, 0.0)),
                    rot: None,
                    on_ground: true,
                },
                after_grace + Duration::from_millis(50),
            )
            .expect("10-block single-tick jump should flag clicktp");
        assert_eq!(v.check, "clicktp");

        // 3. Blink (1s silence gap followed by rapid burst covering > 3 blocks; timer disabled here to isolate blink)
        let mut blink_cfg = enabled_cfg();
        blink_cfg.timer = false;
        let mut ac = AntiCheatState::new(base);
        assert!(
            ac.check_move(
                &blink_cfg,
                MovePacket {
                    pos: Some((0.0, 64.0, 0.0)),
                    rot: None,
                    on_ground: true,
                },
                after_grace,
            )
            .is_none()
        );
        let after_gap = after_grace + Duration::from_secs(1);
        let mut bx = 0.0;
        let mut blink_flagged = false;
        for i in 0..12u64 {
            bx += 0.35;
            if let Some(v) = ac.check_move(
                &blink_cfg,
                MovePacket {
                    pos: Some((bx, 64.0, 0.0)),
                    rot: None,
                    on_ground: true,
                },
                after_gap + Duration::from_millis(5 * i),
            ) {
                assert_eq!(v.check, "blink");
                blink_flagged = true;
                break;
            }
        }
        assert!(
            blink_flagged,
            "1s gap + rapid distance burst should flag blink"
        );
    }

    #[test]
    fn grim_timer_balance_catches_115x_and_blink_flush_allows_jitter() {
        let mut cfg = enabled_cfg();
        cfg.blink = false;
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let mut t = after_join(base);

        // 1. Brief symmetric network jitter (90ms then 10ms) and steady 50ms never flag.
        let jitter_pattern = [50, 90, 10, 50, 75, 25, 50, 110, 5, 50, 50, 50];
        for &dt in &jitter_pattern {
            t += Duration::from_millis(dt);
            assert!(
                ac.check_move(
                    &cfg,
                    MovePacket {
                        pos: None,
                        rot: None,
                        on_ground: true,
                    },
                    t,
                )
                .is_none(),
                "brief jitter dt={dt}ms should not flag timer"
            );
        }

        // 2. 1.15x timer hack (~43ms per tick) flags timer cleanly.
        let mut ac_fast = AntiCheatState::new(base);
        let mut tf = after_join(base);
        let mut fast_flagged = false;
        for _ in 0..30 {
            tf += Duration::from_millis(43);
            if let Some(v) = ac_fast.check_move(
                &cfg,
                MovePacket {
                    pos: None,
                    rot: None,
                    on_ground: true,
                },
                tf,
            ) {
                assert_eq!(v.check, "timer");
                fast_flagged = true;
                break;
            }
        }
        assert!(fast_flagged, "1.15x timer (43ms/tick) should flag timer");

        // 3. Blink packet flush after 2s silence is caught by TimerLimit (-120ms clamp).
        let mut ac_blink = AntiCheatState::new(base);
        let mut tb = after_join(base);
        assert!(
            ac_blink
                .check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), tb)
                .is_none()
        );
        // 2-second lag/blink pause -> balance clamped to -120ms, NOT -1950ms.
        tb += Duration::from_secs(2);
        let mut flush_flagged = false;
        for i in 0..10 {
            tb += Duration::from_millis(5);
            if let Some(v) =
                ac_blink.check_move(&cfg, pos_move(i as f64 * 0.2, 64.0, 0.0, true), tb)
            {
                assert_eq!(v.check, "timer");
                flush_flagged = true;
                break;
            }
        }
        assert!(
            flush_flagged,
            "Blink packet flush should be caught by TimerLimit balance clock"
        );
    }

    #[test]
    fn grim_gravity_prediction_catches_airjump_and_allows_vanilla_jump() {
        let cfg = enabled_cfg();
        let base = Instant::now();

        // 1. Exact vanilla jump parabola passes with zero flags.
        let mut ac = AntiCheatState::new(base);
        let mut t = after_join(base);
        let mut y = 64.0;
        assert!(
            ac.check_move(&cfg, pos_move(0.0, y, 0.0, true), t)
                .is_none()
        );
        let mut dy = 0.42;
        for tick in 0..11 {
            t += Duration::from_millis(50);
            y += dy;
            let res = ac.check_move(&cfg, pos_move(0.0, y, 0.0, false), t);
            assert!(
                res.is_none(),
                "vanilla jump tick {tick} (dy={dy:.4}) should not flag: {res:?}"
            );
            dy = (dy - 0.08) * 0.98;
        }
        t += Duration::from_millis(50);
        assert!(
            ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), t)
                .is_none()
        );

        // 2. Mid-air AirJump / HighJump after apex flags fly immediately.
        let mut ac_jump = AntiCheatState::new(base);
        let mut tj = after_join(base);
        assert!(
            ac_jump
                .check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), tj)
                .is_none()
        );
        let steps = [64.42, 64.7532, 65.0013, 65.42]; // sudden +0.4187 boost on air_tick 4!
        let mut flagged = false;
        for &ny in &steps {
            tj += Duration::from_millis(50);
            if let Some(v) = ac_jump.check_move(&cfg, pos_move(0.0, ny, 0.0, false), tj) {
                assert_eq!(v.check, "fly");
                flagged = true;
                break;
            }
        }
        assert!(flagged, "mid-air jump boost should flag fly");
    }

    #[test]
    fn grim_air_drag_catches_bhop_strafe_at_045_blocks_per_tick() {
        let cfg = enabled_cfg();
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let mut t = after_join(base);

        let mut x = 0.0;
        let mut y = 64.0;
        assert!(ac.check_move(&cfg, pos_move(x, y, 0.0, true), t).is_none());

        // Constant 0.45 b/tick in mid-air following a normal vertical parabola violates 0.91 air drag.
        let mut dy = 0.42;
        let mut flagged = false;
        for _ in 0..10 {
            t += Duration::from_millis(50);
            x += 0.45;
            y += dy;
            dy = (dy - 0.08) * 0.98;
            if let Some(v) = ac.check_move(&cfg, pos_move(x, y, 0.0, false), t) {
                assert_eq!(v.check, "speed");
                flagged = true;
                break;
            }
        }
        assert!(
            flagged,
            "constant 0.45 b/tick air-speed / bhop should flag speed"
        );
    }

    #[test]
    fn grim_groundspoof_1_64_grid_detection() {
        let cfg = enabled_cfg();
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let mut t = after_join(base);

        assert!(
            ac.check_move(&cfg, pos_move(0.0, 70.0, 0.0, false), t)
                .is_none()
        );
        // Landing on a valid 1/64 grid boundary (slab at 69.5, carpet at 69.0625) passes.
        t += Duration::from_millis(50);
        assert!(
            ac.check_move(&cfg, pos_move(0.0, 69.5, 0.0, true), t)
                .is_none()
        );
        t += Duration::from_millis(50);
        assert!(
            ac.check_move(&cfg, pos_move(0.0, 69.0625, 0.0, true), t)
                .is_none()
        );

        // Moving downward with on_ground = true on an off-1/64 Y (68.73) flags nofall (groundspoof).
        t += Duration::from_millis(50);
        let v = ac
            .check_move(&cfg, pos_move(0.0, 68.73, 0.0, true), t)
            .expect("off-1/64-grid downward on_ground should flag nofall");
        assert_eq!(v.check, "nofall");
        assert!(v.detail.contains("groundspoof"));
    }

    #[test]
    fn setback_cb_position_roundtrip_and_teleport_confirm_absorption() {
        // 1. Round-trip encode_cb_position for 1.20.2–1.21.1 and 1.21.2+.
        for proto in [p::V1_21, p::V1_21_2] {
            let tid = SETBACK_TELEPORT_ID_BASE + 7;
            let pkt = encode_cb_position(0x40, proto, 12.5, 64.0, -8.25, 90.0, -15.0, tid);
            assert_eq!(pkt.id, 0x40);
            let parsed = parse_cb_position(&pkt.data, proto).unwrap();
            assert_eq!((parsed.x, parsed.y, parsed.z), (12.5, 64.0, -8.25));
            assert!(!parsed.rel_x && !parsed.rel_y && !parsed.rel_z);
            assert_eq!(parse_cb_position_teleport_id(&pkt.data, proto), Some(tid));
        }

        // 2. ClickTP triggers setback to last_valid_pos, and teleport_confirm absorbs the setback ID.
        let mut cfg = enabled_cfg();
        cfg.action = "alert".into();
        cfg.setback = true;
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let mut t = after_join(base);

        assert!(
            ac.check_move(
                &cfg,
                MovePacket {
                    pos: Some((1.0, 64.0, 2.0)),
                    rot: Some((45.0, 10.0)),
                    on_ground: true,
                },
                t,
            )
            .is_none()
        );
        t += Duration::from_millis(50);
        let v = ac
            .check_move(&cfg, pos_move(20.0, 64.0, 2.0, true), t)
            .expect("ClickTP should flag");
        assert_eq!(v.check, "clicktp");
        let sb = v.setback.expect("setback should be issued");
        assert_eq!((sb.x, sb.y, sb.z), (1.0, 64.0, 2.0));
        assert_eq!((sb.yaw, sb.pitch), (45.0, 10.0));
        assert_eq!(sb.teleport_id, SETBACK_TELEPORT_ID_BASE);

        // Confirming the setback teleport ID is absorbed (returns true).
        assert!(ac.on_teleport_confirm(Some(sb.teleport_id), t));
        // Duplicate or backend teleport ID is NOT absorbed (returns false).
        assert!(!ac.on_teleport_confirm(Some(sb.teleport_id), t));
        assert!(!ac.on_teleport_confirm(Some(1), t));
    }

    #[test]
    fn highjump_takeoff_and_height_detection() {
        let mut cfg = enabled_cfg();
        cfg.action = "alert".into();
        let base = Instant::now();
        let mut t = after_join(base);

        // 1. Impossible jump takeoff (dy = 0.85 > 0.65) flags highjump + setback.
        let mut ac = AntiCheatState::new(base);
        assert!(
            ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), t)
                .is_none()
        );
        t += Duration::from_millis(50);
        let v = ac
            .check_move(&cfg, pos_move(0.0, 64.85, 0.0, false), t)
            .expect("dy=0.85 takeoff should flag highjump");
        assert_eq!(v.check, "highjump");
        assert_eq!(v.vl, 3);
        assert!(v.setback.is_some());

        // 2. Jump Boost II takeoff (dy = 0.62) passes cleanly.
        let mut ac_jb = AntiCheatState::new(base);
        let mut tj = after_join(base);
        assert!(
            ac_jb
                .check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), tj)
                .is_none()
        );
        tj += Duration::from_millis(50);
        assert!(
            ac_jb
                .check_move(&cfg, pos_move(0.0, 64.62, 0.0, false), tj)
                .is_none()
        );

        // 3. Mid-air height > 2.65 above launch_y flags highjump (isolate from fly/spider).
        let mut hj_cfg = cfg.clone();
        hj_cfg.fly = false;
        hj_cfg.spider = false;
        let mut ac_h = AntiCheatState::new(base);
        let mut th = after_join(base);
        assert!(
            ac_h.check_move(&hj_cfg, pos_move(0.0, 64.0, 0.0, true), th)
                .is_none()
        );
        let mut y = 64.0;
        let mut flagged = false;
        for _ in 0..8 {
            th += Duration::from_millis(50);
            y += 0.40;
            if let Some(v) = ac_h.check_move(&hj_cfg, pos_move(0.0, y, 0.0, false), th) {
                assert_eq!(v.check, "highjump");
                assert!(v.setback.is_some());
                flagged = true;
                break;
            }
        }
        assert!(flagged, "exceeding 2.65 blocks height should flag highjump");
    }

    #[test]
    fn step_detection_and_vanilla_step_allowed() {
        let mut cfg = enabled_cfg();
        cfg.action = "alert".into();
        let base = Instant::now();
        let mut t = after_join(base);
        let mut ac = AntiCheatState::new(base);

        assert!(
            ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), t)
                .is_none()
        );
        // Vanilla 0.5-block slab step passes.
        t += Duration::from_millis(50);
        assert!(
            ac.check_move(&cfg, pos_move(0.2, 64.5, 0.0, true), t)
                .is_none()
        );
        // Vanilla 0.6-block max step passes.
        t += Duration::from_millis(50);
        assert!(
            ac.check_move(&cfg, pos_move(0.4, 65.1, 0.0, true), t)
                .is_none()
        );
        // 0.75-block instant ground step flags "step" (+2 VL + setback).
        t += Duration::from_millis(50);
        let v = ac
            .check_move(&cfg, pos_move(0.6, 65.85, 0.0, true), t)
            .expect("dy=0.75 ground step should flag step");
        assert_eq!(v.check, "step");
        assert_eq!(v.vl, 2);
        assert!(v.setback.is_some());
    }

    #[test]
    fn spider_wall_climb_detected_and_vanilla_ladder_allowed() {
        let mut cfg = enabled_cfg();
        cfg.action = "alert".into();
        let base = Instant::now();

        // 1. Vanilla ladder climb (dy = 0.1176) never flags spider.
        let mut ac_ladder = AntiCheatState::new(base);
        let mut tl = after_join(base);
        let mut yl = 64.0;
        assert!(
            ac_ladder
                .check_move(&cfg, pos_move(0.0, yl, 0.0, true), tl)
                .is_none()
        );
        // Disable fly here only to confirm spider itself never flags on 0.1176 ladder climb.
        let mut ladder_cfg = cfg.clone();
        ladder_cfg.fly = false;
        for _ in 0..20 {
            tl += Duration::from_millis(50);
            yl += 0.1176;
            assert!(
                ac_ladder
                    .check_move(&ladder_cfg, pos_move(0.0, yl, 0.0, false), tl)
                    .is_none()
            );
        }

        // 2. Spider wall climb (dy = 0.20, horiz = 0.0) flags spider on tick 6 with setback.
        let mut ac = AntiCheatState::new(base);
        let mut t = after_join(base);
        let mut y = 64.0;
        assert!(
            ac.check_move(&cfg, pos_move(0.0, y, 0.0, true), t)
                .is_none()
        );
        let mut flagged = false;
        for _ in 0..8 {
            t += Duration::from_millis(50);
            y += 0.20;
            if let Some(v) = ac.check_move(&cfg, pos_move(0.0, y, 0.0, false), t) {
                assert_eq!(v.check, "spider");
                assert_eq!(v.vl, 2);
                assert!(v.setback.is_some());
                flagged = true;
                break;
            }
        }
        assert!(
            flagged,
            "sustained 0.20 b/tick wall climb should flag spider"
        );
    }

    #[test]
    fn reach_detection_creative_exempt_and_lag_compensation() {
        let mut cfg = enabled_cfg();
        cfg.action = "alert".into();
        let base = Instant::now();
        let t = after_join(base);
        let mut ac = AntiCheatState::new(base);

        // Player at (0, 64, 0) facing +Z (yaw = 0, pitch = 0).
        assert!(
            ac.check_move(
                &cfg,
                MovePacket {
                    pos: Some((0.0, 64.0, 0.0)),
                    rot: Some((0.0, 0.0)),
                    on_ground: true,
                },
                t,
            )
            .is_none()
        );

        // Unknown entity skips cleanly.
        assert!(ac.check_attack(&cfg, 999, t).is_none());

        // Spawn entity 10 at (0, 64, 3.0) -> eye-to-AABB dist = 2.4 <= 3.4 -> valid hit.
        ac.on_entity_spawn(10, 0.0, 64.0, 3.0);
        assert!(ac.check_attack(&cfg, 10, t).is_none());

        // Spawn entity 11 at (0, 64, 5.5) -> eye-to-AABB dist = 4.9 > 3.4 -> flags reach.
        ac.on_entity_spawn(11, 0.0, 64.0, 5.5);
        let v = ac
            .check_attack(&cfg, 11, t)
            .expect("4.9b attack should flag reach");
        assert_eq!(v.check, "reach");
        assert_eq!(v.vl, 3);
        assert!(v.setback.is_none());

        // Creative mode (gamemode = 1) is exempt from reach.
        ac.on_gamemode(1, t);
        assert!(ac.check_attack(&cfg, 11, t).is_none());
        ac.on_gamemode(0, t);

        // Lag compensation: entity 12 starts at z=3.0 (in range) then moves away to z=5.5,
        // still within the last 4 positions -> valid hit!
        let t_lag = t + Duration::from_millis(200);
        ac.on_entity_spawn(12, 0.0, 64.0, 3.0);
        ac.on_entity_rel_move(12, 0.0, 0.0, 1.5);
        ac.on_entity_rel_move(12, 0.0, 0.0, 1.0);
        assert!(
            ac.check_attack(&cfg, 12, t_lag).is_none(),
            "lag-compensated entity still has an in-range position in its last 4 positions"
        );
        // Push 2 more far moves so the initial z=3.0 drops out of the 4-position ring -> now flags reach.
        ac.on_entity_rel_move(12, 0.0, 0.0, 0.5);
        ac.on_entity_rel_move(12, 0.0, 0.0, 0.5);
        let v = ac
            .check_attack(&cfg, 12, t_lag + Duration::from_millis(50))
            .expect("once all 4 positions are out of range, reach should flag");
        assert_eq!(v.check, "reach");
    }

    #[test]
    fn killaura_multi_aura_and_back_attack() {
        let mut cfg = enabled_cfg();
        cfg.action = "alert".into();
        let base = Instant::now();
        let t = after_join(base);

        // 1. Multi-aura: attacking 3 distinct entities within 100ms flags killaura (+4 VL).
        let mut ac = AntiCheatState::new(base);
        assert!(
            ac.check_move(
                &cfg,
                MovePacket {
                    pos: Some((0.0, 64.0, 0.0)),
                    rot: Some((0.0, 0.0)),
                    on_ground: true,
                },
                t,
            )
            .is_none()
        );
        ac.on_entity_spawn(1, 0.0, 64.0, 2.0);
        ac.on_entity_spawn(2, 0.1, 64.0, 2.2);
        ac.on_entity_spawn(3, -0.1, 64.0, 2.1);

        assert!(ac.check_attack(&cfg, 1, t).is_none());
        assert!(
            ac.check_attack(&cfg, 2, t + Duration::from_millis(20))
                .is_none()
        );
        let v = ac
            .check_attack(&cfg, 3, t + Duration::from_millis(40))
            .expect("3 distinct targets in 40ms should flag killaura");
        assert_eq!(v.check, "killaura");
        assert_eq!(v.vl, 4);
        assert!(v.setback.is_none());

        // 2. Back-attack aura: player facing +Z attacks entity at z = -2.5 (behind player).
        let mut ac2 = AntiCheatState::new(base);
        assert!(
            ac2.check_move(
                &cfg,
                MovePacket {
                    pos: Some((0.0, 64.0, 0.0)),
                    rot: Some((0.0, 0.0)),
                    on_ground: true,
                },
                t,
            )
            .is_none()
        );
        ac2.on_entity_spawn(20, 0.0, 64.0, -2.5);
        let v = ac2
            .check_attack(&cfg, 20, t)
            .expect("attacking entity behind back should flag killaura");
        assert_eq!(v.check, "killaura");
        assert_eq!(v.vl, 3);
        assert!(v.detail.contains("back-attack"));
    }

    #[test]
    fn hitboxes_ray_miss_vs_valid_aim() {
        let mut cfg = enabled_cfg();
        cfg.action = "alert".into();
        let base = Instant::now();
        let t = after_join(base);
        let mut ac = AntiCheatState::new(base);

        // Player at (0, 64, 0) facing +Z (yaw = 0, pitch = 0).
        assert!(
            ac.check_move(
                &cfg,
                MovePacket {
                    pos: Some((0.0, 64.0, 0.0)),
                    rot: Some((0.0, 0.0)),
                    on_ground: true,
                },
                t,
            )
            .is_none()
        );
        // Entity off to the side at (2.0, 64.0, 2.0): in front (dot > 0), within reach (~2.2b),
        // but the +Z look ray misses its expanded AABB [1.25..2.75].
        ac.on_entity_spawn(30, 2.0, 64.0, 2.0);
        let v = ac
            .check_attack(&cfg, 30, t)
            .expect("ray missing expanded hitbox should flag hitboxes");
        assert_eq!(v.check, "hitboxes");
        assert_eq!(v.vl, 3);
        assert!(v.setback.is_none());

        // Turn toward (2.0, 64.0, 2.0) (yaw = -45 deg faces +X/+Z) -> valid hit!
        assert!(
            ac.check_move(
                &cfg,
                MovePacket {
                    pos: None,
                    rot: Some((-45.0, 0.0)),
                    on_ground: true,
                },
                t + Duration::from_millis(50),
            )
            .is_none()
        );
        assert!(
            ac.check_attack(&cfg, 30, t + Duration::from_millis(50))
                .is_none(),
            "aiming directly at target should pass hitboxes"
        );
    }

    #[test]
    fn entity_packet_parsers_roundtrip() {
        // spawn_entity
        let mut w = Writer::new();
        w.varint(77)
            .bytes(&[0u8; 16])
            .varint(128)
            .bytes(&1.5f64.to_be_bytes())
            .bytes(&64.0f64.to_be_bytes())
            .bytes(&(-3.25f64).to_be_bytes());
        assert_eq!(parse_cb_spawn_entity(&w.0), Some((77, 1.5, 64.0, -3.25)));

        // rel_entity_move
        let mut w = Writer::new();
        w.varint(77)
            .bytes(&2048i16.to_be_bytes())
            .bytes(&0i16.to_be_bytes())
            .bytes(&(-4096i16).to_be_bytes())
            .bool(true);
        assert_eq!(parse_cb_entity_rel_move(&w.0), Some((77, 0.5, 0.0, -1.0)));

        // entity_teleport (< 1.21.2)
        let mut w = Writer::new();
        w.varint(77)
            .bytes(&10.0f64.to_be_bytes())
            .bytes(&70.0f64.to_be_bytes())
            .bytes(&20.0f64.to_be_bytes())
            .bytes(&[0, 0, 1]);
        let (eid, sp) = parse_cb_entity_teleport(&w.0, p::V1_21).unwrap();
        assert_eq!(eid, 77);
        assert_eq!((sp.x, sp.y, sp.z), (10.0, 70.0, 20.0));
        assert!(!sp.rel_x && !sp.rel_y && !sp.rel_z);

        // entity_teleport (>= 1.21.2 with rel_x)
        let mut w = Writer::new();
        w.varint(77)
            .bytes(&2.0f64.to_be_bytes())
            .bytes(&70.0f64.to_be_bytes())
            .bytes(&20.0f64.to_be_bytes())
            .bytes(&0.0f64.to_be_bytes())
            .bytes(&0.0f64.to_be_bytes())
            .bytes(&0.0f64.to_be_bytes())
            .bytes(&0.0f32.to_be_bytes())
            .bytes(&0.0f32.to_be_bytes())
            .bytes(&0x01u32.to_be_bytes())
            .bool(true);
        let (eid, sp) = parse_cb_entity_teleport(&w.0, p::V1_21_2).unwrap();
        assert_eq!(eid, 77);
        assert!(sp.rel_x && !sp.rel_y && !sp.rel_z);

        // entity_position_sync
        let mut w = Writer::new();
        w.varint(77)
            .bytes(&5.0f64.to_be_bytes())
            .bytes(&65.0f64.to_be_bytes())
            .bytes(&6.0f64.to_be_bytes());
        assert_eq!(
            parse_cb_entity_position_sync(&w.0),
            Some((77, 5.0, 65.0, 6.0))
        );

        // remove_entities
        let mut w = Writer::new();
        w.varint(2).varint(77).varint(78);
        assert_eq!(parse_cb_remove_entities(&w.0), Some(vec![77, 78]));

        // interact attack (pre-26.1) vs interact right-click
        let mut w = Writer::new();
        w.varint(77).varint(1).bool(false);
        assert_eq!(parse_sb_interact_attack(&w.0, p::V1_21), Some(77));
        assert_eq!(parse_sb_interact_attack(&w.0, p::V26_1), None);

        let mut w = Writer::new();
        w.varint(77).varint(0).varint(0).bool(false);
        assert_eq!(parse_sb_interact_attack(&w.0, p::V1_21), None);

        // 26.1+ attack
        let mut w = Writer::new();
        w.varint(77);
        assert_eq!(parse_sb_attack(&w.0), Some(77));

        // 26.3 respawn gamemode (VarInt)
        let mut w = Writer::new();
        w.varint(0)
            .string("minecraft:overworld")
            .bytes(&0i64.to_be_bytes())
            .varint(1);
        assert_eq!(parse_cb_respawn_gamemode(&w.0, p::V26_3), Some(1));
    }
}
