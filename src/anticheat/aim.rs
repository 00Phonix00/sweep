//! Combat rotation heuristics (`aim`): GCD/sensitivity quantization, large snap-attacks,
//! and artificially rounded rotations.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::{AntiCheatConfig, AntiCheatState, Violation};

const COMBAT_WINDOW: Duration = Duration::from_secs(3);
const MAX_ROT_DELTAS: usize = 40;

const SNAP_YAW_THRESHOLD: f64 = 120.0;
const SNAP_FOLLOWUP_WINDOW: Duration = Duration::from_millis(100);
const SNAP_HISTORY_WINDOW: Duration = Duration::from_secs(10);
const SNAP_FLAG_COUNT: usize = 3;
const MAX_SNAP_HISTORY: usize = 16;

const MIN_DELTA_DEG: f64 = 0.05;
const MAX_GCD_DELTA_DEG: f64 = 20.0;
const GCD_TOLERANCE: f64 = 1.5e-4;
const GCD_MIN_DIVISOR: f64 = 1e-3;
const GCD_DIVIDE_ERR: f64 = 5e-4;
const GCD_FLAG_BUFFER: u32 = 15;

const ROUNDED_STREAK_THRESHOLD: u32 = 10;
const ROUNDED_DEFAULT_MULT_THRESHOLD: u32 = 16;

/// Returns the vanilla Minecraft mouse rotation step (in degrees per count) for a given
/// sensitivity setting `s` in `0.0..=1.0`: `f = (s * 0.6 + 0.2)^3 * 1.2`.
pub fn sensitivity_step(sensitivity: f64) -> f64 {
    let d = sensitivity * 0.6 + 0.2;
    d * d * d * 1.2
}

/// Computes the shortest unsigned angular yaw delta in degrees (`0.0..=180.0`),
/// handling both unbounded Minecraft yaw values and wrapped `[-180, 180]`/`[0, 360]` angles.
pub fn yaw_delta_deg(prev_yaw: f32, yaw: f32) -> f64 {
    let mut d = (f64::from(yaw) - f64::from(prev_yaw)) % 360.0;
    if d > 180.0 {
        d -= 360.0;
    } else if d < -180.0 {
        d += 360.0;
    }
    d.abs()
}

/// Computes an approximate floating-point GCD of `a` and `b` using the Euclidean algorithm
/// with `tolerance`, returning `0.0` if no common divisor above `tolerance` is found within
/// 64 iterations.
pub fn float_gcd(a: f64, b: f64, tolerance: f64) -> f64 {
    if !a.is_finite() || !b.is_finite() || !tolerance.is_finite() || tolerance <= 0.0 {
        return 0.0;
    }
    let mut x = a.abs();
    let mut y = b.abs();
    if x < y {
        std::mem::swap(&mut x, &mut y);
    }
    if y <= tolerance {
        return if x > tolerance { x } else { 0.0 };
    }
    for _ in 0..64 {
        let rem = x % y;
        if rem <= tolerance || (y - rem) <= tolerance {
            return y;
        }
        x = y;
        y = rem;
        if y <= tolerance {
            return 0.0;
        }
    }
    0.0
}

fn divides_approx(value: f64, divisor: f64, err: f64) -> bool {
    if divisor <= 1e-4 {
        return false;
    }
    let q = (value / divisor).round();
    q >= 1.0 && (value - q * divisor).abs() <= err
}

/// Computes and validates a common sensitivity divisor for a pair of pitch deltas.
///
/// Returns `Some(gcd)` when `a` and `b` share a divisor `> 1e-3` that divides both values
/// within `f32` quantization error, or `None` when the deltas appear non-quantized.
pub fn pitch_pair_gcd(a: f64, b: f64) -> Option<f64> {
    let g = float_gcd(a, b, GCD_TOLERANCE);
    if g <= GCD_MIN_DIVISOR {
        return None;
    }
    if divides_approx(a, g, GCD_DIVIDE_ERR) && divides_approx(b, g, GCD_DIVIDE_ERR) {
        Some(g)
    } else {
        None
    }
}

