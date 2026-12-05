//! Configuration structs and defaults for ProxyCore (`plugins/proxycore.toml`).

use serde::Deserialize;

/// Default `plugins/proxycore.toml` written by Sweep on first load if missing.
pub const DEFAULT_CONFIG_TOML: &str = r#"# ProxyCore configuration for Sweep

[lobby]
# Primary command name (e.g. /lobby)
command-name = "lobby"
# Command aliases routed to the lobby command
command-aliases = ["hub"]
# Target backend server name
target-server = "lobby"
# Required permission (empty = everyone)
permission = ""

[chat]
# Enable global cross-server chat formatting
enabled = true
# Chat format (supports MiniMessage tags, <gradient:#hex1:#hex2>, & codes, and &#RRGGBB)
# Placeholders: <player>, <message>, <server>
format = " &a&l<player> &2>> &7<message>"
# Minimum seconds between chat messages per player (0 disables)
delay-seconds = 3
# Message shown when a player chats too quickly (empty = silent block)
# Placeholders: <delay>, <player>, <server>
delay-message = " &4&l> &cWait &e<delay> &cmore seconds"
# Log blocked chat messages to the Sweep console
debug-cancellations = false
# Any matching permission bypasses the chat delay
delay-bypass-permissions = ["proxycore.chat.bypass", "group.vip"]

[chat.links]
# Make URLs and domains clickable in global chat and private messages
enabled = true
# Color for clickable links (MiniMessage color name or #RRGGBB, with or without < >)
color = "blue"
# Underline clickable links
underline = false

[msg]
# Primary private message command
command-name = "msg"
# Aliases for the private message command
command-aliases = ["tell", "w"]
# Primary reply command
reply-command-name = "reply"
# Aliases for the reply command
reply-command-aliases = ["r"]
# Format shown to the sender (<player>, <message>, <server>, <delay>)
format-sender = " &dMe &7-> &d<player>&8: &f<message>"
# Format shown to the receiver (<player>, <message>, <server>, <delay>)
format-receiver = " &d<player> &7-> &dMe&8: &f<message>"
"#;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Config {
    pub lobby: LobbyConfig,
    pub chat: ChatConfig,
    pub msg: MsgConfig,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct LobbyConfig {
    #[serde(rename = "command-name", alias = "command_name")]
    pub command_name: String,
    #[serde(rename = "command-aliases", alias = "command_aliases")]
    pub command_aliases: Vec<String>,
    #[serde(rename = "target-server", alias = "target_server")]
    pub target_server: String,
    pub permission: String,
}

impl Default for LobbyConfig {
    fn default() -> Self {
        Self {
            command_name: "lobby".to_owned(),
            command_aliases: vec!["hub".to_owned()],
            target_server: "lobby".to_owned(),
            permission: String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ChatConfig {
    pub enabled: bool,
    pub format: String,
    #[serde(rename = "delay-seconds", alias = "delay_seconds")]
    pub delay_seconds: u64,
    #[serde(rename = "delay-message", alias = "delay_message")]
    pub delay_message: String,
    #[serde(rename = "debug-cancellations", alias = "debug_cancellations")]
    pub debug_cancellations: bool,
    #[serde(
        rename = "delay-bypass-permissions",
        alias = "delay_bypass_permissions"
    )]
    pub delay_bypass_permissions: Vec<String>,
    pub links: LinksConfig,
}

impl Default for ChatConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            format: " &a&l<player> &2>> &7<message>".to_owned(),
            delay_seconds: 3,
            delay_message: " &4&l> &cWait &e<delay> &cmore seconds".to_owned(),
            debug_cancellations: false,
            delay_bypass_permissions: vec![
                "proxycore.chat.bypass".to_owned(),
                "group.vip".to_owned(),
            ],
            links: LinksConfig::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct LinksConfig {
    pub enabled: bool,
    pub color: String,
    pub underline: bool,
}

impl Default for LinksConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            color: "blue".to_owned(),
            underline: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct MsgConfig {
    #[serde(rename = "command-name", alias = "command_name")]
    pub command_name: String,
    #[serde(rename = "command-aliases", alias = "command_aliases")]
    pub command_aliases: Vec<String>,
    #[serde(rename = "reply-command-name", alias = "reply_command_name")]
    pub reply_command_name: String,
    #[serde(rename = "reply-command-aliases", alias = "reply_command_aliases")]
    pub reply_command_aliases: Vec<String>,
    #[serde(rename = "format-sender", alias = "format_sender")]
    pub format_sender: String,
    #[serde(rename = "format-receiver", alias = "format_receiver")]
    pub format_receiver: String,
}

impl Default for MsgConfig {
    fn default() -> Self {
        Self {
            command_name: "msg".to_owned(),
            command_aliases: vec!["tell".to_owned(), "w".to_owned()],
            reply_command_name: "reply".to_owned(),
            reply_command_aliases: vec!["r".to_owned()],
            format_sender: " &dMe &7-> &d<player>&8: &f<message>".to_owned(),
            format_receiver: " &d<player> &7-> &dMe&8: &f<message>".to_owned(),
        }
    }
}
