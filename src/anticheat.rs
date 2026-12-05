//! Integrated, lightweight proxy-level anti-cheat.
//!
//! Inspects player movement and server state packets in Play to detect blatant
//! movement anomalies (`bad_packets`, `fly`, `nofall`, `speed`, `timer`) with
//! zero overhead when disabled, bypassed, or skipped for Bedrock players.

use std::collections::VecDeque;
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
    Some(r.bytes(1).ok()?[0])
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
    hover_ticks: u32,
    gravity_violations: u32,
    air_speed_violations: u32,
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
            hover_ticks: 0,
            gravity_violations: 0,
            air_speed_violations: 0,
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
        self.hover_ticks = 0;
        self.gravity_violations = 0;
        self.air_speed_violations = 0;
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
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
            self.nofall_ticks = 0;
        }
    }

    /// Updates gamemode from `play_cb_game_state_change` event 3.
    pub fn on_gamemode(&mut self, gamemode: u8, now: Instant) {
        self.gamemode = gamemode;
        if matches!(gamemode, 1 | 3) {
            self.flying_allowed = true;
            self.air_ticks = 0;
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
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
        self.hover_ticks = 0;
        self.gravity_violations = 0;
        self.air_speed_violations = 0;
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
        self.hover_ticks = 0;
        self.gravity_violations = 0;
        self.air_speed_violations = 0;
        self.nofall_ticks = 0;
        self.grant_grace(now, VELOCITY_GRACE);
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
                if in_grace || self.is_exempt_flight() {
                    self.nofall_ticks = 0;
                }
                return None;
            }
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
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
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
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
        } else {
            self.air_ticks = self.air_ticks.saturating_add(1);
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
            && matches!(check, "fly" | "speed" | "clicktp" | "blink" | "timer")
            && let Some((x, y, z)) = self.last_valid_pos
        {
            self.last_pos = Some((x, y, z));
            self.prev_dy = 0.0;
            self.prev_horiz = 0.0;
            self.air_ticks = 0;
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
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

        // Hover airborne for 20 ticks -> should flag fly.
        let mut flagged = false;
        for i in 1..=20 {
            t += Duration::from_millis(50);
            if let Some(v) = ac.check_move(&cfg, pos_move(i as f64 * 0.2, 65.0, 0.0, false), t) {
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

        // 3. Ground-spoofed vertical climb (on_ground = true, dy = 0.8)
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
                    pos: Some((0.0, 64.8, 0.0)),
                    rot: None,
                    on_ground: true,
                },
                after_grace + Duration::from_millis(50),
            )
            .expect("ground-spoofed climb should flag fly");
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
}
