//! Configuration types and embedded default TOML for the `tab` plugin.

use std::collections::HashMap;

use serde::Deserialize;
use sweep_pdk::{BarColor, BarStyle};

const DEFAULT_REFRESH_MS: u64 = 1000;
pub const MIN_REFRESH_MS: u64 = 50;
const DEFAULT_TIME_FORMAT: &str = "%H:%M";
const DEFAULT_DATE_FORMAT: &str = "%d/%m/%Y";
const DEFAULT_TABLIST_FORMAT: &str = "%prefix%%player%%suffix%";
const DEFAULT_NAMETAG_PREFIX: &str = "%prefix%";
const DEFAULT_NAMETAG_SUFFIX: &str = "%suffix%";
pub const MAX_SIDEBAR_LINES: usize = 15;

pub const VALID_NAMETAG_COLORS: &[&str] = &[
    "black",
    "dark_blue",
    "dark_green",
    "dark_aqua",
    "dark_red",
    "dark_purple",
    "gold",
    "gray",
    "dark_gray",
    "blue",
    "green",
    "aqua",
    "red",
    "light_purple",
    "yellow",
    "white",
];

/// Default `plugins/tab.toml` written by Sweep on first run.
pub const DEFAULT_CONFIG_TOML: &str = r##"# Sweep tab plugin configuration (plugins/tab.toml).
# Reload changes in-game or from the console with `/tab reload` (requires `tab.admin`).
#
# Text uses `&` color codes (`&a`, `&b`, `&l`, `&r`, ...).
# Available placeholders:
#   %player%          Player username
#   %uuid%            Player UUID
#   %server%          Current backend server name
#   %online%          Total players online on the proxy
#   %max%             Proxy max players
#   %server_online%   Players online on the player's current server
#   %ping%            Ping in ms, or `?` before the first measurement
#   %ping_colored%    Ping prefixed with &a (<80), &e (<150), &6 (<300), &c (>=300), or `?`
#   %prefix%          Highest-priority permission prefix (empty if none)
#   %suffix%          Highest-priority permission suffix (empty if none)
#   %group%           Primary permission group
#   %weight%          Primary group weight
#   %time%            Formatted wall-clock time (`time_format` + `utc_offset_minutes`)
#   %date%            Formatted calendar date (`date_format` + `utc_offset_minutes`)
#   %animation:<id>%  Current frame of `[animations.<id>]`

# Refresh period in milliseconds (minimum 50).
# Automatically lowered to the smallest `interval_ms` of any animation in use (minimum 50).
refresh_ms = 1000

# Shared tab list server groups. Players on servers in the same group see each other
# in the tab list across server boundaries. `[["*"]]` shares everyone; `[]` disables.
global_groups = [["*"]]

# Timezone offset from UTC in minutes (e.g. 60 for UTC+1, -300 for UTC-5).
utc_offset_minutes = 0
time_format = "%H:%M"
date_format = "%d/%m/%Y"

# Tab list header and footer (lines are joined with `\n`).
[header_footer]
enabled = true
header = [
  "",
  "&b&lSWEEP NETWORK",
  "&7Welcome, &f%player%&7!",
  "",
]
footer = [
  "",
  "&7Server: &e%server% &8| &7Online: &a%online%&7/&a%max%",
  "&7Ping: %ping_colored%ms &8| &7%time%",
  "",
]

# Optional per-server header/footer overrides (omit `header` or `footer` to inherit).
# [header_footer.servers.lobby]
# header = ["", "&b&lLOBBY", ""]
# footer = ["", "&7Players in lobby: &a%server_online%", ""]

# Player display names and sorting in the tab list.
[tablist]
enabled = true
format = "%prefix%%player%%suffix%"
# When true, sends the player's `weight` as tab `order` (higher first, MC 1.21.2+).
sort_by_weight = true

# Optional per-group format overrides (`[tablist.groups.<group>]`).
# [tablist.groups.admin]
# format = "&c[Admin] &f%player%%suffix%"

# Optional per-server format overrides (`[tablist.servers.<server>]`).
# [tablist.servers.lobby]
# format = "&7[L] %prefix%%player%%suffix%"

# Player name tags above heads (takes over the player's client team).
[nametags]
enabled = true
prefix = "%prefix%"
suffix = "%suffix%"
# Optional team color: black, dark_blue, dark_green, dark_aqua, dark_red, dark_purple,
# gold, gray, dark_gray, blue, green, aqua, red, light_purple, yellow, white ("" = none).
color = ""

