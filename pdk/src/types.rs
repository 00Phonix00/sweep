//! Typed protocol structures for Sweep plugin manifests, events, and responses.

use serde::{Deserialize, Serialize};

use crate::abi::ABI_VERSION;

/// Floodgate metadata for a Bedrock Edition player (added in 1.7).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BedrockInfo {
    pub xuid: String,
    pub gamertag: String,
    pub version: String,
    pub device_os: i32,
    pub language: String,
    pub ui_profile: i32,
    pub input_mode: i32,
    pub linked: bool,
}

/// A Minecraft player connected to (or joining) Sweep.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Player {
    pub uuid: String,
    pub name: String,
    pub ip: String,
    /// `None` while the player is still joining (e.g. during `login`).
    pub server: Option<String>,
    pub protocol: i32,
    /// Keep-alive round trip in ms measured by Sweep (added in 1.2; `None` before the first).
    #[serde(default)]
    pub ping: Option<u32>,
    /// Primary permission group (added in 1.2).
    #[serde(default)]
    pub group: String,
    /// Highest-priority prefix meta with `&` codes (added in 1.2).
    #[serde(default)]
    pub prefix: Option<String>,
    /// Highest-priority suffix meta with `&` codes (added in 1.2).
    #[serde(default)]
    pub suffix: Option<String>,
    /// `weight.<n>` of the primary group, 0 if none (added in 1.2).
    #[serde(default)]
    pub weight: i32,
    /// Bedrock metadata from Floodgate, or `None` for Java players (added in 1.7).
    #[serde(default)]
    pub bedrock: Option<BedrockInfo>,
    /// Whether the player is currently vanished via Sweep's `/vanish` (added in 1.10).
    #[serde(default)]
    pub vanished: bool,
}

/// Status of a backend server configured in Sweep.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    pub name: String,
    pub address: String,
    /// `None` before Sweep completes its first status ping.
    pub online: Option<bool>,
    /// Number of players currently routed to this server through Sweep.
    pub players: usize,
    /// `true` for Sweep's integrated virtual limbo (added in 1.7).
    #[serde(default)]
    pub limbo: bool,
}

/// Origin or destination side for a plugin message (`"server"` or `"client"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageSide {
    Server,
    Client,
}

/// Event names a plugin can subscribe to in its [`Manifest`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Login,
    ChooseServer,
    Switch,
    Kicked,
    Connected,
    Disconnect,
    Command,
    TabComplete,
    Chat,
    PluginMessage,
    Timer,
    HttpResponse,
    GuiClick,
    GuiClose,
    ServerList,
    NpcClick,
    Enable,
    Disable,
    ServerStatus,
    PlayerCommand,
    AnticheatFlag,
    Vanish,
    Call,
    Custom,
}

impl EventKind {
    /// Returns the wire name used in the manifest's `events` array.
    pub const fn as_str(self) -> &'static str {
        match self {
            EventKind::Login => "login",
            EventKind::ChooseServer => "choose_server",
            EventKind::Switch => "switch",
            EventKind::Kicked => "kicked",
            EventKind::Connected => "connected",
            EventKind::Disconnect => "disconnect",
            EventKind::Command => "command",
            EventKind::TabComplete => "tab_complete",
            EventKind::Chat => "chat",
            EventKind::PluginMessage => "plugin_message",
            EventKind::Timer => "timer",
            EventKind::HttpResponse => "http_response",
            EventKind::GuiClick => "gui_click",
            EventKind::GuiClose => "gui_close",
            EventKind::ServerList => "server_list",
            EventKind::NpcClick => "npc_click",
            EventKind::Enable => "enable",
            EventKind::Disable => "disable",
            EventKind::ServerStatus => "server_status",
            EventKind::PlayerCommand => "player_command",
            EventKind::AnticheatFlag => "anticheat_flag",
            EventKind::Vanish => "vanish",
            EventKind::Call => "call",
            EventKind::Custom => "custom:*",
        }
    }
}

impl From<EventKind> for String {
    fn from(kind: EventKind) -> Self {
        kind.as_str().to_owned()
    }
}

