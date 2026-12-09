//! Packet parsers and encoders used by the anti-cheat.

use super::{MovePacket, ServerPosition};
use crate::protocol::{Packet, Reader, Writer};
use crate::versions::p;

/// Parses the `on_ground` bit from a movement packet's trailing byte.
///
/// Protocol 768+ (1.21.2+) packs movement flags into a bitfield where bit 0 is `on_ground`;
/// earlier versions send a plain boolean byte.
pub fn parse_on_ground(byte: u8, protocol: i32) -> bool {
    if protocol >= p::V1_21_2 {
        (byte & 0x01) != 0
    } else {
        byte != 0
    }
}

/// Parses `play_sb_move_pos` (`x, y, z, on_ground/flags`).
pub fn parse_move_pos(data: &[u8], protocol: i32) -> Option<MovePacket> {
    if data.len() < 25 {
        return None;
    }
    let x = f64::from_be_bytes(data[0..8].try_into().ok()?);
    let y = f64::from_be_bytes(data[8..16].try_into().ok()?);
    let z = f64::from_be_bytes(data[16..24].try_into().ok()?);
    let on_ground = parse_on_ground(data[24], protocol);
    Some(MovePacket {
        pos: Some((x, y, z)),
        rot: None,
        on_ground,
    })
}

/// Parses `play_sb_move_pos_rot` (`x, y, z, yaw, pitch, on_ground/flags`).
pub fn parse_move_pos_rot(data: &[u8], protocol: i32) -> Option<MovePacket> {
    if data.len() < 33 {
        return None;
    }
    let x = f64::from_be_bytes(data[0..8].try_into().ok()?);
    let y = f64::from_be_bytes(data[8..16].try_into().ok()?);
    let z = f64::from_be_bytes(data[16..24].try_into().ok()?);
    let yaw = f32::from_be_bytes(data[24..28].try_into().ok()?);
    let pitch = f32::from_be_bytes(data[28..32].try_into().ok()?);
    let on_ground = parse_on_ground(data[32], protocol);
    Some(MovePacket {
        pos: Some((x, y, z)),
        rot: Some((yaw, pitch)),
        on_ground,
    })
}

/// Parses `play_sb_move_rot` (`yaw, pitch, on_ground/flags`).
pub fn parse_move_rot(data: &[u8], protocol: i32) -> Option<MovePacket> {
    if data.len() < 9 {
        return None;
    }
    let yaw = f32::from_be_bytes(data[0..4].try_into().ok()?);
    let pitch = f32::from_be_bytes(data[4..8].try_into().ok()?);
    let on_ground = parse_on_ground(data[8], protocol);
    Some(MovePacket {
        pos: None,
        rot: Some((yaw, pitch)),
        on_ground,
    })
}

/// Parses `play_sb_move_ground` (`on_ground/flags`).
pub fn parse_move_ground(data: &[u8], protocol: i32) -> Option<MovePacket> {
    let &byte = data.first()?;
    Some(MovePacket {
        pos: None,
        rot: None,
        on_ground: parse_on_ground(byte, protocol),
    })
}

/// Parses `play_cb_position` across 1.20.2–1.21.1 and 1.21.2+ layouts.
pub fn parse_cb_position(data: &[u8], protocol: i32) -> Option<ServerPosition> {
    let mut r = Reader::new(data);
    if protocol < p::V1_21_2 {
        let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let _yaw = r.bytes(4).ok()?;
        let _pitch = r.bytes(4).ok()?;
        let flags = r.bytes(1).ok()?[0];
        Some(ServerPosition {
            x,
            y,
            z,
            rel_x: (flags & 0x01) != 0,
            rel_y: (flags & 0x02) != 0,
            rel_z: (flags & 0x04) != 0,
        })
    } else {
        let _teleport_id = r.varint().ok()?;
        let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let _dx = r.bytes(8).ok()?;
        let _dy = r.bytes(8).ok()?;
        let _dz = r.bytes(8).ok()?;
        let _yaw = r.bytes(4).ok()?;
        let _pitch = r.bytes(4).ok()?;
        let flags = u32::from_be_bytes(r.bytes(4).ok()?.try_into().ok()?);
        Some(ServerPosition {
            x,
            y,
            z,
            rel_x: (flags & 0x01) != 0,
            rel_y: (flags & 0x02) != 0,
            rel_z: (flags & 0x04) != 0,
        })
    }
}

/// Parses the `teleport_id` VarInt from `play_sb_teleport_confirm`.
pub fn parse_sb_teleport_confirm(data: &[u8]) -> Option<i32> {
    Reader::new(data).varint().ok()
}

/// Parses the `teleport_id` from `play_cb_position` across 1.20.2–1.21.1 and 1.21.2+ layouts.
pub fn parse_cb_position_teleport_id(data: &[u8], protocol: i32) -> Option<i32> {
    let mut r = Reader::new(data);
    if protocol < p::V1_21_2 {
        let _x = r.bytes(8).ok()?;
        let _y = r.bytes(8).ok()?;
        let _z = r.bytes(8).ok()?;
        let _yaw = r.bytes(4).ok()?;
        let _pitch = r.bytes(4).ok()?;
        let _flags = r.bytes(1).ok()?;
        r.varint().ok()
    } else {
        r.varint().ok()
    }
}

