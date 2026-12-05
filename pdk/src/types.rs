//! Typed protocol structures for Sweep plugin manifests, events, and responses.

use serde::{Deserialize, Serialize};

use crate::abi::ABI_VERSION;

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
}

impl Command {
    /// Creates a command specification with no description or permission requirement.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: String::new(),
            permission: None,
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
    /// Observe-only player chat message (added in 1.1).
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
    pub cancel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disconnect: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestions: Option<Vec<String>>,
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

    /// Cancels a `switch` event and sends `message` to the player.
    pub fn cancel(message: impl Into<String>) -> Self {
        Self::new().with_cancel(message)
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

    /// Sets the `cancel` field on this response.
    pub fn with_cancel(mut self, message: impl Into<String>) -> Self {
        self.cancel = Some(message.into());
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
}
