//! Screen-free server switching.
//!
//! The client never receives the new server's Login packet (which would make it build a
//! new world and show the terrain screen). Instead Sweep keeps the client's world and:
//! - unloads the old server's chunks and entities, effects, scoreboards;
//! - applies what the Login packet would have set (game mode, view distance, ...);
//! - swaps the player's entity id in every packet that carries entity ids, since each
//!   server gave the player a different one and the client keeps its original id.

use std::collections::HashSet;

use anyhow::{Result, bail};

use crate::packets::{Layout, PlayPackets};
use crate::protocol::{Packet, Reader, Writer, write_varint};
use crate::versions::p;

/// Swaps the client's own entity id with the one the current server uses.
/// Swapping (rather than mapping one way) keeps a server entity that happens to have the
/// client's id distinct from the player.
#[derive(Debug, Clone, Copy, Default)]
pub struct EntityMap {
    pub client: i32,
    pub server: i32,
}

impl EntityMap {
    pub fn identity(id: i32) -> Self {
        Self {
            client: id,
            server: id,
        }
    }

    pub fn is_identity(&self) -> bool {
        self.client == self.server
    }

    /// The swap is symmetric, so this works in both directions.
    pub fn map(&self, id: i32) -> i32 {
        if id == self.server {
            self.client
        } else if id == self.client {
            self.server
        } else {
            id
        }
    }

    fn map_plus_one(&self, v: i32) -> i32 {
        // Damage sources are encoded as id + 1, 0 meaning "none".
        if v == 0 { 0 } else { self.map(v - 1) + 1 }
    }
}

/// Lookup table from packet id to entity-id layout.
pub struct LayoutTable([Option<Layout>; 256]);

impl LayoutTable {
    pub fn new(entries: &[(i32, Layout)]) -> Self {
        let mut t = [None; 256];
        for (id, layout) in entries {
            t[*id as usize & 0xFF] = Some(*layout);
        }
        Self(t)
    }

    pub fn get(&self, id: i32) -> Option<Layout> {
        if (0..256).contains(&id) {
            self.0[id as usize]
        } else {
            None
        }
    }
}

/// Rewrites the entity ids in `pk` according to `layout`. Unparseable packets are left alone.
pub fn rewrite(pk: &mut Packet, layout: Layout, map: &EntityMap) {
    if map.is_identity() {
        return;
    }
    if let Ok(Some(data)) = rewritten(&pk.data, layout, map) {
        pk.data = data;
    }
}

fn varint_bytes(v: i32) -> Vec<u8> {
    let mut b = Vec::with_capacity(5);
    write_varint(&mut b, v);
    b
}