/// Encodes a clientbound Synchronize Player Position (`play_cb_position`) packet
/// for both 1.20.2–1.21.1 and 1.21.2+ protocol layouts.
#[allow(clippy::too_many_arguments)]
pub fn encode_cb_position(
    packet_id: i32,
    protocol: i32,
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
    teleport_id: i32,
) -> Packet {
    let mut w = Writer::new();
    if protocol < p::V1_21_2 {
        w.bytes(&x.to_be_bytes())
            .bytes(&y.to_be_bytes())
            .bytes(&z.to_be_bytes())
            .bytes(&yaw.to_be_bytes())
            .bytes(&pitch.to_be_bytes())
            .bytes(&[0u8])
            .varint(teleport_id);
    } else {
        w.varint(teleport_id)
            .bytes(&x.to_be_bytes())
            .bytes(&y.to_be_bytes())
            .bytes(&z.to_be_bytes())
            .bytes(&0.0f64.to_be_bytes())
            .bytes(&0.0f64.to_be_bytes())
            .bytes(&0.0f64.to_be_bytes())
            .bytes(&yaw.to_be_bytes())
            .bytes(&pitch.to_be_bytes())
            .bytes(&0u32.to_be_bytes());
    }
    w.packet(packet_id)
}

/// Parses `play_cb_abilities` and returns whether flight is allowed (`flying | allow_flying | creative`).
pub fn parse_cb_abilities(data: &[u8]) -> Option<bool> {
    let &flags = data.first()?;
    Some((flags & (0x02 | 0x04 | 0x08)) != 0)
}

/// Parses `play_cb_game_state_change` (`game_event`), returning `Some(gamemode)` for event 3.
pub fn parse_cb_game_event_gamemode(data: &[u8]) -> Option<u8> {
    if data.len() < 5 || data[0] != 3 {
        return None;
    }
    let val = f32::from_be_bytes(data[1..5].try_into().ok()?);
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    Some(val.round() as u8)
}

/// Parses the leading `entity_id` VarInt from `play_cb_entity_velocity`.
pub fn parse_cb_entity_velocity_id(data: &[u8]) -> Option<i32> {
    Reader::new(data).varint().ok()
}

/// Parses `game_mode` from `play_cb_respawn`.
pub fn parse_cb_respawn_gamemode(data: &[u8], protocol: i32) -> Option<u8> {
    let mut r = Reader::new(data);
    if protocol >= p::V1_20_5 {
        r.varint().ok()?;
    } else {
        r.string(32767).ok()?;
    }
    r.string(32767).ok()?; // dimension name
    r.i64().ok()?; // hashed seed
    if protocol >= p::V26_3 {
        u8::try_from(r.varint().ok()?).ok()
    } else {
        Some(r.bytes(1).ok()?[0])
    }
}

/// Parses `(entity_id, entity_type, x, y, z)` from `play_cb_spawn_entity`.
pub fn parse_cb_spawn_entity(data: &[u8]) -> Option<(i32, i32, f64, f64, f64)> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let _uuid = r.bytes(16).ok()?;
    let entity_type = r.varint().ok()?;
    let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    Some((entity_id, entity_type, x, y, z))
}

/// Parses `(entity_id, dx, dy, dz)` in blocks from `play_cb_rel_entity_move` or `play_cb_entity_move_look`
/// for pre-26.3 protocols (`764..=776`).
pub fn parse_cb_entity_rel_move(data: &[u8]) -> Option<(i32, f64, f64, f64)> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let dx = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
    let dy = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
    let dz = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
    Some((entity_id, dx, dy, dz))
}

const MAX_MOVEMENT_STEPS: usize = 64;

/// Parses `(entity_id, dx, dy, dz)` in blocks from `play_cb_rel_entity_move` or `play_cb_entity_move_look`
/// across pre-26.3 (`3 x i16`) and 26.3+ (`packed_props: VarInt` + `VecDelta` linear/stepped) layouts.
pub fn parse_cb_entity_rel_move_for_protocol(
    data: &[u8],
    protocol: i32,
) -> Option<(i32, f64, f64, f64)> {
    if protocol < p::V26_3 {
        return parse_cb_entity_rel_move(data);
    }
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let packed_props = r.varint().ok()?;
    let step_count = ((packed_props as u32) >> 1) as usize;
    if step_count == 0 {
        let dx = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
        let dy = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
        let dz = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
        return Some((entity_id, dx, dy, dz));
    }
    if step_count > MAX_MOVEMENT_STEPS {
        return None;
    }
    let mut sx = 0_i64;
    let mut sy = 0_i64;
    let mut sz = 0_i64;
    for _ in 0..step_count {
        let _ticks = r.varint().ok()?;
        sx += i64::from(i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?));
        sy += i64::from(i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?));
        sz += i64::from(i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?));
    }
    Some((
        entity_id,
        sx as f64 / 4096.0,
        sy as f64 / 4096.0,
        sz as f64 / 4096.0,
    ))
}

/// Parses `(entity_id, pos)` from `play_cb_entity_teleport` across 1.20.2–1.21.1 and 1.21.2+ layouts.
pub fn parse_cb_entity_teleport(data: &[u8], protocol: i32) -> Option<(i32, ServerPosition)> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    if protocol < p::V1_21_2 {
        Some((
            entity_id,
            ServerPosition {
                x,
                y,
                z,
                rel_x: false,
                rel_y: false,
                rel_z: false,
            },
        ))
    } else {
        let _vx = r.bytes(8).ok()?;
        let _vy = r.bytes(8).ok()?;
        let _vz = r.bytes(8).ok()?;
        let _yaw = r.bytes(4).ok()?;
        let _pitch = r.bytes(4).ok()?;
        let flags = u32::from_be_bytes(r.bytes(4).ok()?.try_into().ok()?);
        Some((
            entity_id,
            ServerPosition {
                x,
                y,
                z,
                rel_x: (flags & 0x01) != 0,
                rel_y: (flags & 0x02) != 0,
                rel_z: (flags & 0x04) != 0,
            },
        ))
    }
}

