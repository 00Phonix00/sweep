//! Plugin API 1.6: proxy-side NPCs and player position tracking (see "NPCs" in docs/plugins.md).

use std::borrow::Borrow;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::abi::{Error, host_call};
use crate::host::{check_host_error, parse_ok};

/// Signed Mojang skin texture property (`value` + `signature`).
///
/// Minecraft clients ignore unsigned player textures; both fields must come from a signed
/// Mojang profile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NpcSkin {
    pub value: String,
    pub signature: String,
}

impl NpcSkin {
    /// Creates a signed skin texture property from its base64 `value` and `signature`.
    pub fn new(value: impl Into<String>, signature: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            signature: signature.into(),
        }
    }
}

/// Definition of a proxy-side NPC passed to [`npc_create`] and returned by [`npc_list`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Npc {
    pub id: String,
    pub server: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world: Option<String>,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    #[serde(default)]
    pub yaw: f32,
    #[serde(default)]
    pub pitch: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skin: Option<NpcSkin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skin_player: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hologram: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub look_at_players: Option<bool>,
}

impl Npc {
    /// Creates an NPC definition with `id` (<= 64 chars) on `server` at `(0, 0, 0)`.
    pub fn new(id: impl Into<String>, server: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            server: server.into(),
            world: None,
            x: 0.0,
            y: 0.0,
            z: 0.0,
            yaw: 0.0,
            pitch: 0.0,
            skin: None,
            skin_player: None,
            hologram: Vec::new(),
            look_at_players: None,
        }
    }

    /// Sets the NPC's coordinates on its target server.
    pub fn position(mut self, x: f64, y: f64, z: f64) -> Self {
        self.x = x;
        self.y = y;
        self.z = z;
        self
    }

    /// Sets the NPC's resting head/body rotation in degrees.
    pub fn rotation(mut self, yaw: f32, pitch: f32) -> Self {
        self.yaw = yaw;
        self.pitch = pitch;
        self
    }

    /// Restricts visibility to a specific dimension name (for example `"minecraft:overworld"`).
    pub fn world(mut self, world: impl Into<String>) -> Self {
        self.world = Some(world.into());
        self
    }

    /// Sets a signed Mojang texture property for the NPC's skin.
    ///
    /// Clears any previously set `skin_player`.
    pub fn skin(mut self, value: impl Into<String>, signature: impl Into<String>) -> Self {
        self.skin = Some(NpcSkin::new(value, signature));
        self.skin_player = None;
        self
    }

    /// Resolves the NPC's skin from `name` (online profile or Mojang background lookup).
    ///
    /// Clears any previously set `skin`.
    pub fn skin_player(mut self, name: impl Into<String>) -> Self {
        self.skin_player = Some(name.into());
        self.skin = None;
        self
    }

    /// Sets static hologram lines (up to 8 lines, `&` color codes, no `\n` inside a line).
    pub fn hologram<I, S>(mut self, lines: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.hologram = lines.into_iter().map(Into::into).collect();
        self
    }

    /// Enables or disables per-viewer head tracking within 8 blocks (Sweep defaults to `true`).
    pub fn look_at_players(mut self, enabled: bool) -> Self {
        self.look_at_players = Some(enabled);
        self
    }
}

/// Partial update for an existing NPC passed to [`npc_update`].
///
/// `None` fields are omitted from the JSON request and keep their existing values.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct NpcUpdate {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub z: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub yaw: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pitch: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skin: Option<NpcSkin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skin_player: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hologram: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub look_at_players: Option<bool>,
}

impl NpcUpdate {
    /// Creates an empty update targeting NPC `id`.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            ..Self::default()
        }
    }

    /// Updates the NPC's coordinates.
    pub fn position(mut self, x: f64, y: f64, z: f64) -> Self {
        self.x = Some(x);
        self.y = Some(y);
        self.z = Some(z);
        self
    }

    /// Updates the NPC's resting rotation in degrees.
    pub fn rotation(mut self, yaw: f32, pitch: f32) -> Self {
        self.yaw = Some(yaw);
        self.pitch = Some(pitch);
        self
    }

    /// Updates the NPC's skin using a signed Mojang texture property.
    ///
    /// Clears any `skin_player` on this update.
    pub fn skin(mut self, value: impl Into<String>, signature: impl Into<String>) -> Self {
        self.skin = Some(NpcSkin::new(value, signature));
        self.skin_player = None;
        self
    }

    /// Updates the NPC's skin by player name.
    ///
    /// Clears any `skin` on this update.
    pub fn skin_player(mut self, name: impl Into<String>) -> Self {
        self.skin_player = Some(name.into());
        self.skin = None;
        self
    }

    /// Replaces the NPC's hologram lines (pass an empty iterator to clear it).
    pub fn hologram<I, S>(mut self, lines: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.hologram = Some(lines.into_iter().map(Into::into).collect());
        self
    }

    /// Enables or disables per-viewer head tracking within 8 blocks.
    pub fn look_at_players(mut self, enabled: bool) -> Self {
        self.look_at_players = Some(enabled);
        self
    }
}

