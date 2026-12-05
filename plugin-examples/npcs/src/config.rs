//! Configuration types, default TOML, and config+data merging for the `npcs` plugin.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const DEFAULT_CLICK_COOLDOWN_MS: u64 = 1000;
pub const DEFAULT_REFRESH_SECS: u64 = 5;
pub const DEFAULT_STATUS_ONLINE: &str = "&aOnline";
pub const DEFAULT_STATUS_OFFLINE: &str = "&cOffline";
pub const DEFAULT_STATUS_UNKNOWN: &str = "&7Checking...";
pub const MAX_HOLOGRAM_LINES: usize = 8;
pub const MAX_NPC_ID_LEN: usize = 64;

/// Default `plugins/npcs.toml` written by Sweep on first run.
pub const DEFAULT_CONFIG_TOML: &str = r##"# Sweep NPCs plugin configuration (plugins/npcs.toml).
# Reload changes in-game or from the console with `/npc reload` (requires `npcs.admin`).
#
# In-game `/npc create` and `/npc skin` changes are persisted in `plugins/npcs.data.json`
# and merged on top of the `[npc.<id>]` entries below.
#
# Hologram lines support `&` color codes (up to 8 lines, no `\n` inside a line) and:
#   {players}  Online player count on the NPC's `target` server
#   {status}   Online/offline status label (`status_online`, `status_offline`, `status_unknown`)
#
# Actions on click:
#   action = "server"   + target = "survival"   Sends the player to that backend server
#   action = "message"  + text = "..."          Sends a chat message to the player (`{player}`)
#   action = "command"  + command = "..."       Runs a Sweep console command (`{player}`)

# Per-player click cooldown in milliseconds (0 disables).
click_cooldown_ms = 1000

# How often (in seconds, minimum 1) to refresh dynamic `{players}` / `{status}` holograms.
refresh_secs = 5

# Status labels substituted for `{status}` in holograms.
status_online = "&aOnline"
status_offline = "&cOffline"
status_unknown = "&7Checking..."

# Example server-portal NPC in the `lobby` overworld:
[npc.survival]
server = "lobby"
world = "minecraft:overworld"
x = 0.5
y = 65.0
z = 3.5
yaw = 180.0
pitch = 0.0
skin_player = "Notch"
# Or provide a signed Mojang texture property directly:
# skin = { value = "...", signature = "..." }
hologram = [
  "&a&lSurvival",
  "&7Players: &f{players}",
  "&7Status: {status}",
  "&eClick to play!",
]
look_at_players = true
action = "server"
target = "survival"

# Example informational NPC (`action = "message"`):
# [npc.rules]
# server = "lobby"
# x = -4.5
# y = 65.0
# z = 3.5
# yaw = 180.0
# pitch = 0.0
# skin_player = "Steve"
# hologram = ["&b&lRules", "&7Right-click to read"]
# look_at_players = true
# action = "message"
# text = "&eBe respectful and have fun, &f{player}&e!"

# Example console command NPC (`action = "command"`):
# [npc.quickplay]
# server = "lobby"
# x = 5.5
# y = 65.0
# z = 3.5
# yaw = 180.0
# pitch = 0.0
# hologram = ["&d&lQuick Play", "&7Click to join"]
# action = "command"
# command = "send {player} survival"
"##;

fn default_true() -> bool {
    true
}

fn default_click_cooldown_ms() -> u64 {
    DEFAULT_CLICK_COOLDOWN_MS
}

fn default_refresh_secs() -> u64 {
    DEFAULT_REFRESH_SECS
}

fn default_status_online() -> String {
    DEFAULT_STATUS_ONLINE.to_owned()
}

fn default_status_offline() -> String {
    DEFAULT_STATUS_OFFLINE.to_owned()
}

fn default_status_unknown() -> String {
    DEFAULT_STATUS_UNKNOWN.to_owned()
}

