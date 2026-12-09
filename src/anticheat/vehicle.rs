//! Vehicle movement checks (`vehicle`) for boats and rideable ground mounts.
//!
//! Tracks the ridden vehicle's entity type from `play_cb_spawn_entity` and checks
//! serverbound `play_sb_vehicle_move` packets for speed hacks and boat/mount fly.
//! Minecarts and unknown/flying mounts (e.g. happy ghasts, nautiluses) are skipped.

use std::time::Instant;

use super::{
    AntiCheatConfig, AntiCheatState, MAX_COORD, MoveEnv, VehicleMovePacket, VehicleSetback,
    Violation,
};

/// Generous horizontal speed limit for boats when block environment is unknown or on ice (blue ice ~3.64 b/tick).
const BOAT_ICE_OR_UNKNOWN_SPEED: f64 = 4.5;
/// Generous horizontal speed limit for boats off ice (water ~0.40 b/tick, flowing water ~0.65).
const BOAT_WATER_SPEED: f64 = 0.85;
/// Ticks of sliding grace after a boat leaves ice onto water/land.
const BOAT_ICE_GRACE_TICKS: u8 = 25;
/// Ticks of upward-launch grace after a vehicle leaves a soul-sand bubble column.
const VEHICLE_BUBBLE_GRACE_TICKS: u8 = 25;
/// Ticks of upward-bounce grace after a vehicle touches slime/honey/special blocks.
const VEHICLE_SPECIAL_GRACE_TICKS: u8 = 15;
/// Consecutive open-air rising/hovering ticks required to flag boat-fly (`> 10` ticks).
const BOAT_FLY_TICKS: u32 = 11;
/// Consecutive non-decelerating open-air hover/climb ticks required to flag mount-fly.
const MOUNT_FLY_TICKS: u32 = 13;

/// Rideable vehicle category checked by the `vehicle` check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VehicleKind {
    Boat,
    Horse,
    DonkeyMule,
    Camel,
    Llama,
    Pig,
    Strider,
}

impl VehicleKind {
    /// Generous horizontal speed ceiling (blocks/tick) for ground/lava mounts.
    pub const fn max_mount_speed(self) -> f64 {
        match self {
            Self::Boat => BOAT_WATER_SPEED,
            Self::Horse => 1.2,
            Self::DonkeyMule => 1.0,
            Self::Camel => 1.5, // accommodates camel dash (~1.3 b/tick)
            Self::Llama => 0.85,
            Self::Pig => 0.85,
            Self::Strider => 0.90,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Boat => "boat",
            Self::Horse => "horse",
            Self::DonkeyMule => "donkey/mule",
            Self::Camel => "camel",
            Self::Llama => "llama",
            Self::Pig => "pig",
            Self::Strider => "strider",
        }
    }
}