# Optional scoreboard sidebar (up to 15 lines).
# While enabled, backend sidebars are hidden unless the server is in `disabled_servers`.
[sidebar]
enabled = false
title = "&b&lSWEEP NETWORK"
lines = [
  "&7&m----------------",
  "&fPlayer: &a%player%",
  "&fGroup: &e%group%",
  "&fServer: &b%server%",
  "&fOnline: &a%online%&7/&a%max%",
  "&fPing: %ping_colored%",
  "",
  "&7%date% %time%",
  "&7&m----------------",
]
disabled_servers = []

# Optional boss bars (repeat `[[bossbars]]` to add multiple bars).
# Valid colors: pink, blue, red, green, yellow, purple, white
# Valid styles: progress, notched_6, notched_10, notched_12, notched_20
#
# [[bossbars]]
# id = "welcome"
# text = "&eWelcome to Sweep, &f%player%&e! &7(%online%/%max%)"
# color = "yellow"
# style = "progress"
# progress = 1.0
# servers = [] # empty or omitted = all servers

# Optional stateless frame animations referenced as `%animation:<name>%`.
#
# [animations.title]
# interval_ms = 500
# frames = [
#   "&b&lSWEEP",
#   "&3&lSWEEP",
#   "&f&lSWEEP",
# ]
"##;

fn default_true() -> bool {
    true
}

fn default_refresh_ms() -> u64 {
    DEFAULT_REFRESH_MS
}

fn default_global_groups() -> Vec<Vec<String>> {
    vec![vec!["*".to_owned()]]
}

fn default_time_format() -> String {
    DEFAULT_TIME_FORMAT.to_owned()
}

fn default_date_format() -> String {
    DEFAULT_DATE_FORMAT.to_owned()
}

fn default_tablist_format() -> String {
    DEFAULT_TABLIST_FORMAT.to_owned()
}

fn default_nametag_prefix() -> String {
    DEFAULT_NAMETAG_PREFIX.to_owned()
}

fn default_nametag_suffix() -> String {
    DEFAULT_NAMETAG_SUFFIX.to_owned()
}

fn default_progress() -> f32 {
    1.0
}

/// Top-level `plugins/tab.toml` configuration.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    #[serde(default = "default_refresh_ms")]
    pub refresh_ms: u64,
    #[serde(default = "default_global_groups")]
    pub global_groups: Vec<Vec<String>>,
    pub utc_offset_minutes: i32,
    #[serde(default = "default_time_format")]
    pub time_format: String,
    #[serde(default = "default_date_format")]
    pub date_format: String,
    pub header_footer: HeaderFooterConfig,
    pub tablist: TablistConfig,
    pub nametags: NameTagsConfig,
    pub sidebar: SidebarConfig,
    pub bossbars: Vec<BossBarConfig>,
    pub animations: HashMap<String, AnimationConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            refresh_ms: DEFAULT_REFRESH_MS,
            global_groups: default_global_groups(),
            utc_offset_minutes: 0,
            time_format: DEFAULT_TIME_FORMAT.to_owned(),
            date_format: DEFAULT_DATE_FORMAT.to_owned(),
            header_footer: HeaderFooterConfig::default(),
            tablist: TablistConfig::default(),
            nametags: NameTagsConfig::default(),
            sidebar: SidebarConfig::default(),
            bossbars: Vec::new(),
            animations: HashMap::new(),
        }
    }
}

/// Global and per-server tab list header/footer configuration.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct HeaderFooterConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub header: Vec<String>,
    pub footer: Vec<String>,
    pub servers: HashMap<String, HeaderFooterOverride>,
}

impl Default for HeaderFooterConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            header: vec![
                String::new(),
                "&b&lSWEEP NETWORK".to_owned(),
                "&7Welcome, &f%player%&7!".to_owned(),
                String::new(),
            ],
            footer: vec![
                String::new(),
                "&7Server: &e%server% &8| &7Online: &a%online%&7/&a%max%".to_owned(),
                "&7Ping: %ping_colored%ms &8| &7%time%".to_owned(),
                String::new(),
            ],
            servers: HashMap::new(),
        }
    }
}

/// Per-server header/footer override.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct HeaderFooterOverride {
    pub enabled: Option<bool>,
    pub header: Option<Vec<String>>,
    pub footer: Option<Vec<String>>,
}

/// Tab list player display-name and sorting configuration.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TablistConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_tablist_format")]
    pub format: String,
    #[serde(default = "default_true")]
    pub sort_by_weight: bool,
    pub groups: HashMap<String, TablistOverride>,
    pub servers: HashMap<String, TablistOverride>,
}

impl Default for TablistConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            format: DEFAULT_TABLIST_FORMAT.to_owned(),
            sort_by_weight: true,
            groups: HashMap::new(),
            servers: HashMap::new(),
        }
    }
}

/// Per-group or per-server tab list format override.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TablistOverride {
    pub format: Option<String>,
}