fn default_npcs() -> BTreeMap<String, NpcEntry> {
    let mut map = BTreeMap::new();
    map.insert(
        "survival".to_owned(),
        NpcEntry {
            server: "lobby".to_owned(),
            world: Some("minecraft:overworld".to_owned()),
            x: 0.5,
            y: 65.0,
            z: 3.5,
            yaw: 180.0,
            pitch: 0.0,
            skin: None,
            skin_player: Some("Notch".to_owned()),
            hologram: vec![
                "&a&lSurvival".to_owned(),
                "&7Players: &f{players}".to_owned(),
                "&7Status: {status}".to_owned(),
                "&eClick to play!".to_owned(),
            ],
            look_at_players: true,
            action: Some(ActionKind::Server),
            target: Some("survival".to_owned()),
            text: None,
            command: None,
        },
    );
    map
}

/// Signed Mojang texture pair for an NPC skin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkinConfig {
    pub value: String,
    pub signature: String,
}

/// Action executed when a player clicks an NPC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    Server,
    Message,
    Command,
}

/// Definition of one `[npc.<id>]` entry (used in both `npcs.toml` and `npcs.data.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NpcEntry {
    pub server: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub world: Option<String>,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skin: Option<SkinConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skin_player: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hologram: Vec<String>,
    #[serde(default = "default_true")]
    pub look_at_players: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<ActionKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

impl Default for NpcEntry {
    fn default() -> Self {
        Self {
            server: String::new(),
            world: None,
            x: 0.0,
            y: 0.0,
            z: 0.0,
            yaw: 0.0,
            pitch: 0.0,
            skin: None,
            skin_player: None,
            hologram: Vec::new(),
            look_at_players: true,
            action: None,
            target: None,
            text: None,
            command: None,
        }
    }
}

/// Top-level `plugins/npcs.toml` configuration.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct Config {
    #[serde(default = "default_click_cooldown_ms")]
    pub click_cooldown_ms: u64,
    #[serde(default = "default_refresh_secs")]
    pub refresh_secs: u64,
    #[serde(default = "default_status_online")]
    pub status_online: String,
    #[serde(default = "default_status_offline")]
    pub status_offline: String,
    #[serde(default = "default_status_unknown")]
    pub status_unknown: String,
    #[serde(default = "default_npcs")]
    pub npc: BTreeMap<String, NpcEntry>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            click_cooldown_ms: DEFAULT_CLICK_COOLDOWN_MS,
            refresh_secs: DEFAULT_REFRESH_SECS,
            status_online: default_status_online(),
            status_offline: default_status_offline(),
            status_unknown: default_status_unknown(),
            npc: default_npcs(),
        }
    }
}

impl Config {
    /// Returns `refresh_secs` clamped to Sweep's minimum 1-second timer interval.
    pub fn clamped_refresh_secs(&self) -> u64 {
        self.refresh_secs.max(1)
    }
}

/// Origin of a merged NPC entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NpcSource {
    Config,
    Saved,
}

/// Merges `[npc.*]` entries from `npcs.toml` with in-game entries stored via `data_set`.
///
/// Stored entries add new NPCs or override config entries with the same `id`.
pub fn merge_npcs(
    config_npcs: &BTreeMap<String, NpcEntry>,
    stored_npcs: &BTreeMap<String, NpcEntry>,
) -> BTreeMap<String, (NpcEntry, NpcSource)> {
    let mut merged = BTreeMap::new();
    for (id, entry) in config_npcs {
        merged.insert(id.clone(), (entry.clone(), NpcSource::Config));
    }
    for (id, entry) in stored_npcs {
        merged.insert(id.clone(), (entry.clone(), NpcSource::Saved));
    }
    merged
}

#[cfg(test)]
mod tests {
    use sweep_pdk::serde_json::json;

    use super::*;

    #[test]
    fn default_config_matches_documented_defaults() {
        let cfg = Config::default();
        assert_eq!(cfg.click_cooldown_ms, 1000);
        assert_eq!(cfg.refresh_secs, 5);
        assert_eq!(cfg.status_online, "&aOnline");
        assert_eq!(cfg.status_offline, "&cOffline");
        assert_eq!(cfg.status_unknown, "&7Checking...");

        let survival = cfg.npc.get("survival").expect("default survival npc");
        assert_eq!(survival.server, "lobby");
        assert_eq!(survival.world.as_deref(), Some("minecraft:overworld"));
        assert_eq!((survival.x, survival.y, survival.z), (0.5, 65.0, 3.5));
        assert_eq!((survival.yaw, survival.pitch), (180.0, 0.0));
        assert_eq!(survival.skin_player.as_deref(), Some("Notch"));
        assert!(survival.look_at_players);
        assert_eq!(survival.action, Some(ActionKind::Server));
        assert_eq!(survival.target.as_deref(), Some("survival"));
    }