/// Maps `(protocol, entity_type_id)` from `play_cb_spawn_entity` to a checked [`VehicleKind`].
///
/// Returns `None` for minecarts, flying/aquatic mounts (e.g. happy ghast, nautilus), and unknown types.
pub fn classify_vehicle(protocol: i32, entity_type: i32) -> Option<VehicleKind> {
    match protocol {
        764 => match entity_type {
            9 | 13 => Some(VehicleKind::Boat),
            10 => Some(VehicleKind::Camel),
            21 | 66 => Some(VehicleKind::DonkeyMule),
            49 | 87 | 119 => Some(VehicleKind::Horse),
            60 | 103 => Some(VehicleKind::Llama),
            72 => Some(VehicleKind::Pig),
            98 => Some(VehicleKind::Strider),
            _ => None,
        },
        765 => match entity_type {
            9 | 14 => Some(VehicleKind::Boat),
            11 => Some(VehicleKind::Camel),
            22 | 67 => Some(VehicleKind::DonkeyMule),
            50 | 88 | 121 => Some(VehicleKind::Horse),
            61 | 104 => Some(VehicleKind::Llama),
            73 => Some(VehicleKind::Pig),
            99 => Some(VehicleKind::Strider),
            _ => None,
        },
        766 | 767 => match entity_type {
            10 | 17 => Some(VehicleKind::Boat),
            14 => Some(VehicleKind::Camel),
            25 | 71 => Some(VehicleKind::DonkeyMule),
            53 | 92 | 125 => Some(VehicleKind::Horse),
            65 | 108 => Some(VehicleKind::Llama),
            77 => Some(VehicleKind::Pig),
            103 => Some(VehicleKind::Strider),
            _ => None,
        },
        768 => match entity_type {
            0 | 1 | 8 | 9 | 12 | 13 | 22 | 23 | 32 | 33 | 72 | 73 | 79 | 80 | 85 | 86 | 90 | 91
            | 119 | 120 => Some(VehicleKind::Boat),
            19 => Some(VehicleKind::Camel),
            35 | 84 => Some(VehicleKind::DonkeyMule),
            64 | 110 | 145 => Some(VehicleKind::Horse),
            76 | 128 => Some(VehicleKind::Llama),
            95 => Some(VehicleKind::Pig),
            123 => Some(VehicleKind::Strider),
            _ => None,
        },
        769 => match entity_type {
            0 | 1 | 8 | 9 | 12 | 13 | 22 | 23 | 31 | 32 | 71 | 72 | 78 | 79 | 84 | 85 | 89 | 90
            | 118 | 119 => Some(VehicleKind::Boat),
            19 => Some(VehicleKind::Camel),
            34 | 83 => Some(VehicleKind::DonkeyMule),
            63 | 109 | 144 => Some(VehicleKind::Horse),
            75 | 127 => Some(VehicleKind::Llama),
            94 => Some(VehicleKind::Pig),
            122 => Some(VehicleKind::Strider),
            _ => None,
        },
        770 => match entity_type {
            0 | 1 | 8 | 9 | 12 | 13 | 22 | 23 | 31 | 32 | 71 | 72 | 78 | 79 | 84 | 85 | 89 | 90
            | 119 | 120 => Some(VehicleKind::Boat),
            19 => Some(VehicleKind::Camel),
            34 | 83 => Some(VehicleKind::DonkeyMule),
            63 | 110 | 145 => Some(VehicleKind::Horse),
            75 | 128 => Some(VehicleKind::Llama),
            94 => Some(VehicleKind::Pig),
            123 => Some(VehicleKind::Strider),
            _ => None,
        },
        771 | 772 => match entity_type {
            0 | 1 | 8 | 9 | 12 | 13 | 22 | 23 | 31 | 32 | 72 | 73 | 79 | 80 | 85 | 86 | 90 | 91
            | 120 | 121 => Some(VehicleKind::Boat),
            19 => Some(VehicleKind::Camel),
            34 | 84 => Some(VehicleKind::DonkeyMule),
            64 | 111 | 146 => Some(VehicleKind::Horse),
            76 | 129 => Some(VehicleKind::Llama),
            95 => Some(VehicleKind::Pig),
            124 => Some(VehicleKind::Strider),
            _ => None,
        },
        773 => match entity_type {
            0 | 1 | 8 | 9 | 12 | 13 | 22 | 23 | 32 | 33 | 73 | 74 | 80 | 81 | 87 | 88 | 92 | 93
            | 122 | 123 => Some(VehicleKind::Boat),
            19 => Some(VehicleKind::Camel),
            35 | 86 => Some(VehicleKind::DonkeyMule),
            65 | 113 | 148 => Some(VehicleKind::Horse),
            77 | 131 => Some(VehicleKind::Llama),
            97 => Some(VehicleKind::Pig),
            126 => Some(VehicleKind::Strider),
            _ => None,
        },
        774 | 775 => match entity_type {
            0 | 1 | 8 | 9 | 12 | 13 | 23 | 24 | 33 | 34 | 74 | 75 | 81 | 82 | 89 | 90 | 94 | 95
            | 125 | 126 => Some(VehicleKind::Boat),
            19 | 20 => Some(VehicleKind::Camel),
            36 | 87 => Some(VehicleKind::DonkeyMule),
            66 | 116 | 151 => Some(VehicleKind::Horse),
            78 | 134 => Some(VehicleKind::Llama),
            100 => Some(VehicleKind::Pig),
            129 => Some(VehicleKind::Strider),
            _ => None,
        },
        776 => match entity_type {
            0 | 1 | 8 | 9 | 12 | 13 | 23 | 24 | 33 | 34 | 74 | 75 | 81 | 82 | 89 | 90 | 94 | 95
            | 125 | 126 => Some(VehicleKind::Boat),
            19 | 20 => Some(VehicleKind::Camel),
            36 | 87 => Some(VehicleKind::DonkeyMule),
            66 | 116 | 152 => Some(VehicleKind::Horse),
            78 | 135 => Some(VehicleKind::Llama),
            100 => Some(VehicleKind::Pig),
            129 => Some(VehicleKind::Strider),
            _ => None,
        },
        777 => match entity_type {
            0 | 1 | 8 | 9 | 12 | 13 | 23 | 24 | 34 | 35 | 75 | 76 | 82 | 83 | 90 | 91 | 95 | 96
            | 106 | 107 | 128 | 129 => Some(VehicleKind::Boat),
            19 | 20 => Some(VehicleKind::Camel),
            37 | 88 => Some(VehicleKind::DonkeyMule),
            67 | 119 | 155 => Some(VehicleKind::Horse),
            79 | 138 => Some(VehicleKind::Llama),
            101 => Some(VehicleKind::Pig),
            132 => Some(VehicleKind::Strider),
            _ => None,
        },
        _ => None,
    }
}

