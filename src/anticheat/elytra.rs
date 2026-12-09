//! Elytra glide physics check (`elytra`).
//!
//! Validates fall-flying movement against vanilla Minecraft's decompiled glide equations
//! (look-dependent lift, horizontal/vertical drag `0.99` / `0.98`, gravity `0.08`),
//! mechanical energy conservation (`y + v^2 / (2g)`), and firework rocket boosts.

use std::time::{Duration, Instant};

use super::{AntiCheatConfig, AntiCheatState, MoveEnv, Violation};

/// Maximum duration a firework boost can remain active (Flight Duration 3 rockets last up to ~2.5s;
/// 3.0s provides a generous upper bound when rocket duration NBT/components are not parsed).
const FIREWORK_BOOST_MAX_DURATION: Duration = Duration::from_secs(3);
/// Pre-glide window in which a `use_item` right before fall-flying metadata confirmation is honored.
const PRE_GLIDE_USE_ITEM_WINDOW: Duration = Duration::from_millis(500);
/// Hard unboosted horizontal speed cap (vanilla extreme dive-pullout peaks around ~2.5 b/tick).
const MAX_GLIDE_HORIZ: f64 = 3.6;
/// Hard 3D speed cap (straight-down terminal velocity is ~3.92 b/tick).
const MAX_GLIDE_SPEED_3D: f64 = 4.2;
/// Base speed ceiling while firework-boosted (vanilla steady boosted speed is ~1.67 b/tick).
const FIREWORK_BASE_HORIZ_LIMIT: f64 = 2.2;
const FIREWORK_BASE_3D_LIMIT: f64 = 2.4;
/// Per-tick tolerance on vanilla glide velocity prediction to absorb float/rotation jitter.
const PHYSICS_PRED_TOL: f64 = 0.006;
/// Cumulative velocity-excess buffer threshold before flagging `elytra`.
const PHYSICS_BUFFER_LIMIT: f64 = 0.22;
/// Per-tick decay of `physics_buffer` on clean ticks.
const PHYSICS_BUFFER_DECAY: f64 = 0.015;
/// Headroom above peak mechanical energy `y + v^2 / (2g)` to accommodate vanilla 40/-35 swoops.
const ENERGY_HEADROOM: f64 = 10.0;

/// Returns `true` if `item_id` is `minecraft:firework_rocket` on `protocol` (`764..=777`).
pub fn is_firework_rocket_item(protocol: i32, item_id: i32) -> bool {
    let expected = match protocol {
        764 => Some(1066),
        765 => Some(1105),
        766 | 767 => Some(1112),
        768 => Some(1154),
        769 => Some(1163),
        770 => Some(1174),
        771 | 772 => Some(1192),
        773 => Some(1238),
        774 => Some(1242),
        775 => Some(1243),
        776 => Some(1272),
        777 => Some(1393),
        _ => None,
    };
    expected == Some(item_id)
}

/// Simulates one tick of vanilla Minecraft fall-flying (`LivingEntity.updateFallFlyingMovement`).
pub fn predict_elytra_step(
    vx: f64,
    vy: f64,
    vz: f64,
    yaw_deg: f32,
    pitch_deg: f32,
    gravity: f64,
) -> (f64, f64, f64) {
    let yaw = f64::from(yaw_deg).to_radians();
    let pitch = f64::from(pitch_deg).to_radians();
    let lh = pitch.cos();
    let cos2 = lh * lh;
    let lx = -yaw.sin() * lh;
    let lz = yaw.cos() * lh;
    let vh = (vx * vx + vz * vz).sqrt();

    let mut nvx = vx;
    let mut nvy = vy + gravity * (-1.0 + cos2 * 0.75);
    let mut nvz = vz;

    if nvy < 0.0 && lh > 1e-6 {
        let d = nvy * -0.1 * cos2;
        nvy += d;
        nvx += lx * d / lh;
        nvz += lz * d / lh;
    }
    if pitch < 0.0 && lh > 1e-6 {
        let d = vh * (-pitch.sin()) * 0.04;
        nvy += d * 3.2;
        nvx -= lx * d / lh;
        nvz -= lz * d / lh;
    }
    if lh > 1e-6 {
        nvx += (lx / lh * vh - nvx) * 0.1;
        nvz += (lz / lh * vh - nvz) * 0.1;
    }
    (nvx * 0.99, nvy * 0.98, nvz * 0.99)
}