/// Returns the new payload, or None if nothing changed.
fn rewritten(data: &[u8], layout: Layout, m: &EntityMap) -> Result<Option<Vec<u8>>> {
    let mut r = Reader::new(data);
    let mut out = Vec::with_capacity(data.len() + 4);
    let mut changed = false;
    let mut varint =
        |r: &mut Reader<'_>, out: &mut Vec<u8>, map: &dyn Fn(i32) -> i32| -> Result<()> {
            let v = r.varint()?;
            let n = map(v);
            changed |= n != v;
            out.extend_from_slice(&varint_bytes(n));
            Ok(())
        };
    let id = |v: i32| m.map(v);
    let keep = |v: i32| v;
    match layout {
        Layout::VarInt0 => varint(&mut r, &mut out, &id)?,
        Layout::OptionalVarInt0 => varint(&mut r, &mut out, &|v| m.map_plus_one(v))?,
        Layout::SecondVarInt => {
            varint(&mut r, &mut out, &keep)?;
            varint(&mut r, &mut out, &id)?;
        }
        Layout::VarIntVarInt => {
            varint(&mut r, &mut out, &id)?;
            varint(&mut r, &mut out, &id)?;
        }
        Layout::Passengers => {
            varint(&mut r, &mut out, &id)?;
            let n = r.varint()?;
            out.extend_from_slice(&varint_bytes(n));
            for _ in 0..n {
                varint(&mut r, &mut out, &id)?;
            }
        }
        Layout::Destroy => {
            let n = r.varint()?;
            out.extend_from_slice(&varint_bytes(n));
            for _ in 0..n {
                varint(&mut r, &mut out, &id)?;
            }
        }
        Layout::Damage => {
            varint(&mut r, &mut out, &id)?;
            varint(&mut r, &mut out, &keep)?; // damage type
            varint(&mut r, &mut out, &|v| m.map_plus_one(v))?;
            varint(&mut r, &mut out, &|v| m.map_plus_one(v))?;
        }
        Layout::FacePlayer => {
            varint(&mut r, &mut out, &keep)?;
            out.extend_from_slice(r.bytes(24)?); // x, y, z
            let is_entity = r.bytes(1)?[0];
            out.push(is_entity);
            if is_entity != 0 {
                varint(&mut r, &mut out, &id)?;
            }
        }
        Layout::SoundEntity => {
            let sound = r.varint()?;
            out.extend_from_slice(&varint_bytes(sound));
            if sound == 0 {
                // inline sound event: identifier + optional fixed range
                let start = r.remaining();
                r.string(32767)?;
                if r.bytes(1)?[0] != 0 {
                    r.bytes(4)?;
                }
                let used = start.len() - r.remaining().len();
                out.extend_from_slice(&start[..used]);
            }
            varint(&mut r, &mut out, &keep)?; // category
            varint(&mut r, &mut out, &id)?;
        }
        Layout::Int0 | Layout::IntInt | Layout::HorseU8 | Layout::HorseVarInt => {
            match layout {
                Layout::HorseU8 => {
                    out.extend_from_slice(r.bytes(1)?);
                    varint(&mut r, &mut out, &keep)?;
                }
                Layout::HorseVarInt => {
                    varint(&mut r, &mut out, &keep)?;
                    varint(&mut r, &mut out, &keep)?;
                }
                _ => {}
            }
            let ints = if layout == Layout::IntInt { 2 } else { 1 };
            for _ in 0..ints {
                let v = r.i32()?;
                let n = m.map(v);
                changed |= n != v;
                out.extend_from_slice(&n.to_be_bytes());
            }
        }
    }
    if !changed {
        return Ok(None);
    }
    out.extend_from_slice(r.remaining());
    Ok(Some(out))
}

/// What a Login packet says that we need.
#[derive(Debug, Clone, PartialEq)]
pub struct LoginInfo {
    pub entity_id: i32,
    pub view_distance: i32,
    pub simulation_distance: i32,
    pub reduced_debug: bool,
    pub respawn_screen: bool,
    pub limited_crafting: bool,
    pub dimension: Dimension,
    pub game_mode: u8,
    /// Raw `CommonPlayerSpawnInfo` bytes from the Login packet, used to synthesize a
    /// `ClientboundRespawnPacket` when seamlessly switching across dimensions.
    /// `None` only if the Login payload was truncated before the end of `CommonPlayerSpawnInfo`.
    pub common_spawn_info: Option<Vec<u8>>,
}

/// Dimension type (raw encoding: string before 1.20.5, registry id after) and level name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dimension {
    pub kind: Vec<u8>,
    pub name: String,
}

fn read_dimension(r: &mut Reader<'_>, protocol: i32) -> Result<Dimension> {
    let start = r.remaining();
    if protocol >= p::V1_20_5 {
        r.varint()?;
    } else {
        r.string(32767)?;
    }
    let kind = start[..start.len() - r.remaining().len()].to_vec();
    Ok(Dimension {
        kind,
        name: r.string(32767)?,
    })
}

fn skip_common_spawn_info_tail(r: &mut Reader<'_>, protocol: i32) -> Result<()> {
    if protocol >= p::V26_3 {
        r.varint()?; // optional previous game mode (0 = none, id + 1 = present)
    } else {
        r.bytes(1)?; // previous game mode
    }
    r.bool()?; // is debug
    r.bool()?; // is flat
    if r.bool()? {
        // last death location (GlobalPos: dimension identifier + packed block pos)
        r.string(32767)?;
        r.i64()?;
    }
    r.varint()?; // portal cooldown
    if protocol >= p::V1_21_2 {
        r.varint()?; // sea level
    }
    Ok(())
}

