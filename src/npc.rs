//! Proxy-side NPCs (plugin API 1.6): entity registry data, packet codecs, look math,
//! and serverbound interact/attack/movement parsing.
//!
//! Pure protocol building blocks with no session state or I/O. Unsupported protocols
//! (such as 776 / 26.2 and 777 / 26.3, which lack entity registry ids) return `None` from
//! [`entity_data`] and empty packet lists from the encoders.

use std::sync::atomic::{AtomicI32, Ordering};

use anyhow::Result;
use uuid::Uuid;

use crate::component::{Text, color};
use crate::messages;
use crate::protocol::{Packet, Reader, Writer};
use crate::teams;
use crate::versions::{Ids, ids, p};

/// Base entity id reserved for proxy-side NPCs (`0x7E00_0000 + 2*i` for the player
/// entity and `+ 1` for its optional hologram text display).
pub const ENTITY_ID_BASE: i32 = 0x7E00_0000;

/// Maximum Euclidean distance (blocks) at which `look_at_players` tracks a viewer.
pub const LOOK_RANGE: f64 = 8.0;

/// Player eye height above feet used for look-at angle calculations.
pub const EYE_HEIGHT: f64 = 1.62;

/// Vertical offset of the hologram `text_display` above the NPC's feet.
pub const HOLOGRAM_Y_OFFSET: f64 = 2.05;

const ACT_ADD_PLAYER: u8 = 0x01;
const ACT_LISTED: u8 = 0x08;

const SKIN_PARTS_ALL: u8 = 0x7F;
const META_TYPE_BYTE: i32 = 0;
const META_TYPE_INT: i32 = 1;
const META_TYPE_COMPONENT: i32 = 5;
const META_END: u8 = 0xFF;

const TEXT_DISPLAY_IDX_BILLBOARD: u8 = 15;
const TEXT_DISPLAY_IDX_TEXT: u8 = 23;
const TEXT_DISPLAY_IDX_LINE_WIDTH: u8 = 24;
const TEXT_DISPLAY_IDX_BACKGROUND: u8 = 25;
const BILLBOARD_CENTER: u8 = 3;
const HOLOGRAM_LINE_WIDTH: i32 = 200;
const HOLOGRAM_BACKGROUND: i32 = 0x4000_0000;

static NEXT_NPC_INDEX: AtomicI32 = AtomicI32::new(0);

/// Per-protocol entity registry ids and metadata indices needed to spawn an NPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityData {
    pub player_type: i32,
    pub text_display_type: i32,
    pub skin_index: u8,
}

/// Returns the entity registry data for `protocol`, or `None` if unsupported (including 776, 777).
pub fn entity_data(protocol: i32) -> Option<EntityData> {
    match protocol {
        764 => Some(EntityData {
            player_type: 122,
            text_display_type: 100,
            skin_index: 17,
        }),
        765 => Some(EntityData {
            player_type: 124,
            text_display_type: 101,
            skin_index: 17,
        }),
        766 | 767 => Some(EntityData {
            player_type: 128,
            text_display_type: 105,
            skin_index: 17,
        }),
        768 => Some(EntityData {
            player_type: 148,
            text_display_type: 125,
            skin_index: 17,
        }),
        769 => Some(EntityData {
            player_type: 147,
            text_display_type: 124,
            skin_index: 17,
        }),
        770 => Some(EntityData {
            player_type: 148,
            text_display_type: 125,
            skin_index: 17,
        }),
        771 | 772 => Some(EntityData {
            player_type: 149,
            text_display_type: 126,
            skin_index: 17,
        }),
        773 => Some(EntityData {
            player_type: 151,
            text_display_type: 128,
            skin_index: 16,
        }),
        774 | 775 => Some(EntityData {
            player_type: 155,
            text_display_type: 131,
            skin_index: 16,
        }),
        _ => None,
    }
}

/// Signed Mojang skin `textures` property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skin {
    pub value: String,
    pub signature: String,
}

/// Proxy-side fake player NPC definition and allocated wire identifiers.
#[derive(Debug, Clone, PartialEq)]
pub struct Npc {
    pub plugin: String,
    pub id: String,
    pub server: String,
    pub world: Option<String>,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
    pub skin: Option<Skin>,
    pub hologram: Vec<String>,
    pub look_at_players: bool,
    pub uuid: Uuid,
    pub profile_name: String,
    pub entity_id: i32,
}

impl Npc {
    /// Creates an NPC and allocates its UUID, profile name (`npc_` + 8 hex chars), and
    /// entity id (`0x7E00_0000 + 2*i`) from the global counter.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        plugin: impl Into<String>,
        id: impl Into<String>,
        server: impl Into<String>,
        world: Option<String>,
        x: f64,
        y: f64,
        z: f64,
        yaw: f32,
        pitch: f32,
        skin: Option<Skin>,
        hologram: Vec<String>,
        look_at_players: bool,
    ) -> Self {
        let index = NEXT_NPC_INDEX.fetch_add(1, Ordering::Relaxed);
        let entity_id = ENTITY_ID_BASE.wrapping_add(index.wrapping_mul(2));
        let uuid = Uuid::new_v4();
        let profile_name = prefixed_uuid("npc_", &uuid);
        Self {
            plugin: plugin.into(),
            id: id.into(),
            server: server.into(),
            world,
            x,
            y,
            z,
            yaw,
            pitch,
            skin,
            hologram,
            look_at_players,
            uuid,
            profile_name,
            entity_id,
        }
    }

    /// Entity id of the optional floating `text_display` hologram (`entity_id + 1`).
    pub fn hologram_entity_id(&self) -> i32 {
        self.entity_id + 1
    }

    /// Deterministic UUID distinct from `self.uuid` for the hologram entity.
    pub fn hologram_uuid(&self) -> Uuid {
        let mut bytes = *self.uuid.as_bytes();
        bytes[0] ^= 0x01;
        Uuid::from_bytes(bytes)
    }

    /// Scoreboard team name (`"~npc"` + 8 hex chars of `uuid`) used to hide the player name tag.
    pub fn team_name(&self) -> String {
        prefixed_uuid("~npc", &self.uuid)
    }
}

