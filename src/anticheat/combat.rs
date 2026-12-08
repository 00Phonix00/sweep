//! Combat checks (reach, killaura, hitboxes) and entity position tracking.

use std::collections::VecDeque;
use std::time::Instant;

use super::*;

#[derive(Debug, Clone)]
pub(crate) struct EntityTrack {
    pub(crate) positions: VecDeque<(f64, f64, f64)>,
}

impl EntityTrack {
    pub(crate) fn new(x: f64, y: f64, z: f64) -> Self {
        let mut positions = VecDeque::with_capacity(ENTITY_POS_HISTORY);
        positions.push_back((x, y, z));
        Self { positions }
    }

    pub(crate) fn current(&self) -> (f64, f64, f64) {
        *self.positions.back().unwrap_or(&(0.0, 0.0, 0.0))
    }

    pub(crate) fn push(&mut self, x: f64, y: f64, z: f64) {
        if self.positions.len() >= ENTITY_POS_HISTORY {
            self.positions.pop_front();
        }
        self.positions.push_back((x, y, z));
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
}