/// Per-session vehicle movement tracking state.
pub(crate) struct VehicleState {
    pub(crate) last_pos: Option<(f64, f64, f64)>,
    pub(crate) last_valid_pos: Option<(f64, f64, f64)>,
    pub(crate) last_rot: (f32, f32),
    prev_dy: f64,
    speed_ticks: u32,
    hover_ticks: u32,
    ice_grace_ticks: u8,
    bubble_grace_ticks: u8,
    special_grace_ticks: u8,
}

impl VehicleState {
    pub(crate) fn new() -> Self {
        Self {
            last_pos: None,
            last_valid_pos: None,
            last_rot: (0.0, 0.0),
            prev_dy: 0.0,
            speed_ticks: 0,
            hover_ticks: 0,
            ice_grace_ticks: 0,
            bubble_grace_ticks: 0,
            special_grace_ticks: 0,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.last_pos = None;
        self.last_valid_pos = None;
        self.prev_dy = 0.0;
        self.speed_ticks = 0;
        self.hover_ticks = 0;
        self.ice_grace_ticks = 0;
        self.bubble_grace_ticks = 0;
        self.special_grace_ticks = 0;
    }

    pub(crate) fn on_mount(&mut self, initial_pos: Option<(f64, f64, f64)>) {
        self.reset();
        self.last_pos = initial_pos;
        self.last_valid_pos = initial_pos;
    }

    pub(crate) fn on_server_move(&mut self, x: f64, y: f64, z: f64) {
        if x.is_finite() && y.is_finite() && z.is_finite() {
            self.last_pos = Some((x, y, z));
            self.last_valid_pos = Some((x, y, z));
        } else {
            self.last_pos = None;
            self.last_valid_pos = None;
        }
        self.prev_dy = 0.0;
        self.speed_ticks = 0;
        self.hover_ticks = 0;
    }
}

impl AntiCheatState {
    /// Last observed vehicle position (used to sample world environment around a vehicle move).
    pub fn last_vehicle_pos(&self) -> Option<(f64, f64, f64)> {
        self.vehicle.last_pos
    }

