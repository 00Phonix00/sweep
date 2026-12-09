//! Grim-style play `ping`/`pong` transaction tracking for exact latency compensation.
//!
//! When the proxy forwards a backend packet that modifies a player's movement or combat
//! physics, it queues the state change and injects a clientbound Play `ping` carrying an ID
//! from Sweep's reserved negative range (`[TX_ID_MIN, TX_ID_MAX]`). While the transaction is
//! pending, checks apply the lenient union of old and new physics; once the matching `pong`
//! arrives, the exact state change is applied and the measured transaction RTT is updated.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::{AttributeKind, EntityMetadataFlags, ServerPosition, effect_id};

/// Start of Sweep's reserved play `ping`/`pong` transaction ID range (deeply negative so it
/// never collides with vanilla or backend plugin ping IDs).
pub const TX_ID_MIN: i32 = i32::MIN + 0x1000;
/// Inclusive end of Sweep's reserved play `ping`/`pong` transaction ID range.
pub const TX_ID_MAX: i32 = i32::MIN + 0x0100_0FFF;
/// Maximum simultaneous unacknowledged transactions per player before falling back to time grace.
pub const MAX_PENDING_TRANSACTIONS: usize = 256;
/// Timeout after which an unanswered transaction falls back to time-based grace and flags once.
pub const TRANSACTION_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a client may leave proxy transactions unanswered before `bad_packets` flags it.
/// Much longer than [`TRANSACTION_TIMEOUT`]: vanilla answers pings on its main thread, so a
/// client frozen by chunk loading or a GC pause legitimately stops answering for a few seconds.
pub const TRANSACTION_FLAG_AFTER: Duration = Duration::from_secs(30);

/// Returns `true` if `id` belongs to Sweep's proxy-reserved transaction ID range.
#[inline]
pub const fn is_proxy_transaction_id(id: i32) -> bool {
    id >= TX_ID_MIN && id <= TX_ID_MAX
}

/// Backend physics state change awaiting client `pong` acknowledgement.
#[derive(Debug, Clone)]
pub enum TransactionEvent {
    Velocity {
        vx: f64,
        vy: f64,
        vz: f64,
    },
    VelocityUntyped,
    Explosion {
        kx: f64,
        ky: f64,
        kz: f64,
    },
    EntityEffect {
        effect_id: i32,
        amplifier: u8,
        duration_ticks: i32,
    },
    RemoveEntityEffect {
        effect_id: i32,
    },
    UpdateAttributes(Vec<(AttributeKind, f64)>),
    Abilities {
        flying_allowed: bool,
    },
    Gamemode {
        gamemode: u8,
    },
    EntityMetadata(EntityMetadataFlags),
    SetPassengers {
        vehicle_id: i32,
        passengers: Vec<i32>,
    },
    VehicleRemoved {
        entity_ids: Vec<i32>,
    },
    Respawn {
        gamemode: Option<u8>,
    },
    ServerPosition {
        pos: ServerPosition,
        teleport_id: Option<i32>,
    },
    VehicleServerMove {
        x: f64,
        y: f64,
        z: f64,
    },
    /// Periodic clock-sync ping with no physics change: its reply anchors the timer check's
    /// client clock (see [`TransactionTracker::acked_sent_at`]).
    Clock,
}

/// One in-flight proxy transaction awaiting its matching client `pong`.
#[derive(Debug, Clone)]
pub struct PendingTransaction {
    pub id: i32,
    pub sent_at: Instant,
    pub event: TransactionEvent,
}

