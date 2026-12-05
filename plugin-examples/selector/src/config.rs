//! Configuration types and embedded default TOML for the `selector` plugin.

use std::collections::BTreeMap;

use serde::Deserialize;

pub const DEFAULT_ROWS: u8 = 3;
pub const MIN_ROWS: u8 = 1;
pub const MAX_ROWS: u8 = 6;
pub const DEFAULT_REFRESH_MS: u64 = 2000;
pub const MIN_REFRESH_MS: u64 = 50;

/// Default `plugins/selector.toml` written by Sweep on first run.
pub const DEFAULT_CONFIG_TOML: &str = r##"# Sweep server selector plugin configuration (plugins/selector.toml).
# Reload changes in-game or from the console with `/servers reload` (requires `selector.admin`).
#
# Text uses `&` color codes (`&a`, `&b`, `&l`, `&r`, ...).
# Server item name and lore placeholders:
#   {server}   Server name (the key under `[servers.<name>]`)
#   {players}  Current player count on the server (from Sweep's `servers` op)
#   {status}   Online/offline status text (`status_online`, `status_offline`, `status_unknown`)

# Optional permission required to run `/servers` or `/menu` (empty = anyone can open).
permission = ""

# Menu window title and row count (1..=6).
title = "&8Servers"
rows = 3

# How often (in milliseconds, minimum 50) to refresh open menus via `gui_set`.
refresh_ms = 2000

# Status labels substituted for `{status}`.
status_online = "&aOnline"
status_offline = "&cOffline"
status_unknown = "&7Checking..."

# Extra styling applied to the server the player is already on.
current_server_lore = "&aYou are here"
current_server_glow = true

# Sounds played when clicking server entries (leave empty "" to disable).
click_sound = "ui.button.click"
already_here_sound = "entity.villager.no"

# Welcome title and actionbar shown on `connected`.
# Supported placeholders: `{server}`, `{player}` (plus Sweep's `%server%`, `%player%`, ...).
[welcome]
title_enabled = true
title = "&b{server}"
subtitle = "&7Welcome!"
fade_in = 10
stay = 70
fade_out = 20
actionbar_enabled = true
actionbar = "&7Connected to &b{server} &8| &7Use &e/servers &7to switch"

# Server entries shown in `/servers` (`[servers.<server_name>]`).
# Optional `head = "<base64 textures>"` turns the entry into a custom `player_head` icon.
[servers.lobby]
slot = 11
item = "minecraft:compass"
# head = "<base64 textures value>"
name = "&b&lLobby"
lore = [
  "&7Main hub server",
  "",
  "&7Players: &f{players}",
  "&7Status: {status}",
]

[servers.survival]
slot = 15
item = "minecraft:grass_block"
name = "&a&lSurvival"
lore = [
  "&7Classic survival world",
  "",
  "&7Players: &f{players}",
  "&7Status: {status}",
]
"##;

fn default_true() -> bool {
    true
}

fn default_title() -> String {
    "&8Servers".to_owned()
}

fn default_rows() -> u8 {
    DEFAULT_ROWS
}

fn default_refresh_ms() -> u64 {
    DEFAULT_REFRESH_MS
}

fn default_status_online() -> String {
    "&aOnline".to_owned()
}

fn default_status_offline() -> String {
    "&cOffline".to_owned()
}

fn default_status_unknown() -> String {
    "&7Checking...".to_owned()
}

fn default_current_server_lore() -> String {
    "&aYou are here".to_owned()
}

fn default_click_sound() -> String {
    "ui.button.click".to_owned()
}

fn default_already_here_sound() -> String {
    "entity.villager.no".to_owned()
}

fn default_welcome_title() -> String {
    "&b{server}".to_owned()
}

fn default_welcome_subtitle() -> String {
    "&7Welcome!".to_owned()
}

fn default_fade_in() -> u32 {
    10
}

fn default_stay() -> u32 {
    70
}

fn default_fade_out() -> u32 {
    20
}

