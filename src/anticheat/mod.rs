//! Integrated, lightweight proxy-level anti-cheat.
//!
//! Inspects player movement, combat, and server state packets in Play to detect
//! blatant anomalies (`bad_packets`, `fly`, `nofall`, `speed`, `clicktp`, `blink`,
//! `timer`, `highjump`, `step`, `spider`, `reach`, `killaura`, `hitboxes`) with
//! zero overhead when disabled, bypassed, or skipped for Bedrock players.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use serde::Deserialize;

mod combat;
mod movement;
mod parse;
pub mod staff;
#[cfg(test)]
mod tests;

pub use parse::*;
pub use staff::{AcLogEntry, AcLogger, AcSnapshot, AlertLimiter, RecentFlag};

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
const ENTITY_POS_HISTORY: usize = 4;
const KILLAURA_WINDOW: Duration = Duration::from_millis(100);
const MAX_RECENT_ATTACKS: usize = 32;
const MAX_TRACKED_CHECKS: usize = 64;
const MAX_EXEMPT_CHECKS: usize = 64;

/// Starting teleport ID for Sweep-synthesized anti-cheat setback packets.
pub const SETBACK_TELEPORT_ID_BASE: i32 = 0x4000_0000;

/// Canonical list of known anti-cheat check names (used for config override validation,
/// `/ac checks`, `/ac exempt`, `/ac reset`, and plugin ops).
pub const KNOWN_CHECKS: &[&str] = &[
    "bad_packets",
    "fly",
    "nofall",
    "speed",
    "clicktp",
    "blink",
    "timer",
    "highjump",
    "step",
    "spider",
    "reach",
    "killaura",
    "hitboxes",
    "velocity",
    "autoclicker",
    "noswing",
    "multi_interact",
    "badpackets_slot",
    "badpackets_action",
    "aim",
    "inventory",
    "invalid_interact",
];

/// Returns `true` if `name` is in [`KNOWN_CHECKS`].
pub fn is_known_check(name: &str) -> bool {
    KNOWN_CHECKS.contains(&name)
}

/// Default alert format string (matches the legacy `[AC]` format, with `<count>` for repeats).
pub const DEFAULT_ALERT_FORMAT: &str =
    "&8[&cAC&8] &e<player> &7flagged &c<check> &8(VL <vl><count>) &7<detail>";