/// Parses `(entity_id, x, y, z)` from 1.21.2–26.2 `play_cb_entity_position_sync`.
pub fn parse_cb_entity_position_sync(data: &[u8]) -> Option<(i32, f64, f64, f64)> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    Some((entity_id, x, y, z))
}

/// Parses `(entity_id, x, y, z)` from `play_cb_entity_position_sync` across 1.21.2–26.2
/// (`PositionMoveRotation`) and 26.3+ (`PositionPath`: `LINEAR` or `STEPPED`) layouts.
pub fn parse_cb_entity_position_sync_for_protocol(
    data: &[u8],
    protocol: i32,
) -> Option<(i32, f64, f64, f64)> {
    if protocol < p::V26_3 {
        return parse_cb_entity_position_sync(data);
    }
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let path_type = r.varint().ok()?;
    match path_type {
        0 => {
            let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
            let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
            let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
            if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                return None;
            }
            Some((entity_id, x, y, z))
        }
        1 => {
            let count = r.varint().ok()?;
            if !(1..=MAX_MOVEMENT_STEPS as i32).contains(&count) {
                return None;
            }
            let mut last = None;
            for _ in 0..count {
                let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
                let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
                let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
                let _ticks = r.varint().ok()?;
                if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                    return None;
                }
                last = Some((x, y, z));
            }
            let (x, y, z) = last?;
            Some((entity_id, x, y, z))
        }
        _ => None,
    }
}

/// Parses entity IDs from `play_cb_remove_entities`.
pub fn parse_cb_remove_entities(data: &[u8]) -> Option<Vec<i32>> {
    let mut r = Reader::new(data);
    let count = r.varint().ok()?;
    if !(0..=65536).contains(&count) {
        return None;
    }
    let mut ids = Vec::with_capacity((count as usize).min(r.remaining().len()));
    for _ in 0..count {
        ids.push(r.varint().ok()?);
    }
    Some(ids)
}

/// Parses the target `entity_id` from a pre-26.1 `play_sb_interact` packet when `action == 1` (Attack).
pub fn parse_sb_interact_attack(data: &[u8], protocol: i32) -> Option<i32> {
    if protocol >= p::V26_1 {
        return None;
    }
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let action = r.varint().ok()?;
    (action == 1).then_some(entity_id)
}

/// Parses the target `entity_id` from a 26.1+ `play_sb_attack` packet.
pub fn parse_sb_attack(data: &[u8]) -> Option<i32> {
    Reader::new(data).varint().ok()
}

/// Parses the leading `entity_id` VarInt from `play_cb_entity_metadata`.
pub fn parse_cb_entity_metadata_id(data: &[u8]) -> Option<i32> {
    Reader::new(data).varint().ok()
}

/// Fast-path leading VarInt reader (e.g. `entity_id`) to filter out non-self packets without allocating.
pub fn parse_leading_varint(data: &[u8]) -> Option<i32> {
    Reader::new(data).varint().ok()
}

/// Decoded `play_cb_entity_effect` payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityEffectPacket {
    pub entity_id: i32,
    pub effect_id: i32,
    pub amplifier: u8,
    pub duration_ticks: i32,
}

/// Parses `play_cb_entity_effect` across 1.20.2–1.20.4 (`i8` amplifier) and 1.20.5+ (VarInt amplifier).
pub fn parse_cb_entity_effect(data: &[u8], protocol: i32) -> Option<EntityEffectPacket> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let effect_id = normalize_effect_id(r.varint().ok()?, protocol)?;
    let amplifier = if protocol < p::V1_20_5 {
        r.bytes(1).ok()?[0]
    } else {
        r.varint().ok()?.clamp(0, 255) as u8
    };
    let duration_ticks = r.varint().ok()?;
    Some(EntityEffectPacket {
        entity_id,
        effect_id,
        amplifier,
        duration_ticks,
    })
}

/// Before 1.20.5 mob effects had explicit 1-based registry ids (speed = 1); from 1.20.5 they
/// are 0-based (speed = 0). Returns the 0-based id used by [`super::effect_id`].
fn normalize_effect_id(raw: i32, protocol: i32) -> Option<i32> {
    if protocol < p::V1_20_5 {
        raw.checked_sub(1)
    } else {
        Some(raw)
    }
}

/// Parses `(entity_id, effect_id)` from `play_cb_remove_entity_effect` (0-based effect id).
pub fn parse_cb_remove_entity_effect(data: &[u8], protocol: i32) -> Option<(i32, i32)> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let effect_id = normalize_effect_id(r.varint().ok()?, protocol)?;
    Some((entity_id, effect_id))
}

/// Movement- and reach-relevant player attributes tracked from `play_cb_update_attributes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributeKind {
    EntityInteractionRange,
    BlockInteractionRange,
    BlockBreakSpeed,
    MiningEfficiency,
    MovementSpeed,
    JumpStrength,
    Gravity,
    StepHeight,
    SafeFallDistance,
    MovementEfficiency,
    WaterMovementEfficiency,
}

const MAX_ATTRIBUTE_PROPERTIES: i32 = 128;
const MAX_ATTRIBUTE_MODIFIERS: i32 = 256;

fn map_attribute_name(name: &str) -> Option<AttributeKind> {
    let key = name.strip_prefix("minecraft:").unwrap_or(name);
    let key = key
        .strip_prefix("generic.")
        .or_else(|| key.strip_prefix("player."))
        .unwrap_or(key);
    match key {
        "entity_interaction_range" => Some(AttributeKind::EntityInteractionRange),
        "block_interaction_range" => Some(AttributeKind::BlockInteractionRange),
        "block_break_speed" => Some(AttributeKind::BlockBreakSpeed),
        "mining_efficiency" => Some(AttributeKind::MiningEfficiency),
        "movement_speed" => Some(AttributeKind::MovementSpeed),
        "jump_strength" => Some(AttributeKind::JumpStrength),
        "gravity" => Some(AttributeKind::Gravity),
        "step_height" => Some(AttributeKind::StepHeight),
        "safe_fall_distance" => Some(AttributeKind::SafeFallDistance),
        "movement_efficiency" => Some(AttributeKind::MovementEfficiency),
        "water_movement_efficiency" => Some(AttributeKind::WaterMovementEfficiency),
        _ => None,
    }
}

