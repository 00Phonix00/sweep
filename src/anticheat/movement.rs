//! Movement checks.

use std::time::{Duration, Instant};

use super::*;

impl AntiCheatState {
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
                self.spider_ticks = 0;
                if in_grace || self.is_exempt_flight() {
                    self.air_launch_y = None;
                    self.nofall_ticks = 0;
                }
                return None;
            }
            self.spider_ticks = self.spider_ticks.saturating_sub(1);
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
            self.air_launch_y = mv.on_ground.then_some(y);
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
            self.air_launch_y = None;
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
            self.spider_ticks = 0;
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
            self.air_launch_y = Some(y);
            self.hover_ticks = 0;
            self.gravity_violations = 0;
            self.air_speed_violations = 0;
            self.spider_ticks = 0;
        } else {
            if prev_on_ground {
                self.air_launch_y = Some(py);
            }
            self.air_ticks = self.air_ticks.saturating_add(1);
        }

        // 3b. HighJump check: impossible takeoff velocity or mid-air height exceeding Jump Boost II.
        if cfg.high_jump && !mv.on_ground {
            if prev_on_ground && dy > 0.65 {
                return Some(self.flag_movement(
                    cfg,
                    "highjump",
                    format!("takeoff dy={dy:.3} max=0.65"),
                    3,
                ));
            }
            if dy > 0.0
                && let Some(launch_y) = self.air_launch_y
                && y - launch_y > 2.65
            {
                return Some(self.flag_movement(
                    cfg,
                    "highjump",
                    format!("height={:.3} max=2.65", y - launch_y),
                    3,
                ));
            }
        }

        // 3c. Step check: instant ground-to-ground vertical climb exceeding vanilla 0.6 step height.
        if cfg.step && mv.on_ground && prev_on_ground && dy > 0.62 {
            return Some(self.flag_movement(cfg, "step", format!("step dy={dy:.3} max=0.62"), 2));
        }

        // 3d. Spider check: sustained straight-up wall climb faster than vanilla ladders/vines (0.1176 b/tick).
        if cfg.spider {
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
            && self.spider_ticks == 0
        {
            self.last_valid_pos = Some((x, y, z));
        }

        None
    }
}