/// Command registration entry in a plugin [`Manifest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    /// Optional command aliases routed to this command's canonical name (added in 1.8).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
}

impl Command {
    /// Creates a command specification with no description, permission, or aliases.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: String::new(),
            permission: None,
            aliases: Vec::new(),
        }
    }

    /// Sets the command description shown in help/listings.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// Requires `permission` before Sweep dispatches this command for an in-game player.
    pub fn permission(mut self, permission: impl Into<String>) -> Self {
        self.permission = Some(permission.into());
        self
    }

    /// Adds a single alias for this command (added in 1.8).
    pub fn alias(mut self, alias: impl Into<String>) -> Self {
        self.aliases.push(alias.into());
        self
    }

    /// Adds multiple aliases for this command (added in 1.8).
    pub fn aliases<I, S>(mut self, aliases: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.aliases.extend(aliases.into_iter().map(Into::into));
        self
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Plugin metadata returned by `sweep_init`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub abi: u32,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub commands: Vec<Command>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub console: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub http: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub limbo: bool,
    /// Grants permission to call `perm_user_*` mutation host ops (added in 1.8).
    #[serde(default, skip_serializing_if = "is_false")]
    pub permissions: bool,
    /// Exported RPC function names callable by other plugins via `call` (added in 1.11).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exports: Vec<String>,
    /// Hard dependencies: plugin names that must be loaded before this plugin (added in 1.11).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends: Vec<String>,
    /// Optional dependencies: if present, loaded before this plugin (added in 1.11).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub soft_depends: Vec<String>,
}

impl Manifest {
    /// Creates a manifest for ABI version 1 with no subscribed events or commands.
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            abi: ABI_VERSION,
            name: name.into(),
            version: version.into(),
            events: Vec::new(),
            commands: Vec::new(),
            channels: Vec::new(),
            console: false,
            http: Vec::new(),
            limbo: false,
            permissions: false,
            exports: Vec::new(),
            depends: Vec::new(),
            soft_depends: Vec::new(),
        }
    }

    /// Subscribes the plugin to one event (accepts [`EventKind`] or `&str`).
    pub fn event(mut self, event: impl Into<String>) -> Self {
        self.events.push(event.into());
        self
    }

    /// Subscribes the plugin to multiple events.
    pub fn events<I, S>(mut self, events: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.events.extend(events.into_iter().map(Into::into));
        self
    }

    /// Registers a command provided by this plugin.
    pub fn command(mut self, command: Command) -> Self {
        self.commands.push(command);
        self
    }

    /// Registers multiple commands provided by this plugin.
    pub fn commands<I>(mut self, commands: I) -> Self
    where
        I: IntoIterator<Item = Command>,
    {
        self.commands.extend(commands);
        self
    }

    /// Declares a plugin-message channel to intercept (added in 1.1).
    pub fn channel(mut self, channel: impl Into<String>) -> Self {
        self.channels.push(channel.into());
        self
    }

    /// Declares multiple plugin-message channels to intercept (added in 1.1).
    pub fn channels<I, S>(mut self, channels: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.channels.extend(channels.into_iter().map(Into::into));
        self
    }

    /// Grants or denies permission to invoke the `console` operation (added in 1.1).
    pub fn console(mut self, allowed: bool) -> Self {
        self.console = allowed;
        self
    }

    /// Declares allowed host names for the `http` operation (added in 1.3).
    pub fn http<I, S>(mut self, hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.http.extend(hosts.into_iter().map(Into::into));
        self
    }

    /// Activates Sweep's integrated limbo while this plugin is enabled (added in 1.7).
    pub fn limbo(mut self, enabled: bool) -> Self {
        self.limbo = enabled;
        self
    }

    /// Grants or denies permission to call `perm_user_*` mutation host ops (added in 1.8).
    pub fn permissions(mut self, allowed: bool) -> Self {
        self.permissions = allowed;
        self
    }

    /// Declares a single exported function callable by other plugins (added in 1.11).
    pub fn export(mut self, name: impl Into<String>) -> Self {
        self.exports.push(name.into());
        self
    }

    /// Declares multiple exported functions callable by other plugins (added in 1.11).
    pub fn exports<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.exports.extend(names.into_iter().map(Into::into));
        self
    }

    /// Adds a hard plugin dependency (must be loaded before this plugin; added in 1.11).
    pub fn depend(mut self, plugin: impl Into<String>) -> Self {
        self.depends.push(plugin.into());
        self
    }

    /// Adds multiple hard plugin dependencies (added in 1.11).
    pub fn depends<I, S>(mut self, plugins: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.depends.extend(plugins.into_iter().map(Into::into));
        self
    }

    /// Adds an optional soft dependency (loaded before this plugin if present; added in 1.11).
    pub fn soft_depend(mut self, plugin: impl Into<String>) -> Self {
        self.soft_depends.push(plugin.into());
        self
    }

    /// Adds multiple optional soft dependencies (added in 1.11).
    pub fn soft_depends<I, S>(mut self, plugins: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.soft_depends
            .extend(plugins.into_iter().map(Into::into));
        self
    }

    /// Subscribes to custom event-bus broadcasts on `channel` (`"custom:<channel>"`; added in 1.11).
    pub fn custom_event(mut self, channel: impl AsRef<str>) -> Self {
        self.events.push(format!("custom:{}", channel.as_ref()));
        self
    }

    /// Subscribes to all custom event-bus broadcasts (`"custom:*"`; added in 1.11).
    pub fn all_custom_events(mut self) -> Self {
        self.events.push("custom:*".to_string());
        self
    }
}