fn map_attribute_id(protocol: i32, id: i32) -> Option<AttributeKind> {
    if protocol == p::V1_20_5 {
        match id {
            5 => Some(AttributeKind::BlockBreakSpeed),
            6 => Some(AttributeKind::BlockInteractionRange),
            7 => Some(AttributeKind::EntityInteractionRange),
            11 => Some(AttributeKind::Gravity),
            12 => Some(AttributeKind::JumpStrength),
            17 => Some(AttributeKind::MovementSpeed),
            18 => Some(AttributeKind::SafeFallDistance),
            21 => Some(AttributeKind::StepHeight),
            _ => None,
        }
    } else if protocol == p::V1_21 {
        // 767 (1.21 - 1.21.1): burning_time (7), explosion_knockback_resistance (8) inserted before entity_interaction_range (9)
        match id {
            5 => Some(AttributeKind::BlockBreakSpeed),
            6 => Some(AttributeKind::BlockInteractionRange),
            9 => Some(AttributeKind::EntityInteractionRange),
            13 => Some(AttributeKind::Gravity),
            14 => Some(AttributeKind::JumpStrength),
            19 => Some(AttributeKind::MiningEfficiency),
            20 => Some(AttributeKind::MovementEfficiency),
            21 => Some(AttributeKind::MovementSpeed),
            23 => Some(AttributeKind::SafeFallDistance),
            27 => Some(AttributeKind::StepHeight),
            30 => Some(AttributeKind::WaterMovementEfficiency),
            _ => None,
        }
    } else if protocol < p::V1_21_6 {
        // 768..=770 (1.21.2 - 1.21.5): tempt_range inserted at 30
        match id {
            5 => Some(AttributeKind::BlockBreakSpeed),
            6 => Some(AttributeKind::BlockInteractionRange),
            9 => Some(AttributeKind::EntityInteractionRange),
            13 => Some(AttributeKind::Gravity),
            14 => Some(AttributeKind::JumpStrength),
            19 => Some(AttributeKind::MiningEfficiency),
            20 => Some(AttributeKind::MovementEfficiency),
            21 => Some(AttributeKind::MovementSpeed),
            23 => Some(AttributeKind::SafeFallDistance),
            27 => Some(AttributeKind::StepHeight),
            31 => Some(AttributeKind::WaterMovementEfficiency),
            _ => None,
        }
    } else if protocol < p::V26_2 {
        // 771..=775 (1.21.6 - 26.1): camera_distance inserted at 8
        match id {
            5 => Some(AttributeKind::BlockBreakSpeed),
            6 => Some(AttributeKind::BlockInteractionRange),
            10 => Some(AttributeKind::EntityInteractionRange),
            14 => Some(AttributeKind::Gravity),
            15 => Some(AttributeKind::JumpStrength),
            20 => Some(AttributeKind::MiningEfficiency),
            21 => Some(AttributeKind::MovementEfficiency),
            22 => Some(AttributeKind::MovementSpeed),
            24 => Some(AttributeKind::SafeFallDistance),
            28 => Some(AttributeKind::StepHeight),
            32 => Some(AttributeKind::WaterMovementEfficiency),
            _ => None,
        }
    } else {
        // 776+ (26.2 - 26.3): verified against Mojang 26.2/26.3 registries.json
        match id {
            7 => Some(AttributeKind::BlockBreakSpeed),
            8 => Some(AttributeKind::BlockInteractionRange),
            13 => Some(AttributeKind::EntityInteractionRange),
            18 => Some(AttributeKind::Gravity),
            19 => Some(AttributeKind::JumpStrength),
            24 => Some(AttributeKind::MiningEfficiency),
            25 => Some(AttributeKind::MovementEfficiency),
            26 => Some(AttributeKind::MovementSpeed),
            29 => Some(AttributeKind::SafeFallDistance),
            33 => Some(AttributeKind::StepHeight),
            37 => Some(AttributeKind::WaterMovementEfficiency),
            _ => None,
        }
    }
}

/// Parses `play_cb_update_attributes`, computing final values (base + modifiers) for movement-relevant attributes.
pub fn parse_cb_update_attributes(
    data: &[u8],
    protocol: i32,
) -> Option<(i32, Vec<(AttributeKind, f64)>)> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let prop_count = r.varint().ok()?;
    if !(0..=MAX_ATTRIBUTE_PROPERTIES).contains(&prop_count) {
        return None;
    }
    let mut updates = Vec::new();
    for _ in 0..prop_count {
        let kind = if protocol < p::V1_20_5 {
            let name = r.string(256).ok()?;
            map_attribute_name(&name)
        } else {
            let id = r.varint().ok()?;
            map_attribute_id(protocol, id)
        };
        let base = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let mod_count = r.varint().ok()?;
        if !(0..=MAX_ATTRIBUTE_MODIFIERS).contains(&mod_count) {
            return None;
        }
        let mut add_sum = 0.0_f64;
        let mut mul_base_sum = 0.0_f64;
        let mut mul_total_prod = 1.0_f64;
        for _ in 0..mod_count {
            if protocol < p::V1_21 {
                r.bytes(16).ok()?;
            } else {
                r.string(256).ok()?;
            }
            let amount = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
            let op = r.bytes(1).ok()?[0];
            if amount.is_finite() {
                match op {
                    0 => add_sum += amount,
                    1 => mul_base_sum += amount,
                    2 => mul_total_prod *= 1.0 + amount,
                    _ => {}
                }
            }
        }
        if let Some(k) = kind
            && base.is_finite()
        {
            let v0 = base + add_sum;
            let v1 = v0 + v0 * mul_base_sum;
            let final_val = v1 * mul_total_prod;
            if final_val.is_finite() {
                updates.push((k, final_val));
            }
        }
    }
    Some((entity_id, updates))
}