    #[test]
    fn config_parses_all_action_and_skin_variants() {
        let cfg: Config = sweep_pdk::serde_json::from_value(json!({
            "click_cooldown_ms": 1500,
            "refresh_secs": 0,
            "status_online": "&2UP",
            "npc": {
                "portal": {
                    "server": "lobby",
                    "world": "minecraft:overworld",
                    "x": 1.5,
                    "y": 64.0,
                    "z": 2.5,
                    "yaw": 90.0,
                    "pitch": -5.0,
                    "skin": {
                        "value": "base64val",
                        "signature": "base64sig"
                    },
                    "hologram": ["&aPortal", "&7{players} online"],
                    "look_at_players": false,
                    "action": "server",
                    "target": "skyblock"
                },
                "info": {
                    "server": "lobby",
                    "x": -2.0,
                    "y": 64.0,
                    "z": 0.0,
                    "skin_player": "Alex",
                    "action": "message",
                    "text": "&eWelcome, {player}!"
                },
                "runner": {
                    "server": "lobby",
                    "x": 4.0,
                    "y": 64.0,
                    "z": 0.0,
                    "action": "command",
                    "command": "send {player} minigames"
                }
            }
        }))
        .expect("deserialize npc config");

        assert_eq!(cfg.click_cooldown_ms, 1500);
        assert_eq!(cfg.clamped_refresh_secs(), 1);
        assert_eq!(cfg.status_online, "&2UP");
        assert_eq!(cfg.npc.len(), 3);

        let portal = &cfg.npc["portal"];
        assert_eq!(portal.world.as_deref(), Some("minecraft:overworld"));
        assert_eq!(
            portal.skin,
            Some(SkinConfig {
                value: "base64val".to_owned(),
                signature: "base64sig".to_owned(),
            })
        );
        assert!(!portal.look_at_players);
        assert_eq!(portal.action, Some(ActionKind::Server));
        assert_eq!(portal.target.as_deref(), Some("skyblock"));

        let info = &cfg.npc["info"];
        assert_eq!(info.world, None);
        assert!(info.look_at_players);
        assert_eq!(info.skin_player.as_deref(), Some("Alex"));
        assert_eq!(info.action, Some(ActionKind::Message));
        assert_eq!(info.text.as_deref(), Some("&eWelcome, {player}!"));

        let runner = &cfg.npc["runner"];
        assert_eq!(runner.action, Some(ActionKind::Command));
        assert_eq!(runner.command.as_deref(), Some("send {player} minigames"));
    }

    #[test]
    fn merge_npcs_overlays_saved_entries_on_config() {
        let mut cfg_map = BTreeMap::new();
        cfg_map.insert(
            "survival".to_owned(),
            NpcEntry {
                server: "lobby".to_owned(),
                skin_player: Some("Steve".to_owned()),
                ..NpcEntry::default()
            },
        );
        cfg_map.insert(
            "guide".to_owned(),
            NpcEntry {
                server: "lobby".to_owned(),
                ..NpcEntry::default()
            },
        );

        let mut stored_map = BTreeMap::new();
        stored_map.insert(
            "survival".to_owned(),
            NpcEntry {
                server: "lobby".to_owned(),
                skin_player: Some("Notch".to_owned()),
                ..NpcEntry::default()
            },
        );
        stored_map.insert(
            "skyblock".to_owned(),
            NpcEntry {
                server: "lobby".to_owned(),
                action: Some(ActionKind::Server),
                target: Some("skyblock".to_owned()),
                ..NpcEntry::default()
            },
        );

        let merged = merge_npcs(&cfg_map, &stored_map);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged["guide"].1, NpcSource::Config);
        assert_eq!(merged["survival"].1, NpcSource::Saved);
        assert_eq!(merged["survival"].0.skin_player.as_deref(), Some("Notch"));
        assert_eq!(merged["skyblock"].1, NpcSource::Saved);
        assert_eq!(merged["skyblock"].0.target.as_deref(), Some("skyblock"));
    }
}
