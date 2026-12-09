//! Movement checks.

use std::time::{Duration, Instant};

use super::*;

const STATIONARY_HOVER_TICKS: u32 = 40;

fn simulated_jump_height(mut v: f64, gravity: f64) -> f64 {
    let g = gravity.max(0.005);
    let mut h = 0.0;
    for _ in 0..256 {
        if v <= 0.0 {
            break;
        }
        h += v;
        v = (v - g) * 0.98;
    }
    h
}

fn is_off_ground_grid(y: f64, tol: f64) -> bool {
    let rem = (y * 64.0).fract().abs();
    rem > tol && (1.0 - rem) > tol
}

fn append_tags(base: String, tags: &[String]) -> String {
    if tags.is_empty() {
        base
    } else {
        format!("{base} ({})", tags.join(", "))
    }
}

impl AntiCheatState {
    fn speed_modifier_tags(&self, now: Instant, ice: bool) -> Vec<String> {
        let mut tags = Vec::new();
        let speed_lvl = self.effect_level(effect_id::SPEED, now);
        if speed_lvl > 0 {
            tags.push(format!("speed_lvl={speed_lvl}"));
        }
        let slow_lvl = self.effect_level(effect_id::SLOWNESS, now);
        if slow_lvl > 0 {
            tags.push(format!("slowness_lvl={slow_lvl}"));
        }
        if self.effect_level(effect_id::DOLPHINS_GRACE, now) > 0 {
            tags.push("dolphins_grace".into());
        }
        if self.swimming {
            tags.push("swim".into());
        }
        if ice {
            tags.push("ice".into());
        }
        if (self.attr_movement_speed - DEFAULT_MOVEMENT_SPEED).abs() > 1e-4 {
            tags.push(format!("attr_speed={:.3}", self.attr_movement_speed));
        }
        tags
    }

    fn vertical_modifier_tags(&self, now: Instant) -> Vec<String> {
        let mut tags = Vec::new();
        let jump_lvl = self.effect_level(effect_id::JUMP_BOOST, now);
        if jump_lvl > 0 {
            tags.push(format!("jump_lvl={jump_lvl}"));
        }
        if (self.attr_jump_strength - DEFAULT_JUMP_STRENGTH).abs() > 1e-4 {
            tags.push(format!("attr_jump={:.3}", self.attr_jump_strength));
        }
        if (self.attr_gravity - DEFAULT_GRAVITY).abs() > 1e-4 {
            tags.push(format!("attr_gravity={:.3}", self.attr_gravity));
        }
        if (self.attr_step_height - DEFAULT_STEP_HEIGHT).abs() > 1e-4 {
            tags.push(format!("attr_step={:.2}", self.attr_step_height));
        }
        tags
    }

    fn check_pending_velocity(
        &mut self,
        cfg: &AntiCheatConfig,
        vel_dy: Option<f64>,
        exempt: bool,
        now: Instant,
    ) -> Option<Violation> {
        let mut pv = self.pending_velocity?;
        if !cfg.velocity
            || exempt
            || !self.pending_teleports.is_empty()
            || now.saturating_duration_since(pv.created_at) > VELOCITY_PENDING_TIMEOUT
        {
            self.pending_velocity = None;
            return None;
        }
        let dy = vel_dy?;
        pv.max_observed_dy = pv.max_observed_dy.max(dy);
        if pv.max_observed_dy >= pv.expected_vy * 0.5 {
            self.pending_velocity = None;
            return None;
        }
        pv.remaining_packets = pv.remaining_packets.saturating_sub(1);
        if pv.remaining_packets > 0 {
            self.pending_velocity = Some(pv);
            return None;
        }
        self.pending_velocity = None;
        while let Some(&oldest) = self.velocity_misses.front() {
            if now.saturating_duration_since(oldest) > VELOCITY_MISS_WINDOW {
                self.velocity_misses.pop_front();
            } else {
                break;
            }
        }
        if self.velocity_misses.len() >= MAX_VELOCITY_MISSES {
            self.velocity_misses.pop_front();
        }
        self.velocity_misses.push_back(now);
        if self.velocity_misses.len() >= 3 {
            let misses = self.velocity_misses.len();
            self.velocity_misses.clear();
            return Some(self.flag(
                cfg,
                "velocity",
                format!(
                    "expected_vy={:.3} observed_dy={:.3} misses={misses}/60s",
                    pv.expected_vy,
                    pv.max_observed_dy.max(0.0)
                ),
                2,
            ));
        }
        None
    }