pub fn parse_login(data: &[u8], protocol: i32) -> Result<LoginInfo> {
    let mut r = Reader::new(data);
    let entity_id = r.i32()?;
    r.bool()?; // hardcore
    for _ in 0..r.varint()? {
        r.string(32767)?; // dimension names
    }
    r.varint()?; // max players
    let view_distance = r.varint()?;
    let simulation_distance = r.varint()?;
    let reduced_debug = r.bool()?;
    let respawn_screen = r.bool()?;
    let limited_crafting = r.bool()?;
    let spawn_start = r.remaining();
    let dimension = read_dimension(&mut r, protocol)?;
    r.i64()?; // hashed seed
    let game_mode = if protocol >= p::V26_3 {
        u8::try_from(r.varint()?)?
    } else {
        r.bytes(1)?[0]
    };
    let common_spawn_info = if skip_common_spawn_info_tail(&mut r, protocol).is_ok() {
        let used = spawn_start.len() - r.remaining().len();
        Some(spawn_start[..used].to_vec())
    } else {
        None
    };
    Ok(LoginInfo {
        entity_id,
        view_distance,
        simulation_distance,
        reduced_debug,
        respawn_screen,
        limited_crafting,
        dimension,
        game_mode,
        common_spawn_info,
    })
}

pub fn parse_respawn_dimension(data: &[u8], protocol: i32) -> Result<Dimension> {
    read_dimension(&mut Reader::new(data), protocol)
}

/// Client-side world state created by the current server.
#[derive(Default)]
pub struct WorldTracker {
    pub dimension: Option<Dimension>,
    entities: HashSet<i32>,
    chunks: HashSet<(i32, i32)>,
    self_effects: HashSet<i32>,
    objectives: HashSet<String>,
    teams: HashSet<String>,
}

impl WorldTracker {
    /// Looks at a clientbound play packet after entity ids were rewritten.
    pub fn observe(&mut self, pp: &PlayPackets, protocol: i32, client_id: i32, pk: &Packet) {
        if let Err(e) = self.observe_inner(pp, protocol, client_id, pk) {
            tracing::debug!("world tracking failed for 0x{:02X}: {e:#}", pk.id);
        }
    }

    fn observe_inner(
        &mut self,
        pp: &PlayPackets,
        protocol: i32,
        client_id: i32,
        pk: &Packet,
    ) -> Result<()> {
        let id = Some(pk.id);
        let mut r = pk.reader();
        if id == pp.cb_spawn_entity || id == pp.cb_spawn_entity_experience_orb {
            self.entities.insert(r.varint()?);
        } else if id == pp.cb_entity_destroy {
            for _ in 0..r.varint()? {
                self.entities.remove(&r.varint()?);
            }
        } else if id == pp.cb_map_chunk {
            let (x, z) = (r.i32()?, r.i32()?);
            self.chunks.insert((x, z));
        } else if id == pp.cb_unload_chunk {
            let (z, x) = (r.i32()?, r.i32()?);
            self.chunks.remove(&(x, z));
        } else if id == pp.cb_entity_effect {
            if r.varint()? == client_id {
                self.self_effects.insert(r.varint()?);
            }
        } else if id == pp.cb_remove_entity_effect {
            if r.varint()? == client_id {
                self.self_effects.remove(&r.varint()?);
            }
        } else if id == pp.cb_scoreboard_objective {
            let name = r.string(32767)?;
            match r.bytes(1)?[0] {
                0 => self.objectives.insert(name),
                1 => self.objectives.remove(&name),
                _ => false,
            };
        } else if id == pp.cb_teams {
            let name = r.string(32767)?;
            match r.bytes(1)?[0] {
                0 => self.teams.insert(name),
                1 => self.teams.remove(&name),
                _ => false,
            };
        } else if id == pp.cb_login {
            // A real Login: the client rebuilds everything.
            let dimension = parse_login(&pk.data, protocol)?.dimension;
            *self = Self {
                dimension: Some(dimension),
                ..Self::default()
            };
        } else if id == pp.cb_respawn {
            let dimension = parse_respawn_dimension(&pk.data, protocol)?;
            if self.dimension.as_ref() != Some(&dimension) {
                // New level on the client: chunks and entities are gone.
                self.entities.clear();
                self.chunks.clear();
            }
            self.dimension = Some(dimension);
        }
        Ok(())
    }