/// Per-check threshold and weight overrides (`[anticheat.checks.<check>]` in `sweep.toml`).
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CheckOverride {
    /// Minimum per-check VL before staff alerts are sent (default `1`).
    pub vl_alert: Option<u32>,
    /// Minimum per-check VL before movement setbacks are sent (default `0` = always).
    pub vl_setback: Option<u32>,
    /// Per-check VL threshold that triggers punishment (default = top-level `vl_kick`).
    pub punish_vl: Option<u32>,
    /// Multiplier applied to `add_vl` for this check (float, default `1.0`).
    pub weight: Option<f64>,
}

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
    /// Proxy console commands executed when a check's VL reaches its `punish_vl`.
    /// Supports `<player>`, `<uuid>`, `<check>`, `<vl>`, `<server>`.
    /// When empty and `action = "kick"`, uses the built-in kick behaviour.
    pub punish_commands: Vec<String>,
    /// Minimum seconds between punishments for the same player (0 disables cooldown).
    pub punish_cooldown_secs: u64,
    /// Minimum milliseconds between staff alerts for the same player and check (0 disables rate limit).
    pub alert_cooldown_ms: u64,
    /// Configurable staff alert format string (`<player>`, `<check>`, `<vl>`, `<detail>`, `<server>`, `<ping>`, `<count>`).
    pub alert_format: String,
    /// Path to the JSON-lines anti-cheat flag log file (empty string disables file logging).
    pub log_file: String,
    /// Per-check overrides (`[anticheat.checks.<check>]`).
    pub checks: BTreeMap<String, CheckOverride>,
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
            punish_commands: Vec::new(),
            punish_cooldown_secs: 30,
            alert_cooldown_ms: 1000,
            alert_format: DEFAULT_ALERT_FORMAT.into(),
            log_file: "logs/anticheat.log".into(),
            checks: BTreeMap::new(),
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
        for (idx, cmd) in self.punish_commands.iter().enumerate() {
            if cmd.trim().is_empty() {
                bail!("anticheat.punish_commands[{idx}] must not be empty");
            }
        }
        for (name, ov) in &self.checks {
            if !is_known_check(name) {
                bail!(
                    "unknown anticheat check override {:?} (known checks: {})",
                    name,
                    KNOWN_CHECKS.join(", ")
                );
            }
            if ov.punish_vl == Some(0) {
                bail!("anticheat.checks.{name}.punish_vl must be at least 1");
            }
            if let Some(w) = ov.weight
                && (!w.is_finite() || w < 0.0)
            {
                bail!("anticheat.checks.{name}.weight must be a non-negative finite number");
            }
        }
        Ok(())
    }

    pub fn kick_reason(&self, check: &str) -> String {
        self.kick_message.replace("<check>", check)
    }

    pub fn should_kick_action(&self) -> bool {
        self.action == "kick"
    }

    /// Minimum per-check VL required before emitting a staff alert (default `1`).
    pub fn check_vl_alert(&self, check: &str) -> u32 {
        self.checks.get(check).and_then(|c| c.vl_alert).unwrap_or(1)
    }

    /// Minimum per-check VL required before issuing a movement setback (default `0` = always).
    pub fn check_vl_setback(&self, check: &str) -> u32 {
        self.checks
            .get(check)
            .and_then(|c| c.vl_setback)
            .unwrap_or(0)
    }

    /// Per-check VL threshold that triggers punishment (default = top-level `vl_kick`).
    pub fn check_punish_vl(&self, check: &str) -> u32 {
        self.checks
            .get(check)
            .and_then(|c| c.punish_vl)
            .unwrap_or(self.vl_kick)
    }

    /// VL multiplier for `check` (default `1.0`).
    pub fn check_weight(&self, check: &str) -> f64 {
        self.checks.get(check).and_then(|c| c.weight).unwrap_or(1.0)
    }

    /// Whether a known check is currently enabled in top-level config, if it has a toggle.
    pub fn check_enabled(&self, check: &str) -> Option<bool> {
        match check {
            "bad_packets" => Some(self.bad_packets),
            "fly" => Some(self.fly),
            "nofall" => Some(self.nofall),
            "speed" => Some(self.speed),
            "clicktp" => Some(self.click_tp),
            "blink" => Some(self.blink),
            "timer" => Some(self.timer),
            "highjump" => Some(self.high_jump),
            "step" => Some(self.step),
            "spider" => Some(self.spider),
            "reach" => Some(self.reach),
            "killaura" => Some(self.killaura),
            "hitboxes" => Some(self.hitboxes),
            _ => None,
        }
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

/// Punishment action triggered when a check crosses its `punish_vl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViolationAction {
    /// No punishment (alert-only, below `punish_vl`, already punished this crossing, or on cooldown).
    None,
    /// Legacy direct disconnect (`punish_commands` is empty and `action = "kick"`).
    Kick,
    /// Run `cfg.punish_commands` through the proxy console executor.
    Commands,
}

