//! Block-interaction anti-cheat checks using the tracked block world:
//! `fastbreak`, `nuker`, `block_reach`, `wallinteract`, `fastplace`, and `scaffold`.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::combat::{look_vector, point_to_aabb_dist};
use super::hardness::{BlockHardness, ToolCategory};
use super::latency::PendingPhysicsUnion;
use super::world::{self, RaycastHit};
use super::{AntiCheatConfig, AntiCheatState, Violation, effect_id};
use crate::protocol::Reader;
use crate::versions::p;

const FASTBREAK_WINDOW: Duration = Duration::from_secs(30);
const FASTBREAK_BUFFER: usize = 3;
const FASTBREAK_MIN_JITTER_MS: u64 = 50;
const FASTBREAK_MAX_JITTER_MS: u64 = 250;

const NUKER_WINDOW: Duration = Duration::from_millis(50);
const NUKER_BURST_IMMEDIATE: usize = 4;
const NUKER_BURST_BUFFERED: usize = 3;
const NUKER_BURST_BUFFER_WINDOW: Duration = Duration::from_secs(10);
const NUKER_BURST_BUFFER_COUNT: usize = 2;
const NUKER_MIN_DIST: f64 = 6.0;
const MAX_RECENT_BREAKS: usize = 32;

const BLOCK_REACH_MARGIN: f64 = 0.5;
const BLOCK_REACH_SURVIVAL_DEFAULT: f64 = 4.5;
const BLOCK_REACH_CREATIVE_DEFAULT: f64 = 5.0;
const BLOCK_REACH_PLACE_DROP_DIST: f64 = 8.0;

const WALLINTERACT_WINDOW: Duration = Duration::from_secs(10);
const WALLINTERACT_BUFFER: usize = 3;
const RECENT_DUG_RETENTION: Duration = Duration::from_secs(1);
const MAX_RECENT_DUG: usize = 16;

const FASTPLACE_WINDOW: Duration = Duration::from_secs(1);
const FASTPLACE_MAX_PER_SEC: usize = 16;
const FASTPLACE_SUSTAINED: Duration = Duration::from_secs(2);
const MAX_PLACE_HISTORY: usize = 64;
const OFFHAND_DEDUP_WINDOW: Duration = Duration::from_millis(20);

const SCAFFOLD_MAX_HORIZ_DIST: f64 = 2.5;
const SCAFFOLD_CURSOR_GAP: Duration = Duration::from_millis(1500);
const SCAFFOLD_CURSOR_STREAK: u32 = 8;
const SCAFFOLD_BAD_ROT_WINDOW: Duration = Duration::from_secs(10);
const SCAFFOLD_BAD_ROT_BUFFER: usize = 3;
const SCAFFOLD_FAST_SPEED: f64 = 0.30;
const SCAFFOLD_FAST_MAX_GAP: Duration = Duration::from_millis(75);
const SCAFFOLD_FAST_SUSTAINED: Duration = Duration::from_secs(2);
const SCAFFOLD_FAST_MIN_COUNT: u32 = 30;
const SCAFFOLD_FAST_MIN_DISTINCT: u32 = 4;

const MAX_BUFFER_HISTORY: usize = 16;

/// Decoded serverbound `player_action` (`block_dig`) packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerActionPacket {
    /// `0` = start digging, `1` = cancel digging, `2` = finish digging, `3..=6` = item actions.
    pub status: i32,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub face: i8,
}

/// Decoded serverbound `use_item_on` (`block_place`) packet.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UseItemOnPacket {
    /// `0` = main hand, `1` = off hand.
    pub hand: i32,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    /// `0 = -Y, 1 = +Y, 2 = -Z, 3 = +Z, 4 = -X, 5 = +X`.
    pub face: i32,
    pub cursor_x: f32,
    pub cursor_y: f32,
    pub cursor_z: f32,
    pub inside_block: bool,
}

/// Unpacks a Minecraft packed 64-bit block position (`x: 26`, `z: 26`, `y: 12`).
#[inline]
pub const fn unpack_position(packed: i64) -> (i32, i32, i32) {
    let x = (packed >> 38) as i32;
    let z = ((packed << 26) >> 38) as i32;
    let y = ((packed << 52) >> 52) as i32;
    (x, y, z)
}

/// Parses serverbound `play_sb_player_action` (`block_dig`) across protocols 764–777.
pub fn parse_sb_player_action(data: &[u8]) -> Option<PlayerActionPacket> {
    let mut r = Reader::new(data);
    let status = r.varint().ok()?;
    let packed = r.i64().ok()?;
    let face = r.bytes(1).ok()?[0] as i8;
    let (x, y, z) = unpack_position(packed);
    Some(PlayerActionPacket {
        status,
        x,
        y,
        z,
        face,
    })
}

/// Parses serverbound `play_sb_use_item_on` (`block_place`) across protocols 764–777.
pub fn parse_sb_use_item_on(data: &[u8]) -> Option<UseItemOnPacket> {
    let mut r = Reader::new(data);
    let hand = r.varint().ok()?;
    let packed = r.i64().ok()?;
    let face = r.varint().ok()?;
    let cursor_x = f32::from_be_bytes(r.bytes(4).ok()?.try_into().ok()?);
    let cursor_y = f32::from_be_bytes(r.bytes(4).ok()?.try_into().ok()?);
    let cursor_z = f32::from_be_bytes(r.bytes(4).ok()?.try_into().ok()?);
    let inside_block = r.bool().ok()?;
    if !cursor_x.is_finite() || !cursor_y.is_finite() || !cursor_z.is_finite() {
        return None;
    }
    let (x, y, z) = unpack_position(packed);
    Some(UseItemOnPacket {
        hand,
        x,
        y,
        z,
        face,
        cursor_x,
        cursor_y,
        cursor_z,
        inside_block,
    })
}