    /// Evaluates a serverbound movement packet against the enabled checks.
    pub fn check_move(
        &mut self,
        cfg: &AntiCheatConfig,
        mv: MovePacket,
        env: &MoveEnv,
        now: Instant,
    ) -> Option<Violation> {
        self.decay_vl(cfg, now);
        self.expire_pending_teleports(now);
        self.prune_effects(now);
        if let Some(v) = self.check_transaction_timeouts(cfg, now) {
            return Some(v);
        }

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

        // 1b. Unconfirmed server teleport expired (>3s) and client keeps moving without confirming.
        if self.expired_teleport_pending_flag && mv.pos.is_some() {
            self.expired_teleport_pending_flag = false;
            self.last_move_at = Some(now);
            if let Some(pos) = mv.pos {
                self.last_pos = Some(pos);
            }
            self.on_ground = mv.on_ground;
            if cfg.bad_packets {
                return Some(self.flag(
                    cfg,
                    "bad_packets",
                    "unconfirmed teleport expired (>3s)".into(),
                    1,
                ));
            }
        }

        let union = self
            .latency
            .pending_union(self.elytra_gliding, self.riptide_active);
        let in_vehicle = self.is_in_vehicle_or_dismount(now) || union.vehicle_transition;
        let in_grace = self.in_grace(now) || union.movement_grace;
        let exempt_flight = self.is_exempt_flight() || union.flying_allowed;
        let elytra_post_grace =
            self.elytra_grace_until.is_some_and(|t| now < t) || union.elytra_transition;
        let elytra_active = self.elytra_gliding && !elytra_post_grace;
        let elytra_exempt = self.elytra_gliding || elytra_post_grace;
        let riptide_exempt = self.is_riptide_exempt(now) || union.riptide_transition;
        let vertical_effect_exempt =
            self.has_vertical_effect_or_grace(now) || union.vertical_effect;
        let swimming = self.swimming || union.swimming;

        // World-backed environment flags (only populated when env.known is true).
        let in_water = env.known && (env.old.water || env.new.water);
        let in_lava = env.known && (env.old.lava || env.new.lava);
        let in_bubble = env.known && (env.old.bubble_column || env.new.bubble_column);
        let in_climbable = env.known && (env.old.climbable || env.new.climbable);
        let in_cobweb = env.known && (env.old.cobweb || env.new.cobweb);
        let in_powder_snow = env.known && (env.old.powder_snow || env.new.powder_snow);
        let in_honey_side = env.known && (env.old.honey || env.new.honey);
        let in_sweet_berry = env.known && (env.old.sweet_berry || env.new.sweet_berry);
        let touching_medium = in_water
            || in_lava
            || in_bubble
            || in_climbable
            || in_cobweb
            || in_powder_snow
            || in_honey_side
            || in_sweet_berry;

        if touching_medium {
            self.extend_medium_grace(now + MEDIUM_LEAVE_GRACE);
        }
        if in_bubble {
            self.extend_bubble_grace(now + BUBBLE_LEAVE_GRACE);
        }
        if env.known && env.below.ice {
            self.extend_ice_grace(now + ICE_GRACE);
        }

        let medium_exempt = touching_medium || self.in_medium_grace(now);
        let bubble_exempt = in_bubble || self.in_bubble_grace(now);
        let ice_exempt = (env.known && env.below.ice) || self.in_ice_grace(now);

        // 1c. Velocity (anti-knockback) check runs before velocity-grace early return.
        let vel_dy = match (mv.pos, self.last_pos) {
            (Some((_, y, _)), Some((_, py, _))) => Some(y - py),
            (None, Some(_)) => Some(0.0),
            _ => None,
        };
        let vel_exempt = exempt_flight
            || in_vehicle
            || elytra_exempt
            || riptide_exempt
            || swimming
            || vertical_effect_exempt
            || medium_exempt;
        if !union.movement_grace
            && let Some(v) = self.check_pending_velocity(cfg, vel_dy, vel_exempt, now)
        {
            if let Some(pos) = mv.pos {
                self.last_pos = Some(pos);
            }
            self.on_ground = mv.on_ground;
            self.last_move_at = Some(now);
            return Some(v);
        }

        // Skip movement checks while riding a vehicle or awaiting post-dismount position sync.
        if in_vehicle {
            self.timer_clock = None;
            self.last_move_at = Some(now);
            if let Some(pos) = mv.pos {
                self.last_pos = Some(pos);
                self.last_valid_pos = Some(pos);
            }
            self.on_ground = mv.on_ground;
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
            self.elytra.on_setback();
            return None;
        }

        // 2. Timer: the client's logical clock (one tick per movement packet) must not run
        // ahead of real time. The clock is floored at the send time of the last transaction the
        // client acknowledged: pongs travel in the same ordered stream as movement packets, so a
        // burst of packets delayed by the network (or a client catching up after a freeze)
        // carries its own timing and never looks like a speed-up.
        if cfg.timer {
            if in_grace {
                self.timer_clock = None;
            } else {
                let floor = match self.latency.acked_sent_at() {
                    Some(t) => {
                        let anchored = t.checked_sub(TIMER_DRIFT).unwrap_or(t);
                        match now.checked_sub(TIMER_MAX_BANK) {
                            Some(min) => anchored.max(min),
                            None => anchored,
                        }
                    }
                    None => now.checked_sub(TIMER_UNSYNCED_SLACK).unwrap_or(now),
                };
                let clock = self
                    .timer_clock
                    .map_or(floor, |c| (c + TIMER_TICK).max(floor));
                let ahead_ms = clock.saturating_duration_since(now).as_secs_f64() * 1000.0;
                if ahead_ms > TIMER_THRESHOLD_MS {
                    self.timer_clock = Some(now);
                    if !cfg.setback {
                        if let Some(pos) = mv.pos {
                            self.last_pos = Some(pos);
                        }
                        self.on_ground = mv.on_ground;
                    }
                    return Some(self.flag_movement(
                        cfg,
                        "timer",
                        format!("ahead={ahead_ms:.1}ms max={TIMER_THRESHOLD_MS:.0}ms"),
                        2,
                    ));
                }
                self.timer_clock = Some(clock);
            }
        }

        let eff_gravity = union
            .min_attr_gravity
            .map_or(self.attr_gravity, |v| self.attr_gravity.min(v));
        let gravity = eff_gravity.clamp(0.0, 2.0);
        let low_gravity_exempt = gravity < 0.01;
        let prev_on_ground = self.on_ground;

        let Some((x, y, z)) = mv.pos else {
            self.last_move_at = Some(now);
            self.speed_ticks = self.speed_ticks.saturating_sub(1);

            if !in_grace
                && !exempt_flight
                && !riptide_exempt
                && elytra_active
                && !mv.on_ground
                && let Some((lx, ly, lz)) = self.last_pos
            {
                self.on_ground = false;
                let external_exempt = self.elytra.consume_impulse_grace()
                    || self.in_bounce_grace(now)
                    || bubble_exempt
                    || (env.known && env.solid_below == Some(true));
                return self.check_elytra_move(
                    cfg,
                    lx,
                    ly,
                    lz,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    gravity,
                    vertical_effect_exempt,
                    medium_exempt,
                    external_exempt,
                    env,
                    now,
                );
            }

            if in_grace || exempt_flight || elytra_exempt || riptide_exempt {
                self.on_ground = mv.on_ground;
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
                return None;
            }

            let nearby_ground_special = env.old.slime
                || env.new.slime
                || env.below.slime
                || env.old.honey
                || env.new.honey
                || env.below.honey
                || env.old.bed
                || env.new.bed
                || env.below.bed
                || env.old.climbable
                || env.new.climbable
                || env.below.climbable
                || env.old.water
                || env.new.water
                || env.below.water;

            // Prevent spoofed MoveGround(on_ground=true) while rising or mid-air off-grid
            // (or confirmed no solid below when world tracking is active) from resetting air state.
            let spoofed_air_ground = match (env.known, env.solid_below) {
                (true, Some(false)) => {
                    mv.on_ground
                        && !vertical_effect_exempt
                        && !swimming
                        && !low_gravity_exempt
                        && !medium_exempt
                        && !self.in_bounce_grace(now)
                        && !nearby_ground_special
                }
                (true, Some(true)) => false,
                _ => {
                    mv.on_ground
                        && !prev_on_ground
                        && !vertical_effect_exempt
                        && !swimming
                        && !low_gravity_exempt
                        && (self.prev_dy > 0.08
                            || (self.air_ticks > 0
                                && self
                                    .last_pos
                                    .is_some_and(|(_, py, _)| is_off_ground_grid(py, 0.02))))
                }
            };

            if env.known && env.solid_below == Some(false) && spoofed_air_ground && cfg.nofall {
                self.ground_spoof_ticks = self.ground_spoof_ticks.saturating_add(1);
                if self.ground_spoof_ticks >= 2 {
                    let ticks = self.ground_spoof_ticks;
                    self.ground_spoof_ticks = 0;
                    return Some(self.flag(
                        cfg,
                        "nofall",
                        format!("groundspoof (no solid below, ticks={ticks})"),
                        2,
                    ));
                }
            } else {
                self.ground_spoof_ticks = 0;
            }

            if mv.on_ground && !spoofed_air_ground {
                self.on_ground = true;
                self.prev_dy = 0.0;
                self.prev_horiz = 0.0;
                self.air_ticks = 0;
                self.hover_ticks = 0;
                self.gravity_violations = 0;
                self.air_speed_violations = 0;
                self.spider_ticks = 0;
                return None;
            }

            if !spoofed_air_ground {
                self.on_ground = mv.on_ground;
            }

            if vertical_effect_exempt
                || swimming
                || low_gravity_exempt
                || medium_exempt
                || bubble_exempt
                || self.in_bounce_grace(now)
            {
                self.air_ticks = 0;
                self.hover_ticks = 0;
                self.gravity_violations = 0;
                self.spider_ticks = 0;
                self.nofall_ticks = 0;
                self.ground_spoof_ticks = 0;
                return None;
            }

            // Preserve `prev_dy` and `air_speed_violations` across airborne rot/ground-only
            // packets so cheats cannot interleave look packets to reset gravity/air-drag checks.
            self.spider_ticks = self.spider_ticks.saturating_sub(1);
            // Stationary mid-air hover (require 40 ticks so standing on ladders/water never flags).
            if cfg.fly {
                self.air_ticks = self.air_ticks.saturating_add(1);
                if self.air_ticks > 10 {
                    self.hover_ticks = self.hover_ticks.saturating_add(1);
                    if self.hover_ticks >= STATIONARY_HOVER_TICKS {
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
            self.air_peak_y = Some(y);
            self.last_move_at = Some(now);
            return None;
        };

        self.last_pos = Some((x, y, z));
        self.on_ground = mv.on_ground;

        if in_grace || exempt_flight || riptide_exempt {
            self.last_valid_pos = Some((x, y, z));
            self.prev_dy = 0.0;
            self.prev_horiz = 0.0;
            self.air_ticks = 0;
            self.air_launch_y = None;
            self.air_peak_y = Some(y);
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
            self.spider_ticks = 0;
            self.nofall_ticks = 0;
            self.ground_spoof_ticks = 0;
            self.phase_ticks = 0;
            self.phase_last_at = None;
            self.speed_ticks = 0;
            self.last_move_at = Some(now);
            self.blink_burst_start = None;
            self.blink_burst_packets = 0;
            self.blink_burst_dist = 0.0;
            self.elytra.on_setback();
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

        // Compute active effect, attribute, and surface scaling factors (lenient union with pending tx).
        let speed_lvl = self
            .effect_level(effect_id::SPEED, now)
            .max(union.max_speed_lvl);
        let jump_lvl = self
            .effect_level(effect_id::JUMP_BOOST, now)
            .max(union.max_jump_lvl);
        let dolphins_grace =
            self.effect_level(effect_id::DOLPHINS_GRACE, now) > 0 || union.dolphins_grace;

        let eff_movement_speed = union
            .max_attr_movement_speed
            .map_or(self.attr_movement_speed, |v| {
                self.attr_movement_speed.max(v)
            });
        let eff_water_efficiency = union
            .max_attr_water_efficiency
            .map_or(self.attr_water_movement_efficiency, |v| {
                self.attr_water_movement_efficiency.max(v)
            });
        let eff_jump_strength = union
            .max_attr_jump_strength
            .map_or(self.attr_jump_strength, |v| self.attr_jump_strength.max(v));
        let eff_step_height = union
            .max_attr_step_height
            .map_or(self.attr_step_height, |v| self.attr_step_height.max(v));

        // Consume one tick of post-pong knockback / post-elytra / post-riptide velocity allowance.
        let (kb_h, kb_v) = if self.kb_ticks > 0 {
            let cur = (self.kb_horiz, self.kb_vy);
            self.kb_ticks = self.kb_ticks.saturating_sub(1);
            if mv.on_ground && self.kb_ticks < 19 {
                self.kb_horiz = 0.0;
                self.kb_vy = 0.0;
                self.kb_ticks = 0;
            } else {
                self.kb_horiz = (self.kb_horiz * 0.91).max(0.0);
                self.kb_vy = ((self.kb_vy - gravity) * 0.98).max(0.0);
            }
            cur
        } else {
            (0.0, 0.0)
        };

        let effect_speed_scale = 1.0 + 0.2 * f64::from(speed_lvl);
        let attr_speed_scale = (eff_movement_speed / DEFAULT_MOVEMENT_SPEED).clamp(1.0, 20.0);
        let mut speed_scale = attr_speed_scale.max(effect_speed_scale);
        if dolphins_grace {
            speed_scale = (speed_scale * 1.6).max(1.8);
        }
        if swimming || in_water || in_bubble {
            let water_scale = 1.35 + 0.25 * eff_water_efficiency.clamp(0.0, 1.0);
            speed_scale = speed_scale.max(water_scale);
        }
        if ice_exempt {
            speed_scale = (speed_scale * 2.0).max(2.0);
        }

        // Slime / bed bounce tracking: landing on slime or bed arms upward bounce arc grace
        // scaled by fall height (~1.5s base, up to 4s for high falls).
        let on_bounce_block =
            env.known && (env.below.slime || env.below.bed || env.new.slime || env.new.bed);
        if on_bounce_block {
            let fall_h = self.air_peak_y.map_or(0.0, |peak| (peak - y).max(0.0));
            let impact_speed = (-dy).max(-prev_dy).max(0.0);
            if fall_h > 0.2 || impact_speed > 0.05 || !prev_on_ground || !mv.on_ground {
                let is_slime = env.below.slime || env.new.slime;
                let extra_ms = if is_slime {
                    (fall_h * 50.0) as u64
                } else {
                    (fall_h * 30.0) as u64
                };
                let dur_ms = (BOUNCE_BASE_GRACE_MS + extra_ms).min(BOUNCE_MAX_GRACE_MS);
                self.extend_bounce_grace(now + Duration::from_millis(dur_ms));
            }
        }
        let bounce_exempt = self.in_bounce_grace(now);

        // 2b. ClickTP check: sudden large 3D teleport without a server teleport.
        let effective_max_tp = (cfg
            .max_teleport_distance
            .max(cfg.max_horizontal_speed * speed_scale + 1.0)
            + kb_h
            + kb_v)
            .max(if elytra_exempt { 4.5 } else { 0.0 });
        if cfg.click_tp && dist_3d > effective_max_tp {
            self.last_move_at = Some(now);
            let tags = self.speed_modifier_tags(now, ice_exempt);
            return Some(self.flag_movement(
                cfg,
                "clicktp",
                append_tags(
                    format!(
                        "dist={dist_3d:.2} max={effective_max_tp:.2} (dx={dx:.2}, dy={dy:.2}, dz={dz:.2})"
                    ),
                    &tags,
                ),
                5,
            ));
        }

        // Elytra gliding: run dedicated elytra physics check when confirmed (exempt during pending
        // transition or fallback post-glide grace), and skip standard walk/fly/speed checks.
        if elytra_exempt {
            self.air_ticks = 0;
            self.air_launch_y = None;
            self.air_peak_y = Some(y);
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
            self.spider_ticks = 0;
            self.nofall_ticks = 0;
            self.ground_spoof_ticks = 0;
            self.phase_ticks = 0;
            self.phase_last_at = None;
            self.speed_ticks = 0;
            self.last_move_at = Some(now);
            self.blink_burst_start = None;
            self.blink_burst_packets = 0;
            self.blink_burst_dist = 0.0;
            if elytra_active {
                let external_exempt = self.elytra.consume_impulse_grace()
                    || bounce_exempt
                    || bubble_exempt
                    || mv.on_ground
                    || (env.known && env.solid_below == Some(true));
                return self.check_elytra_move(
                    cfg,
                    x,
                    y,
                    z,
                    dx,
                    dy,
                    dz,
                    horiz,
                    dist_3d,
                    gravity,
                    vertical_effect_exempt,
                    medium_exempt,
                    external_exempt,
                    env,
                    now,
                );
            }
            self.elytra.on_setback();
            self.last_valid_pos = Some((x, y, z));
            return None;
        }

        // 2c. Blink check: silence gap (>= 600ms) followed by a rapid movement burst covering > 3 blocks.
        if cfg.blink
            && let Some(prev_at) = self.last_move_at
        {
            let gap = now.saturating_duration_since(prev_at);
            if gap >= Duration::from_millis(600) {
                self.blink_burst_start = Some(now);
                self.blink_burst_packets = 1;
                self.blink_burst_dist = horiz;
            } else if let Some(burst_start) = self.blink_burst_start {
                if now.saturating_duration_since(burst_start) <= Duration::from_millis(250) {
                    self.blink_burst_packets = self.blink_burst_packets.saturating_add(1);
                    self.blink_burst_dist += horiz;
                    let blink_dist_limit = 3.0 * speed_scale;
                    if self.blink_burst_packets >= 6 && self.blink_burst_dist > blink_dist_limit {
                        let pkts = self.blink_burst_packets;
                        let dist = self.blink_burst_dist;
                        self.blink_burst_start = None;
                        self.blink_burst_packets = 0;
                        self.blink_burst_dist = 0.0;
                        self.last_move_at = Some(now);
                        let tags = self.speed_modifier_tags(now, ice_exempt);
                        return Some(self.flag_movement(
                            cfg,
                            "blink",
                            append_tags(
                                format!("burst={pkts} packets dist={dist:.2}b in <=250ms"),
                                &tags,
                            ),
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

        // 2d. Phase check: moving horizontally > 0.5 blocks in one tick into a full SOLID block
        // where the player's shrunk AABB did not overlap a full SOLID block at the old position.
        if cfg.phase && env.known {
            if !env.old_in_solid && env.new_in_solid && horiz > 0.5 {
                if self
                    .phase_last_at
                    .is_some_and(|t| now.saturating_duration_since(t) > PHASE_BUFFER_WINDOW)
                {
                    self.phase_ticks = 0;
                }
                self.phase_ticks = self.phase_ticks.saturating_add(1);
                self.phase_last_at = Some(now);
                if self.phase_ticks >= 2 {
                    let ticks = self.phase_ticks;
                    self.phase_ticks = 0;
                    self.phase_last_at = None;
                    return Some(self.flag_movement(
                        cfg,
                        "phase",
                        format!("entered solid block horiz={horiz:.2} ticks={ticks}"),
                        2,
                    ));
                }
            } else if self
                .phase_last_at
                .is_some_and(|t| now.saturating_duration_since(t) > PHASE_BUFFER_WINDOW)
            {
                self.phase_ticks = 0;
                self.phase_last_at = None;
            }
        } else {
            self.phase_ticks = 0;
            self.phase_last_at = None;
        }

        // Replace vertical-speed liquid/ladder heuristics with world facts when env is known.
        let (is_ladder_up, is_water_rise, is_liquid_or_ladder) = if env.known {
            (in_climbable, in_water || in_bubble, medium_exempt)
        } else {
            let ladder_up = !mv.on_ground && horiz <= 0.22 && (0.105..=0.125).contains(&dy);
            let ladder_down = !mv.on_ground && horiz <= 0.22 && (-0.16..=-0.14).contains(&dy);
            let water_rise = !mv.on_ground && horiz <= 0.22 && (0.02..=0.055).contains(&dy);
            let water_sink = !mv.on_ground && horiz <= 0.22 && (-0.105..=-0.015).contains(&dy);
            (
                ladder_up,
                water_rise,
                ladder_up || ladder_down || water_rise || water_sink,
            )
        };
        let is_stationary_pos = !mv.on_ground && horiz < 1e-4 && dy.abs() < 1e-4;

        // 3. NoFall / GroundSpoof check (exact with world tracking, 1/64-grid heuristic when unknown).
        let nofall_exempt = vertical_effect_exempt
            || swimming
            || low_gravity_exempt
            || medium_exempt
            || on_bounce_block
            || bounce_exempt;
        if cfg.nofall && !nofall_exempt {
            match (env.known, env.solid_below) {
                (true, Some(false)) => {
                    self.nofall_ticks = 0;
                    let nearby_support = env.old.slime
                        || env.new.slime
                        || env.below.slime
                        || env.old.honey
                        || env.new.honey
                        || env.below.honey
                        || env.old.bed
                        || env.new.bed
                        || env.below.bed
                        || env.old.climbable
                        || env.new.climbable
                        || env.below.climbable
                        || env.old.water
                        || env.new.water
                        || env.below.water;
                    if mv.on_ground && !nearby_support {
                        self.ground_spoof_ticks = self.ground_spoof_ticks.saturating_add(1);
                        if self.ground_spoof_ticks >= 2 {
                            let ticks = self.ground_spoof_ticks;
                            self.ground_spoof_ticks = 0;
                            return Some(self.flag(
                                cfg,
                                "nofall",
                                format!(
                                    "groundspoof (no solid below at y={y:.4}, dy={dy:.3}, ticks={ticks})"
                                ),
                                2,
                            ));
                        }
                    } else {
                        self.ground_spoof_ticks = 0;
                    }
                }
                (true, Some(true)) => {
                    // Solid support confirmed: never flag 1/64-grid groundspoof on stairs/slabs/carpets.
                    self.ground_spoof_ticks = 0;
                    self.nofall_ticks = 0;
                }
                _ => {
                    self.ground_spoof_ticks = 0;
                    if mv.on_ground && dy < -0.05 && is_off_ground_grid(y, 1e-3) {
                        return Some(self.flag(
                            cfg,
                            "nofall",
                            format!("groundspoof (y={y:.4} off 1/64 grid, dy={dy:.3})"),
                            2,
                        ));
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
            }
        } else {
            self.nofall_ticks = 0;
            self.ground_spoof_ticks = 0;
        }

        if mv.on_ground {
            self.air_ticks = 0;
            self.air_launch_y = Some(y);
            self.air_peak_y = Some(y);
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
            self.spider_ticks = 0;
        } else {
            if prev_on_ground {
                self.air_launch_y = Some(py);
                self.air_peak_y = Some(py.max(y));
            } else {
                self.air_peak_y = Some(self.air_peak_y.map_or(py.max(y), |p| p.max(py).max(y)));
            }
            if is_ladder_up
                || is_water_rise
                || swimming
                || vertical_effect_exempt
                || medium_exempt
                || bounce_exempt
            {
                self.air_launch_y = Some(y);
            }
            self.air_ticks = self.air_ticks.saturating_add(1);
        }

        // 3b. HighJump check: scaled by jump_strength attribute, jump_boost effect, and gravity attribute.
        let effective_jump_vel = eff_jump_strength.clamp(0.0, 10.0) + 0.1 * f64::from(jump_lvl);
        let max_takeoff_dy = 0.65_f64.max(effective_jump_vel + 0.05).max(kb_v + 0.08);
        let max_jump_height = 2.65_f64
            .max(simulated_jump_height(effective_jump_vel, gravity) + 0.30)
            + if kb_v > 0.05 {
                simulated_jump_height(kb_v, gravity)
            } else {
                0.0
            };

        if cfg.high_jump
            && !mv.on_ground
            && !vertical_effect_exempt
            && !swimming
            && !low_gravity_exempt
            && !bubble_exempt
            && !bounce_exempt
        {
            if prev_on_ground && dy > max_takeoff_dy {
                let tags = self.vertical_modifier_tags(now);
                return Some(self.flag_movement(
                    cfg,
                    "highjump",
                    append_tags(format!("takeoff dy={dy:.3} max={max_takeoff_dy:.2}"), &tags),
                    3,
                ));
            }
            if dy > 0.0
                && let Some(launch_y) = self.air_launch_y
                && y - launch_y > max_jump_height
            {
                let tags = self.vertical_modifier_tags(now);
                return Some(self.flag_movement(
                    cfg,
                    "highjump",
                    append_tags(
                        format!("height={:.3} max={max_jump_height:.2}", y - launch_y),
                        &tags,
                    ),
                    3,
                ));
            }
        }

        // 3c. Step check: instant ground-to-ground vertical climb scaled by step_height attribute
        // and allowing short blocks (stairs/slabs/snow/chests) and tall blocks (1.5-tall fences/walls).
        let mut max_step_dy = (eff_step_height.clamp(0.0, 10.0) + 0.02).max(0.62);
        if env.known {
            if env.new.short || env.below.short || env.old.short {
                max_step_dy = max_step_dy.max(1.02);
            }
            if env.new.tall || env.below.tall {
                max_step_dy = max_step_dy.max(1.55);
            }
        }
        if cfg.step && mv.on_ground && prev_on_ground && dy > max_step_dy {
            let tags = self.vertical_modifier_tags(now);
            return Some(self.flag_movement(
                cfg,
                "step",
                append_tags(format!("step dy={dy:.3} max={max_step_dy:.2}"), &tags),
                2,
            ));
        }

        // 3d. Spider check: sustained straight-up wall climb faster than vanilla ladders/vines (0.1176 b/tick).
        // Ignore ticks that follow a normal decelerating gravity arc (e.g. low-gravity or Jump Boost jumps).
        let follows_gravity_arc = !prev_on_ground && dy <= (prev_dy - gravity) * 0.98 + 0.03;
        if cfg.spider
            && !vertical_effect_exempt
            && !swimming
            && !is_liquid_or_ladder
            && !bubble_exempt
            && !bounce_exempt
            && !follows_gravity_arc
        {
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
        } else {
            self.spider_ticks = self.spider_ticks.saturating_sub(1);
        }

        // 4. Speed check: single-tick spike, sustained high speed, and Grim-style horizontal air-drag prediction.
        if cfg.speed {
            let max_horiz = cfg.max_horizontal_speed * speed_scale + kb_h;
            if horiz > max_horiz {
                let tags = self.speed_modifier_tags(now, ice_exempt);
                return Some(self.flag_movement(
                    cfg,
                    "speed",
                    append_tags(format!("horiz={horiz:.2} max={max_horiz:.2}"), &tags),
                    2,
                ));
            }
            let sustained_limit = if ice_exempt {
                0.75 * speed_scale + kb_h
            } else {
                0.62 * speed_scale + kb_h
            };
            if horiz > sustained_limit {
                self.speed_ticks = self.speed_ticks.saturating_add(1);
                if self.speed_ticks >= 8 {
                    let tags = self.speed_modifier_tags(now, ice_exempt);
                    return Some(self.flag_movement(
                        cfg,
                        "speed",
                        append_tags(
                            format!("sustained horiz={horiz:.2} ticks={}", self.speed_ticks),
                            &tags,
                        ),
                        2,
                    ));
                }
            } else {
                self.speed_ticks = self.speed_ticks.saturating_sub(1);
            }
            if !swimming
                && !dolphins_grace
                && !medium_exempt
                && !ice_exempt
                && kb_h <= 0.05
                && !mv.on_ground
                && !prev_on_ground
                && self.air_ticks >= 2
            {
                let max_air_horiz = prev_horiz * 0.91 + 0.032 * speed_scale;
                let air_gate = 0.36 * speed_scale;
                if horiz > air_gate && horiz > max_air_horiz {
                    self.air_speed_violations = self.air_speed_violations.saturating_add(1);
                    if self.air_speed_violations >= 4 {
                        let tags = self.speed_modifier_tags(now, ice_exempt);
                        return Some(self.flag_movement(
                            cfg,
                            "speed",
                            append_tags(
                                format!(
                                    "air-drag violation horiz={horiz:.3} max={max_air_horiz:.3} ticks={}",
                                    self.air_speed_violations
                                ),
                                &tags,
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
        let max_ground_climb_dy = (max_step_dy + 0.03).max(0.65);
        let dolphins_water_glide = dolphins_grace && (-0.15..=0.15).contains(&dy);
        let bounce_upward_exempt =
            (bounce_exempt && dy > -0.15) || (kb_v > 0.05 && dy <= kb_v + 0.15);
        if cfg.fly
            && !vertical_effect_exempt
            && !swimming
            && !low_gravity_exempt
            && !dolphins_water_glide
            && !medium_exempt
            && !bubble_exempt
            && !bounce_upward_exempt
        {
            if mv.on_ground {
                if prev_on_ground && dy > max_ground_climb_dy {
                    let tags = self.vertical_modifier_tags(now);
                    return Some(self.flag_movement(
                        cfg,
                        "fly",
                        append_tags(format!("ground-spoofed vertical climb (dy={dy:.3})"), &tags),
                        2,
                    ));
                }
            } else if is_stationary_pos {
                if self.air_ticks > 10 {
                    self.hover_ticks = self.hover_ticks.saturating_add(1);
                    if self.hover_ticks >= STATIONARY_HOVER_TICKS {
                        let tags = self.vertical_modifier_tags(now);
                        return Some(self.flag_movement(
                            cfg,
                            "fly",
                            append_tags(
                                format!(
                                    "stationary hover air_ticks={} hover_ticks={}",
                                    self.air_ticks, self.hover_ticks
                                ),
                                &tags,
                            ),
                            2,
                        ));
                    }
                }
            } else if is_liquid_or_ladder {
                self.hover_ticks = 0;
                self.gravity_violations = self.gravity_violations.saturating_sub(1);
            } else if !prev_on_ground && self.air_ticks >= 3 {
                self.hover_ticks = 0;
                let predicted_dy = (prev_dy - gravity) * 0.98;
                if dy > predicted_dy + 0.08 && dy > 0.22 {
                    let tags = self.vertical_modifier_tags(now);
                    return Some(self.flag_movement(
                        cfg,
                        "fly",
                        append_tags(
                            format!(
                                "gravity violation air_ticks={} dy={dy:.3} predicted={predicted_dy:.3}",
                                self.air_ticks
                            ),
                            &tags,
                        ),
                        2,
                    ));
                } else if dy > predicted_dy + 0.05 && dy > -0.15 {
                    self.gravity_violations = self.gravity_violations.saturating_add(1);
                    if self.gravity_violations >= 5 {
                        let tags = self.vertical_modifier_tags(now);
                        return Some(self.flag_movement(
                            cfg,
                            "fly",
                            append_tags(
                                format!(
                                    "sustained gravity violation air_ticks={} dy={dy:.3} predicted={predicted_dy:.3} ticks={}",
                                    self.air_ticks, self.gravity_violations
                                ),
                                &tags,
                            ),
                            2,
                        ));
                    }
                } else {
                    self.gravity_violations = self.gravity_violations.saturating_sub(1);
                }
            }
        } else {
            self.hover_ticks = 0;
            self.gravity_violations = 0;
        }

        if self.gravity_violations == 0
            && self.air_speed_violations == 0
            && self.hover_ticks == 0
            && self.speed_ticks == 0
            && self.spider_ticks == 0
            && self.ground_spoof_ticks == 0
            && self.phase_ticks == 0
            && !(env.known && env.new_in_solid)
        {
            self.last_valid_pos = Some((x, y, z));
        }

        None
    }
}