/// A player's last known server, world, coordinates, and look angles from [`player_position`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Position {
    pub server: String,
    #[serde(default)]
    pub world: Option<String>,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
}

#[derive(Serialize)]
struct NpcCreateRequest<'a> {
    op: &'static str,
    #[serde(flatten)]
    npc: &'a Npc,
}

#[derive(Serialize)]
struct NpcUpdateRequest<'a> {
    op: &'static str,
    #[serde(flatten)]
    update: &'a NpcUpdate,
}

fn npc_create_request(npc: &Npc) -> Result<Value, Error> {
    Ok(serde_json::to_value(NpcCreateRequest {
        op: "npc_create",
        npc,
    })?)
}

fn npc_update_request(update: &NpcUpdate) -> Result<Value, Error> {
    Ok(serde_json::to_value(NpcUpdateRequest {
        op: "npc_update",
        update,
    })?)
}

fn npc_remove_request(id: &str) -> Value {
    json!({ "op": "npc_remove", "id": id })
}

fn npc_list_request() -> Value {
    json!({ "op": "npc_list" })
}

fn player_position_request(player: &str) -> Value {
    json!({ "op": "player_position", "player": player })
}

fn parse_npc_list(val: Value) -> Result<Vec<Npc>, Error> {
    check_host_error(&val)?;
    Ok(serde_json::from_value(val)?)
}

fn parse_player_position(val: Value) -> Result<Option<Position>, Error> {
    if val.is_null() {
        return Ok(None);
    }
    check_host_error(&val)?;
    Ok(Some(serde_json::from_value(val)?))
}

/// Creates (or replaces) a proxy-side NPC owned by this plugin (added in 1.6).
pub fn npc_create(npc: impl Borrow<Npc>) -> Result<(), Error> {
    let val = host_call(&npc_create_request(npc.borrow())?)?;
    let _ = parse_ok(val)?;
    Ok(())
}

/// Updates fields of an existing NPC owned by this plugin (added in 1.6).
///
/// Returns `false` if no NPC with `update.id` belongs to this plugin.
pub fn npc_update(update: impl Borrow<NpcUpdate>) -> Result<bool, Error> {
    let val = host_call(&npc_update_request(update.borrow())?)?;
    parse_ok(val)
}

/// Removes an NPC owned by this plugin (added in 1.6).
///
/// Returns `false` if no NPC with `id` belongs to this plugin.
pub fn npc_remove(id: &str) -> Result<bool, Error> {
    let val = host_call(&npc_remove_request(id))?;
    parse_ok(val)
}

/// Lists all NPCs currently owned by this plugin (added in 1.6).
pub fn npc_list() -> Result<Vec<Npc>, Error> {
    parse_npc_list(host_call(&npc_list_request())?)
}