/// Returns `true` if `delta` is within `1e-4` of a multiple of `0.1` degrees (including integers).
pub fn is_rounded_tenth(delta: f64) -> bool {
    let scaled = delta.abs() * 10.0;
    (scaled - scaled.round()).abs() < 1e-4
}

fn is_multiple_of_default_step(delta: f64) -> bool {
    // Vanilla default sensitivity (s = 0.5) has step = 0.15 deg; even multiples (0.3, 0.6, ...)
    // also happen to be multiples of 0.1, so distinguish them from non-0.15 tenths (0.1, 0.2, 1.0).
    let step = 0.15;
    let q = (delta.abs() / step).round();
    (delta.abs() - q * step).abs() < 2e-3
}

/// Per-session aim heuristic state.
pub(crate) struct AimState {
    last_rot: Option<(f32, f32)>,
    last_attack_at: Option<Instant>,
    combat_deltas: VecDeque<(f64, f64)>,
    last_valid_dpitch: Option<f64>,
    gcd_buffer: u32,
    rounded_streak: u32,
    rounded_non_default: bool,
    pending_snap: Option<(Instant, f64)>,
    snap_times: VecDeque<Instant>,
}

impl AimState {
    pub(crate) fn new() -> Self {
        Self {
            last_rot: None,
            last_attack_at: None,
            combat_deltas: VecDeque::with_capacity(MAX_ROT_DELTAS),
            last_valid_dpitch: None,
            gcd_buffer: 0,
            rounded_streak: 0,
            rounded_non_default: false,
            pending_snap: None,
            snap_times: VecDeque::with_capacity(8),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.last_rot = None;
        self.last_attack_at = None;
        self.combat_deltas.clear();
        self.last_valid_dpitch = None;
        self.gcd_buffer = 0;
        self.rounded_streak = 0;
        self.rounded_non_default = false;
        self.pending_snap = None;
        self.snap_times.clear();
    }

    pub(crate) fn on_teleport(&mut self) {
        self.last_rot = None;
        self.last_valid_dpitch = None;
        self.rounded_streak = 0;
        self.rounded_non_default = false;
        self.pending_snap = None;
    }

    fn in_combat(&self, now: Instant) -> bool {
        self.last_attack_at
            .is_some_and(|t| now.saturating_duration_since(t) <= COMBAT_WINDOW)
    }
}

impl AntiCheatState {
    /// Resets aim tracking state (on login/respawn/switch).
    pub fn on_aim_reset(&mut self) {
        self.aim.reset();
    }

    /// Clears transient rotation deltas when the server teleports or rotates the player.
    pub fn on_aim_teleport(&mut self) {
        self.aim.on_teleport();
    }

    /// Records a combat attack for the aim combat window and evaluates snap-attacks.
    pub fn on_aim_attack(&mut self, cfg: &AntiCheatConfig, now: Instant) -> Option<Violation> {
        self.aim.last_attack_at = Some(now);
        if !cfg.aim {
            return None;
        }
        self.decay_vl(cfg, now);
        if self.is_exempt("aim", now) {
            self.aim.pending_snap = None;
            return None;
        }

        if let Some((snap_at, snap_dyaw)) = self.aim.pending_snap.take()
            && now.saturating_duration_since(snap_at) <= SNAP_FOLLOWUP_WINDOW
        {
            while let Some(&front) = self.aim.snap_times.front() {
                if now.saturating_duration_since(front) > SNAP_HISTORY_WINDOW {
                    self.aim.snap_times.pop_front();
                } else {
                    break;
                }
            }
            if self.aim.snap_times.len() >= MAX_SNAP_HISTORY {
                self.aim.snap_times.pop_front();
            }
            self.aim.snap_times.push_back(now);
            if self.aim.snap_times.len() >= SNAP_FLAG_COUNT {
                self.aim.snap_times.clear();
                return Some(self.flag(
                    cfg,
                    "aim",
                    format!("snap yaw={snap_dyaw:.1}deg ({SNAP_FLAG_COUNT} in 10s)"),
                    1,
                ));
            }
        }
        None
    }