fn min_break_ticks_inner(
    profile: BlockHardness,
    observed_haste: u32,
    min_haste_floor: u32,
    block_break_speed: f64,
    mining_efficiency: f64,
) -> Option<u64> {
    if profile.is_unknown() || profile.is_unbreakable() {
        return None;
    }
    if profile.is_instant() {
        return Some(0);
    }
    let hardness = profile.hardness();
    if hardness <= 0.0 {
        return Some(0);
    }

    let eff_bonus = 26.0_f64.max(if mining_efficiency.is_finite() {
        mining_efficiency
    } else {
        0.0
    });
    let base_speed = match profile.tool {
        ToolCategory::None => 1.0,
        ToolCategory::ToolGold => 12.0 + eff_bonus,
        ToolCategory::ToolNetherite => 9.0 + eff_bonus,
        ToolCategory::Shears5 => 5.0 + eff_bonus,
        ToolCategory::Shears15 => 15.0 + eff_bonus,
        ToolCategory::SwordInstant => return Some(0),
        ToolCategory::Unbreakable | ToolCategory::Unknown => return None,
    };

    let haste = observed_haste.clamp(min_haste_floor, 255);
    let haste_mult = 1.0 + 0.2 * f64::from(haste);
    let attr_mult = if block_break_speed.is_finite() {
        block_break_speed.max(1.0)
    } else {
        1.0
    };
    let effective_speed = base_speed * haste_mult * attr_mult;
    if !effective_speed.is_finite() || effective_speed <= 0.0 {
        return None;
    }

    let damage_per_tick = effective_speed / (hardness * 30.0);
    if damage_per_tick >= 1.0 {
        Some(1)
    } else {
        Some((1.0 / damage_per_tick).ceil() as u64)
    }
}

/// Computes the fastest legitimate vanilla break duration in ticks for `profile`,
/// assuming the best possible tool for the block with at least Efficiency V (`+26`)
/// and at least Haste II (`* 1.4`), scaled by any higher observed Haste level,
/// `block_break_speed` attribute, or `mining_efficiency` attribute.
///
/// Returns `None` if the block is unknown or unbreakable, or `Some(0)` if instant-break.
pub fn min_break_ticks(
    profile: BlockHardness,
    observed_haste: u32,
    block_break_speed: f64,
    mining_efficiency: f64,
) -> Option<u64> {
    min_break_ticks_inner(
        profile,
        observed_haste,
        2,
        block_break_speed,
        mining_efficiency,
    )
}

fn push_windowed(queue: &mut VecDeque<Instant>, now: Instant, window: Duration, cap: usize) {
    while let Some(&front) = queue.front() {
        if now.saturating_duration_since(front) > window {
            queue.pop_front();
        } else {
            break;
        }
    }
    if queue.len() >= cap {
        queue.pop_front();
    }
    queue.push_back(now);
}

#[inline]
fn face_normal(face: i32) -> Option<(f64, f64, f64)> {
    match face {
        0 => Some((0.0, -1.0, 0.0)),
        1 => Some((0.0, 1.0, 0.0)),
        2 => Some((0.0, 0.0, -1.0)),
        3 => Some((0.0, 0.0, 1.0)),
        4 => Some((-1.0, 0.0, 0.0)),
        5 => Some((1.0, 0.0, 0.0)),
        _ => None,
    }
}

/// Returns up to 6 visibility probe points on a block (center + clicked face center/corners,
/// shifted slightly outward along the face normal so corner-peeking passes).
fn dig_probe_points(x: i32, y: i32, z: i32, face: i32) -> ([(f64, f64, f64); 6], usize) {
    let bx = f64::from(x);
    let by = f64::from(y);
    let bz = f64::from(z);
    let center = (bx + 0.5, by + 0.5, bz + 0.5);
    let mut pts = [center; 6];
    let eps = 0.01;
    let lo = 0.05;
    let hi = 0.95;
    let count = match face {
        0 => {
            pts[1] = (bx + 0.5, by - eps, bz + 0.5);
            pts[2] = (bx + lo, by - eps, bz + lo);
            pts[3] = (bx + hi, by - eps, bz + lo);
            pts[4] = (bx + lo, by - eps, bz + hi);
            pts[5] = (bx + hi, by - eps, bz + hi);
            6
        }
        1 => {
            pts[1] = (bx + 0.5, by + 1.0 + eps, bz + 0.5);
            pts[2] = (bx + lo, by + 1.0 + eps, bz + lo);
            pts[3] = (bx + hi, by + 1.0 + eps, bz + lo);
            pts[4] = (bx + lo, by + 1.0 + eps, bz + hi);
            pts[5] = (bx + hi, by + 1.0 + eps, bz + hi);
            6
        }
        2 => {
            pts[1] = (bx + 0.5, by + 0.5, bz - eps);
            pts[2] = (bx + lo, by + lo, bz - eps);
            pts[3] = (bx + hi, by + lo, bz - eps);
            pts[4] = (bx + lo, by + hi, bz - eps);
            pts[5] = (bx + hi, by + hi, bz - eps);
            6
        }
        3 => {
            pts[1] = (bx + 0.5, by + 0.5, bz + 1.0 + eps);
            pts[2] = (bx + lo, by + lo, bz + 1.0 + eps);
            pts[3] = (bx + hi, by + lo, bz + 1.0 + eps);
            pts[4] = (bx + lo, by + hi, bz + 1.0 + eps);
            pts[5] = (bx + hi, by + hi, bz + 1.0 + eps);
            6
        }
        4 => {
            pts[1] = (bx - eps, by + 0.5, bz + 0.5);
            pts[2] = (bx - eps, by + lo, bz + lo);
            pts[3] = (bx - eps, by + hi, bz + lo);
            pts[4] = (bx - eps, by + lo, bz + hi);
            pts[5] = (bx - eps, by + hi, bz + hi);
            6
        }
        5 => {
            pts[1] = (bx + 1.0 + eps, by + 0.5, bz + 0.5);
            pts[2] = (bx + 1.0 + eps, by + lo, bz + lo);
            pts[3] = (bx + 1.0 + eps, by + hi, bz + lo);
            pts[4] = (bx + 1.0 + eps, by + lo, bz + hi);
            pts[5] = (bx + 1.0 + eps, by + hi, bz + hi);
            6
        }
        _ => 1,
    };
    (pts, count)
}