fn default_actionbar() -> String {
    "&7Connected to &b{server} &8| &7Use &e/servers &7to switch".to_owned()
}

fn default_count() -> u8 {
    1
}

fn default_servers() -> BTreeMap<String, ServerEntry> {
    let mut map = BTreeMap::new();
    map.insert(
        "lobby".to_owned(),
        ServerEntry {
            slot: 11,
            item: "minecraft:compass".to_owned(),
            count: 1,
            name: "&b&lLobby".to_owned(),
            lore: vec![
                "&7Main hub server".to_owned(),
                String::new(),
                "&7Players: &f{players}".to_owned(),
                "&7Status: {status}".to_owned(),
            ],
            glow: false,
            head: None,
        },
    );
    map.insert(
        "survival".to_owned(),
        ServerEntry {
            slot: 15,
            item: "minecraft:grass_block".to_owned(),
            count: 1,
            name: "&a&lSurvival".to_owned(),
            lore: vec![
                "&7Classic survival world".to_owned(),
                String::new(),
                "&7Players: &f{players}".to_owned(),
                "&7Status: {status}".to_owned(),
            ],
            glow: false,
            head: None,
        },
    );
    map
}

/// Welcome title and actionbar configuration shown on `connected`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct WelcomeConfig {
    #[serde(default = "default_true")]
    pub title_enabled: bool,
    #[serde(default = "default_welcome_title")]
    pub title: String,
    #[serde(default = "default_welcome_subtitle")]
    pub subtitle: String,
    #[serde(default = "default_fade_in")]
    pub fade_in: u32,
    #[serde(default = "default_stay")]
    pub stay: u32,
    #[serde(default = "default_fade_out")]
    pub fade_out: u32,
    #[serde(default = "default_true")]
    pub actionbar_enabled: bool,
    #[serde(default = "default_actionbar")]
    pub actionbar: String,
}

impl Default for WelcomeConfig {
    fn default() -> Self {
        Self {
            title_enabled: true,
            title: default_welcome_title(),
            subtitle: default_welcome_subtitle(),
            fade_in: default_fade_in(),
            stay: default_stay(),
            fade_out: default_fade_out(),
            actionbar_enabled: true,
            actionbar: default_actionbar(),
        }
    }
}

/// One server button in `plugins/selector.toml` (`[servers.<name>]`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ServerEntry {
    pub slot: u8,
    pub item: String,
    #[serde(default = "default_count")]
    pub count: u8,
    pub name: String,
    pub lore: Vec<String>,
    pub glow: bool,
    pub head: Option<String>,
}

impl Default for ServerEntry {
    fn default() -> Self {
        Self {
            slot: 0,
            item: "minecraft:compass".to_owned(),
            count: 1,
            name: String::new(),
            lore: Vec::new(),
            glow: false,
            head: None,
        }
    }
}

/// Top-level `plugins/selector.toml` configuration.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Config {
    pub permission: String,
    #[serde(default = "default_title")]
    pub title: String,
    #[serde(default = "default_rows")]
    pub rows: u8,
    #[serde(default = "default_refresh_ms")]
    pub refresh_ms: u64,
    #[serde(default = "default_status_online")]
    pub status_online: String,
    #[serde(default = "default_status_offline")]
    pub status_offline: String,
    #[serde(default = "default_status_unknown")]
    pub status_unknown: String,
    #[serde(default = "default_current_server_lore")]
    pub current_server_lore: String,
    #[serde(default = "default_true")]
    pub current_server_glow: bool,
    #[serde(default = "default_click_sound")]
    pub click_sound: String,
    #[serde(default = "default_already_here_sound")]
    pub already_here_sound: String,
    pub welcome: WelcomeConfig,
    #[serde(default = "default_servers")]
    pub servers: BTreeMap<String, ServerEntry>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            permission: String::new(),
            title: default_title(),
            rows: default_rows(),
            refresh_ms: default_refresh_ms(),
            status_online: default_status_online(),
            status_offline: default_status_offline(),
            status_unknown: default_status_unknown(),
            current_server_lore: default_current_server_lore(),
            current_server_glow: true,
            click_sound: default_click_sound(),
            already_here_sound: default_already_here_sound(),
            welcome: WelcomeConfig::default(),
            servers: default_servers(),
        }
    }
}