    /// Evaluates a serverbound rotation update against the `aim` heuristics.
    pub fn check_aim_rotation(
        &mut self,
        cfg: &AntiCheatConfig,
        yaw: f32,
        pitch: f32,
        now: Instant,
    ) -> Option<Violation> {
        if !yaw.is_finite() || !pitch.is_finite() || pitch.abs() > 90.0 {
            return None;
        }
        let prev = self.aim.last_rot;
        self.aim.last_rot = Some((yaw, pitch));
        if !cfg.aim {
            return None;
        }
        let (prev_yaw, prev_pitch) = prev?;
        self.decay_vl(cfg, now);
        if self.is_exempt("aim", now) {
            return None;
        }

        let dyaw = yaw_delta_deg(prev_yaw, yaw);
        let dpitch = (f64::from(pitch) - f64::from(prev_pitch)).abs();

        // Track large single-packet yaw snaps regardless of prior combat state, since the
        // first snap-attack initiates combat.
        if dyaw > SNAP_YAW_THRESHOLD {
            self.aim.pending_snap = Some((now, dyaw));
        }

        if !self.aim.in_combat(now) {
            return None;
        }

        if self.aim.combat_deltas.len() >= MAX_ROT_DELTAS {
            self.aim.combat_deltas.pop_front();
        }
        self.aim.combat_deltas.push_back((dyaw, dpitch));

        // Pitch clamping at +-90 degrees breaks quantization and can produce round deltas.
        if pitch.abs() >= 89.9 || prev_pitch.abs() >= 89.9 {
            return None;
        }

        let mut violation = None;

        // 1. Rounded rotations: 10 consecutive non-zero deltas rounded to 0.1 degrees.
        if dyaw >= MIN_DELTA_DEG || dpitch >= MIN_DELTA_DEG {
            let yaw_rounded = dyaw < 1e-6 || is_rounded_tenth(dyaw);
            let pitch_rounded = dpitch < 1e-6 || is_rounded_tenth(dpitch);
            if yaw_rounded && pitch_rounded {
                self.aim.rounded_streak = self.aim.rounded_streak.saturating_add(1);
                if (dyaw >= MIN_DELTA_DEG && !is_multiple_of_default_step(dyaw))
                    || (dpitch >= MIN_DELTA_DEG && !is_multiple_of_default_step(dpitch))
                {
                    self.aim.rounded_non_default = true;
                }
                if (self.aim.rounded_streak >= ROUNDED_STREAK_THRESHOLD
                    && self.aim.rounded_non_default)
                    || self.aim.rounded_streak >= ROUNDED_DEFAULT_MULT_THRESHOLD
                {
                    let streak = self.aim.rounded_streak;
                    self.aim.rounded_streak = 0;
                    self.aim.rounded_non_default = false;
                    violation = Some(self.flag(
                        cfg,
                        "aim",
                        format!(
                            "rounded rotations streak={streak} (dyaw={dyaw:.3}, dpitch={dpitch:.3})"
                        ),
                        1,
                    ));
                }
            } else {
                self.aim.rounded_streak = 0;
                self.aim.rounded_non_default = false;
            }
        }

        // 2. GCD / mouse sensitivity quantization check on varied pitch deltas.
        if (MIN_DELTA_DEG..=MAX_GCD_DELTA_DEG).contains(&dpitch) {
            if let Some(prev_dp) = self.aim.last_valid_dpitch
                && (dpitch - prev_dp).abs() >= 1e-4
            {
                if pitch_pair_gcd(prev_dp, dpitch).is_none() {
                    self.aim.gcd_buffer = self.aim.gcd_buffer.saturating_add(1);
                    if self.aim.gcd_buffer >= GCD_FLAG_BUFFER && violation.is_none() {
                        self.aim.gcd_buffer = 0;
                        violation = Some(self.flag(
                            cfg,
                            "aim",
                            format!("non-quantized pitch deltas ({prev_dp:.5}, {dpitch:.5})"),
                            1,
                        ));
                    }
                } else {
                    self.aim.gcd_buffer = self.aim.gcd_buffer.saturating_sub(1);
                }
            }
            self.aim.last_valid_dpitch = Some(dpitch);
        }

        violation
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled_cfg() -> AntiCheatConfig {
        AntiCheatConfig {
            enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn pure_math_helpers() {
        assert!((sensitivity_step(0.5) - 0.15).abs() < 1e-12);
        assert!((sensitivity_step(0.0) - 0.0096).abs() < 1e-12);

        // Yaw wrapping across +-180 and unbounded 360-degree turns.
        assert!((yaw_delta_deg(179.0, -179.0) - 2.0).abs() < 1e-6);
        assert!((yaw_delta_deg(360.0, 0.0) - 0.0).abs() < 1e-6);
        assert!((yaw_delta_deg(0.0, 150.0) - 150.0).abs() < 1e-6);
        assert!((yaw_delta_deg(10.0, -170.0) - 180.0).abs() < 1e-6);

        // Quantized pitch deltas (s = 0.5 -> step = 0.15) share GCD 0.15.
        let g = pitch_pair_gcd(0.15, 0.45).expect("0.15 and 0.45 share GCD");
        assert!((g - 0.15).abs() < 1e-4);

        // Non-quantized irrational-like pair shares no valid sensitivity divisor.
        assert!(pitch_pair_gcd(0.314159, 0.718281).is_none());

        assert!(is_rounded_tenth(0.1));
        assert!(is_rounded_tenth(1.0));
        assert!(is_rounded_tenth(2.3));
        assert!(!is_rounded_tenth(0.15));
        assert!(!is_rounded_tenth(0.32955));
    }

    #[test]
    fn aim_gcd_allows_quantized_mouse_and_flags_smooth_aimbot() {
        let cfg = enabled_cfg();
        let base = Instant::now();

        // 1. Legitimate mouse-like quantized sequence at s = 0.5 (step = 0.15 deg).
        let mut ac = AntiCheatState::new(base);
        let mut t = base;
        let step = sensitivity_step(0.5) as f32;
        let mut yaw = 0.0_f32;
        let mut pitch = 5.0_f32;
        let counts: [i32; 12] = [1, -3, 2, 5, -1, 4, -7, 3, -2, 6, -5, 1];
        assert!(ac.on_aim_attack(&cfg, t).is_none());
        assert!(ac.check_aim_rotation(&cfg, yaw, pitch, t).is_none());
        for i in 0..80 {
            t += Duration::from_millis(50);
            if i % 10 == 0 {
                assert!(ac.on_aim_attack(&cfg, t).is_none());
            }
            let cy = counts[i % counts.len()];
            let cp = counts[(i * 3 + 1) % counts.len()];
            yaw += cy as f32 * step;
            pitch = (pitch + cp as f32 * step).clamp(-80.0, 80.0);
            assert!(
                ac.check_aim_rotation(&cfg, yaw, pitch, t).is_none(),
                "legit s=0.5 mouse sequence must never flag at step {i}"
            );
        }

        // 2. Smooth non-quantized aimbot tracking a moving target must flag.
        let mut ac_bot = AntiCheatState::new(base);
        let mut t = base;
        let mut pitch = 0.0_f32;
        let mut yaw = 0.0_f32;
        assert!(ac_bot.on_aim_attack(&cfg, t).is_none());
        assert!(ac_bot.check_aim_rotation(&cfg, yaw, pitch, t).is_none());
        let mut flagged = false;
        for step_idx in 1..=45 {
            t += Duration::from_millis(50);
            if step_idx % 10 == 0 {
                let _ = ac_bot.on_aim_attack(&cfg, t);
            }
            let tf = step_idx as f64;
            let target_y = 1.5 * (tf * 0.23).sin() + 0.7 * (tf * 0.41).cos();
            let target_dist = 2.5 + 0.8 * (tf * 0.17).cos();
            let target_pitch = -target_y.atan2(target_dist).to_degrees() as f32;
            pitch += (target_pitch - pitch) * 0.35;
            yaw += (0.73 * (tf * 0.31).cos()) as f32;
            if let Some(v) = ac_bot.check_aim_rotation(&cfg, yaw, pitch, t) {
                assert_eq!(v.check, "aim");
                assert_eq!(v.vl, 1);
                flagged = true;
                break;
            }
        }
        assert!(flagged, "smooth non-quantized aimbot should flag aim");

        // 3. Very small deltas (< 0.05 deg, e.g. controller/cinematic camera) must never flag.
        let mut ac_small = AntiCheatState::new(base);
        let mut t = base;
        let mut pitch = 0.0_f32;
        assert!(ac_small.on_aim_attack(&cfg, t).is_none());
        assert!(ac_small.check_aim_rotation(&cfg, 0.0, pitch, t).is_none());
        for i in 1..=50 {
            t += Duration::from_millis(50);
            if i % 10 == 0 {
                assert!(ac_small.on_aim_attack(&cfg, t).is_none());
            }
            pitch += (0.01 + 0.02 * (i as f64 * 0.73).sin().abs()) as f32;
            assert!(
                ac_small.check_aim_rotation(&cfg, 0.0, pitch, t).is_none(),
                "small controller/cinematic deltas must not flag"
            );
        }
    }

    #[test]
    fn aim_snap_flags_after_three_snap_attacks_and_ignores_non_attacks() {
        let cfg = enabled_cfg();
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let mut t = base;

        assert!(ac.check_aim_rotation(&cfg, 0.0, 0.0, t).is_none());

        // Large yaw turns without an immediate attack never flag.
        for i in 1..=6 {
            t += Duration::from_millis(200);
            let yaw = if i % 2 == 0 { 0.0 } else { 150.0 };
            assert!(ac.check_aim_rotation(&cfg, yaw, 0.0, t).is_none());
        }

        // Three >120 deg snaps immediately followed by an attack within 10 s flag on the 3rd.
        let mut flagged = false;
        let mut yaw = 0.0_f32;
        for snap_idx in 0..3 {
            t += Duration::from_millis(500);
            yaw += 145.0;
            assert!(ac.check_aim_rotation(&cfg, yaw, 0.0, t).is_none());
            t += Duration::from_millis(50);
            if let Some(v) = ac.on_aim_attack(&cfg, t) {
                assert_eq!(snap_idx, 2, "must not flag before 3rd snap-attack");
                assert_eq!(v.check, "aim");
                assert_eq!(v.vl, 1);
                flagged = true;
            }
        }
        assert!(flagged, "3 snap-attacks in 10s should flag aim");
    }

    #[test]
    fn aim_rounded_rotations_flags_after_ten_consecutive() {
        let cfg = enabled_cfg();
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let mut t = base;

        assert!(ac.on_aim_attack(&cfg, t).is_none());
        assert!(ac.check_aim_rotation(&cfg, 0.0, 0.0, t).is_none());

        let mut yaw = 0.0_f32;
        let mut pitch = 0.0_f32;
        let mut flagged_at = None;
        for i in 1..=12 {
            t += Duration::from_millis(50);
            yaw += 1.0;
            pitch += 0.2;
            if let Some(v) = ac.check_aim_rotation(&cfg, yaw, pitch, t) {
                assert_eq!(v.check, "aim");
                assert_eq!(v.vl, 1);
                flagged_at = Some(i);
                break;
            }
        }
        assert_eq!(flagged_at, Some(10));
    }

    #[test]
    fn aim_disabled_and_teleport_reset() {
        let mut cfg = enabled_cfg();
        cfg.aim = false;
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let mut t = base;
        assert!(ac.on_aim_attack(&cfg, t).is_none());
        assert!(ac.check_aim_rotation(&cfg, 0.0, 0.0, t).is_none());
        for i in 1..=20 {
            t += Duration::from_millis(50);
            assert!(
                ac.check_aim_rotation(&cfg, i as f32, i as f32 * 0.5, t)
                    .is_none()
            );
        }

        // Server teleport clears pending snap so a server-forced turn cannot cause a snap flag.
        let cfg = enabled_cfg();
        let mut ac2 = AntiCheatState::new(base);
        let mut t = base;
        assert!(ac2.check_aim_rotation(&cfg, 0.0, 0.0, t).is_none());
        for _ in 0..5 {
            t += Duration::from_millis(200);
            ac2.on_aim_teleport();
            assert!(ac2.check_aim_rotation(&cfg, 180.0, 0.0, t).is_none());
            assert!(ac2.on_aim_attack(&cfg, t).is_none());
        }
    }
}
