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

pub mod aim;
mod blocks;
mod combat;
pub mod entities;
mod movement;
pub mod packets;
mod parse;
#[cfg(test)]
mod tests;
pub mod world;

pub use parse::*;

use combat::EntityTrack;

const MAX_COORD: f64 = 3.0e7;
const JOIN_GRACE: Duration = Duration::from_secs(3);
const TELEPORT_GRACE: Duration = Duration::from_secs(2);
const VELOCITY_GRACE: Duration = Duration::from_secs(2);
const PENDING_TELEPORT_TIMEOUT: Duration = Duration::from_secs(3);
const EXPIRED_TELEPORT_RETENTION: Duration = Duration::from_secs(30);
const ELYTRA_GRACE: Duration = Duration::from_secs(2);
const RIPTIDE_GRACE: Duration = Duration::from_secs(2);
const VERTICAL_EFFECT_GRACE: Duration = Duration::from_secs(1);
const VELOCITY_PENDING_TIMEOUT: Duration = Duration::from_secs(2);
const VELOCITY_MISS_WINDOW: Duration = Duration::from_secs(60);
const TIMER_TICK_MS: f64 = 50.0;
const TIMER_DRIFT_MS: f64 = 120.0;
const TIMER_THRESHOLD_MS: f64 = 120.0;
const MAX_PENDING_SETBACKS: usize = 32;
const MAX_PENDING_TELEPORTS: usize = 32;
const MAX_EXPIRED_TELEPORTS: usize = 16;
const MAX_TRACKED_EFFECTS: usize = 64;
const MAX_VELOCITY_MISSES: usize = 16;
const MAX_TRACKED_ENTITIES: usize = 2048;
const ENTITY_POS_HISTORY: usize = 32;
const KILLAURA_WINDOW: Duration = Duration::from_millis(100);
const MAX_RECENT_ATTACKS: usize = 32;

const DEFAULT_MOVEMENT_SPEED: f64 = 0.1;
const DEFAULT_JUMP_STRENGTH: f64 = 0.42;
const DEFAULT_GRAVITY: f64 = 0.08;
const DEFAULT_STEP_HEIGHT: f64 = 0.6;
const DEFAULT_SAFE_FALL_DISTANCE: f64 = 3.0;