/// Mouse action parsed from a serverbound interact or attack packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    Left,
    Right,
}

/// Converts a degree angle to Minecraft's signed 8-bit fixed-point rotation (`deg / 360 * 256`).
pub fn angle_byte(deg: f32) -> i8 {
    if !deg.is_finite() {
        return 0;
    }
    ((deg.rem_euclid(360.0) * (256.0 / 360.0)).round() as i32) as i8
}

/// Encodes the full spawn sequence for `npc` on a client with `protocol`.
///
/// Order: PlayerInfoUpdate (add + unlisted) -> SpawnEntity (player) -> Metadata (skin parts) ->
/// HeadRotation -> Teams (add with nametag visibility never) -> optional hologram SpawnEntity + Metadata.
pub fn spawn_packets(npc: &Npc, protocol: i32) -> Vec<Packet> {
    let Some((data, ids)) = support(protocol) else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(if npc.hologram.is_empty() { 5 } else { 7 });
    out.push(player_info_add_unlisted(npc, &ids));
    out.push(spawn_entity_packet(
        npc.entity_id,
        npc.uuid,
        data.player_type,
        npc.x,
        npc.y,
        npc.z,
        npc.yaw,
        npc.pitch,
        protocol,
        &ids,
    ));
    out.push(player_skin_metadata_packet(
        npc.entity_id,
        data.skin_index,
        &ids,
    ));
    out.push(head_rotation_packet(npc.entity_id, npc.yaw, &ids));
    out.push(teams::add_packet(
        protocol,
        &ids,
        &teams::TeamEntry {
            team_name: npc.team_name(),
            member: npc.profile_name.clone(),
            tag: teams::NameTag {
                visible: false,
                ..Default::default()
            },
        },
    ));

    if !npc.hologram.is_empty() {
        out.push(spawn_hologram_packet(npc, &data, protocol, &ids));
        out.push(hologram_metadata_packet(npc, protocol, &ids));
    }

    out
}

/// Encodes the despawn sequence for `npc`: remove both entities, remove player info, remove team.
pub fn despawn_packets(npc: &Npc, protocol: i32) -> Vec<Packet> {
    let Some((_, ids)) = support(protocol) else {
        return Vec::new();
    };

    vec![
        remove_entities_packet(&[npc.entity_id, npc.hologram_entity_id()], &ids),
        player_info_remove_packet(npc.uuid, &ids),
        teams::remove_packet(&ids, &npc.team_name()),
    ]
}

/// Encodes packets to update `npc`'s hologram given whether a hologram was previously spawned.
pub fn hologram_update_packets(npc: &Npc, protocol: i32, had_hologram: bool) -> Vec<Packet> {
    let Some((data, ids)) = support(protocol) else {
        return Vec::new();
    };

    match (had_hologram, npc.hologram.is_empty()) {
        (true, false) => vec![hologram_metadata_packet(npc, protocol, &ids)],
        (false, false) => vec![
            spawn_hologram_packet(npc, &data, protocol, &ids),
            hologram_metadata_packet(npc, protocol, &ids),
        ],
        (true, true) => vec![remove_entities_packet(&[npc.hologram_entity_id()], &ids)],
        (false, true) => Vec::new(),
    }
}

/// Encodes teleport + head-rotation packets to move `npc` (and its hologram if present).
pub fn move_packets(npc: &Npc, protocol: i32) -> Vec<Packet> {
    let Some((_, ids)) = support(protocol) else {
        return Vec::new();
    };

    let mut out = Vec::with_capacity(if npc.hologram.is_empty() { 2 } else { 3 });
    out.push(entity_teleport_packet(
        npc.entity_id,
        npc.x,
        npc.y,
        npc.z,
        npc.yaw,
        npc.pitch,
        protocol,
        &ids,
    ));
    out.push(head_rotation_packet(npc.entity_id, npc.yaw, &ids));
    if !npc.hologram.is_empty() {
        out.push(entity_teleport_packet(
            npc.hologram_entity_id(),
            npc.x,
            npc.y + HOLOGRAM_Y_OFFSET,
            npc.z,
            0.0,
            0.0,
            protocol,
            &ids,
        ));
    }
    out
}

/// Encodes `entity_rotation` + `head_rotation` packets for `npc` facing `(yaw, pitch)`.
pub fn look_packets(npc: &Npc, protocol: i32, yaw: f32, pitch: f32) -> Vec<Packet> {
    let Some((_, ids)) = support(protocol) else {
        return Vec::new();
    };

    vec![
        entity_rotation_packet(npc.entity_id, yaw, pitch, protocol, &ids),
        head_rotation_packet(npc.entity_id, yaw, &ids),
    ]
}