    /// The client is entering configuration: it drops its world.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Marks a proxy-generated chunk column as loaded on the client so it will be unloaded
    /// on the next server switch.
    pub fn track_chunk(&mut self, x: i32, z: i32) {
        self.chunks.insert((x, z));
    }

    /// Packets that remove all tracked scoreboard objectives and teams from the client,
    /// clearing the tracked sets. Needed whenever the client stays in Play (both same-dimension
    /// swaps and cross-dimension `Respawn` switches), because `ClientPacketListener` keeps its
    /// `Scoreboard` across `Respawn` and `Login`.
    pub fn clear_scoreboard_packets(&mut self, pp: &PlayPackets) -> Vec<Packet> {
        let mut out = Vec::new();
        if let Some(objective) = pp.cb_scoreboard_objective {
            for name in self.objectives.drain() {
                let mut w = Writer::new();
                w.string(&name).bytes(&[1]);
                out.push(w.packet(objective));
            }
        } else {
            self.objectives.clear();
        }
        if let Some(teams) = pp.cb_teams {
            for name in self.teams.drain() {
                let mut w = Writer::new();
                w.string(&name).bytes(&[1]);
                out.push(w.packet(teams));
            }
        } else {
            self.teams.clear();
        }
        out
    }

    /// Packets that clear the current world's entities, chunks, effects, scoreboards, teams,
    /// and weather without replacing the client's dimension or registries. Clears tracked sets
    /// while keeping `dimension`.
    pub fn clear_world_packets(&mut self, pp: &PlayPackets, client_id: i32) -> Result<Vec<Packet>> {
        let (Some(destroy), Some(unload), Some(remove_effect), Some(game_event)) = (
            pp.cb_entity_destroy,
            pp.cb_unload_chunk,
            pp.cb_remove_entity_effect,
            pp.cb_game_state_change,
        ) else {
            bail!("packet table incomplete");
        };
        let mut out = Vec::new();

        if !self.entities.is_empty() {
            let mut w = Writer::new();
            w.varint(self.entities.len() as i32);
            for e in &self.entities {
                w.varint(*e);
            }
            out.push(w.packet(destroy));
        }
        for (x, z) in &self.chunks {
            let mut w = Writer::new();
            w.bytes(&z.to_be_bytes()).bytes(&x.to_be_bytes());
            out.push(w.packet(unload));
        }
        for effect in &self.self_effects {
            let mut w = Writer::new();
            w.varint(client_id).varint(*effect);
            out.push(w.packet(remove_effect));
        }
        out.extend(self.clear_scoreboard_packets(pp));

        out.push(game_event_packet(game_event, 2, 0.0)); // stop raining
        out.push(game_event_packet(game_event, 7, 0.0)); // rain level
        out.push(game_event_packet(game_event, 8, 0.0)); // thunder level

        let dimension = self.dimension.take();
        *self = Self {
            dimension,
            ..Self::default()
        };
        Ok(out)
    }

