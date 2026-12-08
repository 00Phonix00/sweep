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
const TIMER_TICK_MS: f64 = 50.0;
const TIMER_DRIFT_MS: f64 = 120.0;
const TIMER_THRESHOLD_MS: f64 = 120.0;
const MAX_PENDING_SETBACKS: usize = 32;
const MAX_TRACKED_ENTITIES: usize = 2048;
const ENTITY_POS_HISTORY: usize = 32;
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
    pending_teleports: u32,
    next_setback_id: i32,
    pending_setback_ids: VecDeque<i32>,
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
            pending_teleports: 0,
            next_setback_id: SETBACK_TELEPORT_ID_BASE,
            pending_setback_ids: VecDeque::with_capacity(8),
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
        self.pending_teleports = 0;
        self.pending_setback_ids.clear();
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