/// Click type reported in [`Event::GuiClick`] (added in 1.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClickType {
    Left,
    Right,
    ShiftLeft,
    ShiftRight,
    Middle,
    NumberKey,
    OffhandSwap,
    Double,
    Drop,
    DropAll,
}

/// Mouse button reported in [`Event::NpcClick`] (added in 1.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NpcClick {
    Left,
    Right,
}

/// Reason an [`Event::Enable`] fired (added in 1.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EnableReason {
    Startup,
    Load,
    Reload,
}

/// Reason an [`Event::Disable`] fired (added in 1.8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DisableReason {
    Unload,
    Reload,
    Shutdown,
}

/// Events dispatched from Sweep into `sweep_event`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Login {
        player: Player,
    },
    ChooseServer {
        player: Player,
        server: String,
    },
    Switch {
        player: Player,
        from: String,
        to: String,
    },
    Kicked {
        player: Player,
        server: String,
        reason: String,
        fallback: Option<String>,
    },
    Connected {
        player: Player,
        server: String,
        previous: Option<String>,
    },
    Disconnect {
        player: Player,
    },
    Command {
        player: Option<Player>,
        command: String,
        args: Vec<String>,
    },
    TabComplete {
        player: Player,
        command: String,
        args: Vec<String>,
    },
    /// Player chat message (added in 1.1; cancellable since 1.5).
    Chat {
        player: Player,
        message: String,
    },
    /// Custom payload message on a declared channel (added in 1.1).
    PluginMessage {
        player: Player,
        channel: String,
        /// Standard Base64 payload; decode with [`crate::base64::decode`].
        data: String,
        from: MessageSide,
    },
    /// Scheduled timer tick owned by this plugin (added in 1.1).
    Timer {
        id: String,
    },
    /// Response from an asynchronous `http` request (added in 1.3).
    HttpResponse {
        id: u64,
        status: u16,
        #[serde(default)]
        body: String,
        #[serde(default)]
        error: Option<String>,
    },
    /// Player clicked a slot in a plugin-owned GUI menu (added in 1.4).
    GuiClick {
        player: Player,
        id: String,
        slot: u8,
        click: ClickType,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<u8>,
    },
    /// A plugin-owned GUI menu was closed (added in 1.4).
    GuiClose {
        player: Player,
        id: String,
        reason: String,
    },
    /// Client requested the server list status (added in 1.5).
    ServerList {
        address: String,
        protocol: i32,
        host: String,
    },
    /// Player clicked a proxy-side NPC owned by this plugin (added in 1.6).
    NpcClick {
        player: Player,
        id: String,
        click: NpcClick,
        #[serde(default)]
        sneaking: bool,
    },
    /// Delivered once when the plugin becomes active on the proxy (added in 1.7).
    Enable {
        reason: EnableReason,
    },
    /// Delivered right before unloading/reloading a plugin or shutting down the proxy (added in 1.8).
    Disable {
        reason: DisableReason,
    },
    /// Delivered when a backend server transitions between online and offline (added in 1.8).
    ServerStatus {
        server: String,
        online: bool,
        players: u32,
    },
    /// Fired for non-proxy/backend commands before forwarding to the backend (added in 1.8; cancellable).
    PlayerCommand {
        player: Player,
        command: String,
        args: Vec<String>,
    },
    /// Fired when Sweep's integrated anti-cheat flags a player (added in 1.9; cancellable).
    #[serde(rename = "anticheat_flag")]
    AnticheatFlag {
        player: Player,
        check: String,
        vl: u32,
        detail: String,
        server: String,
    },
    /// Fired when a player's vanish state changes (added in 1.10).
    Vanish {
        player: Player,
        vanished: bool,
    },
    /// Inter-plugin RPC call routed to an exported function of this plugin (added in 1.11).
    Call {
        from: String,
        #[serde(rename = "fn")]
        func: String,
        #[serde(default)]
        args: serde_json::Value,
    },
    /// Custom event broadcast by another plugin via `emit` (added in 1.11).
    Custom {
        from: String,
        channel: String,
        #[serde(default)]
        data: serde_json::Value,
    },
}