    /// Packets that transition the client to a different dimension on another server without
    /// reconfiguring: clears old scoreboards/teams, sends `Respawn` (`data_kept = 0`) so the
    /// client cleanly replaces its `ClientLevel` and `LocalPlayer` (preserving `client_id`),
    /// and applies the new server's Login-only settings. Resets tracked world state to the new
    /// dimension.
    ///
    /// Returns `Ok(None)` if the Login packet lacked a full `CommonPlayerSpawnInfo` or the
    /// protocol table has no `cb_respawn`.
    pub fn respawn_swap_packets(
        &mut self,
        pp: &PlayPackets,
        protocol: i32,
        client_id: i32,
        login: &LoginInfo,
    ) -> Result<Option<Vec<Packet>>> {
        let (Some(respawn_id), Some(spawn_info)) = (pp.cb_respawn, &login.common_spawn_info) else {
            return Ok(None);
        };
        let (Some(game_event), Some(status), Some(view), Some(sim)) = (
            pp.cb_game_state_change,
            pp.cb_entity_status,
            pp.cb_update_view_distance,
            pp.cb_simulation_distance,
        ) else {
            bail!("packet table incomplete for protocol {protocol}");
        };

        let mut out = self.clear_scoreboard_packets(pp);

        // ClientboundRespawnPacket = CommonPlayerSpawnInfo + data_kept (0 = keep nothing).
        let mut respawn_data = Vec::with_capacity(spawn_info.len() + 1);
        respawn_data.extend_from_slice(spawn_info);
        respawn_data.push(0);
        out.push(Packet::new(respawn_id, respawn_data));

        // Apply Login-only settings that Respawn does not carry.
        out.push(game_event_packet(
            game_event,
            11,
            if login.respawn_screen { 0.0 } else { 1.0 },
        )); // immediate respawn
        if protocol >= p::V1_20_2 {
            out.push(game_event_packet(
                game_event,
                12,
                if login.limited_crafting { 1.0 } else { 0.0 },
            ));
        }
        let mut w = Writer::new();
        w.bytes(&client_id.to_be_bytes())
            .bytes(&[if login.reduced_debug { 22 } else { 23 }]);
        out.push(w.packet(status));
        let mut w = Writer::new();
        w.varint(login.view_distance);
        out.push(w.packet(view));
        let mut w = Writer::new();
        w.varint(login.simulation_distance);
        out.push(w.packet(sim));

        *self = Self {
            dimension: Some(login.dimension.clone()),
            ..Self::default()
        };
        Ok(Some(out))
    }

    /// Packets that turn the old server's world into an empty one the new server can fill,
    /// and apply the new server's Login settings. Clears what was tracked.
    pub fn swap_packets(
        &mut self,
        pp: &PlayPackets,
        protocol: i32,
        client_id: i32,
        login: &LoginInfo,
    ) -> Result<Vec<Packet>> {
        let (Some(game_event), Some(status), Some(view), Some(sim)) = (
            pp.cb_game_state_change,
            pp.cb_entity_status,
            pp.cb_update_view_distance,
            pp.cb_simulation_distance,
        ) else {
            bail!("packet table incomplete for protocol {protocol}");
        };
        let mut out = self
            .clear_world_packets(pp, client_id)
            .with_context_protocol(protocol)?;

        out.push(game_event_packet(game_event, 3, login.game_mode as f32)); // game mode
        out.push(game_event_packet(
            game_event,
            11,
            if login.respawn_screen { 0.0 } else { 1.0 },
        )); // immediate respawn
        if protocol >= p::V1_20_2 {
            out.push(game_event_packet(
                game_event,
                12,
                if login.limited_crafting { 1.0 } else { 0.0 },
            ));
        }
        let mut w = Writer::new();
        w.bytes(&client_id.to_be_bytes())
            .bytes(&[if login.reduced_debug { 22 } else { 23 }]);
        out.push(w.packet(status));
        let mut w = Writer::new();
        w.varint(login.view_distance);
        out.push(w.packet(view));
        let mut w = Writer::new();
        w.varint(login.simulation_distance);
        out.push(w.packet(sim));

        Ok(out)
    }
}

fn game_event_packet(id: i32, kind: u8, value: f32) -> Packet {
    let mut w = Writer::new();
    w.bytes(&[kind]).bytes(&value.to_be_bytes());
    w.packet(id)
}

trait ProtocolResultExt<T> {
    fn with_context_protocol(self, protocol: i32) -> Result<T>;
}