/// Extracted player flag bytes from `play_cb_entity_metadata`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityMetadataFlags {
    pub entity_id: i32,
    /// Metadata index 0 (`shared_flags`): 0x10 = swimming, 0x80 = fall flying (elytra).
    pub shared_flags: Option<u8>,
    /// Metadata index 8 (`living_entity_flags`): 0x04 = spin attack (riptide).
    pub living_flags: Option<u8>,
}

const MAX_METADATA_ENTRIES: usize = 64;
const MAX_NBT_DEPTH: usize = 32;
const MAX_NBT_ELEMENTS: usize = 4096;
const MAX_NBT_STEPS: usize = 4096;

fn skip_varlong(r: &mut Reader<'_>) -> Option<()> {
    for _ in 0..10 {
        let b = r.bytes(1).ok()?[0];
        if (b & 0x80) == 0 {
            return Some(());
        }
    }
    None
}

fn skip_mc_string(r: &mut Reader<'_>) -> Option<()> {
    let len = r.varint().ok()?;
    if !(0..=32767 * 4).contains(&len) {
        return None;
    }
    r.bytes(len as usize).ok()?;
    Some(())
}

fn skip_nbt_payload(
    r: &mut Reader<'_>,
    tag_type: u8,
    depth: usize,
    steps: &mut usize,
) -> Option<()> {
    if depth > MAX_NBT_DEPTH || *steps >= MAX_NBT_STEPS {
        return None;
    }
    *steps += 1;
    match tag_type {
        0 => Some(()),
        1 => {
            r.bytes(1).ok()?;
            Some(())
        }
        2 => {
            r.bytes(2).ok()?;
            Some(())
        }
        3 | 5 => {
            r.bytes(4).ok()?;
            Some(())
        }
        4 | 6 => {
            r.bytes(8).ok()?;
            Some(())
        }
        7 => {
            let len = r.i32().ok()?;
            if !(0..=MAX_NBT_ELEMENTS as i32).contains(&len) {
                return None;
            }
            r.bytes(len as usize).ok()?;
            Some(())
        }
        8 => {
            let len = r.u16().ok()? as usize;
            r.bytes(len).ok()?;
            Some(())
        }
        9 => {
            let elem_type = r.bytes(1).ok()?[0];
            let len = r.i32().ok()?;
            if !(0..=MAX_NBT_ELEMENTS as i32).contains(&len) {
                return None;
            }
            if elem_type == 0 && len > 0 {
                return None;
            }
            for _ in 0..len {
                skip_nbt_payload(r, elem_type, depth + 1, steps)?;
            }
            Some(())
        }
        10 => {
            for _ in 0..MAX_NBT_ELEMENTS {
                let child_type = r.bytes(1).ok()?[0];
                if child_type == 0 {
                    return Some(());
                }
                let name_len = r.u16().ok()? as usize;
                r.bytes(name_len).ok()?;
                skip_nbt_payload(r, child_type, depth + 1, steps)?;
            }
            None
        }
        11 => {
            let len = r.i32().ok()?;
            if !(0..=MAX_NBT_ELEMENTS as i32).contains(&len) {
                return None;
            }
            r.bytes((len as usize).checked_mul(4)?).ok()?;
            Some(())
        }
        12 => {
            let len = r.i32().ok()?;
            if !(0..=MAX_NBT_ELEMENTS as i32).contains(&len) {
                return None;
            }
            r.bytes((len as usize).checked_mul(8)?).ok()?;
            Some(())
        }
        _ => None,
    }
}

fn skip_anonymous_nbt(r: &mut Reader<'_>) -> Option<()> {
    let root_type = r.bytes(1).ok()?[0];
    if root_type == 0 {
        return Some(());
    }
    let mut steps = 0usize;
    skip_nbt_payload(r, root_type, 0, &mut steps)
}

fn skip_metadata_value(r: &mut Reader<'_>, type_id: i32, protocol: i32) -> Option<()> {
    match type_id {
        0 => {
            r.bytes(1).ok()?;
        }
        1 => {
            r.varint().ok()?;
        }
        2 => {
            skip_varlong(r)?;
        }
        3 => {
            r.bytes(4).ok()?;
        }
        4 => {
            r.string(32767).ok()?;
        }
        5 => {
            if protocol < p::V1_20_3 {
                r.string(262144).ok()?;
            } else {
                skip_anonymous_nbt(r)?;
            }
        }
        6 => {
            if r.bool().ok()? {
                if protocol < p::V1_20_3 {
                    r.string(262144).ok()?;
                } else {
                    skip_anonymous_nbt(r)?;
                }
            }
        }
        8 => {
            r.bytes(1).ok()?;
        }
        9 => {
            r.bytes(12).ok()?;
        }
        10 => {
            r.bytes(8).ok()?;
        }
        11 => {
            if r.bool().ok()? {
                r.bytes(8).ok()?;
            }
        }
        12 | 14 | 15 => {
            r.varint().ok()?;
        }
        13 => {
            if r.bool().ok()? {
                r.bytes(16).ok()?;
            }
        }
        16 if protocol < p::V1_21_9 => {
            skip_anonymous_nbt(r)?;
        }
        // villager_data: 3 varints (id 18 on 764-765 and 773+, id 19 on 766-772)
        18 if !(p::V1_20_5..p::V1_21_9).contains(&protocol) => {
            r.varint().ok()?;
            r.varint().ok()?;
            r.varint().ok()?;
        }
        19 if (p::V1_20_5..p::V1_21_9).contains(&protocol) => {
            r.varint().ok()?;
            r.varint().ok()?;
            r.varint().ok()?;
        }
        // optional_unsigned_int & pose: single varint (19/20 on 764-765 & 773+, 20/21 on 766-772)
        19 | 20 if !(p::V1_20_5..p::V1_21_9).contains(&protocol) => {
            r.varint().ok()?;
        }
        20 | 21 if (p::V1_20_5..p::V1_21_9).contains(&protocol) => {
            r.varint().ok()?;
        }
        _ => return None,
    }
    Some(())
}