/// Cancellation value for [`Response::cancel`] (`switch` and `chat` events).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Cancel {
    Bool(bool),
    Message(String),
}

/// Optional status fields returned for a `server_list` event (added in 1.5).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerListResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub motd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub online: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub players: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_protocol: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub favicon: Option<String>,
}

impl ServerListResponse {
    /// Creates an empty [`ServerListResponse`] (all fields unset).
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the MOTD (`&` color codes and `\n` for the second line).
    pub fn motd(mut self, motd: impl Into<String>) -> Self {
        self.motd = Some(motd.into());
        self
    }

    /// Overrides the reported online player count.
    pub fn online(mut self, online: usize) -> Self {
        self.online = Some(online);
        self
    }

    /// Overrides the reported maximum player count.
    pub fn max(mut self, max: usize) -> Self {
        self.max = Some(max);
        self
    }

    /// Replaces the player hover sample lines (up to 20 lines, `&` color codes).
    pub fn players<I, S>(mut self, lines: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.players = Some(lines.into_iter().map(Into::into).collect());
        self
    }

    /// Overrides the version string shown by the client (for example `"&cMaintenance"`).
    pub fn version_name(mut self, name: impl Into<String>) -> Self {
        self.version_name = Some(name.into());
        self
    }

    /// Overrides the protocol number (`-1` marks the version incompatible / red).
    pub fn version_protocol(mut self, protocol: i32) -> Self {
        self.version_protocol = Some(protocol);
        self
    }

    /// Sets the server icon (`"data:image/png;base64,..."`, up to 64 KiB).
    pub fn favicon(mut self, favicon: impl Into<String>) -> Self {
        self.favicon = Some(favicon.into());
        self
    }
}

/// Optional response returned from `sweep_event`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Response {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deny: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hold: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel: Option<Cancel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disconnect: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestions: Option<Vec<String>>,
    #[serde(flatten)]
    pub server_list: ServerListResponse,
    /// Return value for an inter-plugin `call` event (added in 1.11).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
}

impl Response {
    /// Creates an empty response (all fields unset).
    pub fn new() -> Self {
        Self::default()
    }

    /// Denies a `login` event with `message`.
    pub fn deny(message: impl Into<String>) -> Self {
        Self::new().with_deny(message)
    }

    /// Holds a `login` event for up to `ms` milliseconds until `login_decision` is called (added in 1.3).
    pub fn hold(ms: u64) -> Self {
        Self::new().with_hold(ms)
    }

    /// Overrides the target server for a `choose_server` event.
    pub fn server(name: impl Into<String>) -> Self {
        Self::new().with_server(name)
    }