/// Player name tag defaults (`[nametags]`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct NameTagsConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_nametag_prefix")]
    pub prefix: String,
    #[serde(default = "default_nametag_suffix")]
    pub suffix: String,
    pub color: String,
}

impl Default for NameTagsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            prefix: DEFAULT_NAMETAG_PREFIX.to_owned(),
            suffix: DEFAULT_NAMETAG_SUFFIX.to_owned(),
            color: String::new(),
        }
    }
}

/// Sidebar scoreboard configuration.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SidebarConfig {
    pub enabled: bool,
    pub title: String,
    pub lines: Vec<String>,
    pub disabled_servers: Vec<String>,
}

/// Boss bar entry in `[[bossbars]]`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default)]
pub struct BossBarConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub id: String,
    pub text: String,
    pub color: ConfigBarColor,
    pub style: ConfigBarStyle,
    #[serde(default = "default_progress")]
    pub progress: f32,
    pub servers: Vec<String>,
}

impl Default for BossBarConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            id: String::new(),
            text: String::new(),
            color: ConfigBarColor::Purple,
            style: ConfigBarStyle::Progress,
            progress: 1.0,
            servers: Vec::new(),
        }
    }
}

impl BossBarConfig {
    /// Returns `true` if this bar should be shown to a player on `server`.
    pub fn matches_server(&self, server: &str) -> bool {
        self.servers.is_empty() || self.servers.iter().any(|s| s == server)
    }
}

/// Boss bar colors accepted in `plugins/tab.toml`.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConfigBarColor {
    Pink,
    Blue,
    Red,
    Green,
    Yellow,
    #[default]
    Purple,
    White,
}

impl From<ConfigBarColor> for BarColor {
    fn from(color: ConfigBarColor) -> Self {
        match color {
            ConfigBarColor::Pink => BarColor::Pink,
            ConfigBarColor::Blue => BarColor::Blue,
            ConfigBarColor::Red => BarColor::Red,
            ConfigBarColor::Green => BarColor::Green,
            ConfigBarColor::Yellow => BarColor::Yellow,
            ConfigBarColor::Purple => BarColor::Purple,
            ConfigBarColor::White => BarColor::White,
        }
    }
}

/// Boss bar styles accepted in `plugins/tab.toml`.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
pub enum ConfigBarStyle {
    #[default]
    #[serde(rename = "progress")]
    Progress,
    #[serde(rename = "notched_6", alias = "notched6")]
    Notched6,
    #[serde(rename = "notched_10", alias = "notched10")]
    Notched10,
    #[serde(rename = "notched_12", alias = "notched12")]
    Notched12,
    #[serde(rename = "notched_20", alias = "notched20")]
    Notched20,
}

impl From<ConfigBarStyle> for BarStyle {
    fn from(style: ConfigBarStyle) -> Self {
        match style {
            ConfigBarStyle::Progress => BarStyle::Progress,
            ConfigBarStyle::Notched6 => BarStyle::Notched6,
            ConfigBarStyle::Notched10 => BarStyle::Notched10,
            ConfigBarStyle::Notched12 => BarStyle::Notched12,
            ConfigBarStyle::Notched20 => BarStyle::Notched20,
        }
    }
}

/// Stateless frame animation definition (`[animations.<name>]`).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AnimationConfig {
    #[serde(default = "default_refresh_ms")]
    pub interval_ms: u64,
    pub frames: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_uses_expected_defaults() {
        let cfg = Config::default();
        assert_eq!(cfg.refresh_ms, 1000);
        assert_eq!(cfg.global_groups, vec![vec!["*".to_owned()]]);
        assert_eq!(cfg.utc_offset_minutes, 0);
        assert_eq!(cfg.time_format, "%H:%M");
        assert_eq!(cfg.date_format, "%d/%m/%Y");
        assert!(cfg.header_footer.enabled);
        assert!(cfg.tablist.enabled);
        assert_eq!(cfg.tablist.format, "%prefix%%player%%suffix%");
        assert!(cfg.tablist.sort_by_weight);
        assert!(cfg.nametags.enabled);
        assert_eq!(cfg.nametags.prefix, "%prefix%");
        assert_eq!(cfg.nametags.suffix, "%suffix%");
        assert_eq!(cfg.nametags.color, "");
        assert!(!cfg.sidebar.enabled);
        assert!(cfg.bossbars.is_empty());
    }

    #[test]
    fn bossbar_matches_server_filter() {
        let all = BossBarConfig::default();
        assert!(all.matches_server("lobby"));
        assert!(all.matches_server("survival"));

        let filtered = BossBarConfig {
            servers: vec!["lobby".to_owned(), "hub".to_owned()],
            ..BossBarConfig::default()
        };
        assert!(filtered.matches_server("lobby"));
        assert!(filtered.matches_server("hub"));
        assert!(!filtered.matches_server("survival"));
    }
}
