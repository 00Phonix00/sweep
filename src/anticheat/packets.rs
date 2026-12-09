//! Packet-level anti-cheat checks: `badpackets_slot`, `badpackets_action`,
//! `invalid_interact`, and `inventory`.

use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

use super::{AntiCheatConfig, AntiCheatState, Violation};
use crate::gui::{self, ParsedClick};
use crate::protocol::Reader;
use crate::versions::p;

const TEN_SECS: Duration = Duration::from_secs(10);
const ONE_SEC: Duration = Duration::from_secs(1);
const MAX_BUFFER_HISTORY: usize = 16;
const MAX_CLICK_HISTORY: usize = 64;
const MAX_SEEN_ENTITIES: usize = 4096;
const MAX_CONTAINER_CLICKS_PER_SEC: usize = 30;
const PLAYER_INVENTORY_SIZE: i16 = 46;

/// Decoded serverbound `entity_action` (Player Command) packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityAction {
    pub entity_id: i32,
    pub action_id: i32,
    pub jump_boost: i32,
}

/// Decoded serverbound `interact` (`use_entity`) packet header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InteractPacket {
    pub entity_id: i32,
    pub is_attack: bool,
}

/// Parses serverbound `held_item_slot` (`set_carried_item`): `i16`.
pub fn parse_sb_held_item_slot(data: &[u8]) -> Option<i16> {
    if data.len() < 2 {
        return None;
    }
    Some(i16::from_be_bytes(data[0..2].try_into().ok()?))
}

/// Parses clientbound `held_item_slot` (`set_held_slot`): `i8` on `< 1.21.4`, `VarInt` on `>= 1.21.4`.
pub fn parse_cb_held_item_slot(data: &[u8], protocol: i32) -> Option<i32> {
    let mut r = Reader::new(data);
    if protocol < p::V1_21_4 {
        Some(i32::from(r.bytes(1).ok()?[0] as i8))
    } else {
        r.varint().ok()
    }
}

/// Parses serverbound `entity_action` (`player_command`): `entity_id`, `action_id`, `jump_boost`.
pub fn parse_sb_entity_action(data: &[u8]) -> Option<EntityAction> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let action_id = r.varint().ok()?;
    let jump_boost = r.varint().ok()?;
    Some(EntityAction {
        entity_id,
        action_id,
        jump_boost,
    })
}

/// Parses serverbound `interact` (`use_entity`), returning target entity ID and whether it is an attack.
///
/// On 26.1+ attacks moved to `play_sb_attack`, so `play_sb_interact` always has `is_attack = false`.
pub fn parse_sb_interact(data: &[u8], protocol: i32) -> Option<InteractPacket> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    if protocol >= p::V26_1 {
        Some(InteractPacket {
            entity_id,
            is_attack: false,
        })
    } else {
        let action = r.varint().ok()?;
        Some(InteractPacket {
            entity_id,
            is_attack: action == 1,
        })
    }
}

/// Parses `health` from clientbound `update_health` (`set_health`).
pub fn parse_cb_update_health(data: &[u8]) -> Option<f32> {
    let mut r = Reader::new(data);
    let health = f32::from_be_bytes(r.bytes(4).ok()?.try_into().ok()?);
    let _food = r.varint().ok()?;
    let _sat = r.bytes(4).ok()?;
    health.is_finite().then_some(health)
}

/// Parses `(window_id, menu_type)` from clientbound `open_screen` (`open_window`).
pub fn parse_cb_open_screen(data: &[u8]) -> Option<(i32, i32)> {
    let mut r = Reader::new(data);
    let window_id = r.varint().ok()?;
    let menu_type = r.varint().ok()?;
    Some((window_id, menu_type))
}

/// Parses `window_id` from clientbound `open_horse_window` (`mount_screen_open`).
pub fn parse_cb_open_horse_window(data: &[u8], protocol: i32) -> Option<i32> {
    let mut r = Reader::new(data);
    gui::read_window_id(&mut r, protocol).ok()
}

/// Parses `window_id` from clientbound or serverbound `container_close`.
pub fn parse_window_close(data: &[u8], protocol: i32) -> Option<i32> {
    let mut r = Reader::new(data);
    gui::read_window_id(&mut r, protocol).ok()
}