/// Lenient union of pending (unacknowledged) physics changes.
///
/// While a transaction is in flight, the client may be running either the old physics state
/// or the new physics state; movement checks accept both via this union.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PendingPhysicsUnion {
    /// Pending knockback, explosion, teleport, or respawn.
    pub movement_grace: bool,
    /// Pending flight allowance (`abilities` or creative/spectator `gamemode`).
    pub flying_allowed: bool,
    /// Pending levitation or slow-falling effect grant.
    pub vertical_effect: bool,
    /// Pending elytra flag change or active glide.
    pub elytra_transition: bool,
    /// Pending riptide flag change or active riptide.
    pub riptide_transition: bool,
    /// Pending swimming flag enabled.
    pub swimming: bool,
    /// Pending vehicle mount or dismount.
    pub vehicle_transition: bool,
    /// Pending server vehicle position correction.
    pub vehicle_server_move: bool,
    /// Highest pending `SPEED` effect level (1-based).
    pub max_speed_lvl: u32,
    /// Highest pending `JUMP_BOOST` effect level (1-based).
    pub max_jump_lvl: u32,
    /// Pending `DOLPHINS_GRACE` effect grant.
    pub dolphins_grace: bool,
    /// Highest pending `MovementSpeed` attribute.
    pub max_attr_movement_speed: Option<f64>,
    /// Highest pending `JumpStrength` attribute.
    pub max_attr_jump_strength: Option<f64>,
    /// Lowest pending `Gravity` attribute (lower gravity is more permissive).
    pub min_attr_gravity: Option<f64>,
    /// Highest pending `StepHeight` attribute.
    pub max_attr_step_height: Option<f64>,
    /// Highest pending `WaterMovementEfficiency` attribute.
    pub max_attr_water_efficiency: Option<f64>,
    /// Highest pending `EntityInteractionRange` attribute.
    pub max_attr_interaction_range: Option<f64>,
    /// Highest pending `BlockInteractionRange` attribute.
    pub max_attr_block_interaction_range: Option<f64>,
    /// Highest pending `BlockBreakSpeed` attribute.
    pub max_attr_block_break_speed: Option<f64>,
    /// Highest pending `MiningEfficiency` attribute.
    pub max_attr_mining_efficiency: Option<f64>,
    /// Highest pending `HASTE` effect level (1-based).
    pub max_haste_lvl: u32,
    /// Pending creative gamemode (`1`) change.
    pub pending_creative: bool,
    /// Pending spectator gamemode (`3`) change.
    pub pending_spectator: bool,
}

/// Per-session transaction latency tracker.
pub(crate) struct TransactionTracker {
    next_id: i32,
    pending: VecDeque<PendingTransaction>,
    last_rtt: Option<Duration>,
    /// True after a 5-second transaction timeout until a subsequent proxy `pong` arrives.
    fallback_mode: bool,
    /// Ensures `bad_packets` "no transaction reply" is flagged at most once per session/switch.
    timeout_flagged: bool,
    /// True once at least one transaction has been queued in this session (distinguishes live
    /// transaction sessions from legacy direct-call unit tests).
    ever_used: bool,
    /// Proxy send time of the most recently acknowledged transaction: the client had not yet
    /// processed that ping before this instant, so every later movement packet was produced
    /// after it. Anchors the timer check's client clock independently of network jitter.
    last_acked_sent_at: Option<Instant>,
    /// Proxy send time of the most recently queued transaction (rate-limits clock pings).
    last_queued_at: Option<Instant>,
    /// Send time of the oldest unanswered transaction when fallback mode began.
    fallback_since: Option<Instant>,
    /// IDs and send times of transactions dropped by the 5-second timeout: a late pong for one
    /// still anchors the timer clock (a network freeze delivers them late, in order).
    expired: VecDeque<(i32, Instant)>,
}

impl TransactionTracker {
    pub(crate) fn new() -> Self {
        Self {
            next_id: TX_ID_MIN,
            pending: VecDeque::with_capacity(8),
            last_rtt: None,
            fallback_mode: false,
            timeout_flagged: false,
            ever_used: false,
            last_acked_sent_at: None,
            last_queued_at: None,
            fallback_since: None,
            expired: VecDeque::new(),
        }
    }

    /// Clears all pending transactions when entering Configuration or switching servers.
    ///
    /// Keeps `next_id` advancing monotonically so late pongs from before reconfig cannot
    /// collide with fresh transactions on the new server.
    pub(crate) fn on_config_start(&mut self) {
        self.pending.clear();
        self.fallback_mode = false;
        self.timeout_flagged = false;
        self.last_acked_sent_at = None;
        self.last_queued_at = None;
        self.fallback_since = None;
        self.expired.clear();
    }