/// Stable 0-indexed `minecraft:mob_effect` registry IDs across protocols 764–777.
pub mod effect_id {
    pub const SPEED: i32 = 0;
    pub const SLOWNESS: i32 = 1;
    pub const JUMP_BOOST: i32 = 7;
    pub const LEVITATION: i32 = 24;
    pub const SLOW_FALLING: i32 = 27;
    pub const DOLPHINS_GRACE: i32 = 29;
}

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
    /// Detect anti-knockback (ignoring vertical server entity velocity across repeated hits).
    pub velocity: bool,
    /// Detect melee attacks exceeding `max_reach` blocks (creative mode exempt).
    pub reach: bool,
    /// Maximum allowed eye-to-hitbox attack reach in blocks.
    pub max_reach: f64,
    /// Detect multi-target aura (>= 3 distinct entities in 100ms) and back-attacks.
    pub killaura: bool,
    /// Detect attacks whose look ray misses the target entity's generously expanded hitbox.
    pub hitboxes: bool,
    /// Track nearby chunks and block states per player so movement checks know about water, ladders, ice, etc.
    pub world_tracking: bool,
    /// Detect out-of-range or repeated serverbound held hotbar slot packets.
    pub badpackets_slot: bool,
    /// Detect invalid `entity_action` entity IDs, action IDs, or duplicate sprint transitions.
    pub badpackets_action: bool,
    /// Detect self-interact, attacks on unknown entities, and interacting while dead.
    pub invalid_interact: bool,
    /// Detect out-of-bounds container slots, excessive click rate, and clicks on unopen windows.
    pub inventory: bool,
    /// Detect combat aim anomalies (non-quantized pitch GCD, snap-attacks, rounded rotations).
    pub aim: bool,
    /// Detect sustained high click rates exceeding `max_cps` or machine-like constant click intervals.
    pub autoclicker: bool,
    /// Maximum allowed clicks (swings) per second before flagging `autoclicker`.
    pub max_cps: u32,
    /// Detect repeated attacks without a matching arm-swing packet within 50ms.
    pub noswing: bool,
    /// Detect attacking an entity while a non-inventory container screen is open.
    pub multi_interact: bool,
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
            velocity: true,
            reach: true,
            max_reach: 3.4,
            killaura: true,
            hitboxes: true,
            world_tracking: true,
            badpackets_slot: true,
            badpackets_action: true,
            invalid_interact: true,
            inventory: true,
            aim: true,
            autoclicker: true,
            max_cps: 20,
            noswing: true,
            multi_interact: true,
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
        if self.max_cps == 0 {
            bail!("anticheat.max_cps must be at least 1");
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

/// Result of processing a client `play_sb_teleport_confirm` packet.
#[derive(Debug, Clone, PartialEq)]
pub enum TeleportConfirmResult {
    /// Matched a Sweep-synthesized setback teleport; absorb (drop) the packet.
    AbsorbSetback,
    /// Matched a backend teleport (active or recently expired); forward to backend.
    AcceptBackend,
    /// Unknown or malformed teleport confirm (never sent by backend); drop and optionally flag.
    Unknown(Option<Violation>),
}

#[derive(Debug, Clone, Copy)]
struct ActiveEffect {
    amplifier: u8,
    expires_at: Option<Instant>,
}

#[derive(Debug, Clone, Copy)]
struct PendingTeleport {
    id: Option<i32>,
    sent_at: Instant,
}

#[derive(Debug, Clone, Copy)]
struct PendingVelocity {
    expected_vy: f64,
    remaining_packets: u8,
    max_observed_dy: f64,
    created_at: Instant,
}

/// Per-session anti-cheat state.
pub struct AntiCheatState {
    entity_id: Option<i32>,
    last_pos: Option<(f64, f64, f64)>,
    last_valid_pos: Option<(f64, f64, f64)>,
    last_rot: (f32, f32),
    prev_rot: Option<(f32, f32)>,
    has_rot: bool,
    sneaking: bool,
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
    pending_teleports: VecDeque<PendingTeleport>,
    expired_teleport_ids: VecDeque<(i32, Instant)>,
    expired_teleport_pending_flag: bool,
    unknown_teleport_confirms: u32,
    next_setback_id: i32,
    pending_setback_ids: VecDeque<i32>,
    effects: HashMap<i32, ActiveEffect>,
    vertical_effect_grace_until: Option<Instant>,
    attr_movement_speed: f64,
    attr_jump_strength: f64,
    attr_gravity: f64,
    attr_step_height: f64,
    attr_safe_fall_distance: f64,
    attr_movement_efficiency: f64,
    attr_water_movement_efficiency: f64,
    elytra_gliding: bool,
    elytra_grace_until: Option<Instant>,
    riptide_active: bool,
    riptide_grace_until: Option<Instant>,
    swimming: bool,
    vehicle_id: Option<i32>,
    dismount_desync_until: Option<Instant>,
    pending_velocity: Option<PendingVelocity>,
    velocity_misses: VecDeque<Instant>,
    entities: HashMap<i32, EntityTrack>,
    scalable_entities: usize,
    recent_attacks: VecDeque<(Instant, i32)>,
    last_multi_aura: Option<Instant>,
    digging: bool,
    swing_times: VecDeque<Instant>,
    high_cps_since: Option<Instant>,
    last_click_at: Option<Instant>,
    click_intervals_ms: VecDeque<f64>,
    last_unused_swing_at: Option<Instant>,
    pending_swing_attacks: VecDeque<Instant>,
    noswing_window: VecDeque<bool>,
    open_container_id: Option<i32>,
    container_attack_flagged: bool,
    vl: u32,
    last_vl_decay: Instant,
    packets: packets::PacketCheckState,
    aim: aim::AimState,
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
            prev_rot: None,
            has_rot: false,
            sneaking: false,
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
            pending_teleports: VecDeque::with_capacity(8),
            expired_teleport_ids: VecDeque::with_capacity(8),
            expired_teleport_pending_flag: false,
            unknown_teleport_confirms: 0,
            next_setback_id: SETBACK_TELEPORT_ID_BASE,
            pending_setback_ids: VecDeque::with_capacity(8),
            effects: HashMap::new(),
            vertical_effect_grace_until: None,
            attr_movement_speed: DEFAULT_MOVEMENT_SPEED,
            attr_jump_strength: DEFAULT_JUMP_STRENGTH,
            attr_gravity: DEFAULT_GRAVITY,
            attr_step_height: DEFAULT_STEP_HEIGHT,
            attr_safe_fall_distance: DEFAULT_SAFE_FALL_DISTANCE,
            attr_movement_efficiency: 0.0,
            attr_water_movement_efficiency: 0.0,
            elytra_gliding: false,
            elytra_grace_until: None,
            riptide_active: false,
            riptide_grace_until: None,
            swimming: false,
            vehicle_id: None,
            dismount_desync_until: None,
            pending_velocity: None,
            velocity_misses: VecDeque::new(),
            entities: HashMap::new(),
            scalable_entities: 0,
            recent_attacks: VecDeque::new(),
            last_multi_aura: None,
            digging: false,
            swing_times: VecDeque::new(),
            high_cps_since: None,
            last_click_at: None,
            click_intervals_ms: VecDeque::new(),
            last_unused_swing_at: None,
            pending_swing_attacks: VecDeque::new(),
            noswing_window: VecDeque::new(),
            open_container_id: None,
            container_attack_flagged: false,
            vl: 0,
            last_vl_decay: now,
            packets: packets::PacketCheckState::new(),
            aim: aim::AimState::new(),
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
        self.prev_rot = None;
        self.has_rot = false;
        self.sneaking = false;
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
        self.pending_teleports.clear();
        self.expired_teleport_ids.clear();
        self.expired_teleport_pending_flag = false;
        self.unknown_teleport_confirms = 0;
        self.pending_setback_ids.clear();
        self.effects.clear();
        self.vertical_effect_grace_until = None;
        self.attr_movement_speed = DEFAULT_MOVEMENT_SPEED;
        self.attr_jump_strength = DEFAULT_JUMP_STRENGTH;
        self.attr_gravity = DEFAULT_GRAVITY;
        self.attr_step_height = DEFAULT_STEP_HEIGHT;
        self.attr_safe_fall_distance = DEFAULT_SAFE_FALL_DISTANCE;
        self.attr_movement_efficiency = 0.0;
        self.attr_water_movement_efficiency = 0.0;
        self.elytra_gliding = false;
        self.elytra_grace_until = None;
        self.riptide_active = false;
        self.riptide_grace_until = None;
        self.swimming = false;
        self.vehicle_id = None;
        self.dismount_desync_until = None;
        self.pending_velocity = None;
        self.velocity_misses.clear();
        self.entities.clear();
        self.scalable_entities = 0;
        self.recent_attacks.clear();
        self.last_multi_aura = None;
        self.digging = false;
        self.swing_times.clear();
        self.high_cps_since = None;
        self.last_click_at = None;
        self.click_intervals_ms.clear();
        self.last_unused_swing_at = None;
        self.pending_swing_attacks.clear();
        self.noswing_window.clear();
        self.open_container_id = None;
        self.container_attack_flagged = false;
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
            self.flying_allowed = matches!(gm, 1 | 3);
        } else {
            self.flying_allowed = false;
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
            self.pending_velocity = None;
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
            self.pending_velocity = None;
        } else {
            self.flying_allowed = false;
            // Brief grace when leaving creative/spectator so a player mid-air can fall safely.
            self.grant_grace(now, TELEPORT_GRACE);
        }
    }

    /// Records a server-initiated teleport (`play_cb_position`) without an explicit teleport ID.
    pub fn on_server_position(&mut self, pos: ServerPosition, now: Instant) {
        self.on_server_position_with_id(pos, None, now);
    }

    /// Records a server-initiated teleport (`play_cb_position`) along with its `teleport_id`.
    pub fn on_server_position_with_id(
        &mut self,
        pos: ServerPosition,
        teleport_id: Option<i32>,
        now: Instant,
    ) {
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
        self.dismount_desync_until = None;
        self.pending_velocity = None;
        self.expire_pending_teleports(now);
        if self.pending_teleports.len() >= MAX_PENDING_TELEPORTS {
            self.pending_teleports.pop_front();
        }
        self.pending_teleports.push_back(PendingTeleport {
            id: teleport_id,
            sent_at: now,
        });
        self.grant_grace(now, TELEPORT_GRACE);
    }

    /// Expires pending backend teleports older than `PENDING_TELEPORT_TIMEOUT` (3s).
    pub(crate) fn expire_pending_teleports(&mut self, now: Instant) {
        while let Some(&front) = self.pending_teleports.front() {
            if now.saturating_duration_since(front.sent_at) >= PENDING_TELEPORT_TIMEOUT {
                self.pending_teleports.pop_front();
                if let Some(id) = front.id {
                    if self.expired_teleport_ids.len() >= MAX_EXPIRED_TELEPORTS {
                        self.expired_teleport_ids.pop_front();
                    }
                    self.expired_teleport_ids.push_back((id, now));
                }
                self.expired_teleport_pending_flag = true;
            } else {
                break;
            }
        }
        while let Some(&(_, expired_at)) = self.expired_teleport_ids.front() {
            if now.saturating_duration_since(expired_at) >= EXPIRED_TELEPORT_RETENTION {
                self.expired_teleport_ids.pop_front();
            } else {
                break;
            }
        }
    }

    /// Records a client teleport confirmation (`play_sb_teleport_confirm`) with full validation.
    ///
    /// - Matching a Sweep setback teleport returns `AbsorbSetback` (drop without forwarding).
    /// - Matching an active pending backend teleport grants `TELEPORT_GRACE` and returns `AcceptBackend`.
    /// - Matching a recently-expired backend teleport forwards (`AcceptBackend`) without granting grace.
    /// - Unknown / forged teleport confirms do NOT grant grace and flag `bad_packets` (VL 1, no kick on first).
    pub fn on_teleport_confirm_checked(
        &mut self,
        cfg: &AntiCheatConfig,
        teleport_id: Option<i32>,
        now: Instant,
    ) -> TeleportConfirmResult {
        self.decay_vl(cfg, now);
        self.expire_pending_teleports(now);

        if let Some(tid) = teleport_id {
            if let Some(pos) = self.pending_setback_ids.iter().position(|&id| id == tid) {
                self.pending_setback_ids.remove(pos);
                return TeleportConfirmResult::AbsorbSetback;
            }
            if let Some(pos) = self
                .pending_teleports
                .iter()
                .position(|pt| pt.id == Some(tid))
                .or_else(|| self.pending_teleports.iter().position(|pt| pt.id.is_none()))
            {
                self.pending_teleports.remove(pos);
                self.expired_teleport_pending_flag = false;
                self.grant_grace(now, TELEPORT_GRACE);
                return TeleportConfirmResult::AcceptBackend;
            }
            if let Some(pos) = self
                .expired_teleport_ids
                .iter()
                .position(|&(id, _)| id == tid)
            {
                self.expired_teleport_ids.remove(pos);
                self.expired_teleport_pending_flag = false;
                return TeleportConfirmResult::AcceptBackend;
            }
        }

        self.unknown_teleport_confirms = self.unknown_teleport_confirms.saturating_add(1);
        if cfg.bad_packets {
            let mut v = self.flag(
                cfg,
                "bad_packets",
                format!("unknown teleport_confirm id={teleport_id:?}"),
                1,
            );
            if self.unknown_teleport_confirms == 1 {
                v.should_kick = false;
            }
            TeleportConfirmResult::Unknown(Some(v))
        } else {
            TeleportConfirmResult::Unknown(None)
        }
    }

    /// Records a client teleport confirmation (`play_sb_teleport_confirm`).
    ///
    /// Returns `true` if `teleport_id` matches a Sweep-synthesized setback teleport and
    /// should be absorbed (dropped) at the proxy rather than forwarded to the backend.
    /// Only grants `TELEPORT_GRACE` when matching a known pending backend teleport.
    pub fn on_teleport_confirm(&mut self, teleport_id: Option<i32>, now: Instant) -> bool {
        self.expire_pending_teleports(now);
        if let Some(tid) = teleport_id {
            if let Some(pos) = self.pending_setback_ids.iter().position(|&id| id == tid) {
                self.pending_setback_ids.remove(pos);
                return true;
            }
            if let Some(pos) = self
                .pending_teleports
                .iter()
                .position(|pt| pt.id == Some(tid))
                .or_else(|| self.pending_teleports.iter().position(|pt| pt.id.is_none()))
            {
                self.pending_teleports.remove(pos);
                self.expired_teleport_pending_flag = false;
                self.grant_grace(now, TELEPORT_GRACE);
            } else if let Some(pos) = self
                .expired_teleport_ids
                .iter()
                .position(|&(id, _)| id == tid)
            {
                self.expired_teleport_ids.remove(pos);
                self.expired_teleport_pending_flag = false;
            }
        }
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

    /// Records parsed knockback/velocity `(vx, vy, vz)` in blocks/tick applied to the player.
    ///
    /// Always grants `VELOCITY_GRACE`, and arms the anti-knockback velocity check when `vy > 0.1`
    /// and the player is not in an exempt movement state.
    pub fn on_velocity_vec(&mut self, _vx: f64, vy: f64, _vz: f64, now: Instant) {
        self.on_velocity(now);
        self.expire_pending_teleports(now);
        self.prune_effects(now);
        if vy.is_finite()
            && vy > 0.1
            && !self.is_exempt_flight()
            && self.vehicle_id.is_none()
            && !self.is_elytra_exempt(now)
            && !self.is_riptide_exempt(now)
            && !self.swimming
            && !self.has_vertical_effect_or_grace(now)
            && self.pending_teleports.is_empty()
        {
            self.pending_velocity = Some(PendingVelocity {
                expected_vy: vy,
                remaining_packets: 3,
                max_observed_dy: f64::NEG_INFINITY,
                created_at: now,
            });
        }
    }

    /// Records an explosion packet (`play_cb_explosion`), granting velocity grace when knockback is present.
    pub fn on_explosion(&mut self, knockback: Option<(f64, f64, f64)>, now: Instant) {
        if let Some((kx, ky, kz)) = knockback
            && kx.is_finite()
            && ky.is_finite()
            && kz.is_finite()
            && (kx * kx + ky * ky + kz * kz) > 1e-12
        {
            self.on_velocity(now);
        }
    }

    /// Records a potion effect applied to the player (`play_cb_entity_effect`).
    pub fn on_entity_effect(
        &mut self,
        effect_id: i32,
        amplifier: u8,
        duration_ticks: i32,
        now: Instant,
    ) {
        if duration_ticks == 0 {
            self.on_remove_entity_effect(effect_id, now);
            return;
        }
        let expires_at = if duration_ticks < 0 {
            None
        } else {
            let capped_ticks = (duration_ticks as u64).min(10_000_000);
            Some(now + Duration::from_millis(capped_ticks * 50))
        };
        if self.effects.contains_key(&effect_id) || self.effects.len() < MAX_TRACKED_EFFECTS {
            self.effects.insert(
                effect_id,
                ActiveEffect {
                    amplifier,
                    expires_at,
                },
            );
        }
        if matches!(effect_id, effect_id::LEVITATION | effect_id::SLOW_FALLING) {
            self.air_ticks = 0;
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.spider_ticks = 0;
            self.nofall_ticks = 0;
            self.pending_velocity = None;
        }
    }

    /// Records removal of a potion effect from the player (`play_cb_remove_entity_effect`).
    pub fn on_remove_entity_effect(&mut self, effect_id: i32, now: Instant) {
        self.effects.remove(&effect_id);
        if matches!(effect_id, effect_id::LEVITATION | effect_id::SLOW_FALLING) {
            self.extend_vertical_effect_grace(now + VERTICAL_EFFECT_GRACE);
            self.air_ticks = 0;
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.spider_ticks = 0;
            self.nofall_ticks = 0;
        }
    }

    /// Updates tracked player attributes from `play_cb_update_attributes`.
    pub fn on_update_attributes(&mut self, updates: &[(AttributeKind, f64)]) {
        for &(kind, val) in updates {
            if !val.is_finite() {
                continue;
            }
            match kind {
                AttributeKind::MovementSpeed => self.attr_movement_speed = val.max(0.0),
                AttributeKind::JumpStrength => self.attr_jump_strength = val.max(0.0),
                AttributeKind::Gravity => self.attr_gravity = val.max(0.0),
                AttributeKind::StepHeight => self.attr_step_height = val.max(0.0),
                AttributeKind::SafeFallDistance => self.attr_safe_fall_distance = val.max(0.0),
                AttributeKind::MovementEfficiency => self.attr_movement_efficiency = val.max(0.0),
                AttributeKind::WaterMovementEfficiency => {
                    self.attr_water_movement_efficiency = val.max(0.0);
                }
            }
        }
    }

    /// Updates tracked player entity metadata flags (`elytra`, `riptide`, `swimming`) from `play_cb_entity_metadata`.
    pub fn on_entity_metadata(&mut self, flags: EntityMetadataFlags, now: Instant) {
        if let Some(sf) = flags.shared_flags {
            let gliding = (sf & 0x80) != 0;
            if gliding || (self.elytra_gliding && !gliding) {
                self.extend_elytra_grace(now + ELYTRA_GRACE);
                self.air_ticks = 0;
                self.air_launch_y = None;
                self.hover_ticks = 0;
                self.gravity_violations = 0;
                self.air_speed_violations = 0;
                self.spider_ticks = 0;
                self.nofall_ticks = 0;
                self.speed_ticks = 0;
                self.blink_burst_start = None;
                self.blink_burst_packets = 0;
                self.blink_burst_dist = 0.0;
                self.pending_velocity = None;
            }
            self.elytra_gliding = gliding;
            self.swimming = (sf & 0x10) != 0;
            if self.swimming {
                self.hover_ticks = 0;
                self.gravity_violations = 0;
                self.spider_ticks = 0;
                self.nofall_ticks = 0;
                self.pending_velocity = None;
            }
        }
        if let Some(lf) = flags.living_flags {
            let riptide = (lf & 0x04) != 0;
            if riptide || (self.riptide_active && !riptide) {
                self.extend_riptide_grace(now + RIPTIDE_GRACE);
                self.air_ticks = 0;
                self.air_launch_y = None;
                self.hover_ticks = 0;
                self.gravity_violations = 0;
                self.air_speed_violations = 0;
                self.spider_ticks = 0;
                self.nofall_ticks = 0;
                self.speed_ticks = 0;
                self.blink_burst_start = None;
                self.blink_burst_packets = 0;
                self.blink_burst_dist = 0.0;
                self.pending_velocity = None;
            }
            self.riptide_active = riptide;
        }
    }

    /// Updates vehicle riding state from `play_cb_set_passengers`.
    pub fn on_set_passengers(&mut self, vehicle_id: i32, passengers: &[i32], now: Instant) {
        let Some(self_id) = self.entity_id else {
            return;
        };
        if passengers.contains(&self_id) {
            self.vehicle_id = Some(vehicle_id);
            self.dismount_desync_until = None;
            self.air_ticks = 0;
            self.air_launch_y = None;
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
            self.spider_ticks = 0;
            self.nofall_ticks = 0;
            self.speed_ticks = 0;
            self.pending_velocity = None;
        } else if self.vehicle_id == Some(vehicle_id) {
            self.on_vehicle_dismount(now);
        }
    }

    /// Handles vehicle entity destruction (`play_cb_remove_entities`) if the player was riding one of them.
    pub fn on_vehicle_entities_removed(&mut self, entity_ids: &[i32], now: Instant) {
        if self.vehicle_id.is_some_and(|v| entity_ids.contains(&v)) {
            self.on_vehicle_dismount(now);
        }
    }

    fn on_vehicle_dismount(&mut self, now: Instant) {
        self.vehicle_id = None;
        self.last_pos = None;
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
        self.pending_velocity = None;
        self.dismount_desync_until = Some(now + TELEPORT_GRACE);
        self.grant_grace(now, TELEPORT_GRACE);
    }

    pub(crate) fn prune_effects(&mut self, now: Instant) {
        let mut grant_vertical_until: Option<Instant> = None;
        self.effects.retain(|&id, eff| {
            if let Some(exp) = eff.expires_at
                && now >= exp
            {
                if matches!(id, effect_id::LEVITATION | effect_id::SLOW_FALLING) {
                    let until = exp + VERTICAL_EFFECT_GRACE;
                    grant_vertical_until = Some(match grant_vertical_until {
                        Some(prev) if prev > until => prev,
                        _ => until,
                    });
                }
                return false;
            }
            true
        });
        if let Some(until) = grant_vertical_until {
            self.extend_vertical_effect_grace(until);
        }
    }

    pub(crate) fn effect_level(&self, id: i32, now: Instant) -> u32 {
        let Some(eff) = self.effects.get(&id) else {
            return 0;
        };
        if eff.expires_at.is_some_and(|exp| now >= exp) {
            return 0;
        }
        u32::from(eff.amplifier) + 1
    }

    pub(crate) fn has_vertical_effect_or_grace(&self, now: Instant) -> bool {
        self.effect_level(effect_id::LEVITATION, now) > 0
            || self.effect_level(effect_id::SLOW_FALLING, now) > 0
            || self.vertical_effect_grace_until.is_some_and(|t| now < t)
    }

    pub(crate) fn is_elytra_exempt(&self, now: Instant) -> bool {
        self.elytra_gliding || self.elytra_grace_until.is_some_and(|t| now < t)
    }

    pub(crate) fn is_riptide_exempt(&self, now: Instant) -> bool {
        self.riptide_active || self.riptide_grace_until.is_some_and(|t| now < t)
    }

    pub(crate) fn is_in_vehicle_or_dismount(&self, now: Instant) -> bool {
        self.vehicle_id.is_some() || self.dismount_desync_until.is_some_and(|t| now < t)
    }

    fn extend_vertical_effect_grace(&mut self, until: Instant) {
        self.vertical_effect_grace_until = Some(match self.vertical_effect_grace_until {
            Some(existing) if existing > until => existing,
            _ => until,
        });
    }

    fn extend_elytra_grace(&mut self, until: Instant) {
        self.elytra_grace_until = Some(match self.elytra_grace_until {
            Some(existing) if existing > until => existing,
            _ => until,
        });
    }

    fn extend_riptide_grace(&mut self, until: Instant) {
        self.riptide_grace_until = Some(match self.riptide_grace_until {
            Some(existing) if existing > until => existing,
            _ => until,
        });
    }

    fn is_exempt_flight(&self) -> bool {
        self.flying_allowed || matches!(self.gamemode, 1 | 3)
    }

    fn in_grace(&self, now: Instant) -> bool {
        !self.pending_teleports.is_empty() || self.grace_until.is_some_and(|t| now < t)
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
