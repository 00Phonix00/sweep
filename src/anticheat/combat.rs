//! Combat checks (reach, killaura, hitboxes, autoclicker, noswing, multi_interact)
//! and timed entity position/size tracking.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::entities::{self, EntitySize};
use super::*;

#[cfg(test)]
#[path = "combat_tests.rs"]
mod combat_tests;

const ENTITY_POS_RETENTION: Duration = Duration::from_millis(1500);
const REACH_PING_MARGIN_MS: u64 = 150;
const REACH_MAX_PING_MS: u32 = 1000;
const VANILLA_TARGET_EXPAND: f64 = 0.1;
const REACH_UNCERTAINTY_MARGIN: f64 = 0.1;
const EYE_HEIGHTS: [f64; 3] = [1.62, 1.27, 0.40];
const MULTIPART_SUBENTITY_COUNT: i32 = 8;
const KILLAURA_BUFFER_WINDOW: Duration = Duration::from_secs(5);
const MAX_SWING_HISTORY: usize = 128;
const AUTOCLICKER_INTERVAL_WINDOW: usize = 20;
const AUTOCLICKER_ACTIVE_MAX_MS: f64 = 200.0;
const AUTOCLICKER_MIN_STDDEV_MS: f64 = 8.0;
const AUTOCLICKER_CONSISTENCY_MIN_CPS: u32 = 9;
const NOSWING_MATCH_WINDOW: Duration = Duration::from_millis(50);
const NOSWING_WINDOW_LEN: usize = 10;
const NOSWING_FLAG_COUNT: usize = 5;
const MAX_PENDING_SWING_ATTACKS: usize = 16;

#[derive(Debug, Clone)]
pub(crate) struct EntityTrack {
    pub(crate) entity_type: Option<i32>,
    pub(crate) size: Option<EntitySize>,
    pub(crate) slime_size: Option<u8>,
    pub(crate) positions: VecDeque<(Instant, (f64, f64, f64))>,
}

impl EntityTrack {
    pub(crate) fn new(
        entity_type: Option<i32>,
        size: Option<EntitySize>,
        x: f64,
        y: f64,
        z: f64,
        now: Instant,
    ) -> Self {
        let mut positions = VecDeque::with_capacity(4);
        positions.push_back((now, (x, y, z)));
        Self {
            entity_type,
            size,
            slime_size: None,
            positions,
        }
    }

    pub(crate) fn current(&self) -> (f64, f64, f64) {
        self.positions
            .back()
            .map(|&(_, pos)| pos)
            .unwrap_or((0.0, 0.0, 0.0))
    }

    pub(crate) fn push(&mut self, x: f64, y: f64, z: f64, now: Instant) {
        // Keep at least one sample older than ENTITY_POS_RETENTION so we know
        // where the entity was at the start of any lag-compensation window.
        while self.positions.len() > 1
            && now.saturating_duration_since(self.positions[1].0) > ENTITY_POS_RETENTION
        {
            self.positions.pop_front();
        }
        if self.positions.len() >= ENTITY_POS_HISTORY {
            self.positions.pop_front();
        }
        self.positions.push_back((now, (x, y, z)));
    }

    /// Returns every position the entity occupied during `[now - window, now]`:
    /// all updates within the window plus the latest update immediately preceding it.
    pub(crate) fn positions_in_window(
        &self,
        now: Instant,
        window: Duration,
    ) -> impl Iterator<Item = (f64, f64, f64)> + '_ {
        let start_idx = match self
            .positions
            .iter()
            .position(|&(ts, _)| now.saturating_duration_since(ts) <= window)
        {
            Some(0) => 0,
            Some(i) => i - 1,
            None => self.positions.len().saturating_sub(1),
        };
        self.positions.range(start_idx..).map(|&(_, pos)| pos)
    }

    pub(crate) fn resolved_dimensions(&self) -> Option<(f64, f64)> {
        self.size?.resolve(self.slime_size)
    }
}

pub(crate) fn look_vector(yaw_deg: f32, pitch_deg: f32) -> (f64, f64, f64) {
    let yaw = (yaw_deg as f64).to_radians();
    let pitch = (pitch_deg as f64).to_radians();
    let cos_p = pitch.cos();
    (-yaw.sin() * cos_p, -pitch.sin(), yaw.cos() * cos_p)
}