#[inline]
fn is_rounded_cursor(val: f32) -> bool {
    let scaled = f64::from(val) * 10.0;
    (scaled - scaled.round()).abs() < 1e-4
}

fn is_looking_away_from_below(rot: (f32, f32), px: f64, pz: f64, bx: i32, bz: i32) -> bool {
    let (yaw, pitch) = rot;
    if !yaw.is_finite() || !pitch.is_finite() {
        return false;
    }
    // Looking upward (> 5 deg above horizon) while placing on the block below feet.
    if pitch < -5.0 {
        return true;
    }
    // Closest point on the block's horizontal footprint [bx, bx+1] x [bz, bz+1].
    // When the player is standing directly over the block, any downward yaw can hit it.
    let cx = px.clamp(f64::from(bx), f64::from(bx) + 1.0);
    let cz = pz.clamp(f64::from(bz), f64::from(bz) + 1.0);
    let dx = cx - px;
    let dz = cz - pz;
    let horiz = (dx * dx + dz * dz).sqrt();
    if horiz > 0.15 {
        let (lx, _, lz) = look_vector(yaw, 0.0);
        let dot = (lx * dx + lz * dz) / horiz;
        // > ~98.6 deg away horizontally from the entire block footprint.
        if dot < -0.15 {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Copy)]
struct ActiveDig {
    pos: (i32, i32, i32),
    started_at: Instant,
}

/// Per-session block-interaction anti-cheat state.
pub(crate) struct InteractState {
    active_dig: Option<ActiveDig>,
    fastbreak_times: VecDeque<Instant>,
    fastbreak_no_start_times: VecDeque<Instant>,
    recent_breaks: VecDeque<(Instant, (i32, i32, i32))>,
    nuker_burst_times: VecDeque<Instant>,
    recent_dug_blocks: VecDeque<(Instant, (i32, i32, i32))>,
    wallinteract_times: VecDeque<Instant>,
    place_times: VecDeque<Instant>,
    fastplace_since: Option<Instant>,
    last_main_hand_use: Option<(Instant, (i32, i32, i32), i32)>,
    scaffold_prev_pos: Option<(i32, i32, i32)>,
    scaffold_prev_at: Option<Instant>,
    scaffold_prev_cursor: Option<(f32, f32)>,
    scaffold_same_cursor_streak: u32,
    scaffold_rounded_cursor_streak: u32,
    scaffold_bad_rot_times: VecDeque<Instant>,
    scaffold_fast_since: Option<Instant>,
    scaffold_fast_last_at: Option<Instant>,
    scaffold_fast_last_pos: Option<(i32, i32, i32)>,
    scaffold_fast_count: u32,
    scaffold_fast_distinct: u32,
}

impl InteractState {
    pub(crate) fn new() -> Self {
        Self {
            active_dig: None,
            fastbreak_times: VecDeque::with_capacity(8),
            fastbreak_no_start_times: VecDeque::with_capacity(8),
            recent_breaks: VecDeque::with_capacity(16),
            nuker_burst_times: VecDeque::with_capacity(4),
            recent_dug_blocks: VecDeque::with_capacity(16),
            wallinteract_times: VecDeque::with_capacity(8),
            place_times: VecDeque::with_capacity(32),
            fastplace_since: None,
            last_main_hand_use: None,
            scaffold_prev_pos: None,
            scaffold_prev_at: None,
            scaffold_prev_cursor: None,
            scaffold_same_cursor_streak: 0,
            scaffold_rounded_cursor_streak: 0,
            scaffold_bad_rot_times: VecDeque::with_capacity(8),
            scaffold_fast_since: None,
            scaffold_fast_last_at: None,
            scaffold_fast_last_pos: None,
            scaffold_fast_count: 0,
            scaffold_fast_distinct: 0,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.active_dig = None;
        self.fastbreak_times.clear();
        self.fastbreak_no_start_times.clear();
        self.recent_breaks.clear();
        self.nuker_burst_times.clear();
        self.recent_dug_blocks.clear();
        self.wallinteract_times.clear();
        self.place_times.clear();
        self.fastplace_since = None;
        self.last_main_hand_use = None;
        self.scaffold_prev_pos = None;
        self.scaffold_prev_at = None;
        self.scaffold_prev_cursor = None;
        self.scaffold_same_cursor_streak = 0;
        self.scaffold_rounded_cursor_streak = 0;
        self.scaffold_bad_rot_times.clear();
        self.reset_scaffold_fast();
    }

    pub(crate) fn reset_scaffold_fast(&mut self) {
        self.scaffold_fast_since = None;
        self.scaffold_fast_last_at = None;
        self.scaffold_fast_last_pos = None;
        self.scaffold_fast_count = 0;
        self.scaffold_fast_distinct = 0;
    }
}

impl AntiCheatState {
    /// Effective maximum block interaction distance (eye to block AABB), including `+0.5` margin.
    pub fn block_reach_limit(&self) -> f64 {
        let base = match self.attr_block_interaction_range {
            Some(r) => {
                if self.gamemode == 1 {
                    r.max(BLOCK_REACH_CREATIVE_DEFAULT)
                } else {
                    r
                }
            }
            None => {
                if self.gamemode == 1 {
                    BLOCK_REACH_CREATIVE_DEFAULT
                } else {
                    BLOCK_REACH_SURVIVAL_DEFAULT
                }
            }
        };
        base + BLOCK_REACH_MARGIN
    }

    fn block_reach_limit_with_union(&self, union: &PendingPhysicsUnion) -> f64 {
        let is_creative = self.gamemode == 1 || union.pending_creative;
        let attr_range = match (
            self.attr_block_interaction_range,
            union.max_attr_block_interaction_range,
        ) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => {
                // While an attribute increase is pending from the default range, allow both
                // the old default range and the new attribute value.
                let old_default = if is_creative {
                    BLOCK_REACH_CREATIVE_DEFAULT
                } else {
                    BLOCK_REACH_SURVIVAL_DEFAULT
                };
                Some(b.max(old_default))
            }
            (None, None) => None,
        };
        let base = match attr_range {
            Some(r) => {
                if is_creative {
                    r.max(BLOCK_REACH_CREATIVE_DEFAULT)
                } else {
                    r
                }
            }
            None => {
                if is_creative {
                    BLOCK_REACH_CREATIVE_DEFAULT
                } else {
                    BLOCK_REACH_SURVIVAL_DEFAULT
                }
            }
        };
        base + BLOCK_REACH_MARGIN
    }

    fn nuker_distance_limit_with_union(&self, union: &PendingPhysicsUnion) -> f64 {
        (self.block_reach_limit_with_union(union) + 1.0).max(NUKER_MIN_DIST)
    }

    fn record_recent_dug(&mut self, pos: (i32, i32, i32), now: Instant) {
        while let Some(&(ts, _)) = self.interact.recent_dug_blocks.front() {
            if now.saturating_duration_since(ts) > RECENT_DUG_RETENTION {
                self.interact.recent_dug_blocks.pop_front();
            } else {
                break;
            }
        }
        if self.interact.recent_dug_blocks.len() >= MAX_RECENT_DUG {
            self.interact.recent_dug_blocks.pop_front();
        }
        self.interact.recent_dug_blocks.push_back((now, pos));
    }

    fn is_recently_dug(&self, pos: (i32, i32, i32), now: Instant) -> bool {
        self.interact
            .recent_dug_blocks
            .iter()
            .any(|&(ts, p)| p == pos && now.saturating_duration_since(ts) <= RECENT_DUG_RETENTION)
    }

    fn candidate_eyes(&self, px: f64, py: f64, pz: f64) -> ([(f64, f64, f64); 3], usize) {
        let all = [
            (px, py + 1.62, pz),
            (px, py + 1.27, pz),
            (px, py + 0.40, pz),
        ];
        let count = if self.swimming || self.elytra_gliding {
            3
        } else {
            2
        };
        (all, count)
    }

    fn min_eye_to_block_dist(&self, px: f64, py: f64, pz: f64, x: i32, y: i32, z: i32) -> f64 {
        let (eyes, count) = self.candidate_eyes(px, py, pz);
        let bmin = (f64::from(x), f64::from(y), f64::from(z));
        let bmax = (f64::from(x) + 1.0, f64::from(y) + 1.0, f64::from(z) + 1.0);
        let mut best = f64::INFINITY;
        for &eye in &eyes[..count] {
            let d = point_to_aabb_dist(eye, bmin, bmax);
            if d < best {
                best = d;
            }
        }
        best
    }

    /// Returns `Some(blocker)` only if EVERY probe ray from EVERY candidate eye height is
    /// strictly blocked by a full-solid block (never returns `Some` if any ray is clear or unknown).
    fn is_occluded_by_solid(
        &self,
        world: &world::World,
        player_pos: (f64, f64, f64),
        target: (i32, i32, i32),
        probes: &[(f64, f64, f64)],
        now: Instant,
    ) -> Option<(i32, i32, i32)> {
        let (px, py, pz) = player_pos;
        let (eyes, mut eye_count) = self.candidate_eyes(px, py, pz);
        // In 1x1 crawl tunnels (trapdoor strip-mining), `shared_flags & 0x10` (swimming) is not
        // set, so standing/sneaking eyes (1.62/1.27) sit inside the solid block above the player.
        // Include the 0.40 crawling eye height whenever the block at `y + 1` is solid support.
        if eye_count < 3
            && world
                .class_at(
                    px.floor() as i32,
                    (py + 1.0).floor() as i32,
                    pz.floor() as i32,
                )
                .is_some_and(|c| c.is_solid_support())
        {
            eye_count = 3;
        }
        let mut first_blocker = None;
        for &eye in &eyes[..eye_count] {
            for &probe in probes {
                match world.raycast_solid_full(eye, probe, target) {
                    RaycastHit::Blocked(bx, by, bz) => {
                        if self.is_recently_dug((bx, by, bz), now) {
                            return None;
                        }
                        if first_blocker.is_none() {
                            first_blocker = Some((bx, by, bz));
                        }
                    }
                    RaycastHit::Clear | RaycastHit::Unknown => return None,
                }
            }
        }
        first_blocker
    }

    fn record_nuker_break(
        &mut self,
        cfg: &AntiCheatConfig,
        pos: (i32, i32, i32),
        union: &PendingPhysicsUnion,
        now: Instant,
    ) -> Option<Violation> {
        if !cfg.nuker || self.is_exempt("nuker", now) {
            return None;
        }
        // Extreme break distance (> ~6 blocks from eye).
        let in_grace = self.in_grace(now) || union.movement_grace;
        let in_vehicle = self.is_in_vehicle_or_dismount(now) || union.vehicle_transition;
        let is_spectator = self.gamemode == 3 || union.pending_spectator;
        if !in_grace
            && !in_vehicle
            && !is_spectator
            && let Some((px, py, pz)) = self.last_pos
        {
            let dist = self.min_eye_to_block_dist(px, py, pz, pos.0, pos.1, pos.2);
            let limit = self.nuker_distance_limit_with_union(union);
            if dist > limit {
                return Some(self.flag(
                    cfg,
                    "nuker",
                    format!("far break dist={dist:.2} max={limit:.2}"),
                    1,
                ));
            }
        }

        // Track distinct block positions broken within a 50 ms window.
        // 4+ distinct blocks in 50 ms flags immediately; 3 distinct blocks in 50 ms is buffered
        // (2 bursts in 10 s) so a single 100 ms TCP coalescing stall while instamining never flags.
        while let Some(&(ts, _)) = self.interact.recent_breaks.front() {
            if now.saturating_duration_since(ts) > NUKER_WINDOW {
                self.interact.recent_breaks.pop_front();
            } else {
                break;
            }
        }
        if self.interact.recent_breaks.len() >= MAX_RECENT_BREAKS {
            self.interact.recent_breaks.pop_front();
        }
        self.interact.recent_breaks.push_back((now, pos));

        let mut distinct = 0usize;
        for (i, &(_, p)) in self.interact.recent_breaks.iter().enumerate() {
            if !self
                .interact
                .recent_breaks
                .iter()
                .take(i)
                .any(|&(_, prev)| prev == p)
            {
                distinct += 1;
            }
        }
        if distinct >= NUKER_BURST_IMMEDIATE {
            self.interact.recent_breaks.clear();
            self.interact.nuker_burst_times.clear();
            return Some(self.flag(cfg, "nuker", format!("{distinct} blocks broken in 50ms"), 1));
        }
        if distinct >= NUKER_BURST_BUFFERED {
            let already_recorded = self
                .interact
                .nuker_burst_times
                .back()
                .is_some_and(|&last| now.saturating_duration_since(last) <= NUKER_WINDOW);
            if !already_recorded {
                push_windowed(
                    &mut self.interact.nuker_burst_times,
                    now,
                    NUKER_BURST_BUFFER_WINDOW,
                    MAX_BUFFER_HISTORY,
                );
                if self.interact.nuker_burst_times.len() >= NUKER_BURST_BUFFER_COUNT {
                    self.interact.recent_breaks.clear();
                    self.interact.nuker_burst_times.clear();
                    return Some(self.flag(
                        cfg,
                        "nuker",
                        format!("{distinct} blocks broken in 50ms (2 bursts in 10s)"),
                        1,
                    ));
                }
            }
        }
        None
    }

    /// Evaluates a raw protocol-specific serverbound `player_action` (`block_dig`) packet.
    ///
    /// On Minecraft 26.3 (`protocol >= 777`), status `1` is `CHANGE_DESTROY_DIRECTION`, which
    /// preserves the active dig progress on the server (`ServerPlayerGameMode.handleBlockBreakAction`
    /// only updates `destroyDirection`) without resetting or starting a new dig; statuses `>= 2`
    /// are shifted down by 1 to match the pre-26.3 numbering (`1` = cancel, `2` = finish).
    pub fn check_player_action_for_protocol(
        &mut self,
        cfg: &AntiCheatConfig,
        mut act: PlayerActionPacket,
        protocol: i32,
        world: Option<&world::World>,
        ping_ms: u32,
        now: Instant,
    ) -> Option<(Violation, bool)> {
        if protocol >= p::V26_3 {
            if act.status == 1 {
                // CHANGE_DESTROY_DIRECTION: keep active_dig intact without resetting its start
                // timestamp or starting a new dig.
                return None;
            }
            if act.status >= 2 {
                act.status -= 1;
            }
        }
        self.check_player_action(cfg, act, world, ping_ms, now)
    }

    /// Evaluates a normalized serverbound `player_action` (`block_dig`) packet (`0` = start,
    /// `1` = cancel, `2` = finish) for `block_reach`, `wallinteract`, `nuker`, and `fastbreak`.
    ///
    /// Returns `Some((violation, should_drop))`.
    pub fn check_player_action(
        &mut self,
        cfg: &AntiCheatConfig,
        act: PlayerActionPacket,
        world: Option<&world::World>,
        ping_ms: u32,
        now: Instant,
    ) -> Option<(Violation, bool)> {
        self.decay_vl(cfg, now);
        let pos = (act.x, act.y, act.z);
        let union = self
            .latency
            .pending_union(self.elytra_gliding, self.riptide_active);
        let in_grace = self.in_grace(now) || union.movement_grace;
        let in_vehicle = self.is_in_vehicle_or_dismount(now) || union.vehicle_transition;
        let is_creative = self.gamemode == 1 || union.pending_creative;
        let is_spectator = self.gamemode == 3 || union.pending_spectator;
        let eff_haste = self
            .effect_level(effect_id::HASTE, now)
            .max(union.max_haste_lvl);
        let eff_break_speed = union
            .max_attr_block_break_speed
            .map_or(self.attr_block_break_speed, |v| {
                self.attr_block_break_speed.max(v)
            });
        let eff_mining_eff = union
            .max_attr_mining_efficiency
            .map_or(self.attr_mining_efficiency, |v| {
                self.attr_mining_efficiency.max(v)
            });

        match act.status {
            // Cancel digging.
            1 => {
                self.interact.active_dig = None;
                None
            }
            // Start digging.
            0 => {
                // 1. Block reach on dig start -> flag and drop.
                if cfg.block_reach
                    && !self.is_exempt("block_reach", now)
                    && !in_grace
                    && !in_vehicle
                    && !is_spectator
                    && let Some((px, py, pz)) = self.last_pos
                {
                    let dist = self.min_eye_to_block_dist(px, py, pz, act.x, act.y, act.z);
                    let limit = self.block_reach_limit_with_union(&union);
                    if dist > limit {
                        self.interact.active_dig = None;
                        return Some((
                            self.flag(
                                cfg,
                                "block_reach",
                                format!("dig dist={dist:.2} max={limit:.2}"),
                                2,
                            ),
                            true,
                        ));
                    }
                }

                self.interact.active_dig = Some(ActiveDig {
                    pos,
                    started_at: now,
                });

                let mut violation: Option<(Violation, bool)> = None;

                // 2. WallInteract on dig start.
                if cfg.wallinteract
                    && !self.is_exempt("wallinteract", now)
                    && !in_grace
                    && !in_vehicle
                    && !is_spectator
                    && let Some((px, py, pz)) = self.last_pos
                    && let Some(w) = world
                    && w.is_supported()
                {
                    let (probes, pcount) =
                        dig_probe_points(act.x, act.y, act.z, i32::from(act.face));
                    if let Some((bx, by, bz)) =
                        self.is_occluded_by_solid(w, (px, py, pz), pos, &probes[..pcount], now)
                    {
                        push_windowed(
                            &mut self.interact.wallinteract_times,
                            now,
                            WALLINTERACT_WINDOW,
                            MAX_BUFFER_HISTORY,
                        );
                        if self.interact.wallinteract_times.len() >= WALLINTERACT_BUFFER {
                            self.interact.wallinteract_times.clear();
                            violation = Some((
                                self.flag(
                                    cfg,
                                    "wallinteract",
                                    format!(
                                        "dig ({},{},{}) occluded by ({bx},{by},{bz}) (3 in 10s)",
                                        act.x, act.y, act.z
                                    ),
                                    1,
                                ),
                                false,
                            ));
                        }
                    }
                }

                // 3. Nuker for instant-break starts (creative mode or blocks instaminable under
                // actual observed Haste/attributes — never assuming Haste II when absent).
                let is_instant_start = if is_creative {
                    true
                } else if let Some(w) = world
                    && let Some(prof) = w.hardness_at(act.x, act.y, act.z)
                {
                    prof.is_instant()
                        || min_break_ticks_inner(
                            prof,
                            eff_haste,
                            0,
                            eff_break_speed,
                            eff_mining_eff,
                        )
                        .is_some_and(|t| t <= 1)
                } else {
                    false
                };

                if is_instant_start {
                    self.record_recent_dug(pos, now);
                    if let Some(v) = self.record_nuker_break(cfg, pos, &union, now)
                        && violation.is_none()
                    {
                        violation = Some((v, false));
                    }
                }

                violation
            }
            // Finish digging.
            2 => {
                let prev_dig = self.interact.active_dig.take();
                self.record_recent_dug(pos, now);
                let mut violation: Option<(Violation, bool)> = None;

                // 1. Nuker on finish digging.
                if let Some(v) = self.record_nuker_break(cfg, pos, &union, now) {
                    violation = Some((v, false));
                }

                // 2. FastBreak on finish digging (creative & spectator exempt).
                if cfg.fastbreak
                    && !self.is_exempt("fastbreak", now)
                    && !is_creative
                    && !is_spectator
                    && let Some(w) = world
                    && let Some(prof) = w.hardness_at(act.x, act.y, act.z)
                    && !prof.is_unknown()
                    && !prof.is_instant()
                {
                    if prof.is_unbreakable() {
                        push_windowed(
                            &mut self.interact.fastbreak_times,
                            now,
                            FASTBREAK_WINDOW,
                            MAX_BUFFER_HISTORY,
                        );
                        if self.interact.fastbreak_times.len() >= FASTBREAK_BUFFER
                            && violation.is_none()
                        {
                            self.interact.fastbreak_times.clear();
                            violation = Some((
                                self.flag(
                                    cfg,
                                    "fastbreak",
                                    format!(
                                        "unbreakable block at ({},{},{}) (3 in 30s)",
                                        act.x, act.y, act.z
                                    ),
                                    1,
                                ),
                                false,
                            ));
                        }
                    } else {
                        let min_ticks =
                            min_break_ticks(prof, eff_haste, eff_break_speed, eff_mining_eff);
                        let rtt_ms = self.transaction_rtt_ms().unwrap_or(ping_ms);
                        match prev_dig {
                            Some(dig) if dig.pos == pos => {
                                if let Some(ticks) = min_ticks
                                    && ticks > 1
                                {
                                    let expected_ms = (ticks - 1) * 50;
                                    let jitter_ms = (u64::from(rtt_ms) / 2)
                                        .clamp(FASTBREAK_MIN_JITTER_MS, FASTBREAK_MAX_JITTER_MS);
                                    let elapsed_ms =
                                        now.saturating_duration_since(dig.started_at).as_millis()
                                            as u64;
                                    if expected_ms > jitter_ms
                                        && elapsed_ms < expected_ms - jitter_ms
                                    {
                                        push_windowed(
                                            &mut self.interact.fastbreak_times,
                                            now,
                                            FASTBREAK_WINDOW,
                                            MAX_BUFFER_HISTORY,
                                        );
                                        if self.interact.fastbreak_times.len() >= FASTBREAK_BUFFER
                                            && violation.is_none()
                                        {
                                            self.interact.fastbreak_times.clear();
                                            violation = Some((
                                                self.flag(
                                                    cfg,
                                                    "fastbreak",
                                                    format!(
                                                        "elapsed={elapsed_ms}ms min={}ms h={:.2} (3 in 30s)",
                                                        expected_ms - jitter_ms,
                                                        prof.hardness()
                                                    ),
                                                    1,
                                                ),
                                                false,
                                            ));
                                        }
                                    }
                                }
                            }
                            _ => {
                                // Finish digging without a matching start for a non-instant block.
                                push_windowed(
                                    &mut self.interact.fastbreak_no_start_times,
                                    now,
                                    FASTBREAK_WINDOW,
                                    MAX_BUFFER_HISTORY,
                                );
                                if self.interact.fastbreak_no_start_times.len() >= FASTBREAK_BUFFER
                                    && violation.is_none()
                                {
                                    self.interact.fastbreak_no_start_times.clear();
                                    violation = Some((
                                        self.flag(
                                            cfg,
                                            "fastbreak",
                                            format!(
                                                "finish without start at ({},{},{}) (3 in 30s)",
                                                act.x, act.y, act.z
                                            ),
                                            1,
                                        ),
                                        false,
                                    ));
                                }
                            }
                        }
                    }
                }

                violation
            }
            _ => None,
        }
    }

    /// Evaluates a serverbound `use_item_on` (`block_place`) packet for
    /// `block_reach`, `wallinteract`, `fastplace`, and `scaffold`.
    ///
    /// Returns `Some((violation, should_drop))`. `use_item_on` is never dropped unless
    /// `block_reach` exceeds `8.0` blocks.
    pub fn check_use_item_on(
        &mut self,
        cfg: &AntiCheatConfig,
        pkt: UseItemOnPacket,
        world: Option<&world::World>,
        now: Instant,
    ) -> Option<(Violation, bool)> {
        self.decay_vl(cfg, now);
        let pos = (pkt.x, pkt.y, pkt.z);
        let union = self
            .latency
            .pending_union(self.elytra_gliding, self.riptide_active);
        let in_grace = self.in_grace(now) || union.movement_grace;
        let in_vehicle = self.is_in_vehicle_or_dismount(now) || union.vehicle_transition;
        let is_spectator = self.gamemode == 3 || union.pending_spectator;

        // 1. Block reach on use_item_on (drop only when > 8 blocks to avoid minor desyncs).
        if cfg.block_reach
            && !self.is_exempt("block_reach", now)
            && !in_grace
            && !in_vehicle
            && !is_spectator
            && let Some((px, py, pz)) = self.last_pos
        {
            let dist = self.min_eye_to_block_dist(px, py, pz, pkt.x, pkt.y, pkt.z);
            let limit = self.block_reach_limit_with_union(&union);
            if dist > limit {
                return Some((
                    self.flag(
                        cfg,
                        "block_reach",
                        format!("place dist={dist:.2} max={limit:.2}"),
                        2,
                    ),
                    dist > BLOCK_REACH_PLACE_DROP_DIST,
                ));
            }
        }

        // Deduplicate vanilla off-hand fallback packet sent immediately after main-hand
        // on the same block & face within 20 ms.
        let is_offhand_fallback = if pkt.hand == 0 {
            self.interact.last_main_hand_use = Some((now, pos, pkt.face));
            false
        } else if pkt.hand == 1 {
            self.interact
                .last_main_hand_use
                .is_some_and(|(t, prev_pos, prev_face)| {
                    prev_pos == pos
                        && prev_face == pkt.face
                        && now.saturating_duration_since(t) <= OFFHAND_DEDUP_WINDOW
                })
        } else {
            false
        };
        if is_offhand_fallback {
            return None;
        }

        let mut violation: Option<Violation> = None;

        // 2. WallInteract on use_item_on (raycast to clicked face point, face center, and block center).
        if cfg.wallinteract
            && !self.is_exempt("wallinteract", now)
            && !in_grace
            && !in_vehicle
            && !is_spectator
            && !pkt.inside_block
            && let Some((px, py, pz)) = self.last_pos
            && let Some(w) = world
            && w.is_supported()
        {
            let cx = f64::from(pkt.cursor_x.clamp(0.0, 1.0));
            let cy = f64::from(pkt.cursor_y.clamp(0.0, 1.0));
            let cz = f64::from(pkt.cursor_z.clamp(0.0, 1.0));
            let (nx, ny, nz) = face_normal(pkt.face).unwrap_or((0.0, 0.0, 0.0));
            let clicked = (
                f64::from(pkt.x) + cx + nx * 0.01,
                f64::from(pkt.y) + cy + ny * 0.01,
                f64::from(pkt.z) + cz + nz * 0.01,
            );
            let center = (
                f64::from(pkt.x) + 0.5,
                f64::from(pkt.y) + 0.5,
                f64::from(pkt.z) + 0.5,
            );
            let face_center = (
                f64::from(pkt.x) + 0.5 + nx * 0.51,
                f64::from(pkt.y) + 0.5 + ny * 0.51,
                f64::from(pkt.z) + 0.5 + nz * 0.51,
            );
            let probes = [clicked, center, face_center];
            if let Some((bx, by, bz)) =
                self.is_occluded_by_solid(w, (px, py, pz), pos, &probes, now)
            {
                push_windowed(
                    &mut self.interact.wallinteract_times,
                    now,
                    WALLINTERACT_WINDOW,
                    MAX_BUFFER_HISTORY,
                );
                if self.interact.wallinteract_times.len() >= WALLINTERACT_BUFFER {
                    self.interact.wallinteract_times.clear();
                    violation = Some(self.flag(
                        cfg,
                        "wallinteract",
                        format!(
                            "place ({},{},{}) occluded by ({bx},{by},{bz}) (3 in 10s)",
                            pkt.x, pkt.y, pkt.z
                        ),
                        1,
                    ));
                }
            }
        }

        // 3. FastPlace (> 10 use_item_on per second sustained for 2 s).
        if cfg.fastplace && !self.is_exempt("fastplace", now) {
            push_windowed(
                &mut self.interact.place_times,
                now,
                FASTPLACE_WINDOW,
                MAX_PLACE_HISTORY,
            );
            let rate = self.interact.place_times.len();
            if rate > FASTPLACE_MAX_PER_SEC {
                match self.interact.fastplace_since {
                    None => self.interact.fastplace_since = Some(now),
                    Some(since) if now.saturating_duration_since(since) >= FASTPLACE_SUSTAINED => {
                        self.interact.fastplace_since = Some(now);
                        if violation.is_none() {
                            violation = Some(self.flag(
                                cfg,
                                "fastplace",
                                format!("rate={rate}/s max={FASTPLACE_MAX_PER_SEC} sustained"),
                                1,
                            ));
                        }
                    }
                    Some(_) => {}
                }
            } else {
                self.interact.fastplace_since = None;
            }
        }

        // 4. Scaffold heuristics (alert-only by default).
        if cfg.scaffold
            && !self.is_exempt("scaffold", now)
            && !in_grace
            && !in_vehicle
            && !is_spectator
            && let Some((px, py, pz)) = self.last_pos
            && let Some(v) = self.check_scaffold_below(cfg, pkt, (px, py, pz), &union, now)
            && violation.is_none()
        {
            violation = Some(v);
        }

        violation.map(|v| (v, false))
    }

    fn check_scaffold_below(
        &mut self,
        cfg: &AntiCheatConfig,
        pkt: UseItemOnPacket,
        player_pos: (f64, f64, f64),
        union: &PendingPhysicsUnion,
        now: Instant,
    ) -> Option<Violation> {
        let (px, py, pz) = player_pos;
        let below_y = py.floor() as i32 - 1;
        if pkt.y != below_y || !(1..=5).contains(&pkt.face) {
            return None;
        }
        let dx = f64::from(pkt.x) + 0.5 - px;
        let dz = f64::from(pkt.z) + 0.5 - pz;
        if dx * dx + dz * dz > SCAFFOLD_MAX_HORIZ_DIST * SCAFFOLD_MAX_HORIZ_DIST {
            return None;
        }

        let pos = (pkt.x, pkt.y, pkt.z);
        let mut violation: Option<Violation> = None;

        // (b) Rotation pointing away from the target block below the player.
        if self.has_rot {
            let cur_away = is_looking_away_from_below(self.last_rot, px, pz, pkt.x, pkt.z);
            let prev_away = self
                .prev_rot
                .is_none_or(|pr| is_looking_away_from_below(pr, px, pz, pkt.x, pkt.z));
            if cur_away && prev_away {
                push_windowed(
                    &mut self.interact.scaffold_bad_rot_times,
                    now,
                    SCAFFOLD_BAD_ROT_WINDOW,
                    MAX_BUFFER_HISTORY,
                );
                if self.interact.scaffold_bad_rot_times.len() >= SCAFFOLD_BAD_ROT_BUFFER {
                    self.interact.scaffold_bad_rot_times.clear();
                    violation = Some(self.flag(
                        cfg,
                        "scaffold",
                        format!(
                            "looking away pitch={:.1} yaw={:.1} (3 in 10s)",
                            self.last_rot.1, self.last_rot.0
                        ),
                        1,
                    ));
                }
            }
        }

        // Subchecks (a) and (c) apply specifically to horizontal bridging side faces (2..=5).
        if !(2..=5).contains(&pkt.face) {
            return violation;
        }

        // (a) Identical or rounded tangential cursor coordinates across many distinct bridge blocks.
        // Skip while sneaking: holding Shift+S without moving the mouse stops at the exact same
        // sneak-edge offset on every block, producing identical (u, v) on unmodified vanilla clients.
        let (u, v) = match pkt.face {
            2 | 3 => (pkt.cursor_x, pkt.cursor_y),
            _ => (pkt.cursor_z, pkt.cursor_y),
        };
        if self.sneaking {
            self.interact.scaffold_same_cursor_streak = 0;
            self.interact.scaffold_rounded_cursor_streak = 0;
        } else if self.interact.scaffold_prev_pos != Some(pos) {
            let continuous = self
                .interact
                .scaffold_prev_at
                .is_some_and(|t| now.saturating_duration_since(t) <= SCAFFOLD_CURSOR_GAP);
            if continuous {
                if let Some((pu, pv)) = self.interact.scaffold_prev_cursor
                    && (u - pu).abs() < 1e-5
                    && (v - pv).abs() < 1e-5
                {
                    self.interact.scaffold_same_cursor_streak =
                        self.interact.scaffold_same_cursor_streak.saturating_add(1);
                } else {
                    self.interact.scaffold_same_cursor_streak = 1;
                }
                if is_rounded_cursor(u) && is_rounded_cursor(v) {
                    self.interact.scaffold_rounded_cursor_streak = self
                        .interact
                        .scaffold_rounded_cursor_streak
                        .saturating_add(1);
                } else {
                    self.interact.scaffold_rounded_cursor_streak = 0;
                }
                if self.interact.scaffold_same_cursor_streak >= SCAFFOLD_CURSOR_STREAK
                    || self.interact.scaffold_rounded_cursor_streak >= SCAFFOLD_CURSOR_STREAK
                {
                    let same = self.interact.scaffold_same_cursor_streak;
                    let rounded = self.interact.scaffold_rounded_cursor_streak;
                    self.interact.scaffold_same_cursor_streak = 0;
                    self.interact.scaffold_rounded_cursor_streak = 0;
                    if violation.is_none() {
                        violation = Some(self.flag(
                            cfg,
                            "scaffold",
                            format!(
                                "constant/rounded cursor ({u:.3},{v:.3}) same={same} rounded={rounded}"
                            ),
                            1,
                        ));
                    }
                }
            } else {
                self.interact.scaffold_same_cursor_streak = 1;
                self.interact.scaffold_rounded_cursor_streak =
                    u32::from(is_rounded_cursor(u) && is_rounded_cursor(v));
            }
            self.interact.scaffold_prev_pos = Some(pos);
            self.interact.scaffold_prev_at = Some(now);
            self.interact.scaffold_prev_cursor = Some((u, v));
        }

        // (c) High-speed (> 0.30 b/tick) uncrouched every-tick bridging for > 2 s.
        let eff_speed_lvl = self
            .effect_level(effect_id::SPEED, now)
            .max(union.max_speed_lvl);
        let eff_move_speed = union
            .max_attr_movement_speed
            .map_or(self.attr_movement_speed, |v| {
                self.attr_movement_speed.max(v)
            });
        let fast_eligible = !self.sneaking
            && eff_speed_lvl == 0
            && eff_move_speed <= 0.11
            && self.prev_horiz > SCAFFOLD_FAST_SPEED;
        if fast_eligible {
            let continuous = self
                .interact
                .scaffold_fast_last_at
                .is_some_and(|t| now.saturating_duration_since(t) <= SCAFFOLD_FAST_MAX_GAP);
            if !continuous || self.interact.scaffold_fast_since.is_none() {
                self.interact.scaffold_fast_since = Some(now);
                self.interact.scaffold_fast_count = 1;
                self.interact.scaffold_fast_distinct = 1;
            } else {
                self.interact.scaffold_fast_count =
                    self.interact.scaffold_fast_count.saturating_add(1);
                if self.interact.scaffold_fast_last_pos != Some(pos) {
                    self.interact.scaffold_fast_distinct =
                        self.interact.scaffold_fast_distinct.saturating_add(1);
                }
            }
            self.interact.scaffold_fast_last_at = Some(now);
            self.interact.scaffold_fast_last_pos = Some(pos);

            if let Some(since) = self.interact.scaffold_fast_since
                && now.saturating_duration_since(since) >= SCAFFOLD_FAST_SUSTAINED
                && self.interact.scaffold_fast_count >= SCAFFOLD_FAST_MIN_COUNT
                && self.interact.scaffold_fast_distinct >= SCAFFOLD_FAST_MIN_DISTINCT
            {
                let count = self.interact.scaffold_fast_count;
                let spd = self.prev_horiz;
                self.interact.reset_scaffold_fast();
                if violation.is_none() {
                    violation = Some(self.flag(
                        cfg,
                        "scaffold",
                        format!("fast uncrouched bridge speed={spd:.2} count={count} in 2s"),
                        1,
                    ));
                }
            }
        } else {
            self.interact.reset_scaffold_fast();
        }

        violation
    }
}
