use super::*;
use crate::protocol::Writer;
use crate::versions::p;

fn enabled_cfg() -> AntiCheatConfig {
    AntiCheatConfig {
        enabled: true,
        action: "kick".into(),
        vl_kick: 10,
        ..Default::default()
    }
}

fn after_join(base: Instant) -> Instant {
    base + JOIN_GRACE + Duration::from_secs(1)
}

fn pos_move(x: f64, y: f64, z: f64, on_ground: bool) -> MovePacket {
    MovePacket {
        pos: Some((x, y, z)),
        rot: None,
        on_ground,
    }
}

#[test]
fn config_validation() {
    let mut cfg = AntiCheatConfig::default();
    assert!(!cfg.enabled);
    assert!(cfg.validate().is_ok());

    cfg.action = "ban".into();
    assert!(cfg.validate().is_err());

    cfg.action = "kick".into();
    cfg.vl_kick = 0;
    assert!(cfg.validate().is_err());

    cfg.vl_kick = 15;
    cfg.max_horizontal_speed = 0.0;
    assert!(cfg.validate().is_err());

    cfg.max_horizontal_speed = f64::NAN;
    assert!(cfg.validate().is_err());

    cfg.max_horizontal_speed = 1.25;
    cfg.max_packets_per_sec = 0;
    assert!(cfg.validate().is_err());

    cfg.max_packets_per_sec = 26;
    cfg.max_reach = 0.0;
    assert!(cfg.validate().is_err());

    cfg.max_reach = f64::NAN;
    assert!(cfg.validate().is_err());

    cfg.max_reach = 3.4;
    cfg.max_cps = 0;
    assert!(cfg.validate().is_err());

    cfg.max_cps = 20;
    assert!(cfg.validate().is_ok());
}

#[test]
fn bad_packets_pitch_nan_and_bounds() {
    let cfg = enabled_cfg();
    let now = Instant::now();
    let mut ac = AntiCheatState::new(now);

    // Impossible pitch flags even during join grace.
    let v = ac
        .check_move(
            &cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: Some((0.0, 95.0)),
                on_ground: true,
            },
            &MoveEnv::unknown(),
            now,
        )
        .expect("pitch > 90 should flag");
    assert_eq!(v.check, "bad_packets");

    // NaN coordinate flags.
    let v = ac
        .check_move(
            &cfg,
            pos_move(f64::NAN, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            now,
        )
        .expect("NaN pos should flag");
    assert_eq!(v.check, "bad_packets");
    assert!(v.should_kick); // 5 + 5 >= 10

    // Out of bounds coordinate flags.
    let v = ac
        .check_move(
            &cfg,
            pos_move(3.1e7, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            now,
        )
        .expect("out-of-bounds pos should flag");
    assert_eq!(v.check, "bad_packets");
}

#[test]
fn fly_detected_and_creative_exempt() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    // Initial grounded position.
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );

    // Hover airborne for 20 ticks after a normal takeoff -> should flag fly.
    let mut flagged = false;
    for i in 1..=20 {
        t += Duration::from_millis(50);
        if let Some(v) = ac.check_move(
            &cfg,
            pos_move(i as f64 * 0.2, 64.42, 0.0, false),
            &MoveEnv::unknown(),
            t,
        ) {
            assert_eq!(v.check, "fly");
            flagged = true;
            break;
        }
    }
    assert!(flagged, "sustained hovering should flag fly");

    // Creative / allow_flying must never flag fly.
    let mut ac_fly = AntiCheatState::new(base);
    ac_fly.on_abilities(true);
    let mut t = after_join(base);
    assert!(
        ac_fly
            .check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    for i in 1..=30 {
        t += Duration::from_millis(50);
        assert!(
            ac_fly
                .check_move(
                    &cfg,
                    pos_move(i as f64 * 0.5, 64.0 + i as f64 * 0.3, 0.0, false),
                    &MoveEnv::unknown(),
                    t
                )
                .is_none()
        );
    }
}

#[test]
fn nofall_detected_without_false_positive_on_landing() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    // Legitimate fall from cliff and single landing tick with dy = -1.0 onto a 1/64-aligned block (78.0).
    assert!(
        ac.check_move(
            &cfg,
            pos_move(0.0, 80.0, 0.0, false),
            &MoveEnv::unknown(),
            t
        )
        .is_none()
    );
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(
            &cfg,
            pos_move(0.0, 79.0, 0.0, false),
            &MoveEnv::unknown(),
            t
        )
        .is_none()
    );
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 78.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 78.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );

    // NoFall: steep fall while claiming on_ground = true across ticks.
    t += Duration::from_millis(50);
    let v = ac
        .check_move(&cfg, pos_move(0.0, 77.0, 0.0, true), &MoveEnv::unknown(), t)
        .expect("steep fall claiming on_ground should flag");
    assert_eq!(v.check, "nofall");

    // Sustained moderate fall (dy = -0.25) claiming on_ground = true.
    let mut ac2 = AntiCheatState::new(base);
    let mut t2 = after_join(base);
    assert!(
        ac2.check_move(
            &cfg,
            pos_move(0.0, 80.0, 0.0, true),
            &MoveEnv::unknown(),
            t2
        )
        .is_none()
    );
    let mut flagged = false;
    for step in 1..=4 {
        t2 += Duration::from_millis(50);
        if let Some(v) = ac2.check_move(
            &cfg,
            pos_move(0.0, 80.0 - step as f64 * 0.25, 0.0, true),
            &MoveEnv::unknown(),
            t2,
        ) {
            assert_eq!(v.check, "nofall");
            flagged = true;
            break;
        }
    }
    assert!(
        flagged,
        "sustained falling with on_ground=true should flag nofall"
    );
}

#[test]
fn speed_detected_and_grace_protects_teleport_and_velocity() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    t += Duration::from_millis(50);
    let v = ac
        .check_move(&cfg, pos_move(2.5, 64.0, 0.0, true), &MoveEnv::unknown(), t)
        .expect("2.5 blocks/tick should flag speed");
    assert_eq!(v.check, "speed");

    // Teleport grace prevents false flag.
    ac.on_server_position(
        ServerPosition {
            x: 100.0,
            y: 64.0,
            z: 100.0,
            rel_x: false,
            rel_y: false,
            rel_z: false,
        },
        t,
    );
    assert!(!ac.on_teleport_confirm(Some(1), t));
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(
            &cfg,
            pos_move(105.0, 64.0, 100.0, false),
            &MoveEnv::unknown(),
            t
        )
        .is_none()
    );

    // Velocity grace prevents false flag on knockback.
    t += Duration::from_secs(3);
    ac.on_velocity(t);
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(
            &cfg,
            pos_move(108.0, 65.5, 100.0, false),
            &MoveEnv::unknown(),
            t
        )
        .is_none()
    );
}

#[test]
fn timer_detected_and_normal_20tps_passes() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    // Normal 20 packets/sec passes cleanly.
    for _ in 0..40 {
        t += Duration::from_millis(50);
        assert!(
            ac.check_move(
                &cfg,
                MovePacket {
                    pos: None,
                    rot: None,
                    on_ground: true,
                },
                &MoveEnv::unknown(),
                t,
            )
            .is_none()
        );
    }

    // Burst of 30 packets within 300ms flags timer.
    let mut flagged = false;
    for _ in 0..30 {
        t += Duration::from_millis(10);
        if let Some(v) = ac.check_move(
            &cfg,
            MovePacket {
                pos: None,
                rot: None,
                on_ground: true,
            },
            &MoveEnv::unknown(),
            t,
        ) {
            assert_eq!(v.check, "timer");
            flagged = true;
            break;
        }
    }
    assert!(flagged, "30 packets in 300ms should flag timer");
}

#[test]
fn normal_sprint_jump_never_flags() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    let mut x = 0.0;
    let mut y = 64.0;
    assert!(
        ac.check_move(&cfg, pos_move(x, y, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );

    // Simulate 3 consecutive vanilla sprint-jumps (~12 ticks each):
    // horizontal speed boosts to ~0.612 on jump then decays by 0.91 + 0.026 per air tick.
    let dy_curve = [
        0.42, 0.3332, 0.2481, 0.1647, 0.0830, 0.0030, -0.0755, -0.1524, -0.2278, -0.3016, -0.3740,
        -0.1207,
    ];
    for _jump in 0..3 {
        let mut horiz = 0.612;
        for (idx, &dy) in dy_curve.iter().enumerate() {
            t += Duration::from_millis(50);
            if idx > 0 {
                horiz = horiz * 0.91 + 0.026;
            }
            x += horiz;
            y = if idx == dy_curve.len() - 1 {
                64.0
            } else {
                y + dy
            };
            let on_ground = idx == dy_curve.len() - 1;
            let res = ac.check_move(&cfg, pos_move(x, y, 0.0, on_ground), &MoveEnv::unknown(), t);
            assert!(
                res.is_none(),
                "normal sprint-jump tick {idx} should not flag: {res:?}"
            );
        }
    }
}

#[test]
fn vl_decay_reduces_violation_level() {
    let mut cfg = enabled_cfg();
    cfg.vl_decay_secs = 10;
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);

    let v = ac
        .check_move(
            &cfg,
            MovePacket {
                pos: None,
                rot: Some((0.0, 91.0)),
                on_ground: true,
            },
            &MoveEnv::unknown(),
            base,
        )
        .unwrap();
    assert_eq!(v.vl, 5);

    // After 35 seconds, 3 VL should decay (5 -> 2).
    let later = base + Duration::from_secs(35);
    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: None,
                rot: Some((0.0, 0.0)),
                on_ground: true,
            },
            &MoveEnv::unknown(),
            later,
        )
        .is_none()
    );
    assert_eq!(ac.vl(), 2);
}

#[test]
fn protocol_on_ground_bit_and_cb_position_layouts() {
    // 1.21.1 (767): plain bool byte.
    assert!(!parse_on_ground(0x00, p::V1_21));
    assert!(parse_on_ground(0x01, p::V1_21));
    // 1.21.2 (768): flags byte (bit 0 = on_ground, bit 1 = horizontal_collision).
    assert!(!parse_on_ground(0x02, p::V1_21_2));
    assert!(parse_on_ground(0x03, p::V1_21_2));

    // 1.20.2-1.21.1 cb_position layout: x, y, z, yaw, pitch, flags(u8), teleport_id(varint)
    let mut old = Vec::new();
    old.extend_from_slice(&10.0f64.to_be_bytes());
    old.extend_from_slice(&70.0f64.to_be_bytes());
    old.extend_from_slice(&(-5.0f64).to_be_bytes());
    old.extend_from_slice(&0.0f32.to_be_bytes());
    old.extend_from_slice(&0.0f32.to_be_bytes());
    old.push(0x02); // rel_y = true
    old.push(1); // teleport_id = 1
    let parsed = parse_cb_position(&old, p::V1_21).unwrap();
    assert_eq!((parsed.x, parsed.y, parsed.z), (10.0, 70.0, -5.0));
    assert!(!parsed.rel_x && parsed.rel_y && !parsed.rel_z);

    // 1.21.2+ cb_position layout: teleport_id(varint), x, y, z, dx, dy, dz, yaw, pitch, flags(u32)
    let mut modern = Vec::new();
    modern.push(7); // teleport_id = 7
    modern.extend_from_slice(&12.5f64.to_be_bytes());
    modern.extend_from_slice(&64.0f64.to_be_bytes());
    modern.extend_from_slice(&3.5f64.to_be_bytes());
    modern.extend_from_slice(&0.0f64.to_be_bytes());
    modern.extend_from_slice(&0.0f64.to_be_bytes());
    modern.extend_from_slice(&0.0f64.to_be_bytes());
    modern.extend_from_slice(&0.0f32.to_be_bytes());
    modern.extend_from_slice(&0.0f32.to_be_bytes());
    modern.extend_from_slice(&0x05u32.to_be_bytes()); // rel_x & rel_z
    let parsed = parse_cb_position(&modern, p::V1_21_2).unwrap();
    assert_eq!((parsed.x, parsed.y, parsed.z), (12.5, 64.0, 3.5));
    assert!(parsed.rel_x && !parsed.rel_y && parsed.rel_z);
}

#[test]
fn flags_stationary_hover_antikick_bobbing_and_ground_spoof_climb() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let after_grace = base + Duration::from_secs(5);

    // 1. Stationary mid-air hover (MoveGround with pos=None, on_ground=false):
    //    < 40 hover ticks does not flag (ladder/water tolerance), >= 40 hover ticks flags fly.
    let mut ac = AntiCheatState::new(base);
    let mut flagged_early = false;
    let mut flagged = false;
    for i in 0..55u64 {
        let t = after_grace + Duration::from_millis(50 * i);
        if let Some(v) = ac.check_move(
            &cfg,
            MovePacket {
                pos: None,
                rot: None,
                on_ground: false,
            },
            &MoveEnv::unknown(),
            t,
        ) {
            assert_eq!(v.check, "fly");
            if i < 40 {
                flagged_early = true;
            }
            flagged = true;
            break;
        }
    }
    assert!(
        !flagged_early,
        "stationary hover must require >= 40 hover ticks"
    );
    assert!(flagged, "stationary mid-air hover should flag fly");

    // 2. Anti-kick slow-glide fly while moving horizontally (dy = -0.07, horiz = 0.28)
    let mut ac = AntiCheatState::new(base);
    let mut x = 0.0;
    let mut y = 80.0;
    let mut flagged = false;
    for i in 0..18u64 {
        let t = after_grace + Duration::from_millis(50 * i);
        x += 0.28;
        y -= 0.07;
        if let Some(v) = ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((x, y, 0.0)),
                rot: None,
                on_ground: false,
            },
            &MoveEnv::unknown(),
            t,
        ) {
            assert_eq!(v.check, "fly");
            flagged = true;
            break;
        }
    }
    assert!(flagged, "anti-kick slow-glide fly should flag fly");

    // 3. Ground-spoofed vertical climb fallback to fly when step is disabled (on_ground = true, dy = 0.8)
    let mut fly_only_cfg = enabled_cfg();
    fly_only_cfg.step = false;
    let mut ac = AntiCheatState::new(base);
    assert!(
        ac.check_move(
            &fly_only_cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: None,
                on_ground: true,
            },
            &MoveEnv::unknown(),
            after_grace,
        )
        .is_none()
    );
    let v = ac
        .check_move(
            &fly_only_cfg,
            MovePacket {
                pos: Some((0.0, 64.8, 0.0)),
                rot: None,
                on_ground: true,
            },
            &MoveEnv::unknown(),
            after_grace + Duration::from_millis(50),
        )
        .expect("ground-spoofed climb should flag fly when step is disabled");
    assert_eq!(v.check, "fly");
}

#[test]
fn flags_sustained_speed_clicktp_and_blink() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let after_grace = base + Duration::from_secs(5);

    // 1. Sustained speed hack (0.70 blocks/tick, below single-tick 0.95 spike)
    let mut ac = AntiCheatState::new(base);
    let mut x = 0.0;
    let mut flagged = false;
    for i in 0..12u64 {
        let t = after_grace + Duration::from_millis(50 * i);
        x += 0.70;
        if let Some(v) = ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((x, 64.0, 0.0)),
                rot: None,
                on_ground: true,
            },
            &MoveEnv::unknown(),
            t,
        ) {
            assert_eq!(v.check, "speed");
            flagged = true;
            break;
        }
    }
    assert!(flagged, "sustained 0.70 b/tick speed should flag speed");

    // 2. ClickTP (10 blocks in 1 tick without server teleport)
    let mut ac = AntiCheatState::new(base);
    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: None,
                on_ground: true,
            },
            &MoveEnv::unknown(),
            after_grace,
        )
        .is_none()
    );
    let v = ac
        .check_move(
            &cfg,
            MovePacket {
                pos: Some((10.0, 64.0, 0.0)),
                rot: None,
                on_ground: true,
            },
            &MoveEnv::unknown(),
            after_grace + Duration::from_millis(50),
        )
        .expect("10-block single-tick jump should flag clicktp");
    assert_eq!(v.check, "clicktp");

    // 3. Blink (1s silence gap followed by rapid burst covering > 3 blocks; timer disabled here to isolate blink)
    let mut blink_cfg = enabled_cfg();
    blink_cfg.timer = false;
    let mut ac = AntiCheatState::new(base);
    assert!(
        ac.check_move(
            &blink_cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: None,
                on_ground: true,
            },
            &MoveEnv::unknown(),
            after_grace,
        )
        .is_none()
    );
    let after_gap = after_grace + Duration::from_secs(1);
    let mut bx = 0.0;
    let mut blink_flagged = false;
    for i in 0..12u64 {
        bx += 0.35;
        if let Some(v) = ac.check_move(
            &blink_cfg,
            MovePacket {
                pos: Some((bx, 64.0, 0.0)),
                rot: None,
                on_ground: true,
            },
            &MoveEnv::unknown(),
            after_gap + Duration::from_millis(5 * i),
        ) {
            assert_eq!(v.check, "blink");
            blink_flagged = true;
            break;
        }
    }
    assert!(
        blink_flagged,
        "1s gap + rapid distance burst should flag blink"
    );
}

/// A synthetic client for the `timer` check: sends one movement packet per (possibly
/// skewed) tick, answers proxy clock pings in stream order, and lets a test delay delivery.
struct TimerClient {
    ac: AntiCheatState,
    cfg: AntiCheatConfig,
    /// Packets produced by the client but not yet delivered to the proxy (in order).
    in_flight: Vec<TimerPkt>,
}

enum TimerPkt {
    Move,
    Pong(i32),
}

impl TimerClient {
    fn new(base: Instant) -> Self {
        let mut cfg = enabled_cfg();
        cfg.blink = false;
        Self {
            ac: AntiCheatState::new(base),
            cfg,
            in_flight: Vec::new(),
        }
    }

    /// Delivers everything in flight at proxy time `t` (in order); the proxy may queue a
    /// clock ping on each movement packet, which the client sees `rtt_to_client` later.
    /// Returns the first violation.
    fn deliver(&mut self, t: Instant, pings: &mut Vec<i32>) -> Option<Violation> {
        let mut first = None;
        for pkt in std::mem::take(&mut self.in_flight) {
            match pkt {
                TimerPkt::Pong(id) => {
                    let _ = self.ac.on_transaction_pong(&self.cfg, id, t);
                }
                TimerPkt::Move => {
                    if let Some(id) = self.ac.maybe_clock_ping(&self.cfg, t) {
                        pings.push(id);
                    }
                    let v = self.ac.check_move(
                        &self.cfg,
                        MovePacket {
                            pos: None,
                            rot: None,
                            on_ground: true,
                        },
                        &MoveEnv::unknown(),
                        t,
                    );
                    if first.is_none() {
                        first = v;
                    }
                }
            }
        }
        first
    }
}

/// Runs a client for `ticks` client ticks of `tick_ms`, with a one-way latency of `lat_ms` and
/// an optional network freeze: packets produced in `[freeze_from, freeze_from + freeze_ms)`
/// are held and delivered together when it ends. Pongs answer pings in stream order.
/// `answer_pongs_during_freeze` models a blink cheat that releases pongs but holds movement.
fn run_timer_client(
    tick_ms: u64,
    ticks: u32,
    lat_ms: u64,
    freeze: Option<(u64, u64)>,
    answer_pongs_during_freeze: bool,
) -> Option<Violation> {
    let base = Instant::now();
    let start = after_join(base);
    let mut c = TimerClient::new(base);
    // Pings the proxy sent, with the client-side time they arrive.
    let mut ping_arrivals: Vec<(u64, i32)> = Vec::new();
    for i in 0..ticks {
        let client_t = u64::from(i) * tick_ms;
        let frozen = freeze.is_some_and(|(from, len)| client_t >= from && client_t < from + len);
        // Server traffic flows every tick: the proxy may attach a clock ping to it. During a
        // real network freeze it reaches the client only when the network comes back.
        let proxy_ms = client_t + lat_ms;
        if let Some(id) =
            c.ac.maybe_clock_ping(&c.cfg, start + Duration::from_millis(proxy_ms))
        {
            let mut arrive = proxy_ms + lat_ms;
            if !answer_pongs_during_freeze
                && let Some((from, len)) = freeze
                && arrive >= from
                && arrive < from + len
            {
                arrive = from + len;
            }
            ping_arrivals.push((arrive, id));
        }
        // Client processes pings that reached it before this tick, answering in order.
        let mut answered = Vec::new();
        ping_arrivals.retain(|&(arrive, id)| {
            if arrive <= client_t {
                answered.push(id);
                false
            } else {
                true
            }
        });
        if frozen && answer_pongs_during_freeze {
            // Blink: pongs go out immediately, ahead of the held movement packets.
            let held = std::mem::take(&mut c.in_flight);
            c.in_flight.extend(answered.into_iter().map(TimerPkt::Pong));
            let mut pings = Vec::new();
            let t = start + Duration::from_millis(client_t + lat_ms);
            if let Some(v) = c.deliver(t, &mut pings) {
                return Some(v);
            }
            c.in_flight = held;
        } else {
            c.in_flight.extend(answered.into_iter().map(TimerPkt::Pong));
        }
        c.in_flight.push(TimerPkt::Move);
        if frozen {
            continue;
        }
        let t = start + Duration::from_millis(client_t + lat_ms);
        let mut pings = Vec::new();
        let v = c.deliver(t, &mut pings);
        let proxy_ms = client_t + lat_ms;
        ping_arrivals.extend(pings.into_iter().map(|id| (proxy_ms + lat_ms, id)));
        if v.is_some() {
            return v;
        }
    }
    None
}

#[test]
fn timer_tolerates_network_freezes_and_catches_speedups_and_blink() {
    // Legit 20 tps clients never flag, whatever the latency or freeze length: packets (and
    // pongs) delayed by the network arrive in order and carry their own timing.
    for lat in [0, 30, 150, 400] {
        assert!(
            run_timer_client(50, 400, lat, None, false).is_none(),
            "steady, lat={lat}"
        );
        for freeze in [300, 800, 2000, 5000] {
            let v = run_timer_client(50, 400, lat, Some((3000, freeze)), false);
            assert!(
                v.is_none(),
                "network freeze {freeze}ms at lat={lat}ms flagged: {v:?}"
            );
        }
    }
    // A slightly slow client (19 tps) never flags either.
    assert!(run_timer_client(53, 400, 50, Some((4000, 1500)), false).is_none());

    // Timer speed-ups flag within a few seconds.
    for (tick, max_ticks) in [(43u64, 200u32), (40, 120), (25, 60)] {
        let v = run_timer_client(tick, max_ticks, 50, None, false);
        assert_eq!(
            v.map(|v| v.check),
            Some("timer"),
            "{tick}ms ticks should flag timer"
        );
    }

    // Blink: holding movement for 1.5 s while still answering pings, then flushing it, flags.
    let v = run_timer_client(50, 200, 50, Some((3000, 1500)), true);
    assert_eq!(
        v.map(|v| v.check),
        Some("timer"),
        "blink flush should flag timer"
    );
}

#[test]
fn timer_jitter_without_transactions_never_flags() {
    // Before the first pong (or in fallback mode) the clock floor sits a second behind real
    // time, so ordinary jitter and short bursts cannot flag.
    let mut cfg = enabled_cfg();
    cfg.blink = false;
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);
    let pattern = [
        50, 90, 10, 50, 75, 25, 50, 110, 5, 50, 50, 50, 400, 0, 0, 0, 0, 0, 0, 0,
    ];
    for _ in 0..20 {
        for &dt in &pattern {
            t += Duration::from_millis(dt);
            let v = ac.check_move(
                &cfg,
                MovePacket {
                    pos: None,
                    rot: None,
                    on_ground: true,
                },
                &MoveEnv::unknown(),
                t,
            );
            assert!(v.is_none(), "jitter dt={dt}ms flagged: {v:?}");
        }
    }
}