/// Queries the last known position of `player` (name or UUID, added in 1.6).
///
/// Returns `Ok(None)` if the player is offline, not currently in play, or has not reported a
/// position yet.
pub fn player_position(player: &str) -> Result<Option<Position>, Error> {
    parse_player_position(host_call(&player_position_request(player))?)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn npc_create_requests_match_abi_shape() {
        let minimal = Npc::new("guide", "lobby").position(1.5, 64.0, -2.5);
        assert_eq!(
            npc_create_request(&minimal).expect("serialize minimal npc_create"),
            json!({
                "op": "npc_create",
                "id": "guide",
                "server": "lobby",
                "x": 1.5,
                "y": 64.0,
                "z": -2.5,
                "yaw": 0.0,
                "pitch": 0.0
            })
        );

        let full_skin = Npc::new("survival", "lobby")
            .world("minecraft:overworld")
            .position(0.5, 65.0, 3.5)
            .rotation(180.0, 0.0)
            .skin("ewogICJ0ZXh0dXJlcyI6e30KfQ==", "c2lnbmF0dXJl")
            .hologram(["&bSurvival", "&7Click to play"])
            .look_at_players(true);
        assert_eq!(
            npc_create_request(&full_skin).expect("serialize full npc_create with skin"),
            json!({
                "op": "npc_create",
                "id": "survival",
                "server": "lobby",
                "world": "minecraft:overworld",
                "x": 0.5,
                "y": 65.0,
                "z": 3.5,
                "yaw": 180.0,
                "pitch": 0.0,
                "skin": {
                    "value": "ewogICJ0ZXh0dXJlcyI6e30KfQ==",
                    "signature": "c2lnbmF0dXJl"
                },
                "hologram": ["&bSurvival", "&7Click to play"],
                "look_at_players": true
            })
        );

        let with_player_skin = Npc::new("creative", "lobby")
            .position(-4.0, 65.0, 2.0)
            .skin("old", "sig")
            .skin_player("Notch")
            .look_at_players(false);
        assert_eq!(
            npc_create_request(&with_player_skin).expect("serialize npc_create with skin_player"),
            json!({
                "op": "npc_create",
                "id": "creative",
                "server": "lobby",
                "x": -4.0,
                "y": 65.0,
                "z": 2.0,
                "yaw": 0.0,
                "pitch": 0.0,
                "skin_player": "Notch",
                "look_at_players": false
            })
        );
    }

    #[test]
    fn npc_update_requests_match_abi_shape() {
        let empty = NpcUpdate::new("survival");
        assert_eq!(
            npc_update_request(&empty).expect("serialize empty npc_update"),
            json!({
                "op": "npc_update",
                "id": "survival"
            })
        );

        let partial = NpcUpdate::new("survival")
            .hologram(["&bSurvival", "&712 online"])
            .look_at_players(false);
        assert_eq!(
            npc_update_request(&partial).expect("serialize partial npc_update"),
            json!({
                "op": "npc_update",
                "id": "survival",
                "hologram": ["&bSurvival", "&712 online"],
                "look_at_players": false
            })
        );

        let clear_holo = NpcUpdate::new("survival")
            .position(10.0, 70.0, -5.0)
            .rotation(90.0, -15.0)
            .skin_player("Alex")
            .hologram(Vec::<String>::new());
        assert_eq!(
            npc_update_request(&clear_holo).expect("serialize full npc_update"),
            json!({
                "op": "npc_update",
                "id": "survival",
                "x": 10.0,
                "y": 70.0,
                "z": -5.0,
                "yaw": 90.0,
                "pitch": -15.0,
                "skin_player": "Alex",
                "hologram": []
            })
        );

        let with_signed_skin = NpcUpdate::new("survival")
            .skin_player("Alex")
            .skin("val", "sig");
        assert_eq!(
            npc_update_request(&with_signed_skin).expect("serialize skin npc_update"),
            json!({
                "op": "npc_update",
                "id": "survival",
                "skin": {
                    "value": "val",
                    "signature": "sig"
                }
            })
        );
    }

    #[test]
    fn npc_remove_list_and_player_position_requests_and_responses() {
        assert_eq!(
            npc_remove_request("survival"),
            json!({ "op": "npc_remove", "id": "survival" })
        );
        assert_eq!(npc_list_request(), json!({ "op": "npc_list" }));
        assert_eq!(
            player_position_request("Notch"),
            json!({ "op": "player_position", "player": "Notch" })
        );

        let listed = parse_npc_list(json!([
            {
                "id": "survival",
                "server": "lobby",
                "world": "minecraft:overworld",
                "x": 0.5,
                "y": 65.0,
                "z": 3.5,
                "yaw": 180.0,
                "pitch": 0.0,
                "skin_player": "Notch",
                "hologram": ["&bSurvival"],
                "look_at_players": true
            },
            {
                "id": "guide",
                "server": "lobby",
                "world": null,
                "x": 2.0,
                "y": 64.0,
                "z": 0.0,
                "yaw": 0.0,
                "pitch": 0.0,
                "look_at_players": false
            }
        ]))
        .expect("parse npc_list response");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, "survival");
        assert_eq!(listed[0].world.as_deref(), Some("minecraft:overworld"));
        assert_eq!(listed[0].skin_player.as_deref(), Some("Notch"));
        assert_eq!(listed[0].hologram, vec!["&bSurvival"]);
        assert_eq!(listed[0].look_at_players, Some(true));
        assert_eq!(listed[1].id, "guide");
        assert_eq!(listed[1].world, None);
        assert_eq!(listed[1].look_at_players, Some(false));

        assert!(matches!(
            parse_npc_list(json!({ "error": "failed" })),
            Err(Error::Host(msg)) if msg == "failed"
        ));

        let pos = parse_player_position(json!({
            "server": "lobby",
            "world": "minecraft:overworld",
            "x": 12.25,
            "y": 64.0,
            "z": -8.75,
            "yaw": 45.0,
            "pitch": 10.5
        }))
        .expect("parse player_position");
        assert_eq!(
            pos,
            Some(Position {
                server: "lobby".to_owned(),
                world: Some("minecraft:overworld".to_owned()),
                x: 12.25,
                y: 64.0,
                z: -8.75,
                yaw: 45.0,
                pitch: 10.5,
            })
        );

        assert_eq!(parse_player_position(Value::Null).unwrap(), None);
        assert!(matches!(
            parse_player_position(json!({ "error": "invalid player" })),
            Err(Error::Host(msg)) if msg == "invalid player"
        ));
    }
}