/// Mechanical energy proxy `y + |v|^2 / (2g)` in block-equivalent units.
#[inline]
pub fn mechanical_energy(y: f64, dx: f64, dy: f64, dz: f64, gravity: f64) -> f64 {
    let g = gravity.max(0.01);
    y + (dx * dx + dy * dy + dz * dz) / (2.0 * g)
}

/// Per-session elytra glide tracking state.
pub(crate) struct ElytraState {
    prev_vel: Option<(f64, f64, f64)>,
    glide_ticks: u32,
    physics_buffer: f64,
    max_energy: Option<f64>,
    firework_boost_until: Option<Instant>,
    recent_use_item_at: Option<Instant>,
    /// Per-hotbar-slot firework tracking (`None` = unknown, `Some(true)` = firework, `Some(false)` = non-firework).
    hotbar_firework: [Option<bool>; 9],
    offhand_firework: Option<bool>,
    last_horiz: f64,
    last_dy: f64,
    impulse_grace_ticks: u8,
}

impl ElytraState {
    pub(crate) fn new() -> Self {
        Self {
            prev_vel: None,
            glide_ticks: 0,
            physics_buffer: 0.0,
            max_energy: None,
            firework_boost_until: None,
            recent_use_item_at: None,
            hotbar_firework: [None; 9],
            offhand_firework: None,
            last_horiz: 0.0,
            last_dy: 0.0,
            impulse_grace_ticks: 0,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.prev_vel = None;
        self.glide_ticks = 0;
        self.physics_buffer = 0.0;
        self.max_energy = None;
        self.firework_boost_until = None;
        self.recent_use_item_at = None;
        self.hotbar_firework = [None; 9];
        self.offhand_firework = None;
        self.last_horiz = 0.0;
        self.last_dy = 0.0;
        self.impulse_grace_ticks = 0;
    }

    pub(crate) fn clear_inventory_cache(&mut self) {
        self.hotbar_firework = [None; 9];
        self.offhand_firework = None;
    }

    pub(crate) fn on_set_slot(
        &mut self,
        window_id: i32,
        slot: i16,
        item_id: Option<i32>,
        protocol: i32,
    ) {
        let is_fw = item_id.is_some_and(|id| is_firework_rocket_item(protocol, id));
        if window_id == 0 {
            if (36..=44).contains(&slot) {
                self.hotbar_firework[(slot - 36) as usize] = Some(is_fw);
            } else if slot == 45 {
                self.offhand_firework = Some(is_fw);
            }
        } else if window_id == -2 {
            if (0..=8).contains(&slot) {
                self.hotbar_firework[slot as usize] = Some(is_fw);
            } else if slot == 40 {
                self.offhand_firework = Some(is_fw);
            }
        }
    }

    pub(crate) fn start_glide(&mut self, now: Instant) {
        self.prev_vel = None;
        self.glide_ticks = 0;
        self.physics_buffer = 0.0;
        self.max_energy = None;
        self.impulse_grace_ticks = 0;
        if let Some(used_at) = self.recent_use_item_at
            && now.saturating_duration_since(used_at) <= PRE_GLIDE_USE_ITEM_WINDOW
        {
            self.grant_firework_boost(now);
        }
    }

    pub(crate) fn end_glide(&mut self) {
        self.prev_vel = None;
        self.glide_ticks = 0;
        self.physics_buffer = 0.0;
        self.max_energy = None;
        self.firework_boost_until = None;
        self.impulse_grace_ticks = 0;
    }

    pub(crate) fn on_setback(&mut self) {
        self.prev_vel = None;
        self.physics_buffer = 0.0;
        self.max_energy = None;
    }

    /// Records an external knockback/explosion impulse while gliding, resetting the energy
    /// baseline and granting brief grace while the impulse accelerates the player.
    pub(crate) fn on_external_impulse(&mut self) {
        self.on_setback();
        self.impulse_grace_ticks = 4;
    }

    pub(crate) fn consume_impulse_grace(&mut self) -> bool {
        if self.impulse_grace_ticks > 0 {
            self.impulse_grace_ticks -= 1;
            true
        } else {
            false
        }
    }

    pub(crate) fn last_horiz(&self) -> f64 {
        self.last_horiz
    }

    pub(crate) fn last_dy(&self) -> f64 {
        self.last_dy
    }

    pub(crate) fn grant_firework_boost(&mut self, now: Instant) {
        let until = now + FIREWORK_BOOST_MAX_DURATION;
        self.firework_boost_until = Some(match self.firework_boost_until {
            Some(prev) if prev > until => prev,
            _ => until,
        });
        self.physics_buffer = 0.0;
        self.max_energy = None;
    }

    pub(crate) fn is_boosted(&self, now: Instant) -> bool {
        self.firework_boost_until.is_some_and(|until| now < until)
    }

    pub(crate) fn hand_known_non_firework(&self, hand: i32, current_slot: Option<u8>) -> bool {
        match hand {
            0 => {
                current_slot
                    .filter(|&s| s < 9)
                    .and_then(|s| self.hotbar_firework[s as usize])
                    == Some(false)
            }
            1 => self.offhand_firework == Some(false),
            _ => false,
        }
    }
}

impl AntiCheatState {
    /// Records a serverbound `play_sb_use_item` packet (`hand`: `0` = main hand, `1` = offhand)
    /// to track elytra firework boosts.
    pub fn on_use_item(&mut self, hand: i32, now: Instant) {
        if self
            .elytra
            .hand_known_non_firework(hand, self.packets.current_slot())
        {
            return;
        }
        let gliding_or_pending = self.elytra_gliding || self.latency.has_pending_elytra_enable();
        if gliding_or_pending {
            self.elytra.grant_firework_boost(now);
        } else if !self.on_ground {
            self.elytra.recent_use_item_at = Some(now);
        }
    }