#[test]
fn grim_gravity_prediction_catches_airjump_and_allows_vanilla_jump() {
    let cfg = enabled_cfg();
    let base = Instant::now();

    // 1. Exact vanilla jump parabola passes with zero flags.
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);
    let mut y = 64.0;
    assert!(
        ac.check_move(&cfg, pos_move(0.0, y, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    let mut dy = 0.42;
    for tick in 0..11 {
        t += Duration::from_millis(50);
        y += dy;
        let res = ac.check_move(&cfg, pos_move(0.0, y, 0.0, false), &MoveEnv::unknown(), t);
        assert!(
            res.is_none(),
            "vanilla jump tick {tick} (dy={dy:.4}) should not flag: {res:?}"
        );
        dy = (dy - 0.08) * 0.98;
    }
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );

    // 2. Mid-air AirJump / HighJump after apex flags fly immediately.
    let mut ac_jump = AntiCheatState::new(base);
    let mut tj = after_join(base);
    assert!(
        ac_jump
            .check_move(
                &cfg,
                pos_move(0.0, 64.0, 0.0, true),
                &MoveEnv::unknown(),
                tj
            )
            .is_none()
    );
    let steps = [64.42, 64.7532, 65.0013, 65.42]; // sudden +0.4187 boost on air_tick 4!
    let mut flagged = false;
    for &ny in &steps {
        tj += Duration::from_millis(50);
        if let Some(v) =
            ac_jump.check_move(&cfg, pos_move(0.0, ny, 0.0, false), &MoveEnv::unknown(), tj)
        {
            assert_eq!(v.check, "fly");
            flagged = true;
            break;
        }
    }
    assert!(flagged, "mid-air jump boost should flag fly");
}

#[test]
fn grim_air_drag_catches_bhop_strafe_at_045_blocks_per_tick() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    let mut x = 0.0;
    let mut y = 64.0;
    assert!(
        ac.check_move(&cfg, pos_move(x, y, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );

    // Constant 0.45 b/tick in mid-air following a normal vertical parabola violates 0.91 air drag.
    let mut dy = 0.42;
    let mut flagged = false;
    for _ in 0..10 {
        t += Duration::from_millis(50);
        x += 0.45;
        y += dy;
        dy = (dy - 0.08) * 0.98;
        if let Some(v) = ac.check_move(&cfg, pos_move(x, y, 0.0, false), &MoveEnv::unknown(), t) {
            assert_eq!(v.check, "speed");
            flagged = true;
            break;
        }
    }
    assert!(
        flagged,
        "constant 0.45 b/tick air-speed / bhop should flag speed"
    );
}

#[test]
fn grim_groundspoof_1_64_grid_detection() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    assert!(
        ac.check_move(
            &cfg,
            pos_move(0.0, 70.0, 0.0, false),
            &MoveEnv::unknown(),
            t
        )
        .is_none()
    );
    // Landing on a valid 1/64 grid boundary (slab at 69.5, carpet at 69.0625) passes.
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 69.5, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(
            &cfg,
            pos_move(0.0, 69.0625, 0.0, true),
            &MoveEnv::unknown(),
            t
        )
        .is_none()
    );

    // Moving downward with on_ground = true on an off-1/64 Y (68.73) flags nofall (groundspoof).
    t += Duration::from_millis(50);
    let v = ac
        .check_move(
            &cfg,
            pos_move(0.0, 68.73, 0.0, true),
            &MoveEnv::unknown(),
            t,
        )
        .expect("off-1/64-grid downward on_ground should flag nofall");
    assert_eq!(v.check, "nofall");
    assert!(v.detail.contains("groundspoof"));
}

#[test]
fn setback_cb_position_roundtrip_and_teleport_confirm_absorption() {
    // 1. Round-trip encode_cb_position for 1.20.2–1.21.1 and 1.21.2+.
    for proto in [p::V1_21, p::V1_21_2] {
        let tid = SETBACK_TELEPORT_ID_BASE + 7;
        let pkt = encode_cb_position(0x40, proto, 12.5, 64.0, -8.25, 90.0, -15.0, tid);
        assert_eq!(pkt.id, 0x40);
        let parsed = parse_cb_position(&pkt.data, proto).unwrap();
        assert_eq!((parsed.x, parsed.y, parsed.z), (12.5, 64.0, -8.25));
        assert!(!parsed.rel_x && !parsed.rel_y && !parsed.rel_z);
        assert_eq!(parse_cb_position_teleport_id(&pkt.data, proto), Some(tid));
    }

    // 2. ClickTP triggers setback to last_valid_pos, and teleport_confirm absorbs the setback ID.
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    cfg.setback = true;
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((1.0, 64.0, 2.0)),
                rot: Some((45.0, 10.0)),
                on_ground: true,
            },
            &MoveEnv::unknown(),
            t,
        )
        .is_none()
    );
    t += Duration::from_millis(50);
    let v = ac
        .check_move(
            &cfg,
            pos_move(20.0, 64.0, 2.0, true),
            &MoveEnv::unknown(),
            t,
        )
        .expect("ClickTP should flag");
    assert_eq!(v.check, "clicktp");
    let sb = v.setback.expect("setback should be issued");
    assert_eq!((sb.x, sb.y, sb.z), (1.0, 64.0, 2.0));
    assert_eq!((sb.yaw, sb.pitch), (45.0, 10.0));
    assert_eq!(sb.teleport_id, SETBACK_TELEPORT_ID_BASE);

    // Confirming the setback teleport ID is absorbed (returns true).
    assert!(ac.on_teleport_confirm(Some(sb.teleport_id), t));
    // Duplicate or backend teleport ID is NOT absorbed (returns false).
    assert!(!ac.on_teleport_confirm(Some(sb.teleport_id), t));
    assert!(!ac.on_teleport_confirm(Some(1), t));
}

#[test]
fn highjump_takeoff_and_height_detection() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();
    let mut t = after_join(base);

    // 1. Impossible jump takeoff (dy = 0.85 > 0.65) flags highjump + setback.
    let mut ac = AntiCheatState::new(base);
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    t += Duration::from_millis(50);
    let v = ac
        .check_move(
            &cfg,
            pos_move(0.0, 64.85, 0.0, false),
            &MoveEnv::unknown(),
            t,
        )
        .expect("dy=0.85 takeoff should flag highjump");
    assert_eq!(v.check, "highjump");
    assert_eq!(v.vl, 3);
    assert!(v.setback.is_some());

    // 2. Jump Boost II takeoff (dy = 0.62) passes cleanly.
    let mut ac_jb = AntiCheatState::new(base);
    let mut tj = after_join(base);
    assert!(
        ac_jb
            .check_move(
                &cfg,
                pos_move(0.0, 64.0, 0.0, true),
                &MoveEnv::unknown(),
                tj
            )
            .is_none()
    );
    tj += Duration::from_millis(50);
    assert!(
        ac_jb
            .check_move(
                &cfg,
                pos_move(0.0, 64.62, 0.0, false),
                &MoveEnv::unknown(),
                tj
            )
            .is_none()
    );

    // 3. Mid-air height > 2.65 above launch_y flags highjump (isolate from fly/spider).
    let mut hj_cfg = cfg.clone();
    hj_cfg.fly = false;
    hj_cfg.spider = false;
    let mut ac_h = AntiCheatState::new(base);
    let mut th = after_join(base);
    assert!(
        ac_h.check_move(
            &hj_cfg,
            pos_move(0.0, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            th
        )
        .is_none()
    );
    let mut y = 64.0;
    let mut flagged = false;
    for _ in 0..8 {
        th += Duration::from_millis(50);
        y += 0.40;
        if let Some(v) = ac_h.check_move(
            &hj_cfg,
            pos_move(0.0, y, 0.0, false),
            &MoveEnv::unknown(),
            th,
        ) {
            assert_eq!(v.check, "highjump");
            assert!(v.setback.is_some());
            flagged = true;
            break;
        }
    }
    assert!(flagged, "exceeding 2.65 blocks height should flag highjump");
}

#[test]
fn step_detection_and_vanilla_step_allowed() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();
    let mut t = after_join(base);
    let mut ac = AntiCheatState::new(base);

    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    // Vanilla 0.5-block slab step passes.
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(&cfg, pos_move(0.2, 64.5, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    // Vanilla 0.6-block max step passes.
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(&cfg, pos_move(0.4, 65.1, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    // 0.75-block instant ground step flags "step" (+2 VL + setback).
    t += Duration::from_millis(50);
    let v = ac
        .check_move(
            &cfg,
            pos_move(0.6, 65.85, 0.0, true),
            &MoveEnv::unknown(),
            t,
        )
        .expect("dy=0.75 ground step should flag step");
    assert_eq!(v.check, "step");
    assert_eq!(v.vl, 2);
    assert!(v.setback.is_some());
}

#[test]
fn spider_wall_climb_detected_and_vanilla_ladder_allowed() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();

    // 1. Vanilla ladder climb (dy = 0.1176) never flags spider.
    let mut ac_ladder = AntiCheatState::new(base);
    let mut tl = after_join(base);
    let mut yl = 64.0;
    assert!(
        ac_ladder
            .check_move(&cfg, pos_move(0.0, yl, 0.0, true), &MoveEnv::unknown(), tl)
            .is_none()
    );
    // Disable fly here only to confirm spider itself never flags on 0.1176 ladder climb.
    let mut ladder_cfg = cfg.clone();
    ladder_cfg.fly = false;
    for _ in 0..20 {
        tl += Duration::from_millis(50);
        yl += 0.1176;
        assert!(
            ac_ladder
                .check_move(
                    &ladder_cfg,
                    pos_move(0.0, yl, 0.0, false),
                    &MoveEnv::unknown(),
                    tl
                )
                .is_none()
        );
    }

    // 2. Spider wall climb (dy = 0.20, horiz = 0.0) flags spider on tick 6 with setback.
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);
    let mut y = 64.0;
    assert!(
        ac.check_move(&cfg, pos_move(0.0, y, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    let mut flagged = false;
    for _ in 0..8 {
        t += Duration::from_millis(50);
        y += 0.20;
        if let Some(v) = ac.check_move(&cfg, pos_move(0.0, y, 0.0, false), &MoveEnv::unknown(), t) {
            assert_eq!(v.check, "spider");
            assert_eq!(v.vl, 2);
            assert!(v.setback.is_some());
            flagged = true;
            break;
        }
    }
    assert!(
        flagged,
        "sustained 0.20 b/tick wall climb should flag spider"
    );
}

#[test]
fn reach_detection_creative_exempt_and_lag_compensation() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();
    let t = after_join(base);
    let mut ac = AntiCheatState::new(base);

    // Player at (0, 64, 0) facing +Z (yaw = 0, pitch = 0).
    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: Some((0.0, 0.0)),
                on_ground: true,
            },
            &MoveEnv::unknown(),
            t,
        )
        .is_none()
    );

    // Unknown entity skips cleanly.
    assert!(ac.check_attack(&cfg, 999, 0, t).is_none());

    // Spawn player entity 10 (type 128 on 1.21.1) at (0, 64, 3.0) -> valid hit.
    ac.on_entity_spawn(10, 128, 0.0, 64.0, 3.0, p::V1_21, t);
    assert!(ac.check_attack(&cfg, 10, 0, t).is_none());

    // Spawn player entity 11 at (0, 64, 5.5) -> eye-to-AABB dist = 5.1 > 3.5 -> flags reach.
    ac.on_entity_spawn(11, 128, 0.0, 64.0, 5.5, p::V1_21, t);
    let v = ac
        .check_attack(&cfg, 11, 0, t)
        .expect("5.1b attack should flag reach");
    assert_eq!(v.check, "reach");
    assert_eq!(v.vl, 3);
    assert!(v.setback.is_none());

    // Creative mode (gamemode = 1) is exempt from reach.
    ac.on_gamemode(1, t);
    assert!(ac.check_attack(&cfg, 11, 0, t).is_none());
    ac.on_gamemode(0, t);

    // Ping-windowed lag compensation: entity 12 starts at z=3.0 (in range), then moves away to z=5.5
    // 100ms later. Attacking 200ms after spawn with 150ms ping (window 300ms) sees z=3.0 -> valid hit!
    let t_lag = t + Duration::from_millis(200);
    ac.on_entity_spawn(12, 128, 0.0, 64.0, 3.0, p::V1_21, t_lag);
    ac.on_entity_rel_move(12, 0.0, 0.0, 1.5, t_lag + Duration::from_millis(50));
    ac.on_entity_rel_move(12, 0.0, 0.0, 1.0, t_lag + Duration::from_millis(100));
    assert!(
        ac.check_attack(&cfg, 12, 150, t_lag + Duration::from_millis(200))
            .is_none(),
        "lag-compensated entity still has an in-range position within ping+150ms window"
    );
    // Once more than ping+150ms has passed since moving out of range -> flags reach.
    let v = ac
        .check_attack(&cfg, 12, 150, t_lag + Duration::from_millis(450))
        .expect("once all in-range positions age out of the ping window, reach should flag");
    assert_eq!(v.check, "reach");
}

#[test]
fn killaura_multi_aura_and_back_attack() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();
    let t = after_join(base);

    // 1. Multi-aura: attacking 3 distinct entities within 100ms twice within 5s flags killaura (+4 VL).
    let mut ac = AntiCheatState::new(base);
    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: Some((0.0, 0.0)),
                on_ground: true,
            },
            &MoveEnv::unknown(),
            t,
        )
        .is_none()
    );
    ac.on_entity_spawn(1, 128, 0.0, 64.0, 2.0, p::V1_21, t);
    ac.on_entity_spawn(2, 128, 0.1, 64.0, 2.2, p::V1_21, t);
    ac.on_entity_spawn(3, 128, -0.1, 64.0, 2.1, p::V1_21, t);

    // First 3-target burst is buffered.
    assert!(ac.check_attack(&cfg, 1, 0, t).is_none());
    assert!(
        ac.check_attack(&cfg, 2, 0, t + Duration::from_millis(20))
            .is_none()
    );
    assert!(
        ac.check_attack(&cfg, 3, 0, t + Duration::from_millis(40))
            .is_none(),
        "first multi-aura burst should be buffered"
    );
    // Second 3-target burst within 5s flags killaura.
    let t2 = t + Duration::from_secs(1);
    assert!(ac.check_attack(&cfg, 1, 0, t2).is_none());
    assert!(
        ac.check_attack(&cfg, 2, 0, t2 + Duration::from_millis(20))
            .is_none()
    );
    let v = ac
        .check_attack(&cfg, 3, 0, t2 + Duration::from_millis(40))
        .expect("2nd 3-target burst within 5s should flag killaura");
    assert_eq!(v.check, "killaura");
    assert_eq!(v.vl, 4);
    assert!(v.setback.is_none());

    // 2. Back-attack aura: player facing +Z attacks entity at z = -2.5 (behind player).
    let mut ac2 = AntiCheatState::new(base);
    assert!(
        ac2.check_move(
            &cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: Some((0.0, 0.0)),
                on_ground: true,
            },
            &MoveEnv::unknown(),
            t,
        )
        .is_none()
    );
    ac2.on_entity_spawn(20, 128, 0.0, 64.0, -2.5, p::V1_21, t);
    let v = ac2
        .check_attack(&cfg, 20, 0, t)
        .expect("attacking entity behind back should flag killaura");
    assert_eq!(v.check, "killaura");
    assert_eq!(v.vl, 3);
    assert!(v.detail.contains("back-attack"));
}

#[test]
fn hitboxes_ray_miss_vs_valid_aim() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();
    let t = after_join(base);
    let mut ac = AntiCheatState::new(base);

    // Player at (0, 64, 0) facing +Z (yaw = 0, pitch = 0).
    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: Some((0.0, 0.0)),
                on_ground: true,
            },
            &MoveEnv::unknown(),
            t,
        )
        .is_none()
    );
    // Entity off to the side at (2.0, 64.0, 2.0): in front (dot > 0), within reach (~2.2b),
    // but the +Z look ray misses its expanded AABB [1.25..2.75].
    ac.on_entity_spawn(30, 128, 2.0, 64.0, 2.0, p::V1_21, t);
    let v = ac
        .check_attack(&cfg, 30, 0, t)
        .expect("ray missing expanded hitbox should flag hitboxes");
    assert_eq!(v.check, "hitboxes");
    assert_eq!(v.vl, 3);
    assert!(v.setback.is_none());

    // Turn toward (2.0, 64.0, 2.0) (yaw = -45 deg faces +X/+Z) -> valid hit!
    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: None,
                rot: Some((-45.0, 0.0)),
                on_ground: true,
            },
            &MoveEnv::unknown(),
            t + Duration::from_millis(50),
        )
        .is_none()
    );
    assert!(
        ac.check_attack(&cfg, 30, 0, t + Duration::from_millis(50))
            .is_none(),
        "aiming directly at target should pass hitboxes"
    );
}

#[test]
fn entity_packet_parsers_roundtrip() {
    // spawn_entity
    let mut w = Writer::new();
    w.varint(77)
        .bytes(&[0u8; 16])
        .varint(128)
        .bytes(&1.5f64.to_be_bytes())
        .bytes(&64.0f64.to_be_bytes())
        .bytes(&(-3.25f64).to_be_bytes());
    assert_eq!(
        parse_cb_spawn_entity(&w.0),
        Some((77, 128, 1.5, 64.0, -3.25))
    );

    // rel_entity_move
    let mut w = Writer::new();
    w.varint(77)
        .bytes(&2048i16.to_be_bytes())
        .bytes(&0i16.to_be_bytes())
        .bytes(&(-4096i16).to_be_bytes())
        .bool(true);
    assert_eq!(parse_cb_entity_rel_move(&w.0), Some((77, 0.5, 0.0, -1.0)));

    // entity_teleport (< 1.21.2)
    let mut w = Writer::new();
    w.varint(77)
        .bytes(&10.0f64.to_be_bytes())
        .bytes(&70.0f64.to_be_bytes())
        .bytes(&20.0f64.to_be_bytes())
        .bytes(&[0, 0, 1]);
    let (eid, sp) = parse_cb_entity_teleport(&w.0, p::V1_21).unwrap();
    assert_eq!(eid, 77);
    assert_eq!((sp.x, sp.y, sp.z), (10.0, 70.0, 20.0));
    assert!(!sp.rel_x && !sp.rel_y && !sp.rel_z);

    // entity_teleport (>= 1.21.2 with rel_x)
    let mut w = Writer::new();
    w.varint(77)
        .bytes(&2.0f64.to_be_bytes())
        .bytes(&70.0f64.to_be_bytes())
        .bytes(&20.0f64.to_be_bytes())
        .bytes(&0.0f64.to_be_bytes())
        .bytes(&0.0f64.to_be_bytes())
        .bytes(&0.0f64.to_be_bytes())
        .bytes(&0.0f32.to_be_bytes())
        .bytes(&0.0f32.to_be_bytes())
        .bytes(&0x01u32.to_be_bytes())
        .bool(true);
    let (eid, sp) = parse_cb_entity_teleport(&w.0, p::V1_21_2).unwrap();
    assert_eq!(eid, 77);
    assert!(sp.rel_x && !sp.rel_y && !sp.rel_z);

    // entity_position_sync
    let mut w = Writer::new();
    w.varint(77)
        .bytes(&5.0f64.to_be_bytes())
        .bytes(&65.0f64.to_be_bytes())
        .bytes(&6.0f64.to_be_bytes());
    assert_eq!(
        parse_cb_entity_position_sync(&w.0),
        Some((77, 5.0, 65.0, 6.0))
    );

    // remove_entities
    let mut w = Writer::new();
    w.varint(2).varint(77).varint(78);
    assert_eq!(parse_cb_remove_entities(&w.0), Some(vec![77, 78]));

    // interact attack (pre-26.1) vs interact right-click
    let mut w = Writer::new();
    w.varint(77).varint(1).bool(false);
    assert_eq!(parse_sb_interact_attack(&w.0, p::V1_21), Some(77));
    assert_eq!(parse_sb_interact_attack(&w.0, p::V26_1), None);

    let mut w = Writer::new();
    w.varint(77).varint(0).varint(0).bool(false);
    assert_eq!(parse_sb_interact_attack(&w.0, p::V1_21), None);

    // 26.1+ attack
    let mut w = Writer::new();
    w.varint(77);
    assert_eq!(parse_sb_attack(&w.0), Some(77));

    // 26.3 respawn gamemode (VarInt)
    let mut w = Writer::new();
    w.varint(0)
        .string("minecraft:overworld")
        .bytes(&0i64.to_be_bytes())
        .varint(1);
    assert_eq!(parse_cb_respawn_gamemode(&w.0, p::V26_3), Some(1));
}