    /// Cancels a `switch` (or `chat`) event and sends `message` to the player.
    pub fn cancel(message: impl Into<String>) -> Self {
        Self::new().with_cancel(message)
    }

    /// Cancels a `chat` event silently (`{"cancel": true}`, added in 1.5).
    pub fn cancel_chat() -> Self {
        Self::new().with_cancel_chat()
    }

    /// Cancels a `chat` event and sends `message` to the sender (`{"cancel": "..."}`, added in 1.5).
    pub fn cancel_chat_with(message: impl Into<String>) -> Self {
        Self::new().with_cancel_chat_with(message)
    }

    /// Overrides the fallback server for a `kicked` event.
    pub fn fallback(name: impl Into<String>) -> Self {
        Self::new().with_fallback(name)
    }

    /// Disconnects the player on a `kicked` event with `message`.
    pub fn disconnect(message: impl Into<String>) -> Self {
        Self::new().with_disconnect(message)
    }

    /// Replies to a `command` event.
    pub fn reply(text: impl Into<String>) -> Self {
        Self::new().with_reply(text)
    }

    /// Returns tab-completion suggestions for a `tab_complete` event.
    pub fn suggestions<I, S>(items: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::new().with_suggestions(items)
    }

    /// Answers a `server_list` event with custom status fields (added in 1.5).
    pub fn server_list(response: ServerListResponse) -> Self {
        Self::new().with_server_list(response)
    }

    /// Sets the `deny` field on this response.
    pub fn with_deny(mut self, message: impl Into<String>) -> Self {
        self.deny = Some(message.into());
        self
    }

    /// Sets the `hold` field on this response (added in 1.3).
    pub fn with_hold(mut self, ms: u64) -> Self {
        self.hold = Some(ms);
        self
    }

    /// Sets the `server` field on this response.
    pub fn with_server(mut self, name: impl Into<String>) -> Self {
        self.server = Some(name.into());
        self
    }

    /// Sets the `cancel` field on this response to a message.
    pub fn with_cancel(mut self, message: impl Into<String>) -> Self {
        self.cancel = Some(Cancel::Message(message.into()));
        self
    }

    /// Sets `cancel: true` on this response (added in 1.5).
    pub fn with_cancel_chat(mut self) -> Self {
        self.cancel = Some(Cancel::Bool(true));
        self
    }

    /// Sets `cancel` to `message` on this response (added in 1.5).
    pub fn with_cancel_chat_with(mut self, message: impl Into<String>) -> Self {
        self.cancel = Some(Cancel::Message(message.into()));
        self
    }

    /// Sets the `fallback` field on this response.
    pub fn with_fallback(mut self, name: impl Into<String>) -> Self {
        self.fallback = Some(name.into());
        self
    }

    /// Sets the `disconnect` field on this response.
    pub fn with_disconnect(mut self, message: impl Into<String>) -> Self {
        self.disconnect = Some(message.into());
        self
    }

    /// Sets the `reply` field on this response.
    pub fn with_reply(mut self, text: impl Into<String>) -> Self {
        self.reply = Some(text.into());
        self
    }

    /// Sets the `suggestions` field on this response.
    pub fn with_suggestions<I, S>(mut self, items: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.suggestions = Some(items.into_iter().map(Into::into).collect());
        self
    }

    /// Sets the `server_list` status fields on this response (added in 1.5).
    pub fn with_server_list(mut self, response: ServerListResponse) -> Self {
        self.server_list = response;
        self
    }

    /// Returns a JSON value as the result of an inter-plugin `call` event (added in 1.11).
    pub fn result(value: serde_json::Value) -> Self {
        Self::new().with_result(value)
    }

    /// Serializes `value` as JSON and returns it as the result of a `call` event (added in 1.11).
    pub fn result_json<T: Serialize>(value: &T) -> Result<Self, serde_json::Error> {
        Ok(Self::result(serde_json::to_value(value)?))
    }

    /// Sets the `result` field on this response for an inter-plugin `call` event (added in 1.11).
    pub fn with_result(mut self, value: serde_json::Value) -> Self {
        self.result = Some(value);
        self
    }
}