/// Parses `play_cb_entity_metadata`, extracting index 0 (`shared_flags`) and index 8 (`living_entity_flags`).
///
/// Stops scanning safely if an unsupported complex metadata type (such as `slot` or `particle`) is
/// encountered, returning any flags already extracted before it.
pub fn parse_cb_entity_metadata_flags(data: &[u8], protocol: i32) -> Option<EntityMetadataFlags> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let mut shared_flags = None;
    let mut living_flags = None;

    for _ in 0..MAX_METADATA_ENTRIES {
        let Some(idx_bytes) = r.bytes(1).ok() else {
            break;
        };
        let index = idx_bytes[0];
        if index == 0xFF {
            break;
        }
        let Ok(type_id) = r.varint() else {
            break;
        };
        if index == 0 && type_id == 0 {
            let Ok(b) = r.bytes(1) else {
                break;
            };
            shared_flags = Some(b[0]);
        } else if index == 8 && type_id == 0 {
            let Ok(b) = r.bytes(1) else {
                break;
            };
            living_flags = Some(b[0]);
        } else if skip_metadata_value(&mut r, type_id, protocol).is_none() {
            break;
        }
        if shared_flags.is_some() && living_flags.is_some() {
            break;
        }
    }

    if shared_flags.is_none() && living_flags.is_none() {
        return None;
    }
    Some(EntityMetadataFlags {
        entity_id,
        shared_flags,
        living_flags,
    })
}

const MAX_PASSENGERS: i32 = 64;

/// Parses `(vehicle_entity_id, passenger_entity_ids)` from `play_cb_set_passengers`.
pub fn parse_cb_set_passengers(data: &[u8]) -> Option<(i32, Vec<i32>)> {
    let mut r = Reader::new(data);
    let vehicle_id = r.varint().ok()?;
    let count = r.varint().ok()?;
    if !(0..=MAX_PASSENGERS).contains(&count) {
        return None;
    }
    let mut passengers = Vec::with_capacity((count as usize).min(r.remaining().len()));
    for _ in 0..count {
        passengers.push(r.varint().ok()?);
    }
    Some((vehicle_id, passengers))
}

const MAX_EXPLOSION_RECORDS: i32 = 65536;

/// Parses player knockback `(vx, vy, vz)` from `play_cb_explosion`.
///
/// Returns `Some(Some((kx, ky, kz)))` if the explosion applies non-zero knockback to the player,
/// `Some(None)` if valid but no knockback applies, and `None` on malformed/truncated packets.
pub fn parse_cb_explosion(data: &[u8], protocol: i32) -> Option<Option<(f64, f64, f64)>> {
    let mut r = Reader::new(data);
    // Center x, y, z (3 x f64)
    r.bytes(24).ok()?;
    if protocol < p::V1_21_2 {
        // radius (f32)
        r.bytes(4).ok()?;
        let count = r.varint().ok()?;
        if !(0..=MAX_EXPLOSION_RECORDS).contains(&count) {
            return None;
        }
        let skip = (count as usize).checked_mul(3)?;
        r.bytes(skip).ok()?;
        let kx = f32::from_be_bytes(r.bytes(4).ok()?.try_into().ok()?) as f64;
        let ky = f32::from_be_bytes(r.bytes(4).ok()?.try_into().ok()?) as f64;
        let kz = f32::from_be_bytes(r.bytes(4).ok()?.try_into().ok()?) as f64;
        if !kx.is_finite() || !ky.is_finite() || !kz.is_finite() {
            return None;
        }
        if kx == 0.0 && ky == 0.0 && kz == 0.0 {
            Some(None)
        } else {
            Some(Some((kx, ky, kz)))
        }
    } else {
        if protocol >= p::V1_21_9 {
            // radius (f32) + block_count (i32)
            r.bytes(8).ok()?;
        }
        let has_kb = r.bool().ok()?;
        if !has_kb {
            return Some(None);
        }
        let kx = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let ky = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let kz = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        if !kx.is_finite() || !ky.is_finite() || !kz.is_finite() {
            return None;
        }
        if kx == 0.0 && ky == 0.0 && kz == 0.0 {
            Some(None)
        } else {
            Some(Some((kx, ky, kz)))
        }
    }
}

/// Decodes a 1.21.9+ (`773+`) `LpVec3` compressed vector into `(x, y, z)` in blocks/tick.
pub fn parse_lp_vec3(r: &mut Reader<'_>) -> Option<(f64, f64, f64)> {
    let lowest = r.bytes(1).ok()?[0];
    if lowest == 0 {
        return Some((0.0, 0.0, 0.0));
    }
    let middle = r.bytes(1).ok()?[0];
    let highest = u32::from_be_bytes(r.bytes(4).ok()?.try_into().ok()?);
    let packed: u64 = (u64::from(highest) << 16) | (u64::from(middle) << 8) | u64::from(lowest);
    let mut scale: u64 = u64::from(lowest & 0x03);
    if (lowest & 0x04) != 0 {
        let ext = r.varint().ok()?;
        scale |= u64::from(ext as u32) << 2;
    }
    let scale_f = scale as f64;
    let unpack = |v: u64| -> f64 { ((v & 0x7FFF).min(32766) as f64) * 2.0 / 32766.0 - 1.0 };
    let x = unpack(packed >> 3) * scale_f;
    let y = unpack(packed >> 18) * scale_f;
    let z = unpack(packed >> 33) * scale_f;
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    Some((x, y, z))
}