impl<T> ProtocolResultExt<T> for Result<T> {
    fn with_context_protocol(self, protocol: i32) -> Result<T> {
        self.map_err(|_| anyhow::anyhow!("packet table incomplete for protocol {protocol}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pk(data: Vec<u8>) -> Packet {
        Packet::new(0, data)
    }

    const M: EntityMap = EntityMap {
        client: 5,
        server: 300,
    };

    #[test]
    fn swaps_varint_ids_both_ways() {
        let mut w = Writer::new();
        w.varint(300).bytes(&[1, 2, 3]);
        let mut a = pk(w.0);
        rewrite(&mut a, Layout::VarInt0, &M);
        let mut r = a.reader();
        assert_eq!(r.varint().unwrap(), 5);
        assert_eq!(r.remaining(), &[1, 2, 3]);

        // a server entity that happens to use the client's id becomes the server's player id
        let mut w = Writer::new();
        w.varint(5);
        let mut b = pk(w.0);
        rewrite(&mut b, Layout::VarInt0, &M);
        assert_eq!(b.reader().varint().unwrap(), 300);

        let mut w = Writer::new();
        w.varint(42);
        let mut c = pk(w.0.clone());
        rewrite(&mut c, Layout::VarInt0, &M);
        assert_eq!(c.data, w.0);
    }

    #[test]
    fn rewrites_special_layouts() {
        // entity status: int
        let mut a = pk([300i32.to_be_bytes().to_vec(), vec![24]].concat());
        rewrite(&mut a, Layout::Int0, &M);
        assert_eq!(a.data, [5i32.to_be_bytes().to_vec(), vec![24]].concat());

        // passengers: vehicle 7 carrying the player
        let mut w = Writer::new();
        w.varint(7).varint(2).varint(9).varint(300);
        let mut b = pk(w.0);
        rewrite(&mut b, Layout::Passengers, &M);
        let mut r = b.reader();
        let v: Vec<i32> = (0..4).map(|_| r.varint().unwrap()).collect();
        assert_eq!(v, vec![7, 2, 9, 5]);

        // damage: player hurt by an entity, source ids are id + 1
        let mut w = Writer::new();
        w.varint(300).varint(1).varint(301).varint(0).bytes(&[0]);
        let mut c = pk(w.0);
        rewrite(&mut c, Layout::Damage, &M);
        let mut r = c.reader();
        let v: Vec<i32> = (0..4).map(|_| r.varint().unwrap()).collect();
        assert_eq!(v, vec![5, 1, 6, 0]);
        assert_eq!(r.remaining(), &[0]);

        // entity sound with an inline sound event
        let mut w = Writer::new();
        w.varint(0)
            .string("minecraft:x")
            .bytes(&[1, 0, 0, 0, 0])
            .varint(3)
            .varint(300)
            .bytes(&[9; 16]);
        let mut d = pk(w.0);
        rewrite(&mut d, Layout::SoundEntity, &M);
        let mut r = d.reader();
        r.varint().unwrap();
        r.string(64).unwrap();
        r.bytes(5).unwrap();
        r.varint().unwrap();
        assert_eq!(r.varint().unwrap(), 5);
        assert_eq!(r.remaining(), &[9; 16]);
    }

    #[test]
    fn parses_login() {
        let mut w = Writer::new();
        w.bytes(&77i32.to_be_bytes())
            .bool(false)
            .varint(1)
            .string("minecraft:overworld");
        w.varint(20)
            .varint(10)
            .varint(8)
            .bool(false)
            .bool(true)
            .bool(false);
        w.varint(0)
            .string("minecraft:overworld")
            .bytes(&[0; 8])
            .bytes(&[1, 255]);
        let l = parse_login(&w.0, 774).unwrap();
        assert_eq!(l.entity_id, 77);
        assert_eq!((l.view_distance, l.simulation_distance), (10, 8));
        assert!(l.respawn_screen);
        assert_eq!(
            l.dimension,
            Dimension {
                kind: vec![0],
                name: "minecraft:overworld".into()
            }
        );
        assert_eq!(l.game_mode, 1);
        assert!(l.common_spawn_info.is_none());
    }

    #[test]
    fn parses_common_spawn_info_across_protocols() {
        // 1.20.2 (764): string dimension_type, no sea_level, no enforces_secure_chat.
        let mut spawn_764 = Writer::new();
        spawn_764
            .string("minecraft:the_nether")
            .string("minecraft:the_nether")
            .bytes(&42i64.to_be_bytes())
            .bytes(&[0u8, 255u8]) // game_mode, previous_game_mode
            .bool(false) // is_debug
            .bool(false) // is_flat
            .bool(false) // has_death_location
            .varint(10); // portal_cooldown
        let mut login_764 = Writer::new();
        login_764
            .bytes(&11i32.to_be_bytes())
            .bool(false)
            .varint(1)
            .string("minecraft:the_nether")
            .varint(20)
            .varint(10)
            .varint(8)
            .bool(false)
            .bool(true)
            .bool(false)
            .bytes(&spawn_764.0);
        let parsed_764 = parse_login(&login_764.0, 764).unwrap();
        assert_eq!(parsed_764.dimension.name, "minecraft:the_nether");
        assert_eq!(
            parsed_764.common_spawn_info.as_deref(),
            Some(&spawn_764.0[..])
        );

        // 1.21.1 (767): VarInt dimension_type, with last_death_location, no sea_level, trailing enforces_secure_chat.
        let mut spawn_767 = Writer::new();
        spawn_767
            .varint(0)
            .string("minecraft:overworld")
            .bytes(&99i64.to_be_bytes())
            .bytes(&[2u8, 0u8])
            .bool(false)
            .bool(true)
            .bool(true)
            .string("minecraft:overworld")
            .bytes(&123456i64.to_be_bytes())
            .varint(5);
        let mut login_767 = Writer::new();
        login_767
            .bytes(&22i32.to_be_bytes())
            .bool(false)
            .varint(1)
            .string("minecraft:overworld")
            .varint(20)
            .varint(12)
            .varint(10)
            .bool(true)
            .bool(false)
            .bool(true)
            .bytes(&spawn_767.0)
            .bool(true); // enforces_secure_chat (excluded from CommonPlayerSpawnInfo)
        let parsed_767 = parse_login(&login_767.0, 767).unwrap();
        assert_eq!(
            parsed_767.common_spawn_info.as_deref(),
            Some(&spawn_767.0[..])
        );

        // 1.21.11 (774) & 26.2 (776): includes sea_level VarInt, trailing enforces_secure_chat excluded.
        let mut spawn_774 = Writer::new();
        spawn_774
            .varint(2)
            .string("minecraft:the_end")
            .bytes(&7i64.to_be_bytes())
            .bytes(&[0u8, 255u8])
            .bool(false)
            .bool(false)
            .bool(false)
            .varint(0)
            .varint(63); // sea_level
        let mut login_774 = Writer::new();
        login_774
            .bytes(&33i32.to_be_bytes())
            .bool(false)
            .varint(1)
            .string("minecraft:the_end")
            .varint(20)
            .varint(10)
            .varint(8)
            .bool(false)
            .bool(true)
            .bool(false)
            .bytes(&spawn_774.0)
            .bool(false); // enforces_secure_chat
        for proto in [774, 776] {
            let parsed = parse_login(&login_774.0, proto).unwrap();
            assert_eq!(parsed.common_spawn_info.as_deref(), Some(&spawn_774.0[..]));
            assert!(crate::packets::play_packets(proto).is_some());
        }

        // 26.3 (777): game_mode and optional previous_game_mode are VarInts;
        // play_packets(777) is None (falls back to normal configuration-phase switch).
        let mut spawn_777 = Writer::new();
        spawn_777
            .varint(2)
            .string("minecraft:the_end")
            .bytes(&7i64.to_be_bytes())
            .varint(1) // creative
            .varint(0) // previous_game_mode = None
            .bool(false)
            .bool(false)
            .bool(false)
            .varint(0)
            .varint(63); // sea_level
        let mut login_777 = Writer::new();
        login_777
            .bytes(&33i32.to_be_bytes())
            .bool(false)
            .varint(1)
            .string("minecraft:the_end")
            .varint(20)
            .varint(10)
            .varint(8)
            .bool(false)
            .bool(true)
            .bool(false)
            .bytes(&spawn_777.0)
            .bool(false); // enforces_secure_chat
        let parsed_777 = parse_login(&login_777.0, 777).unwrap();
        assert_eq!(parsed_777.game_mode, 1);
        assert_eq!(
            parsed_777.common_spawn_info.as_deref(),
            Some(&spawn_777.0[..])
        );
        assert!(crate::packets::play_packets(777).is_some());
    }

    #[test]
    fn respawn_swap_packets_clears_scoreboards_and_emits_respawn() {
        let proto = 774;
        let pp = crate::packets::play_packets(proto).unwrap();
        let mut tracker = WorldTracker {
            dimension: Some(Dimension {
                kind: vec![1],
                name: "minecraft:the_nether".into(),
            }),
            ..WorldTracker::default()
        };
        // Track an objective and a team from the old server.
        let mut obj = Writer::new();
        obj.string("kills").bytes(&[0]);
        tracker.observe(
            pp,
            proto,
            10,
            &obj.packet(pp.cb_scoreboard_objective.unwrap()),
        );
        let mut team = Writer::new();
        team.string("red").bytes(&[0]);
        tracker.observe(pp, proto, 10, &team.packet(pp.cb_teams.unwrap()));
        tracker.track_chunk(3, -2);

        let mut spawn = Writer::new();
        spawn
            .varint(0)
            .string("minecraft:overworld")
            .bytes(&0i64.to_be_bytes())
            .bytes(&[0u8, 255u8])
            .bool(false)
            .bool(false)
            .bool(false)
            .varint(0)
            .varint(63);
        let mut login_w = Writer::new();
        login_w
            .bytes(&42i32.to_be_bytes())
            .bool(false)
            .varint(1)
            .string("minecraft:overworld")
            .varint(20)
            .varint(12)
            .varint(9)
            .bool(true)
            .bool(false)
            .bool(true)
            .bytes(&spawn.0)
            .bool(false);
        let login = parse_login(&login_w.0, proto).unwrap();

        let pkts = tracker
            .respawn_swap_packets(pp, proto, 10, &login)
            .unwrap()
            .expect("should synthesize respawn swap");

        // Objective remove + team remove + Respawn + 5 login-only settings.
        let ids: Vec<i32> = pkts.iter().map(|p| p.id).collect();
        assert_eq!(
            ids,
            vec![
                pp.cb_scoreboard_objective.unwrap(),
                pp.cb_teams.unwrap(),
                pp.cb_respawn.unwrap(),
                pp.cb_game_state_change.unwrap(),
                pp.cb_game_state_change.unwrap(),
                pp.cb_entity_status.unwrap(),
                pp.cb_update_view_distance.unwrap(),
                pp.cb_simulation_distance.unwrap(),
            ]
        );
        // Respawn payload must be CommonPlayerSpawnInfo + data_kept (0).
        let respawn_pkt = &pkts[2];
        assert_eq!(&respawn_pkt.data[..spawn.0.len()], &spawn.0[..]);
        assert_eq!(respawn_pkt.data[spawn.0.len()], 0);
        // Entity status must target client_id (10), not server entity_id (42).
        let status_pkt = &pkts[5];
        assert_eq!(&status_pkt.data[..4], &10i32.to_be_bytes());
        assert_eq!(status_pkt.data[4], 22); // reduced_debug = true
        // Tracker must now reflect the new dimension with cleared sets.
        assert_eq!(tracker.dimension, Some(login.dimension));
        assert!(tracker.chunks.is_empty());
        assert!(tracker.objectives.is_empty());
        assert!(tracker.teams.is_empty());
    }
}