    /// Proxy send time of the most recently acknowledged transaction (`None` before the first
    /// reply in this session or since the last configuration phase).
    pub(crate) fn acked_sent_at(&self) -> Option<Instant> {
        self.last_acked_sent_at
    }

    /// Whether a periodic clock-sync ping should be queued now: transaction mode is usable,
    /// few transactions are in flight, and none was queued in the last `interval`.
    pub(crate) fn wants_clock_ping(&self, now: Instant, interval: Duration) -> bool {
        !self.fallback_mode
            && self.pending.len() < MAX_PENDING_TRANSACTIONS / 8
            && self
                .last_queued_at
                .is_none_or(|t| now.saturating_duration_since(t) >= interval)
    }

    /// Returns the most recently measured transaction round-trip time, if available.
    pub(crate) fn rtt(&self) -> Option<Duration> {
        self.last_rtt
    }

    /// Returns the measured transaction RTT in milliseconds, clamped to `u32::MAX - 1`.
    pub(crate) fn rtt_ms(&self) -> Option<u32> {
        self.last_rtt
            .map(|d| d.as_millis().min(u128::from(u32::MAX - 1)) as u32)
    }

    /// Number of currently unacknowledged proxy transactions.
    pub(crate) fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Whether the tracker is currently in time-based fallback mode due to unanswered pings.
    pub(crate) fn is_fallback(&self) -> bool {
        self.fallback_mode
    }

    pub(crate) fn ever_used(&self) -> bool {
        self.ever_used
    }

    /// Whether transaction mode is active (used and not currently in fallback mode).
    pub(crate) fn is_active(&self) -> bool {
        self.ever_used && !self.fallback_mode
    }

    fn alloc_id(&mut self) -> i32 {
        let id = self.next_id;
        self.next_id = if self.next_id >= TX_ID_MAX {
            TX_ID_MIN
        } else {
            self.next_id + 1
        };
        id
    }

    /// Queues `event` behind a fresh proxy transaction ID, returning `Some(id)` to send as
    /// `play_cb_ping`. Returns `None` if in fallback mode or if the pending queue is full
    /// (`MAX_PENDING_TRANSACTIONS`), in which case the caller should apply the event with
    /// fallback time-based grace.
    pub(crate) fn queue(&mut self, event: TransactionEvent, now: Instant) -> Option<i32> {
        self.ever_used = true;
        if self.fallback_mode || self.pending.len() >= MAX_PENDING_TRANSACTIONS {
            return None;
        }
        let id = self.alloc_id();
        self.last_queued_at = Some(now);
        self.pending.push_back(PendingTransaction {
            id,
            sent_at: now,
            event,
        });
        Some(id)
    }

    /// Processes a client `play_sb_pong` for a proxy transaction ID.
    ///
    /// Drains and returns all pending events up through the matching ID in FIFO order,
    /// updates the measured RTT, and exits fallback mode if previously active.
    pub(crate) fn on_pong(&mut self, tx_id: i32, now: Instant) -> Vec<TransactionEvent> {
        // Any valid proxy pong proves the client is replying again.
        self.fallback_mode = false;
        self.fallback_since = None;
        let Some(pos) = self.pending.iter().position(|tx| tx.id == tx_id) else {
            // A late reply to a transaction that already timed out: it carries no events any
            // more, but still proves where the client's clock is.
            if let Some(epos) = self.expired.iter().position(|&(id, _)| id == tx_id) {
                let sent_at = self.expired[epos].1;
                self.expired.drain(..=epos);
                self.last_acked_sent_at =
                    Some(self.last_acked_sent_at.map_or(sent_at, |t| t.max(sent_at)));
            }
            return Vec::new();
        };
        let sent_at = self.pending[pos].sent_at;
        let rtt = now.saturating_duration_since(sent_at);
        self.last_rtt = Some(rtt);
        self.last_acked_sent_at = Some(self.last_acked_sent_at.map_or(sent_at, |t| t.max(sent_at)));
        let mut confirmed = Vec::with_capacity(pos + 1);
        for _ in 0..=pos {
            if let Some(tx) = self.pending.pop_front() {
                confirmed.push(tx.event);
            }
        }
        confirmed
    }