/// Parses `(entity_id, vx, vy, vz)` in blocks/tick from `play_cb_entity_velocity` across
/// pre-1.21.9 (`3 x i16 / 8000.0`) and 1.21.9+ (`LpVec3`) layouts.
pub fn parse_cb_entity_velocity(data: &[u8], protocol: i32) -> Option<(i32, f64, f64, f64)> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    if protocol < p::V1_21_9 {
        let vx = f64::from(i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?)) / 8000.0;
        let vy = f64::from(i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?)) / 8000.0;
        let vz = f64::from(i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?)) / 8000.0;
        Some((entity_id, vx, vy, vz))
    } else {
        let (vx, vy, vz) = parse_lp_vec3(&mut r)?;
        Some((entity_id, vx, vy, vz))
    }
}

/// Scans a `play_cb_entity_metadata` packet for a Slime / Magma Cube size entry
/// (metadata index `16`, serializer `1` VarInt), returning `(entity_id, clamped_size)`.
pub fn parse_cb_entity_metadata_slime_size(data: &[u8], protocol: i32) -> Option<(i32, u8)> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let pose_serializer = if (p::V1_20_5..p::V1_21_9).contains(&protocol) {
        21
    } else {
        20
    };
    let opt_uint_serializer = if (p::V1_20_5..p::V1_21_9).contains(&protocol) {
        20
    } else {
        19
    };
    let particles_serializer = if protocol >= p::V1_21_9 {
        Some(17)
    } else if protocol >= p::V1_20_5 {
        Some(18)
    } else {
        None
    };

    for _ in 0..64 {
        let index = r.bytes(1).ok()?[0];
        if index == 0xFF {
            return None;
        }
        let serializer = r.varint().ok()?;
        if index == 16 && serializer == 1 {
            let raw_size = r.varint().ok()?;
            let clamped = raw_size.clamp(1, i32::from(super::entities::MAX_SLIME_SIZE)) as u8;
            return Some((entity_id, clamped));
        }
        match serializer {
            0 | 8 => {
                r.bytes(1).ok()?;
            }
            1 | 12 | 14 | 15 => {
                r.varint().ok()?;
            }
            2 => skip_varlong(&mut r)?,
            3 => {
                r.bytes(4).ok()?;
            }
            4 => skip_mc_string(&mut r)?,
            5 => {
                if protocol < p::V1_20_3 {
                    skip_mc_string(&mut r)?;
                } else {
                    skip_anonymous_nbt(&mut r)?;
                }
            }
            6 => {
                if r.bool().ok()? {
                    if protocol < p::V1_20_3 {
                        skip_mc_string(&mut r)?;
                    } else {
                        skip_anonymous_nbt(&mut r)?;
                    }
                }
            }
            9 => {
                r.bytes(12).ok()?;
            }
            10 => {
                r.bytes(8).ok()?;
            }
            11 => {
                if r.bool().ok()? {
                    r.bytes(8).ok()?;
                }
            }
            13 => {
                if r.bool().ok()? {
                    r.bytes(16).ok()?;
                }
            }
            16 if protocol < p::V1_21_9 => {
                skip_anonymous_nbt(&mut r)?;
            }
            s if s == pose_serializer || s == opt_uint_serializer => {
                r.varint().ok()?;
            }
            s if Some(s) == particles_serializer => {
                // Skip empty potion particle lists (the common case for slimes); bail on non-empty.
                let count = r.varint().ok()?;
                if count != 0 {
                    return None;
                }
            }
            _ => return None,
        }
    }
    None
}

/// Parses sneaking state changes from pre-1.21.6 `play_sb_entity_action`
/// (`0 = start_sneaking`, `1 = stop_sneaking`). Returns `None` on 1.21.6+ where sneak
/// moved exclusively to `play_sb_player_input`.
pub fn parse_sb_entity_action_sneak(data: &[u8], protocol: i32) -> Option<bool> {
    if protocol >= p::V1_21_6 {
        return None;
    }
    let mut r = Reader::new(data);
    let _entity_id = r.varint().ok()?;
    let action_id = r.varint().ok()?;
    match action_id {
        0 => Some(true),
        1 => Some(false),
        _ => None,
    }
}

/// Parses the sneak (`shift`, bit `0x20`) bit from 1.21.2+ `play_sb_player_input`.
pub fn parse_sb_player_input_sneak(data: &[u8]) -> Option<bool> {
    let &flags = data.first()?;
    Some((flags & 0x20) != 0)
}

/// Parses the leading `status` VarInt from `play_sb_player_action` (`block_dig`).
/// (`0 = start_digging`, `1 = cancel_digging`, `2 = finish_digging`).
pub fn parse_sb_player_action_status(data: &[u8]) -> Option<i32> {
    Reader::new(data).varint().ok()
}

/// Parses `play_sb_player_action` and normalizes digging actions onto the pre-26.3 status codes
/// expected by [`super::AntiCheatState::on_player_action`] (`0 = start`, `1 = abort`, `2 = stop`).
///
/// Protocol 777 (26.3) inserted `CHANGE_DESTROY_DIRECTION` at ordinal 1, shifting
/// `ABORT_DESTROY_BLOCK` to 2 and `STOP_DESTROY_BLOCK` to 3.
pub fn parse_sb_player_action_dig_status(data: &[u8], protocol: i32) -> Option<i32> {
    Some(normalize_player_action_status(
        parse_sb_player_action_status(data)?,
        protocol,
    ))
}