/// Returns the total clickable slot count (container slots + 36 player inventory slots, except
/// lectern which has 1 slot) for a `minecraft:menu` protocol ID, or `None` if unknown.
///
/// Protocol 764 (1.20.2) predates `minecraft:crafter_3x3` (inserted at ID 7 in 1.20.3 / 765).
pub fn menu_slot_count(menu_type: i32, protocol: i32) -> Option<i16> {
    // Normalize 1.20.2 (no crafter_3x3 at ID 7) onto the 1.20.3+ table.
    let normalized = if protocol < p::V1_20_3 && menu_type >= 7 {
        menu_type.checked_add(1)?
    } else {
        menu_type
    };
    match normalized {
        0 => Some(9 + 36),   // generic_9x1
        1 => Some(18 + 36),  // generic_9x2
        2 => Some(27 + 36),  // generic_9x3
        3 => Some(36 + 36),  // generic_9x4
        4 => Some(45 + 36),  // generic_9x5
        5 => Some(54 + 36),  // generic_9x6
        6 => Some(9 + 36),   // generic_3x3 (dispenser / dropper)
        7 => Some(10 + 36),  // crafter_3x3 (9 grid + 36 inv + 1 result)
        8 => Some(3 + 36),   // anvil
        9 => Some(1 + 36),   // beacon
        10 => Some(3 + 36),  // blast_furnace
        11 => Some(5 + 36),  // brewing_stand
        12 => Some(10 + 36), // crafting
        13 => Some(2 + 36),  // enchantment
        14 => Some(3 + 36),  // furnace
        15 => Some(3 + 36),  // grindstone
        16 => Some(5 + 36),  // hopper
        17 => Some(1),       // lectern (book slot only, no player inventory)
        18 => Some(4 + 36),  // loom
        19 => Some(3 + 36),  // merchant
        20 => Some(27 + 36), // shulker_box
        21 => Some(4 + 36),  // smithing
        22 => Some(3 + 36),  // smoker
        23 => Some(3 + 36),  // cartography_table
        24 => Some(2 + 36),  // stonecutter
        _ => None,
    }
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

/// Per-session state for packet-level checks.
pub(crate) struct PacketCheckState {
    current_slot: Option<u8>,
    dup_slot_times: VecDeque<Instant>,
    sprinting: bool,
    bad_sprint_times: VecDeque<Instant>,
    seen_entities: HashSet<i32>,
    seen_entities_order: VecDeque<i32>,
    unknown_attack_times: VecDeque<Instant>,
    dead: bool,
    dead_interact_count: u32,
    pub(crate) open_window: Option<(i32, Option<i16>)>,
    pub(crate) container_attack_flagged: bool,
    click_times: VecDeque<Instant>,
    unopen_window_clicks: VecDeque<Instant>,
}

impl PacketCheckState {
    pub(crate) fn new() -> Self {
        Self {
            current_slot: None,
            dup_slot_times: VecDeque::with_capacity(8),
            sprinting: false,
            bad_sprint_times: VecDeque::with_capacity(8),
            seen_entities: HashSet::new(),
            seen_entities_order: VecDeque::new(),
            unknown_attack_times: VecDeque::with_capacity(8),
            dead: false,
            dead_interact_count: 0,
            open_window: None,
            container_attack_flagged: false,
            click_times: VecDeque::with_capacity(32),
            unopen_window_clicks: VecDeque::with_capacity(8),
        }
    }

    pub(crate) fn current_slot(&self) -> Option<u8> {
        self.current_slot
    }

    pub(crate) fn reset(&mut self) {
        self.current_slot = None;
        self.dup_slot_times.clear();
        self.sprinting = false;
        self.bad_sprint_times.clear();
        self.seen_entities.clear();
        self.seen_entities_order.clear();
        self.unknown_attack_times.clear();
        self.dead = false;
        self.dead_interact_count = 0;
        self.open_window = None;
        self.container_attack_flagged = false;
        self.click_times.clear();
        self.unopen_window_clicks.clear();
    }
}

impl AntiCheatState {
    /// Resets packet-level and aim check state on backend login.
    pub fn on_packet_login(&mut self) {
        self.packets.reset();
        self.on_aim_reset();
    }

    /// Resets transient packet-level and aim check state on backend respawn.
    pub fn on_packet_respawn(&mut self) {
        self.packets.reset();
        self.on_aim_reset();
    }

    /// Tracks a server-initiated held hotbar slot change (`play_cb_held_item_slot`).
    pub fn on_cb_held_item_slot(&mut self, slot: i32) {
        if (0..=8).contains(&slot) {
            self.packets.current_slot = Some(slot as u8);
        }
    }

    /// Checks a serverbound `held_item_slot` packet.
    ///
    /// Returns `Some((violation, should_drop))`: out-of-range slots are flagged (VL 5) and dropped;
    /// duplicate slots are flagged (VL 1) after 3 occurrences within 10 s without dropping.
    pub fn check_held_item_slot(
        &mut self,
        cfg: &AntiCheatConfig,
        slot: i16,
        now: Instant,
    ) -> Option<(Violation, bool)> {
        if !cfg.badpackets_slot {
            if (0..=8).contains(&slot) {
                self.packets.current_slot = Some(slot as u8);
            }
            return None;
        }
        self.decay_vl(cfg, now);
        if self.is_exempt("badpackets_slot", now) {
            if (0..=8).contains(&slot) {
                self.packets.current_slot = Some(slot as u8);
            }
            return None;
        }
        if !(0..=8).contains(&slot) {
            return Some((
                self.flag(cfg, "badpackets_slot", format!("invalid slot {slot}"), 5),
                true,
            ));
        }
        let s = slot as u8;
        if self.packets.current_slot == Some(s) {
            push_windowed(
                &mut self.packets.dup_slot_times,
                now,
                TEN_SECS,
                MAX_BUFFER_HISTORY,
            );
            if self.packets.dup_slot_times.len() >= 3 {
                self.packets.dup_slot_times.clear();
                return Some((
                    self.flag(
                        cfg,
                        "badpackets_slot",
                        format!("duplicate slot {s} (3 in 10s)"),
                        1,
                    ),
                    false,
                ));
            }
        } else {
            self.packets.current_slot = Some(s);
        }
        None
    }

    /// Checks a serverbound `entity_action` (Player Command) packet.
    ///
    /// Returns `Some((violation, should_drop))`: entity ID mismatch or out-of-range action ID
    /// are flagged (VL 5) and dropped; duplicate sprint state transitions flag (VL 1) after
    /// 3 occurrences within 10 s without dropping.
    pub fn check_entity_action(
        &mut self,
        cfg: &AntiCheatConfig,
        action: EntityAction,
        protocol: i32,
        now: Instant,
    ) -> Option<(Violation, bool)> {
        if !cfg.badpackets_action {
            return None;
        }
        self.decay_vl(cfg, now);

        // 1.21.6 (771) removed start_sneaking (0) and stop_sneaking (1), shifting remaining IDs by -2.
        let (max_action, start_sprint, stop_sprint) = if protocol >= p::V1_21_6 {
            (6, 1, 2)
        } else {
            (8, 3, 4)
        };

        if self.is_exempt("badpackets_action", now) {
            if self.entity_id.is_none_or(|my_id| action.entity_id == my_id) {
                if action.action_id == start_sprint {
                    self.packets.sprinting = true;
                } else if action.action_id == stop_sprint {
                    self.packets.sprinting = false;
                }
            }
            return None;
        }

        if let Some(my_id) = self.entity_id
            && action.entity_id != my_id
        {
            return Some((
                self.flag(
                    cfg,
                    "badpackets_action",
                    format!(
                        "entity_id mismatch got={} expected={my_id}",
                        action.entity_id
                    ),
                    5,
                ),
                true,
            ));
        }

        if action.action_id < 0 || action.action_id > max_action {
            return Some((
                self.flag(
                    cfg,
                    "badpackets_action",
                    format!("invalid action_id={} max={max_action}", action.action_id),
                    5,
                ),
                true,
            ));
        }

        if action.action_id == start_sprint {
            if self.packets.sprinting {
                push_windowed(
                    &mut self.packets.bad_sprint_times,
                    now,
                    TEN_SECS,
                    MAX_BUFFER_HISTORY,
                );
                if self.packets.bad_sprint_times.len() >= 3 {
                    self.packets.bad_sprint_times.clear();
                    return Some((
                        self.flag(
                            cfg,
                            "badpackets_action",
                            "duplicate start_sprinting (3 in 10s)".into(),
                            1,
                        ),
                        false,
                    ));
                }
            } else {
                self.packets.sprinting = true;
            }
        } else if action.action_id == stop_sprint {
            if !self.packets.sprinting {
                push_windowed(
                    &mut self.packets.bad_sprint_times,
                    now,
                    TEN_SECS,
                    MAX_BUFFER_HISTORY,
                );
                if self.packets.bad_sprint_times.len() >= 3 {
                    self.packets.bad_sprint_times.clear();
                    return Some((
                        self.flag(
                            cfg,
                            "badpackets_action",
                            "duplicate stop_sprinting (3 in 10s)".into(),
                            1,
                        ),
                        false,
                    ));
                }
            } else {
                self.packets.sprinting = false;
            }
        }

        None
    }

    /// Records that `entity_id` has been spawned or updated for this client (bounded FIFO cache).
    pub fn on_packet_entity_seen(&mut self, entity_id: i32) {
        if self.packets.seen_entities.insert(entity_id) {
            if self.packets.seen_entities_order.len() >= MAX_SEEN_ENTITIES
                && let Some(evicted) = self.packets.seen_entities_order.pop_front()
            {
                self.packets.seen_entities.remove(&evicted);
            }
            self.packets.seen_entities_order.push_back(entity_id);
        }
    }

    /// Tracks player life/death state from clientbound `update_health`.
    pub fn on_update_health(&mut self, health: f32) {
        if !health.is_finite() {
            return;
        }
        if health <= 0.0 {
            self.packets.dead = true;
        } else {
            self.packets.dead = false;
            self.packets.dead_interact_count = 0;
        }
    }

    /// Checks a serverbound `interact` or `attack` packet for invalid targets or dead state.
    ///
    /// Returns `Some((violation, should_drop))`: self-interact is flagged (VL 5) and dropped;
    /// dead-interact (buffer 2) and unknown-entity attack (5 in 10 s) flag (VL 1) without dropping.
    pub fn check_interact(
        &mut self,
        cfg: &AntiCheatConfig,
        target_id: i32,
        is_attack: bool,
        now: Instant,
    ) -> Option<(Violation, bool)> {
        if !cfg.invalid_interact {
            return None;
        }
        self.decay_vl(cfg, now);
        if self.is_exempt("invalid_interact", now) {
            return None;
        }

        if self.entity_id == Some(target_id) {
            return Some((
                self.flag(
                    cfg,
                    "invalid_interact",
                    format!("self interact entity={target_id}"),
                    5,
                ),
                true,
            ));
        }

        if self.packets.dead {
            self.packets.dead_interact_count = self.packets.dead_interact_count.saturating_add(1);
            if self.packets.dead_interact_count >= 2 {
                self.packets.dead_interact_count = 0;
                return Some((
                    self.flag(
                        cfg,
                        "invalid_interact",
                        format!("interact while dead entity={target_id}"),
                        1,
                    ),
                    false,
                ));
            }
        }

        if is_attack
            && self.entity_id.is_some()
            && !self.entities.contains_key(&target_id)
            && !self.packets.seen_entities.contains(&target_id)
        {
            push_windowed(
                &mut self.packets.unknown_attack_times,
                now,
                TEN_SECS,
                MAX_BUFFER_HISTORY,
            );
            if self.packets.unknown_attack_times.len() >= 5 {
                self.packets.unknown_attack_times.clear();
                return Some((
                    self.flag(
                        cfg,
                        "invalid_interact",
                        format!("attack unknown entity={target_id} (5 in 10s)"),
                        1,
                    ),
                    false,
                ));
            }
        }

        None
    }

    /// Tracks a container opened by the backend (`play_cb_open_screen`).
    /// Ignores window 0 (player inventory).
    pub fn on_open_screen(&mut self, window_id: i32, menu_type: i32, protocol: i32) {
        if window_id == 0 {
            return;
        }
        self.packets.open_window = Some((window_id, menu_slot_count(menu_type, protocol)));
        self.packets.container_attack_flagged = false;
    }

    /// Tracks a mount/horse container opened by the backend (`play_cb_open_horse_window`).
    /// Ignores window 0 (player inventory).
    pub fn on_open_horse_window(&mut self, window_id: i32) {
        if window_id == 0 {
            return;
        }
        self.packets.open_window = Some((window_id, None));
        self.packets.container_attack_flagged = false;
    }

    /// Tracks a container closed by the backend (`play_cb_container_close`).
    /// Window 0 closes any active backend container.
    pub fn on_cb_container_close(&mut self, window_id: i32) {
        if window_id == 0
            || self
                .packets
                .open_window
                .is_some_and(|(wid, _)| wid == window_id)
        {
            self.packets.open_window = None;
            self.packets.container_attack_flagged = false;
        }
    }

    /// Tracks a container closed by the client (`play_sb_container_close`).
    /// Ignores window 0 (closing the player inventory does not close a backend container).
    pub fn on_sb_container_close(&mut self, window_id: i32) {
        if window_id != 0
            && self
                .packets
                .open_window
                .is_some_and(|(wid, _)| wid == window_id)
        {
            self.packets.open_window = None;
            self.packets.container_attack_flagged = false;
        }
    }

    /// Evaluates a serverbound `container_click` packet.
    ///
    /// Never drops clicks (dropping desyncs client/server inventory state).
    pub fn check_container_click(
        &mut self,
        cfg: &AntiCheatConfig,
        click: ParsedClick,
        now: Instant,
    ) -> Option<Violation> {
        if !cfg.inventory {
            return None;
        }
        self.decay_vl(cfg, now);
        if self.is_exempt("inventory", now) {
            return None;
        }

        // 1. Click rate > 30 clicks in one second.
        // Vanilla drag-painting (mode 5, add-slot buttons 1/5/9) bursts up to 54 packets in one
        // tick when painting across a double chest, so exclude drag add-slot packets from rate
        // counting while still validating window state and slot bounds below.
        let is_drag_add_slot = click.mode == 5 && matches!(click.button, 1 | 5 | 9);
        if !is_drag_add_slot {
            push_windowed(
                &mut self.packets.click_times,
                now,
                ONE_SEC,
                MAX_CLICK_HISTORY,
            );
            if self.packets.click_times.len() > MAX_CONTAINER_CLICKS_PER_SEC {
                let count = self.packets.click_times.len();
                self.packets.click_times.clear();
                return Some(self.flag(
                    cfg,
                    "inventory",
                    format!("click rate {count}/s max={MAX_CONTAINER_CLICKS_PER_SEC}"),
                    1,
                ));
            }
        }

        // 2. Click on a window ID that is not open (window 0 is always open; buffer 3 in 10s).
        let window_size = if click.window_id == 0 {
            Some(PLAYER_INVENTORY_SIZE)
        } else if let Some((wid, size)) = self.packets.open_window
            && wid == click.window_id
        {
            size
        } else {
            push_windowed(
                &mut self.packets.unopen_window_clicks,
                now,
                TEN_SECS,
                MAX_BUFFER_HISTORY,
            );
            if self.packets.unopen_window_clicks.len() >= 3 {
                self.packets.unopen_window_clicks.clear();
                return Some(self.flag(
                    cfg,
                    "inventory",
                    format!("click on unopen window={} (3 in 10s)", click.window_id),
                    1,
                ));
            }
            return None;
        };

        // 3. Slot bounds check (-999 outside click and -1 background click are valid in vanilla).
        if let Some(size) = window_size
            && click.slot != -999
            && click.slot != -1
            && (click.slot < 0 || click.slot >= size)
        {
            return Some(self.flag(
                cfg,
                "inventory",
                format!(
                    "out-of-bounds slot={} size={} window={}",
                    click.slot, size, click.window_id
                ),
                1,
            ));
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Writer;

    fn enabled_cfg() -> AntiCheatConfig {
        AntiCheatConfig {
            enabled: true,
            ..Default::default()
        }
    }

    fn click(window_id: i32, slot: i16) -> ParsedClick {
        ParsedClick {
            window_id,
            state_id: 0,
            slot,
            button: 0,
            mode: 0,
        }
    }

    #[test]
    fn parsers_handle_valid_and_malformed_inputs() {
        // sb held_item_slot
        assert_eq!(parse_sb_held_item_slot(&[]), None);
        assert_eq!(parse_sb_held_item_slot(&[0]), None);
        assert_eq!(parse_sb_held_item_slot(&4i16.to_be_bytes()), Some(4));
        assert_eq!(parse_sb_held_item_slot(&(-1i16).to_be_bytes()), Some(-1));

        // cb held_item_slot (< 1.21.4 i8 vs >= 1.21.4 varint)
        assert_eq!(parse_cb_held_item_slot(&[], p::V1_21_2), None);
        assert_eq!(parse_cb_held_item_slot(&[5u8], p::V1_21_2), Some(5));
        assert_eq!(parse_cb_held_item_slot(&[7u8], p::V1_21_4), Some(7));

        // sb entity_action
        let mut w = Writer::new();
        w.varint(42).varint(3).varint(0);
        assert_eq!(
            parse_sb_entity_action(&w.0),
            Some(EntityAction {
                entity_id: 42,
                action_id: 3,
                jump_boost: 0,
            })
        );
        assert_eq!(parse_sb_entity_action(&[0x80, 0x80]), None);

        // sb interact (pre-26.1 vs 26.1+)
        let mut w = Writer::new();
        w.varint(99).varint(1).bool(false);
        assert_eq!(
            parse_sb_interact(&w.0, p::V1_21_9),
            Some(InteractPacket {
                entity_id: 99,
                is_attack: true,
            })
        );
        let mut w2 = Writer::new();
        w2.varint(99).varint(0);
        assert_eq!(
            parse_sb_interact(&w2.0, p::V1_21_9),
            Some(InteractPacket {
                entity_id: 99,
                is_attack: false,
            })
        );
        assert_eq!(
            parse_sb_interact(&w2.0, p::V26_1),
            Some(InteractPacket {
                entity_id: 99,
                is_attack: false,
            })
        );

        // cb update_health
        let mut w = Writer::new();
        w.bytes(&0.0f32.to_be_bytes())
            .varint(20)
            .bytes(&5.0f32.to_be_bytes());
        assert_eq!(parse_cb_update_health(&w.0), Some(0.0));
        let mut w_nan = Writer::new();
        w_nan
            .bytes(&f32::NAN.to_be_bytes())
            .varint(20)
            .bytes(&5.0f32.to_be_bytes());
        assert_eq!(parse_cb_update_health(&w_nan.0), None);
        assert_eq!(parse_cb_update_health(&[0, 0]), None);

        // cb open_screen
        let mut w = Writer::new();
        w.varint(3).varint(2);
        assert_eq!(parse_cb_open_screen(&w.0), Some((3, 2)));

        // menu_slot_count across 1.20.2 vs 1.20.3+
        assert_eq!(menu_slot_count(2, p::V1_20_2), Some(63)); // generic_9x3
        assert_eq!(menu_slot_count(7, p::V1_20_2), Some(39)); // anvil on 1.20.2
        assert_eq!(menu_slot_count(7, p::V1_20_3), Some(46)); // crafter_3x3 on 1.20.3+
        assert_eq!(menu_slot_count(8, p::V1_20_3), Some(39)); // anvil on 1.20.3+
        assert_eq!(menu_slot_count(16, p::V1_20_2), Some(1)); // lectern on 1.20.2
        assert_eq!(menu_slot_count(17, p::V1_20_3), Some(1)); // lectern on 1.20.3+
        assert_eq!(menu_slot_count(99, p::V1_21_9), None);
    }

    #[test]
    fn badpackets_slot_legit_out_of_range_and_duplicates() {
        let cfg = enabled_cfg();
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let mut t = base;

        // Legit hotbar scrolling 0..=8 never flags.
        for s in 0..=8 {
            t += Duration::from_millis(50);
            assert!(ac.check_held_item_slot(&cfg, s, t).is_none());
        }

        // Out-of-range slot flags VL 5 and drops immediately.
        let (v, drop) = ac
            .check_held_item_slot(&cfg, 9, t)
            .expect("slot 9 must flag");
        assert_eq!(v.check, "badpackets_slot");
        assert_eq!(v.vl, 5);
        assert!(drop);
        let (v, drop) = ac
            .check_held_item_slot(&cfg, -1, t)
            .expect("slot -1 must flag");
        assert_eq!(v.check, "badpackets_slot");
        assert!(drop);

        // Server sets slot to 3; client re-sending 3 three times within 10 s flags VL 1 (no drop).
        ac.on_cb_held_item_slot(3);
        assert!(ac.check_held_item_slot(&cfg, 3, t).is_none());
        t += Duration::from_secs(1);
        assert!(ac.check_held_item_slot(&cfg, 3, t).is_none());
        t += Duration::from_secs(1);
        let (v, drop) = ac
            .check_held_item_slot(&cfg, 3, t)
            .expect("3rd duplicate slot must flag");
        assert_eq!(v.check, "badpackets_slot");
        assert!(!drop);

        // Spread > 10 s apart must not flag.
        let mut ac2 = AntiCheatState::new(base);
        ac2.on_cb_held_item_slot(2);
        let mut t2 = base;
        for _ in 0..4 {
            assert!(ac2.check_held_item_slot(&cfg, 2, t2).is_none());
            t2 += Duration::from_secs(6);
        }
    }

    #[test]
    fn badpackets_action_legit_mismatch_range_and_duplicate_sprint() {
        let cfg = enabled_cfg();
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        ac.on_login(42, 0, base);
        let mut t = base;

        // Pre-1.21.6: start_sprint = 3, stop_sprint = 4, valid 0..=8.
        let act = |eid, aid| EntityAction {
            entity_id: eid,
            action_id: aid,
            jump_boost: 0,
        };
        assert!(
            ac.check_entity_action(&cfg, act(42, 3), p::V1_21_5, t)
                .is_none()
        );
        assert!(
            ac.check_entity_action(&cfg, act(42, 4), p::V1_21_5, t)
                .is_none()
        );
        assert!(
            ac.check_entity_action(&cfg, act(42, 8), p::V1_21_5, t)
                .is_none()
        );

        // Wrong entity id -> VL 5, drop.
        let (v, drop) = ac
            .check_entity_action(&cfg, act(99, 3), p::V1_21_5, t)
            .expect("wrong entity id must flag");
        assert_eq!(v.check, "badpackets_action");
        assert_eq!(v.vl, 5);
        assert!(drop);

        // Out-of-range action id on 1.21.6+ (max is 6; 7 and 8 are invalid).
        let (v, drop) = ac
            .check_entity_action(&cfg, act(42, 7), p::V1_21_6, t)
            .expect("action 7 on 1.21.6 must flag");
        assert_eq!(v.check, "badpackets_action");
        assert!(drop);

        // Duplicate start_sprinting (action 1 on 1.21.6+) 3 times in 10 s flags VL 1 (no drop).
        assert!(
            ac.check_entity_action(&cfg, act(42, 1), p::V1_21_6, t)
                .is_none()
        );
        t += Duration::from_millis(100);
        assert!(
            ac.check_entity_action(&cfg, act(42, 1), p::V1_21_6, t)
                .is_none()
        );
        t += Duration::from_millis(100);
        assert!(
            ac.check_entity_action(&cfg, act(42, 1), p::V1_21_6, t)
                .is_none()
        );
        t += Duration::from_millis(100);
        let (v, drop) = ac
            .check_entity_action(&cfg, act(42, 1), p::V1_21_6, t)
            .expect("3 duplicate start_sprinting must flag");
        assert_eq!(v.check, "badpackets_action");
        assert!(!drop);
    }

    #[test]
    fn invalid_interact_self_unknown_and_dead() {
        let cfg = enabled_cfg();
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        ac.on_login(42, 0, base);
        ac.on_entity_spawn(100, -1, 0.0, 64.0, 2.0, crate::versions::p::V1_21_9, base);
        ac.on_packet_entity_seen(100);
        let mut t = base;

        // Legit attack on spawned entity passes (even after despawn due to seen cache).
        assert!(ac.check_interact(&cfg, 100, true, t).is_none());
        ac.on_entities_remove(&[100]);
        assert!(ac.check_interact(&cfg, 100, true, t).is_none());

        // Self-interact -> VL 5, drop.
        let (v, drop) = ac
            .check_interact(&cfg, 42, false, t)
            .expect("self interact must flag");
        assert_eq!(v.check, "invalid_interact");
        assert_eq!(v.vl, 5);
        assert!(drop);

        // Attacking unknown entity flags on 5th packet in 10 s, never drops.
        for i in 0..4 {
            t += Duration::from_millis(100);
            assert!(
                ac.check_interact(&cfg, 9999, true, t).is_none(),
                "must not flag on unknown attack #{i}"
            );
        }
        t += Duration::from_millis(100);
        let (v, drop) = ac
            .check_interact(&cfg, 9999, true, t)
            .expect("5th unknown attack must flag");
        assert_eq!(v.check, "invalid_interact");
        assert!(!drop);

        // Interacting while dead: 1 in-flight packet passes, 2nd flags; respawn clears dead state.
        ac.on_update_health(0.0);
        assert!(ac.check_interact(&cfg, 100, false, t).is_none());
        let (v, drop) = ac
            .check_interact(&cfg, 100, false, t)
            .expect("2nd interact while dead must flag");
        assert_eq!(v.check, "invalid_interact");
        assert!(!drop);

        ac.on_packet_respawn();
        assert!(ac.check_interact(&cfg, 100, false, t).is_none());
        assert!(ac.check_interact(&cfg, 100, false, t).is_none());
    }

    #[test]
    fn inventory_bounds_rate_and_unopen_window() {
        let cfg = enabled_cfg();
        let base = Instant::now();
        let mut ac = AntiCheatState::new(base);
        let mut t = base;

        // Player inventory (window 0, size 46): 0..=45, -1, -999 all pass.
        assert!(ac.check_container_click(&cfg, click(0, 0), t).is_none());
        assert!(ac.check_container_click(&cfg, click(0, 45), t).is_none());
        assert!(ac.check_container_click(&cfg, click(0, -1), t).is_none());
        assert!(ac.check_container_click(&cfg, click(0, -999), t).is_none());

        // Slot 46 on window 0 is out of bounds.
        let v = ac
            .check_container_click(&cfg, click(0, 46), t)
            .expect("slot 46 on player inv must flag");
        assert_eq!(v.check, "inventory");

        // Open generic_9x3 chest (window 5, type 2 -> 63 slots).
        ac.on_open_screen(5, 2, p::V1_21_9);
        assert!(ac.check_container_click(&cfg, click(5, 62), t).is_none());
        let v = ac
            .check_container_click(&cfg, click(5, 63), t)
            .expect("slot 63 on 9x3 chest must flag");
        assert_eq!(v.check, "inventory");

        // Unknown menu type skips bounds check without false positive.
        ac.on_open_screen(6, 999, p::V1_21_9);
        assert!(ac.check_container_click(&cfg, click(6, 200), t).is_none());

        // Horse window is tracked as open (unknown size -> no false positives).
        ac.on_open_horse_window(7);
        assert!(ac.check_container_click(&cfg, click(7, 40), t).is_none());

        // Close window 7, then click window 7 three times -> flags unopen window on 3rd.
        ac.on_sb_container_close(7);
        assert!(ac.check_container_click(&cfg, click(7, 0), t).is_none());
        assert!(ac.check_container_click(&cfg, click(7, 0), t).is_none());
        let v = ac
            .check_container_click(&cfg, click(7, 0), t)
            .expect("3rd click on closed window must flag");
        assert_eq!(v.check, "inventory");

        // > 30 clicks in 1 second flags rate limit; 25 clicks/s passes.
        let mut ac_rate = AntiCheatState::new(base);
        t = base;
        for _ in 0..25 {
            t += Duration::from_millis(40);
            assert!(
                ac_rate
                    .check_container_click(&cfg, click(0, 10), t)
                    .is_none()
            );
        }
        t += Duration::from_secs(2);
        let mut rate_flagged = false;
        for _ in 0..31 {
            t += Duration::from_millis(10);
            if let Some(v) = ac_rate.check_container_click(&cfg, click(0, 10), t) {
                assert_eq!(v.check, "inventory");
                rate_flagged = true;
                break;
            }
        }
        assert!(rate_flagged, "31 clicks in 310ms must flag inventory rate");
    }
}