impl Config {
    /// Returns `rows` clamped to Minecraft's valid `1..=6` chest row range.
    pub fn clamped_rows(&self) -> u8 {
        self.rows.clamp(MIN_ROWS, MAX_ROWS)
    }

    /// Returns the slot capacity (`rows * 9`) for [`Self::clamped_rows`].
    pub fn slot_count(&self) -> u8 {
        self.clamped_rows() * 9
    }

    /// Returns `refresh_ms` clamped to Sweep's minimum `50` ms timer interval.
    pub fn clamped_refresh_ms(&self) -> u64 {
        self.refresh_ms.max(MIN_REFRESH_MS)
    }
}

#[cfg(test)]
mod tests {
    use sweep_pdk::serde_json::json;

    use super::*;

    #[test]
    fn default_config_matches_documented_defaults() {
        let cfg = Config::default();
        assert_eq!(cfg.permission, "");
        assert_eq!(cfg.title, "&8Servers");
        assert_eq!(cfg.rows, 3);
        assert_eq!(cfg.clamped_rows(), 3);
        assert_eq!(cfg.slot_count(), 27);
        assert_eq!(cfg.refresh_ms, 2000);
        assert_eq!(cfg.current_server_lore, "&aYou are here");
        assert!(cfg.current_server_glow);
        assert_eq!(cfg.click_sound, "ui.button.click");
        assert_eq!(cfg.already_here_sound, "entity.villager.no");
        assert!(cfg.welcome.title_enabled);
        assert_eq!(cfg.welcome.title, "&b{server}");
        assert_eq!(cfg.welcome.subtitle, "&7Welcome!");
        assert!(cfg.welcome.actionbar_enabled);

        let lobby = cfg.servers.get("lobby").expect("default lobby entry");
        assert_eq!(lobby.slot, 11);
        assert_eq!(lobby.item, "minecraft:compass");

        let survival = cfg.servers.get("survival").expect("default survival entry");
        assert_eq!(survival.slot, 15);
        assert_eq!(survival.item, "minecraft:grass_block");
    }

    #[test]
    fn config_deserializes_partial_and_disabled_welcome_fields() {
        let cfg: Config = sweep_pdk::serde_json::from_value(json!({
            "permission": "selector.use",
            "title": "&9Choose a Realm",
            "rows": 9,
            "refresh_ms": 10,
            "welcome": {
                "title_enabled": false,
                "actionbar_enabled": false
            },
            "servers": {
                "creative": {
                    "slot": 13,
                    "item": "diamond_block",
                    "name": "&dCreative",
                    "lore": ["&7Online: {players}"],
                    "glow": true
                },
                "skyblock": {
                    "slot": 14,
                    "head": "eyJ0ZXh0dXJlcyI6e319",
                    "name": "&bSkyblock"
                }
            }
        }))
        .expect("deserialize partial selector config");

        assert_eq!(cfg.permission, "selector.use");
        assert_eq!(cfg.title, "&9Choose a Realm");
        assert_eq!(cfg.clamped_rows(), 6);
        assert_eq!(cfg.clamped_refresh_ms(), 50);
        assert!(!cfg.welcome.title_enabled);
        assert!(!cfg.welcome.actionbar_enabled);
        assert_eq!(cfg.servers.len(), 2);
        let creative = &cfg.servers["creative"];
        assert_eq!(creative.slot, 13);
        assert_eq!(creative.count, 1);
        assert!(creative.glow);
        assert_eq!(creative.head, None);
        let skyblock = &cfg.servers["skyblock"];
        assert_eq!(skyblock.head.as_deref(), Some("eyJ0ZXh0dXJlcyI6e319"));
    }
}