/// Maps a serverbound `player_action` status to the pre-26.3 numbering (0 start, 1 abort,
/// 2 stop, 3 drop all, 4 drop item, 5 release use item, 6 swap hands, 7 stab).
/// 26.3 inserted `CHANGE_DESTROY_DIRECTION` at ordinal 1 (mapped to 0, "still digging") and
/// shifted every later action up by one.
pub fn normalize_player_action_status(raw: i32, protocol: i32) -> i32 {
    if protocol >= p::V26_3 {
        match raw {
            0 | 1 => 0,
            other if other > 1 => other - 1,
            other => other,
        }
    } else {
        raw
    }
}

/// Parses the leading `window_id` VarInt from `play_cb_open_screen`.
pub fn parse_cb_open_screen_window_id(data: &[u8]) -> Option<i32> {
    Reader::new(data).varint().ok()
}

/// Parses the `window_id` from `play_cb_container_close` or `play_sb_container_close`
/// (`u8` before 1.21.2, `VarInt` on 1.21.2+).
pub fn parse_container_close_window_id(data: &[u8], protocol: i32) -> Option<i32> {
    let mut r = Reader::new(data);
    if protocol < p::V1_21_2 {
        Some(i32::from(r.bytes(1).ok()?[0]))
    } else {
        r.varint().ok()
    }
}

/// Encodes a clientbound Play `ping` packet (`play_cb_ping`) carrying a 32-bit transaction ID.
pub fn encode_cb_ping(packet_id: i32, id: i32) -> Packet {
    let mut w = Writer::new();
    w.bytes(&id.to_be_bytes());
    w.packet(packet_id)
}

/// Parses the 32-bit transaction ID from a serverbound Play `pong` packet (`play_sb_pong`).
pub fn parse_sb_pong(data: &[u8]) -> Option<i32> {
    if data.len() < 4 {
        return None;
    }
    Some(i32::from_be_bytes(data[0..4].try_into().ok()?))
}

/// Decoded serverbound `vehicle_move` (`play_sb_vehicle_move`) payload.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleMovePacket {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
    /// Trailing `on_ground` boolean present on 1.21.4+ (also parsed if present on 1.21.2+).
    pub on_ground: Option<bool>,
}

/// Parses serverbound `vehicle_move` (`x, y, z, yaw, pitch`, plus optional trailing `on_ground`).
pub fn parse_sb_vehicle_move(data: &[u8], protocol: i32) -> Option<VehicleMovePacket> {
    if data.len() < 32 {
        return None;
    }
    let x = f64::from_be_bytes(data[0..8].try_into().ok()?);
    let y = f64::from_be_bytes(data[8..16].try_into().ok()?);
    let z = f64::from_be_bytes(data[16..24].try_into().ok()?);
    let yaw = f32::from_be_bytes(data[24..28].try_into().ok()?);
    let pitch = f32::from_be_bytes(data[28..32].try_into().ok()?);
    let on_ground = if protocol >= p::V1_21_2 {
        data.get(32).map(|&b| b != 0)
    } else {
        None
    };
    Some(VehicleMovePacket {
        x,
        y,
        z,
        yaw,
        pitch,
        on_ground,
    })
}

/// Parses `(x, y, z)` from clientbound `vehicle_move` (`play_cb_vehicle_move`).
pub fn parse_cb_vehicle_move(data: &[u8]) -> Option<(f64, f64, f64)> {
    if data.len() < 32 {
        return None;
    }
    let x = f64::from_be_bytes(data[0..8].try_into().ok()?);
    let y = f64::from_be_bytes(data[8..16].try_into().ok()?);
    let z = f64::from_be_bytes(data[16..24].try_into().ok()?);
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    Some((x, y, z))
}

/// Encodes a clientbound `vehicle_move` (`play_cb_vehicle_move`) setback packet.
pub fn encode_cb_vehicle_move(
    packet_id: i32,
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
) -> Packet {
    let mut w = Writer::new();
    w.bytes(&x.to_be_bytes())
        .bytes(&y.to_be_bytes())
        .bytes(&z.to_be_bytes())
        .bytes(&yaw.to_be_bytes())
        .bytes(&pitch.to_be_bytes());
    w.packet(packet_id)
}

/// Parses the leading `hand` VarInt (`0` = main hand, `1` = offhand) from `play_sb_use_item`.
pub fn parse_sb_use_item_hand(data: &[u8]) -> Option<i32> {
    Reader::new(data).varint().ok()
}

/// Parses `(window_id, slot, item_id)` from clientbound `container_set_slot` (`play_cb_container_set_slot`).
///
/// `item_id` is `None` when the slot is cleared/empty.
pub fn parse_cb_container_set_slot(data: &[u8], protocol: i32) -> Option<(i32, i16, Option<i32>)> {
    let mut r = Reader::new(data);
    let window_id = if protocol < p::V1_21_2 {
        i32::from(r.bytes(1).ok()?[0] as i8)
    } else {
        r.varint().ok()?
    };
    let _state_id = r.varint().ok()?;
    let slot = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?);
    let item_id = if protocol < p::V1_20_5 {
        let present = r.bool().ok()?;
        if present {
            Some(r.varint().ok()?)
        } else {
            None
        }
    } else {
        let count = r.varint().ok()?;
        if count > 0 {
            Some(r.varint().ok()?)
        } else {
            None
        }
    };
    Some((window_id, slot, item_id))
}
