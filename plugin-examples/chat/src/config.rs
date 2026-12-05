//! Configuration types and embedded default TOML for the `chat` plugin.

use serde::Deserialize;

pub const DEFAULT_CHAT_FORMAT: &str = "%prefix%{player}%suffix%&7: &f{message}";
pub const DEFAULT_STAFF_FORMAT: &str = "&8[&bStaff&8] %prefix%{player}%suffix%&7: &f{message}";
pub const DEFAULT_COOLDOWN_MS: u64 = 1000;
pub const DEFAULT_COOLDOWN_MESSAGE: &str = "&cPlease wait {seconds}s before chatting again.";
pub const DEFAULT_REPEAT_MESSAGE: &str = "&cPlease do not repeat the same message.";
pub const DEFAULT_MUTED_MESSAGE: &str = "&cYou are muted{duration}&c: &f{reason}";
pub const DEFAULT_MUTE_REASON: &str = "No reason given";

/// Default `plugins/chat.toml` written by Sweep on first run.
pub const DEFAULT_CONFIG_TOML: &str = r##"# Sweep chat plugin configuration (plugins/chat.toml).
# Reload changes in-game or from the console with `/chat reload` (requires `chat.admin`).
#
# Text uses `&` color codes (`&a`, `&b`, `&l`, `&r`, ...).
# Chat format placeholders:
#   %prefix%   Player's permission prefix (from `player.prefix`, empty if unset)
#   %suffix%   Player's permission suffix (from `player.suffix`, empty if unset)
#   %group%    Player's primary permission group
#   %server%   Player's current backend server name
#   {player}   Player username
#   {message}  Chat message (after word filtering)

# Broadcast scope:
# - "global": every player on the proxy receives chat messages
# - "server": only players on the sender's current backend server receive chat messages
scope = "global"

# Format applied to every player chat message.
format = "%prefix%{player}%suffix%&7: &f{message}"

# Case-insensitive word filter (matched words are replaced with `*`).
[filter]
enabled = true
words = []

# Anti-spam protections.
[spam]
enabled = true
# Minimum interval in milliseconds between messages from the same player (0 disables).
cooldown_ms = 1000
# Block sending the exact same message twice in a row (case-insensitive).
block_repeat = true
# Messages sent to the player when blocked by anti-spam (`{seconds}` = remaining seconds).
cooldown_message = "&cPlease wait {seconds}s before chatting again."
repeat_message = "&cPlease do not repeat the same message."

# Mute messages (mutes are persisted in `plugins/chat.data.json`).
[mutes]
# Available placeholders: `{duration}` (e.g. " for 5m 10s" or ""), `{reason}`.
muted_message = "&cYou are muted{duration}&c: &f{reason}"
default_reason = "No reason given"

# Staff chat (`/sc <message>`, requires `chat.staff`).
[staff]
format = "&8[&bStaff&8] %prefix%{player}%suffix%&7: &f{message}"
"##;

fn default_true() -> bool {
    true
}

fn default_chat_format() -> String {
    DEFAULT_CHAT_FORMAT.to_owned()
}

fn default_staff_format() -> String {
    DEFAULT_STAFF_FORMAT.to_owned()
}

fn default_cooldown_ms() -> u64 {
    DEFAULT_COOLDOWN_MS
}

fn default_cooldown_message() -> String {
    DEFAULT_COOLDOWN_MESSAGE.to_owned()
}

fn default_repeat_message() -> String {
    DEFAULT_REPEAT_MESSAGE.to_owned()
}

fn default_muted_message() -> String {
    DEFAULT_MUTED_MESSAGE.to_owned()
}

fn default_mute_reason() -> String {
    DEFAULT_MUTE_REASON.to_owned()
}

/// Broadcast scope for regular player chat.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChatScope {
    #[default]
    Global,
    Server,
}

/// Word filter settings (`[filter]`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct FilterConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub words: Vec<String>,
}

impl Default for FilterConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            words: Vec::new(),
        }
    }
}

/// Anti-spam settings (`[spam]`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SpamConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_cooldown_ms")]
    pub cooldown_ms: u64,
    #[serde(default = "default_true")]
    pub block_repeat: bool,
    #[serde(default = "default_cooldown_message")]
    pub cooldown_message: String,
    #[serde(default = "default_repeat_message")]
    pub repeat_message: String,
}

impl Default for SpamConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            cooldown_ms: DEFAULT_COOLDOWN_MS,
            block_repeat: true,
            cooldown_message: default_cooldown_message(),
            repeat_message: default_repeat_message(),
        }
    }
}

/// Mute formatting settings (`[mutes]`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct MutesConfig {
    #[serde(default = "default_muted_message")]
    pub muted_message: String,
    #[serde(default = "default_mute_reason")]
    pub default_reason: String,
}

impl Default for MutesConfig {
    fn default() -> Self {
        Self {
            muted_message: default_muted_message(),
            default_reason: default_mute_reason(),
        }
    }
}

/// Staff chat settings (`[staff]`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct StaffConfig {
    #[serde(default = "default_staff_format")]
    pub format: String,
}

impl Default for StaffConfig {
    fn default() -> Self {
        Self {
            format: default_staff_format(),
        }
    }
}

/// Top-level `plugins/chat.toml` configuration.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Config {
    pub scope: ChatScope,
    #[serde(default = "default_chat_format")]
    pub format: String,
    pub filter: FilterConfig,
    pub spam: SpamConfig,
    pub mutes: MutesConfig,
    pub staff: StaffConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            scope: ChatScope::Global,
            format: default_chat_format(),
            filter: FilterConfig::default(),
            spam: SpamConfig::default(),
            mutes: MutesConfig::default(),
            staff: StaffConfig::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use sweep_pdk::serde_json::json;

    use super::*;

    #[test]
    fn default_config_matches_expected_defaults() {
        let cfg = Config::default();
        assert_eq!(cfg.scope, ChatScope::Global);
        assert_eq!(cfg.format, "%prefix%{player}%suffix%&7: &f{message}");
        assert!(cfg.filter.enabled);
        assert!(cfg.filter.words.is_empty());
        assert!(cfg.spam.enabled);
        assert_eq!(cfg.spam.cooldown_ms, 1000);
        assert!(cfg.spam.block_repeat);
        assert_eq!(
            cfg.staff.format,
            "&8[&bStaff&8] %prefix%{player}%suffix%&7: &f{message}"
        );
    }

    #[test]
    fn partial_config_deserializes_with_defaults() {
        let cfg: Config = sweep_pdk::serde_json::from_value(json!({
            "scope": "server",
            "filter": {
                "words": ["bad", "worse"]
            },
            "spam": {
                "cooldown_ms": 2500,
                "block_repeat": false
            }
        }))
        .expect("deserialize partial chat config");

        assert_eq!(cfg.scope, ChatScope::Server);
        assert_eq!(cfg.format, DEFAULT_CHAT_FORMAT);
        assert!(cfg.filter.enabled);
        assert_eq!(cfg.filter.words, vec!["bad", "worse"]);
        assert_eq!(cfg.spam.cooldown_ms, 2500);
        assert!(!cfg.spam.block_repeat);
    }
}