pub(crate) fn point_to_aabb_dist(
    p: (f64, f64, f64),
    min: (f64, f64, f64),
    max: (f64, f64, f64),
) -> f64 {
    let cx = p.0.clamp(min.0, max.0);
    let cy = p.1.clamp(min.1, max.1);
    let cz = p.2.clamp(min.2, max.2);
    let dx = p.0 - cx;
    let dy = p.1 - cy;
    let dz = p.2 - cz;
    (dx * dx + dy * dy + dz * dz).sqrt()
}

pub(crate) fn ray_intersects_aabb(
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

impl AntiCheatState {
    /// Returns the maximum allowed melee reach in blocks.
    pub fn reach_limit(&self, cfg: &AntiCheatConfig) -> f64 {
        let union = self
            .latency
            .pending_union(self.elytra_gliding, self.riptide_active);
        let eff_range = union
            .max_attr_interaction_range
            .map_or(self.attr_entity_interaction_range, |v| {
                self.attr_entity_interaction_range.max(v)
            });
        let bonus = (eff_range - DEFAULT_ENTITY_INTERACTION_RANGE).max(0.0);
        cfg.max_reach + bonus
    }

    /// Returns `true` if any currently tracked entity is a slime or magma cube
    /// whose size metadata should be observed.
    pub fn has_scalable_entities(&self) -> bool {
        self.scalable_entities > 0
    }

    /// Returns `true` if `entity_id` is a tracked slime or magma cube.
    pub fn is_scalable_entity(&self, entity_id: i32) -> bool {
        self.entities
            .get(&entity_id)
            .and_then(|t| t.size)
            .is_some_and(EntitySize::is_scalable)
    }

    /// Preserves the previous tick's rotation before `check_move` updates `last_rot`,
    /// so back-attack and hitbox checks accept either of the last 2 rotations.
    pub fn on_move_rotation(&mut self, rot: Option<(f32, f32)>) {
        match rot {
            Some((yaw, pitch)) if yaw.is_finite() && pitch.is_finite() && pitch.abs() <= 90.0 => {
                if self.has_rot {
                    self.prev_rot = Some(self.last_rot);
                } else {
                    self.has_rot = true;
                }
                self.last_rot = (yaw, pitch);
            }
            None if self.has_rot => {
                self.prev_rot = Some(self.last_rot);
            }
            _ => {}
        }
    }

    /// Records the player's sneaking state from `entity_action` (< 1.21.6) or `player_input` (1.21.2+).
    pub fn on_sneak(&mut self, sneaking: bool) {
        self.sneaking = sneaking;
    }

    /// Returns the last observed sneaking state.
    pub fn is_sneaking(&self) -> bool {
        self.sneaking
    }

    /// Records a normalized `play_sb_player_action` (`block_dig`) status to suppress digging swings in `autoclicker`.
    pub fn on_player_action(&mut self, status: i32) {
        match status {
            0 => self.digging = true,
            1 | 2 => self.digging = false,
            3 | 4 | 6 => self.on_inventory_bulk_change(),
            _ => {}
        }
    }

    /// Records a raw protocol-specific `play_sb_player_action` status.
    ///
    /// On 26.3 (`protocol >= 777`), status `1` (`CHANGE_DESTROY_DIRECTION`) keeps `self.digging`
    /// unchanged (preserving suppression if already digging, without letting a cheat arm
    /// `self.digging` when not digging) and statuses `>= 2` shift down by 1.
    pub fn on_player_action_for_protocol(&mut self, raw_status: i32, protocol: i32) {
        if protocol >= crate::versions::p::V26_3 {
            if raw_status == 1 {
                return;
            }
            if raw_status >= 2 {
                self.on_player_action(raw_status - 1);
                return;
            }
        }
        self.on_player_action(raw_status);
    }

    /// Returns whether the player is currently tracked as digging a block.
    pub fn is_digging(&self) -> bool {
        self.digging
    }

    /// Records a backend `play_cb_open_screen` (ignores window 0, the player inventory).
    pub fn on_container_open(&mut self, window_id: i32) {
        self.on_open_horse_window(window_id);
    }

    /// Records a client-side container close (ignores window 0, the player inventory).
    pub fn on_container_close(&mut self, window_id: i32) {
        self.on_sb_container_close(window_id);
    }

    /// Tracks a newly spawned entity (`play_cb_spawn_entity`).
    #[allow(clippy::too_many_arguments)]
    pub fn on_entity_spawn(
        &mut self,
        entity_id: i32,
        entity_type: i32,
        x: f64,
        y: f64,
        z: f64,
        protocol: i32,
        now: Instant,
    ) {
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            return;
        }
        let size = entities::entity_size(protocol, entity_type);
        // Multipart entities (e.g. Ender Dragon) create client-side sub-parts with sequential
        // IDs (entity_id + 1..=8) that never receive their own spawn packets.
        if matches!(size, Some(EntitySize::Exempt)) {
            for offset in 1..=MULTIPART_SUBENTITY_COUNT {
                if let Some(sub_id) = entity_id.checked_add(offset) {
                    self.on_packet_entity_seen(sub_id);
                }
            }
        }
        if !self.entities.contains_key(&entity_id) && self.entities.len() >= MAX_TRACKED_ENTITIES {
            self.on_packet_entity_seen(entity_id);
            return;
        }
        if let Some(prev) = self.entities.insert(
            entity_id,
            EntityTrack::new(Some(entity_type), size, x, y, z, now),
        ) && prev.size.is_some_and(EntitySize::is_scalable)
        {
            self.scalable_entities = self.scalable_entities.saturating_sub(1);
        }
        if size.is_some_and(EntitySize::is_scalable) {
            self.scalable_entities = self.scalable_entities.saturating_add(1);
        }
    }

    /// Updates the metadata size (index 16) for a tracked slime or magma cube.
    pub fn on_entity_slime_size(&mut self, entity_id: i32, size: u8) {
        if let Some(track) = self.entities.get_mut(&entity_id)
            && track.size.is_some_and(EntitySize::is_scalable)
        {
            track.slime_size = Some(size.clamp(1, entities::MAX_SLIME_SIZE));
        }
    }

    /// Updates a tracked entity's position via relative delta (`play_cb_rel_entity_move` / `play_cb_entity_move_look`).
    pub fn on_entity_rel_move(&mut self, entity_id: i32, dx: f64, dy: f64, dz: f64, now: Instant) {
        if !dx.is_finite() || !dy.is_finite() || !dz.is_finite() {
            return;
        }
        if let Some(track) = self.entities.get_mut(&entity_id) {
            let (cx, cy, cz) = track.current();
            track.push(cx + dx, cy + dy, cz + dz, now);
        } else {
            self.on_packet_entity_seen(entity_id);
        }
    }

    /// Updates a tracked entity's position via teleport (`play_cb_entity_teleport`).
    pub fn on_entity_teleport(&mut self, entity_id: i32, pos: ServerPosition, now: Instant) {
        if let Some(track) = self.entities.get_mut(&entity_id) {
            let (cx, cy, cz) = track.current();
            let nx = if pos.rel_x { cx + pos.x } else { pos.x };
            let ny = if pos.rel_y { cy + pos.y } else { pos.y };
            let nz = if pos.rel_z { cz + pos.z } else { pos.z };
            if nx.is_finite() && ny.is_finite() && nz.is_finite() {
                track.push(nx, ny, nz, now);
            }
        } else if !pos.rel_x
            && !pos.rel_y
            && !pos.rel_z
            && pos.x.is_finite()
            && pos.y.is_finite()
            && pos.z.is_finite()
            && self.entities.len() < MAX_TRACKED_ENTITIES
        {
            self.entities.insert(
                entity_id,
                EntityTrack::new(None, None, pos.x, pos.y, pos.z, now),
            );
        } else {
            self.on_packet_entity_seen(entity_id);
        }
    }

    /// Updates a tracked entity's absolute position (`play_cb_entity_position_sync`).
    pub fn on_entity_position_sync(
        &mut self,
        entity_id: i32,
        x: f64,
        y: f64,
        z: f64,
        now: Instant,
    ) {
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            return;
        }
        if let Some(track) = self.entities.get_mut(&entity_id) {
            track.push(x, y, z, now);
        } else if self.entities.len() < MAX_TRACKED_ENTITIES {
            self.entities
                .insert(entity_id, EntityTrack::new(None, None, x, y, z, now));
        } else {
            self.on_packet_entity_seen(entity_id);
        }
    }

    /// Removes despawned entities (`play_cb_remove_entities`), retaining IDs in the bounded
    /// seen-entity cache so in-flight attacks arriving right after despawn do not false-flag.
    pub fn on_entities_remove(&mut self, entity_ids: &[i32]) {
        for &eid in entity_ids {
            if let Some(removed) = self.entities.remove(&eid) {
                if removed.size.is_some_and(EntitySize::is_scalable) {
                    self.scalable_entities = self.scalable_entities.saturating_sub(1);
                }
                self.on_packet_entity_seen(eid);
            }
        }
    }

    fn push_noswing_result(&mut self, missed_swing: bool) {
        if self.noswing_window.len() >= NOSWING_WINDOW_LEN {
            self.noswing_window.pop_front();
        }
        self.noswing_window.push_back(missed_swing);
    }

    fn expire_pending_swings(&mut self, now: Instant) {
        while let Some(&atk_time) = self.pending_swing_attacks.front() {
            if now.saturating_duration_since(atk_time) > NOSWING_MATCH_WINDOW {
                self.pending_swing_attacks.pop_front();
                self.push_noswing_result(true);
            } else {
                break;
            }
        }
    }

    fn check_noswing_window(&mut self, cfg: &AntiCheatConfig) -> Option<Violation> {
        let misses = self.noswing_window.iter().filter(|&&m| m).count();
        if misses >= NOSWING_FLAG_COUNT {
            let total = self.noswing_window.len();
            self.noswing_window.clear();
            return Some(self.flag(
                cfg,
                "noswing",
                format!("no swing on {misses}/{total} attacks"),
                1,
            ));
        }
        None
    }

    /// Evaluates a serverbound arm-swing packet (`play_sb_swing`) for `autoclicker` and `noswing`.
    pub fn on_swing(&mut self, cfg: &AntiCheatConfig, now: Instant) -> Option<Violation> {
        self.decay_vl(cfg, now);

        // Pair swing with any pending attack within 50ms for `noswing` (even while digging).
        let check_noswing = cfg.noswing && !self.is_exempt("noswing", now);
        if check_noswing {
            self.expire_pending_swings(now);
            if self.pending_swing_attacks.pop_front().is_some() {
                self.push_noswing_result(false);
            } else {
                self.last_unused_swing_at = Some(now);
            }
        }

        // Autoclicker ignores swings while actively breaking blocks or exempt.
        if cfg.autoclicker && !self.digging && !self.is_exempt("autoclicker", now) {
            while let Some(&t) = self.swing_times.front() {
                if now.saturating_duration_since(t) > Duration::from_secs(1) {
                    self.swing_times.pop_front();
                } else {
                    break;
                }
            }
            if self.swing_times.len() >= MAX_SWING_HISTORY {
                self.swing_times.pop_front();
            }
            self.swing_times.push_back(now);

            let cps = self.swing_times.len() as u32;

            if let Some(prev) = self.last_click_at {
                let dt_ms = now.saturating_duration_since(prev).as_secs_f64() * 1000.0;
                if dt_ms < AUTOCLICKER_ACTIVE_MAX_MS {
                    if self.click_intervals_ms.len() >= AUTOCLICKER_INTERVAL_WINDOW {
                        self.click_intervals_ms.pop_front();
                    }
                    self.click_intervals_ms.push_back(dt_ms);
                }
            }
            self.last_click_at = Some(now);

            // Sustained CPS > max_cps across 2 consecutive 1-second windows.
            if cps > cfg.max_cps {
                match self.high_cps_since {
                    None => self.high_cps_since = Some(now),
                    Some(since)
                        if now.saturating_duration_since(since) >= Duration::from_secs(1) =>
                    {
                        self.high_cps_since = Some(now);
                        return Some(self.flag(
                            cfg,
                            "autoclicker",
                            format!("cps={cps} max={} sustained", cfg.max_cps),
                            2,
                        ));
                    }
                    Some(_) => {}
                }
            } else {
                self.high_cps_since = None;
            }

            // Machine-like consistent click intervals (std dev < 8ms over 20 active intervals at >= 9 CPS).
            if self.click_intervals_ms.len() >= AUTOCLICKER_INTERVAL_WINDOW
                && cps >= AUTOCLICKER_CONSISTENCY_MIN_CPS
            {
                let n = self.click_intervals_ms.len() as f64;
                let mean = self.click_intervals_ms.iter().sum::<f64>() / n;
                let variance = self
                    .click_intervals_ms
                    .iter()
                    .map(|&x| {
                        let d = x - mean;
                        d * d
                    })
                    .sum::<f64>()
                    / n;
                let stddev = variance.sqrt();
                if stddev < AUTOCLICKER_MIN_STDDEV_MS {
                    self.click_intervals_ms.clear();
                    return Some(self.flag(
                        cfg,
                        "autoclicker",
                        format!("consistent stddev={stddev:.2}ms cps={cps}"),
                        1,
                    ));
                }
            }
        }

        if check_noswing && let Some(v) = self.check_noswing_window(cfg) {
            return Some(v);
        }

        None
    }

    /// Evaluates a serverbound melee attack (`play_sb_interact` action 1 or 26.1+ `play_sb_attack`).
    pub fn check_attack(
        &mut self,
        cfg: &AntiCheatConfig,
        entity_id: i32,
        ping_ms: u32,
        now: Instant,
    ) -> Option<Violation> {
        self.check_attack_with_swing(cfg, entity_id, ping_ms, true, now)
    }

    /// Evaluates a serverbound melee attack with explicit control over whether `play_sb_swing`
    /// is observable on the player's protocol version.
    pub fn check_attack_with_swing(
        &mut self,
        cfg: &AntiCheatConfig,
        entity_id: i32,
        ping_ms: u32,
        observe_swing: bool,
        now: Instant,
    ) -> Option<Violation> {
        self.decay_vl(cfg, now);
        // Attacking an entity ends any active block-digging state.
        self.digging = false;

        let check_noswing = cfg.noswing && observe_swing && !self.is_exempt("noswing", now);
        if check_noswing {
            self.expire_pending_swings(now);
            if self
                .last_unused_swing_at
                .is_some_and(|st| now.saturating_duration_since(st) <= NOSWING_MATCH_WINDOW)
            {
                self.last_unused_swing_at = None;
                self.push_noswing_result(false);
            } else {
                if self.pending_swing_attacks.len() >= MAX_PENDING_SWING_ATTACKS {
                    self.pending_swing_attacks.pop_front();
                    self.push_noswing_result(true);
                }
                self.pending_swing_attacks.push_back(now);
            }
        }

        // 0. Multi-interact: attacking while a non-inventory container is open (once per open container).
        if cfg.multi_interact
            && !self.is_exempt("multi_interact", now)
            && let Some((wid, _)) = self.packets.open_window
            && wid != 0
            && !self.packets.container_attack_flagged
        {
            self.packets.container_attack_flagged = true;
            return Some(self.flag(
                cfg,
                "multi_interact",
                format!("attack while container {wid} open (entity={entity_id})"),
                2,
            ));
        }

        let check_reach = cfg.reach && !self.is_exempt("reach", now);
        let check_killaura = cfg.killaura && !self.is_exempt("killaura", now);
        let check_hitboxes = cfg.hitboxes && !self.is_exempt("hitboxes", now);
        let in_vehicle = self.is_in_vehicle_or_dismount(now);

        if (check_reach || check_killaura || check_hitboxes)
            && let Some((px, py, pz)) = self.last_pos
            && let Some(track) = self.entities.get(&entity_id)
        {
            let effective_ping_ms = self.transaction_rtt_ms().unwrap_or(ping_ms);
            let window = Duration::from_millis(
                u64::from(effective_ping_ms.min(REACH_MAX_PING_MS)) + REACH_PING_MARGIN_MS,
            );
            let eyes_all = [
                (px, py + EYE_HEIGHTS[0], pz),
                (px, py + EYE_HEIGHTS[1], pz),
                (px, py + EYE_HEIGHTS[2], pz),
            ];
            let eyes = if self.swimming || self.elytra_gliding {
                &eyes_all[..3]
            } else {
                &eyes_all[..2]
            };
            let mut looks = [look_vector(self.last_rot.0, self.last_rot.1); 2];
            let look_count = if let Some(prev) = self.prev_rot {
                looks[1] = look_vector(prev.0, prev.1);
                2
            } else {
                1
            };

            let dims = track.resolved_dimensions();
            let min_dist = if !in_vehicle && let Some((width, height)) = dims {
                let half_w = width * 0.5;
                let mut best = f64::INFINITY;
                for (tx, ty, tz) in track.positions_in_window(now, window) {
                    let bmin = (
                        tx - half_w - VANILLA_TARGET_EXPAND,
                        ty - VANILLA_TARGET_EXPAND,
                        tz - half_w - VANILLA_TARGET_EXPAND,
                    );
                    let bmax = (
                        tx + half_w + VANILLA_TARGET_EXPAND,
                        ty + height + VANILLA_TARGET_EXPAND,
                        tz + half_w + VANILLA_TARGET_EXPAND,
                    );
                    for &eye in eyes {
                        let d = point_to_aabb_dist(eye, bmin, bmax);
                        if d < best {
                            best = d;
                        }
                    }
                }
                best
            } else {
                0.0
            };

            // 1. Reach check (creative mode, vehicles, exempt entities, and unknown entity types skipped).
            if check_reach
                && !in_vehicle
                && self.gamemode != 1
                && dims.is_some()
                && min_dist > self.reach_limit(cfg) + REACH_UNCERTAINTY_MARGIN
            {
                let limit = self.reach_limit(cfg);
                return Some(self.flag(
                    cfg,
                    "reach",
                    format!("dist={min_dist:.2} max={limit:.2} entity={entity_id}"),
                    3,
                ));
            }

            // 2. KillAura check: buffered multi-target aura (3 distinct in 100ms, twice within 5s) + back-attack.
            if check_killaura {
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
                    self.recent_attacks.clear();
                    let triggered_again = self.last_multi_aura.is_some_and(|prev| {
                        now.saturating_duration_since(prev) <= KILLAURA_BUFFER_WINDOW
                    });
                    self.last_multi_aura = Some(now);
                    if triggered_again {
                        return Some(self.flag(
                            cfg,
                            "killaura",
                            format!("multi-aura targets={distinct_count} in 100ms"),
                            4,
                        ));
                    }
                }

                if !in_vehicle
                    && let Some((_, height)) = dims
                    && min_dist > 1.5
                    && let Some(track) = self.entities.get(&entity_id)
                {
                    let all_behind = track.positions_in_window(now, window).all(|(tx, ty, tz)| {
                        eyes.iter().all(|&eye| {
                            let vx = tx - eye.0;
                            let vy = (ty + height * 0.5) - eye.1;
                            let vz = tz - eye.2;
                            let len = (vx * vx + vy * vy + vz * vz).sqrt();
                            if len <= 1e-6 {
                                return false;
                            }
                            looks[..look_count].iter().all(|&look| {
                                let dot = (look.0 * vx + look.1 * vy + look.2 * vz) / len;
                                dot < -0.15
                            })
                        })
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

            // 3. Hitboxes check: look ray (from either last 2 rotations and valid eye heights)
            //    must intersect generously expanded real entity AABB at some position in the ping window.
            if check_hitboxes
                && !in_vehicle
                && let Some((width, height)) = dims
                && min_dist > 1.2
                && let Some(track) = self.entities.get(&entity_id)
            {
                let half_w = width * 0.5;
                let ray_hits = track.positions_in_window(now, window).any(|(tx, ty, tz)| {
                    let bmin = (tx - half_w - 0.45, ty - 0.35, tz - half_w - 0.45);
                    let bmax = (tx + half_w + 0.45, ty + height + 0.35, tz + half_w + 0.45);
                    eyes.iter().any(|&eye| {
                        looks[..look_count]
                            .iter()
                            .any(|&look| ray_intersects_aabb(eye, look, bmin, bmax))
                    })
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
        }

        // 4. NoSwing check: 5 of the last 10 attacks had no swing within 50ms.
        if check_noswing && let Some(v) = self.check_noswing_window(cfg) {
            return Some(v);
        }

        None
    }
}