/// Computes `(yaw, pitch)` in degrees for `npc` to look at a viewer at `(viewer_x, viewer_y, viewer_z)`.
/// Returns `None` if the viewer is beyond [`LOOK_RANGE`] (8 blocks) from the NPC.
pub fn look_angles(npc: &Npc, viewer_x: f64, viewer_y: f64, viewer_z: f64) -> Option<(f32, f32)> {
    let dx = viewer_x - npc.x;
    let dy = (viewer_y + EYE_HEIGHT) - (npc.y + EYE_HEIGHT);
    let dz = viewer_z - npc.z;
    let dist_sq = dx * dx + dy * dy + dz * dz;
    if !dist_sq.is_finite() || dist_sq > LOOK_RANGE * LOOK_RANGE {
        return None;
    }
    let horiz = (dx * dx + dz * dz).sqrt();
    let yaw = (-dx).atan2(dz).to_degrees() as f32;
    let pitch = -dy.atan2(horiz).to_degrees() as f32;
    Some((yaw, pitch))
}

/// Parses a serverbound `interact` packet payload (`Ids::play_sb_interact`).
///
/// Returns `Some((target_entity_id, click, sneaking))` for main-hand right click and
/// (pre-775) left-click attack; returns `None` for offhand, `interact_at`, or malformed data.
pub fn parse_interact(data: &[u8], protocol: i32) -> Option<(i32, Click, bool)> {
    let mut r = Reader::new(data);
    let target = r.varint().ok()?;
    if protocol < p::V26_1 {
        let action = r.varint().ok()?;
        match action {
            0 => {
                let hand = r.varint().ok()?;
                if hand != 0 {
                    return None;
                }
                let sneaking = r.bool().ok()?;
                Some((target, Click::Right, sneaking))
            }
            1 => {
                let sneaking = r.bool().ok()?;
                Some((target, Click::Left, sneaking))
            }
            _ => None, // ignore interact_at (2) and unknown types
        }
    } else {
        let hand = r.varint().ok()?;
        if hand != 0 {
            return None;
        }
        let sneaking = skip_lp_vec3(&mut r)
            .and_then(|()| r.bool())
            .unwrap_or(false);
        Some((target, Click::Right, sneaking))
    }
}

/// Parses a 775+ serverbound `attack` packet payload (`Ids::play_sb_attack`), returning the target entity id.
pub fn parse_attack(data: &[u8]) -> Option<i32> {
    let mut r = Reader::new(data);
    r.varint().ok()
}

/// Parses the `(x, y, z)` position from a serverbound `move_pos` or `move_pos_rot` payload.
pub fn parse_move(data: &[u8]) -> Option<(f64, f64, f64)> {
    let mut r = Reader::new(data);
    let x = read_f64(&mut r).ok()?;
    let y = read_f64(&mut r).ok()?;
    let z = read_f64(&mut r).ok()?;
    if !(x.is_finite() && y.is_finite() && z.is_finite()) {
        return None;
    }
    Some((x, y, z))
}

fn support(protocol: i32) -> Option<(EntityData, Ids)> {
    Some((entity_data(protocol)?, ids(protocol)?))
}

fn prefixed_uuid(prefix: &str, uuid: &Uuid) -> String {
    let mut hex = [0u8; 32];
    let s = uuid.simple().encode_lower(&mut hex);
    format!("{prefix}{}", &s[..8])
}

fn player_info_add_unlisted(npc: &Npc, ids: &Ids) -> Packet {
    let mut w = Writer::new();
    w.0.push(ACT_ADD_PLAYER | ACT_LISTED);
    w.varint(1);
    w.uuid(&npc.uuid);
    w.string(&npc.profile_name);
    if let Some(skin) = &npc.skin {
        w.varint(1);
        w.string("textures").string(&skin.value);
        w.bool(true).string(&skin.signature);
    } else {
        w.varint(0);
    }
    w.bool(false); // listed = false
    w.packet(ids.play_cb_player_info_update)
}

fn player_info_remove_packet(uuid: Uuid, ids: &Ids) -> Packet {
    let mut w = Writer::new();
    w.varint(1).uuid(&uuid);
    w.packet(ids.play_cb_player_info_remove)
}

#[allow(clippy::too_many_arguments)]
fn spawn_entity_packet(
    entity_id: i32,
    uuid: Uuid,
    entity_type: i32,
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
    protocol: i32,
    ids: &Ids,
) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id).uuid(&uuid).varint(entity_type);
    w.bytes(&x.to_be_bytes())
        .bytes(&y.to_be_bytes())
        .bytes(&z.to_be_bytes());
    let pitch_b = angle_byte(pitch) as u8;
    let yaw_b = angle_byte(yaw) as u8;
    if protocol >= p::V1_21_9 {
        w.0.push(0x00); // LpVec3 zero velocity
        w.0.push(pitch_b);
        w.0.push(yaw_b);
        w.0.push(yaw_b); // head yaw
        w.varint(0); // data
    } else {
        w.0.push(pitch_b);
        w.0.push(yaw_b);
        w.0.push(yaw_b); // head yaw
        w.varint(0); // data
        w.bytes(&[0u8; 6]); // 3 x i16 velocity = 0
    }
    w.packet(ids.play_cb_spawn_entity)
}

fn spawn_hologram_packet(npc: &Npc, data: &EntityData, protocol: i32, ids: &Ids) -> Packet {
    spawn_entity_packet(
        npc.hologram_entity_id(),
        npc.hologram_uuid(),
        data.text_display_type,
        npc.x,
        npc.y + HOLOGRAM_Y_OFFSET,
        npc.z,
        0.0,
        0.0,
        protocol,
        ids,
    )
}