#[test]
fn speed_potion_effect_scales_limits_expires_and_reports_level() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();

    // 1. Without Speed II, 1.20 b/tick single-tick & 0.75 b/tick sustained flag speed.
    let mut ac_no_eff = AntiCheatState::new(base);
    let mut t = after_join(base);
    assert!(
        ac_no_eff
            .check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    t += Duration::from_millis(50);
    let v = ac_no_eff
        .check_move(
            &cfg,
            pos_move(1.20, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            t,
        )
        .expect("1.20 b/tick without Speed II should flag");
    assert_eq!(v.check, "speed");
    assert!(!v.detail.contains("speed_lvl="));

    // 2. With Speed II (amplifier = 1, 1.4x), 1.20 single-tick, 0.75 sustained, and 0.45 air-drag pass.
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);
    ac.on_entity_effect(effect_id::SPEED, 1, 40, t); // 2 seconds
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(
            &cfg,
            pos_move(1.20, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            t
        )
        .is_none(),
        "1.20 b/tick should pass with Speed II"
    );
    let mut x = 1.20;
    for _ in 0..10 {
        t += Duration::from_millis(50);
        x += 0.75;
        assert!(
            ac.check_move(&cfg, pos_move(x, 64.0, 0.0, true), &MoveEnv::unknown(), t)
                .is_none(),
            "0.75 b/tick sustained should pass with Speed II"
        );
    }

    // Air-drag with Speed II: 0.45 b/tick is below 0.36 * 1.4 = 0.504 -> passes.
    let mut y = 64.0;
    let mut dy = 0.42;
    for _ in 0..6 {
        t += Duration::from_millis(50);
        x += 0.45;
        y += dy;
        dy = (dy - 0.08) * 0.98;
        assert!(
            ac.check_move(&cfg, pos_move(x, y, 0.0, false), &MoveEnv::unknown(), t)
                .is_none(),
            "0.45 b/tick air strafe should pass with Speed II"
        );
    }

    // 3. Exceeding Speed II limit (1.50 > 0.95*1.4=1.33) flags speed and reports speed_lvl=2.
    t += Duration::from_millis(50);
    let v = ac
        .check_move(
            &cfg,
            pos_move(x + 1.50, y, 0.0, true),
            &MoveEnv::unknown(),
            t,
        )
        .expect("1.50 b/tick should still flag even with Speed II");
    assert_eq!(v.check, "speed");
    assert!(
        v.detail.contains("speed_lvl=2"),
        "expected speed_lvl=2 in detail, got: {}",
        v.detail
    );

    // 4. After effect expires (> 2s), 1.20 b/tick flags again.
    let mut ac_exp = AntiCheatState::new(base);
    let mut te = after_join(base);
    ac_exp.on_entity_effect(effect_id::SPEED, 1, 20, te); // 1 second
    assert!(
        ac_exp
            .check_move(
                &cfg,
                pos_move(0.0, 64.0, 0.0, true),
                &MoveEnv::unknown(),
                te
            )
            .is_none()
    );
    te += Duration::from_millis(1200);
    let v = ac_exp
        .check_move(
            &cfg,
            pos_move(1.20, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            te,
        )
        .expect("expired Speed II should flag 1.20 b/tick");
    assert_eq!(v.check, "speed");
}

#[test]
fn jump_boost_effect_scales_highjump_and_reports_level() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();

    // Jump Boost III (amplifier = 2): takeoff dy = 0.72, parabola reaches ~3.29 blocks.
    let mut ac_with = AntiCheatState::new(base);
    let mut t = after_join(base);
    ac_with.on_entity_effect(effect_id::JUMP_BOOST, 2, -1, t);
    let mut y = 64.0;
    assert!(
        ac_with
            .check_move(&cfg, pos_move(0.0, y, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    let mut dy = 0.72;
    for tick in 0..10 {
        t += Duration::from_millis(50);
        y += dy;
        let res = ac_with.check_move(&cfg, pos_move(0.0, y, 0.0, false), &MoveEnv::unknown(), t);
        assert!(
            res.is_none(),
            "Jump Boost III tick {tick} (dy={dy:.4}, y={y:.4}) should pass: {res:?}"
        );
        dy = (dy - 0.08) * 0.98;
    }

    // Same takeoff (dy = 0.72) WITHOUT Jump Boost III flags highjump.
    let mut ac_without = AntiCheatState::new(base);
    let mut t2 = after_join(base);
    assert!(
        ac_without
            .check_move(
                &cfg,
                pos_move(0.0, 64.0, 0.0, true),
                &MoveEnv::unknown(),
                t2
            )
            .is_none()
    );
    t2 += Duration::from_millis(50);
    let v = ac_without
        .check_move(
            &cfg,
            pos_move(0.0, 64.72, 0.0, false),
            &MoveEnv::unknown(),
            t2,
        )
        .expect("dy=0.72 without Jump Boost III should flag highjump");
    assert_eq!(v.check, "highjump");

    // Exceeding Jump Boost III limit (dy = 0.95) flags highjump and reports jump_lvl=3.
    let mut ac_over = AntiCheatState::new(base);
    let mut t3 = after_join(base);
    ac_over.on_entity_effect(effect_id::JUMP_BOOST, 2, -1, t3);
    assert!(
        ac_over
            .check_move(
                &cfg,
                pos_move(0.0, 64.0, 0.0, true),
                &MoveEnv::unknown(),
                t3
            )
            .is_none()
    );
    t3 += Duration::from_millis(50);
    let v = ac_over
        .check_move(
            &cfg,
            pos_move(0.0, 64.95, 0.0, false),
            &MoveEnv::unknown(),
            t3,
        )
        .expect("dy=0.95 should flag even with Jump Boost III");
    assert_eq!(v.check, "highjump");
    assert!(v.detail.contains("jump_lvl=3"), "got {}", v.detail);
}

#[test]
fn levitation_and_slow_falling_exempt_with_post_removal_grace() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();

    // 1. Levitation exempts straight-up rising (dy = 0.20) while active and for 1s after removal.
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);
    ac.on_entity_effect(effect_id::LEVITATION, 3, -1, t);
    let mut y = 64.0;
    assert!(
        ac.check_move(&cfg, pos_move(0.0, y, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    for _ in 0..15 {
        t += Duration::from_millis(50);
        y += 0.20;
        assert!(
            ac.check_move(&cfg, pos_move(0.0, y, 0.0, false), &MoveEnv::unknown(), t)
                .is_none()
        );
    }
    // Remove levitation: +1s post-removal grace protects for 500ms.
    ac.on_remove_entity_effect(effect_id::LEVITATION, t);
    for _ in 0..10 {
        t += Duration::from_millis(50);
        y += 0.20;
        assert!(
            ac.check_move(&cfg, pos_move(0.0, y, 0.0, false), &MoveEnv::unknown(), t)
                .is_none()
        );
    }
    // After > 1s post-removal, continuing to float/climb flags.
    t += Duration::from_millis(700);
    let mut flagged = false;
    for _ in 0..10 {
        t += Duration::from_millis(50);
        y += 0.20;
        if let Some(v) = ac.check_move(&cfg, pos_move(0.0, y, 0.0, false), &MoveEnv::unknown(), t) {
            assert!(matches!(v.check, "fly" | "spider" | "highjump"));
            flagged = true;
            break;
        }
    }
    assert!(flagged, "rising after levitation grace expires must flag");

    // 2. Slow falling exempts fly + nofall while active; same movement without it flags.
    let mut ac_sf = AntiCheatState::new(base);
    let mut ts = after_join(base);
    ac_sf.on_entity_effect(effect_id::SLOW_FALLING, 0, -1, ts);
    assert!(
        ac_sf
            .check_move(
                &cfg,
                pos_move(0.0, 80.0, 0.0, true),
                &MoveEnv::unknown(),
                ts
            )
            .is_none()
    );
    ts += Duration::from_millis(50);
    assert!(
        ac_sf
            .check_move(
                &cfg,
                pos_move(0.0, 79.0, 0.0, true),
                &MoveEnv::unknown(),
                ts
            )
            .is_none()
    );

    let mut ac_plain = AntiCheatState::new(base);
    let mut tp = after_join(base);
    assert!(
        ac_plain
            .check_move(
                &cfg,
                pos_move(0.0, 80.0, 0.0, true),
                &MoveEnv::unknown(),
                tp
            )
            .is_none()
    );
    tp += Duration::from_millis(50);
    assert_eq!(
        ac_plain
            .check_move(
                &cfg,
                pos_move(0.0, 79.0, 0.0, true),
                &MoveEnv::unknown(),
                tp
            )
            .expect("without slow_falling should flag nofall")
            .check,
        "nofall"
    );
}

#[test]
fn dolphins_grace_relaxes_speed() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();

    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);
    ac.on_entity_effect(effect_id::DOLPHINS_GRACE, 0, -1, t);
    let mut x = 0.0;
    assert!(
        ac.check_move(&cfg, pos_move(x, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    for _ in 0..10 {
        t += Duration::from_millis(50);
        x += 1.05;
        assert!(
            ac.check_move(&cfg, pos_move(x, 64.0, 0.0, false), &MoveEnv::unknown(), t)
                .is_none(),
            "Dolphin's Grace should allow 1.05 b/tick"
        );
    }

    // Same movement without Dolphin's Grace flags speed immediately.
    let mut ac_no = AntiCheatState::new(base);
    let mut t2 = after_join(base);
    assert!(
        ac_no
            .check_move(
                &cfg,
                pos_move(0.0, 64.0, 0.0, true),
                &MoveEnv::unknown(),
                t2
            )
            .is_none()
    );
    t2 += Duration::from_millis(50);
    assert_eq!(
        ac_no
            .check_move(
                &cfg,
                pos_move(1.05, 64.0, 0.0, false),
                &MoveEnv::unknown(),
                t2
            )
            .expect("1.05 b/tick without Dolphin's Grace should flag speed")
            .check,
        "speed"
    );
}

#[test]
fn attributes_scale_speed_jump_gravity_and_step() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();

    // 1. MovementSpeed = 0.2 (2x base): 1.50 passes, 2.10 flags with attr_speed.
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);
    ac.on_update_attributes(&[(AttributeKind::MovementSpeed, 0.2)]);
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(
            &cfg,
            pos_move(1.50, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            t
        )
        .is_none()
    );
    t += Duration::from_millis(50);
    let v = ac
        .check_move(
            &cfg,
            pos_move(3.60, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            t,
        )
        .expect("2.10 b/tick exceeds 2x speed");
    assert_eq!(v.check, "speed");
    assert!(v.detail.contains("attr_speed=0.200"), "got {}", v.detail);

    // 2. JumpStrength = 0.8: dy = 0.80 takeoff passes; without it flags highjump.
    let mut ac_j = AntiCheatState::new(base);
    let mut tj = after_join(base);
    ac_j.on_update_attributes(&[(AttributeKind::JumpStrength, 0.8)]);
    assert!(
        ac_j.check_move(
            &cfg,
            pos_move(0.0, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            tj
        )
        .is_none()
    );
    tj += Duration::from_millis(50);
    assert!(
        ac_j.check_move(
            &cfg,
            pos_move(0.0, 64.80, 0.0, false),
            &MoveEnv::unknown(),
            tj
        )
        .is_none()
    );

    // 3. Gravity = 0.03: low-gravity jump passes; without it flags fly.
    let mut ac_g = AntiCheatState::new(base);
    let mut tg = after_join(base);
    ac_g.on_update_attributes(&[(AttributeKind::Gravity, 0.03)]);
    let mut y = 64.0;
    assert!(
        ac_g.check_move(&cfg, pos_move(0.0, y, 0.0, true), &MoveEnv::unknown(), tg)
            .is_none()
    );
    let mut dy = 0.42;
    for tick in 0..14 {
        tg += Duration::from_millis(50);
        y += dy;
        let res = ac_g.check_move(&cfg, pos_move(0.0, y, 0.0, false), &MoveEnv::unknown(), tg);
        assert!(res.is_none(), "low-gravity tick {tick} failed: {res:?}");
        dy = (dy - 0.03) * 0.98;
    }

    let mut ac_ng = AntiCheatState::new(base);
    let mut tng = after_join(base);
    let mut y2 = 64.0;
    assert!(
        ac_ng
            .check_move(&cfg, pos_move(0.0, y2, 0.0, true), &MoveEnv::unknown(), tng)
            .is_none()
    );
    let mut dy2 = 0.42;
    let mut flagged = false;
    for _ in 0..14 {
        tng += Duration::from_millis(50);
        y2 += dy2;
        if let Some(v) = ac_ng.check_move(
            &cfg,
            pos_move(0.0, y2, 0.0, false),
            &MoveEnv::unknown(),
            tng,
        ) {
            assert!(matches!(v.check, "fly" | "highjump" | "spider"));
            flagged = true;
            break;
        }
        dy2 = (dy2 - 0.03) * 0.98;
    }
    assert!(
        flagged,
        "low-gravity curve without gravity attribute should flag"
    );

    // 4. StepHeight = 1.2: dy = 1.1 ground step passes both step & fly; without it flags step.
    let mut ac_s = AntiCheatState::new(base);
    let mut ts = after_join(base);
    ac_s.on_update_attributes(&[(AttributeKind::StepHeight, 1.2)]);
    assert!(
        ac_s.check_move(
            &cfg,
            pos_move(0.0, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            ts
        )
        .is_none()
    );
    ts += Duration::from_millis(50);
    assert!(
        ac_s.check_move(
            &cfg,
            pos_move(0.2, 65.1, 0.0, true),
            &MoveEnv::unknown(),
            ts
        )
        .is_none()
    );

    let mut ac_ns = AntiCheatState::new(base);
    let mut tns = after_join(base);
    assert!(
        ac_ns
            .check_move(
                &cfg,
                pos_move(0.0, 64.0, 0.0, true),
                &MoveEnv::unknown(),
                tns
            )
            .is_none()
    );
    tns += Duration::from_millis(50);
    assert_eq!(
        ac_ns
            .check_move(
                &cfg,
                pos_move(0.2, 65.1, 0.0, true),
                &MoveEnv::unknown(),
                tns
            )
            .expect("1.1 step without StepHeight attr should flag step")
            .check,
        "step"
    );
}

#[test]
fn elytra_riptide_and_swimming_metadata_exemptions() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();

    // 1. Elytra (shared_flags 0x80): high-speed firework glide passes while active + 2s after.
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);
    ac.on_entity_metadata(
        EntityMetadataFlags {
            entity_id: 1,
            shared_flags: Some(0x80),
            living_flags: None,
        },
        t,
    );
    let mut x = 0.0;
    let mut y = 100.0;
    assert!(
        ac.check_move(&cfg, pos_move(x, y, 0.0, false), &MoveEnv::unknown(), t)
            .is_none()
    );
    for _ in 0..15 {
        t += Duration::from_millis(50);
        x += 1.6;
        y += 0.3;
        assert!(
            ac.check_move(&cfg, pos_move(x, y, 0.0, false), &MoveEnv::unknown(), t)
                .is_none()
        );
    }
    // Stop gliding -> 2s grace protects for 1.5s, then cheating flags after > 2s.
    ac.on_entity_metadata(
        EntityMetadataFlags {
            entity_id: 1,
            shared_flags: Some(0x00),
            living_flags: None,
        },
        t,
    );
    t += Duration::from_millis(1000);
    x += 1.5;
    assert!(
        ac.check_move(&cfg, pos_move(x, y, 0.0, false), &MoveEnv::unknown(), t)
            .is_none()
    );
    t += Duration::from_millis(1500);
    let v = ac
        .check_move(
            &cfg,
            pos_move(x + 1.5, y, 0.0, false),
            &MoveEnv::unknown(),
            t,
        )
        .expect("speed after elytra 2s grace expires must flag");
    assert_eq!(v.check, "speed");

    // 2. Riptide (living_flags 0x04): 2.2 b/tick 3D launch passes for 2s; flags without.
    let mut ac_r = AntiCheatState::new(base);
    let mut tr = after_join(base);
    ac_r.on_entity_metadata(
        EntityMetadataFlags {
            entity_id: 1,
            shared_flags: None,
            living_flags: Some(0x04),
        },
        tr,
    );
    assert!(
        ac_r.check_move(
            &cfg,
            pos_move(0.0, 64.0, 0.0, false),
            &MoveEnv::unknown(),
            tr
        )
        .is_none()
    );
    tr += Duration::from_millis(50);
    assert!(
        ac_r.check_move(
            &cfg,
            pos_move(2.2, 65.5, 0.0, false),
            &MoveEnv::unknown(),
            tr
        )
        .is_none()
    );

    let mut ac_nr = AntiCheatState::new(base);
    let mut tnr = after_join(base);
    assert!(
        ac_nr
            .check_move(
                &cfg,
                pos_move(0.0, 64.0, 0.0, false),
                &MoveEnv::unknown(),
                tnr
            )
            .is_none()
    );
    tnr += Duration::from_millis(50);
    assert!(
        ac_nr
            .check_move(
                &cfg,
                pos_move(2.2, 65.5, 0.0, false),
                &MoveEnv::unknown(),
                tnr
            )
            .is_some()
    );

    // 3. Swimming (shared_flags 0x10): airborne hover/swim passes; flags when swimming clears.
    let mut ac_sw = AntiCheatState::new(base);
    let mut tsw = after_join(base);
    ac_sw.on_entity_metadata(
        EntityMetadataFlags {
            entity_id: 1,
            shared_flags: Some(0x10),
            living_flags: None,
        },
        tsw,
    );
    let mut sx = 0.0;
    assert!(
        ac_sw
            .check_move(
                &cfg,
                pos_move(sx, 60.0, 0.0, false),
                &MoveEnv::unknown(),
                tsw
            )
            .is_none()
    );
    for _ in 0..12 {
        tsw += Duration::from_millis(50);
        sx += 0.35;
        assert!(
            ac_sw
                .check_move(
                    &cfg,
                    pos_move(sx, 60.0, 0.0, false),
                    &MoveEnv::unknown(),
                    tsw
                )
                .is_none()
        );
    }
    ac_sw.on_entity_metadata(
        EntityMetadataFlags {
            entity_id: 1,
            shared_flags: Some(0x00),
            living_flags: None,
        },
        tsw,
    );
    let mut flagged = false;
    for _ in 0..15 {
        tsw += Duration::from_millis(50);
        sx += 0.35;
        if let Some(v) = ac_sw.check_move(
            &cfg,
            pos_move(sx, 60.0, 0.0, false),
            &MoveEnv::unknown(),
            tsw,
        ) {
            assert_eq!(v.check, "fly");
            flagged = true;
            break;
        }
    }
    assert!(flagged, "hovering after leaving swimming should flag fly");
}

#[test]
fn vehicle_passenger_skips_checks_and_dismount_grants_grace() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    ac.on_login(42, 0, base);
    let mut t = after_join(base);

    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );

    // Mount vehicle 100.
    ac.on_set_passengers(100, &[42], t);
    t += Duration::from_millis(50);
    // Extreme move while riding is skipped.
    assert!(
        ac.check_move(
            &cfg,
            pos_move(20.0, 64.0, 0.0, false),
            &MoveEnv::unknown(),
            t
        )
        .is_none()
    );

    // Dismount -> TELEPORT_GRACE protects post-dismount adjustment.
    t += Duration::from_millis(50);
    ac.on_set_passengers(100, &[], t);
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(
            &cfg,
            pos_move(22.0, 64.5, 0.0, false),
            &MoveEnv::unknown(),
            t
        )
        .is_none()
    );
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(
            &cfg,
            pos_move(25.0, 64.5, 0.0, false),
            &MoveEnv::unknown(),
            t
        )
        .is_none()
    );

    // After TELEPORT_GRACE (> 2s) expires, speed cheat flags normally.
    t += Duration::from_secs(3);
    assert!(
        ac.check_move(
            &cfg,
            pos_move(25.0, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            t
        )
        .is_none()
    );
    t += Duration::from_millis(50);
    assert_eq!(
        ac.check_move(
            &cfg,
            pos_move(27.0, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            t
        )
        .expect("speed after dismount grace should flag")
        .check,
        "speed"
    );

    // Vehicle destruction also triggers dismount grace.
    ac.on_set_passengers(200, &[42], t);
    ac.on_vehicle_entities_removed(&[200], t);
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(
            &cfg,
            pos_move(30.0, 65.0, 0.0, false),
            &MoveEnv::unknown(),
            t
        )
        .is_none()
    );
}

#[test]
fn explosion_knockback_grants_grace_and_zero_explosion_does_not() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();

    // Non-zero explosion knockback (e.g. wind charge / TNT) grants grace.
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    ac.on_explosion(Some((1.5, 0.9, 0.0)), t);
    t += Duration::from_millis(50);
    assert!(
        ac.check_move(
            &cfg,
            pos_move(1.8, 65.2, 0.0, false),
            &MoveEnv::unknown(),
            t
        )
        .is_none()
    );

    // Explosion with None knockback does NOT grant grace -> flags speed.
    let mut ac2 = AntiCheatState::new(base);
    let mut t2 = after_join(base);
    assert!(
        ac2.check_move(
            &cfg,
            pos_move(0.0, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            t2
        )
        .is_none()
    );
    ac2.on_explosion(None, t2);
    t2 += Duration::from_millis(50);
    assert_eq!(
        ac2.check_move(
            &cfg,
            pos_move(1.8, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            t2
        )
        .expect("explosion without player knockback must not grant grace")
        .check,
        "speed"
    );
}

#[test]
fn velocity_check_flags_after_three_misses_and_passes_legit_kb() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();

    // 1. Legit player takes knockback (rises >= 50% of vy within 3 packets) -> never flags.
    let mut ac_legit = AntiCheatState::new(base);
    let mut t = after_join(base);
    assert!(
        ac_legit
            .check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    for _ in 0..5 {
        ac_legit.on_velocity_vec(0.2, 0.4, 0.0, t);
        t += Duration::from_millis(50);
        // 1 packet of latency before reacting
        assert!(
            ac_legit
                .check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
                .is_none()
        );
        t += Duration::from_millis(50);
        // Rises 0.35 (>= 0.20 = 50% of 0.40) -> accepted!
        assert!(
            ac_legit
                .check_move(
                    &cfg,
                    pos_move(0.5, 64.35, 0.0, false),
                    &MoveEnv::unknown(),
                    t
                )
                .is_none()
        );
        t += Duration::from_millis(50);
        assert!(
            ac_legit
                .check_move(&cfg, pos_move(0.5, 64.0, 0.0, true), &MoveEnv::unknown(), t)
                .is_none()
        );
        t += Duration::from_secs(3);
    }

    // 2. Anti-KB cheater ignores 3 vertical knockbacks within 60s -> flags "velocity" on 3rd.
    let mut ac_cheat = AntiCheatState::new(base);
    let mut tc = after_join(base);
    assert!(
        ac_cheat
            .check_move(
                &cfg,
                pos_move(0.0, 64.0, 0.0, true),
                &MoveEnv::unknown(),
                tc
            )
            .is_none()
    );
    let mut flagged = None;
    for hit in 0..3 {
        ac_cheat.on_velocity_vec(0.0, 0.4, 0.0, tc);
        for _ in 0..3 {
            tc += Duration::from_millis(50);
            if let Some(v) = ac_cheat.check_move(
                &cfg,
                pos_move(0.0, 64.0, 0.0, true),
                &MoveEnv::unknown(),
                tc,
            ) {
                flagged = Some((hit, v));
            }
        }
        tc += Duration::from_secs(5);
    }
    let (hit_idx, v) = flagged.expect("3 ignored knockbacks within 60s should flag velocity");
    assert_eq!(hit_idx, 2, "must require 3 separate misses before flagging");
    assert_eq!(v.check, "velocity");
    assert_eq!(v.vl, 2);

    // 3. Misses spread > 60s apart do not accumulate to 3.
    let mut ac_sparse = AntiCheatState::new(base);
    let mut ts = after_join(base);
    assert!(
        ac_sparse
            .check_move(
                &cfg,
                pos_move(0.0, 64.0, 0.0, true),
                &MoveEnv::unknown(),
                ts
            )
            .is_none()
    );
    for _ in 0..4 {
        ac_sparse.on_velocity_vec(0.0, 0.4, 0.0, ts);
        for _ in 0..3 {
            ts += Duration::from_millis(50);
            assert!(
                ac_sparse
                    .check_move(
                        &cfg,
                        pos_move(0.0, 64.0, 0.0, true),
                        &MoveEnv::unknown(),
                        ts
                    )
                    .is_none()
            );
        }
        ts += Duration::from_secs(65);
    }
}

#[test]
fn bypass_fixes_teleport_confirm_spam_and_unconfirmed_expiry() {
    let mut cfg = enabled_cfg();
    cfg.action = "kick".into();
    cfg.vl_kick = 1; // verify first unknown confirm does NOT kick even with vl_kick = 1!
    let base = Instant::now();

    // 7a. Forged teleport-confirm does not grant grace and flags bad_packets (VL 1, no kick on first).
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    match ac.on_teleport_confirm_checked(&cfg, Some(999), t) {
        TeleportConfirmResult::Unknown(Some(v)) => {
            assert_eq!(v.check, "bad_packets");
            assert_eq!(v.vl, 1);
            assert!(
                !v.should_kick,
                "first unknown teleport_confirm must not kick"
            );
        }
        other => panic!("expected Unknown(Some(v)), got {other:?}"),
    }
    // Grace was NOT granted: speed move immediately flags!
    t += Duration::from_millis(50);
    assert_eq!(
        ac.check_move(&cfg, pos_move(2.5, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .expect("forged teleport_confirm must not grant grace")
            .check,
        "speed"
    );

    // Real backend teleport ID is accepted and grants grace.
    let mut ac2 = AntiCheatState::new(base);
    let mut t2 = after_join(base);
    ac2.on_server_position_with_id(
        ServerPosition {
            x: 10.0,
            y: 64.0,
            z: 10.0,
            rel_x: false,
            rel_y: false,
            rel_z: false,
        },
        Some(77),
        t2,
    );
    assert_eq!(
        ac2.on_teleport_confirm_checked(&cfg, Some(77), t2),
        TeleportConfirmResult::AcceptBackend
    );
    t2 += Duration::from_millis(50);
    assert!(
        ac2.check_move(
            &cfg,
            pos_move(14.0, 64.0, 10.0, false),
            &MoveEnv::unknown(),
            t2
        )
        .is_none()
    );

    // 7b. Unconfirmed pending teleport expires after 3s, flags bad_packets once, and ends grace.
    let mut ac3 = AntiCheatState::new(base);
    let mut t3 = after_join(base);
    ac3.on_server_position_with_id(
        ServerPosition {
            x: 50.0,
            y: 64.0,
            z: 50.0,
            rel_x: false,
            rel_y: false,
            rel_z: false,
        },
        Some(88),
        t3,
    );
    // At +2.5s still pending (< 3s): grace still active.
    t3 += Duration::from_millis(2500);
    assert!(
        ac3.check_move(
            &cfg,
            pos_move(53.0, 64.0, 50.0, true),
            &MoveEnv::unknown(),
            t3
        )
        .is_none()
    );
    // At +3.1s total (> 3s): pending teleport expired -> flags bad_packets once on movement.
    t3 += Duration::from_millis(700);
    let v = ac3
        .check_move(
            &cfg,
            pos_move(53.2, 64.0, 50.0, true),
            &MoveEnv::unknown(),
            t3,
        )
        .expect("moving after unconfirmed teleport expires should flag bad_packets once");
    assert_eq!(v.check, "bad_packets");
    assert_eq!(v.vl, 1);
    // Grace is now over: next speed hack flags speed (not bad_packets again).
    t3 += Duration::from_millis(50);
    assert_eq!(
        ac3.check_move(
            &cfg,
            pos_move(56.0, 64.0, 50.0, true),
            &MoveEnv::unknown(),
            t3
        )
        .expect("cheating after expired pending teleport must flag")
        .check,
        "speed"
    );
    // Late confirm for expired id 88 is forwarded (AcceptBackend) without granting grace.
    assert_eq!(
        ac3.on_teleport_confirm_checked(&cfg, Some(88), t3),
        TeleportConfirmResult::AcceptBackend
    );
    t3 += Duration::from_millis(50);
    // Still checked (no grace). After the setback above this is caught as speed or clicktp.
    let check = ac3
        .check_move(
            &cfg,
            pos_move(59.0, 64.0, 50.0, true),
            &MoveEnv::unknown(),
            t3,
        )
        .expect("late confirm of expired teleport must not grant grace")
        .check;
    assert!(matches!(check, "speed" | "clicktp"), "{check}");
}

#[test]
fn bypass_fixes_rot_preserves_prev_dy_respawn_resets_fly_and_air_ground_spoof() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();

    // 7c. Interleaving MoveRot(false) does NOT reset prev_dy or air_speed_violations.
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);
    assert!(
        ac.check_move(
            &cfg,
            pos_move(0.0, 100.0, 0.0, false),
            &MoveEnv::unknown(),
            t
        )
        .is_none()
    );
    let mut y = 100.0;
    let mut flagged = false;
    for i in 0..12 {
        t += Duration::from_millis(50);
        if i % 2 == 1 {
            // Interleave look packet!
            assert!(
                ac.check_move(
                    &cfg,
                    MovePacket {
                        pos: None,
                        rot: Some((i as f32 * 5.0, 0.0)),
                        on_ground: false,
                    },
                    &MoveEnv::unknown(),
                    t,
                )
                .is_none()
            );
        } else {
            y += if i == 0 { -0.5 } else { 0.30 };
            if let Some(v) =
                ac.check_move(&cfg, pos_move(0.0, y, 0.0, false), &MoveEnv::unknown(), t)
            {
                assert_eq!(v.check, "fly");
                flagged = true;
                break;
            }
        }
    }
    assert!(
        flagged,
        "interleaving rot packets must not bypass gravity prediction"
    );

    // 7d. on_respawn with survival gamemode resets flying_allowed from prior creative/abilities.
    let mut ac_r = AntiCheatState::new(base);
    ac_r.on_login(1, 1, base); // creative
    ac_r.on_abilities(true);
    let mut tr = base + Duration::from_secs(1);
    ac_r.on_respawn(Some(0), tr); // respawn in survival!
    tr += JOIN_GRACE + Duration::from_secs(1);
    assert!(
        ac_r.check_move(
            &cfg,
            pos_move(0.0, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            tr
        )
        .is_none()
    );
    let mut respawn_flagged = false;
    for i in 1..=15 {
        tr += Duration::from_millis(50);
        if let Some(v) = ac_r.check_move(
            &cfg,
            pos_move(i as f64 * 0.2, 64.42, 0.0, false),
            &MoveEnv::unknown(),
            tr,
        ) {
            assert_eq!(v.check, "fly");
            respawn_flagged = true;
            break;
        }
    }
    assert!(
        respawn_flagged,
        "respawn into survival must reset flying_allowed"
    );

    // 7e-1. on_gamemode(0) also resets flying_allowed from creative.
    let mut ac_g = AntiCheatState::new(base);
    ac_g.on_gamemode(1, base);
    ac_g.on_gamemode(0, base);
    let mut tg = after_join(base);
    assert!(
        ac_g.check_move(
            &cfg,
            pos_move(0.0, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            tg
        )
        .is_none()
    );
    let mut gm_flagged = false;
    for i in 1..=15 {
        tg += Duration::from_millis(50);
        if let Some(v) = ac_g.check_move(
            &cfg,
            pos_move(i as f64 * 0.2, 64.42, 0.0, false),
            &MoveEnv::unknown(),
            tg,
        ) {
            assert_eq!(v.check, "fly");
            gm_flagged = true;
            break;
        }
    }
    assert!(
        gm_flagged,
        "switching creative -> survival must reset flying_allowed"
    );

    // 7e-2. Spoofed airborne MoveGround(on_ground=true) while rising cannot reset air_ticks.
    let mut ac_ag = AntiCheatState::new(base);
    let mut tag = after_join(base);
    let mut yag = 64.0;
    assert!(
        ac_ag
            .check_move(
                &cfg,
                pos_move(0.0, yag, 0.0, true),
                &MoveEnv::unknown(),
                tag
            )
            .is_none()
    );
    let mut ag_flagged = false;
    for step in 0..9 {
        tag += Duration::from_millis(50);
        if step % 3 == 2 {
            // Try to spoof MoveGround(true) mid-climb to reset air_ticks!
            let _ = ac_ag.check_move(
                &cfg,
                MovePacket {
                    pos: None,
                    rot: None,
                    on_ground: true,
                },
                &MoveEnv::unknown(),
                tag,
            );
        } else {
            yag += 0.42;
            if let Some(v) = ac_ag.check_move(
                &cfg,
                pos_move(0.0, yag, 0.0, false),
                &MoveEnv::unknown(),
                tag,
            ) {
                assert!(matches!(v.check, "fly" | "highjump"));
                ag_flagged = true;
                break;
            }
        }
    }
    assert!(
        ag_flagged,
        "spoofing MoveGround(true) while rising must not bypass fly/highjump"
    );
}

#[test]
fn ladder_and_water_patterns_do_not_false_flag_fly_or_spider() {
    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();

    // 1. Standing still on a ladder for 30 ticks (pos=None, on_ground=false) passes.
    let mut ac_still = AntiCheatState::new(base);
    let mut t = after_join(base);
    for _ in 0..30 {
        t += Duration::from_millis(50);
        assert!(
            ac_still
                .check_move(
                    &cfg,
                    MovePacket {
                        pos: None,
                        rot: None,
                        on_ground: false,
                    },
                    &MoveEnv::unknown(),
                    t,
                )
                .is_none()
        );
    }

    // 2. Tall ladder climb (+0.1176 b/tick for 30 ticks = 3.5 blocks) passes with fly+spider+highjump ALL enabled.
    let mut ac_lad = AntiCheatState::new(base);
    let mut tl = after_join(base);
    let mut yl = 64.0;
    assert!(
        ac_lad
            .check_move(&cfg, pos_move(0.0, yl, 0.0, true), &MoveEnv::unknown(), tl)
            .is_none()
    );
    for _ in 0..30 {
        tl += Duration::from_millis(50);
        yl += 0.1176;
        assert!(
            ac_lad
                .check_move(&cfg, pos_move(0.0, yl, 0.0, false), &MoveEnv::unknown(), tl)
                .is_none()
        );
    }
    // Climbing down ladder (-0.15 b/tick for 20 ticks) also passes.
    for _ in 0..20 {
        tl += Duration::from_millis(50);
        yl -= 0.15;
        assert!(
            ac_lad
                .check_move(&cfg, pos_move(0.0, yl, 0.0, false), &MoveEnv::unknown(), tl)
                .is_none()
        );
    }

    // 3. Water rise (+0.04) and water sink (-0.08) pass with fly+spider+highjump ALL enabled.
    let mut ac_w = AntiCheatState::new(base);
    let mut tw = after_join(base);
    let mut xw = 0.0;
    let mut yw = 60.0;
    assert!(
        ac_w.check_move(&cfg, pos_move(xw, yw, 0.0, false), &MoveEnv::unknown(), tw)
            .is_none()
    );
    for _ in 0..25 {
        tw += Duration::from_millis(50);
        xw += 0.08;
        yw += 0.04;
        assert!(
            ac_w.check_move(&cfg, pos_move(xw, yw, 0.0, false), &MoveEnv::unknown(), tw)
                .is_none()
        );
    }
    for _ in 0..25 {
        tw += Duration::from_millis(50);
        xw += 0.05;
        yw -= 0.08;
        assert!(
            ac_w.check_move(&cfg, pos_move(xw, yw, 0.0, false), &MoveEnv::unknown(), tw)
                .is_none()
        );
    }
}

fn write_lp_vec3(w: &mut Writer, x: f64, y: f64, z: f64) {
    let max_abs = x.abs().max(y.abs()).max(z.abs());
    if max_abs < 1e-6 {
        w.0.push(0x00);
        return;
    }
    let scale = max_abs.ceil().max(1.0) as u64;
    let pack =
        |v: f64| -> u64 { ((v / scale as f64 + 1.0) * 0.5 * 32766.0).round() as u64 & 0x7FFF };
    let low = (scale & 0x03) | if scale > 3 { 0x04 } else { 0 };
    let packed: u64 = low | (pack(x) << 3) | (pack(y) << 18) | (pack(z) << 33);
    w.0.push((packed & 0xFF) as u8);
    w.0.push(((packed >> 8) & 0xFF) as u8);
    let hi = ((packed >> 16) & 0xFFFF_FFFF) as u32;
    w.bytes(&hi.to_be_bytes());
    if scale > 3 {
        w.varint((scale >> 2) as i32);
    }
}

#[test]
fn parsers_per_protocol_layout_764_766_768_773_775() {
    // 1. entity_effect: 764 (u8 amp) vs 766/768/773/775 (VarInt amp)
    let mut w764 = Writer::new();
    w764.varint(42)
        .varint(effect_id::SPEED + 1) // 1-based before 1.20.5
        .bytes(&[2u8])
        .varint(200)
        .bytes(&[0u8])
        .bool(false);
    assert_eq!(
        parse_cb_entity_effect(&w764.0, p::V1_20_2),
        Some(EntityEffectPacket {
            entity_id: 42,
            effect_id: effect_id::SPEED,
            amplifier: 2,
            duration_ticks: 200,
        })
    );
    for proto in [p::V1_20_5, p::V1_21_2, p::V1_21_9, p::V26_1] {
        let mut w = Writer::new();
        w.varint(42)
            .varint(effect_id::JUMP_BOOST)
            .varint(3)
            .varint(-1)
            .bytes(&[0x07u8]);
        assert_eq!(
            parse_cb_entity_effect(&w.0, proto),
            Some(EntityEffectPacket {
                entity_id: 42,
                effect_id: effect_id::JUMP_BOOST,
                amplifier: 3,
                duration_ticks: -1,
            })
        );
    }

    // 2. remove_entity_effect
    let mut w = Writer::new();
    w.varint(42).varint(effect_id::LEVITATION);
    assert_eq!(
        parse_cb_remove_entity_effect(&w.0, p::V1_20_5),
        Some((42, effect_id::LEVITATION))
    );
    let mut w = Writer::new();
    w.varint(42).varint(effect_id::LEVITATION + 1);
    assert_eq!(
        parse_cb_remove_entity_effect(&w.0, p::V1_20_3),
        Some((42, effect_id::LEVITATION))
    );

    // 3. update_attributes: 764 (string+UUID), 766 (VarInt+UUID), 768 (VarInt+string), 773 & 775 (shifted VarInt+string)
    // Test modifier math: base=0.1, +0.05 (op 0) -> 0.15, +20% base (op 1) -> 0.18, *1.5 total (op 2) -> 0.27
    let mut wa764 = Writer::new();
    wa764
        .varint(42)
        .varint(1)
        .string("minecraft:generic.movement_speed")
        .bytes(&0.1_f64.to_be_bytes())
        .varint(3)
        .bytes(&[1u8; 16])
        .bytes(&0.05_f64.to_be_bytes())
        .bytes(&[0u8])
        .bytes(&[2u8; 16])
        .bytes(&0.2_f64.to_be_bytes())
        .bytes(&[1u8])
        .bytes(&[3u8; 16])
        .bytes(&0.5_f64.to_be_bytes())
        .bytes(&[2u8]);
    let (eid, attrs) = parse_cb_update_attributes(&wa764.0, p::V1_20_2).unwrap();
    assert_eq!(eid, 42);
    assert_eq!(attrs.len(), 1);
    assert_eq!(attrs[0].0, AttributeKind::MovementSpeed);
    assert!((attrs[0].1 - 0.27).abs() < 1e-9);

    // 766: VarInt key 17 = movement_speed, 11 = gravity, 21 = step_height; UUID modifiers
    let mut wa766 = Writer::new();
    wa766
        .varint(42)
        .varint(2)
        .varint(17)
        .bytes(&0.15_f64.to_be_bytes())
        .varint(1)
        .bytes(&[0u8; 16])
        .bytes(&0.2_f64.to_be_bytes())
        .bytes(&[2u8])
        .varint(21)
        .bytes(&1.0_f64.to_be_bytes())
        .varint(0);
    let (_, attrs766) = parse_cb_update_attributes(&wa766.0, p::V1_20_5).unwrap();
    assert_eq!(attrs766.len(), 2);
    assert_eq!(attrs766[0].0, AttributeKind::MovementSpeed);
    assert!((attrs766[0].1 - 0.18).abs() < 1e-9);
    assert_eq!(attrs766[1], (AttributeKind::StepHeight, 1.0));

    // 768: VarInt key 21 = movement_speed, 14 = jump_strength; string modifier id
    let mut wa768 = Writer::new();
    wa768
        .varint(42)
        .varint(2)
        .varint(21)
        .bytes(&0.1_f64.to_be_bytes())
        .varint(1)
        .string("minecraft:effect.speed")
        .bytes(&0.4_f64.to_be_bytes())
        .bytes(&[2u8])
        .varint(14)
        .bytes(&0.6_f64.to_be_bytes())
        .varint(0);
    let (_, attrs768) = parse_cb_update_attributes(&wa768.0, p::V1_21_2).unwrap();
    assert_eq!(attrs768.len(), 2);
    assert_eq!(attrs768[0].0, AttributeKind::MovementSpeed);
    assert!((attrs768[0].1 - 0.14).abs() < 1e-9);
    assert_eq!(attrs768[1], (AttributeKind::JumpStrength, 0.6));

    // 773 & 775: VarInt key 22 = movement_speed, 14 = gravity, 28 = step_height
    for proto in [p::V1_21_9, p::V26_1] {
        let mut wa = Writer::new();
        wa.varint(42)
            .varint(3)
            .varint(22)
            .bytes(&0.2_f64.to_be_bytes())
            .varint(0)
            .varint(14)
            .bytes(&0.04_f64.to_be_bytes())
            .varint(0)
            .varint(28)
            .bytes(&1.25_f64.to_be_bytes())
            .varint(0);
        let (_, attrs) = parse_cb_update_attributes(&wa.0, proto).unwrap();
        assert_eq!(
            attrs,
            vec![
                (AttributeKind::MovementSpeed, 0.2),
                (AttributeKind::Gravity, 0.04),
                (AttributeKind::StepHeight, 1.25),
            ]
        );
    }

    // 4. entity_metadata: index 0 + intermediate fields (custom_name, pose) + index 8 across layouts
    for proto in [p::V1_20_2, p::V1_20_5, p::V1_21_2, p::V1_21_9, p::V26_1] {
        let mut wm = Writer::new();
        wm.varint(42);
        // index 0: byte (type 0) -> elytra (0x80) | swimming (0x10)
        wm.bytes(&[0u8]).varint(0).bytes(&[0x90u8]);
        // index 1: air_supply varint (type 1)
        wm.bytes(&[1u8]).varint(1).varint(300);
        // index 2: optional_component (type 6) present
        wm.bytes(&[2u8]).varint(6).bool(true);
        if proto < p::V1_20_3 {
            wm.string(r#"{"text":"Steve"}"#);
        } else {
            // Anonymous NBT TAG_String (type 8, len 5, "Steve")
            wm.bytes(&[8u8]).u16(5).bytes(b"Steve");
        }
        // index 6: pose (type 20 on 764 & 773+, type 21 on 766..=772)
        let pose_type = if (p::V1_20_5..p::V1_21_9).contains(&proto) {
            21
        } else {
            20
        };
        wm.bytes(&[6u8]).varint(pose_type).varint(1);
        // index 8: living_entity_flags (type 0) -> riptide (0x04)
        wm.bytes(&[8u8]).varint(0).bytes(&[0x04u8]);
        wm.bytes(&[0xFFu8]);
        assert_eq!(
            parse_cb_entity_metadata_flags(&wm.0, proto),
            Some(EntityMetadataFlags {
                entity_id: 42,
                shared_flags: Some(0x90),
                living_flags: Some(0x04),
            }),
            "metadata parse failed for proto {proto}"
        );
    }

    // 5. set_passengers
    let mut wp = Writer::new();
    wp.varint(100).varint(2).varint(42).varint(43);
    assert_eq!(parse_cb_set_passengers(&wp.0), Some((100, vec![42, 43])));

    // 6. explosion: 764/766 (records + 3*f32), 768 (optional 3*f64), 773/775 (radius+block_count+optional 3*f64)
    for proto in [p::V1_20_2, p::V1_20_5] {
        let mut we = Writer::new();
        we.bytes(&0.0_f64.to_be_bytes())
            .bytes(&64.0_f64.to_be_bytes())
            .bytes(&0.0_f64.to_be_bytes())
            .bytes(&4.0_f32.to_be_bytes())
            .varint(2)
            .bytes(&[1, 0, 0, 0, 1, 0])
            .bytes(&0.5_f32.to_be_bytes())
            .bytes(&1.25_f32.to_be_bytes())
            .bytes(&(-0.5_f32).to_be_bytes());
        assert_eq!(
            parse_cb_explosion(&we.0, proto),
            Some(Some((0.5, 1.25, -0.5)))
        );
    }
    let mut we768 = Writer::new();
    we768
        .bytes(&0.0_f64.to_be_bytes())
        .bytes(&64.0_f64.to_be_bytes())
        .bytes(&0.0_f64.to_be_bytes())
        .bool(true)
        .bytes(&0.25_f64.to_be_bytes())
        .bytes(&0.9_f64.to_be_bytes())
        .bytes(&(-0.25_f64).to_be_bytes());
    assert_eq!(
        parse_cb_explosion(&we768.0, p::V1_21_2),
        Some(Some((0.25, 0.9, -0.25)))
    );
    let mut we768_none = Writer::new();
    we768_none
        .bytes(&0.0_f64.to_be_bytes())
        .bytes(&64.0_f64.to_be_bytes())
        .bytes(&0.0_f64.to_be_bytes())
        .bool(false);
    assert_eq!(parse_cb_explosion(&we768_none.0, p::V1_21_2), Some(None));

    for proto in [p::V1_21_9, p::V26_1] {
        let mut we = Writer::new();
        we.bytes(&0.0_f64.to_be_bytes())
            .bytes(&64.0_f64.to_be_bytes())
            .bytes(&0.0_f64.to_be_bytes())
            .bytes(&3.0_f32.to_be_bytes())
            .bytes(&12_i32.to_be_bytes())
            .bool(true)
            .bytes(&0.0_f64.to_be_bytes())
            .bytes(&1.1_f64.to_be_bytes())
            .bytes(&0.3_f64.to_be_bytes());
        assert_eq!(
            parse_cb_explosion(&we.0, proto),
            Some(Some((0.0, 1.1, 0.3)))
        );
    }

    // 7. entity_velocity: 764/766/768 (3*i16 / 8000) vs 773/775 (LpVec3)
    for proto in [p::V1_20_2, p::V1_20_5, p::V1_21_2] {
        let mut wv = Writer::new();
        wv.varint(42)
            .bytes(&1600_i16.to_be_bytes())
            .bytes(&3200_i16.to_be_bytes())
            .bytes(&(-800_i16).to_be_bytes());
        assert_eq!(
            parse_cb_entity_velocity(&wv.0, proto),
            Some((42, 0.2, 0.4, -0.1))
        );
    }
    for proto in [p::V1_21_9, p::V26_1] {
        // Zero LpVec3
        let mut w0 = Writer::new();
        w0.varint(42);
        write_lp_vec3(&mut w0, 0.0, 0.0, 0.0);
        assert_eq!(
            parse_cb_entity_velocity(&w0.0, proto),
            Some((42, 0.0, 0.0, 0.0))
        );

        // Small LpVec3 (scale = 1)
        let mut w1 = Writer::new();
        w1.varint(42);
        write_lp_vec3(&mut w1, 0.2, 0.4, -0.1);
        let (eid, vx, vy, vz) = parse_cb_entity_velocity(&w1.0, proto).unwrap();
        assert_eq!(eid, 42);
        assert!((vx - 0.2).abs() < 1e-3 && (vy - 0.4).abs() < 1e-3 && (vz + 0.1).abs() < 1e-3);

        // Large LpVec3 with continuation VarInt (scale = 10)
        let mut w2 = Writer::new();
        w2.varint(42);
        write_lp_vec3(&mut w2, -5.0, 9.25, 2.5);
        let (eid, vx, vy, vz) = parse_cb_entity_velocity(&w2.0, proto).unwrap();
        assert_eq!(eid, 42);
        assert!((vx + 5.0).abs() < 1e-2 && (vy - 9.25).abs() < 1e-2 && (vz - 2.5).abs() < 1e-2);
    }

    // 8. Malformed / over-cap payloads return None without panicking.
    assert_eq!(parse_cb_entity_effect(&[], p::V1_21_2), None);
    assert_eq!(parse_cb_remove_entity_effect(&[42], p::V1_21_2), None);
    let mut bad_attr = Writer::new();
    bad_attr.varint(42).varint(9999);
    assert_eq!(parse_cb_update_attributes(&bad_attr.0, p::V1_21_2), None);
    let mut bad_pass = Writer::new();
    bad_pass.varint(100).varint(500);
    assert_eq!(parse_cb_set_passengers(&bad_pass.0), None);
    assert_eq!(parse_cb_explosion(&[0u8; 10], p::V1_21_9), None);
    assert_eq!(
        parse_cb_entity_velocity(&[42, 0x05, 0x00], p::V1_21_9),
        None
    );
}

#[test]
fn aim_is_alert_only_unless_punish_vl_is_set() {
    let mut cfg = AntiCheatConfig::default();
    assert_eq!(cfg.check_punish_vl("aim"), u32::MAX);
    assert_eq!(cfg.check_punish_vl("speed"), cfg.vl_kick);
    cfg.checks.insert(
        "aim".into(),
        CheckOverride {
            punish_vl: Some(40),
            ..Default::default()
        },
    );
    assert_eq!(cfg.check_punish_vl("aim"), 40);
}

fn known_env(
    old: world::EnvFlags,
    new: world::EnvFlags,
    below: world::EnvFlags,
    solid_below: Option<bool>,
) -> MoveEnv {
    MoveEnv {
        old,
        new,
        below,
        solid_below,
        old_in_solid: false,
        new_in_solid: false,
        known: true,
    }
}

#[test]
fn world_env_water_bubble_mediums_and_leave_grace() {
    let cfg = enabled_cfg();
    let base = Instant::now();

    // 1. Swimming upward in water (dy = +0.26/tick) passes with known water env,
    //    and the exact same motion flags fly when env is unknown.
    let water = world::EnvFlags {
        water: true,
        ..Default::default()
    };
    let water_env = known_env(water, water, water, Some(false));
    let mut ac_known = AntiCheatState::new(base);
    let mut ac_unk = AntiCheatState::new(base);
    let mut t = after_join(base);
    assert!(
        ac_known
            .check_move(&cfg, pos_move(2.5, 64.0, 3.5, false), &water_env, t)
            .is_none()
    );
    assert!(
        ac_unk
            .check_move(
                &cfg,
                pos_move(2.5, 64.0, 3.5, false),
                &MoveEnv::unknown(),
                t
            )
            .is_none()
    );
    let mut unk_flagged = false;
    for i in 1..=15 {
        t += Duration::from_millis(50);
        let y = 64.0 + i as f64 * 0.26;
        assert!(
            ac_known
                .check_move(&cfg, pos_move(2.5, y, 3.5, false), &water_env, t)
                .is_none(),
            "swimming up in known water must pass on tick {i}"
        );
        if !unk_flagged
            && let Some(v) =
                ac_unk.check_move(&cfg, pos_move(2.5, y, 3.5, false), &MoveEnv::unknown(), t)
        {
            assert!(
                matches!(v.check, "fly" | "spider"),
                "expected fly/spider without env, got {}",
                v.check
            );
            unk_flagged = true;
        }
    }
    assert!(unk_flagged, "same upward motion must flag without env");

    // 2. Leave grace (~0.5s): brief mid-air movement right after exiting water passes,
    //    then after >500ms hovering/climbing in open air flags fly.
    let air = world::EnvFlags::default();
    let air_env = known_env(air, air, air, Some(false));
    let mut y = 64.0 + 15.0 * 0.26;
    for _ in 0..6 {
        // 300ms (< 500ms leave grace)
        t += Duration::from_millis(50);
        y += 0.25;
        assert!(
            ac_known
                .check_move(&cfg, pos_move(2.5, y, 3.5, false), &air_env, t)
                .is_none(),
            "within 500ms water leave grace must pass"
        );
    }
    // Advance past the 500ms grace and continue climbing in open air -> must flag fly.
    t += Duration::from_millis(400);
    let mut air_flagged = false;
    for _ in 0..12 {
        t += Duration::from_millis(50);
        y += 0.30;
        if let Some(v) = ac_known.check_move(&cfg, pos_move(2.5, y, 3.5, false), &air_env, t) {
            assert_eq!(v.check, "fly");
            air_flagged = true;
            break;
        }
    }
    assert!(
        air_flagged,
        "flying in open air after water leave grace must flag"
    );

    // 3. Bubble column exempts highjump takeoff (>0.65) and tall vertical launch.
    let bubble = world::EnvFlags {
        water: true,
        bubble_column: true,
        ..Default::default()
    };
    let bubble_env = known_env(bubble, bubble, bubble, Some(false));
    let mut ac_bub = AntiCheatState::new(base);
    let mut ac_bub_unk = AntiCheatState::new(base);
    let mut tb = after_join(base);
    assert!(
        ac_bub
            .check_move(&cfg, pos_move(0.5, 64.0, 0.5, true), &bubble_env, tb)
            .is_none()
    );
    assert!(
        ac_bub_unk
            .check_move(
                &cfg,
                pos_move(0.5, 64.0, 0.5, true),
                &MoveEnv::unknown(),
                tb
            )
            .is_none()
    );
    tb += Duration::from_millis(50);
    assert!(
        ac_bub
            .check_move(&cfg, pos_move(0.5, 64.80, 0.5, false), &bubble_env, tb)
            .is_none(),
        "bubble column launch dy=0.80 must pass"
    );
    let v_bub = ac_bub_unk
        .check_move(
            &cfg,
            pos_move(0.5, 64.80, 0.5, false),
            &MoveEnv::unknown(),
            tb,
        )
        .expect("dy=0.80 takeoff without bubble column must flag highjump");
    assert_eq!(v_bub.check, "highjump");

    // 4. Cobweb, powder snow, honey (side), sweet berry, and lava all exempt hover/slow-fall.
    for medium in [
        world::EnvFlags {
            cobweb: true,
            ..Default::default()
        },
        world::EnvFlags {
            powder_snow: true,
            ..Default::default()
        },
        world::EnvFlags {
            honey: true,
            ..Default::default()
        },
        world::EnvFlags {
            sweet_berry: true,
            ..Default::default()
        },
        world::EnvFlags {
            lava: true,
            ..Default::default()
        },
    ] {
        let mut ac_m = AntiCheatState::new(base);
        let mut tm = after_join(base);
        let m_env = known_env(medium, medium, air, Some(false));
        assert!(
            ac_m.check_move(&cfg, pos_move(0.5, 70.0, 0.5, false), &m_env, tm)
                .is_none()
        );
        for i in 1..=20 {
            tm += Duration::from_millis(50);
            let ym = 70.0 - i as f64 * 0.03;
            assert!(
                ac_m.check_move(&cfg, pos_move(0.5, ym, 0.5, false), &m_env, tm)
                    .is_none(),
                "slow descent in {medium:?} must not flag on tick {i}"
            );
        }
    }
}

#[test]
fn world_env_climbable_exempts_spider_and_catches_fake_air_ladder() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let ladder = world::EnvFlags {
        climbable: true,
        ..Default::default()
    };
    let ladder_env = known_env(ladder, ladder, ladder, Some(false));
    let air = world::EnvFlags::default();
    let air_env = known_env(air, air, air, Some(false));

    // 1. Climbing a real ladder at dy = 0.20 (and hovering stationary on it) passes with env known,
    //    while the exact same climb flags spider without env.
    let mut ac_ok = AntiCheatState::new(base);
    let mut ac_unk = AntiCheatState::new(base);
    let mut t = after_join(base);
    assert!(
        ac_ok
            .check_move(&cfg, pos_move(0.5, 64.0, 0.5, true), &ladder_env, t)
            .is_none()
    );
    assert!(
        ac_unk
            .check_move(&cfg, pos_move(0.5, 64.0, 0.5, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    let mut spider_flagged = false;
    for i in 1..=12 {
        t += Duration::from_millis(50);
        let y = 64.0 + i as f64 * 0.20;
        assert!(
            ac_ok
                .check_move(&cfg, pos_move(0.5, y, 0.5, false), &ladder_env, t)
                .is_none(),
            "climbing real ladder must not flag on tick {i}"
        );
        if !spider_flagged
            && let Some(v) =
                ac_unk.check_move(&cfg, pos_move(0.5, y, 0.5, false), &MoveEnv::unknown(), t)
        {
            assert_eq!(v.check, "spider");
            spider_flagged = true;
        }
    }
    assert!(
        spider_flagged,
        "same wall climb without env must flag spider"
    );

    // Standing still on a ladder (50 ground-only packets) must never flag stationary hover.
    for _ in 0..50 {
        t += Duration::from_millis(50);
        assert!(
            ac_ok
                .check_move(
                    &cfg,
                    MovePacket {
                        pos: None,
                        rot: None,
                        on_ground: false,
                    },
                    &ladder_env,
                    t,
                )
                .is_none()
        );
    }

    // 2. Fake ladder climb in open air (dy = 0.1176) is now caught by fly when env is known!
    let mut ac_fake = AntiCheatState::new(base);
    let mut tf = after_join(base);
    assert!(
        ac_fake
            .check_move(&cfg, pos_move(0.5, 64.0, 0.5, true), &air_env, tf)
            .is_none()
    );
    let mut fake_flagged = false;
    for i in 1..=15 {
        tf += Duration::from_millis(50);
        if let Some(v) = ac_fake.check_move(
            &cfg,
            pos_move(0.5, 64.0 + i as f64 * 0.1176, 0.5, false),
            &air_env,
            tf,
        ) {
            assert_eq!(v.check, "fly");
            fake_flagged = true;
            break;
        }
    }
    assert!(
        fake_flagged,
        "fake ladder climb in known open air must flag fly"
    );
}

#[test]
fn world_env_slime_and_bed_bounce() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let air = world::EnvFlags::default();
    let slime_below = world::EnvFlags {
        slime: true,
        ..Default::default()
    };
    let bed_below = world::EnvFlags {
        bed: true,
        short: true,
        ..Default::default()
    };
    let air_env = known_env(air, air, air, Some(false));
    let slime_env = known_env(air, air, slime_below, Some(true));
    let bed_env = known_env(air, air, bed_below, Some(true));

    // 1. Fall 12 blocks onto slime, land, then bounce upward at dy = +1.15 and arc up > 3 blocks.
    let mut ac = AntiCheatState::new(base);
    let mut ac_unk = AntiCheatState::new(base);
    let mut t = after_join(base);
    let fall_ys = [76.0, 74.5, 72.5, 70.0, 67.2, 64.0];
    for (idx, &y) in fall_ys.iter().enumerate() {
        let on_ground = idx == fall_ys.len() - 1;
        let env = if on_ground { &slime_env } else { &air_env };
        assert!(
            ac.check_move(&cfg, pos_move(0.5, y, 0.5, on_ground), env, t)
                .is_none(),
            "fall/landing onto slime must pass at y={y}"
        );
        assert!(
            ac_unk
                .check_move(
                    &cfg,
                    pos_move(0.5, y, 0.5, on_ground),
                    &MoveEnv::unknown(),
                    t
                )
                .is_none()
        );
        t += Duration::from_millis(50);
    }

    // Bounce takeoff dy = +1.15 and full upward bounce arc.
    let mut vy = 1.15;
    let mut y = 64.0;
    let mut unk_flagged = false;
    for tick in 0..16 {
        y += vy;
        vy = (vy - 0.08) * 0.98;
        assert!(
            ac.check_move(&cfg, pos_move(0.5, y, 0.5, false), &air_env, t)
                .is_none(),
            "slime bounce tick {tick} (y={y:.2}) must pass"
        );
        if !unk_flagged
            && let Some(v) =
                ac_unk.check_move(&cfg, pos_move(0.5, y, 0.5, false), &MoveEnv::unknown(), t)
        {
            assert_eq!(v.check, "highjump");
            unk_flagged = true;
        }
        t += Duration::from_millis(50);
    }
    assert!(
        unk_flagged,
        "same bounce takeoff without slime must flag highjump"
    );

    // 2. Bed bounce (fall from 70.0 across multiple ticks onto odd y=63.5625 + bounce up dy=+0.78).
    let mut ac_bed = AntiCheatState::new(base);
    let mut tb = after_join(base);
    for &(y, on_ground) in &[(70.0, false), (68.2, false), (66.0, false), (63.5625, true)] {
        let env = if on_ground { &bed_env } else { &air_env };
        assert!(
            ac_bed
                .check_move(&cfg, pos_move(0.5, y, 0.5, on_ground), env, tb)
                .is_none(),
            "bed fall/landing at y={y} must pass"
        );
        tb += Duration::from_millis(50);
    }
    assert!(
        ac_bed
            .check_move(&cfg, pos_move(0.5, 64.3425, 0.5, false), &air_env, tb)
            .is_none(),
        "bed bounce takeoff dy=0.78 must pass"
    );
}

#[test]
fn world_env_ice_sprint_grace_and_soul_sand_no_exemption() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let air = world::EnvFlags::default();
    let ice_below = world::EnvFlags {
        ice: true,
        ..Default::default()
    };
    let ice_env = known_env(air, air, ice_below, Some(true));
    let stone_env = known_env(
        air,
        air,
        world::EnvFlags {
            solid: true,
            ..Default::default()
        },
        Some(true),
    );

    // 1. Sprint-jumping on blue ice at 1.15 b/tick sustained for 12 ticks passes with ice env,
    //    and flags speed immediately without env.
    let mut ac_ice = AntiCheatState::new(base);
    let mut ac_unk = AntiCheatState::new(base);
    let mut t = after_join(base);
    let mut x = 0.5;
    assert!(
        ac_ice
            .check_move(&cfg, pos_move(x, 64.0, 0.5, true), &ice_env, t)
            .is_none()
    );
    assert!(
        ac_unk
            .check_move(&cfg, pos_move(x, 64.0, 0.5, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    for tick in 1..=12 {
        t += Duration::from_millis(50);
        x += 1.15;
        assert!(
            ac_ice
                .check_move(&cfg, pos_move(x, 64.0, 0.5, tick % 2 == 0), &ice_env, t)
                .is_none(),
            "blue ice sprint-jump at 1.15 b/tick must pass on tick {tick}"
        );
    }
    let v_unk = ac_unk
        .check_move(
            &cfg,
            pos_move(1.65, 64.0, 0.5, true),
            &MoveEnv::unknown(),
            after_join(base) + Duration::from_millis(50),
        )
        .expect("1.15 b/tick without ice must flag speed");
    assert_eq!(v_unk.check, "speed");

    // 2. Within 1s after leaving ice, 1.10 b/tick still passes; after >1s grace, it flags speed.
    t += Duration::from_millis(500);
    x += 1.10;
    assert!(
        ac_ice
            .check_move(&cfg, pos_move(x, 64.0, 0.5, true), &stone_env, t)
            .is_none(),
        "within 1s ice grace 1.10 b/tick must pass"
    );
    t += Duration::from_millis(700); // > 1s since last ice contact
    x += 1.10;
    let v_after = ac_ice
        .check_move(&cfg, pos_move(x, 64.0, 0.5, true), &stone_env, t)
        .expect("1.10 b/tick after ice grace expires must flag speed");
    assert_eq!(v_after.check, "speed");

    // 3. Blatant speed (2.5 b/tick) still flags even on ice.
    let mut ac_fast = AntiCheatState::new(base);
    let tf = after_join(base);
    assert!(
        ac_fast
            .check_move(&cfg, pos_move(0.5, 64.0, 0.5, true), &ice_env, tf)
            .is_none()
    );
    let v_fast = ac_fast
        .check_move(
            &cfg,
            pos_move(3.0, 64.0, 0.5, true),
            &ice_env,
            tf + Duration::from_millis(50),
        )
        .expect("2.5 b/tick even on ice must flag speed");
    assert_eq!(v_fast.check, "speed");

    // 4. Soul sand and honey below do NOT exempt speed.
    for slow_below in [
        world::EnvFlags {
            soul_sand: true,
            ..Default::default()
        },
        world::EnvFlags {
            honey: true,
            ..Default::default()
        },
    ] {
        let mut ac_s = AntiCheatState::new(base);
        let ts = after_join(base);
        let env_s = known_env(air, air, slow_below, Some(true));
        assert!(
            ac_s.check_move(&cfg, pos_move(0.5, 64.0, 0.5, true), &env_s, ts)
                .is_none()
        );
        let v_s = ac_s
            .check_move(
                &cfg,
                pos_move(1.7, 64.0, 0.5, true),
                &env_s,
                ts + Duration::from_millis(50),
            )
            .expect("soul sand / honey below must not exempt speed");
        assert_eq!(v_s.check, "speed");
    }
}

#[test]
fn world_env_short_and_tall_step_rules() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let air = world::EnvFlags::default();
    let short_env = known_env(
        air,
        air,
        world::EnvFlags {
            short: true,
            ..Default::default()
        },
        Some(true),
    );
    let tall_env = known_env(
        air,
        air,
        world::EnvFlags {
            tall: true,
            ..Default::default()
        },
        Some(true),
    );
    let solid_env = known_env(
        air,
        air,
        world::EnvFlags {
            solid: true,
            ..Default::default()
        },
        Some(true),
    );

    // 1. Stepping onto a short block (dy = 0.875, e.g. chest/snow/stairs) passes with env, flags without.
    let mut ac_short = AntiCheatState::new(base);
    let mut ac_short_unk = AntiCheatState::new(base);
    let t = after_join(base);
    assert!(
        ac_short
            .check_move(&cfg, pos_move(0.5, 64.0, 0.5, true), &solid_env, t)
            .is_none()
    );
    assert!(
        ac_short
            .check_move(
                &cfg,
                pos_move(0.8, 64.875, 0.5, true),
                &short_env,
                t + Duration::from_millis(50)
            )
            .is_none(),
        "stepping onto short block must pass"
    );
    assert!(
        ac_short_unk
            .check_move(&cfg, pos_move(0.5, 64.0, 0.5, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    let v_short = ac_short_unk
        .check_move(
            &cfg,
            pos_move(0.8, 64.875, 0.5, true),
            &MoveEnv::unknown(),
            t + Duration::from_millis(50),
        )
        .expect("dy=0.875 step without env must flag step");
    assert_eq!(v_short.check, "step");

    // 2. Stepping/climbing onto a tall block (1.5-tall fence) passes with env, flags without.
    let mut ac_tall = AntiCheatState::new(base);
    let mut ac_tall_unk = AntiCheatState::new(base);
    assert!(
        ac_tall
            .check_move(&cfg, pos_move(0.5, 64.0, 0.5, true), &solid_env, t)
            .is_none()
    );
    assert!(
        ac_tall
            .check_move(
                &cfg,
                pos_move(0.8, 65.5, 0.5, true),
                &tall_env,
                t + Duration::from_millis(50)
            )
            .is_none(),
        "climbing onto 1.5-tall fence must pass"
    );
    assert!(
        ac_tall_unk
            .check_move(&cfg, pos_move(0.5, 64.0, 0.5, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    let v_tall = ac_tall_unk
        .check_move(
            &cfg,
            pos_move(0.8, 65.5, 0.5, true),
            &MoveEnv::unknown(),
            t + Duration::from_millis(50),
        )
        .expect("dy=1.5 step without env must flag step");
    assert_eq!(v_tall.check, "step");

    // 3. Stepping dy = 1.0 onto a plain SOLID full block still flags step when env is known.
    let mut ac_solid = AntiCheatState::new(base);
    assert!(
        ac_solid
            .check_move(&cfg, pos_move(0.5, 64.0, 0.5, true), &solid_env, t)
            .is_none()
    );
    let v_solid = ac_solid
        .check_move(
            &cfg,
            pos_move(0.8, 65.0, 0.5, true),
            &solid_env,
            t + Duration::from_millis(50),
        )
        .expect("dy=1.0 onto full solid block must still flag step");
    assert_eq!(v_solid.check, "step");
}

#[test]
fn world_env_exact_groundspoof_and_odd_y_on_stairs() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let air = world::EnvFlags::default();
    let stairs_env = known_env(
        air,
        air,
        world::EnvFlags {
            short: true,
            ..Default::default()
        },
        Some(true),
    );
    let midair_env = known_env(air, air, air, Some(false));

    // 1. Odd fractional y (64.333, off 1/64 grid) while descending onto confirmed solid support
    //    NEVER flags groundspoof when env is known, while unknown env flags nofall.
    let mut ac_known = AntiCheatState::new(base);
    let mut ac_unk = AntiCheatState::new(base);
    let t = after_join(base);
    assert!(
        ac_known
            .check_move(&cfg, pos_move(0.5, 64.5, 0.5, true), &stairs_env, t)
            .is_none()
    );
    assert!(
        ac_known
            .check_move(
                &cfg,
                pos_move(0.7, 64.333, 0.5, true),
                &stairs_env,
                t + Duration::from_millis(50)
            )
            .is_none(),
        "solid_below=Some(true) must never flag 1/64-grid groundspoof"
    );
    assert!(
        ac_unk
            .check_move(&cfg, pos_move(0.5, 64.5, 0.5, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    let v_unk = ac_unk
        .check_move(
            &cfg,
            pos_move(0.7, 64.333, 0.5, true),
            &MoveEnv::unknown(),
            t + Duration::from_millis(50),
        )
        .expect("off-grid descending on_ground with unknown env should flag nofall");
    assert_eq!(v_unk.check, "nofall");

    // 2. Claiming on_ground=true while solid_below==Some(false) flags groundspoof at buffer 2 (VL 2).
    let mut ac_spoof = AntiCheatState::new(base);
    let mut ts = after_join(base);
    assert!(
        ac_spoof
            .check_move(&cfg, pos_move(0.5, 70.0, 0.5, false), &midair_env, ts)
            .is_none()
    );
    ts += Duration::from_millis(50);
    // Tick 1: buffered (no flag yet).
    assert!(
        ac_spoof
            .check_move(&cfg, pos_move(0.5, 69.5, 0.5, true), &midair_env, ts)
            .is_none(),
        "groundspoof must buffer 1 tick before flagging"
    );
    ts += Duration::from_millis(50);
    // Tick 2: flags nofall with VL 2.
    let v_spoof = ac_spoof
        .check_move(&cfg, pos_move(0.5, 69.0, 0.5, true), &midair_env, ts)
        .expect("2nd tick claiming on_ground over air must flag nofall");
    assert_eq!(v_spoof.check, "nofall");
    assert_eq!(v_spoof.vl, 2);

    // 3. Nearby water/slime/honey/climbable suppresses exact groundspoof.
    let near_water = known_env(
        air,
        air,
        world::EnvFlags {
            water: true,
            ..Default::default()
        },
        Some(false),
    );
    let mut ac_near = AntiCheatState::new(base);
    let mut tn = after_join(base);
    assert!(
        ac_near
            .check_move(&cfg, pos_move(0.5, 70.0, 0.5, false), &near_water, tn)
            .is_none()
    );
    for i in 1..=4 {
        tn += Duration::from_millis(50);
        assert!(
            ac_near
                .check_move(
                    &cfg,
                    pos_move(0.5, 70.0 - i as f64 * 0.1, 0.5, true),
                    &near_water,
                    tn
                )
                .is_none()
        );
    }
}

#[test]
fn world_env_phase_detects_solid_wall_and_skips_partial_blocks() {
    let mut cfg = enabled_cfg();
    cfg.setback = true;
    assert!(is_known_check("phase"));
    assert_eq!(cfg.check_enabled("phase"), Some(true));

    // Build a real 1.21.11 (774) World with chunk (0, 0):
    // stone floor at y <= 63, stone wall at (2, 64..66, 2), oak_stairs (SHORT) at (5, 64, 5),
    // closed fence_gate (TALL) at (7, 64, 7).
    let mut world = world::World::new(774);
    let mut sec = Writer::new();
    for _ in 0..8 {
        sec.bytes(&0i16.to_be_bytes())
            .bytes(&[0u8])
            .varint(1) // stone
            .bytes(&[0u8])
            .varint(0);
    }
    for _ in 8..24 {
        sec.bytes(&0i16.to_be_bytes())
            .bytes(&[0u8])
            .varint(0) // air
            .bytes(&[0u8])
            .varint(0);
    }
    let mut pkt = Writer::new();
    pkt.bytes(&0i32.to_be_bytes())
        .bytes(&0i32.to_be_bytes())
        .varint(0)
        .byte_array(&sec.0)
        .varint(0)
        .varint(0)
        .varint(0)
        .varint(0)
        .varint(0)
        .varint(0)
        .varint(0);
    world.on_chunk_data(&pkt.0);

    let set_blk = |w: &mut world::World, x: i32, y: i32, z: i32, sid: i32| {
        let packed = (((x as i64) & 0x3FF_FFFF) << 38)
            | (((z as i64) & 0x3FF_FFFF) << 12)
            | ((y as i64) & 0xFFF);
        let mut bw = Writer::new();
        bw.bytes(&packed.to_be_bytes()).varint(sid);
        w.on_block_change(&bw.0);
    };
    set_blk(&mut world, 2, 64, 2, 1); // stone (SOLID)
    set_blk(&mut world, 2, 65, 2, 1); // stone (SOLID)
    set_blk(&mut world, 5, 64, 5, 3707); // oak_stairs dry (SHORT)
    set_blk(&mut world, 7, 64, 7, 8452); // oak_fence_gate closed (TALL)

    assert_eq!(world.overlaps_solid_full(1.5, 64.0, 2.5, 1.8), Some(false));
    assert_eq!(world.overlaps_solid_full(2.3, 64.0, 2.5, 1.8), Some(true));
    assert_eq!(world.overlaps_solid_full(5.5, 64.0, 5.5, 1.8), Some(false));
    assert_eq!(world.overlaps_solid_full(7.5, 64.0, 7.5, 1.8), Some(false));

    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);

    // Start in open air at (1.5, 64.0, 2.5).
    let e0 = MoveEnv::sample(&world, None, (1.5, 64.0, 2.5), ac.player_height());
    assert!(e0.known && !e0.new_in_solid);
    assert!(
        ac.check_move(&cfg, pos_move(1.5, 64.0, 2.5, true), &e0, t)
            .is_none()
    );

    // Tick 1: phase horizontally 0.8 blocks into stone wall -> buffered (no flag yet).
    t += Duration::from_millis(50);
    let e1 = MoveEnv::sample(&world, ac.last_pos(), (2.3, 64.0, 2.5), ac.player_height());
    assert!(e1.known && !e1.old_in_solid && e1.new_in_solid);
    assert!(
        ac.check_move(&cfg, pos_move(2.3, 64.0, 2.5, true), &e1, t)
            .is_none(),
        "phase must buffer 1 tick before flagging"
    );

    // Step back to open air at (1.5, 64.0, 2.5) (<= 0.5 step each tick) then phase in again -> flags phase + setback!
    t += Duration::from_millis(50);
    let e_mid = MoveEnv::sample(&world, ac.last_pos(), (1.9, 64.0, 2.5), ac.player_height());
    assert!(
        ac.check_move(&cfg, pos_move(1.9, 64.0, 2.5, true), &e_mid, t)
            .is_none()
    );
    t += Duration::from_millis(50);
    let e_out = MoveEnv::sample(&world, ac.last_pos(), (1.5, 64.0, 2.5), ac.player_height());
    assert!(
        ac.check_move(&cfg, pos_move(1.5, 64.0, 2.5, true), &e_out, t)
            .is_none()
    );
    t += Duration::from_millis(50);
    let e2 = MoveEnv::sample(&world, ac.last_pos(), (2.3, 64.0, 2.5), ac.player_height());
    let v = ac
        .check_move(&cfg, pos_move(2.3, 64.0, 2.5, true), &e2, t)
        .expect("2nd phase entry into solid wall must flag phase");
    assert_eq!(v.check, "phase");
    assert_eq!(v.vl, 2);
    let sb = v.setback.expect("phase must trigger setback");
    assert!((sb.x - 1.5).abs() < 1e-6);

    // Moving > 0.5b (0.58b, below sustained speed limit) into SHORT (stairs) or TALL (fence gate) never triggers phase.
    for (outside_x, inside_x, z) in [(4.92, 5.5, 5.5), (6.92, 7.5, 7.5)] {
        let mut ac_p = AntiCheatState::new(base);
        let mut tp = after_join(base);
        let es0 = MoveEnv::sample(&world, None, (outside_x, 64.0, z), ac_p.player_height());
        assert!(
            ac_p.check_move(&cfg, pos_move(outside_x, 64.0, z, true), &es0, tp)
                .is_none()
        );
        for _ in 0..4 {
            tp += Duration::from_millis(50);
            let es1 = MoveEnv::sample(
                &world,
                ac_p.last_pos(),
                (inside_x, 64.0, z),
                ac_p.player_height(),
            );
            assert!(!es1.new_in_solid);
            assert!(
                ac_p.check_move(&cfg, pos_move(inside_x, 64.0, z, true), &es1, tp)
                    .is_none()
            );
            tp += Duration::from_millis(50);
            let es2 = MoveEnv::sample(
                &world,
                ac_p.last_pos(),
                (outside_x, 64.0, z),
                ac_p.player_height(),
            );
            assert!(
                ac_p.check_move(&cfg, pos_move(outside_x, 64.0, z, true), &es2, tp)
                    .is_none()
            );
        }
    }

    // Moving <= 0.5b horizontally into a solid cell never triggers phase.
    let mut ac_slow = AntiCheatState::new(base);
    let mut ts = after_join(base);
    let ea = MoveEnv::sample(&world, None, (1.6, 64.0, 2.5), ac_slow.player_height());
    assert!(
        ac_slow
            .check_move(&cfg, pos_move(1.6, 64.0, 2.5, true), &ea, ts)
            .is_none()
    );
    for _ in 0..4 {
        ts += Duration::from_millis(50);
        let eb = MoveEnv::sample(
            &world,
            ac_slow.last_pos(),
            (2.05, 64.0, 2.5),
            ac_slow.player_height(),
        );
        assert!(
            ac_slow
                .check_move(&cfg, pos_move(2.05, 64.0, 2.5, true), &eb, ts)
                .is_none()
        );
        ts += Duration::from_millis(50);
        let ec = MoveEnv::sample(
            &world,
            ac_slow.last_pos(),
            (1.6, 64.0, 2.5),
            ac_slow.player_height(),
        );
        assert!(
            ac_slow
                .check_move(&cfg, pos_move(1.6, 64.0, 2.5, true), &ec, ts)
                .is_none()
        );
    }
}

#[test]
fn reach_scales_with_entity_interaction_range_attribute() {
    // 1. Parse entity_interaction_range across all protocol versions.
    // 764: string name
    let mut w764 = Writer::new();
    w764.varint(42)
        .varint(1)
        .string("minecraft:player.entity_interaction_range")
        .bytes(&5.0_f64.to_be_bytes())
        .varint(0);
    assert_eq!(
        parse_cb_update_attributes(&w764.0, p::V1_20_2),
        Some((42, vec![(AttributeKind::EntityInteractionRange, 5.0)]))
    );

    // 766 (1.20.5): id 7; 767 (1.21) & 768 (1.21.2): id 9; 771 (1.21.6), 774 (1.21.11), 775 (26.1): id 10
    for (proto, id) in [
        (p::V1_20_5, 7),
        (p::V1_21, 9),
        (p::V1_21_2, 9),
        (p::V1_21_6, 10),
        (774, 10),
        (p::V26_1, 10),
    ] {
        let mut w = Writer::new();
        w.varint(42)
            .varint(1)
            .varint(id)
            .bytes(&4.5_f64.to_be_bytes())
            .varint(0);
        assert_eq!(
            parse_cb_update_attributes(&w.0, proto),
            Some((42, vec![(AttributeKind::EntityInteractionRange, 4.5)])),
            "proto {proto} id {id} must parse as EntityInteractionRange"
        );
    }

    // 2. Verify reach_limit and check_attack scaling.
    let cfg = AntiCheatConfig {
        enabled: true,
        action: "alert".into(),
        ..Default::default()
    };
    let base = Instant::now();
    let t = after_join(base);
    let mut ac = AntiCheatState::new(base);
    let mv = MovePacket {
        pos: Some((0.0, 64.0, 0.0)),
        rot: Some((0.0, 0.0)),
        on_ground: true,
    };
    ac.on_move_rotation(mv.rot);
    assert!(ac.check_move(&cfg, mv, &MoveEnv::unknown(), t).is_none());

    // Default interaction_range = 3.0 -> reach_limit == cfg.max_reach (3.4).
    assert!((ac.reach_limit(&cfg) - 3.4).abs() < 1e-9);
    // Lower than 3.0 does not shrink below cfg.max_reach.
    ac.on_update_attributes(&[(AttributeKind::EntityInteractionRange, 2.0)]);
    assert!((ac.reach_limit(&cfg) - 3.4).abs() < 1e-9);
    // Reset to 3.0 and spawn a player (1.21 type 128) at z = 4.8 (AABB edge at 4.4 > 3.5 -> flags reach).
    ac.on_update_attributes(&[(AttributeKind::EntityInteractionRange, 3.0)]);
    ac.on_entity_spawn(10, 128, 0.0, 64.0, 4.8, p::V1_21, t);
    let v = ac
        .check_attack(&cfg, 10, 0, t)
        .expect("4.4b hit with default reach 3.0 must flag");
    assert_eq!(v.check, "reach");
    ac.on_swing(&cfg, t);

    // Raise entity_interaction_range to 5.0 -> reach_limit = 3.4 + (5.0 - 3.0) = 5.4 -> 4.4b hit passes!
    ac.on_update_attributes(&[(AttributeKind::EntityInteractionRange, 5.0)]);
    assert!((ac.reach_limit(&cfg) - 5.4).abs() < 1e-9);
    assert!(
        ac.check_attack(&cfg, 10, 0, t + Duration::from_millis(100))
            .is_none(),
        "4.4b hit with entity_interaction_range=5.0 must pass"
    );
    ac.on_swing(&cfg, t + Duration::from_millis(100));

    // Target at z = 6.2 (edge at 5.8 > 5.4 + 0.1) still flags reach!
    ac.on_entity_spawn(11, 128, 0.0, 64.0, 6.2, p::V1_21, t);
    let v_far = ac
        .check_attack(&cfg, 11, 0, t + Duration::from_millis(200))
        .expect("5.8b hit even with interaction_range=5.0 must flag reach");
    assert_eq!(v_far.check, "reach");
}

#[test]
fn all_known_checks_have_enabled_toggle_and_aim_formats_alert_only() {
    let mut cfg = AntiCheatConfig {
        enabled: true,
        ..Default::default()
    };
    for &check in KNOWN_CHECKS {
        assert_eq!(
            cfg.check_enabled(check),
            Some(true),
            "check {check} must report enabled status"
        );
    }
    cfg.velocity = false;
    cfg.aim = false;
    cfg.invalid_interact = false;
    assert_eq!(cfg.check_enabled("velocity"), Some(false));
    assert_eq!(cfg.check_enabled("aim"), Some(false));
    assert_eq!(cfg.check_enabled("invalid_interact"), Some(false));

    let lines = staff::cmd_checks(&cfg, &[]);
    assert!(
        lines.iter().all(|l| !l.contains("[n/a]")),
        "no known check should show [n/a]: {lines:?}"
    );
    let aim_line = lines.iter().find(|l| l.contains("aim")).unwrap();
    assert!(
        aim_line.contains("punish=alert-only") && !aim_line.contains("4294967295"),
        "aim should display alert-only instead of u32::MAX: {aim_line}"
    );
}

#[test]
fn on_reset_clears_packets_and_aim_while_preserving_vls_and_exemptions() {
    let cfg = enabled_cfg();
    let base = Instant::now();
    let mut t = after_join(base);
    let mut ac = AntiCheatState::new(base);
    ac.on_login(42, 0, base);

    // Accumulate VL and set a temporary exemption.
    let v = ac
        .check_move(
            &cfg,
            MovePacket {
                pos: None,
                rot: Some((0.0, 95.0)),
                on_ground: true,
            },
            &MoveEnv::unknown(),
            t,
        )
        .unwrap();
    assert_eq!(v.vl, 5);
    ac.set_exempt(Some("fly"), Some(t + Duration::from_secs(60)));

    // Populate packet and aim transient state.
    ac.on_update_health(0.0);
    ac.on_open_screen(3, 2, p::V1_21_9);
    ac.on_cb_held_item_slot(4);
    assert!(ac.check_aim_rotation(&cfg, 0.0, 0.0, t).is_none());
    t += Duration::from_millis(50);
    assert!(ac.check_aim_rotation(&cfg, 150.0, 0.0, t).is_none());

    // Reset (server switch / config start): per-world packet/aim state resets, VL & exemptions persist.
    t += Duration::from_millis(50);
    ac.on_reset(t);

    assert_eq!(ac.check_vl("bad_packets"), 5);
    assert!(ac.is_exempt("fly", t));

    // Dead state was cleared -> 2 interacts do not flag invalid_interact.
    assert!(ac.check_interact(&cfg, 100, false, t).is_none());
    assert!(ac.check_interact(&cfg, 100, false, t).is_none());

    // Open container was cleared -> attack does not flag multi_interact.
    ac.on_entity_spawn(100, 128, 0.0, 64.0, 2.0, p::V1_21, t);
    assert!(ac.check_attack(&cfg, 100, 0, t).is_none());

    // Aim pending snap was cleared -> immediate attack does not count as snap-attack.
    for _ in 0..3 {
        assert!(ac.on_aim_attack(&cfg, t).is_none());
    }
}

#[test]
fn first_unknown_teleport_confirm_suppresses_punishment_action_and_crossing() {
    let mut cfg = enabled_cfg();
    cfg.vl_kick = 1;
    cfg.punish_commands = vec!["kick <player> <check>".into()];
    let base = Instant::now();
    let t = after_join(base);
    let mut ac = AntiCheatState::new(base);

    // 1st unknown teleport confirm flags VL=1, but must NOT trigger ViolationAction::Commands
    // and must NOT consume the punishment crossing or cooldown.
    let res1 = ac.on_teleport_confirm_checked(&cfg, Some(999), t);
    let TeleportConfirmResult::Unknown(Some(v1)) = res1 else {
        panic!("expected Unknown(Some(v1)), got {res1:?}");
    };
    assert_eq!(v1.vl, 1);
    assert_eq!(v1.action, ViolationAction::None);
    assert!(!v1.should_kick);
    assert!(ac.last_punish_at().is_none());

    // 2nd unknown confirm DOES trigger punishment.
    let res2 = ac.on_teleport_confirm_checked(&cfg, Some(1000), t + Duration::from_millis(50));
    let TeleportConfirmResult::Unknown(Some(v2)) = res2 else {
        panic!("expected Unknown(Some(v2)), got {res2:?}");
    };
    assert_eq!(v2.vl, 2);
    assert_eq!(v2.action, ViolationAction::Commands);
}

#[test]
fn rollback_violation_restores_vl_punishment_and_setback_state() {
    let mut cfg = enabled_cfg();
    cfg.vl_kick = 5;
    cfg.setback = true;
    let base = Instant::now();
    let mut t = after_join(base);
    let mut ac = AntiCheatState::new(base);

    // 1. Roll back a first violation that crossed vl_kick -> VL back to 0, crossing reset.
    let v1 = ac
        .check_move(
            &cfg,
            MovePacket {
                pos: None,
                rot: Some((0.0, 95.0)),
                on_ground: true,
            },
            &MoveEnv::unknown(),
            t,
        )
        .unwrap();
    assert_eq!(v1.vl, 5);
    assert_eq!(v1.action, ViolationAction::Kick);
    ac.rollback_violation(&v1);
    assert_eq!(ac.check_vl("bad_packets"), 0);
    assert_eq!(ac.vl(), 0);
    assert!(ac.last_punish_at().is_none());

    // Next real bad_packets flag still crosses vl_kick and kicks.
    t += Duration::from_millis(50);
    let v2 = ac
        .check_move(
            &cfg,
            MovePacket {
                pos: None,
                rot: Some((0.0, 95.0)),
                on_ground: true,
            },
            &MoveEnv::unknown(),
            t,
        )
        .unwrap();
    assert_eq!(v2.vl, 5);
    assert_eq!(v2.action, ViolationAction::Kick);

    // 2. Roll back a movement setback violation -> pending setback ID removed and last_pos restored.
    cfg.vl_kick = 50;
    let mut ac2 = AntiCheatState::new(base);
    let mut t2 = after_join(base);
    assert!(
        ac2.check_move(
            &cfg,
            pos_move(0.0, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            t2
        )
        .is_none()
    );
    t2 += Duration::from_millis(50);
    let v_spd = ac2
        .check_move(
            &cfg,
            pos_move(2.5, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            t2,
        )
        .unwrap();
    assert_eq!(v_spd.check, "speed");
    let sb = v_spd.setback.expect("speed should produce setback");
    ac2.rollback_violation(&v_spd);
    assert_eq!(ac2.check_vl("speed"), 0);
    // Setback teleport ID was removed so confirming it is NOT absorbed as a setback.
    assert!(!ac2.on_teleport_confirm(Some(sb.teleport_id), t2));
    // Next normal 0.2b step from (2.5, 64.0, 0.0) -> (2.7, 64.0, 0.0) passes without false flag!
    t2 += Duration::from_millis(50);
    assert!(
        ac2.check_move(
            &cfg,
            pos_move(2.7, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            t2
        )
        .is_none(),
        "restored last_pos after rollback must not false-flag next valid step"
    );
}

#[test]
fn unified_container_state_cb_close_zero_and_stale_sb_close() {
    let cfg = AntiCheatConfig {
        enabled: true,
        ..Default::default()
    };
    let base = Instant::now();
    let mut t = after_join(base);
    let mut ac = AntiCheatState::new(base);
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    ac.on_entity_spawn(10, 128, 0.0, 64.0, 2.0, p::V1_21, t);

    // Open chest window 3, then backend force-closes via window_id = 0 -> clears multi_interact too.
    ac.on_open_screen(3, 2, p::V1_21);
    ac.on_cb_container_close(0);
    t += Duration::from_millis(50);
    assert!(
        ac.check_attack(&cfg, 10, 0, t).is_none(),
        "cb_container_close(0) must clear open container for multi_interact"
    );
    ac.on_swing(&cfg, t);

    // Open window 4, then immediately open window 5; stale sb_container_close(4) must NOT close 5.
    ac.on_open_screen(4, 2, p::V1_21);
    ac.on_open_screen(5, 2, p::V1_21);
    ac.on_sb_container_close(4);
    t += Duration::from_millis(50);
    let v = ac
        .check_attack(&cfg, 10, 0, t)
        .expect("window 5 must remain open after stale close of window 4");
    assert_eq!(v.check, "multi_interact");
}

#[test]
fn entity_seen_unified_and_ender_dragon_subparts_allowed() {
    let cfg = AntiCheatConfig {
        enabled: true,
        ..Default::default()
    };
    let base = Instant::now();
    let mut t = after_join(base);
    let mut ac = AntiCheatState::new(base);
    ac.on_login(42, 0, base);

    // Spawn and immediately despawn entity 100 without calling on_packet_entity_seen manually.
    ac.on_entity_spawn(100, 128, 0.0, 64.0, 2.0, p::V1_21, t);
    ac.on_entities_remove(&[100]);
    for _ in 0..6 {
        t += Duration::from_millis(50);
        assert!(
            ac.check_interact(&cfg, 100, true, t).is_none(),
            "recently despawned entity must not flag unknown-entity attack"
        );
    }

    // Spawn Ender Dragon (type 31 on 1.21 -> Exempt) at id 500; client-side sub-parts 501..=508 pass.
    ac.on_entity_spawn(500, 31, 0.0, 70.0, 5.0, p::V1_21, t);
    for part in 501..=508 {
        t += Duration::from_millis(50);
        assert!(
            ac.check_interact(&cfg, part, true, t).is_none(),
            "Ender Dragon subpart {part} must not flag unknown-entity attack"
        );
    }
}

#[test]
fn per_check_exemptions_skip_only_exempt_check() {
    let cfg = AntiCheatConfig {
        enabled: true,
        ..Default::default()
    };
    let base = Instant::now();
    let mut t = after_join(base);
    let mut ac = AntiCheatState::new(base);
    ac.on_login(42, 0, base);
    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: Some((0.0, 0.0)),
                on_ground: true,
            },
            &MoveEnv::unknown(),
            t
        )
        .is_none()
    );
    ac.on_entity_spawn(10, 128, 0.0, 64.0, 6.0, p::V1_21, t);

    // Exempt only multi_interact -> attacking distant entity with chest open still flags reach!
    ac.on_open_screen(3, 2, p::V1_21);
    ac.set_exempt(Some("multi_interact"), Some(t + Duration::from_secs(30)));
    let v = ac
        .check_attack(&cfg, 10, 0, t)
        .expect("reach must still fire when only multi_interact is exempt");
    assert_eq!(v.check, "reach");

    // Exempt invalid_interact -> self-interact returns None.
    ac.set_exempt(Some("invalid_interact"), Some(t + Duration::from_secs(30)));
    assert!(ac.check_interact(&cfg, 42, false, t).is_none());

    // Exempt badpackets_slot -> out-of-range slot returns None, valid slot still updates passively.
    ac.set_exempt(Some("badpackets_slot"), Some(t + Duration::from_secs(30)));
    assert!(ac.check_held_item_slot(&cfg, 9, t).is_none());
    assert!(ac.check_held_item_slot(&cfg, 2, t).is_none());

    // Exempt badpackets_action -> invalid action returns None, valid sprint updates passively.
    ac.set_exempt(Some("badpackets_action"), Some(t + Duration::from_secs(30)));
    let start_sprint = packets::EntityAction {
        entity_id: 42,
        action_id: 3,
        jump_boost: 0,
    };
    assert!(
        ac.check_entity_action(&cfg, start_sprint, p::V1_21, t)
            .is_none()
    );
    assert!(
        ac.check_entity_action(&cfg, start_sprint, p::V1_21, t)
            .is_none()
    );

    // Exempt inventory -> out-of-bounds click returns None.
    ac.set_exempt(Some("inventory"), Some(t + Duration::from_secs(30)));
    let bad_click = crate::gui::ParsedClick {
        window_id: 0,
        state_id: 0,
        slot: 99,
        button: 0,
        mode: 0,
    };
    assert!(ac.check_container_click(&cfg, bad_click, t).is_none());

    // Exempt aim -> snap-attack returns None.
    ac.set_exempt(Some("aim"), Some(t + Duration::from_secs(30)));
    assert!(ac.check_aim_rotation(&cfg, 0.0, 0.0, t).is_none());
    for _ in 0..4 {
        t += Duration::from_millis(50);
        assert!(ac.check_aim_rotation(&cfg, 160.0, 0.0, t).is_none());
        assert!(ac.on_aim_attack(&cfg, t).is_none());
    }
}

#[test]
fn vehicle_combat_swimming_eye_height_and_inventory_drag_do_not_false_flag() {
    let cfg = AntiCheatConfig {
        enabled: true,
        ..Default::default()
    };
    let base = Instant::now();
    let mut t = after_join(base);

    // 1. Riding a vehicle freezes MovePos at mount location; attacking a far entity must not false-flag.
    let mut ac = AntiCheatState::new(base);
    ac.on_login(42, 0, base);
    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((0.0, 64.0, 0.0)),
                rot: Some((0.0, 0.0)),
                on_ground: true,
            },
            &MoveEnv::unknown(),
            t
        )
        .is_none()
    );
    ac.on_set_passengers(900, &[42], t);
    ac.on_entity_spawn(10, 128, 0.0, 64.0, 25.0, p::V1_21, t);
    assert!(
        ac.check_attack(&cfg, 10, 0, t).is_none(),
        "combat while riding a vehicle must not false-flag reach/hitboxes"
    );

    // 2. Swimming eye height (0.40) allows attacking a mob directly below/ahead without hitboxes/reach FP.
    let mut ac_swim = AntiCheatState::new(base);
    ac_swim.on_login(42, 0, base);
    ac_swim.on_entity_metadata(
        EntityMetadataFlags {
            entity_id: 42,
            shared_flags: Some(0x10), // swimming
            living_flags: None,
        },
        t,
    );
    let mv = MovePacket {
        pos: Some((0.0, 64.0, 0.0)),
        rot: Some((0.0, 90.0)), // straight down
        on_ground: false,
    };
    ac_swim.on_move_rotation(mv.rot);
    assert!(
        ac_swim
            .check_move(&cfg, mv, &MoveEnv::unknown(), t)
            .is_none()
    );
    // Target top is at 60.9 + 0.1 = 61.0 -> dist from 1.27 eye = 4.27 (>3.5), from 0.40 eye = 3.40 (<=3.5)!
    ac_swim.on_entity_spawn(20, 128, 0.0, 59.1, 0.0, p::V1_21, t);
    assert!(
        ac_swim.check_attack(&cfg, 20, 0, t).is_none(),
        "swimming player with 0.40 eye height must not false-flag reach"
    );

    // 3. Vanilla double-chest drag-paint (mode=5, button=1/5/9) across 54 slots in one burst passes rate limit.
    let mut ac_inv = AntiCheatState::new(base);
    ac_inv.on_open_screen(2, 5, p::V1_21_9); // generic_9x6 (90 slots)
    let start_drag = crate::gui::ParsedClick {
        window_id: 2,
        state_id: 1,
        slot: -999,
        button: 0,
        mode: 5,
    };
    assert!(ac_inv.check_container_click(&cfg, start_drag, t).is_none());
    for slot in 0..54i16 {
        t += Duration::from_millis(1);
        let add_slot = crate::gui::ParsedClick {
            window_id: 2,
            state_id: 1,
            slot,
            button: 1,
            mode: 5,
        };
        assert!(
            ac_inv.check_container_click(&cfg, add_slot, t).is_none(),
            "vanilla drag add-slot #{slot} must not flag inventory click rate"
        );
    }
    let end_drag = crate::gui::ParsedClick {
        window_id: 2,
        state_id: 1,
        slot: -999,
        button: 2,
        mode: 5,
    };
    assert!(ac_inv.check_container_click(&cfg, end_drag, t).is_none());
    // Out-of-bounds slot during drag STILL flags.
    let bad_drag = crate::gui::ParsedClick {
        window_id: 2,
        state_id: 1,
        slot: 95,
        button: 1,
        mode: 5,
    };
    assert_eq!(
        ac_inv
            .check_container_click(&cfg, bad_drag, t)
            .unwrap()
            .check,
        "inventory"
    );
}

#[test]
fn punish_command_and_client_brand_sanitization() {
    let uuid = uuid::Uuid::nil();
    // 1. Placeholders cannot inject whitespace/newlines/nested placeholders, and <detail> is never substituted.
    let cmd = staff::format_punish_command(
        "/kick <player> <check> <server> <detail>",
        "Evil\nstop <server>",
        uuid,
        "fly\r",
        10,
        "lob by",
    );
    assert_eq!(cmd, "kick Evilstop<server> fly lobby <detail>");
    assert!(!cmd.contains('\n') && !cmd.contains('\r'));

    // 2. Config validation rejects newlines / NUL in punish_commands.
    let bad_cfg = AntiCheatConfig {
        punish_commands: vec!["kick <player>\nstop".into()],
        ..Default::default()
    };
    assert!(bad_cfg.validate().is_err());

    // 3. Client brand strips legacy color codes, control chars, and caps length.
    let mut w = Writer::new();
    w.string("minecraft:brand").string(
        "&c&lFake\nBrand§k123456789012345678901234567890123456789012345678901234567890EXTRA",
    );
    let brand = staff::parse_client_brand(&w.0).unwrap();
    assert!(!brand.contains('\n'));
    assert!(!brand.contains('&'));
    assert!(!brand.contains('§'));
    assert!(brand.len() <= 64);
    assert!(brand.starts_with("FakeBrand"));
}

#[test]
fn fuzz_all_parsers_fixed_seed_no_panics() {
    // Simple deterministic xorshift64 PRNG (no external crate needed).
    let mut seed: u64 = 0x5EED_CAFE_BABE_1337;
    let mut next_u64 = || -> u64 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    let protocols = [
        p::V1_20_2,
        p::V1_20_3,
        p::V1_20_5,
        p::V1_21,
        p::V1_21_2,
        p::V1_21_4,
        p::V1_21_5,
        p::V1_21_6,
        p::V1_21_9,
        774,
        p::V26_1,
        p::V26_2,
        p::V26_3,
    ];

    // Targeted adversarial payloads (including i32::MIN varint, TAG_List of TAG_End, empty/1-byte).
    let mut samples: Vec<Vec<u8>> = vec![
        vec![],
        vec![0],
        vec![0xFF],
        vec![0x80, 0x80, 0x80, 0x80, 0x08], // VarInt i32::MIN
        vec![0x00, 0x80, 0x80, 0x80, 0x80, 0x08], // entity 0 + effect i32::MIN
        vec![0x01, 0x00, 0x05, 0x09, 0x00, 0x00, 0x00, 0x10, 0x00], // metadata NBT TAG_List(TAG_End, 4096)
        vec![0xFF; 64],
    ];
    for i in 0..400usize {
        let len = match i % 5 {
            0 => (next_u64() % 8) as usize,
            1 => (next_u64() % 32) as usize,
            2 => (next_u64() % 96) as usize,
            _ => (next_u64() % 256) as usize,
        };
        let mut buf = vec![0u8; len];
        for b in &mut buf {
            *b = (next_u64() & 0xFF) as u8;
        }
        samples.push(buf);
    }

    let mut worlds: Vec<world::World> = protocols.iter().map(|&pr| world::World::new(pr)).collect();

    for (idx, data) in samples.iter().enumerate() {
        let proto = protocols[idx % protocols.len()];

        // parse.rs
        let _ = parse_on_ground(data.first().copied().unwrap_or(0), proto);
        let _ = parse_move_pos(data, proto);
        let _ = parse_move_pos_rot(data, proto);
        let _ = parse_move_rot(data, proto);
        let _ = parse_move_ground(data, proto);
        let _ = parse_cb_position(data, proto);
        let _ = parse_sb_teleport_confirm(data);
        let _ = parse_cb_position_teleport_id(data, proto);
        let _ = parse_cb_abilities(data);
        let _ = parse_cb_game_event_gamemode(data);
        let _ = parse_cb_entity_velocity_id(data);
        let _ = parse_cb_respawn_gamemode(data, proto);
        let _ = parse_cb_spawn_entity(data);
        let _ = parse_cb_entity_rel_move(data);
        let _ = parse_cb_entity_teleport(data, proto);
        let _ = parse_cb_entity_position_sync(data);
        let _ = parse_cb_remove_entities(data);
        let _ = parse_sb_interact_attack(data, proto);
        let _ = parse_sb_attack(data);
        let _ = parse_cb_entity_metadata_id(data);
        let _ = parse_leading_varint(data);
        let _ = parse_cb_entity_effect(data, proto);
        let _ = parse_cb_remove_entity_effect(data, proto);
        let _ = parse_cb_update_attributes(data, proto);
        let _ = parse_cb_entity_metadata_flags(data, proto);
        let _ = parse_cb_set_passengers(data);
        let _ = parse_cb_explosion(data, proto);
        let mut r = crate::protocol::Reader::new(data);
        let _ = parse_lp_vec3(&mut r);
        let _ = parse_cb_entity_velocity(data, proto);
        let _ = parse_cb_entity_metadata_slime_size(data, proto);
        let _ = parse_sb_entity_action_sneak(data, proto);
        let _ = parse_sb_player_input_sneak(data);
        let _ = parse_sb_player_action_status(data);
        let _ = parse_cb_open_screen_window_id(data);
        let _ = parse_container_close_window_id(data, proto);

        // packets.rs
        let _ = packets::parse_sb_held_item_slot(data);
        let _ = packets::parse_cb_held_item_slot(data, proto);
        let _ = packets::parse_sb_entity_action(data);
        let _ = packets::parse_sb_interact(data, proto);
        let _ = packets::parse_cb_update_health(data);
        let _ = packets::parse_cb_open_screen(data);
        let _ = packets::parse_cb_open_horse_window(data, proto);
        let _ = packets::parse_window_close(data, proto);
        let _ = packets::menu_slot_count(data.first().copied().unwrap_or(0) as i32 - 128, proto);

        // staff.rs
        let _ = staff::parse_client_brand(data);

        // world.rs
        let _ = world::parse_dimension_bounds(proto, data);
        let w_idx = idx % worlds.len();
        let w = &mut worlds[w_idx];
        w.on_registry_data(data);
        w.on_chunk_data(data);
        w.on_unload_chunk(data);
        w.on_block_change(data);
        w.on_multi_block_change(data);
    }

    // Explicitly verify i32::MIN effect id on pre-1.20.5 returns None instead of panicking.
    let mut w_min = Writer::new();
    w_min.varint(42).varint(i32::MIN).bytes(&[0]).varint(100);
    assert_eq!(parse_cb_entity_effect(&w_min.0, p::V1_20_2), None);
    let mut w_rem = Writer::new();
    w_rem.varint(42).varint(i32::MIN);
    assert_eq!(parse_cb_remove_entity_effect(&w_rem.0, p::V1_20_2), None);
}

#[test]
fn tx_ping_pong_roundtrip_rtt_and_lenient_union() {
    use latency::{TX_ID_MAX, TX_ID_MIN, TransactionEvent, is_proxy_transaction_id};

    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    ac.on_login(42, 0, base);
    let mut t = after_join(base);

    assert!(ac.transaction_rtt().is_none());
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );

    // Queue Speed II via transaction; before pong, lenient union already allows 1.15 b/tick.
    let tx1 = ac
        .queue_transaction(
            TransactionEvent::EntityEffect {
                effect_id: effect_id::SPEED,
                amplifier: 1,
                duration_ticks: -1,
            },
            t,
        )
        .expect("should allocate proxy tx id");
    assert!(is_proxy_transaction_id(tx1));
    assert!((TX_ID_MIN..=TX_ID_MAX).contains(&tx1));
    assert_eq!(ac.pending_transactions(), 1);

    t += Duration::from_millis(50);
    assert!(
        ac.check_move(
            &cfg,
            pos_move(1.15, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            t
        )
        .is_none(),
        "lenient union must accept new Speed II before pong"
    );

    // Pong arrives 35ms after queuing -> RTT recorded and Speed II is now confirmed.
    let t_pong1 = after_join(base) + Duration::from_millis(35);
    assert!(ac.on_transaction_pong(&cfg, tx1, t_pong1).is_none());
    assert_eq!(ac.pending_transactions(), 0);
    assert_eq!(ac.transaction_rtt(), Some(Duration::from_millis(35)));
    assert_eq!(ac.transaction_rtt_ms(), Some(35));

    // Queue removal of Speed II: while pending, lenient union STILL accepts old Speed II.
    let t_rem = t + Duration::from_millis(50);
    let tx2 = ac
        .queue_transaction(
            TransactionEvent::RemoveEntityEffect {
                effect_id: effect_id::SPEED,
            },
            t_rem,
        )
        .expect("should allocate second tx id");
    assert_eq!(tx2, tx1 + 1);
    t = t_rem + Duration::from_millis(50);
    assert!(
        ac.check_move(
            &cfg,
            pos_move(2.30, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            t
        )
        .is_none(),
        "lenient union must still allow old Speed II until pong confirms removal"
    );

    // Pong confirms removal -> immediately enforced with zero grace window!
    let t_pong2 = t + Duration::from_millis(10);
    assert!(ac.on_transaction_pong(&cfg, tx2, t_pong2).is_none());
    assert_eq!(ac.transaction_rtt_ms(), Some(60));
    t = t_pong2 + Duration::from_millis(50);
    let v = ac
        .check_move(
            &cfg,
            pos_move(3.45, 64.0, 0.0, true),
            &MoveEnv::unknown(),
            t,
        )
        .expect("speed after pong-confirmed effect removal must flag immediately");
    assert_eq!(v.check, "speed");
}

#[test]
fn tx_exact_anti_knockback_after_pong_and_legit_kb_arc() {
    use latency::TransactionEvent;

    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    cfg.setback = false;
    let base = Instant::now();

    // 1. Legit player with 250ms ping: 5 moves arrive BEFORE pong, then knockback happens AFTER pong.
    let mut ac_legit = AntiCheatState::new(base);
    ac_legit.on_login(42, 0, base);
    let mut t = after_join(base);
    assert!(
        ac_legit
            .check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    let mut x = 0.0;
    for _ in 0..4 {
        let tx = ac_legit
            .queue_transaction(
                TransactionEvent::Velocity {
                    vx: 0.4,
                    vy: 0.42,
                    vz: 0.0,
                },
                t,
            )
            .expect("tx id");
        // 5 ticks of stationary/normal movement BEFORE client receives velocity (high ping).
        for _ in 0..5 {
            t += Duration::from_millis(50);
            assert!(
                ac_legit
                    .check_move(&cfg, pos_move(x, 64.0, 0.0, true), &MoveEnv::unknown(), t)
                    .is_none()
            );
        }
        // Client replies pong -> velocity is now applied!
        assert!(ac_legit.on_transaction_pong(&cfg, tx, t).is_none());
        // Next tick reflects knockback (vy=0.42, vx=0.4) -> passes velocity, speed, fly, highjump!
        let mut y = 64.0;
        let mut vx = 0.4;
        let mut vy = 0.42;
        for _ in 0..10 {
            t += Duration::from_millis(50);
            x += vx;
            y += vy;
            let on_g = y <= 64.0;
            if on_g {
                y = 64.0;
                vy = 0.0;
            } else {
                vy = (vy - 0.08) * 0.98;
            }
            vx *= 0.91;
            assert!(
                ac_legit
                    .check_move(&cfg, pos_move(x, y, 0.0, on_g), &MoveEnv::unknown(), t)
                    .is_none(),
                "legit knockback arc after pong must not flag"
            );
        }
        t += Duration::from_secs(1);
    }

    // 2. Anti-KB cheater answers pong then ignores knockback on the next 2 ticks -> flags on 3rd hit.
    let mut ac_cheat = AntiCheatState::new(base);
    ac_cheat.on_login(42, 0, base);
    let mut tc = after_join(base);
    assert!(
        ac_cheat
            .check_move(
                &cfg,
                pos_move(0.0, 64.0, 0.0, true),
                &MoveEnv::unknown(),
                tc
            )
            .is_none()
    );
    let mut flagged = None;
    for hit in 0..3 {
        let tx = ac_cheat
            .queue_transaction(
                TransactionEvent::Velocity {
                    vx: 0.0,
                    vy: 0.4,
                    vz: 0.0,
                },
                tc,
            )
            .expect("tx id");
        tc += Duration::from_millis(30);
        assert!(ac_cheat.on_transaction_pong(&cfg, tx, tc).is_none());
        for _ in 0..2 {
            tc += Duration::from_millis(50);
            if let Some(v) = ac_cheat.check_move(
                &cfg,
                pos_move(0.0, 64.0, 0.0, true),
                &MoveEnv::unknown(),
                tc,
            ) {
                flagged = Some((hit, v));
            }
        }
        tc += Duration::from_secs(2);
    }
    let (hit_idx, v) = flagged.expect("3 ignored tx-confirmed knockbacks must flag velocity");
    assert_eq!(hit_idx, 2);
    assert_eq!(v.check, "velocity");
}

#[test]
fn tx_timeout_flags_once_falls_back_and_recovers_on_pong() {
    use latency::TransactionEvent;

    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    ac.on_login(42, 0, base);
    let mut t = after_join(base);

    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none()
    );
    let tx = ac
        .queue_transaction(
            TransactionEvent::EntityEffect {
                effect_id: effect_id::SPEED,
                amplifier: 1,
                duration_ticks: -1,
            },
            t,
        )
        .expect("tx id");
    assert!(!ac.is_transaction_fallback());

    // Past the 5-second timeout without a pong: fall back to time-based graces, no flag yet
    // (a client frozen for a few seconds by chunk loading is not cheating).
    t += Duration::from_secs(6);
    assert!(
        ac.check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
            .is_none(),
        "5-30s without a pong must not flag"
    );
    assert!(ac.is_transaction_fallback());
    assert_eq!(ac.pending_transactions(), 0);
    // Still silent 30 s after the unanswered ping: flag bad_packets once.
    t += Duration::from_secs(25);
    let v = ac
        .check_move(&cfg, pos_move(0.0, 64.0, 0.0, true), &MoveEnv::unknown(), t)
        .expect("unanswered transaction after 30s must flag bad_packets once");
    assert_eq!(v.check, "bad_packets");
    assert_eq!(v.vl, 1);
    assert!(v.detail.contains("no transaction reply"));

    // Subsequent transactions return None (no extra pings) and apply via fallback time grace.
    assert!(
        ac.queue_transaction(
            TransactionEvent::Velocity {
                vx: 1.5,
                vy: 0.4,
                vz: 0.0,
            },
            t,
        )
        .is_none()
    );
    t += Duration::from_millis(50);
    // Fallback time grace protects movement and does NOT flag bad_packets a second time.
    assert!(
        ac.check_move(
            &cfg,
            pos_move(1.5, 64.4, 0.0, false),
            &MoveEnv::unknown(),
            t
        )
        .is_none()
    );

    // Late proxy pong exits fallback mode so future events resume transactions.
    assert!(ac.on_transaction_pong(&cfg, tx, t).is_none());
    assert!(!ac.is_transaction_fallback());
    assert!(
        ac.queue_transaction(
            TransactionEvent::Abilities {
                flying_allowed: false,
            },
            t,
        )
        .is_some()
    );
}

#[test]
fn tx_pending_cap_256_and_config_reset_clears_pending() {
    use latency::{MAX_PENDING_TRANSACTIONS, TransactionEvent};

    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    ac.on_login(42, 0, base);
    let t = after_join(base);

    let mut last_id = None;
    for _ in 0..MAX_PENDING_TRANSACTIONS {
        let id = ac
            .queue_transaction(
                TransactionEvent::Abilities {
                    flying_allowed: false,
                },
                t,
            )
            .expect("within 256 cap");
        last_id = Some(id);
    }
    assert_eq!(ac.pending_transactions(), MAX_PENDING_TRANSACTIONS);
    // 257th exceeds cap -> returns None and falls back safely.
    assert!(
        ac.queue_transaction(
            TransactionEvent::Abilities {
                flying_allowed: false,
            },
            t,
        )
        .is_none()
    );

    // Config/switch reset clears pending transactions while keeping IDs monotonic.
    ac.on_reset(t);
    assert_eq!(ac.pending_transactions(), 0);
    let next_id = ac
        .queue_transaction(
            TransactionEvent::Abilities {
                flying_allowed: false,
            },
            t,
        )
        .expect("fresh tx after reset");
    assert_ne!(Some(next_id), last_id);
}

#[test]
fn tx_rtt_replaces_keepalive_ping_in_combat_reach() {
    use latency::TransactionEvent;

    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();
    let mut ac = AntiCheatState::new(base);
    ac.on_login(1, 0, base);
    let mut t = after_join(base);

    // Establish 20ms transaction RTT.
    let tx = ac
        .queue_transaction(
            TransactionEvent::Abilities {
                flying_allowed: false,
            },
            t,
        )
        .unwrap();
    t += Duration::from_millis(20);
    assert!(ac.on_transaction_pong(&cfg, tx, t).is_none());
    assert_eq!(ac.transaction_rtt_ms(), Some(20));

    // Player stands at (0, 64, 0) looking +Z (yaw=0, pitch=0).
    let mv = MovePacket {
        pos: Some((0.0, 64.0, 0.0)),
        rot: Some((0.0, 0.0)),
        on_ground: true,
    };
    ac.on_move_rotation(mv.rot);
    assert!(ac.check_move(&cfg, mv, &MoveEnv::unknown(), t).is_none());

    // Target zombie (1.21 type 128) was close (z=2.5) 500ms ago, then moved to z=6.0 300ms ago.
    ac.on_entity_spawn(10, 128, 0.0, 64.0, 2.5, p::V1_21, t);
    t += Duration::from_millis(200);
    ac.on_entity_position_sync(10, 0.0, 64.0, 6.0, t);
    t += Duration::from_millis(300);

    // Even if keep-alive ping passed in is 800ms, transaction RTT (20ms -> window 170ms) sees
    // only the z=6.0 position and flags reach!
    let v = ac
        .check_attack(&cfg, 10, 800, t)
        .expect("tight 20ms transaction RTT must override stale 800ms keep-alive ping");
    assert_eq!(v.check, "reach");
}

#[test]
fn elytra_vanilla_glide_dive_pullup_oscillation_and_firework_pass() {
    use elytra::predict_elytra_step;
    use latency::TransactionEvent;

    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    let base = Instant::now();

    let run_vanilla_profile =
        |name: &str,
         init_v: (f64, f64, f64),
         ticks: usize,
         use_firework: bool,
         pitch_fn: &dyn Fn(usize) -> (f32, f32)| {
            let mut ac = AntiCheatState::new(base);
            ac.on_login(42, 0, base);
            let mut t = after_join(base);

            // Confirm elytra gliding via transaction (no 2s fallback grace).
            let mut x = 0.0;
            let mut y = 200.0;
            let mut z = 0.0;
            assert!(
                ac.check_move(
                    &cfg,
                    MovePacket {
                        pos: Some((x, y, z)),
                        rot: Some((0.0, 0.0)),
                        on_ground: false,
                    },
                    &MoveEnv::unknown(),
                    t,
                )
                .is_none()
            );
            let tx = ac
                .queue_transaction(
                    TransactionEvent::EntityMetadata(EntityMetadataFlags {
                        entity_id: 42,
                        shared_flags: Some(0x80),
                        living_flags: None,
                    }),
                    t,
                )
                .unwrap();
            t += Duration::from_millis(25);
            assert!(ac.on_transaction_pong(&cfg, tx, t).is_none());

            if use_firework {
                // Put firework_rocket in hotbar slot 0 (slot 36 of window 0) and select slot 0.
                ac.on_cb_held_item_slot(0);
                ac.on_cb_set_slot(0, 36, Some(1242), 774);
                ac.on_use_item(0, t);
            }

            let (mut vx, mut vy, mut vz) = init_v;
            for tick in 0..ticks {
                t += Duration::from_millis(50);
                let (yaw, pitch) = pitch_fn(tick);
                if use_firework && tick < 30 {
                    let yr = f64::from(yaw).to_radians();
                    let pr = f64::from(pitch).to_radians();
                    let lx = -yr.sin() * pr.cos();
                    let ly = -pr.sin();
                    let lz = yr.cos() * pr.cos();
                    vx += lx * 0.1 + (lx * 1.5 - vx) * 0.5;
                    vy += ly * 0.1 + (ly * 1.5 - vy) * 0.5;
                    vz += lz * 0.1 + (lz * 1.5 - vz) * 0.5;
                }
                (vx, vy, vz) = predict_elytra_step(vx, vy, vz, yaw, pitch, 0.08);
                x += vx;
                y += vy;
                z += vz;
                let mv = MovePacket {
                    pos: Some((x, y, z)),
                    rot: Some((yaw, pitch)),
                    on_ground: false,
                };
                ac.on_move_rotation(mv.rot);
                let res = ac.check_move(&cfg, mv, &MoveEnv::unknown(), t);
                assert!(
                    res.is_none(),
                    "vanilla elytra profile {name:?} false-flagged at tick {tick}: {res:?}"
                );
            }
        };

    run_vanilla_profile("level glide", (0.0, 0.0, 0.5), 80, false, &|_| (0.0, 0.0));
    run_vanilla_profile("steep dive", (0.0, 0.0, 0.5), 60, false, &|_| (0.0, 75.0));
    run_vanilla_profile("dive then pull-up", (0.0, 0.0, 0.5), 100, false, &|i| {
        (0.0, if i < 50 { 55.0 } else { -45.0 })
    });
    run_vanilla_profile("40/-40 oscillation", (0.0, 0.0, 1.2), 120, false, &|i| {
        (0.0, if (i % 40) < 20 { 40.0 } else { -40.0 })
    });
    run_vanilla_profile("spiral turn", (0.0, -0.3, 1.0), 80, false, &|i| {
        ((i as f32) * 12.0, 20.0 * ((i as f32) * 0.1).sin())
    });
    run_vanilla_profile("firework level", (0.0, 0.0, 0.5), 50, true, &|_| (0.0, 0.0));
    run_vanilla_profile("firework climb", (0.0, 0.0, 0.5), 50, true, &|_| {
        (0.0, -80.0)
    });
}

#[test]
fn elytra_cheats_hover_constant_alt_climb_and_fake_firework_flag_with_setback() {
    use latency::TransactionEvent;

    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    cfg.setback = true;
    let base = Instant::now();

    let start_gliding = |ac: &mut AntiCheatState, t: &mut Instant| {
        ac.on_login(42, 0, base);
        let mv0 = MovePacket {
            pos: Some((0.0, 100.0, 0.0)),
            rot: Some((0.0, 0.0)),
            on_ground: false,
        };
        ac.on_move_rotation(mv0.rot);
        assert!(ac.check_move(&cfg, mv0, &MoveEnv::unknown(), *t).is_none());
        let tx = ac
            .queue_transaction(
                TransactionEvent::EntityMetadata(EntityMetadataFlags {
                    entity_id: 42,
                    shared_flags: Some(0x80),
                    living_flags: None,
                }),
                *t,
            )
            .unwrap();
        *t += Duration::from_millis(20);
        assert!(ac.on_transaction_pong(&cfg, tx, *t).is_none());
    };

    // 1. Hovering mid-air while gliding -> flags elytra with setback.
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);
    start_gliding(&mut ac, &mut t);
    let mut flagged = None;
    for _ in 0..25 {
        t += Duration::from_millis(50);
        let mv = MovePacket {
            pos: Some((0.0, 100.0, 0.0)),
            rot: Some((0.0, 0.0)),
            on_ground: false,
        };
        ac.on_move_rotation(mv.rot);
        if let Some(v) = ac.check_move(&cfg, mv, &MoveEnv::unknown(), t) {
            flagged = Some(v);
            break;
        }
    }
    let v = flagged.expect("elytra hover must flag");
    assert_eq!(v.check, "elytra");
    assert!(v.setback.is_some());

    // 2. Constant-altitude fast flight (1.5 b/tick flat) without firework -> flags elytra with setback.
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);
    start_gliding(&mut ac, &mut t);
    let mut x = 0.0;
    let mut flagged = None;
    for _ in 0..20 {
        t += Duration::from_millis(50);
        x += 1.5;
        let mv = MovePacket {
            pos: Some((x, 100.0, 0.0)),
            rot: Some((-90.0, 0.0)),
            on_ground: false,
        };
        ac.on_move_rotation(mv.rot);
        if let Some(v) = ac.check_move(&cfg, mv, &MoveEnv::unknown(), t) {
            flagged = Some(v);
            break;
        }
    }
    let v = flagged.expect("constant-altitude fast elytra-fly must flag");
    assert_eq!(v.check, "elytra");
    assert!(v.setback.is_some());

    // 3. Vertical climbing without boost (even when spamming use_item with a non-firework item in hand).
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);
    start_gliding(&mut ac, &mut t);
    ac.on_cb_held_item_slot(0);
    ac.on_cb_set_slot(0, 36, Some(1), 774); // stone, NOT firework_rocket (1242)
    ac.on_use_item(0, t);
    let mut y = 100.0;
    let mut flagged = None;
    for _ in 0..15 {
        t += Duration::from_millis(50);
        y += 0.5;
        let mv = MovePacket {
            pos: Some((0.0, y, 0.0)),
            rot: Some((0.0, -80.0)),
            on_ground: false,
        };
        ac.on_move_rotation(mv.rot);
        if let Some(v) = ac.check_move(&cfg, mv, &MoveEnv::unknown(), t) {
            flagged = Some(v);
            break;
        }
    }
    let v = flagged.expect("unboosted vertical elytra climb must flag");
    assert_eq!(v.check, "elytra");
    assert!(v.setback.is_some());
}

#[test]
fn vehicle_boat_speed_ice_unknown_boat_fly_and_mounts() {
    use latency::TransactionEvent;

    let mut cfg = enabled_cfg();
    cfg.action = "alert".into();
    cfg.setback = true;
    let base = Instant::now();

    let known_env = |water: bool, ice: bool, solid_below: bool| {
        let flags = world::EnvFlags {
            water,
            ice,
            solid: solid_below,
            ..Default::default()
        };
        MoveEnv {
            old: flags,
            new: flags,
            below: flags,
            solid_below: Some(solid_below),
            old_in_solid: false,
            new_in_solid: false,
            known: true,
        }
    };

    let mount_vehicle =
        |ac: &mut AntiCheatState, vid: i32, etype: i32, proto: i32, t: &mut Instant| {
            ac.on_login(42, 0, base);
            ac.on_entity_spawn(vid, etype, 0.0, 64.0, 0.0, proto, *t);
            let tx = ac
                .queue_transaction(
                    TransactionEvent::SetPassengers {
                        vehicle_id: vid,
                        passengers: vec![42],
                    },
                    *t,
                )
                .unwrap();
            *t += Duration::from_millis(20);
            assert!(ac.on_transaction_pong(&cfg, tx, *t).is_none());
        };

    // 1. Boat on water (proto 774, oak_boat = 89): 0.45 passes, 1.5 flags with VehicleSetback.
    let mut ac = AntiCheatState::new(base);
    let mut t = after_join(base);
    mount_vehicle(&mut ac, 500, 89, 774, &mut t);
    let water_env = known_env(true, false, false);
    let mut x = 0.0;
    for _ in 0..8 {
        t += Duration::from_millis(50);
        x += 0.45;
        let vm = VehicleMovePacket {
            x,
            y: 64.0,
            z: 0.0,
            yaw: 0.0,
            pitch: 0.0,
            on_ground: Some(false),
        };
        assert!(
            ac.check_vehicle_move(&cfg, vm, &water_env, 774, t)
                .is_none(),
            "normal boat speed on water must pass"
        );
    }
    let last_good_x = x;
    t += Duration::from_millis(50);
    let v = ac
        .check_vehicle_move(
            &cfg,
            VehicleMovePacket {
                x: x + 1.5,
                y: 64.0,
                z: 0.0,
                yaw: 0.0,
                pitch: 0.0,
                on_ground: Some(false),
            },
            &water_env,
            774,
            t,
        )
        .expect("boat speed hack on water must flag");
    assert_eq!(v.check, "vehicle");
    let vsb = v.vehicle_setback.expect("vehicle must emit VehicleSetback");
    assert!((vsb.x - last_good_x).abs() < 1e-6);

    // 2. Boat on blue ice: 3.6 b/tick passes; 5.0 b/tick flags.
    let ice_env = known_env(false, true, true);
    let mut ac_ice = AntiCheatState::new(base);
    let mut ti = after_join(base);
    mount_vehicle(&mut ac_ice, 501, 89, 774, &mut ti);
    let mut ix = 0.0;
    for _ in 0..8 {
        ti += Duration::from_millis(50);
        ix += 3.6;
        assert!(
            ac_ice
                .check_vehicle_move(
                    &cfg,
                    VehicleMovePacket {
                        x: ix,
                        y: 64.0,
                        z: 0.0,
                        yaw: 0.0,
                        pitch: 0.0,
                        on_ground: Some(true),
                    },
                    &ice_env,
                    774,
                    ti,
                )
                .is_none(),
            "boat on blue ice at 3.6 b/tick must pass"
        );
    }
    ti += Duration::from_millis(50);
    assert_eq!(
        ac_ice
            .check_vehicle_move(
                &cfg,
                VehicleMovePacket {
                    x: ix + 5.0,
                    y: 64.0,
                    z: 0.0,
                    yaw: 0.0,
                    pitch: 0.0,
                    on_ground: Some(true),
                },
                &ice_env,
                774,
                ti,
            )
            .expect("boat >4.5 b/tick on ice must flag")
            .check,
        "vehicle"
    );

    // 3. Boat-fly in open air (known env, no water/bubble/solid) > 10 ticks -> flags; falling passes.
    let air_env = known_env(false, false, false);
    let mut ac_bf = AntiCheatState::new(base);
    let mut tb = after_join(base);
    mount_vehicle(&mut ac_bf, 502, 89, 774, &mut tb);
    // Falling off cliff passes.
    let mut fy = 64.0;
    let mut fvy = 0.0;
    for _ in 0..15 {
        tb += Duration::from_millis(50);
        fvy -= 0.04;
        fy += fvy;
        assert!(
            ac_bf
                .check_vehicle_move(
                    &cfg,
                    VehicleMovePacket {
                        x: 0.0,
                        y: fy,
                        z: 0.0,
                        yaw: 0.0,
                        pitch: 0.0,
                        on_ground: Some(false),
                    },
                    &air_env,
                    774,
                    tb,
                )
                .is_none(),
            "boat falling in air must not flag boat-fly"
        );
    }
    // Now hover/rise in air for > 10 ticks -> flags vehicle.
    let mut bf_flag = None;
    for i in 1..=15 {
        tb += Duration::from_millis(50);
        if let Some(v) = ac_bf.check_vehicle_move(
            &cfg,
            VehicleMovePacket {
                x: 0.0,
                y: fy + (i as f64) * 0.1,
                z: 0.0,
                yaw: 0.0,
                pitch: 0.0,
                on_ground: Some(false),
            },
            &air_env,
            774,
            tb,
        ) {
            bf_flag = Some(v);
            break;
        }
    }
    let v = bf_flag.expect("boat-fly rising in air > 10 ticks must flag");
    assert_eq!(v.check, "vehicle");
    assert!(v.vehicle_setback.is_some());

    // 4. Horse (proto 774, horse = 66): normal gallop + full jump arc passes; speed & hover flag.
    let mut ac_h = AntiCheatState::new(base);
    let mut th = after_join(base);
    mount_vehicle(&mut ac_h, 503, 66, 774, &mut th);
    let ground_env = known_env(false, false, true);
    let mut hx = 0.0;
    let mut hy = 64.0;
    let mut hvy = 0.9; // strong horse jump
    for tick in 0..22 {
        th += Duration::from_millis(50);
        hx += 0.85;
        hy += hvy;
        hvy = (hvy - 0.08) * 0.98;
        let on_g = tick == 21 || hy <= 64.0;
        if hy < 64.0 {
            hy = 64.0;
        }
        let env = if on_g { &ground_env } else { &air_env };
        assert!(
            ac_h.check_vehicle_move(
                &cfg,
                VehicleMovePacket {
                    x: hx,
                    y: hy,
                    z: 0.0,
                    yaw: 0.0,
                    pitch: 0.0,
                    on_ground: Some(on_g),
                },
                env,
                774,
                th,
            )
            .is_none(),
            "horse jump arc must not flag at tick {tick}"
        );
    }
    // Horse speed hack (2.2 b/tick) flags with setback.
    th += Duration::from_millis(50);
    let hv = ac_h
        .check_vehicle_move(
            &cfg,
            VehicleMovePacket {
                x: hx + 2.2,
                y: 64.0,
                z: 0.0,
                yaw: 0.0,
                pitch: 0.0,
                on_ground: Some(true),
            },
            &ground_env,
            774,
            th,
        )
        .expect("horse 2.2 b/tick must flag");
    assert_eq!(hv.check, "vehicle");
    assert!(hv.vehicle_setback.is_some());

    // 5. Minecart (proto 774, minecart = 85) is skipped even at high speed.
    let mut ac_mc = AntiCheatState::new(base);
    let mut tm = after_join(base);
    mount_vehicle(&mut ac_mc, 504, 85, 774, &mut tm);
    tm += Duration::from_millis(50);
    assert!(
        ac_mc
            .check_vehicle_move(
                &cfg,
                VehicleMovePacket {
                    x: 10.0,
                    y: 70.0,
                    z: 0.0,
                    yaw: 0.0,
                    pitch: 0.0,
                    on_ground: Some(false),
                },
                &air_env,
                774,
                tm,
            )
            .is_none(),
        "minecart must be skipped"
    );
}

#[test]
fn latency_elytra_vehicle_parsers_never_panic_on_malformed_inputs() {
    let ping = encode_cb_ping(0x3B, latency::TX_ID_MIN);
    assert_eq!(parse_sb_pong(&ping.data), Some(latency::TX_ID_MIN));
    assert_eq!(parse_sb_pong(&[1, 2, 3]), None);

    let vm_pkt = encode_cb_vehicle_move(0x37, 1.5, 64.25, -3.5, 45.0, -10.0);
    assert_eq!(
        parse_cb_vehicle_move(&vm_pkt.data),
        Some((1.5, 64.25, -3.5))
    );
    let parsed_old = parse_sb_vehicle_move(&vm_pkt.data, p::V1_21).unwrap();
    assert_eq!(parsed_old.on_ground, None);
    let mut vm_new_bytes = vm_pkt.data.clone();
    vm_new_bytes.push(1);
    let parsed_new = parse_sb_vehicle_move(&vm_new_bytes, p::V1_21_4).unwrap();
    assert_eq!(parsed_new.on_ground, Some(true));
    assert_eq!(parse_sb_vehicle_move(&[0u8; 31], p::V1_21_4), None);

    // container_set_slot across pre-1.20.5, 1.20.5..1.21.1, and 1.21.2+
    let mut w_old = Writer::new();
    w_old
        .bytes(&[0u8])
        .varint(1)
        .bytes(&36i16.to_be_bytes())
        .bool(true)
        .varint(1066);
    assert_eq!(
        parse_cb_container_set_slot(&w_old.0, p::V1_20_2),
        Some((0, 36, Some(1066)))
    );
    let mut w_mid = Writer::new();
    w_mid
        .bytes(&[0u8])
        .varint(1)
        .bytes(&36i16.to_be_bytes())
        .varint(1)
        .varint(1112);
    assert_eq!(
        parse_cb_container_set_slot(&w_mid.0, p::V1_21),
        Some((0, 36, Some(1112)))
    );
    let mut w_new = Writer::new();
    w_new
        .varint(0)
        .varint(1)
        .bytes(&36i16.to_be_bytes())
        .varint(0);
    assert_eq!(
        parse_cb_container_set_slot(&w_new.0, p::V1_21_9),
        Some((0, 36, None))
    );

    // Malformed fuzz bytes never panic.
    for proto in [p::V1_20_2, p::V1_20_5, p::V1_21_2, p::V1_21_9, p::V26_3] {
        for sample in [&[][..], &[0xFF][..], &[0x80; 16][..], &[0x00; 40][..]] {
            let _ = parse_sb_pong(sample);
            let _ = parse_sb_vehicle_move(sample, proto);
            let _ = parse_cb_vehicle_move(sample);
            let _ = parse_sb_use_item_hand(sample);
            let _ = parse_cb_container_set_slot(sample, proto);
        }
    }
}

#[test]
fn protocol_26_2_and_26_3_attributes_effects_and_packet_layouts() {
    // 1. Attribute registry IDs shifted on 776 (26.2) and 777 (26.3) due to 5 new attributes.
    for proto in [p::V26_2, p::V26_3] {
        let mut w = Writer::new();
        w.varint(42)
            .varint(8)
            .varint(13)
            .bytes(&4.5_f64.to_be_bytes())
            .varint(0)
            .varint(18)
            .bytes(&0.06_f64.to_be_bytes())
            .varint(0)
            .varint(19)
            .bytes(&0.5_f64.to_be_bytes())
            .varint(0)
            .varint(25)
            .bytes(&0.5_f64.to_be_bytes())
            .varint(0)
            .varint(26)
            .bytes(&0.2_f64.to_be_bytes())
            .varint(0)
            .varint(29)
            .bytes(&5.0_f64.to_be_bytes())
            .varint(0)
            .varint(33)
            .bytes(&1.25_f64.to_be_bytes())
            .varint(0)
            .varint(37)
            .bytes(&0.75_f64.to_be_bytes())
            .varint(0);
        assert_eq!(
            parse_cb_update_attributes(&w.0, proto),
            Some((
                42,
                vec![
                    (AttributeKind::EntityInteractionRange, 4.5),
                    (AttributeKind::Gravity, 0.06),
                    (AttributeKind::JumpStrength, 0.5),
                    (AttributeKind::MovementEfficiency, 0.5),
                    (AttributeKind::MovementSpeed, 0.2),
                    (AttributeKind::SafeFallDistance, 5.0),
                    (AttributeKind::StepHeight, 1.25),
                    (AttributeKind::WaterMovementEfficiency, 0.75),
                ]
            )),
            "proto {proto} attribute IDs must match 26.2/26.3 registries.json"
        );

        // Old 771..=775 entity_interaction_range ID (10) is now burning_time on 776+.
        let mut old_id = Writer::new();
        old_id
            .varint(42)
            .varint(1)
            .varint(10)
            .bytes(&5.0_f64.to_be_bytes())
            .varint(0);
        assert_eq!(
            parse_cb_update_attributes(&old_id.0, proto),
            Some((42, vec![]))
        );
    }

    // 2. Explosion packet on 26.3 (777): trailing `playSound` bool does not affect prefix knockback.
    let mut exp_kb = Writer::new();
    exp_kb
        .bytes(&10.0_f64.to_be_bytes())
        .bytes(&64.0_f64.to_be_bytes())
        .bytes(&(-5.0_f64).to_be_bytes())
        .bytes(&4.0_f32.to_be_bytes())
        .bytes(&12_i32.to_be_bytes())
        .bool(true)
        .bytes(&0.4_f64.to_be_bytes())
        .bytes(&0.9_f64.to_be_bytes())
        .bytes(&(-0.2_f64).to_be_bytes())
        .bytes(&[0u8, 0u8, 0u8, 1u8]); // dummy particle/sound/blockParticles + playSound=true
    assert_eq!(
        parse_cb_explosion(&exp_kb.0, p::V26_3),
        Some(Some((0.4, 0.9, -0.2)))
    );

    let mut exp_none = Writer::new();
    exp_none
        .bytes(&0.0_f64.to_be_bytes())
        .bytes(&64.0_f64.to_be_bytes())
        .bytes(&0.0_f64.to_be_bytes())
        .bytes(&2.0_f32.to_be_bytes())
        .bytes(&0_i32.to_be_bytes())
        .bool(false)
        .bytes(&[0u8, 0u8, 0u8, 0u8]); // trailing fields incl. playSound=false
    assert_eq!(parse_cb_explosion(&exp_none.0, p::V26_3), Some(None));

    // 3. Serverbound held_item_slot on 26.3: same 2-byte big-endian i16 layout.
    assert_eq!(
        packets::parse_sb_held_item_slot(&4i16.to_be_bytes()),
        Some(4)
    );

    // 4. Serverbound player_action digging normalization on 26.3 (CHANGE_DESTROY_DIRECTION at 1).
    let encode_status = |s: i32| {
        let mut w = Writer::new();
        w.varint(s);
        w.0
    };
    assert_eq!(
        parse_sb_player_action_dig_status(&encode_status(0), p::V26_2),
        Some(0)
    );
    assert_eq!(
        parse_sb_player_action_dig_status(&encode_status(1), p::V26_2),
        Some(1)
    );
    assert_eq!(
        parse_sb_player_action_dig_status(&encode_status(2), p::V26_2),
        Some(2)
    );
    assert_eq!(
        parse_sb_player_action_dig_status(&encode_status(0), p::V26_3),
        Some(0)
    );
    assert_eq!(
        parse_sb_player_action_dig_status(&encode_status(1), p::V26_3),
        Some(0)
    );
    assert_eq!(
        parse_sb_player_action_dig_status(&encode_status(2), p::V26_3),
        Some(1)
    );
    assert_eq!(
        parse_sb_player_action_dig_status(&encode_status(3), p::V26_3),
        Some(2)
    );
    assert_eq!(
        parse_sb_player_action_dig_status(&encode_status(8), p::V26_3),
        Some(7)
    );

    // Verify digging + CHANGE_DESTROY_DIRECTION on 26.3 keeps autoclicker suppressed while mining.
    let base = Instant::now();
    let cfg = AntiCheatConfig {
        enabled: true,
        autoclicker: true,
        max_cps: 15,
        ..Default::default()
    };
    let mut ac = AntiCheatState::new(base);
    ac.on_player_action(parse_sb_player_action_dig_status(&encode_status(0), p::V26_3).unwrap());
    ac.on_player_action(parse_sb_player_action_dig_status(&encode_status(1), p::V26_3).unwrap());
    assert!(ac.is_digging());
    for i in 0..40 {
        let ts = base + Duration::from_millis(i * 40);
        assert!(ac.on_swing(&cfg, ts).is_none());
    }
    ac.on_player_action(parse_sb_player_action_dig_status(&encode_status(3), p::V26_3).unwrap());
    assert!(!ac.is_digging());

    // 5. 26.3 (777) ClientboundMoveEntityPacket (VecDelta linear & stepped) and PositionSync (PositionPath).
    let mut rel_lin = Writer::new();
    rel_lin
        .varint(77)
        .varint(1) // onGround=true, stepCount=0 (Linear)
        .bytes(&2048_i16.to_be_bytes())
        .bytes(&0_i16.to_be_bytes())
        .bytes(&(-4096_i16).to_be_bytes());
    assert_eq!(
        parse_cb_entity_rel_move_for_protocol(&rel_lin.0, p::V26_3),
        Some((77, 0.5, 0.0, -1.0))
    );

    let mut rel_step = Writer::new();
    rel_step
        .varint(77)
        .varint((2 << 1) | 1) // stepCount=2, onGround=true
        .varint(1)
        .bytes(&1024_i16.to_be_bytes())
        .bytes(&2048_i16.to_be_bytes())
        .bytes(&(-512_i16).to_be_bytes())
        .varint(2)
        .bytes(&3072_i16.to_be_bytes())
        .bytes(&(-1024_i16).to_be_bytes())
        .bytes(&(-512_i16).to_be_bytes());
    assert_eq!(
        parse_cb_entity_rel_move_for_protocol(&rel_step.0, p::V26_3),
        Some((77, 1.0, 0.25, -0.25))
    );

    // Oversized step count rejected safely.
    let mut rel_huge = Writer::new();
    rel_huge.varint(77).varint(1000 << 1);
    assert_eq!(
        parse_cb_entity_rel_move_for_protocol(&rel_huge.0, p::V26_3),
        None
    );

    let mut sync_lin = Writer::new();
    sync_lin
        .varint(88)
        .varint(0) // PositionPath::Type::LINEAR
        .bytes(&1.5_f64.to_be_bytes())
        .bytes(&64.0_f64.to_be_bytes())
        .bytes(&(-2.25_f64).to_be_bytes())
        .bytes(&0.0_f32.to_be_bytes())
        .bytes(&0.0_f32.to_be_bytes())
        .bool(true);
    assert_eq!(
        parse_cb_entity_position_sync_for_protocol(&sync_lin.0, p::V26_3),
        Some((88, 1.5, 64.0, -2.25))
    );

    let mut sync_step = Writer::new();
    sync_step
        .varint(88)
        .varint(1) // PositionPath::Type::STEPPED
        .varint(2)
        .bytes(&1.0_f64.to_be_bytes())
        .bytes(&64.0_f64.to_be_bytes())
        .bytes(&2.0_f64.to_be_bytes())
        .varint(1)
        .bytes(&3.5_f64.to_be_bytes())
        .bytes(&65.25_f64.to_be_bytes())
        .bytes(&(-4.0_f64).to_be_bytes())
        .varint(2);
    assert_eq!(
        parse_cb_entity_position_sync_for_protocol(&sync_step.0, p::V26_3),
        Some((88, 3.5, 65.25, -4.0))
    );

    // Malformed / unknown PositionPath type returns None.
    let mut sync_bad = Writer::new();
    sync_bad.varint(88).varint(9);
    assert_eq!(
        parse_cb_entity_position_sync_for_protocol(&sync_bad.0, p::V26_3),
        None
    );

    // 6. packets.rs P776 and P777 spectator_action OptionalVarInt0 and swing_animation.
    let pp776 = crate::packets::play_packets(p::V26_2).unwrap();
    assert!(
        pp776
            .sb_entity
            .contains(&(0x3E, crate::packets::Layout::OptionalVarInt0))
    );
    let pp777 = crate::packets::play_packets(p::V26_3).unwrap();
    assert!(
        pp777
            .sb_entity
            .contains(&(0x3F, crate::packets::Layout::OptionalVarInt0))
    );
    assert!(
        pp777
            .cb_entity
            .contains(&(0x7B, crate::packets::Layout::VarInt0))
    );
}

#[test]
fn elytra_external_impulses_slot_tracking_vehicle_bubble_camel_and_mid_session_swallow() {
    use crate::anticheat::latency::TransactionEvent;
    use crate::anticheat::world::EnvFlags;

    let base = Instant::now();
    let cfg = AntiCheatConfig {
        enabled: true,
        elytra: true,
        vehicle: true,
        badpackets_slot: false,
        ..Default::default()
    };

    // 1. Held slot is still tracked for elytra fireworks even when badpackets_slot is disabled.
    let mut ac = AntiCheatState::new(base);
    let mut t = base + Duration::from_secs(6);
    assert!(ac.check_held_item_slot(&cfg, 3, t).is_none());
    ac.on_cb_set_slot(0, 39, Some(1272), p::V26_2); // slot 39 = hotbar slot 3 -> firework rocket on 776
    let tx_e = ac
        .queue_transaction(
            TransactionEvent::EntityMetadata(EntityMetadataFlags {
                entity_id: 1,
                shared_flags: Some(0x80),
                living_flags: None,
            }),
            t,
        )
        .unwrap();
    t += Duration::from_millis(50);
    ac.on_transaction_pong(&cfg, tx_e, t);
    ac.on_use_item(0, t); // main hand -> uses slot 3 which holds firework rocket!
    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((0.0, 100.0, 0.0)),
                rot: Some((0.0, -20.0)),
                on_ground: false,
            },
            &MoveEnv::unknown(),
            t,
        )
        .is_none()
    );
    t += Duration::from_millis(50);
    // Climbing smoothly while firework boosted must pass (proves slot 3 was tracked despite badpackets_slot=false).
    assert!(
        ac.check_move(
            &cfg,
            MovePacket {
                pos: Some((0.0, 101.2, 1.4)),
                rot: Some((0.0, -20.0)),
                on_ground: false,
            },
            &MoveEnv::unknown(),
            t,
        )
        .is_none()
    );

    // 2. Elytra after riptide / knockback / explosion / teleport resets energy baseline cleanly.
    let mut ac_e = AntiCheatState::new(base);
    let mut t = base + Duration::from_secs(6);
    let tx_g = ac_e
        .queue_transaction(
            TransactionEvent::EntityMetadata(EntityMetadataFlags {
                entity_id: 1,
                shared_flags: Some(0x80),
                living_flags: None,
            }),
            t,
        )
        .unwrap();
    t += Duration::from_millis(50);
    ac_e.on_transaction_pong(&cfg, tx_g, t);
    // Seed initial low-energy glide at y=100.
    let mut pos = (0.0, 100.0, 0.0);
    for _ in 0..3 {
        assert!(
            ac_e.check_move(
                &cfg,
                MovePacket {
                    pos: Some(pos),
                    rot: Some((0.0, 0.0)),
                    on_ground: false,
                },
                &MoveEnv::unknown(),
                t,
            )
            .is_none()
        );
        t += Duration::from_millis(50);
        pos.1 -= 0.1;
        pos.2 += 0.5;
    }
    // Wind-charge explosion while gliding launches player upward (+1.5/tick) without flagging.
    let tx_exp = ac_e
        .queue_transaction(
            TransactionEvent::Explosion {
                kx: 0.0,
                ky: 1.5,
                kz: 0.5,
            },
            t,
        )
        .unwrap();
    t += Duration::from_millis(50);
    ac_e.on_transaction_pong(&cfg, tx_exp, t);
    pos.1 += 1.4;
    pos.2 += 0.8;
    assert!(
        ac_e.check_move(
            &cfg,
            MovePacket {
                pos: Some(pos),
                rot: Some((0.0, -30.0)),
                on_ground: false,
            },
            &MoveEnv::unknown(),
            t,
        )
        .is_none(),
        "explosion impulse while gliding must not flag elytra energy gain"
    );

    // 3. Boat popping off a soul-sand bubble column into open air for 15 ticks must not flag boat-fly.
    let mut ac_b = AntiCheatState::new(base);
    let mut t = base + Duration::from_secs(6);
    ac_b.on_login(1, 0, t);
    ac_b.on_entity_spawn(50, 9, 0.5, 64.0, 0.5, 764, t); // 764 boat type = 9
    ac_b.on_set_passengers(50, &[1], t);
    let mut y = 64.0;
    let bubble_env = MoveEnv {
        old: EnvFlags {
            bubble_column: true,
            ..Default::default()
        },
        new: EnvFlags {
            bubble_column: true,
            ..Default::default()
        },
        below: EnvFlags {
            bubble_column: true,
            ..Default::default()
        },
        solid_below: Some(false),
        old_in_solid: false,
        new_in_solid: false,
        known: true,
    };
    let air_env = MoveEnv {
        old: EnvFlags::default(),
        new: EnvFlags::default(),
        below: EnvFlags::default(),
        solid_below: Some(false),
        old_in_solid: false,
        new_in_solid: false,
        known: true,
    };
    assert!(
        ac_b.check_vehicle_move(
            &cfg,
            VehicleMovePacket {
                x: 0.5,
                y,
                z: 0.5,
                yaw: 0.0,
                pitch: 0.0,
                on_ground: Some(false),
            },
            &bubble_env,
            764,
            t,
        )
        .is_none()
    );
    // Boat pops upward out of bubble column for 15 ticks in air -> protected by bubble_grace_ticks.
    for _ in 0..15 {
        t += Duration::from_millis(50);
        y += 0.08;
        assert!(
            ac_b.check_vehicle_move(
                &cfg,
                VehicleMovePacket {
                    x: 0.5,
                    y,
                    z: 0.5,
                    yaw: 0.0,
                    pitch: 0.0,
                    on_ground: Some(false),
                },
                &air_env,
                764,
                t,
            )
            .is_none(),
            "boat popping off soul-sand bubble column must not false-flag boat-fly"
        );
    }

    // 4. Camel standing on a solid ledge edge (0.80 blocks past block boundary) samples solid_below = Some(true).
    let ids774 = crate::versions::ids(774).unwrap();
    let chunk0 = crate::limbo::empty_chunk_packet(&ids774, 774, 0, 0, 24);
    let mut w = super::world::World::new(774);
    w.on_login(None, None);
    w.on_chunk_data(&chunk0.data);
    let packed_pos: i64 = (5i64 << 38) | (5i64 << 12) | 63i64; // packed (5, 63, 5)
    let mut bc = Writer::new();
    bc.bytes(&packed_pos.to_be_bytes()).varint(1); // stone
    w.on_block_change(&bc.0);
    let camel_env = MoveEnv::sample_vehicle(&w, None, (6.80, 64.0, 5.5));
    assert!(camel_env.known);
    assert_eq!(camel_env.solid_below, Some(true));

    // 5. Mid-session proxy ping / setback swallow state helpers.
    let mut ac_sw = AntiCheatState::new(base);
    assert!(!ac_sw.has_sent_proxy_pings());
    assert!(!ac_sw.has_pending_setbacks());
    let tx = ac_sw
        .queue_transaction(
            TransactionEvent::Abilities {
                flying_allowed: false,
            },
            base,
        )
        .unwrap();
    assert!(ac_sw.has_sent_proxy_pings());
    let sb_cfg = AntiCheatConfig {
        enabled: true,
        setback: true,
        ..Default::default()
    };
    assert!(
        ac_sw
            .on_transaction_pong(&sb_cfg, tx, base + Duration::from_millis(20))
            .is_none()
    );
    let t_sb = base + Duration::from_secs(6);
    assert!(
        ac_sw
            .check_move(
                &sb_cfg,
                MovePacket {
                    pos: Some((0.0, 64.0, 0.0)),
                    rot: Some((0.0, 0.0)),
                    on_ground: true,
                },
                &MoveEnv::unknown(),
                t_sb,
            )
            .is_none()
    );
    let v = ac_sw
        .check_move(
            &sb_cfg,
            MovePacket {
                pos: Some((50.0, 64.0, 0.0)),
                rot: Some((0.0, 0.0)),
                on_ground: true,
            },
            &MoveEnv::unknown(),
            t_sb + Duration::from_millis(50),
        )
        .expect("50-block teleport must flag clicktp with setback");
    let sb = v.setback.expect("setback expected").teleport_id;
    assert!(ac_sw.has_pending_setbacks());
    assert!(!ac_sw.try_absorb_setback_confirm(sb + 1));
    assert!(ac_sw.try_absorb_setback_confirm(sb));
    assert!(!ac_sw.has_pending_setbacks());
}
