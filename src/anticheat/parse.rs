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

/// Parses `(entity_id, x, y, z)` from `play_cb_spawn_entity`.
pub fn parse_cb_spawn_entity(data: &[u8]) -> Option<(i32, f64, f64, f64)> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let _uuid = r.bytes(16).ok()?;
    let _entity_type = r.varint().ok()?;
    let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    Some((entity_id, x, y, z))
}

/// Parses `(entity_id, dx, dy, dz)` in blocks from `play_cb_rel_entity_move` or `play_cb_entity_move_look`.
pub fn parse_cb_entity_rel_move(data: &[u8]) -> Option<(i32, f64, f64, f64)> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let dx = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
    let dy = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
    let dz = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
    Some((entity_id, dx, dy, dz))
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

/// Parses `(entity_id, x, y, z)` from 1.21.2+ `play_cb_entity_position_sync`.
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

/// Parses entity IDs from `play_cb_remove_entities`.
pub fn parse_cb_remove_entities(data: &[u8]) -> Option<Vec<i32>> {
    let mut r = Reader::new(data);
    let count = r.varint().ok()?;
    if !(0..=65536).contains(&count) {
        return None;
    }
    let mut ids = Vec::with_capacity(count as usize);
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