fn player_skin_metadata_packet(entity_id: i32, skin_index: u8, ids: &Ids) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id);
    w.0.push(skin_index);
    w.varint(META_TYPE_BYTE);
    w.0.push(SKIN_PARTS_ALL);
    w.0.push(META_END);
    w.packet(ids.play_cb_entity_metadata)
}

fn hologram_metadata_packet(npc: &Npc, protocol: i32, ids: &Ids) -> Packet {
    let text = hologram_text(&npc.hologram, protocol).encode(protocol);
    let mut w = Writer::new();
    w.varint(npc.hologram_entity_id());

    // Billboard = center (3)
    w.0.push(TEXT_DISPLAY_IDX_BILLBOARD);
    w.varint(META_TYPE_BYTE);
    w.0.push(BILLBOARD_CENTER);

    // Text component
    w.0.push(TEXT_DISPLAY_IDX_TEXT);
    w.varint(META_TYPE_COMPONENT);
    w.bytes(&text);

    // Line width = 200
    w.0.push(TEXT_DISPLAY_IDX_LINE_WIDTH);
    w.varint(META_TYPE_INT);
    w.varint(HOLOGRAM_LINE_WIDTH);

    // Background color = 0x40000000
    w.0.push(TEXT_DISPLAY_IDX_BACKGROUND);
    w.varint(META_TYPE_INT);
    w.varint(HOLOGRAM_BACKGROUND);

    w.0.push(META_END);
    w.packet(ids.play_cb_entity_metadata)
}

/// Parses each hologram line with `messages::legacy` independently (so formatting never leaks
/// across lines) and joins them with a newline `Text` part.
fn hologram_text(lines: &[String], protocol: i32) -> Text {
    let mut t = Text::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            t = t.push("\n", color::WHITE);
        }
        let encoded = messages::legacy(line).encode(protocol);
        t = t.raw(&encoded, protocol);
    }
    t
}

fn head_rotation_packet(entity_id: i32, yaw: f32, ids: &Ids) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id);
    w.0.push(angle_byte(yaw) as u8);
    w.packet(ids.play_cb_head_rotation)
}

fn entity_rotation_packet(
    entity_id: i32,
    yaw: f32,
    pitch: f32,
    protocol: i32,
    ids: &Ids,
) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id);
    if protocol >= p::V26_3 {
        // 26.3+ ClientboundMoveEntityPacket$Rot writes onGround before yRot and xRot.
        w.bool(true);
        w.0.push(angle_byte(yaw) as u8);
        w.0.push(angle_byte(pitch) as u8);
    } else {
        w.0.push(angle_byte(yaw) as u8);
        w.0.push(angle_byte(pitch) as u8);
        w.bool(true);
    }
    w.packet(ids.play_cb_entity_rotation)
}

#[allow(clippy::too_many_arguments)]
fn entity_teleport_packet(
    entity_id: i32,
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
    protocol: i32,
    ids: &Ids,
) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id);
    w.bytes(&x.to_be_bytes())
        .bytes(&y.to_be_bytes())
        .bytes(&z.to_be_bytes());
    if protocol < p::V1_21_2 {
        w.0.push(angle_byte(yaw) as u8);
        w.0.push(angle_byte(pitch) as u8);
        w.bool(true);
    } else {
        w.bytes(&0.0_f64.to_be_bytes())
            .bytes(&0.0_f64.to_be_bytes())
            .bytes(&0.0_f64.to_be_bytes());
        w.bytes(&yaw.to_be_bytes()).bytes(&pitch.to_be_bytes());
        w.bytes(&0_i32.to_be_bytes());
        w.bool(true);
    }
    w.packet(ids.play_cb_entity_teleport)
}

fn remove_entities_packet(entity_ids: &[i32], ids: &Ids) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_ids.len() as i32);
    for &id in entity_ids {
        w.varint(id);
    }
    w.packet(ids.play_cb_remove_entities)
}

fn skip_lp_vec3(r: &mut Reader<'_>) -> Result<()> {
    let b0 = r.bytes(1)?[0];
    if b0 == 0 {
        return Ok(());
    }
    r.bytes(5)?;
    if b0 & 0x04 != 0 {
        r.varint()?;
    }
    Ok(())
}