    /// Checks whether the oldest pending transaction has timed out (`>= 5 s`).
    ///
    /// If timed out, drains all pending events for fallback application, switches into
    /// fallback mode, and returns `(events, should_flag_once)`.
    pub(crate) fn check_timeout(&mut self, now: Instant) -> Option<(Vec<TransactionEvent>, bool)> {
        if self.fallback_mode {
            // Already on time-based graces: flag once if the client stays silent for long.
            let since = self.fallback_since?;
            if !self.timeout_flagged
                && now.saturating_duration_since(since) >= TRANSACTION_FLAG_AFTER
            {
                self.timeout_flagged = true;
                return Some((Vec::new(), true));
            }
            return None;
        }
        let front = self.pending.front()?;
        if now.saturating_duration_since(front.sent_at) < TRANSACTION_TIMEOUT {
            return None;
        }
        self.fallback_mode = true;
        self.fallback_since = Some(front.sent_at);
        let mut events = Vec::with_capacity(self.pending.len());
        for tx in self.pending.drain(..) {
            if self.expired.len() >= MAX_PENDING_TRANSACTIONS {
                self.expired.pop_front();
            }
            self.expired.push_back((tx.id, tx.sent_at));
            events.push(tx.event);
        }
        Some((events, false))
    }

    /// Returns `true` if any pending `SetPassengers` mounts `self_id` onto `vehicle_id`.
    pub(crate) fn has_pending_mount(&self, vehicle_id: i32, self_id: i32) -> bool {
        self.pending.iter().any(|tx| match &tx.event {
            TransactionEvent::SetPassengers {
                vehicle_id: vid,
                passengers,
            } => *vid == vehicle_id && passengers.contains(&self_id),
            _ => false,
        })
    }

    /// Returns `true` if any pending `SetPassengers` mounts `self_id` onto any entity in `entity_ids`.
    pub(crate) fn has_pending_vehicle_in(&self, entity_ids: &[i32], self_id: i32) -> bool {
        self.pending.iter().any(|tx| match &tx.event {
            TransactionEvent::SetPassengers {
                vehicle_id,
                passengers,
            } => passengers.contains(&self_id) && entity_ids.contains(vehicle_id),
            _ => false,
        })
    }

    /// Returns `true` if any pending `EntityMetadata` enables fall-flying (elytra).
    pub(crate) fn has_pending_elytra_enable(&self) -> bool {
        self.pending.iter().any(|tx| match &tx.event {
            TransactionEvent::EntityMetadata(flags) => {
                flags.shared_flags.is_some_and(|sf| (sf & 0x80) != 0)
            }
            _ => false,
        })
    }