    /// Updates tracked vehicle position from a server correction (`play_cb_vehicle_move`).
    pub fn on_cb_vehicle_move(&mut self, x: f64, y: f64, z: f64) {
        self.vehicle.on_server_move(x, y, z);
    }

    /// Evaluates a serverbound `play_sb_vehicle_move` packet.
    ///
    /// Returns `Some(Violation)` with `vehicle_setback` populated when `cfg.setback` is enabled
    /// and the vehicle violated speed or hover/fly limits.
    pub fn check_vehicle_move(
        &mut self,
        cfg: &AntiCheatConfig,
        mv: VehicleMovePacket,
        env: &MoveEnv,
        protocol: i32,
        now: Instant,
    ) -> Option<Violation> {
        self.decay_vl(cfg, now);
        if let Some(v) = self.check_transaction_timeouts(cfg, now) {
            return Some(v);
        }

        // 1. Bad packets validation on vehicle coordinates/rotation.
        if cfg.bad_packets {
            if !mv.x.is_finite() || !mv.y.is_finite() || !mv.z.is_finite() {
                return Some(self.flag(
                    cfg,
                    "bad_packets",
                    format!("non-finite vehicle position ({}, {}, {})", mv.x, mv.y, mv.z),
                    5,
                ));
            }
            if mv.x.abs() > MAX_COORD || mv.y.abs() > MAX_COORD || mv.z.abs() > MAX_COORD {
                return Some(self.flag(
                    cfg,
                    "bad_packets",
                    format!(
                        "out-of-bounds vehicle position ({:.1}, {:.1}, {:.1})",
                        mv.x, mv.y, mv.z
                    ),
                    5,
                ));
            }
            if !mv.yaw.is_finite() || !mv.pitch.is_finite() {
                return Some(self.flag(
                    cfg,
                    "bad_packets",
                    format!(
                        "non-finite vehicle rotation (yaw={}, pitch={})",
                        mv.yaw, mv.pitch
                    ),
                    5,
                ));
            }
        }

        if mv.yaw.is_finite() && mv.pitch.is_finite() {
            self.vehicle.last_rot = (mv.yaw, mv.pitch);
        }

        let union = self
            .latency
            .pending_union(self.elytra_gliding, self.riptide_active);
        let skip = !cfg.vehicle
            || self.is_exempt("vehicle", now)
            || self.is_exempt_flight()
            || union.flying_allowed
            || self.in_grace(now)
            || union.movement_grace
            || union.vehicle_transition
            || union.vehicle_server_move;

        let kind = self
            .vehicle_id
            .and_then(|vid| self.entities.get(&vid))
            .and_then(|track| track.entity_type)
            .and_then(|etype| classify_vehicle(protocol, etype));

        let Some(kind) = kind else {
            // Minecart, flying/aquatic mount, not mounted, or unknown entity type -> skip.
            self.vehicle.last_pos = Some((mv.x, mv.y, mv.z));
            self.vehicle.last_valid_pos = Some((mv.x, mv.y, mv.z));
            self.vehicle.prev_dy = 0.0;
            self.vehicle.speed_ticks = 0;
            self.vehicle.hover_ticks = 0;
            return None;
        };

        if skip {
            self.vehicle.last_pos = Some((mv.x, mv.y, mv.z));
            self.vehicle.last_valid_pos = Some((mv.x, mv.y, mv.z));
            self.vehicle.prev_dy = 0.0;
            self.vehicle.speed_ticks = 0;
            self.vehicle.hover_ticks = 0;
            return None;
        }

        let Some((px, py, pz)) = self.vehicle.last_pos else {
            self.vehicle.last_pos = Some((mv.x, mv.y, mv.z));
            self.vehicle.last_valid_pos = Some((mv.x, mv.y, mv.z));
            self.vehicle.prev_dy = 0.0;
            return None;
        };

        let dx = mv.x - px;
        let dy = mv.y - py;
        let dz = mv.z - pz;
        let horiz = (dx * dx + dz * dz).sqrt();
        let prev_dy = self.vehicle.prev_dy;

        self.vehicle.last_pos = Some((mv.x, mv.y, mv.z));
        self.vehicle.prev_dy = dy;

        let ice_nearby = env.known && (env.below.ice || env.old.ice || env.new.ice);
        if ice_nearby {
            self.vehicle.ice_grace_ticks = BOAT_ICE_GRACE_TICKS;
        } else {
            self.vehicle.ice_grace_ticks = self.vehicle.ice_grace_ticks.saturating_sub(1);
        }
        let on_ice = ice_nearby || self.vehicle.ice_grace_ticks > 0;

        let in_bubble = env.known
            && (env.old.bubble_column || env.new.bubble_column || env.below.bubble_column);
        if in_bubble {
            self.vehicle.bubble_grace_ticks = VEHICLE_BUBBLE_GRACE_TICKS;
        } else {
            self.vehicle.bubble_grace_ticks = self.vehicle.bubble_grace_ticks.saturating_sub(1);
        }
        let in_water_or_bubble = (env.known && (env.old.water || env.new.water || env.below.water))
            || in_bubble
            || self.vehicle.bubble_grace_ticks > 0;
        let in_lava = env.known && (env.old.lava || env.new.lava || env.below.lava);
        let touching_special = env.known
            && (env.old.slime
                || env.new.slime
                || env.below.slime
                || env.old.honey
                || env.new.honey
                || env.below.honey
                || env.old.cobweb
                || env.new.cobweb
                || env.old.climbable
                || env.new.climbable);
        if touching_special {
            self.vehicle.special_grace_ticks = VEHICLE_SPECIAL_GRACE_TICKS;
        } else {
            self.vehicle.special_grace_ticks = self.vehicle.special_grace_ticks.saturating_sub(1);
        }
        let on_special = touching_special || self.vehicle.special_grace_ticks > 0;

        match kind {
            VehicleKind::Boat => {
                // 1. Horizontal speed check.
                let speed_limit = if !env.known || on_ice {
                    BOAT_ICE_OR_UNKNOWN_SPEED
                } else {
                    BOAT_WATER_SPEED
                };
                if horiz > speed_limit * 1.5 || horiz > BOAT_ICE_OR_UNKNOWN_SPEED {
                    return Some(self.flag_vehicle(
                        cfg,
                        format!("boat speed horiz={horiz:.2} max={speed_limit:.2}"),
                        2,
                        (px, py, pz),
                    ));
                }
                if horiz > speed_limit {
                    self.vehicle.speed_ticks = self.vehicle.speed_ticks.saturating_add(1);
                    if self.vehicle.speed_ticks >= 3 {
                        let ticks = self.vehicle.speed_ticks;
                        self.vehicle.speed_ticks = 0;
                        return Some(self.flag_vehicle(
                            cfg,
                            format!(
                                "boat sustained speed horiz={horiz:.2} max={speed_limit:.2} ticks={ticks}"
                            ),
                            2,
                            (px, py, pz),
                        ));
                    }
                } else {
                    self.vehicle.speed_ticks = self.vehicle.speed_ticks.saturating_sub(1);
                }

                // 2. Boat-fly check (requires known world environment).
                if env.known && !in_water_or_bubble && !on_special && env.solid_below == Some(false)
                {
                    let rising_or_hovering = dy > -0.03 || (dy > prev_dy + 0.02 && dy > -0.15);
                    if rising_or_hovering {
                        self.vehicle.hover_ticks = self.vehicle.hover_ticks.saturating_add(1);
                        if self.vehicle.hover_ticks >= BOAT_FLY_TICKS {
                            let ticks = self.vehicle.hover_ticks;
                            self.vehicle.hover_ticks = 0;
                            return Some(self.flag_vehicle(
                                cfg,
                                format!("boat-fly dy={dy:.3} air_ticks={ticks}"),
                                2,
                                (px, py, pz),
                            ));
                        }
                    } else {
                        self.vehicle.hover_ticks = 0;
                    }
                } else {
                    self.vehicle.hover_ticks = 0;
                }
            }
            mount => {
                // 1. Horizontal speed check by mount type.
                let mut speed_limit = mount.max_mount_speed();
                if on_ice {
                    speed_limit = speed_limit.max(1.8);
                }
                if horiz > speed_limit * 1.5 {
                    return Some(self.flag_vehicle(
                        cfg,
                        format!(
                            "{} speed horiz={horiz:.2} max={speed_limit:.2}",
                            mount.label()
                        ),
                        2,
                        (px, py, pz),
                    ));
                }
                if horiz > speed_limit {
                    self.vehicle.speed_ticks = self.vehicle.speed_ticks.saturating_add(1);
                    if self.vehicle.speed_ticks >= 3 {
                        let ticks = self.vehicle.speed_ticks;
                        self.vehicle.speed_ticks = 0;
                        return Some(self.flag_vehicle(
                            cfg,
                            format!(
                                "{} sustained speed horiz={horiz:.2} max={speed_limit:.2} ticks={ticks}",
                                mount.label()
                            ),
                            2,
                            (px, py, pz),
                        ));
                    }
                } else {
                    self.vehicle.speed_ticks = self.vehicle.speed_ticks.saturating_sub(1);
                }

                // 2. Mount hover/fly check (allows vanilla horse/camel jump arcs that decelerate under gravity).
                let in_air = if env.known {
                    env.solid_below == Some(false) && !in_water_or_bubble && !in_lava && !on_special
                } else {
                    mv.on_ground == Some(false)
                };
                if in_air {
                    let predicted_dy = (prev_dy - 0.08) * 0.98;
                    let non_decelerating = dy > -0.05 && dy > predicted_dy + 0.06;
                    if non_decelerating {
                        self.vehicle.hover_ticks = self.vehicle.hover_ticks.saturating_add(1);
                        if self.vehicle.hover_ticks >= MOUNT_FLY_TICKS {
                            let ticks = self.vehicle.hover_ticks;
                            self.vehicle.hover_ticks = 0;
                            return Some(self.flag_vehicle(
                                cfg,
                                format!(
                                    "{} hover/fly dy={dy:.3} pred={predicted_dy:.3} ticks={ticks}",
                                    mount.label()
                                ),
                                2,
                                (px, py, pz),
                            ));
                        }
                    } else {
                        self.vehicle.hover_ticks = 0;
                    }
                } else {
                    self.vehicle.hover_ticks = 0;
                }
            }
        }

        if self.vehicle.speed_ticks == 0 && self.vehicle.hover_ticks == 0 {
            self.vehicle.last_valid_pos = Some((mv.x, mv.y, mv.z));
        }

        None
    }

    fn flag_vehicle(
        &mut self,
        cfg: &AntiCheatConfig,
        detail: String,
        add_vl: u32,
        fallback_pos: (f64, f64, f64),
    ) -> Violation {
        let mut v = self.flag(cfg, "vehicle", detail, add_vl);
        if cfg.setback && !v.exempt && !v.should_kick && v.vl >= cfg.check_vl_setback("vehicle") {
            let (x, y, z) = self.vehicle.last_valid_pos.unwrap_or(fallback_pos);
            v.prev_vehicle_pos = self.vehicle.last_pos;
            self.vehicle.last_pos = Some((x, y, z));
            self.vehicle.prev_dy = 0.0;
            self.vehicle.speed_ticks = 0;
            self.vehicle.hover_ticks = 0;
            v.vehicle_setback = Some(VehicleSetback {
                x,
                y,
                z,
                yaw: self.vehicle.last_rot.0,
                pitch: self.vehicle.last_rot.1,
            });
        }
        v
    }
}