/// A flagged anti-cheat violation.
#[derive(Debug, Clone, PartialEq)]
pub struct Violation {
    pub check: &'static str,
    pub detail: String,
    /// Per-check violation level after this flag.
    pub vl: u32,
    /// True when `action == ViolationAction::Kick` (kept for backward compatibility).
    pub should_kick: bool,
    /// Punishment action triggered by this flag.
    pub action: ViolationAction,
    /// True when `vl >= check_vl_alert(check)` and the player is not exempt.
    pub should_alert: bool,
    /// True when the player had an active temporary exemption covering `check`.
    pub exempt: bool,
    /// Previous punishment timestamp before this flag (used to roll back if a plugin cancels).
    pub prev_punish_at: Option<Instant>,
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

#[derive(Debug, Clone)]
struct CheckVl {
    vl: u32,
    last_decay: Instant,
    punished: bool,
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
    check_vls: HashMap<&'static str, CheckVl>,
    last_tick: Instant,
    last_punish_at: Option<Instant>,
    exempt_all_until: Option<Instant>,
    exempt_checks: HashMap<String, Instant>,
    vl_dirty: bool,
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
            check_vls: HashMap::new(),
            last_tick: now,
            last_punish_at: None,
            exempt_all_until: None,
            exempt_checks: HashMap::new(),
            vl_dirty: false,
        }
    }

    pub fn entity_id(&self) -> Option<i32> {
        self.entity_id
    }

    /// Total violation level summed across all checks.
    pub fn vl(&self) -> u32 {
        self.check_vls
            .values()
            .fold(0u32, |acc, e| acc.saturating_add(e.vl))
    }

    /// Current violation level for a specific check.
    pub fn check_vl(&self, check: &str) -> u32 {
        self.check_vls.get(check).map_or(0, |e| e.vl)
    }

    /// Sorted map of all non-zero per-check violation levels with their last decay timestamps.
    pub fn all_vls_with_decay(&self) -> BTreeMap<&'static str, (u32, Instant)> {
        self.check_vls
            .iter()
            .filter(|(_, e)| e.vl > 0)
            .map(|(&k, e)| (k, (e.vl, e.last_decay)))
            .collect()
    }

    /// Returns `true` if VL changed since the last call, clearing the dirty flag.
    pub fn take_vl_dirty(&mut self) -> bool {
        std::mem::take(&mut self.vl_dirty)
    }

    /// Clears VLs (and punishment-crossing state) for a single check or all checks.
    pub fn reset_vl(&mut self, check: Option<&str>) {
        match check {
            Some(name) => {
                if self.check_vls.remove(name).is_some() {
                    self.vl_dirty = true;
                }
            }
            None => {
                if !self.check_vls.is_empty() {
                    self.check_vls.clear();
                    self.vl_dirty = true;
                }
                self.last_punish_at = None;
            }
        }
    }

    /// Sets or clears a temporary exemption (global when `check` is `None`, or for a single check).
    pub fn set_exempt(&mut self, check: Option<&str>, until: Option<Instant>) {
        match check {
            None => {
                self.exempt_all_until = until;
                if until.is_none() {
                    self.exempt_checks.clear();
                }
            }
            Some(name) => match until {
                Some(deadline) => {
                    if self.exempt_checks.contains_key(name)
                        || self.exempt_checks.len() < MAX_EXEMPT_CHECKS
                    {
                        self.exempt_checks.insert(name.to_string(), deadline);
                    }
                }
                None => {
                    self.exempt_checks.remove(name);
                }
            },
        }
    }

    /// Returns `true` if `check` is covered by an active temporary exemption at `now`.
    pub fn is_exempt(&self, check: &str, now: Instant) -> bool {
        if self.exempt_all_until.is_some_and(|t| now < t) {
            return true;
        }
        self.exempt_checks.get(check).is_some_and(|&t| now < t)
    }

    /// Undoes the punishment-crossing marker if a plugin cancelled the triggering flag.
    pub fn undo_punish(&mut self, check: &str, prev_punish_at: Option<Instant>) {
        if let Some(entry) = self.check_vls.get_mut(check) {
            entry.punished = false;
        }
        self.last_punish_at = prev_punish_at;
    }

    /// Returns the timestamp of the last triggered punishment (used for rollback on cancel).
    pub fn last_punish_at(&self) -> Option<Instant> {
        self.last_punish_at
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
        self.last_tick = now;
        if self.exempt_all_until.is_some_and(|t| now >= t) {
            self.exempt_all_until = None;
        }
        if !self.exempt_checks.is_empty() {
            self.exempt_checks.retain(|_, &mut t| now < t);
        }
        if self.check_vls.is_empty() || cfg.vl_decay_secs == 0 {
            return;
        }
        let mut changed = false;
        for (&check, entry) in self.check_vls.iter_mut() {
            if entry.vl == 0 {
                entry.last_decay = now;
                entry.punished = false;
                continue;
            }
            let elapsed = now.saturating_duration_since(entry.last_decay).as_secs();
            let steps = elapsed / cfg.vl_decay_secs;
            if steps > 0 {
                let dec = steps.min(u64::from(u32::MAX)) as u32;
                entry.vl = entry.vl.saturating_sub(dec);
                changed = true;
                if entry.vl == 0 {
                    entry.last_decay = now;
                } else {
                    entry.last_decay += Duration::from_secs(steps * cfg.vl_decay_secs);
                }
                if entry.vl < cfg.check_punish_vl(check) {
                    entry.punished = false;
                }
            }
        }
        if changed {
            self.check_vls.retain(|_, e| e.vl > 0);
            self.vl_dirty = true;
        }
    }

    fn flag(
        &mut self,
        cfg: &AntiCheatConfig,
        check: &'static str,
        detail: String,
        add_vl: u32,
    ) -> Violation {
        let now = self.last_tick;
        let prev_punish_at = self.last_punish_at;
        if self.is_exempt(check, now) {
            let current = self.check_vl(check);
            return Violation {
                check,
                detail,
                vl: current,
                should_kick: false,
                action: ViolationAction::None,
                should_alert: false,
                exempt: true,
                prev_punish_at,
                setback: None,
            };
        }

        let weight = cfg.check_weight(check);
        let weighted_add = if (weight - 1.0).abs() <= f64::EPSILON {
            add_vl
        } else if weight <= 0.0 || add_vl == 0 {
            0
        } else {
            let scaled = (f64::from(add_vl) * weight).round();
            scaled.clamp(0.0, f64::from(u32::MAX)) as u32
        };

        let punish_vl = cfg.check_punish_vl(check);
        let has_commands = !cfg.punish_commands.is_empty();
        let wants_punish = has_commands || cfg.should_kick_action();
        let on_cooldown = cfg.punish_cooldown_secs > 0
            && self.last_punish_at.is_some_and(|t| {
                now.saturating_duration_since(t) < Duration::from_secs(cfg.punish_cooldown_secs)
            });

        let (check_vl, action) = if self.check_vls.contains_key(check)
            || self.check_vls.len() < MAX_TRACKED_CHECKS
        {
            let entry = self.check_vls.entry(check).or_insert_with(|| CheckVl {
                vl: 0,
                last_decay: now,
                punished: false,
            });
            entry.vl = entry.vl.saturating_add(weighted_add);
            if weighted_add > 0 {
                self.vl_dirty = true;
            }
            let act = if wants_punish && entry.vl >= punish_vl && !entry.punished && !on_cooldown {
                entry.punished = true;
                self.last_punish_at = Some(now);
                if has_commands {
                    ViolationAction::Commands
                } else {
                    ViolationAction::Kick
                }
            } else {
                ViolationAction::None
            };
            (entry.vl, act)
        } else {
            (weighted_add, ViolationAction::None)
        };

        let should_kick = action == ViolationAction::Kick;
        let should_alert = check_vl >= cfg.check_vl_alert(check);
        Violation {
            check,
            detail,
            vl: check_vl,
            should_kick,
            action,
            should_alert,
            exempt: false,
            prev_punish_at,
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
            && !v.exempt
            && !v.should_kick
            && v.vl >= cfg.check_vl_setback(check)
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
