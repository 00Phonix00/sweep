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

pub mod aim;
mod blocks;
mod combat;
pub mod elytra;
pub mod entities;
pub mod hardness;
pub mod interact;
pub mod latency;
mod movement;
pub mod packets;
mod parse;
pub mod staff;
#[cfg(test)]
mod tests;
pub mod vehicle;
pub mod world;

pub use parse::*;
pub use staff::{AcLogEntry, AcLogger, AcSnapshot, AlertLimiter, RecentFlag};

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
/// One client tick: each movement packet advances the client's clock by this much.
const TIMER_TICK: Duration = Duration::from_millis(50);
/// How far below the last acknowledged transaction's send time the client clock may fall
/// (client tick-scheduling jitter).
const TIMER_DRIFT: Duration = Duration::from_millis(120);
/// How far ahead of real time the client clock may run before `timer` flags.
const TIMER_THRESHOLD_MS: f64 = 120.0;
/// Clock floor slack (behind real time) before the first transaction reply anchors the clock.
const TIMER_UNSYNCED_SLACK: Duration = Duration::from_millis(1000);
/// The client clock never lags real time by more than this, even if the last acknowledged
/// transaction is older: a client that stops answering pings cannot bank time for a burst.
/// Legit bursts after network freezes longer than this may flag once.
const TIMER_MAX_BANK: Duration = Duration::from_secs(5);
/// Minimum spacing of periodic clock-sync pings sent while the player moves.
pub(crate) const TIMER_CLOCK_PING_INTERVAL: Duration = Duration::from_millis(250);
const MAX_PENDING_SETBACKS: usize = 32;
const MAX_PENDING_TELEPORTS: usize = 32;
const MAX_EXPIRED_TELEPORTS: usize = 16;
const MAX_TRACKED_EFFECTS: usize = 64;
const MAX_VELOCITY_MISSES: usize = 16;
const MAX_TRACKED_ENTITIES: usize = 2048;
const ENTITY_POS_HISTORY: usize = 32;
const KILLAURA_WINDOW: Duration = Duration::from_millis(100);
const MAX_RECENT_ATTACKS: usize = 32;
const MAX_TRACKED_CHECKS: usize = 64;
const MAX_EXEMPT_CHECKS: usize = 64;

const DEFAULT_MOVEMENT_SPEED: f64 = 0.1;
const DEFAULT_JUMP_STRENGTH: f64 = 0.42;
const DEFAULT_GRAVITY: f64 = 0.08;
const DEFAULT_STEP_HEIGHT: f64 = 0.6;
const DEFAULT_SAFE_FALL_DISTANCE: f64 = 3.0;
const DEFAULT_ENTITY_INTERACTION_RANGE: f64 = 3.0;
const MEDIUM_LEAVE_GRACE: Duration = Duration::from_millis(500);
const BUBBLE_LEAVE_GRACE: Duration = Duration::from_millis(1000);
const ICE_GRACE: Duration = Duration::from_secs(1);
const BOUNCE_BASE_GRACE_MS: u64 = 1500;
const BOUNCE_MAX_GRACE_MS: u64 = 4000;
const PHASE_BUFFER_WINDOW: Duration = Duration::from_secs(2);

/// Stable 0-indexed `minecraft:mob_effect` registry IDs across protocols 764–777.
pub mod effect_id {
    pub const SPEED: i32 = 0;
    pub const SLOWNESS: i32 = 1;
    pub const HASTE: i32 = 2;
    pub const MINING_FATIGUE: i32 = 3;
    pub const JUMP_BOOST: i32 = 7;
    pub const LEVITATION: i32 = 24;
    pub const SLOW_FALLING: i32 = 27;
    pub const DOLPHINS_GRACE: i32 = 29;
}

/// Starting teleport ID for Sweep-synthesized anti-cheat setback packets.
pub const SETBACK_TELEPORT_ID_BASE: i32 = 0x4000_0000;