    /// Records a clientbound `play_cb_container_set_slot` packet to track whether hotbar/offhand
    /// slots hold firework rockets.
    pub fn on_cb_set_slot(
        &mut self,
        window_id: i32,
        slot: i16,
        item_id: Option<i32>,
        protocol: i32,
    ) {
        self.elytra.on_set_slot(window_id, slot, item_id, protocol);
    }

    /// Clears cached hotbar firework flags when bulk inventory state changes (`container_content`
    /// or `container_click` on window 0) so unknown slots fall back leniently.
    pub fn on_inventory_bulk_change(&mut self) {
        self.elytra.clear_inventory_cache();
    }

    /// Validates one positional movement tick while fall-flying (`elytra_gliding == true`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn check_elytra_move(
        &mut self,
        cfg: &AntiCheatConfig,
        x: f64,
        y: f64,
        z: f64,
        dx: f64,
        dy: f64,
        dz: f64,
        horiz: f64,
        dist_3d: f64,
        gravity: f64,
        vertical_effect_exempt: bool,
        medium_exempt: bool,
        external_exempt: bool,
        env: &MoveEnv,
        now: Instant,
    ) -> Option<Violation> {
        self.elytra.last_horiz = horiz;
        self.elytra.last_dy = dy;

        if !cfg.elytra
            || self.is_exempt("elytra", now)
            || vertical_effect_exempt
            || medium_exempt
            || external_exempt
            || gravity < 0.01
            || (env.known && (env.new.water || env.new.lava || env.new.bubble_column))
        {
            self.elytra.prev_vel = Some((dx, dy, dz));
            self.elytra.physics_buffer = 0.0;
            self.elytra.max_energy = None;
            self.last_valid_pos = Some((x, y, z));
            return None;
        }

        let boosted = self.elytra.is_boosted(now);
        let prev_vel = self.elytra.prev_vel;
        self.elytra.prev_vel = Some((dx, dy, dz));
        self.elytra.glide_ticks = self.elytra.glide_ticks.saturating_add(1);

        // 1. Absolute speed caps (always enforced while gliding).
        if boosted {
            let (prev_h, prev_3d) = prev_vel.map_or((0.0, 0.0), |(pvx, pvy, pvz)| {
                (
                    (pvx * pvx + pvz * pvz).sqrt(),
                    (pvx * pvx + pvy * pvy + pvz * pvz).sqrt(),
                )
            });
            let max_h = FIREWORK_BASE_HORIZ_LIMIT
                .max(prev_h * 1.05 + 0.25)
                .min(MAX_GLIDE_HORIZ);
            let max_3d = FIREWORK_BASE_3D_LIMIT
                .max(prev_3d * 1.05 + 0.25)
                .min(MAX_GLIDE_SPEED_3D);
            if horiz > max_h || dist_3d > max_3d {
                self.elytra.on_setback();
                return Some(self.flag_movement(
                    cfg,
                    "elytra",
                    format!(
                        "boosted speed horiz={horiz:.2} (max {max_h:.2}) 3d={dist_3d:.2} (max {max_3d:.2})"
                    ),
                    2,
                ));
            }
            // Refresh energy baseline while firework is actively propelling the player.
            self.elytra.physics_buffer = 0.0;
            self.elytra.max_energy = None;
            self.last_valid_pos = Some((x, y, z));
            return None;
        }

        if horiz > MAX_GLIDE_HORIZ || dist_3d > MAX_GLIDE_SPEED_3D {
            self.elytra.on_setback();
            return Some(self.flag_movement(
                cfg,
                "elytra",
                format!(
                    "speed horiz={horiz:.2} (max {MAX_GLIDE_HORIZ:.2}) 3d={dist_3d:.2} (max {MAX_GLIDE_SPEED_3D:.2})"
                ),
                2,
            ));
        }

        // First tick after glide start or boost expiry seeds `prev_vel` and `max_energy`.
        let Some((pvx, pvy, pvz)) = prev_vel else {
            let e = mechanical_energy(y, dx, dy, dz, gravity);
            self.elytra.max_energy = Some(e);
            self.last_valid_pos = Some((x, y, z));
            return None;
        };

        // 2. Mechanical energy conservation backstop: climbing without a firework cannot raise
        //    total energy `y + v^2 / (2g)` indefinitely above the glide's starting energy.
        let energy = mechanical_energy(y, dx, dy, dz, gravity);
        let baseline = *self.elytra.max_energy.get_or_insert(energy);
        if energy > baseline + ENERGY_HEADROOM {
            self.elytra.on_setback();
            return Some(self.flag_movement(
                cfg,
                "elytra",
                format!(
                    "energy gain E={energy:.2} baseline={baseline:.2} (dy={dy:.3}, horiz={horiz:.3})"
                ),
                2,
            ));
        }

        // 3. Exact vanilla fall-flying velocity prediction against current and previous rotations.
        let mut rots = [self.last_rot; 2];
        let rot_count = if let Some(prev) = self.prev_rot {
            rots[1] = prev;
            2
        } else {
            1
        };

        let mut best_vh_excess = f64::INFINITY;
        let mut best_vy_excess = f64::INFINITY;
        for &(yaw, pitch) in &rots[..rot_count] {
            let (evx, evy, evz) = predict_elytra_step(pvx, pvy, pvz, yaw, pitch, gravity);
            let evh = (evx * evx + evz * evz).sqrt();
            best_vh_excess = best_vh_excess.min(horiz - evh);
            best_vy_excess = best_vy_excess.min(dy - evy);
        }

        let tick_excess = (best_vh_excess - PHYSICS_PRED_TOL).max(0.0)
            + (best_vy_excess - PHYSICS_PRED_TOL).max(0.0);
        if tick_excess > 0.0 {
            self.elytra.physics_buffer += tick_excess;
            if self.elytra.physics_buffer > PHYSICS_BUFFER_LIMIT {
                let buf = self.elytra.physics_buffer;
                self.elytra.on_setback();
                return Some(self.flag_movement(
                    cfg,
                    "elytra",
                    format!(
                        "glide physics violation buf={buf:.3} vh_ex={best_vh_excess:+.3} vy_ex={best_vy_excess:+.3} horiz={horiz:.2} dy={dy:.3}"
                    ),
                    2,
                ));
            }
        } else {
            self.elytra.physics_buffer =
                (self.elytra.physics_buffer - PHYSICS_BUFFER_DECAY).max(0.0);
            if self.elytra.physics_buffer == 0.0 {
                self.last_valid_pos = Some((x, y, z));
            }
        }

        None
    }
}