fn read_f64(r: &mut Reader<'_>) -> Result<f64> {
    Ok(f64::from_be_bytes(r.bytes(8)?.try_into()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::skip_component;

    fn sample_npc(with_skin: bool, hologram: Vec<String>) -> Npc {
        Npc::new(
            "lobby",
            "survival",
            "lobby",
            Some("minecraft:overworld".into()),
            10.5,
            64.0,
            -3.25,
            180.0,
            -15.0,
            with_skin.then(|| Skin {
                value: "ewogICJ0ZXh0dXJlcyI6IHt9Cn0=".into(),
                signature: "sig_abc123".into(),
            }),
            hologram,
            true,
        )
    }

    fn read_f64_test(r: &mut Reader<'_>) -> f64 {
        f64::from_be_bytes(r.bytes(8).unwrap().try_into().unwrap())
    }

    fn read_f32_test(r: &mut Reader<'_>) -> f32 {
        f32::from_be_bytes(r.bytes(4).unwrap().try_into().unwrap())
    }

    #[test]
    fn entity_table_and_776_unsupported() {
        for pr in 764..=775 {
            assert!(
                entity_data(pr).is_some(),
                "protocol {pr} should be supported"
            );
        }
        assert_eq!(entity_data(764).unwrap().skin_index, 17);
        assert_eq!(entity_data(772).unwrap().skin_index, 17);
        assert_eq!(entity_data(773).unwrap().skin_index, 16);
        assert_eq!(entity_data(775).unwrap().player_type, 155);
        assert_eq!(entity_data(775).unwrap().text_display_type, 131);
        assert!(entity_data(776).is_none());
        assert!(entity_data(777).is_none());
        assert!(entity_data(763).is_none());

        let npc = sample_npc(true, vec!["&bTest".into()]);
        for proto in [776, 777] {
            assert!(spawn_packets(&npc, proto).is_empty());
            assert!(despawn_packets(&npc, proto).is_empty());
            assert!(hologram_update_packets(&npc, proto, true).is_empty());
            assert!(move_packets(&npc, proto).is_empty());
            assert!(look_packets(&npc, proto, 0.0, 0.0).is_empty());
        }
    }

    #[test]
    fn constructor_allocates_increasing_even_ids_and_valid_names() {
        let a = sample_npc(false, vec![]);
        let b = sample_npc(false, vec![]);
        assert!(a.entity_id >= ENTITY_ID_BASE);
        assert_eq!((a.entity_id - ENTITY_ID_BASE) % 2, 0);
        // Other tests allocate NPCs in parallel, so `b` is later but not necessarily next.
        assert!(b.entity_id > a.entity_id);
        assert_eq!((b.entity_id - ENTITY_ID_BASE) % 2, 0);
        assert_eq!(a.hologram_entity_id(), a.entity_id + 1);
        assert_ne!(a.uuid, b.uuid);
        assert!(a.profile_name.starts_with("npc_"));
        assert_eq!(a.profile_name.len(), 12);
        assert!(a.team_name().starts_with("~npc"));
        assert_eq!(a.team_name().len(), 12);
    }

    #[test]
    fn angle_byte_wraps_negative_and_above_180() {
        assert_eq!(angle_byte(0.0), 0);
        assert_eq!(angle_byte(90.0), 64);
        assert_eq!(angle_byte(180.0), -128);
        assert_eq!(angle_byte(-180.0), -128);
        assert_eq!(angle_byte(270.0), -64);
        assert_eq!(angle_byte(-90.0), -64);
        assert_eq!(angle_byte(360.0), 0);
    }

    #[test]
    fn spawn_byte_layout_764_vs_774_velocity_placement() {
        let npc = sample_npc(true, vec!["&bSurvival".into(), "&7Click".into()]);

        for (pr, expected_player_type, expected_holo_type) in [(764, 122, 100), (774, 155, 131)] {
            let ids = ids(pr).unwrap();
            let pkts = spawn_packets(&npc, pr);
            assert_eq!(pkts.len(), 7);

            // Packet 1: spawn_entity for player
            let spawn = &pkts[1];
            assert_eq!(spawn.id, ids.play_cb_spawn_entity);
            let mut r = spawn.reader();
            assert_eq!(r.varint().unwrap(), npc.entity_id);
            assert_eq!(r.uuid().unwrap(), npc.uuid);
            assert_eq!(r.varint().unwrap(), expected_player_type);
            assert_eq!(read_f64_test(&mut r), npc.x);
            assert_eq!(read_f64_test(&mut r), npc.y);
            assert_eq!(read_f64_test(&mut r), npc.z);
            if pr >= 773 {
                // Velocity (LpVec3 zero = 0x00) comes BEFORE rotations
                assert_eq!(r.bytes(1).unwrap()[0], 0x00);
                assert_eq!(r.bytes(1).unwrap()[0] as i8, angle_byte(npc.pitch));
                assert_eq!(r.bytes(1).unwrap()[0] as i8, angle_byte(npc.yaw));
                assert_eq!(r.bytes(1).unwrap()[0] as i8, angle_byte(npc.yaw));
                assert_eq!(r.varint().unwrap(), 0);
            } else {
                // Rotations + data come BEFORE 3 x i16 zero velocity
                assert_eq!(r.bytes(1).unwrap()[0] as i8, angle_byte(npc.pitch));
                assert_eq!(r.bytes(1).unwrap()[0] as i8, angle_byte(npc.yaw));
                assert_eq!(r.bytes(1).unwrap()[0] as i8, angle_byte(npc.yaw));
                assert_eq!(r.varint().unwrap(), 0);
                assert_eq!(r.bytes(6).unwrap(), &[0, 0, 0, 0, 0, 0]);
            }
            assert!(r.remaining().is_empty());

            // Packet 3: head rotation
            let head = &pkts[3];
            assert_eq!(head.id, ids.play_cb_head_rotation);
            let mut r = head.reader();
            assert_eq!(r.varint().unwrap(), npc.entity_id);
            assert_eq!(r.bytes(1).unwrap()[0] as i8, angle_byte(npc.yaw));
            assert!(r.remaining().is_empty());

            // Packet 5: hologram spawn_entity
            let hspawn = &pkts[5];
            assert_eq!(hspawn.id, ids.play_cb_spawn_entity);
            let mut r = hspawn.reader();
            assert_eq!(r.varint().unwrap(), npc.hologram_entity_id());
            assert_eq!(r.uuid().unwrap(), npc.hologram_uuid());
            assert_eq!(r.varint().unwrap(), expected_holo_type);
            assert_eq!(read_f64_test(&mut r), npc.x);
            assert_eq!(read_f64_test(&mut r), npc.y + HOLOGRAM_Y_OFFSET);
            assert_eq!(read_f64_test(&mut r), npc.z);
            if pr >= 773 {
                assert_eq!(r.bytes(1).unwrap()[0], 0x00);
                assert_eq!(r.bytes(3).unwrap(), &[0, 0, 0]);
                assert_eq!(r.varint().unwrap(), 0);
            } else {
                assert_eq!(r.bytes(3).unwrap(), &[0, 0, 0]);
                assert_eq!(r.varint().unwrap(), 0);
                assert_eq!(r.bytes(6).unwrap(), &[0, 0, 0, 0, 0, 0]);
            }
            assert!(r.remaining().is_empty());
        }
    }

    #[test]
    fn metadata_764_json_vs_774_nbt() {
        let npc = sample_npc(false, vec!["&bSurvival".into(), "&7Click to play".into()]);

        for (pr, expected_skin_idx) in [(764, 17u8), (774, 16u8)] {
            let ids = ids(pr).unwrap();
            let pkts = spawn_packets(&npc, pr);
            assert_eq!(pkts.len(), 7);

            // Player skin parts metadata
            let pmeta = &pkts[2];
            assert_eq!(pmeta.id, ids.play_cb_entity_metadata);
            assert_eq!(pmeta.data, {
                let mut w = Writer::new();
                w.varint(npc.entity_id);
                w.bytes(&[expected_skin_idx, 0, 0x7F, 0xFF]);
                w.0
            });

            // Hologram text_display metadata
            let hmeta = &pkts[6];
            assert_eq!(hmeta.id, ids.play_cb_entity_metadata);
            let mut r = hmeta.reader();
            assert_eq!(r.varint().unwrap(), npc.hologram_entity_id());

            // 15: billboard byte = 3
            assert_eq!(r.bytes(1).unwrap()[0], 15);
            assert_eq!(r.varint().unwrap(), 0);
            assert_eq!(r.bytes(1).unwrap()[0], 3);

            // 23: text component
            assert_eq!(r.bytes(1).unwrap()[0], 23);
            assert_eq!(r.varint().unwrap(), 5);
            if pr == 764 {
                let json = r.string(262144).unwrap();
                let v: serde_json::Value = serde_json::from_str(&json).unwrap();
                assert!(json.contains("Survival"));
                assert!(json.contains("\\n"));
                assert!(json.contains("Click to play"));
                assert_eq!(v["extra"][0]["extra"][0]["color"], "aqua");
                assert_eq!(v["extra"][2]["extra"][0]["color"], "gray");
            } else {
                assert_eq!(r.remaining()[0], 0x0A);
                let before = r.remaining();
                skip_component(&mut r, pr).unwrap();
                let comp_bytes = &before[..before.len() - r.remaining().len()];
                assert!(
                    comp_bytes
                        .windows(b"Survival".len())
                        .any(|w| w == b"Survival")
                );
                assert!(
                    comp_bytes
                        .windows(b"Click to play".len())
                        .any(|w| w == b"Click to play")
                );
            }

            // 24: line width = 200
            assert_eq!(r.bytes(1).unwrap()[0], 24);
            assert_eq!(r.varint().unwrap(), 1);
            assert_eq!(r.varint().unwrap(), 200);

            // 25: background color = 0x40000000
            assert_eq!(r.bytes(1).unwrap()[0], 25);
            assert_eq!(r.varint().unwrap(), 1);
            assert_eq!(r.varint().unwrap(), 0x4000_0000);

            // terminator
            assert_eq!(r.bytes(1).unwrap()[0], 0xFF);
            assert!(r.remaining().is_empty());
        }
    }

    #[test]
    fn player_info_add_for_764_and_774() {
        let npc_skin = sample_npc(true, vec![]);
        let npc_no_skin = sample_npc(false, vec![]);

        for pr in [764, 774] {
            let ids = ids(pr).unwrap();

            // With signed skin
            let pkts = spawn_packets(&npc_skin, pr);
            let pi = &pkts[0];
            assert_eq!(pi.id, ids.play_cb_player_info_update);
            let mut r = pi.reader();
            assert_eq!(r.bytes(1).unwrap()[0], 0x09); // ADD_PLAYER | UPDATE_LISTED
            assert_eq!(r.varint().unwrap(), 1);
            assert_eq!(r.uuid().unwrap(), npc_skin.uuid);
            assert_eq!(r.string(16).unwrap(), npc_skin.profile_name);
            assert_eq!(r.varint().unwrap(), 1);
            assert_eq!(r.string(64).unwrap(), "textures");
            assert_eq!(r.string(32767).unwrap(), "ewogICJ0ZXh0dXJlcyI6IHt9Cn0=");
            assert!(r.bool().unwrap());
            assert_eq!(r.string(1024).unwrap(), "sig_abc123");
            assert!(!r.bool().unwrap()); // listed = false
            assert!(r.remaining().is_empty());

            // Without skin
            let pkts = spawn_packets(&npc_no_skin, pr);
            let mut r = pkts[0].reader();
            assert_eq!(r.bytes(1).unwrap()[0], 0x09);
            assert_eq!(r.varint().unwrap(), 1);
            assert_eq!(r.uuid().unwrap(), npc_no_skin.uuid);
            assert_eq!(r.string(16).unwrap(), npc_no_skin.profile_name);
            assert_eq!(r.varint().unwrap(), 0);
            assert!(!r.bool().unwrap());
            assert!(r.remaining().is_empty());
        }
    }

    #[test]
    fn team_hidden_nametag_packet_764_and_774() {
        let npc = sample_npc(false, vec![]);

        for pr in [764, 774] {
            let ids = ids(pr).unwrap();
            let pkts = spawn_packets(&npc, pr);
            assert_eq!(pkts.len(), 5);
            let team = &pkts[4];
            assert_eq!(team.id, ids.play_cb_teams);

            let mut r = team.reader();
            let tname = r.string(16).unwrap();
            assert_eq!(tname, npc.team_name());
            assert!(tname.starts_with("~npc"));
            assert_eq!(r.bytes(1).unwrap()[0], 0); // mode 0 = add
            skip_component(&mut r, pr).unwrap(); // display name
            assert_eq!(r.bytes(1).unwrap()[0], 0x01); // friendly flags
            if pr < p::V1_21_5 {
                assert_eq!(r.string(40).unwrap(), "never");
                assert_eq!(r.string(40).unwrap(), "always");
            } else {
                assert_eq!(r.varint().unwrap(), 1); // never
                assert_eq!(r.varint().unwrap(), 0); // always
            }
            assert_eq!(r.varint().unwrap(), 21); // reset color
            skip_component(&mut r, pr).unwrap(); // prefix
            skip_component(&mut r, pr).unwrap(); // suffix
            assert_eq!(r.varint().unwrap(), 1);
            assert_eq!(r.string(40).unwrap(), npc.profile_name);
            assert!(r.remaining().is_empty());
        }
    }

    #[test]
    fn despawn_and_move_and_hologram_update_packets() {
        let mut npc = sample_npc(false, vec!["&aHi".into()]);
        for pr in [764, 767, 768, 774] {
            let ids = ids(pr).unwrap();

            let despawn = despawn_packets(&npc, pr);
            assert_eq!(despawn.len(), 3);
            assert_eq!(despawn[0].id, ids.play_cb_remove_entities);
            let mut r = despawn[0].reader();
            assert_eq!(r.varint().unwrap(), 2);
            assert_eq!(r.varint().unwrap(), npc.entity_id);
            assert_eq!(r.varint().unwrap(), npc.hologram_entity_id());
            assert!(r.remaining().is_empty());

            assert_eq!(despawn[1].id, ids.play_cb_player_info_remove);
            let mut r = despawn[1].reader();
            assert_eq!(r.varint().unwrap(), 1);
            assert_eq!(r.uuid().unwrap(), npc.uuid);
            assert!(r.remaining().is_empty());

            assert_eq!(despawn[2].id, ids.play_cb_teams);
            let mut r = despawn[2].reader();
            assert_eq!(r.string(16).unwrap(), npc.team_name());
            assert_eq!(r.bytes(1).unwrap()[0], 1); // remove
            assert!(r.remaining().is_empty());

            let mv = move_packets(&npc, pr);
            assert_eq!(mv.len(), 3);
            assert_eq!(mv[0].id, ids.play_cb_entity_teleport);
            let mut r = mv[0].reader();
            assert_eq!(r.varint().unwrap(), npc.entity_id);
            assert_eq!(read_f64_test(&mut r), npc.x);
            assert_eq!(read_f64_test(&mut r), npc.y);
            assert_eq!(read_f64_test(&mut r), npc.z);
            if pr < 768 {
                assert_eq!(r.bytes(1).unwrap()[0] as i8, angle_byte(npc.yaw));
                assert_eq!(r.bytes(1).unwrap()[0] as i8, angle_byte(npc.pitch));
                assert!(r.bool().unwrap());
            } else {
                assert_eq!(read_f64_test(&mut r), 0.0);
                assert_eq!(read_f64_test(&mut r), 0.0);
                assert_eq!(read_f64_test(&mut r), 0.0);
                assert_eq!(read_f32_test(&mut r), npc.yaw);
                assert_eq!(read_f32_test(&mut r), npc.pitch);
                assert_eq!(r.i32().unwrap(), 0);
                assert!(r.bool().unwrap());
            }
            assert!(r.remaining().is_empty());
        }

        // Hologram transitions
        let ids774 = ids(774).unwrap();
        assert_eq!(hologram_update_packets(&npc, 774, true).len(), 1);
        assert_eq!(
            hologram_update_packets(&npc, 774, true)[0].id,
            ids774.play_cb_entity_metadata
        );
        assert_eq!(hologram_update_packets(&npc, 774, false).len(), 2);
        npc.hologram.clear();
        let rem = hologram_update_packets(&npc, 774, true);
        assert_eq!(rem.len(), 1);
        assert_eq!(rem[0].id, ids774.play_cb_remove_entities);
        assert!(hologram_update_packets(&npc, 774, false).is_empty());
    }

    #[test]
    fn look_angles_and_look_packets_math() {
        let mut npc = sample_npc(false, vec![]);
        npc.x = 0.0;
        npc.y = 64.0;
        npc.z = 0.0;

        // Directly in front (+Z = South, yaw = 0, pitch = 0)
        let (yaw, pitch) = look_angles(&npc, 0.0, 64.0, 4.0).unwrap();
        assert!((yaw - 0.0).abs() < 1e-4);
        assert!((pitch - 0.0).abs() < 1e-4);

        // Directly behind (-Z = North, yaw = ±180)
        let (yaw, pitch) = look_angles(&npc, 0.0, 64.0, -4.0).unwrap();
        assert!((yaw.abs() - 180.0).abs() < 1e-4);
        assert!((pitch - 0.0).abs() < 1e-4);
        assert_eq!(angle_byte(yaw), -128);

        // To the East (+X, yaw = -90)
        let (yaw, _) = look_angles(&npc, 4.0, 64.0, 0.0).unwrap();
        assert!((yaw - (-90.0)).abs() < 1e-4);
        assert_eq!(angle_byte(yaw), -64);

        // Above (+4 blocks Y, +4 blocks Z -> pitch = -45)
        let (yaw, pitch) = look_angles(&npc, 0.0, 68.0, 4.0).unwrap();
        assert!((yaw - 0.0).abs() < 1e-4);
        assert!((pitch - (-45.0)).abs() < 1e-4);

        // Exactly at 8 blocks is in range; beyond 8 blocks is None
        assert!(look_angles(&npc, 8.0, 64.0, 0.0).is_some());
        assert!(look_angles(&npc, 8.01, 64.0, 0.0).is_none());
        assert!(look_angles(&npc, 0.0, 72.1, 0.0).is_none());
        assert!(look_angles(&npc, f64::NAN, 64.0, 0.0).is_none());

        // look_packets format
        let ids764 = ids(764).unwrap();
        let pkts = look_packets(&npc, 764, -90.0, -45.0);
        assert_eq!(pkts.len(), 2);
        assert_eq!(pkts[0].id, ids764.play_cb_entity_rotation);
        let mut r = pkts[0].reader();
        assert_eq!(r.varint().unwrap(), npc.entity_id);
        assert_eq!(r.bytes(1).unwrap()[0] as i8, -64);
        assert_eq!(r.bytes(1).unwrap()[0] as i8, -32);
        assert!(r.bool().unwrap());
        assert!(r.remaining().is_empty());

        assert_eq!(pkts[1].id, ids764.play_cb_head_rotation);
        let mut r = pkts[1].reader();
        assert_eq!(r.varint().unwrap(), npc.entity_id);
        assert_eq!(r.bytes(1).unwrap()[0] as i8, -64);
        assert!(r.remaining().is_empty());
    }

    #[test]
    fn interact_and_attack_and_move_parsing() {
        // Pre-775 (e.g. 774): right click main hand, right click offhand (ignored), left click, interact_at (ignored)
        let mut w = Writer::new();
        w.varint(42).varint(0).varint(0).bool(true);
        assert_eq!(parse_interact(&w.0, 774), Some((42, Click::Right, true)));

        let mut w = Writer::new();
        w.varint(42).varint(0).varint(1).bool(false);
        assert_eq!(parse_interact(&w.0, 774), None); // offhand ignored

        let mut w = Writer::new();
        w.varint(42).varint(1).bool(false);
        assert_eq!(parse_interact(&w.0, 774), Some((42, Click::Left, false)));

        let mut w = Writer::new();
        w.varint(42)
            .varint(2)
            .bytes(&0.1_f32.to_be_bytes())
            .bytes(&0.5_f32.to_be_bytes())
            .bytes(&0.2_f32.to_be_bytes())
            .varint(0)
            .bool(true);
        assert_eq!(parse_interact(&w.0, 774), None); // interact_at ignored

        // 775+: interact with LpVec3 zero (0x00)
        let mut w = Writer::new();
        w.varint(99).varint(0).bytes(&[0x00]).bool(true);
        assert_eq!(parse_interact(&w.0, 775), Some((99, Click::Right, true)));

        // 775+: interact with non-zero 6-byte LpVec3 (continuation bit 0x04 clear)
        let mut w = Writer::new();
        w.varint(99)
            .varint(0)
            .bytes(&[0x01, 0x23, 0x45, 0x67, 0x89, 0xAB])
            .bool(true);
        assert_eq!(parse_interact(&w.0, 775), Some((99, Click::Right, true)));

        // 775+: interact with non-zero LpVec3 + VarInt scale extension (continuation bit 0x04 set)
        let mut w = Writer::new();
        w.varint(99)
            .varint(0)
            .bytes(&[0x05, 0x00, 0x00, 0x00, 0x00, 0x01])
            .varint(2)
            .bool(true);
        assert_eq!(parse_interact(&w.0, 775), Some((99, Click::Right, true)));

        // 775+: offhand ignored
        let mut w = Writer::new();
        w.varint(99).varint(1).bytes(&[0x00]).bool(false);
        assert_eq!(parse_interact(&w.0, 775), None);

        // 775+: attack packet (0x01) = VarInt target
        let mut w = Writer::new();
        w.varint(99);
        assert_eq!(parse_attack(&w.0), Some(99));
        assert_eq!(parse_attack(&[]), None);

        // Move pos and pos_rot
        let mut w = Writer::new();
        w.bytes(&12.5_f64.to_be_bytes())
            .bytes(&65.0_f64.to_be_bytes())
            .bytes(&(-7.25_f64).to_be_bytes())
            .bytes(&90.0_f32.to_be_bytes())
            .bytes(&10.0_f32.to_be_bytes())
            .bool(true);
        assert_eq!(parse_move(&w.0), Some((12.5, 65.0, -7.25)));
        assert_eq!(parse_move(&[0u8; 23]), None);
    }
}