/// Canonical list of known anti-cheat check names (used for config override validation,
/// `/ac checks`, `/ac exempt`, `/ac reset`, and plugin ops).
/// Checks that only alert by default (see [`AntiCheatConfig::check_punish_vl`]).
pub const ALERT_ONLY_CHECKS: &[&str] = &["aim", "scaffold"];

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
    "phase",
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
    "elytra",
    "vehicle",
    "fastbreak",
    "nuker",
    "block_reach",
    "wallinteract",
    "fastplace",
    "scaffold",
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
    /// Detect phasing horizontally into full solid blocks when world tracking is active.
    pub phase: bool,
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
    /// Detect elytra-fly hacks (hovering, constant-altitude fast flight, unboosted climbing, speed).
    pub elytra: bool,
    /// Detect boat/mount speed hacks and boat/mount fly.
    pub vehicle: bool,
    /// Detect breaking non-instant blocks faster than the fastest legitimate vanilla tool/Haste bound, or finishing without starting.
    pub fastbreak: bool,
    /// Detect breaking more than 2 distinct block positions within 50ms or breaking blocks past ~6 blocks.
    pub nuker: bool,
    /// Detect digging or interacting with blocks beyond vanilla block interaction reach.
    pub block_reach: bool,
    /// Detect digging or interacting with blocks occluded by a full solid block.
    pub wallinteract: bool,
    /// Detect sustained `use_item_on` rates above 10/s for 2 seconds.
    pub fastplace: bool,
    /// Detect scaffold-bridging heuristics (alert-only by default).
    pub scaffold: bool,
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
            phase: true,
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
            elytra: true,
            vehicle: true,
            fastbreak: true,
            nuker: true,
            block_reach: true,
            wallinteract: true,
            fastplace: true,
            scaffold: true,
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
        if self.max_cps == 0 {
            bail!("anticheat.max_cps must be at least 1");
        }
        for (idx, cmd) in self.punish_commands.iter().enumerate() {
            if cmd.trim().is_empty() {
                bail!("anticheat.punish_commands[{idx}] must not be empty");
            }
            if cmd.chars().any(|c| matches!(c, '\n' | '\r' | '\0')) {
                bail!("anticheat.punish_commands[{idx}] must not contain newlines or NUL bytes");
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
    ///
    /// Heuristic checks listed in [`ALERT_ONLY_CHECKS`] never punish unless a `punish_vl` is set
    /// for them explicitly: they can misfire for unusual but legit input (e.g. trackpads).
    pub fn check_punish_vl(&self, check: &str) -> u32 {
        match self.checks.get(check).and_then(|c| c.punish_vl) {
            Some(vl) => vl,
            None if ALERT_ONLY_CHECKS.contains(&check) => u32::MAX,
            None => self.vl_kick,
        }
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
            "phase" => Some(self.phase),
            "velocity" => Some(self.velocity),
            "reach" => Some(self.reach),
            "killaura" => Some(self.killaura),
            "hitboxes" => Some(self.hitboxes),
            "autoclicker" => Some(self.autoclicker),
            "noswing" => Some(self.noswing),
            "multi_interact" => Some(self.multi_interact),
            "badpackets_slot" => Some(self.badpackets_slot),
            "badpackets_action" => Some(self.badpackets_action),
            "aim" => Some(self.aim),
            "inventory" => Some(self.inventory),
            "invalid_interact" => Some(self.invalid_interact),
            "elytra" => Some(self.elytra),
            "vehicle" => Some(self.vehicle),
            "fastbreak" => Some(self.fastbreak),
            "nuker" => Some(self.nuker),
            "block_reach" => Some(self.block_reach),
            "wallinteract" => Some(self.wallinteract),
            "fastplace" => Some(self.fastplace),
            "scaffold" => Some(self.scaffold),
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

/// Synthesized vehicle setback target sent back to the client via `play_cb_vehicle_move`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleSetback {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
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
    pub vehicle_setback: Option<VehicleSetback>,
    pub(crate) prev_vl: u32,
    pub(crate) prev_punished: bool,
    pub(crate) prev_last_pos: Option<(f64, f64, f64)>,
    pub(crate) prev_vehicle_pos: Option<(f64, f64, f64)>,
}

/// Decoded serverbound movement packet payload.
#[derive(Debug, Clone, Copy)]
pub struct MovePacket {
    pub pos: Option<(f64, f64, f64)>,
    pub rot: Option<(f32, f32)>,
    pub on_ground: bool,
}

/// Block environment sampled around a player movement transition.
///
/// When world tracking is inactive or touches unloaded/unknown blocks, `known` is `false`
/// (see [`MoveEnv::unknown`]) and movement checks fall back to pattern heuristics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MoveEnv {
    /// Block flags touching the player body AABB (expanded slightly horizontally) at the old position.
    pub old: world::EnvFlags,
    /// Block flags touching the player body AABB (expanded slightly horizontally) at the new position.
    pub new: world::EnvFlags,
    /// Block flags immediately below the player's feet (`[y - 0.55, y - 1e-4]`) at the new position.
    pub below: world::EnvFlags,
    /// Whether a solid/supportive block exists under the player's feet at the new position (`None` = unknown).
    pub solid_below: Option<bool>,
    /// Whether the shrunk player AABB overlapped a full `SOLID` block at the old position.
    pub old_in_solid: bool,
    /// Whether the shrunk player AABB overlaps a full `SOLID` block at the new position.
    pub new_in_solid: bool,
    /// True when world tracking is active and all sampled cells are loaded and known.
    pub known: bool,
}

impl MoveEnv {
    /// Environment used when world tracking is inactive, unsupported, or touches unloaded chunks.
    pub const fn unknown() -> Self {
        let unk = world::EnvFlags {
            water: false,
            lava: false,
            bubble_column: false,
            climbable: false,
            slime: false,
            honey: false,
            bed: false,
            ice: false,
            cobweb: false,
            powder_snow: false,
            soul_sand: false,
            sweet_berry: false,
            solid: false,
            short: false,
            tall: false,
            unknown: true,
        };
        Self {
            old: unk,
            new: unk,
            below: unk,
            solid_below: None,
            old_in_solid: false,
            new_in_solid: false,
            known: false,
        }
    }

    /// Samples the tracked block world for a movement transition from `old_pos` to `new_pos`.
    pub fn sample(
        world: &world::World,
        old_pos: Option<(f64, f64, f64)>,
        new_pos: (f64, f64, f64),
        player_height: f64,
    ) -> Self {
        if !world.is_supported() {
            return Self::unknown();
        }
        // Horizontal expansion (+0.05) catches honey-wall sliding and ladder edge contact.
        // Starting min_y at `y + 0.07` (world::touching subtracts 0.001 -> y + 0.069) stays
        // above a honey floor top (0.9375 + 0.069 > 1.0) while still intersecting water surfaces
        // (0.8889 + 0.069 < 1.0) and all body-level blocks at floor(y).
        let body_env = |x: f64, y: f64, z: f64| {
            let hw = world::PLAYER_HALF_WIDTH + 0.05;
            world.touching(
                (x - hw, y + 0.07, z - hw),
                (x + hw, y + player_height + 0.02, z + hw),
            )
        };
        let new = body_env(new_pos.0, new_pos.1, new_pos.2);
        let old = match old_pos {
            Some((ox, oy, oz)) => body_env(ox, oy, oz),
            None => new,
        };
        let foot_hw = world::PLAYER_HALF_WIDTH + 0.01;
        let below = world.touching_below(new_pos.0, new_pos.1, new_pos.2, foot_hw);
        let solid_below = world.solid_below(new_pos.0, new_pos.1, new_pos.2, foot_hw);
        let old_solid = match old_pos {
            Some((ox, oy, oz)) => world.overlaps_solid_full(ox, oy, oz, player_height),
            None => Some(false),
        };
        let new_solid = world.overlaps_solid_full(new_pos.0, new_pos.1, new_pos.2, player_height);
        let known = !old.unknown
            && !new.unknown
            && !below.unknown
            && solid_below.is_some()
            && old_solid.is_some()
            && new_solid.is_some();
        Self {
            old,
            new,
            below,
            solid_below,
            old_in_solid: old_solid.unwrap_or(false),
            new_in_solid: new_solid.unwrap_or(false),
            known,
        }
    }

    /// Samples the tracked block world around a vehicle movement transition (wider boat-compatible AABB).
    pub fn sample_vehicle(
        world: &world::World,
        old_pos: Option<(f64, f64, f64)>,
        new_pos: (f64, f64, f64),
    ) -> Self {
        if !world.is_supported() {
            return Self::unknown();
        }
        // Camel half-width is 0.85 (boat is 0.6875, horse is 0.70): use 0.88 so ledge-standing
        // camels and boats don't report `solid_below == Some(false)` while grounded.
        let hw = 0.88;
        let body_env = |x: f64, y: f64, z: f64| {
            world.touching((x - hw, y - 0.15, z - hw), (x + hw, y + 1.0, z + hw))
        };
        let new = body_env(new_pos.0, new_pos.1, new_pos.2);
        let old = match old_pos {
            Some((ox, oy, oz)) => body_env(ox, oy, oz),
            None => new,
        };
        let below = world.touching(
            (new_pos.0 - hw, new_pos.1 - 0.8, new_pos.2 - hw),
            (new_pos.0 + hw, new_pos.1 - 1e-4, new_pos.2 + hw),
        );
        let solid_below = world.solid_below(new_pos.0, new_pos.1, new_pos.2, hw);
        let known = !old.unknown && !new.unknown && !below.unknown && solid_below.is_some();
        Self {
            old,
            new,
            below,
            solid_below,
            old_in_solid: false,
            new_in_solid: false,
            known,
        }
    }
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
#[allow(clippy::large_enum_variant)]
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
    prev_rot: Option<(f32, f32)>,
    has_rot: bool,
    sneaking: bool,
    on_ground: bool,
    prev_dy: f64,
    prev_horiz: f64,
    air_ticks: u32,
    air_launch_y: Option<f64>,
    air_peak_y: Option<f64>,
    hover_ticks: u32,
    gravity_violations: u32,
    air_speed_violations: u32,
    spider_ticks: u32,
    nofall_ticks: u32,
    ground_spoof_ticks: u32,
    phase_ticks: u32,
    phase_last_at: Option<Instant>,
    speed_ticks: u32,
    medium_grace_until: Option<Instant>,
    bubble_grace_until: Option<Instant>,
    bounce_grace_until: Option<Instant>,
    ice_grace_until: Option<Instant>,
    /// The client's logical clock for the `timer` check (advances one tick per movement
    /// packet, floored by the last acknowledged transaction).
    timer_clock: Option<Instant>,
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
    attr_entity_interaction_range: f64,
    attr_block_interaction_range: Option<f64>,
    attr_block_break_speed: f64,
    attr_mining_efficiency: f64,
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
    packets: packets::PacketCheckState,
    aim: aim::AimState,
    latency: latency::TransactionTracker,
    elytra: elytra::ElytraState,
    vehicle: vehicle::VehicleState,
    kb_horiz: f64,
    kb_vy: f64,
    kb_ticks: u8,
    interact: interact::InteractState,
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
            prev_rot: None,
            has_rot: false,
            sneaking: false,
            on_ground: true,
            prev_dy: 0.0,
            prev_horiz: 0.0,
            air_ticks: 0,
            air_launch_y: None,
            air_peak_y: None,
            hover_ticks: 0,
            gravity_violations: 0,
            air_speed_violations: 0,
            spider_ticks: 0,
            nofall_ticks: 0,
            ground_spoof_ticks: 0,
            phase_ticks: 0,
            phase_last_at: None,
            speed_ticks: 0,
            medium_grace_until: None,
            bubble_grace_until: None,
            bounce_grace_until: None,
            ice_grace_until: None,
            timer_clock: None,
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
            attr_entity_interaction_range: DEFAULT_ENTITY_INTERACTION_RANGE,
            attr_block_interaction_range: None,
            attr_block_break_speed: 1.0,
            attr_mining_efficiency: 0.0,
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
            packets: packets::PacketCheckState::new(),
            aim: aim::AimState::new(),
            latency: latency::TransactionTracker::new(),
            elytra: elytra::ElytraState::new(),
            vehicle: vehicle::VehicleState::new(),
            kb_horiz: 0.0,
            kb_vy: 0.0,
            kb_ticks: 0,
            interact: interact::InteractState::new(),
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

    /// Last observed player feet position, used to sample world environment across moves.
    pub fn last_pos(&self) -> Option<(f64, f64, f64)> {
        self.last_pos
    }

    /// Current approximate player collision height based on tracked pose flags.
    pub fn player_height(&self) -> f64 {
        if self.swimming || self.elytra_gliding {
            0.6
        } else if self.sneaking {
            1.5
        } else {
            world::PLAYER_HEIGHT
        }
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

    /// Undoes the punishment-crossing marker if a plugin cancels or suppresses a punishment.
    pub fn undo_punish(&mut self, check: &str, prev_punish_at: Option<Instant>) {
        if let Some(entry) = self.check_vls.get_mut(check) {
            entry.punished = false;
        }
        self.last_punish_at = prev_punish_at;
    }

    /// Fully rolls back state mutated by a flagged [`Violation`] (VL increment, punishment
    /// crossing/timestamp, and any movement setback rewrite / pending setback ID) when a plugin
    /// cancels `anticheat_flag` or a fresh bypass check succeeds.
    pub fn rollback_violation(&mut self, v: &Violation) {
        if v.exempt {
            return;
        }
        if v.prev_vl == 0 {
            self.check_vls.remove(v.check);
        } else if let Some(entry) = self.check_vls.get_mut(v.check) {
            entry.vl = v.prev_vl;
            entry.punished = v.prev_punished;
        }
        if v.action != ViolationAction::None {
            self.last_punish_at = v.prev_punish_at;
        }
        if let Some(sb) = v.setback {
            if let Some(pos) = self
                .pending_setback_ids
                .iter()
                .position(|&id| id == sb.teleport_id)
            {
                self.pending_setback_ids.remove(pos);
            }
            if let Some(prev_pos) = v.prev_last_pos {
                self.last_pos = Some(prev_pos);
                self.last_valid_pos = Some(prev_pos);
            }
        }
        if v.vehicle_setback.is_some()
            && let Some(prev_pos) = v.prev_vehicle_pos
        {
            self.vehicle.last_pos = Some(prev_pos);
            self.vehicle.last_valid_pos = Some(prev_pos);
        }
    }

    /// Returns the timestamp of the last triggered punishment (used for rollback on cancel).
    pub fn last_punish_at(&self) -> Option<Instant> {
        self.last_punish_at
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
        self.air_peak_y = None;
        self.hover_ticks = 0;
        self.gravity_violations = 0;
        self.air_speed_violations = 0;
        self.spider_ticks = 0;
        self.nofall_ticks = 0;
        self.ground_spoof_ticks = 0;
        self.phase_ticks = 0;
        self.phase_last_at = None;
        self.speed_ticks = 0;
        self.medium_grace_until = None;
        self.bubble_grace_until = None;
        self.bounce_grace_until = None;
        self.ice_grace_until = None;
        self.timer_clock = None;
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
        self.attr_entity_interaction_range = DEFAULT_ENTITY_INTERACTION_RANGE;
        self.attr_block_interaction_range = None;
        self.attr_block_break_speed = 1.0;
        self.attr_mining_efficiency = 0.0;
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
        self.packets.reset();
        self.aim.reset();
        self.latency.on_config_start();
        self.elytra.reset();
        self.vehicle.reset();
        self.kb_horiz = 0.0;
        self.kb_vy = 0.0;
        self.kb_ticks = 0;
        self.interact.reset();
        self.grant_grace(now, JOIN_GRACE);
    }

    /// Returns the measured transaction round-trip time, if at least one proxy ping/pong completed.
    pub fn transaction_rtt(&self) -> Option<Duration> {
        self.latency.rtt()
    }

    /// Returns the measured transaction RTT in milliseconds, if available.
    pub fn transaction_rtt_ms(&self) -> Option<u32> {
        self.latency.rtt_ms()
    }

    /// Number of currently unacknowledged proxy transactions.
    pub fn pending_transactions(&self) -> usize {
        self.latency.pending_len()
    }

    /// Whether transaction compensation has fallen back to time-based graces due to timeouts.
    pub fn is_transaction_fallback(&self) -> bool {
        self.latency.is_fallback()
    }

    /// Whether any proxy transaction ping has ever been sent in this session.
    ///
    /// Once true, matching proxy-reserved `play_sb_pong` packets must still be swallowed even if
    /// anticheat is disabled via `/reload` or the player gains the bypass permission mid-session.
    #[inline]
    pub fn has_sent_proxy_pings(&self) -> bool {
        self.latency.ever_used()
    }

    /// Whether any Sweep-synthesized setback teleport confirmations are still in flight.
    #[inline]
    pub fn has_pending_setbacks(&self) -> bool {
        !self.pending_setback_ids.is_empty()
    }

    /// Absorbs a Sweep-synthesized setback teleport confirm even when anticheat checks are
    /// disabled or bypassed mid-session. Returns `true` if the packet should be dropped.
    pub fn try_absorb_setback_confirm(&mut self, teleport_id: i32) -> bool {
        if let Some(pos) = self
            .pending_setback_ids
            .iter()
            .position(|&id| id == teleport_id)
        {
            self.pending_setback_ids.remove(pos);
            return true;
        }
        false
    }

    /// Returns `true` if a `play_cb_set_passengers` packet mounts or dismounts this player
    /// (including against a pending unacknowledged mount).
    pub fn set_passengers_involves_self(&self, vehicle_id: i32, passengers: &[i32]) -> bool {
        let Some(self_id) = self.entity_id else {
            return false;
        };
        passengers.contains(&self_id)
            || self.vehicle_id == Some(vehicle_id)
            || self.latency.has_pending_mount(vehicle_id, self_id)
    }

    /// Returns `true` if `play_cb_remove_entities` destroys this player's current or pending vehicle.
    pub fn remove_entities_involves_vehicle(&self, entity_ids: &[i32]) -> bool {
        self.vehicle_id.is_some_and(|v| entity_ids.contains(&v))
            || self
                .entity_id
                .is_some_and(|sid| self.latency.has_pending_vehicle_in(entity_ids, sid))
    }

    /// Queues a physics-changing backend event behind a proxy play `ping` transaction.
    ///
    /// Returns `Some(ping_id)` when the caller should inject a `play_cb_ping` immediately after
    /// forwarding the backend packet to the client. Returns `None` when in timeout fallback mode
    /// or when the pending queue reached `MAX_PENDING_TRANSACTIONS`, applying the event via
    /// time-based fallback grace instead.
    pub fn queue_transaction(
        &mut self,
        event: latency::TransactionEvent,
        now: Instant,
    ) -> Option<i32> {
        // Track pending backend teleports immediately so `play_sb_teleport_confirm` validation
        // matches even if the client confirms before replying to our transaction ping.
        if let latency::TransactionEvent::ServerPosition { teleport_id, .. } = &event {
            self.expire_pending_teleports(now);
            if self.pending_teleports.len() >= MAX_PENDING_TELEPORTS {
                self.pending_teleports.pop_front();
            }
            self.pending_teleports.push_back(PendingTeleport {
                id: *teleport_id,
                sent_at: now,
            });
        }
        if let Some(id) = self.latency.queue(event.clone(), now) {
            return Some(id);
        }
        self.apply_transaction_event_fallback(event, now);
        None
    }

    /// Queues a periodic clock-sync transaction while the player moves (at most every
    /// [`TIMER_CLOCK_PING_INTERVAL`]), returning its ID to send as `play_cb_ping`. Its reply
    /// anchors the `timer` check's client clock.
    pub fn maybe_clock_ping(&mut self, cfg: &AntiCheatConfig, now: Instant) -> Option<i32> {
        if !cfg.timer
            || !self
                .latency
                .wants_clock_ping(now, TIMER_CLOCK_PING_INTERVAL)
        {
            return None;
        }
        self.latency.queue(latency::TransactionEvent::Clock, now)
    }

    /// Handles a client `play_sb_pong` matching a proxy-reserved transaction ID.
    ///
    /// Applies every confirmed state change up through `tx_id` in FIFO order and updates the
    /// measured transaction RTT.
    pub fn on_transaction_pong(
        &mut self,
        cfg: &AntiCheatConfig,
        tx_id: i32,
        now: Instant,
    ) -> Option<Violation> {
        self.decay_vl(cfg, now);
        let events = self.latency.on_pong(tx_id, now);
        for ev in events {
            self.apply_transaction_event_exact(ev, now);
        }
        None
    }

    /// Checks for unanswered proxy transactions older than 5 seconds.
    ///
    /// On timeout, drains pending events using time-based fallback graces, enters fallback mode,
    /// and flags `bad_packets` ("no transaction reply") once with low VL.
    pub(crate) fn check_transaction_timeouts(
        &mut self,
        cfg: &AntiCheatConfig,
        now: Instant,
    ) -> Option<Violation> {
        let (events, should_flag) = self.latency.check_timeout(now)?;
        for ev in events {
            self.apply_transaction_event_fallback(ev, now);
        }
        if should_flag && cfg.bad_packets {
            return Some(self.flag(cfg, "bad_packets", "no transaction reply (>30s)".into(), 1));
        }
        None
    }

    fn reset_transient_air_state(&mut self) {
        self.prev_dy = 0.0;
        self.prev_horiz = 0.0;
        self.air_ticks = 0;
        self.air_launch_y = None;
        self.air_peak_y = None;
        self.hover_ticks = 0;
        self.gravity_violations = 0;
        self.air_speed_violations = 0;
        self.spider_ticks = 0;
        self.nofall_ticks = 0;
        self.ground_spoof_ticks = 0;
        self.phase_ticks = 0;
        self.phase_last_at = None;
        self.speed_ticks = 0;
        self.blink_burst_start = None;
        self.blink_burst_packets = 0;
        self.blink_burst_dist = 0.0;
    }

    fn apply_kb_allowance(&mut self, horiz: f64, vy: f64) {
        if horiz.is_finite() {
            self.kb_horiz = self.kb_horiz.max(horiz.max(0.0) + 0.15);
        }
        if vy.is_finite() && vy > 0.0 {
            self.kb_vy = self.kb_vy.max(vy + 0.05);
        }
        self.kb_ticks = 20;
    }

    /// Applies a backend physics event at the exact moment the client's `pong` confirms it,
    /// avoiding blind time-based grace windows.
    fn apply_transaction_event_exact(&mut self, event: latency::TransactionEvent, now: Instant) {
        match event {
            latency::TransactionEvent::Clock => {}
            latency::TransactionEvent::Velocity { vx, vy, vz } => {
                self.reset_transient_air_state();
                if self.elytra_gliding {
                    self.elytra.on_external_impulse();
                } else {
                    self.elytra.on_setback();
                }
                let kh = (vx * vx + vz * vz).sqrt();
                self.apply_kb_allowance(kh, vy);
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
                        remaining_packets: 2,
                        max_observed_dy: f64::NEG_INFINITY,
                        created_at: now,
                    });
                }
            }
            latency::TransactionEvent::VelocityUntyped => {
                self.on_velocity(now);
            }
            latency::TransactionEvent::Explosion { kx, ky, kz } => {
                self.reset_transient_air_state();
                if self.elytra_gliding {
                    self.elytra.on_external_impulse();
                } else {
                    self.elytra.on_setback();
                }
                let kh = (kx * kx + kz * kz).sqrt() + 0.5;
                self.apply_kb_allowance(kh, ky.max(0.0) + 0.25);
            }
            latency::TransactionEvent::EntityEffect {
                effect_id,
                amplifier,
                duration_ticks,
            } => {
                self.on_entity_effect(effect_id, amplifier, duration_ticks, now);
            }
            latency::TransactionEvent::RemoveEntityEffect { effect_id } => {
                self.effects.remove(&effect_id);
                if matches!(effect_id, effect_id::LEVITATION | effect_id::SLOW_FALLING) {
                    self.reset_transient_air_state();
                }
            }
            latency::TransactionEvent::UpdateAttributes(updates) => {
                self.on_update_attributes(&updates);
            }
            latency::TransactionEvent::Abilities { flying_allowed } => {
                let was_flying = self.flying_allowed;
                self.on_abilities(flying_allowed);
                if was_flying && !flying_allowed {
                    self.reset_transient_air_state();
                }
            }
            latency::TransactionEvent::Gamemode { gamemode } => {
                self.gamemode = gamemode;
                self.flying_allowed = matches!(gamemode, 1 | 3);
                self.reset_transient_air_state();
                if self.flying_allowed {
                    self.pending_velocity = None;
                }
            }
            latency::TransactionEvent::EntityMetadata(flags) => {
                if let Some(sf) = flags.shared_flags {
                    let gliding = (sf & 0x80) != 0;
                    if gliding && !self.elytra_gliding {
                        self.elytra.start_glide(now);
                        self.reset_transient_air_state();
                        self.pending_velocity = None;
                    } else if !gliding && self.elytra_gliding {
                        let residual_h = self.elytra.last_horiz();
                        let residual_vy = self.elytra.last_dy().max(0.0);
                        self.elytra.end_glide();
                        self.reset_transient_air_state();
                        self.apply_kb_allowance(residual_h, residual_vy);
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
                    if riptide && !self.riptide_active {
                        self.reset_transient_air_state();
                        self.elytra.on_setback();
                        self.pending_velocity = None;
                    } else if !riptide && self.riptide_active {
                        self.reset_transient_air_state();
                        self.elytra.on_setback();
                        self.apply_kb_allowance(2.5, 1.5);
                        self.pending_velocity = None;
                    }
                    self.riptide_active = riptide;
                }
            }
            latency::TransactionEvent::SetPassengers {
                vehicle_id,
                passengers,
            } => {
                let Some(self_id) = self.entity_id else {
                    return;
                };
                if passengers.contains(&self_id) {
                    self.vehicle_id = Some(vehicle_id);
                    self.dismount_desync_until = None;
                    let init_pos = self.entities.get(&vehicle_id).map(|t| t.current());
                    self.vehicle.on_mount(init_pos);
                    self.reset_transient_air_state();
                    self.pending_velocity = None;
                } else if self.vehicle_id == Some(vehicle_id) {
                    self.vehicle_id = None;
                    self.vehicle.reset();
                    self.last_pos = None;
                    self.reset_transient_air_state();
                    self.medium_grace_until = None;
                    self.bubble_grace_until = None;
                    self.bounce_grace_until = None;
                    self.ice_grace_until = None;
                    self.pending_velocity = None;
                }
            }
            latency::TransactionEvent::VehicleRemoved { entity_ids } => {
                if self.vehicle_id.is_some_and(|v| entity_ids.contains(&v)) {
                    self.vehicle_id = None;
                    self.vehicle.reset();
                    self.last_pos = None;
                    self.reset_transient_air_state();
                    self.medium_grace_until = None;
                    self.bubble_grace_until = None;
                    self.bounce_grace_until = None;
                    self.ice_grace_until = None;
                    self.pending_velocity = None;
                }
            }
            latency::TransactionEvent::Respawn { gamemode } => {
                if let Some(gm) = gamemode {
                    self.gamemode = gm;
                    self.flying_allowed = matches!(gm, 1 | 3);
                } else {
                    self.flying_allowed = false;
                }
                self.last_pos = None;
                self.last_valid_pos = None;
                self.prev_rot = None;
                self.has_rot = false;
                self.sneaking = false;
                self.on_ground = true;
                self.reset_transient_air_state();
                self.elytra.on_setback();
                self.medium_grace_until = None;
                self.bubble_grace_until = None;
                self.bounce_grace_until = None;
                self.ice_grace_until = None;
                self.timer_clock = None;
                self.last_move_at = None;
                self.pending_teleports.clear();
                self.expired_teleport_ids.clear();
                self.expired_teleport_pending_flag = false;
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
                self.attr_entity_interaction_range = DEFAULT_ENTITY_INTERACTION_RANGE;
                self.attr_block_interaction_range = None;
                self.attr_block_break_speed = 1.0;
                self.attr_mining_efficiency = 0.0;
                self.elytra_gliding = false;
                self.elytra_grace_until = None;
                self.elytra.reset();
                self.riptide_active = false;
                self.riptide_grace_until = None;
                self.swimming = false;
                self.vehicle_id = None;
                self.vehicle.reset();
                self.dismount_desync_until = None;
                self.pending_velocity = None;
                self.kb_horiz = 0.0;
                self.kb_vy = 0.0;
                self.kb_ticks = 0;
                self.entities.clear();
                self.scalable_entities = 0;
                self.recent_attacks.clear();
                self.digging = false;
                self.packets.reset();
                self.aim.reset();
                self.interact.reset();
            }
            latency::TransactionEvent::ServerPosition { pos, .. } => {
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
                self.reset_transient_air_state();
                self.elytra.on_setback();
                self.medium_grace_until = None;
                self.bubble_grace_until = None;
                self.bounce_grace_until = None;
                self.ice_grace_until = None;
                self.dismount_desync_until = None;
                self.pending_velocity = None;
                self.kb_horiz = 0.0;
                self.kb_vy = 0.0;
                self.kb_ticks = 0;
            }
            latency::TransactionEvent::VehicleServerMove { x, y, z } => {
                self.vehicle.on_server_move(x, y, z);
            }
        }
    }

    /// Applies a backend physics event using legacy time-based grace windows (used on 5s timeout
    /// fallback or when `MAX_PENDING_TRANSACTIONS` is exceeded).
    fn apply_transaction_event_fallback(&mut self, event: latency::TransactionEvent, now: Instant) {
        match event {
            latency::TransactionEvent::Clock => {}
            latency::TransactionEvent::Velocity { vx, vy, vz } => {
                self.on_velocity_vec(vx, vy, vz, now);
            }
            latency::TransactionEvent::VelocityUntyped => {
                self.on_velocity(now);
            }
            latency::TransactionEvent::Explosion { kx, ky, kz } => {
                self.on_explosion(Some((kx, ky, kz)), now);
            }
            latency::TransactionEvent::EntityEffect {
                effect_id,
                amplifier,
                duration_ticks,
            } => {
                self.on_entity_effect(effect_id, amplifier, duration_ticks, now);
            }
            latency::TransactionEvent::RemoveEntityEffect { effect_id } => {
                self.on_remove_entity_effect(effect_id, now);
            }
            latency::TransactionEvent::UpdateAttributes(updates) => {
                self.on_update_attributes(&updates);
            }
            latency::TransactionEvent::Abilities { flying_allowed } => {
                self.on_abilities(flying_allowed);
            }
            latency::TransactionEvent::Gamemode { gamemode } => {
                self.on_gamemode(gamemode, now);
            }
            latency::TransactionEvent::EntityMetadata(flags) => {
                self.on_entity_metadata(flags, now);
            }
            latency::TransactionEvent::SetPassengers {
                vehicle_id,
                passengers,
            } => {
                self.on_set_passengers(vehicle_id, &passengers, now);
            }
            latency::TransactionEvent::VehicleRemoved { entity_ids } => {
                self.on_vehicle_entities_removed(&entity_ids, now);
            }
            latency::TransactionEvent::Respawn { gamemode } => {
                self.on_respawn(gamemode, now);
            }
            latency::TransactionEvent::ServerPosition { pos, .. } => {
                // Pending teleport was already recorded on queue_transaction; apply position + grace.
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
                self.reset_transient_air_state();
                self.grant_grace(now, TELEPORT_GRACE);
            }
            latency::TransactionEvent::VehicleServerMove { x, y, z } => {
                self.vehicle.on_server_move(x, y, z);
            }
        }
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
            self.air_peak_y = None;
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
            self.spider_ticks = 0;
            self.nofall_ticks = 0;
            self.ground_spoof_ticks = 0;
            self.phase_ticks = 0;
            self.phase_last_at = None;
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
            self.air_peak_y = None;
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
            self.spider_ticks = 0;
            self.nofall_ticks = 0;
            self.ground_spoof_ticks = 0;
            self.phase_ticks = 0;
            self.phase_last_at = None;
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
        self.air_peak_y = None;
        self.hover_ticks = 0;
        self.gravity_violations = 0;
        self.air_speed_violations = 0;
        self.spider_ticks = 0;
        self.nofall_ticks = 0;
        self.ground_spoof_ticks = 0;
        self.phase_ticks = 0;
        self.phase_last_at = None;
        self.elytra.on_setback();
        self.medium_grace_until = None;
        self.bubble_grace_until = None;
        self.bounce_grace_until = None;
        self.ice_grace_until = None;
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
                self.aim.on_teleport();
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
                if !self.latency.is_active() {
                    self.grant_grace(now, TELEPORT_GRACE);
                }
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
                if v.action != ViolationAction::None {
                    self.undo_punish("bad_packets", v.prev_punish_at);
                    v.action = ViolationAction::None;
                }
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
                self.aim.on_teleport();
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
                if !self.latency.is_active() {
                    self.grant_grace(now, TELEPORT_GRACE);
                }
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
        self.air_peak_y = None;
        self.hover_ticks = 0;
        self.gravity_violations = 0;
        self.air_speed_violations = 0;
        self.spider_ticks = 0;
        self.nofall_ticks = 0;
        self.ground_spoof_ticks = 0;
        self.phase_ticks = 0;
        self.phase_last_at = None;
        self.elytra.on_setback();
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
                AttributeKind::EntityInteractionRange => {
                    self.attr_entity_interaction_range = val.clamp(0.0, 64.0);
                }
                AttributeKind::BlockInteractionRange => {
                    self.attr_block_interaction_range = Some(val.clamp(0.0, 64.0));
                }
                AttributeKind::BlockBreakSpeed => {
                    self.attr_block_break_speed = val.clamp(0.0, 1024.0);
                }
                AttributeKind::MiningEfficiency => {
                    self.attr_mining_efficiency = val.clamp(0.0, 1024.0);
                }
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
            if gliding && !self.elytra_gliding {
                self.elytra.start_glide(now);
            } else if !gliding && self.elytra_gliding {
                self.elytra.end_glide();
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
                self.elytra.on_setback();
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
            let init_pos = self.entities.get(&vehicle_id).map(|t| t.current());
            self.vehicle.on_mount(init_pos);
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
        self.vehicle.reset();
        self.last_pos = None;
        self.prev_dy = 0.0;
        self.prev_horiz = 0.0;
        self.air_ticks = 0;
        self.air_launch_y = None;
        self.air_peak_y = None;
        self.hover_ticks = 0;
        self.gravity_violations = 0;
        self.air_speed_violations = 0;
        self.spider_ticks = 0;
        self.nofall_ticks = 0;
        self.ground_spoof_ticks = 0;
        self.phase_ticks = 0;
        self.phase_last_at = None;
        self.speed_ticks = 0;
        self.medium_grace_until = None;
        self.bubble_grace_until = None;
        self.bounce_grace_until = None;
        self.ice_grace_until = None;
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

    pub(crate) fn in_medium_grace(&self, now: Instant) -> bool {
        self.medium_grace_until.is_some_and(|t| now < t)
    }

    pub(crate) fn in_bubble_grace(&self, now: Instant) -> bool {
        self.bubble_grace_until.is_some_and(|t| now < t)
    }

    pub(crate) fn in_bounce_grace(&self, now: Instant) -> bool {
        self.bounce_grace_until.is_some_and(|t| now < t)
    }

    pub(crate) fn in_ice_grace(&self, now: Instant) -> bool {
        self.ice_grace_until.is_some_and(|t| now < t)
    }

    pub(crate) fn extend_medium_grace(&mut self, until: Instant) {
        self.medium_grace_until = Some(match self.medium_grace_until {
            Some(existing) if existing > until => existing,
            _ => until,
        });
    }

    pub(crate) fn extend_bubble_grace(&mut self, until: Instant) {
        self.bubble_grace_until = Some(match self.bubble_grace_until {
            Some(existing) if existing > until => existing,
            _ => until,
        });
    }

    pub(crate) fn extend_bounce_grace(&mut self, until: Instant) {
        self.bounce_grace_until = Some(match self.bounce_grace_until {
            Some(existing) if existing > until => existing,
            _ => until,
        });
    }

    pub(crate) fn extend_ice_grace(&mut self, until: Instant) {
        self.ice_grace_until = Some(match self.ice_grace_until {
            Some(existing) if existing > until => existing,
            _ => until,
        });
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
            let prev_punished = self.check_vls.get(check).is_some_and(|e| e.punished);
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
                vehicle_setback: None,
                prev_vl: current,
                prev_punished,
                prev_last_pos: None,
                prev_vehicle_pos: None,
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

        let (prev_vl, prev_punished) = self
            .check_vls
            .get(check)
            .map_or((0, false), |e| (e.vl, e.punished));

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
            vehicle_setback: None,
            prev_vl,
            prev_punished,
            prev_last_pos: None,
            prev_vehicle_pos: None,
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
                "fly"
                    | "speed"
                    | "clicktp"
                    | "blink"
                    | "timer"
                    | "highjump"
                    | "step"
                    | "spider"
                    | "phase"
                    | "elytra"
            )
            && let Some((x, y, z)) = self.last_valid_pos
        {
            v.prev_last_pos = self.last_pos;
            self.last_pos = Some((x, y, z));
            self.prev_dy = 0.0;
            self.prev_horiz = 0.0;
            self.air_ticks = 0;
            self.air_launch_y = None;
            self.air_peak_y = None;
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
            self.spider_ticks = 0;
            self.ground_spoof_ticks = 0;
            self.phase_ticks = 0;
            self.phase_last_at = None;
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