    /// Computes the lenient union over all currently pending transactions.
    ///
    /// O(1) fast path when no transactions are pending.
    pub(crate) fn pending_union(
        &self,
        current_elytra: bool,
        current_riptide: bool,
    ) -> PendingPhysicsUnion {
        let mut u = PendingPhysicsUnion::default();
        if self.pending.is_empty() {
            return u;
        }
        for tx in &self.pending {
            match &tx.event {
                TransactionEvent::Clock => {}
                TransactionEvent::Velocity { .. }
                | TransactionEvent::VelocityUntyped
                | TransactionEvent::Explosion { .. }
                | TransactionEvent::Respawn { .. }
                | TransactionEvent::ServerPosition { .. } => {
                    u.movement_grace = true;
                }
                TransactionEvent::Abilities { flying_allowed } => {
                    if *flying_allowed {
                        u.flying_allowed = true;
                    }
                }
                TransactionEvent::Gamemode { gamemode } => {
                    if *gamemode == 1 {
                        u.flying_allowed = true;
                        u.pending_creative = true;
                    } else if *gamemode == 3 {
                        u.flying_allowed = true;
                        u.pending_spectator = true;
                    }
                }
                TransactionEvent::EntityEffect {
                    effect_id: eid,
                    amplifier,
                    duration_ticks,
                } => {
                    if *duration_ticks != 0 {
                        let lvl = u32::from(*amplifier) + 1;
                        match *eid {
                            effect_id::SPEED => u.max_speed_lvl = u.max_speed_lvl.max(lvl),
                            effect_id::HASTE => u.max_haste_lvl = u.max_haste_lvl.max(lvl),
                            effect_id::JUMP_BOOST => u.max_jump_lvl = u.max_jump_lvl.max(lvl),
                            effect_id::DOLPHINS_GRACE => u.dolphins_grace = true,
                            effect_id::LEVITATION | effect_id::SLOW_FALLING => {
                                u.vertical_effect = true;
                            }
                            _ => {}
                        }
                    }
                }
                TransactionEvent::RemoveEntityEffect { effect_id: eid } => {
                    // Old effect remains in `self.effects` until pong, so lenient union
                    // already keeps it active; mark vertical_effect if removing one.
                    if matches!(*eid, effect_id::LEVITATION | effect_id::SLOW_FALLING) {
                        u.vertical_effect = true;
                    }
                }
                TransactionEvent::UpdateAttributes(updates) => {
                    for &(kind, val) in updates {
                        if !val.is_finite() {
                            continue;
                        }
                        let v = val.max(0.0);
                        match kind {
                            AttributeKind::MovementSpeed => {
                                u.max_attr_movement_speed =
                                    Some(u.max_attr_movement_speed.map_or(v, |prev| prev.max(v)));
                            }
                            AttributeKind::JumpStrength => {
                                u.max_attr_jump_strength =
                                    Some(u.max_attr_jump_strength.map_or(v, |prev| prev.max(v)));
                            }
                            AttributeKind::Gravity => {
                                u.min_attr_gravity =
                                    Some(u.min_attr_gravity.map_or(v, |prev| prev.min(v)));
                            }
                            AttributeKind::StepHeight => {
                                u.max_attr_step_height =
                                    Some(u.max_attr_step_height.map_or(v, |prev| prev.max(v)));
                            }
                            AttributeKind::WaterMovementEfficiency => {
                                u.max_attr_water_efficiency =
                                    Some(u.max_attr_water_efficiency.map_or(v, |prev| prev.max(v)));
                            }
                            AttributeKind::EntityInteractionRange => {
                                let clamped = v.clamp(0.0, 64.0);
                                u.max_attr_interaction_range = Some(
                                    u.max_attr_interaction_range
                                        .map_or(clamped, |prev| prev.max(clamped)),
                                );
                            }
                            AttributeKind::BlockInteractionRange => {
                                let clamped = v.clamp(0.0, 64.0);
                                u.max_attr_block_interaction_range = Some(
                                    u.max_attr_block_interaction_range
                                        .map_or(clamped, |prev| prev.max(clamped)),
                                );
                            }
                            AttributeKind::BlockBreakSpeed => {
                                let clamped = v.clamp(0.0, 1024.0);
                                u.max_attr_block_break_speed = Some(
                                    u.max_attr_block_break_speed
                                        .map_or(clamped, |prev| prev.max(clamped)),
                                );
                            }
                            AttributeKind::MiningEfficiency => {
                                let clamped = v.clamp(0.0, 1024.0);
                                u.max_attr_mining_efficiency = Some(
                                    u.max_attr_mining_efficiency
                                        .map_or(clamped, |prev| prev.max(clamped)),
                                );
                            }
                            AttributeKind::SafeFallDistance | AttributeKind::MovementEfficiency => {
                            }
                        }
                    }
                }
                TransactionEvent::EntityMetadata(flags) => {
                    if let Some(sf) = flags.shared_flags {
                        let gliding = (sf & 0x80) != 0;
                        if gliding || current_elytra {
                            u.elytra_transition = true;
                        }
                        if (sf & 0x10) != 0 {
                            u.swimming = true;
                        }
                    }
                    if let Some(lf) = flags.living_flags {
                        let riptide = (lf & 0x04) != 0;
                        if riptide || current_riptide {
                            u.riptide_transition = true;
                        }
                    }
                }
                TransactionEvent::SetPassengers { .. }
                | TransactionEvent::VehicleRemoved { .. } => {
                    u.vehicle_transition = true;
                }
                TransactionEvent::VehicleServerMove { .. } => {
                    u.vehicle_server_move = true;
                }
            }
        }
        u
    }
}
