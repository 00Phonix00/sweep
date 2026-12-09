//! WebAssembly plugins, run with the wasmi interpreter.
//! The contract with plugins is docs/plugins.md (ABI version 1, API 1.10).
//!
//! This module knows nothing about sessions: the proxy calls [`Plugins::dispatch`] (or
//! [`Plugins::dispatch_to`] for plugin-owned events such as timers) with an event and
//! gets the merged response, and plugins reach the proxy only through the [`Host`]
//! passed to each call.

mod runtime;

/// Plugin API version implemented by this host (ABI version 1).
pub const API_VERSION: &str = "1.10";

use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wasmi::{Engine, Linker};

use self::runtime::{LoadedPlugin, PluginState, build_engine, build_linker};

/// What plugins can ask the proxy to do: one `host_call` request (JSON with an "op"
/// field, see docs/plugins.md) in, its JSON result out. Implemented by the proxy.
pub trait Host: Send + Sync {
    /// `plugin` is the calling plugin's name (for `data_*` and logging).
    fn call(&self, plugin: &str, request: &Value) -> Value;

    /// Called when a plugin traps, exhausts fuel, or fails an invocation.
    fn on_plugin_failure(&self, _plugin: &str) {}
}

/// A command a plugin registered in its manifest.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct CommandInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub permission: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Filled in by the loader: the plugin that owns it.
    #[serde(skip_deserializing)]
    pub plugin: String,
}

impl CommandInfo {
    /// Returns `true` if `input` matches the command's primary name or any alias (case-insensitive).
    pub fn matches(&self, input: &str) -> bool {
        self.name.eq_ignore_ascii_case(input)
            || self.aliases.iter().any(|a| a.eq_ignore_ascii_case(input))
    }

    /// Yields the primary command name followed by all registered aliases.
    pub fn all_names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.name.as_str()).chain(self.aliases.iter().map(String::as_str))
    }
}

/// Origin or destination side for a plugin message (`"server"` or `"client"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageSide {
    Server,
    Client,
}

/// Reason a plugin's `enable` event fired (added in 1.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EnableReason {
    Startup,
    Load,
    Reload,
}

/// Reason a plugin's `disable` event fired (added in 1.8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DisableReason {
    Unload,
    Reload,
    Shutdown,
}

/// An event for plugins (serialized as the event JSON of docs/plugins.md).
/// `player` values are the player JSON object described there.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Login {
        player: Value,
    },
    ChooseServer {
        player: Value,
        server: String,
    },
    Switch {
        player: Value,
        from: String,
        to: String,
    },
    Kicked {
        player: Value,
        server: String,
        reason: String,
        fallback: Option<String>,
    },
    Connected {
        player: Value,
        server: String,
        previous: Option<String>,
    },
    Disconnect {
        player: Value,
    },
    Command {
        player: Option<Value>,
        command: String,
        args: Vec<String>,
    },
    TabComplete {
        player: Value,
        command: String,
        args: Vec<String>,
    },
    /// Observe-only player chat message (added in 1.1).
    Chat {
        player: Value,
        message: String,
    },
    /// Custom payload message on a declared channel (added in 1.1).
    PluginMessage {
        player: Value,
        channel: String,
        /// Base64-encoded payload bytes.
        data: String,
        from: MessageSide,
    },
    /// Scheduled timer tick owned by a single plugin (added in 1.1).
    /// Route with [`Plugins::dispatch_to`].
    Timer {
        id: String,
    },
    /// Async HTTP response owned by a single plugin (added in 1.3).
    /// Route with [`Plugins::dispatch_to`].
    HttpResponse {
        id: u64,
        status: u16,
        body: String,
        error: Option<String>,
    },
    /// Click inside a plugin-owned GUI menu (added in 1.4).
    /// Route with [`Plugins::dispatch_to`].
    GuiClick {
        player: Value,
        id: String,
        slot: i32,
        click: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        key: Option<u8>,
    },
    /// Plugin-owned GUI menu closed (added in 1.4).
    /// Route with [`Plugins::dispatch_to`].
    GuiClose {
        player: Value,
        id: String,
        reason: String,
    },
    /// Server list ping status request (added in 1.5).
    ServerList {
        address: String,
        protocol: i32,
        host: String,
    },
    /// Click on a proxy-side NPC (added in 1.6).
    /// Route with [`Plugins::dispatch_to`].
    NpcClick {
        player: Value,
        id: String,
        click: String,
        sneaking: bool,
    },
    /// Delivered when the plugin becomes active on the proxy (added in 1.7).
    Enable {
        reason: EnableReason,
    },
    /// Delivered right before the plugin is unloaded, reloaded, or the proxy shuts down (added in 1.8).
    Disable {
        reason: DisableReason,
    },
    /// Backend server transitioned between online and offline (added in 1.8).
    ServerStatus {
        server: String,
        online: bool,
        players: u32,
    },
    /// Cancellable non-proxy/backend command executed by a player (added in 1.8).
    PlayerCommand {
        player: Value,
        command: String,
        args: Vec<String>,
    },
    /// Integrated anti-cheat violation flag (added in 1.9; cancellable).
    #[serde(rename = "anticheat_flag")]
    AnticheatFlag {
        player: Value,
        check: String,
        vl: u32,
        detail: String,
        server: String,
    },
    /// Player vanish state changed (added in 1.10).
    Vanish {
        player: Value,
        vanished: bool,
    },
}

/// Cancellation result for `switch` and `chat` events (boolean or message string).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum Cancel {
    Bool(bool),
    Message(String),
}

impl Cancel {
    pub fn is_cancelled(&self) -> bool {
        !matches!(self, Self::Bool(false))
    }

    pub fn message(&self) -> Option<&str> {
        match self {
            Self::Message(s) => Some(s.as_str()),
            Self::Bool(_) => None,
        }
    }
}

/// Merged plugin responses: each field holds the first value any plugin set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Response {
    pub deny: Option<String>,
    pub server: Option<String>,
    pub cancel: Option<Cancel>,
    pub fallback: Option<String>,
    pub disconnect: Option<String>,
    pub reply: Option<String>,
    pub suggestions: Option<Vec<String>>,
    pub hold: Option<u64>,
    pub motd: Option<String>,
    pub online: Option<i64>,
    pub max: Option<i64>,
    pub players: Option<Vec<String>>,
    pub version_name: Option<String>,
    pub version_protocol: Option<i32>,
    pub favicon: Option<String>,
}

/// Metadata describing a loaded plugin (for `plugin list` and management ops).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginInfo {
    pub name: String,
    pub version: String,
    pub file: String,
    pub enabled: bool,
    pub events: Vec<String>,
}

/// An instantiated, initialized plugin ready to be swapped into [`Plugins`].
pub struct PreparedPlugin(Arc<LoadedPlugin>);

impl PreparedPlugin {
    pub fn info(&self) -> PluginInfo {
        self.0.info()
    }
}

/// All loaded plugins.
#[derive(Clone)]
pub struct Plugins {
    engine: Engine,
    linker: Linker<PluginState>,
    plugins: Vec<Arc<LoadedPlugin>>,
}

impl Plugins {
    /// No plugins (also what tests use).
    pub fn none() -> Self {
        let engine = build_engine();
        let linker = build_linker(&engine).expect("valid host function signatures");
        Self {
            engine,
            linker,
            plugins: Vec::new(),
        }
    }

    /// Loads every `*.wasm` in `dir`, in alphabetical order, calling `sweep_init` with
    /// `host`. A plugin that fails to load is skipped with an error log; a missing `dir`
    /// means no plugins. Logs "loaded plugin <name> <version>" for each one.
    pub fn load_dir(dir: &Path, host: &dyn Host) -> Result<Self> {
        let mut plugins = Self::none();
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(plugins),
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("failed to read plugins directory `{}`", dir.display())
                });
            }
        };

        let mut wasm_files = Vec::new();
        for entry in entries {
            let entry = entry.with_context(|| {
                format!(
                    "failed to read entry in plugins directory `{}`",
                    dir.display()
                )
            })?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("wasm") && path.is_file() {
                let file_name = entry.file_name().to_string_lossy().into_owned();
                wasm_files.push((file_name, path));
            }
        }
        wasm_files.sort_by(|a, b| a.0.cmp(&b.0));

        for (file_name, path) in wasm_files {
            let stamp = std::fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok().map(|t| (t, m.len())));
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(err) => {
                    tracing::error!("failed to read plugin `{}`: {err:#}", path.display());
                    continue;
                }
            };
            if let Err(err) = plugins.load_bytes_stamped(&file_name, &bytes, stamp, host) {
                tracing::error!("failed to load plugin `{file_name}`: {err:#}");
            }
        }

        Ok(plugins)
    }

    /// Loads one plugin from wasm bytes (used by `load_dir` and tests), keeping file-name order.
    pub fn load_bytes(&mut self, file_name: &str, wasm: &[u8], host: &dyn Host) -> Result<()> {
        self.load_bytes_stamped(file_name, wasm, None, host)
    }

    fn load_bytes_stamped(
        &mut self,
        file_name: &str,
        wasm: &[u8],
        file_stamp: Option<(SystemTime, u64)>,
        host: &dyn Host,
    ) -> Result<()> {
        let prepared = self.prepare_load(file_name, wasm, file_stamp, host)?;
        tracing::info!("loaded plugin {} {}", prepared.0.name, prepared.0.version);
        let pos = self
            .plugins
            .partition_point(|p| p.file_name < prepared.0.file_name);
        self.plugins.insert(pos, prepared.0);
        Ok(())
    }

    /// Allocates a unique runtime instance id for a plugin about to be loaded or reloaded.
    pub fn next_instance_id() -> u64 {
        runtime::next_instance_id()
    }

    /// Instantiates and validates a new plugin without modifying `self`.
    pub fn prepare_load(
        &self,
        file_name: &str,
        wasm: &[u8],
        file_stamp: Option<(SystemTime, u64)>,
        host: &dyn Host,
    ) -> Result<PreparedPlugin> {
        self.prepare_load_with_id(file_name, Self::next_instance_id(), wasm, file_stamp, host)
    }

    /// Instantiates and validates a new plugin with a pre-allocated instance id, without
    /// modifying `self`.
    pub fn prepare_load_with_id(
        &self,
        file_name: &str,
        id: u64,
        wasm: &[u8],
        file_stamp: Option<(SystemTime, u64)>,
        host: &dyn Host,
    ) -> Result<PreparedPlugin> {
        if self.plugins.iter().any(|p| p.file_name == file_name) {
            bail!("plugin file `{file_name}` is already loaded");
        }
        let existing_names: Vec<&str> = self.plugins.iter().map(|p| p.name.as_str()).collect();
        let existing_commands: Vec<&str> = self
            .plugins
            .iter()
            .flat_map(|p| p.commands.iter().flat_map(CommandInfo::all_names))
            .collect();

        let loaded = LoadedPlugin::load(
            &self.engine,
            &self.linker,
            id,
            file_name,
            None,
            wasm,
            file_stamp,
            host,
            &existing_names,
            &existing_commands,
        )?;
        Ok(PreparedPlugin(Arc::new(loaded)))
    }

    /// Instantiates and validates a replacement for plugin `name` without modifying `self`.
    pub fn prepare_reload(
        &self,
        name: &str,
        wasm: &[u8],
        file_stamp: Option<(SystemTime, u64)>,
        host: &dyn Host,
    ) -> Result<PreparedPlugin> {
        self.prepare_reload_with_id(name, Self::next_instance_id(), wasm, file_stamp, host)
    }

    /// Instantiates and validates a replacement for plugin `name` with a pre-allocated
    /// instance id, without modifying `self`.
    pub fn prepare_reload_with_id(
        &self,
        name: &str,
        id: u64,
        wasm: &[u8],
        file_stamp: Option<(SystemTime, u64)>,
        host: &dyn Host,
    ) -> Result<PreparedPlugin> {
        let Some(idx) = self.plugins.iter().position(|p| p.name == name) else {
            bail!("unknown plugin `{name}`");
        };
        let file_name = &self.plugins[idx].file_name;
        let existing_names: Vec<&str> = self
            .plugins
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != idx)
            .map(|(_, p)| p.name.as_str())
            .collect();
        let existing_commands: Vec<&str> = self
            .plugins
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != idx)
            .flat_map(|(_, p)| p.commands.iter().flat_map(CommandInfo::all_names))
            .collect();

        let loaded = LoadedPlugin::load(
            &self.engine,
            &self.linker,
            id,
            file_name,
            Some(name),
            wasm,
            file_stamp,
            host,
            &existing_names,
            &existing_commands,
        )?;
        Ok(PreparedPlugin(Arc::new(loaded)))
    }

    /// Returns a new [`Plugins`] snapshot with `prepared` inserted in file-name order.
    pub fn with_loaded(&self, prepared: PreparedPlugin) -> Result<Self> {
        if self
            .plugins
            .iter()
            .any(|p| p.file_name == prepared.0.file_name)
        {
            bail!("plugin file `{}` is already loaded", prepared.0.file_name);
        }
        if self.plugins.iter().any(|p| p.name == prepared.0.name) {
            bail!("duplicate plugin name `{}`", prepared.0.name);
        }
        let mut next = self.clone();
        let pos = next
            .plugins
            .partition_point(|p| p.file_name < prepared.0.file_name);
        next.plugins.insert(pos, prepared.0);
        Ok(next)
    }

    /// Returns a new [`Plugins`] snapshot with `old_name` replaced in-place by `prepared`.
    pub fn with_reloaded(&self, old_name: &str, prepared: PreparedPlugin) -> Result<Self> {
        let Some(idx) = self.plugins.iter().position(|p| p.name == old_name) else {
            bail!("unknown plugin `{old_name}`");
        };
        if self
            .plugins
            .iter()
            .enumerate()
            .any(|(i, p)| i != idx && p.name == prepared.0.name)
        {
            bail!("duplicate plugin name `{}`", prepared.0.name);
        }
        let mut next = self.clone();
        next.plugins[idx] = prepared.0;
        Ok(next)
    }

    /// Returns a new [`Plugins`] snapshot with `name` removed.
    pub fn without_plugin(&self, name: &str) -> Result<Self> {
        let Some(idx) = self.plugins.iter().position(|p| p.name == name) else {
            bail!("unknown plugin `{name}`");
        };
        let mut next = self.clone();
        next.plugins.remove(idx);
        Ok(next)
    }

    /// Names and versions of loaded plugins, in load order.
    pub fn list(&self) -> Vec<(String, String)> {
        self.plugins
            .iter()
            .map(|p| (p.name.clone(), p.version.clone()))
            .collect()
    }

    /// Detailed metadata for all loaded plugins, in load order.
    pub fn info(&self) -> Vec<PluginInfo> {
        self.plugins.iter().map(|p| p.info()).collect()
    }

    pub fn find_by_name(&self, name: &str) -> Option<PluginInfo> {
        self.plugins
            .iter()
            .find(|p| p.name == name)
            .map(|p| p.info())
    }

    pub fn find_by_name_or_file(&self, query: &str) -> Option<PluginInfo> {
        self.plugins
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(query) || p.file_name.eq_ignore_ascii_case(query))
            .map(|p| p.info())
    }

    pub fn find_by_file(&self, file_name: &str) -> Option<PluginInfo> {
        self.plugins
            .iter()
            .find(|p| p.file_name == file_name)
            .map(|p| p.info())
    }

    /// Unique runtime instance id for `plugin` (changes on every load/reload).
    pub fn instance_id(&self, plugin: &str) -> Option<u64> {
        self.plugins.iter().find(|p| p.name == plugin).map(|p| p.id)
    }

    /// Disk `(file_name, mtime, size)` stamps recorded when plugins were loaded from disk.
    pub fn file_stamps(&self) -> Vec<(String, SystemTime, u64)> {
        self.plugins
            .iter()
            .filter_map(|p| {
                p.file_stamp
                    .map(|(mtime, len)| (p.file_name.clone(), mtime, len))
            })
            .collect()
    }

    /// Commands registered by enabled plugins (clashes already removed).
    pub fn commands(&self) -> Vec<CommandInfo> {
        self.plugins
            .iter()
            .filter(|p| p.is_enabled())
            .flat_map(|p| p.commands.iter().cloned())
            .collect()
    }

    /// `(plugin, channel)` pairs declared by enabled plugins, in load order.
    ///
    /// The host uses this list to decide which custom-payload channels to intercept
    /// instead of forwarding automatically.
    pub fn channels(&self) -> Vec<(String, String)> {
        self.plugins
            .iter()
            .filter(|p| p.is_enabled())
            .flat_map(|p| p.channels.iter().map(|c| (p.name.clone(), c.clone())))
            .collect()
    }

    /// Returns `true` if `plugin` is enabled and declared `"console": true` in its manifest.
    pub fn console_allowed(&self, plugin: &str) -> bool {
        self.plugins
            .iter()
            .any(|p| p.name == plugin && p.is_enabled() && p.console)
    }

    /// Returns `true` if `plugin` is enabled and declared `"permissions": true` in its manifest.
    pub fn permissions_allowed(&self, plugin: &str) -> bool {
        self.plugins
            .iter()
            .any(|p| p.name == plugin && p.is_enabled() && p.permissions)
    }

    /// Returns `true` if `plugin` is enabled and lists `host` (case-insensitive) in its `http` allowlist.
    pub fn http_allowed(&self, plugin: &str, host: &str) -> bool {
        self.plugins
            .iter()
            .any(|p| p.name == plugin && p.is_enabled() && p.allows_http_host(host))
    }

    /// Returns `true` if any enabled plugin declared `"limbo": true` in its manifest.
    pub fn wants_limbo(&self) -> bool {
        self.plugins.iter().any(|p| p.is_enabled() && p.limbo)
    }

    /// Sends `event` to every enabled plugin subscribed to it, in load order, and merges
    /// their responses (first value set for each field wins). `Command` and
    /// `TabComplete` events go only to the plugin owning that command; `PluginMessage`
    /// goes only to plugins that declared that channel. `Timer`, `HttpResponse`, `GuiClick`,
    /// `GuiClose`, and `NpcClick` events are plugin-owned and must be sent with [`Plugins::dispatch_to`].
    pub fn dispatch(&self, event: &Event, host: &dyn Host) -> Response {
        if matches!(
            event,
            Event::Timer { .. }
                | Event::HttpResponse { .. }
                | Event::GuiClick { .. }
                | Event::GuiClose { .. }
                | Event::NpcClick { .. }
        ) {
            tracing::warn!(
                "plugin-owned event `{}` must be dispatched with Plugins::dispatch_to",
                event_meta(event).name
            );
            return Response::default();
        }
        let meta = event_meta(event);
        let mut encoded: Option<Vec<u8>> = None;
        let mut merged = Response::default();

        for plugin in &self.plugins {
            if !plugin_accepts_event(plugin, meta) {
                continue;
            }
            let bytes = match encoded {
                Some(ref bytes) => bytes,
                None => match serde_json::to_vec(event) {
                    Ok(bytes) => encoded.insert(bytes),
                    Err(err) => {
                        tracing::error!("failed to serialize plugin event `{}`: {err}", meta.name);
                        return merged;
                    }
                },
            };
            if let Some(resp) = plugin.invoke_event(bytes, host) {
                merge_response(&mut merged, resp);
            }
        }

        merged
    }

    /// Dispatches `login` to every enabled plugin subscribed to `"login"`, in load order,
    /// returning the merged [`Response`] (first value wins) along with `(plugin, hold_ms)`
    /// for each plugin that requested a hold without denying in the same response.
    pub fn dispatch_login(&self, event: &Event, host: &dyn Host) -> (Response, Vec<(String, u64)>) {
        if !matches!(event, Event::Login { .. }) {
            tracing::warn!(
                "dispatch_login called with non-login event `{}`",
                event_meta(event).name
            );
            return (self.dispatch(event, host), Vec::new());
        }
        let meta = event_meta(event);
        let mut encoded: Option<Vec<u8>> = None;
        let mut merged = Response::default();
        let mut holds = Vec::new();

        for plugin in &self.plugins {
            if !plugin_accepts_event(plugin, meta) {
                continue;
            }
            let bytes = match encoded {
                Some(ref bytes) => bytes,
                None => match serde_json::to_vec(event) {
                    Ok(bytes) => encoded.insert(bytes),
                    Err(err) => {
                        tracing::error!("failed to serialize plugin event `{}`: {err}", meta.name);
                        return (merged, holds);
                    }
                },
            };
            if let Some(resp) = plugin.invoke_event(bytes, host) {
                if resp.deny.is_none()
                    && let Some(ms) = resp.hold
                {
                    holds.push((plugin.name.clone(), ms));
                }
                merge_response(&mut merged, resp);
            }
        }

        (merged, holds)
    }

    /// Sends `event` only to the named `plugin` if it is loaded, enabled, and subscribed
    /// to the event (also enforcing command ownership and channel declaration).
    ///
    /// Used by the host for plugin-owned events such as [`Event::Timer`].
    pub fn dispatch_to(&self, plugin: &str, event: &Event, host: &dyn Host) -> Response {
        let meta = event_meta(event);
        let Some(target) = self.plugins.iter().find(|p| p.name == plugin) else {
            return Response::default();
        };
        if !plugin_accepts_event(target, meta) {
            return Response::default();
        }
        let bytes = match serde_json::to_vec(event) {
            Ok(bytes) => bytes,
            Err(err) => {
                tracing::error!("failed to serialize plugin event `{}`: {err}", meta.name);
                return Response::default();
            }
        };
        target.invoke_event(&bytes, host).unwrap_or_default()
    }
}

#[derive(Clone, Copy)]
struct EventMeta<'a> {
    name: &'static str,
    command: Option<&'a str>,
    channel: Option<&'a str>,
}

fn event_meta(event: &Event) -> EventMeta<'_> {
    match event {
        Event::Login { .. } => EventMeta {
            name: "login",
            command: None,
            channel: None,
        },
        Event::ChooseServer { .. } => EventMeta {
            name: "choose_server",
            command: None,
            channel: None,
        },
        Event::Switch { .. } => EventMeta {
            name: "switch",
            command: None,
            channel: None,
        },
        Event::Kicked { .. } => EventMeta {
            name: "kicked",
            command: None,
            channel: None,
        },
        Event::Connected { .. } => EventMeta {
            name: "connected",
            command: None,
            channel: None,
        },
        Event::Disconnect { .. } => EventMeta {
            name: "disconnect",
            command: None,
            channel: None,
        },
        Event::Command { command, .. } => EventMeta {
            name: "command",
            command: Some(command.as_str()),
            channel: None,
        },
        Event::TabComplete { command, .. } => EventMeta {
            name: "tab_complete",
            command: Some(command.as_str()),
            channel: None,
        },
        Event::Chat { .. } => EventMeta {
            name: "chat",
            command: None,
            channel: None,
        },
        Event::PluginMessage { channel, .. } => EventMeta {
            name: "plugin_message",
            command: None,
            channel: Some(channel.as_str()),
        },
        Event::Timer { .. } => EventMeta {
            name: "timer",
            command: None,
            channel: None,
        },
        Event::HttpResponse { .. } => EventMeta {
            name: "http_response",
            command: None,
            channel: None,
        },
        Event::GuiClick { .. } => EventMeta {
            name: "gui_click",
            command: None,
            channel: None,
        },
        Event::GuiClose { .. } => EventMeta {
            name: "gui_close",
            command: None,
            channel: None,
        },
        Event::ServerList { .. } => EventMeta {
            name: "server_list",
            command: None,
            channel: None,
        },
        Event::NpcClick { .. } => EventMeta {
            name: "npc_click",
            command: None,
            channel: None,
        },
        Event::Enable { .. } => EventMeta {
            name: "enable",
            command: None,
            channel: None,
        },
        Event::Disable { .. } => EventMeta {
            name: "disable",
            command: None,
            channel: None,
        },
        Event::ServerStatus { .. } => EventMeta {
            name: "server_status",
            command: None,
            channel: None,
        },
        Event::PlayerCommand { .. } => EventMeta {
            name: "player_command",
            command: None,
            channel: None,
        },
        Event::AnticheatFlag { .. } => EventMeta {
            name: "anticheat_flag",
            command: None,
            channel: None,
        },
        Event::Vanish { .. } => EventMeta {
            name: "vanish",
            command: None,
            channel: None,
        },
    }
}

fn plugin_accepts_event(plugin: &LoadedPlugin, meta: EventMeta<'_>) -> bool {
    if !plugin.is_enabled() || !plugin.subscribes_to(meta.name) {
        return false;
    }
    if let Some(cmd) = meta.command
        && !plugin.owns_command(cmd)
    {
        return false;
    }
    if let Some(ch) = meta.channel
        && !plugin.declares_channel(ch)
    {
        return false;
    }
    true
}

fn merge_response(acc: &mut Response, next: Response) {
    if acc.deny.is_none() {
        acc.deny = next.deny;
    }
    if acc.server.is_none() {
        acc.server = next.server;
    }
    if acc.cancel.as_ref().is_none_or(|c| !c.is_cancelled())
        && next.cancel.as_ref().is_some_and(Cancel::is_cancelled)
    {
        acc.cancel = next.cancel;
    }
    if acc.fallback.is_none() {
        acc.fallback = next.fallback;
    }
    if acc.disconnect.is_none() {
        acc.disconnect = next.disconnect;
    }
    if acc.reply.is_none() {
        acc.reply = next.reply;
    }
    if acc.suggestions.is_none() {
        acc.suggestions = next.suggestions;
    }
    if acc.hold.is_none() {
        acc.hold = next.hold;
    }
    if acc.motd.is_none() {
        acc.motd = next.motd;
    }
    if acc.online.is_none() {
        acc.online = next.online;
    }
    if acc.max.is_none() {
        acc.max = next.max;
    }
    if acc.players.is_none() {
        acc.players = next.players;
    }
    if acc.version_name.is_none() {
        acc.version_name = next.version_name;
    }
    if acc.version_protocol.is_none() {
        acc.version_protocol = next.version_protocol;
    }
    if acc.favicon.is_none() {
        acc.favicon = next.favicon;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;

    #[derive(Default)]
    struct FakeHost {
        calls: Mutex<Vec<(String, Value)>>,
        reply: Mutex<Value>,
    }

    impl FakeHost {
        fn with_reply(reply: Value) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                reply: Mutex::new(reply),
            }
        }

        fn recorded(&self) -> Vec<(String, Value)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl Host for FakeHost {
        fn call(&self, plugin: &str, request: &Value) -> Value {
            self.calls
                .lock()
                .unwrap()
                .push((plugin.to_string(), request.clone()));
            self.reply.lock().unwrap().clone()
        }
    }

    fn wat_escape(s: &str) -> String {
        s.replace('\\', "\\\\").replace('"', "\\\"")
    }

    /// Builds a WAT module with a bump allocator, static manifest, and custom `sweep_event` body.
    fn build_wat(manifest_json: &str, response_json: Option<&str>, event_body: &str) -> Vec<u8> {
        let m_len = manifest_json.len();
        let m_esc = wat_escape(manifest_json);
        let (resp_data, resp_len) = match response_json {
            Some(r) => (
                format!(r#"(data (i32.const 1024) "{}")"#, wat_escape(r)),
                r.len(),
            ),
            None => (String::new(), 0),
        };
        let src = format!(
            r#"
            (module
                (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
                (import "sweep" "log" (func $log (param i32 i32 i32)))
                (memory (export "memory") 1)
                (global $heap (mut i32) (i32.const 4096))
                (global $free_count (mut i32) (i32.const 0))
                (data (i32.const 16) "{m_esc}")
                {resp_data}
                (func $pack (param $ptr i32) (param $len i32) (result i64)
                    (i64.or
                        (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                        (i64.extend_i32_u (local.get $len))
                    )
                )
                (func (export "sweep_alloc") (param $len i32) (result i32)
                    (local $ptr i32)
                    (local.set $ptr (global.get $heap))
                    (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                    (local.get $ptr)
                )
                (func (export "sweep_free") (param $ptr i32) (param $len i32)
                    (global.set $free_count (i32.add (global.get $free_count) (i32.const 1)))
                )
                (func (export "sweep_init") (result i64)
                    (call $pack (i32.const 16) (i32.const {m_len}))
                )
                (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                    {event_body}
                    (i64.const {resp_flag})
                )
            )
            "#,
            resp_flag = if resp_len > 0 { 1 } else { 0 }
        );
        let _ = resp_len;
        wat::parse_str(&src).expect("valid wat")
    }

    fn simple_plugin_wat(manifest_json: &str, response_json: Option<&str>) -> Vec<u8> {
        let m_len = manifest_json.len();
        let m_esc = wat_escape(manifest_json);
        let (resp_data, ret_expr) = match response_json {
            Some(r) => (
                format!(r#"(data (i32.const 1024) "{}")"#, wat_escape(r)),
                format!("(call $pack (i32.const 1024) (i32.const {}))", r.len()),
            ),
            None => (String::new(), "(i64.const 0)".to_string()),
        };
        let src = format!(
            r#"
            (module
                (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
                (import "sweep" "log" (func $log (param i32 i32 i32)))
                (memory (export "memory") 1)
                (global $heap (mut i32) (i32.const 4096))
                (data (i32.const 16) "{m_esc}")
                {resp_data}
                (func $pack (param $ptr i32) (param $len i32) (result i64)
                    (i64.or
                        (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                        (i64.extend_i32_u (local.get $len))
                    )
                )
                (func (export "sweep_alloc") (param $len i32) (result i32)
                    (local $ptr i32)
                    (local.set $ptr (global.get $heap))
                    (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                    (local.get $ptr)
                )
                (func (export "sweep_free") (param $ptr i32) (param $len i32))
                (func (export "sweep_init") (result i64)
                    (call $pack (i32.const 16) (i32.const {m_len}))
                )
                (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                    {ret_expr}
                )
            )
            "#
        );
        wat::parse_str(&src).expect("valid wat")
    }

    #[test]
    fn loads_minimal_plugin_reads_manifest_list_and_commands() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();
        let manifest = r#"{"abi":1,"name":"welcome","version":"1.2.3","events":["connected","command"],"commands":[{"name":"hello","description":"Say hello","permission":"welcome.hello"}]}"#;
        let wasm = simple_plugin_wat(manifest, None);
        plugins.load_bytes("welcome.wasm", &wasm, &host).unwrap();

        assert_eq!(
            plugins.list(),
            vec![("welcome".to_string(), "1.2.3".to_string())]
        );
        assert_eq!(
            plugins.commands(),
            vec![CommandInfo {
                name: "hello".to_string(),
                description: "Say hello".to_string(),
                permission: Some("welcome.hello".to_string()),
                aliases: Vec::new(),
                plugin: "welcome".to_string(),
            }]
        );
    }

    #[test]
    fn dispatch_delivers_exact_event_json_and_merges_first_wins() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();

        // Plugin 1: echoes event JSON to host_call, sets deny & server
        let m1 = r#"{"abi":1,"name":"alpha","version":"1.0","events":["login","choose_server"]}"#;
        let r1 = r#"{"deny":"first deny"}"#;
        let p1_src = format!(
            r#"
            (module
                (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
                (import "sweep" "log" (func $log (param i32 i32 i32)))
                (memory (export "memory") 1)
                (global $heap (mut i32) (i32.const 4096))
                (data (i32.const 16) "{}")
                (data (i32.const 1024) "{}")
                (func $pack (param $ptr i32) (param $len i32) (result i64)
                    (i64.or
                        (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                        (i64.extend_i32_u (local.get $len))
                    )
                )
                (func (export "sweep_alloc") (param $len i32) (result i32)
                    (local $ptr i32)
                    (local.set $ptr (global.get $heap))
                    (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                    (local.get $ptr)
                )
                (func (export "sweep_free") (param $ptr i32) (param $len i32))
                (func (export "sweep_init") (result i64)
                    (call $pack (i32.const 16) (i32.const {}))
                )
                (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                    (drop (call $host_call (local.get $ptr) (local.get $len)))
                    (call $pack (i32.const 1024) (i32.const {}))
                )
            )
            "#,
            wat_escape(m1),
            wat_escape(r1),
            m1.len(),
            r1.len()
        );
        let p1 = wat::parse_str(&p1_src).unwrap();

        // Plugin 2: tries to override deny, and also sets cancel
        let m2 = r#"{"abi":1,"name":"beta","version":"1.0","events":["login"]}"#;
        let r2 = r#"{"deny":"second deny","cancel":"beta cancel"}"#;
        let p2 = simple_plugin_wat(m2, Some(r2));

        plugins.load_bytes("01_alpha.wasm", &p1, &host).unwrap();
        plugins.load_bytes("02_beta.wasm", &p2, &host).unwrap();

        let player = json!({
            "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5",
            "name": "Notch",
            "ip": "203.0.113.7",
            "server": null,
            "protocol": 774
        });
        let resp = plugins.dispatch(
            &Event::Login {
                player: player.clone(),
            },
            &host,
        );

        assert_eq!(resp.deny.as_deref(), Some("first deny"));
        assert_eq!(resp.cancel, Some(Cancel::Message("beta cancel".into())));

        let recorded = host.recorded();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "alpha");
        assert_eq!(
            recorded[0].1,
            json!({
                "event": "login",
                "player": player,
            })
        );
    }

    #[test]
    fn event_serialization_matches_docs() {
        let player = json!({
            "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5",
            "name": "Notch",
            "ip": "203.0.113.7",
            "server": "lobby",
            "protocol": 774
        });
        assert_eq!(
            serde_json::to_value(Event::ChooseServer {
                player: player.clone(),
                server: "lobby".into(),
            })
            .unwrap(),
            json!({"event": "choose_server", "player": player, "server": "lobby"})
        );
        assert_eq!(
            serde_json::to_value(Event::Switch {
                player: player.clone(),
                from: "lobby".into(),
                to: "survival".into(),
            })
            .unwrap(),
            json!({"event": "switch", "player": player, "from": "lobby", "to": "survival"})
        );
        assert_eq!(
            serde_json::to_value(Event::Kicked {
                player: player.clone(),
                server: "survival".into(),
                reason: "full".into(),
                fallback: None,
            })
            .unwrap(),
            json!({"event": "kicked", "player": player, "server": "survival", "reason": "full", "fallback": null})
        );
        assert_eq!(
            serde_json::to_value(Event::Connected {
                player: player.clone(),
                server: "lobby".into(),
                previous: None,
            })
            .unwrap(),
            json!({"event": "connected", "player": player, "server": "lobby", "previous": null})
        );
        assert_eq!(
            serde_json::to_value(Event::Disconnect {
                player: player.clone(),
            })
            .unwrap(),
            json!({"event": "disconnect", "player": player})
        );
        assert_eq!(
            serde_json::to_value(Event::Command {
                player: None,
                command: "hello".into(),
                args: vec!["world".into()],
            })
            .unwrap(),
            json!({"event": "command", "player": null, "command": "hello", "args": ["world"]})
        );
        assert_eq!(
            serde_json::to_value(Event::TabComplete {
                player: player.clone(),
                command: "hello".into(),
                args: vec!["".into()],
            })
            .unwrap(),
            json!({"event": "tab_complete", "player": player, "command": "hello", "args": [""]})
        );
        assert_eq!(
            serde_json::to_value(Event::Chat {
                player: player.clone(),
                message: "hello chat".into(),
            })
            .unwrap(),
            json!({"event": "chat", "player": player, "message": "hello chat"})
        );
        assert_eq!(
            serde_json::to_value(Event::PluginMessage {
                player: player.clone(),
                channel: "myplugin:main".into(),
                data: "AQID".into(),
                from: MessageSide::Client,
            })
            .unwrap(),
            json!({
                "event": "plugin_message",
                "player": player,
                "channel": "myplugin:main",
                "data": "AQID",
                "from": "client"
            })
        );
        assert_eq!(
            serde_json::to_value(Event::Timer {
                id: "announce".into(),
            })
            .unwrap(),
            json!({"event": "timer", "id": "announce"})
        );
        assert_eq!(
            serde_json::to_value(Event::GuiClick {
                player: player.clone(),
                id: "main".into(),
                slot: 13,
                click: "left".into(),
                key: None,
            })
            .unwrap(),
            json!({"event": "gui_click", "player": player, "id": "main", "slot": 13, "click": "left"})
        );
        assert_eq!(
            serde_json::to_value(Event::GuiClick {
                player: player.clone(),
                id: "main".into(),
                slot: 4,
                click: "number_key".into(),
                key: Some(2),
            })
            .unwrap(),
            json!({
                "event": "gui_click",
                "player": player,
                "id": "main",
                "slot": 4,
                "click": "number_key",
                "key": 2
            })
        );
        assert_eq!(
            serde_json::to_value(Event::GuiClose {
                player: player.clone(),
                id: "main".into(),
                reason: "player".into(),
            })
            .unwrap(),
            json!({"event": "gui_close", "player": player, "id": "main", "reason": "player"})
        );
        assert_eq!(
            serde_json::to_value(Event::ServerList {
                address: "1.2.3.4".into(),
                protocol: 774,
                host: "play.example.com".into(),
            })
            .unwrap(),
            json!({"event": "server_list", "address": "1.2.3.4", "protocol": 774, "host": "play.example.com"})
        );
        assert_eq!(
            serde_json::to_value(Event::NpcClick {
                player: player.clone(),
                id: "survival".into(),
                click: "right".into(),
                sneaking: false,
            })
            .unwrap(),
            json!({
                "event": "npc_click",
                "player": player,
                "id": "survival",
                "click": "right",
                "sneaking": false
            })
        );
    }

    #[test]
    fn host_call_round_trip_returns_host_json_to_plugin() {
        let host = FakeHost::with_reply(json!({"reply": "from host"}));
        let mut plugins = Plugins::none();

        // Plugin sends {"op":"players"} to host_call and returns whatever host_call wrote back!
        let m = r#"{"abi":1,"name":"hc","version":"1.0","events":["disconnect"]}"#;
        let req = r#"{"op":"players"}"#;
        let src = format!(
            r#"
            (module
                (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
                (import "sweep" "log" (func $log (param i32 i32 i32)))
                (memory (export "memory") 1)
                (global $heap (mut i32) (i32.const 4096))
                (data (i32.const 16) "{}")
                (data (i32.const 1024) "{}")
                (func $pack (param $ptr i32) (param $len i32) (result i64)
                    (i64.or
                        (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                        (i64.extend_i32_u (local.get $len))
                    )
                )
                (func (export "sweep_alloc") (param $len i32) (result i32)
                    (local $ptr i32)
                    (local.set $ptr (global.get $heap))
                    (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                    (local.get $ptr)
                )
                (func (export "sweep_free") (param $ptr i32) (param $len i32))
                (func (export "sweep_init") (result i64)
                    (call $pack (i32.const 16) (i32.const {}))
                )
                (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                    (call $host_call (i32.const 1024) (i32.const {}))
                )
            )
            "#,
            wat_escape(m),
            wat_escape(req),
            m.len(),
            req.len()
        );
        let wasm = wat::parse_str(&src).unwrap();
        plugins.load_bytes("hc.wasm", &wasm, &host).unwrap();

        let resp = plugins.dispatch(
            &Event::Disconnect {
                player: json!({"name": "Notch"}),
            },
            &host,
        );
        assert_eq!(resp.reply.as_deref(), Some("from host"));
        assert_eq!(
            host.recorded(),
            vec![("hc".into(), json!({"op": "players"}))]
        );

        // Host returning null -> host_call returns 0 -> sweep_event returns 0 -> no response
        *host.reply.lock().unwrap() = Value::Null;
        let resp_null = plugins.dispatch(
            &Event::Disconnect {
                player: json!({"name": "Notch"}),
            },
            &host,
        );
        assert_eq!(resp_null, Response::default());
    }

    #[test]
    fn host_call_invalid_json_returns_error_object() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();
        let m = r#"{"abi":1,"name":"badjson","version":"1.0","events":["disconnect"]}"#;
        let bad = "not json{";
        let src = format!(
            r#"
            (module
                (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
                (memory (export "memory") 1)
                (global $heap (mut i32) (i32.const 4096))
                (data (i32.const 16) "{}")
                (data (i32.const 1024) "{}")
                (func $pack (param $ptr i32) (param $len i32) (result i64)
                    (i64.or
                        (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                        (i64.extend_i32_u (local.get $len))
                    )
                )
                (func (export "sweep_alloc") (param $len i32) (result i32)
                    (local $ptr i32)
                    (local.set $ptr (global.get $heap))
                    (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                    (local.get $ptr)
                )
                (func (export "sweep_init") (result i64)
                    (call $pack (i32.const 16) (i32.const {}))
                )
                (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                    ;; call host_call with invalid JSON, verify it returned non-zero ptr by echoing it back
                    (local $res i64)
                    (local.set $res (call $host_call (i32.const 1024) (i32.const {})))
                    (if (i64.ne (local.get $res) (i64.const 0))
                        (then
                            (drop (call $host_call
                                (i32.wrap_i64 (i64.shr_u (local.get $res) (i64.const 32)))
                                (i32.wrap_i64 (local.get $res))
                            ))
                        )
                    )
                    (i64.const 0)
                )
            )
            "#,
            wat_escape(m),
            wat_escape(bad),
            m.len(),
            bad.len()
        );
        let wasm = wat::parse_str(&src).unwrap();
        plugins.load_bytes("badjson.wasm", &wasm, &host).unwrap();

        let _ = plugins.dispatch(&Event::Disconnect { player: json!({}) }, &host);
        let recorded = host.recorded();
        assert_eq!(recorded.len(), 1);
        assert!(recorded[0].1.get("error").is_some());
    }

    #[test]
    fn infinite_loop_runs_out_of_fuel_and_disables_after_five_failures() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();
        let m = r#"{"abi":1,"name":"looper","version":"1.0","events":["login"],"commands":[{"name":"loopcmd"}]}"#;
        // Burn multiple fuel units per branch so debug-mode tests finish quickly.
        let loop_body = r#"(local $x i32)
            (loop $l
                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                (br $l)
            )"#;
        let wasm = build_wat(m, None, loop_body);
        plugins.load_bytes("looper.wasm", &wasm, &host).unwrap();
        assert_eq!(plugins.commands().len(), 1);

        let ev = Event::Login {
            player: json!({"name": "Notch"}),
        };
        for _ in 0..4 {
            assert_eq!(plugins.dispatch(&ev, &host), Response::default());
            assert_eq!(plugins.commands().len(), 1);
        }
        // 5th consecutive failure disables the plugin
        assert_eq!(plugins.dispatch(&ev, &host), Response::default());
        assert!(plugins.commands().is_empty());
        assert!(!plugins.plugins[0].is_enabled());
    }

    #[test]
    fn memory_limit_and_log_and_failure_reset() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();

        // > 64 MiB initial memory (1025 * 64 KiB) must fail to instantiate
        let too_big = wat::parse_str(
            r#"(module
                (memory (export "memory") 1025)
                (func (export "sweep_alloc") (param i32) (result i32) (i32.const 4096))
                (func (export "sweep_init") (result i64) (i64.const 0))
                (func (export "sweep_event") (param i32 i32) (result i64) (i64.const 0))
            )"#,
        )
        .unwrap();
        assert!(plugins.load_bytes("big.wasm", &too_big, &host).is_err());

        // Plugin that traps when input length > 0? No: traps on Login, succeeds on Disconnect
        let m = r#"{"abi":1,"name":"flaky","version":"1.0","events":["login","disconnect"]}"#;
        let r_ok = r#"{"reply":"ok"}"#;
        let src = format!(
            r#"
            (module
                (import "sweep" "log" (func $log (param i32 i32 i32)))
                (memory (export "memory") 1)
                (global $heap (mut i32) (i32.const 4096))
                (data (i32.const 16) "{}")
                (data (i32.const 1024) "{}")
                (data (i32.const 1280) "hello log")
                (func $pack (param $ptr i32) (param $len i32) (result i64)
                    (i64.or
                        (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                        (i64.extend_i32_u (local.get $len))
                    )
                )
                (func (export "sweep_alloc") (param $len i32) (result i32)
                    (local $ptr i32)
                    (local.set $ptr (global.get $heap))
                    (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                    (local.get $ptr)
                )
                (func (export "sweep_init") (result i64)
                    (call $log (i32.const 1) (i32.const 1280) (i32.const 9))
                    (call $pack (i32.const 16) (i32.const {}))
                )
                (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                    ;; Byte at $ptr+10 is 'l' for login vs 'd' for disconnect
                    (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 10))) (i32.const 108))
                        (then (unreachable))
                    )
                    (call $pack (i32.const 1024) (i32.const {}))
                )
            )
            "#,
            wat_escape(m),
            wat_escape(r_ok),
            m.len(),
            r_ok.len()
        );
        let flaky = wat::parse_str(&src).unwrap();
        plugins.load_bytes("flaky.wasm", &flaky, &host).unwrap();

        let login = Event::Login { player: json!({}) };
        let disc = Event::Disconnect { player: json!({}) };
        // 4 failures, then 1 success resets counter, then 4 more failures keeps plugin enabled
        for _ in 0..4 {
            assert_eq!(plugins.dispatch(&login, &host), Response::default());
        }
        assert_eq!(plugins.dispatch(&disc, &host).reply.as_deref(), Some("ok"));
        for _ in 0..4 {
            assert_eq!(plugins.dispatch(&login, &host), Response::default());
        }
        assert!(plugins.plugins[0].is_enabled());
        // One more failure (5th in a row) disables it
        assert_eq!(plugins.dispatch(&login, &host), Response::default());
        assert!(!plugins.plugins[0].is_enabled());
    }

    #[test]
    fn command_routing_and_validation_rules() {
        let host = FakeHost::default();

        // Unknown import fails
        let bad_import = wat::parse_str(
            r#"(module
                (import "env" "sneaky" (func))
                (memory (export "memory") 1)
                (func (export "sweep_alloc") (param i32) (result i32) (i32.const 4096))
                (func (export "sweep_init") (result i64) (i64.const 0))
                (func (export "sweep_event") (param i32 i32) (result i64) (i64.const 0))
            )"#,
        )
        .unwrap();
        let mut plugins = Plugins::none();
        assert!(
            plugins
                .load_bytes("bad_import.wasm", &bad_import, &host)
                .is_err()
        );

        // ABI != 1 fails
        let bad_abi = simple_plugin_wat(r#"{"abi":2,"name":"v2","version":"1.0"}"#, None);
        assert!(plugins.load_bytes("v2.wasm", &bad_abi, &host).is_err());

        // Duplicate name fails
        let p_one = simple_plugin_wat(
            r#"{"abi":1,"name":"dup","version":"1.0","events":["command"],"commands":[{"name":"server"},{"name":"ping"}]}"#,
            Some(r#"{"reply":"pong"}"#),
        );
        plugins.load_bytes("one.wasm", &p_one, &host).unwrap();
        let p_dup = simple_plugin_wat(r#"{"abi":1,"name":"dup","version":"1.0"}"#, None);
        assert!(plugins.load_bytes("two.wasm", &p_dup, &host).is_err());

        // Reserved command "server" skipped, "ping" kept
        let cmds = plugins.commands();
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].name, "ping");
        assert_eq!(cmds[0].plugin, "dup");

        // Another plugin registering "ping" gets skipped; its own "other" command works
        let p_two = simple_plugin_wat(
            r#"{"abi":1,"name":"otherp","version":"1.0","events":["command"],"commands":[{"name":"ping"},{"name":"hello"}]}"#,
            Some(r#"{"reply":"hi"}"#),
        );
        plugins.load_bytes("three.wasm", &p_two, &host).unwrap();
        let cmd_names: Vec<_> = plugins.commands().into_iter().map(|c| c.name).collect();
        assert_eq!(cmd_names, vec!["ping", "hello"]);

        // Command dispatch goes only to owning plugin
        let r_ping = plugins.dispatch(
            &Event::Command {
                player: None,
                command: "ping".into(),
                args: vec![],
            },
            &host,
        );
        assert_eq!(r_ping.reply.as_deref(), Some("pong"));

        let r_hello = plugins.dispatch(
            &Event::Command {
                player: None,
                command: "hello".into(),
                args: vec![],
            },
            &host,
        );
        assert_eq!(r_hello.reply.as_deref(), Some("hi"));

        let r_none = plugins.dispatch(
            &Event::Command {
                player: None,
                command: "unknown".into(),
                args: vec![],
            },
            &host,
        );
        assert_eq!(r_none.reply, None);

        // TabComplete also routes only to the owning plugin when subscribed
        let p_tab = simple_plugin_wat(
            r#"{"abi":1,"name":"tabp","version":"1.0","events":["tab_complete"],"commands":[{"name":"tabcmd"}]}"#,
            Some(r#"{"suggestions":["one","two"]}"#),
        );
        plugins.load_bytes("four.wasm", &p_tab, &host).unwrap();
        let tab_ok = plugins.dispatch(
            &Event::TabComplete {
                player: json!({"name": "Notch"}),
                command: "tabcmd".into(),
                args: vec!["".into()],
            },
            &host,
        );
        assert_eq!(
            tab_ok.suggestions,
            Some(vec!["one".to_string(), "two".to_string()])
        );
        let tab_wrong = plugins.dispatch(
            &Event::TabComplete {
                player: json!({"name": "Notch"}),
                command: "ping".into(),
                args: vec!["".into()],
            },
            &host,
        );
        assert_eq!(tab_wrong.suggestions, None);
    }

    #[test]
    fn sweep_free_called_on_init_and_event_buffers() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();
        let m = r#"{"abi":1,"name":"freecheck","version":"1.0","events":["disconnect"]}"#;
        let r = r#"{"reply":"done"}"#;
        // Calls host_call with {"count": <free_count>} before returning response, then
        // Sweep calls sweep_free on input and output; a second event observes +2 frees.
        let src = format!(
            r#"
            (module
                (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
                (memory (export "memory") 1)
                (global $heap (mut i32) (i32.const 4096))
                (global $free_count (mut i32) (i32.const 0))
                (data (i32.const 16) "{}")
                (data (i32.const 1024) "{}")
                (data (i32.const 2048) "{{\"op\":\"free_count\",\"n\":0}}")
                (func $pack (param $ptr i32) (param $len i32) (result i64)
                    (i64.or
                        (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                        (i64.extend_i32_u (local.get $len))
                    )
                )
                (func (export "sweep_alloc") (param $len i32) (result i32)
                    (local $ptr i32)
                    (local.set $ptr (global.get $heap))
                    (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                    (local.get $ptr)
                )
                (func (export "sweep_free") (param $ptr i32) (param $len i32)
                    (global.set $free_count (i32.add (global.get $free_count) (i32.const 1)))
                )
                (func (export "sweep_init") (result i64)
                    (call $pack (i32.const 16) (i32.const {}))
                )
                (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                    ;; overwrite '0' at offset 2048+23 with ASCII ('0' + free_count)
                    (i32.store8 (i32.const 2071) (i32.add (i32.const 48) (global.get $free_count)))
                    (drop (call $host_call (i32.const 2048) (i32.const 25)))
                    (call $pack (i32.const 1024) (i32.const {}))
                )
            )
            "#,
            wat_escape(m),
            wat_escape(r),
            m.len(),
            r.len()
        );
        let wasm = wat::parse_str(&src).unwrap();
        plugins.load_bytes("free.wasm", &wasm, &host).unwrap();

        let ev = Event::Disconnect { player: json!({}) };
        assert_eq!(plugins.dispatch(&ev, &host).reply.as_deref(), Some("done"));
        assert_eq!(plugins.dispatch(&ev, &host).reply.as_deref(), Some("done"));

        let calls = host.recorded();
        assert_eq!(calls.len(), 2);
        // Before 1st event: sweep_init output was freed (1)
        assert_eq!(calls[0].1, json!({"op": "free_count", "n": 1}));
        // Before 2nd event: 1st event input + 1st event output were also freed (1 + 2 = 3)
        assert_eq!(calls[1].1, json!({"op": "free_count", "n": 3}));
    }

    #[test]
    fn load_dir_missing_and_alphabetical_order() {
        let host = FakeHost::default();
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope");
        assert!(
            Plugins::load_dir(&missing, &host)
                .unwrap()
                .list()
                .is_empty()
        );

        let b = simple_plugin_wat(r#"{"abi":1,"name":"b_plug","version":"1.0"}"#, None);
        let a = simple_plugin_wat(r#"{"abi":1,"name":"a_plug","version":"1.0"}"#, None);
        std::fs::write(dir.path().join("b.wasm"), b).unwrap();
        std::fs::write(dir.path().join("a.wasm"), a).unwrap();
        std::fs::write(dir.path().join("ignore.txt"), b"not wasm").unwrap();

        let loaded = Plugins::load_dir(dir.path(), &host).unwrap();
        assert_eq!(
            loaded.list(),
            vec![
                ("a_plug".to_string(), "1.0".to_string()),
                ("b_plug".to_string(), "1.0".to_string()),
            ]
        );
    }

    /// Builds a WAT plugin that forwards every received `sweep_event` payload to `host_call`.
    fn echo_event_wat(manifest_json: &str) -> Vec<u8> {
        let m_len = manifest_json.len();
        let m_esc = wat_escape(manifest_json);
        let src = format!(
            r#"
            (module
                (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
                (import "sweep" "log" (func $log (param i32 i32 i32)))
                (memory (export "memory") 1)
                (global $heap (mut i32) (i32.const 4096))
                (data (i32.const 16) "{m_esc}")
                (func $pack (param $ptr i32) (param $len i32) (result i64)
                    (i64.or
                        (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                        (i64.extend_i32_u (local.get $len))
                    )
                )
                (func (export "sweep_alloc") (param $len i32) (result i32)
                    (local $ptr i32)
                    (local.set $ptr (global.get $heap))
                    (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                    (local.get $ptr)
                )
                (func (export "sweep_free") (param $ptr i32) (param $len i32))
                (func (export "sweep_init") (result i64)
                    (call $pack (i32.const 16) (i32.const {m_len}))
                )
                (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                    (drop (call $host_call (local.get $ptr) (local.get $len)))
                    (i64.const 0)
                )
            )
            "#
        );
        wat::parse_str(&src).expect("valid wat")
    }

    #[test]
    fn dispatch_to_routes_timer_only_to_owning_subscribed_plugin() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();

        let p_a = echo_event_wat(r#"{"abi":1,"name":"alpha","version":"1.0","events":["timer"]}"#);
        let p_b = echo_event_wat(r#"{"abi":1,"name":"beta","version":"1.0","events":["timer"]}"#);
        let p_c = echo_event_wat(r#"{"abi":1,"name":"gamma","version":"1.0","events":[]}"#);

        plugins.load_bytes("a.wasm", &p_a, &host).unwrap();
        plugins.load_bytes("b.wasm", &p_b, &host).unwrap();
        plugins.load_bytes("c.wasm", &p_c, &host).unwrap();

        let ev = Event::Timer {
            id: "tick".to_string(),
        };

        // dispatch() must never broadcast Event::Timer.
        let _ = plugins.dispatch(&ev, &host);
        assert!(host.recorded().is_empty());

        // dispatch_to("beta", ...) delivers only to beta.
        let _ = plugins.dispatch_to("beta", &ev, &host);
        // Unknown or unsubscribed plugins receive nothing.
        let _ = plugins.dispatch_to("gamma", &ev, &host);
        let _ = plugins.dispatch_to("missing", &ev, &host);

        let recorded = host.recorded();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "beta");
        assert_eq!(recorded[0].1, json!({"event": "timer", "id": "tick"}));
    }

    #[test]
    fn chat_subscription_routes_only_to_subscribed_plugins() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();

        let sub = echo_event_wat(r#"{"abi":1,"name":"logger","version":"1.0","events":["chat"]}"#);
        let nosub =
            echo_event_wat(r#"{"abi":1,"name":"other","version":"1.0","events":["connected"]}"#);

        plugins.load_bytes("01_logger.wasm", &sub, &host).unwrap();
        plugins.load_bytes("02_other.wasm", &nosub, &host).unwrap();

        let player = json!({"name": "Notch"});
        let _ = plugins.dispatch(
            &Event::Chat {
                player: player.clone(),
                message: "hi everyone".to_string(),
            },
            &host,
        );

        let recorded = host.recorded();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "logger");
        assert_eq!(
            recorded[0].1,
            json!({"event": "chat", "player": player, "message": "hi everyone"})
        );
    }

    #[test]
    fn channels_validation_listing_routing_and_console_flag() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();

        for bad in [
            "nocolon",
            ":path",
            "ns:",
            "Bad:path",
            "ns:Bad",
            "ns/sub:path",
            "a:b:c",
        ] {
            let manifest =
                format!(r#"{{"abi":1,"name":"badch","version":"1.0","channels":["{bad}"]}}"#);
            let wasm = simple_plugin_wat(&manifest, None);
            assert!(
                plugins.load_bytes("bad.wasm", &wasm, &host).is_err(),
                "expected invalid channel `{bad}` to fail"
            );
        }

        let p_one = echo_event_wat(
            r#"{"abi":1,"name":"one","version":"1.0","events":["plugin_message"],"channels":["myplugin:main","bungee_1.0:sub/path-2","myplugin:main"],"console":true}"#,
        );
        let p_two = echo_event_wat(
            r#"{"abi":1,"name":"two","version":"1.0","events":["plugin_message"],"channels":["other:chan"]}"#,
        );
        // Declares channel but not subscribed to "plugin_message" event.
        let p_unsub = echo_event_wat(
            r#"{"abi":1,"name":"three","version":"1.0","events":[],"channels":["myplugin:main"]}"#,
        );

        plugins.load_bytes("01_one.wasm", &p_one, &host).unwrap();
        plugins.load_bytes("02_two.wasm", &p_two, &host).unwrap();
        plugins
            .load_bytes("03_three.wasm", &p_unsub, &host)
            .unwrap();

        assert_eq!(
            plugins.channels(),
            vec![
                ("one".to_string(), "myplugin:main".to_string()),
                ("one".to_string(), "bungee_1.0:sub/path-2".to_string()),
                ("two".to_string(), "other:chan".to_string()),
                ("three".to_string(), "myplugin:main".to_string()),
            ]
        );
        assert!(plugins.console_allowed("one"));
        assert!(!plugins.console_allowed("two"));
        assert!(!plugins.console_allowed("missing"));

        let player = json!({"name": "Notch"});
        let _ = plugins.dispatch(
            &Event::PluginMessage {
                player: player.clone(),
                channel: "myplugin:main".to_string(),
                data: "aGVsbG8=".to_string(),
                from: MessageSide::Server,
            },
            &host,
        );

        let recorded = host.recorded();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "one");
        assert_eq!(
            recorded[0].1,
            json!({
                "event": "plugin_message",
                "player": player,
                "channel": "myplugin:main",
                "data": "aGVsbG8=",
                "from": "server"
            })
        );
    }

    #[test]
    fn trap_recovery_resets_memory_recalls_init_and_disables_after_five_traps() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();

        let manifest = r#"{"abi":1,"name":"counter","version":"1.0","events":["connected","disconnect","timer","login"],"commands":[{"name":"cntcmd"}],"channels":["counter:main"],"console":true}"#;
        let reply_ok = r#"{"reply":"ok"}"#;
        let init_req = r#"{"op":"init"}"#;
        let count_req = r#"{"op":"count","n":0}"#;
        let src = format!(
            r#"
            (module
                (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
                (memory (export "memory") 1)
                (global $heap (mut i32) (i32.const 4096))
                (data (i32.const 16) "{m_esc}")
                (data (i32.const 1024) "{r_esc}")
                (data (i32.const 2048) "{init_esc}")
                (data (i32.const 2100) "{count_esc}")
                (func $pack (param $ptr i32) (param $len i32) (result i64)
                    (i64.or
                        (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                        (i64.extend_i32_u (local.get $len))
                    )
                )
                (func (export "sweep_alloc") (param $len i32) (result i32)
                    (local $ptr i32)
                    (local.set $ptr (global.get $heap))
                    (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                    (local.get $ptr)
                )
                (func (export "sweep_free") (param $ptr i32) (param $len i32))
                (func (export "sweep_init") (result i64)
                    (drop (call $host_call (i32.const 2048) (i32.const {init_len})))
                    (call $pack (i32.const 16) (i32.const {m_len}))
                )
                (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                    (local $n i32)
                    (local $tag i32)
                    (local $x i32)
                    (local.set $n (i32.add (i32.load (i32.const 3000)) (i32.const 1)))
                    (i32.store (i32.const 3000) (local.get $n))
                    (i32.store8 (i32.const 2118) (i32.add (i32.const 48) (local.get $n)))
                    (drop (call $host_call (i32.const 2100) (i32.const {count_len})))
                    ;; Byte at $ptr+10 is 'c' (connected), 'd' (disconnect), 't' (timer), 'l' (login)
                    (local.set $tag (i32.load8_u (i32.add (local.get $ptr) (i32.const 10))))
                    ;; 'd' -> unreachable trap
                    (if (i32.eq (local.get $tag) (i32.const 100))
                        (then (unreachable))
                    )
                    ;; 'l' -> out-of-bounds memory read trap
                    (if (i32.eq (local.get $tag) (i32.const 108))
                        (then (drop (i32.load (i32.const 1048576))))
                    )
                    ;; 't' -> burn all fuel
                    (if (i32.eq (local.get $tag) (i32.const 116))
                        (then
                            (loop $burn
                                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                                (local.set $x (i32.add (local.get $x) (i32.const 1)))
                                (br $burn)
                            )
                        )
                    )
                    (call $pack (i32.const 1024) (i32.const {r_len}))
                )
            )
            "#,
            m_esc = wat_escape(manifest),
            m_len = manifest.len(),
            r_esc = wat_escape(reply_ok),
            r_len = reply_ok.len(),
            init_esc = wat_escape(init_req),
            init_len = init_req.len(),
            count_esc = wat_escape(count_req),
            count_len = count_req.len(),
        );
        let wasm = wat::parse_str(&src).unwrap();
        plugins.load_bytes("counter.wasm", &wasm, &host).unwrap();

        let count_ops = |op: &str| {
            host.recorded()
                .into_iter()
                .filter(|(_, v)| v.get("op").and_then(Value::as_str) == Some(op))
                .collect::<Vec<_>>()
        };

        assert_eq!(count_ops("init").len(), 1);

        let connected = Event::Connected {
            player: json!({"name": "Notch"}),
            server: "lobby".into(),
            previous: None,
        };
        let disconnect = Event::Disconnect {
            player: json!({"name": "Notch"}),
        };
        let login = Event::Login {
            player: json!({"name": "Notch"}),
        };
        let timer = Event::Timer {
            id: "tick".to_string(),
        };

        // Two normal events increment counter in linear memory: 1, then 2.
        assert_eq!(
            plugins.dispatch(&connected, &host).reply.as_deref(),
            Some("ok")
        );
        assert_eq!(
            plugins.dispatch(&connected, &host).reply.as_deref(),
            Some("ok")
        );
        let counts: Vec<_> = count_ops("count")
            .into_iter()
            .map(|(_, v)| v["n"].as_i64().unwrap())
            .collect();
        assert_eq!(counts, vec![1, 2]);

        // Unreachable trap: failure 1/5 -> re-instantiates and calls sweep_init again.
        assert_eq!(plugins.dispatch(&disconnect, &host), Response::default());
        assert_eq!(count_ops("init").len(), 2);
        assert_eq!(plugins.commands().len(), 1);
        assert_eq!(plugins.channels().len(), 1);
        assert!(plugins.console_allowed("counter"));

        // Next event works with fresh memory (counter starts at 1 again) and resets failures.
        assert_eq!(
            plugins.dispatch(&connected, &host).reply.as_deref(),
            Some("ok")
        );
        let last_count = count_ops("count").last().unwrap().1["n"].as_i64().unwrap();
        assert_eq!(last_count, 1);

        // Out-of-fuel trap via dispatch_to(Timer): re-instantiates and calls sweep_init again.
        assert_eq!(
            plugins.dispatch_to("counter", &timer, &host),
            Response::default()
        );
        assert_eq!(count_ops("init").len(), 3);
        assert_eq!(
            plugins.dispatch(&connected, &host).reply.as_deref(),
            Some("ok")
        );
        let last_count = count_ops("count").last().unwrap().1["n"].as_i64().unwrap();
        assert_eq!(last_count, 1);

        // Memory out-of-bounds trap: re-instantiates and calls sweep_init again.
        assert_eq!(plugins.dispatch(&login, &host), Response::default());
        assert_eq!(count_ops("init").len(), 4);
        assert_eq!(
            plugins.dispatch(&connected, &host).reply.as_deref(),
            Some("ok")
        );
        let last_count = count_ops("count").last().unwrap().1["n"].as_i64().unwrap();
        assert_eq!(last_count, 1);

        // Five consecutive traps disable the plugin (4 via dispatch, 5th via dispatch_to).
        for i in 0..4 {
            assert_eq!(plugins.dispatch(&disconnect, &host), Response::default());
            assert!(plugins.plugins[0].is_enabled());
            assert_eq!(count_ops("init").len(), 5 + i);
        }
        assert_eq!(
            plugins.dispatch_to("counter", &timer, &host),
            Response::default()
        );
        assert!(!plugins.plugins[0].is_enabled());
        assert!(plugins.commands().is_empty());
        assert!(plugins.channels().is_empty());
        assert!(!plugins.console_allowed("counter"));
        // Disabled on the 5th trap; no extra init call afterwards.
        assert_eq!(count_ops("init").len(), 8);

        let before_ignored = count_ops("count").len();
        assert_eq!(plugins.dispatch(&connected, &host), Response::default());
        assert_eq!(count_ops("count").len(), before_ignored);
    }

    #[test]
    fn non_trap_failure_does_not_reinstantiate() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();

        let manifest =
            r#"{"abi":1,"name":"badresp","version":"1.0","events":["connected","disconnect"]}"#;
        let reply_ok = r#"{"reply":"ok"}"#;
        let reply_bad = r#"not valid json{"#;
        let init_req = r#"{"op":"init"}"#;
        let count_req = r#"{"op":"count","n":0}"#;
        let src = format!(
            r#"
            (module
                (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
                (memory (export "memory") 1)
                (global $heap (mut i32) (i32.const 4096))
                (data (i32.const 16) "{m_esc}")
                (data (i32.const 1024) "{r_ok_esc}")
                (data (i32.const 1280) "{r_bad_esc}")
                (data (i32.const 2048) "{init_esc}")
                (data (i32.const 2100) "{count_esc}")
                (func $pack (param $ptr i32) (param $len i32) (result i64)
                    (i64.or
                        (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                        (i64.extend_i32_u (local.get $len))
                    )
                )
                (func (export "sweep_alloc") (param $len i32) (result i32)
                    (local $ptr i32)
                    (local.set $ptr (global.get $heap))
                    (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                    (local.get $ptr)
                )
                (func (export "sweep_init") (result i64)
                    (drop (call $host_call (i32.const 2048) (i32.const {init_len})))
                    (call $pack (i32.const 16) (i32.const {m_len}))
                )
                (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                    (local $n i32)
                    (local.set $n (i32.add (i32.load (i32.const 3000)) (i32.const 1)))
                    (i32.store (i32.const 3000) (local.get $n))
                    (i32.store8 (i32.const 2118) (i32.add (i32.const 48) (local.get $n)))
                    (drop (call $host_call (i32.const 2100) (i32.const {count_len})))
                    (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 10))) (i32.const 100))
                        (then (return (call $pack (i32.const 1280) (i32.const {r_bad_len}))))
                    )
                    (call $pack (i32.const 1024) (i32.const {r_ok_len}))
                )
            )
            "#,
            m_esc = wat_escape(manifest),
            m_len = manifest.len(),
            r_ok_esc = wat_escape(reply_ok),
            r_ok_len = reply_ok.len(),
            r_bad_esc = wat_escape(reply_bad),
            r_bad_len = reply_bad.len(),
            init_esc = wat_escape(init_req),
            init_len = init_req.len(),
            count_esc = wat_escape(count_req),
            count_len = count_req.len(),
        );
        let wasm = wat::parse_str(&src).unwrap();
        plugins.load_bytes("badresp.wasm", &wasm, &host).unwrap();

        let connected = Event::Connected {
            player: json!({"name": "Notch"}),
            server: "lobby".into(),
            previous: None,
        };
        let disconnect = Event::Disconnect {
            player: json!({"name": "Notch"}),
        };

        assert_eq!(
            plugins.dispatch(&connected, &host).reply.as_deref(),
            Some("ok")
        );
        assert_eq!(plugins.dispatch(&disconnect, &host), Response::default());
        assert_eq!(
            plugins.dispatch(&connected, &host).reply.as_deref(),
            Some("ok")
        );

        let recorded = host.recorded();
        let init_calls = recorded
            .iter()
            .filter(|(_, v)| v.get("op").and_then(Value::as_str) == Some("init"))
            .count();
        let counts: Vec<_> = recorded
            .iter()
            .filter(|(_, v)| v.get("op").and_then(Value::as_str) == Some("count"))
            .map(|(_, v)| v["n"].as_i64().unwrap())
            .collect();
        // No re-instantiation occurred: init was only called once, and memory kept counting.
        assert_eq!(init_calls, 1);
        assert_eq!(counts, vec![1, 2, 3]);

        // Five consecutive invalid JSON failures still disable the plugin without re-instantiating.
        for _ in 0..5 {
            assert_eq!(plugins.dispatch(&disconnect, &host), Response::default());
        }
        assert!(!plugins.plugins[0].is_enabled());
        let init_calls_after = host
            .recorded()
            .into_iter()
            .filter(|(_, v)| v.get("op").and_then(Value::as_str) == Some("init"))
            .count();
        assert_eq!(init_calls_after, 1);
    }

    #[test]
    fn trap_recovery_disables_plugin_when_reinit_changes_name() {
        let host = FakeHost::with_reply(json!({
            "abi": 1,
            "name": "stable",
            "version": "1.0",
            "events": ["disconnect"]
        }));
        let mut plugins = Plugins::none();

        let req = r#"{"op":"manifest"}"#;
        let src = format!(
            r#"
            (module
                (import "sweep" "host_call" (func $host_call (param i32 i32) (result i64)))
                (memory (export "memory") 1)
                (global $heap (mut i32) (i32.const 4096))
                (data (i32.const 16) "{req_esc}")
                (func (export "sweep_alloc") (param $len i32) (result i32)
                    (local $ptr i32)
                    (local.set $ptr (global.get $heap))
                    (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                    (local.get $ptr)
                )
                (func (export "sweep_init") (result i64)
                    (call $host_call (i32.const 16) (i32.const {req_len}))
                )
                (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                    (unreachable)
                )
            )
            "#,
            req_esc = wat_escape(req),
            req_len = req.len(),
        );
        let wasm = wat::parse_str(&src).unwrap();
        plugins.load_bytes("mutable.wasm", &wasm, &host).unwrap();
        assert!(plugins.plugins[0].is_enabled());

        // Change manifest name returned on re-init after trap.
        *host.reply.lock().unwrap() = json!({
            "abi": 1,
            "name": "changed",
            "version": "1.0",
            "events": ["disconnect"]
        });

        let _ = plugins.dispatch(
            &Event::Disconnect {
                player: json!({"name": "Notch"}),
            },
            &host,
        );
        assert!(!plugins.plugins[0].is_enabled());
    }

    #[test]
    fn http_manifest_allowlist_and_event_dispatch_to() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();

        for bad in [
            "",
            "example.com/path",
            "example.com:8080",
            "bad host",
            r"a\tb",
        ] {
            let manifest =
                format!(r#"{{"abi":1,"name":"badhttp","version":"1.0","http":["{bad}"]}}"#);
            let wasm = simple_plugin_wat(&manifest, None);
            assert!(
                plugins.load_bytes("bad.wasm", &wasm, &host).is_err(),
                "expected invalid http host `{bad}` to fail"
            );
        }

        let p_a = echo_event_wat(
            r#"{"abi":1,"name":"alpha","version":"1.0","events":["http_response"],"http":["Example.COM","127.0.0.1"]}"#,
        );
        let p_b =
            echo_event_wat(r#"{"abi":1,"name":"beta","version":"1.0","events":["http_response"]}"#);
        plugins.load_bytes("01_alpha.wasm", &p_a, &host).unwrap();
        plugins.load_bytes("02_beta.wasm", &p_b, &host).unwrap();

        assert!(plugins.http_allowed("alpha", "example.com"));
        assert!(plugins.http_allowed("alpha", "EXAMPLE.COM"));
        assert!(plugins.http_allowed("alpha", "127.0.0.1"));
        assert!(!plugins.http_allowed("alpha", "other.com"));
        assert!(!plugins.http_allowed("beta", "example.com"));
        assert!(!plugins.http_allowed("missing", "example.com"));

        let ev = Event::HttpResponse {
            id: 7,
            status: 200,
            body: "ok".into(),
            error: None,
        };
        assert_eq!(
            serde_json::to_value(&ev).unwrap(),
            json!({
                "event": "http_response",
                "id": 7,
                "status": 200,
                "body": "ok",
                "error": null,
            })
        );

        // dispatch() must never broadcast HttpResponse.
        let _ = plugins.dispatch(&ev, &host);
        assert!(host.recorded().is_empty());

        // dispatch_to delivers only to the named plugin.
        let _ = plugins.dispatch_to("alpha", &ev, &host);
        let recorded = host.recorded();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "alpha");
        assert_eq!(recorded[0].1, serde_json::to_value(&ev).unwrap());
    }

    #[test]
    fn dispatch_login_collects_holds_and_ignores_hold_when_denied() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();

        let p1 = simple_plugin_wat(
            r#"{"abi":1,"name":"first","version":"1.0","events":["login"]}"#,
            Some(r#"{"hold":1500}"#),
        );
        let p2 = simple_plugin_wat(
            r#"{"abi":1,"name":"second","version":"1.0","events":["login"]}"#,
            Some(r#"{"hold":3000}"#),
        );
        let p3 = simple_plugin_wat(
            r#"{"abi":1,"name":"third","version":"1.0","events":["login"]}"#,
            Some(r#"{"deny":"nope","hold":999}"#),
        );
        plugins.load_bytes("01.wasm", &p1, &host).unwrap();
        plugins.load_bytes("02.wasm", &p2, &host).unwrap();
        plugins.load_bytes("03.wasm", &p3, &host).unwrap();

        let ev = Event::Login {
            player: json!({"name": "Notch"}),
        };
        let (resp, holds) = plugins.dispatch_login(&ev, &host);
        assert_eq!(resp.deny.as_deref(), Some("nope"));
        assert_eq!(
            holds,
            vec![("first".to_string(), 1500), ("second".to_string(), 3000)]
        );
    }

    #[test]
    fn dispatch_to_routes_gui_events_only_to_owning_plugin() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();
        let p_a = echo_event_wat(
            r#"{"abi":1,"name":"alpha","version":"1.4","events":["gui_click","gui_close"]}"#,
        );
        let p_b = echo_event_wat(
            r#"{"abi":1,"name":"beta","version":"1.4","events":["gui_click","gui_close"]}"#,
        );
        plugins.load_bytes("01_alpha.wasm", &p_a, &host).unwrap();
        plugins.load_bytes("02_beta.wasm", &p_b, &host).unwrap();

        let click_ev = Event::GuiClick {
            player: json!({"name": "Steve"}),
            id: "shop".into(),
            slot: 10,
            click: "left".into(),
            key: None,
        };
        let close_ev = Event::GuiClose {
            player: json!({"name": "Steve"}),
            id: "shop".into(),
            reason: "player".into(),
        };

        // dispatch() must never broadcast GuiClick or GuiClose.
        let _ = plugins.dispatch(&click_ev, &host);
        let _ = plugins.dispatch(&close_ev, &host);
        assert!(host.recorded().is_empty());

        let _ = plugins.dispatch_to("alpha", &click_ev, &host);
        let _ = plugins.dispatch_to("alpha", &close_ev, &host);
        let recorded = host.recorded();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].0, "alpha");
        assert_eq!(recorded[0].1, serde_json::to_value(&click_ev).unwrap());
        assert_eq!(recorded[1].0, "alpha");
        assert_eq!(recorded[1].1, serde_json::to_value(&close_ev).unwrap());
    }

    #[test]
    fn npc_click_event_routes_only_to_owner_and_never_broadcasts() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();
        let p_a =
            echo_event_wat(r#"{"abi":1,"name":"alpha","version":"1.6","events":["npc_click"]}"#);
        let p_b =
            echo_event_wat(r#"{"abi":1,"name":"beta","version":"1.6","events":["npc_click"]}"#);
        plugins.load_bytes("01_alpha.wasm", &p_a, &host).unwrap();
        plugins.load_bytes("02_beta.wasm", &p_b, &host).unwrap();

        let click_ev = Event::NpcClick {
            player: json!({"name": "Steve"}),
            id: "guide".into(),
            click: "left".into(),
            sneaking: true,
        };

        // dispatch() must never broadcast NpcClick.
        let _ = plugins.dispatch(&click_ev, &host);
        assert!(host.recorded().is_empty());

        let _ = plugins.dispatch_to("alpha", &click_ev, &host);
        let recorded = host.recorded();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "alpha");
        assert_eq!(recorded[0].1, serde_json::to_value(&click_ev).unwrap());
    }

    #[test]
    fn snapshot_load_reload_unload_preserves_order_and_unchanged_instances() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();

        let p_c = simple_plugin_wat(
            r#"{"abi":1,"name":"charlie","version":"1.0","events":["choose_server"]}"#,
            Some(r#"{"server":"c_srv"}"#),
        );
        let p_a = simple_plugin_wat(
            r#"{"abi":1,"name":"alpha","version":"1.0","events":["choose_server"],"commands":[{"name":"cmda"}]}"#,
            Some(r#"{"server":"a_srv"}"#),
        );
        let p_b = simple_plugin_wat(
            r#"{"abi":1,"name":"beta","version":"1.0","events":["choose_server"]}"#,
            Some(r#"{"server":"b_srv"}"#),
        );

        // Load out of alphabetical order -> still sorted by file_name.
        plugins.load_bytes("03_c.wasm", &p_c, &host).unwrap();
        plugins.load_bytes("01_a.wasm", &p_a, &host).unwrap();
        let prep_b = plugins
            .prepare_load("02_b.wasm", &p_b, None, &host)
            .unwrap();
        let plugins = plugins.with_loaded(prep_b).unwrap();

        assert_eq!(
            plugins
                .info()
                .into_iter()
                .map(|i| (i.name, i.file))
                .collect::<Vec<_>>(),
            vec![
                ("alpha".into(), "01_a.wasm".into()),
                ("beta".into(), "02_b.wasm".into()),
                ("charlie".into(), "03_c.wasm".into()),
            ]
        );
        // First plugin in file-name order ("01_a.wasm") wins.
        let ev = Event::ChooseServer {
            player: json!({"name": "Notch"}),
            server: "lobby".into(),
        };
        assert_eq!(
            plugins.dispatch(&ev, &host).server.as_deref(),
            Some("a_srv")
        );

        // Reload alpha with v2 keeping its own name and command, keeping unchanged instances.
        let p_a2 = simple_plugin_wat(
            r#"{"abi":1,"name":"alpha","version":"2.0","events":["choose_server"],"commands":[{"name":"cmda"}]}"#,
            Some(r#"{"server":"a2_srv"}"#),
        );
        let prep_a2 = plugins.prepare_reload("alpha", &p_a2, None, &host).unwrap();
        let old_id_a = plugins.instance_id("alpha").unwrap();
        let old_id_b = plugins.instance_id("beta").unwrap();
        let reloaded = plugins.with_reloaded("alpha", prep_a2).unwrap();
        assert_ne!(reloaded.instance_id("alpha").unwrap(), old_id_a);
        assert_eq!(reloaded.instance_id("beta").unwrap(), old_id_b);
        assert_eq!(
            reloaded.dispatch(&ev, &host).server.as_deref(),
            Some("a2_srv")
        );

        // Reloading with a name that clashes with another loaded plugin fails.
        let p_clash = simple_plugin_wat(
            r#"{"abi":1,"name":"beta","version":"9.9","events":["choose_server"]}"#,
            None,
        );
        assert!(
            reloaded
                .prepare_reload("alpha", &p_clash, None, &host)
                .is_err()
        );

        // Unload alpha -> beta (02_b.wasm) is now first.
        let unloaded = reloaded.without_plugin("alpha").unwrap();
        assert_eq!(
            unloaded.dispatch(&ev, &host).server.as_deref(),
            Some("b_srv")
        );
        assert!(unloaded.without_plugin("alpha").is_err());
    }

    #[test]
    fn enable_event_dispatches_in_order_and_respects_subscription() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();

        let p_b = echo_event_wat(r#"{"abi":1,"name":"beta","version":"1.0","events":["enable"]}"#);
        let p_a = echo_event_wat(r#"{"abi":1,"name":"alpha","version":"1.0","events":["enable"]}"#);
        let p_c =
            echo_event_wat(r#"{"abi":1,"name":"gamma","version":"1.0","events":["connected"]}"#);

        plugins.load_bytes("02_b.wasm", &p_b, &host).unwrap();
        plugins.load_bytes("01_a.wasm", &p_a, &host).unwrap();
        plugins.load_bytes("03_c.wasm", &p_c, &host).unwrap();

        let _ = plugins.dispatch(
            &Event::Enable {
                reason: EnableReason::Startup,
            },
            &host,
        );
        assert_eq!(
            host.recorded(),
            vec![
                (
                    "alpha".to_string(),
                    json!({"event": "enable", "reason": "startup"}),
                ),
                (
                    "beta".to_string(),
                    json!({"event": "enable", "reason": "startup"}),
                ),
            ]
        );

        host.calls.lock().unwrap().clear();
        let _ = plugins.dispatch_to(
            "beta",
            &Event::Enable {
                reason: EnableReason::Reload,
            },
            &host,
        );
        let _ = plugins.dispatch_to(
            "gamma",
            &Event::Enable {
                reason: EnableReason::Load,
            },
            &host,
        );
        assert_eq!(
            host.recorded(),
            vec![(
                "beta".to_string(),
                json!({"event": "enable", "reason": "reload"}),
            )]
        );
    }

    #[test]
    fn restart_command_is_reserved() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();
        let manifest = r#"{"abi":1,"name":"res","version":"1.0","events":["command"],"commands":[{"name":"restart","description":"override"},{"name":"mycmd","description":"ok"}]}"#;
        let wasm = simple_plugin_wat(manifest, None);
        plugins.load_bytes("res.wasm", &wasm, &host).unwrap();
        let names: Vec<String> = plugins.commands().into_iter().map(|c| c.name).collect();
        assert_eq!(names, vec!["mycmd"]);
    }

    #[test]
    fn plugin_failure_callback_invoked_on_trap() {
        struct CountingHost {
            failures: std::sync::Mutex<Vec<String>>,
        }
        impl Host for CountingHost {
            fn call(&self, _plugin: &str, _request: &Value) -> Value {
                Value::Null
            }
            fn on_plugin_failure(&self, plugin: &str) {
                self.failures.lock().unwrap().push(plugin.to_string());
            }
        }

        let host = CountingHost {
            failures: std::sync::Mutex::new(Vec::new()),
        };
        let mut plugins = Plugins::none();
        let manifest = r#"{"abi":1,"name":"crasher","version":"1.0","events":["login"]}"#;
        let m_len = manifest.len();
        let m_esc = wat_escape(manifest);
        let src = format!(
            r#"
            (module
                (memory (export "memory") 1)
                (global $heap (mut i32) (i32.const 4096))
                (data (i32.const 16) "{m_esc}")
                (func $pack (param $ptr i32) (param $len i32) (result i64)
                    (i64.or
                        (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
                        (i64.extend_i32_u (local.get $len))
                    )
                )
                (func (export "sweep_alloc") (param $len i32) (result i32)
                    (local $ptr i32)
                    (local.set $ptr (global.get $heap))
                    (global.set $heap (i32.add (local.get $ptr) (local.get $len)))
                    (local.get $ptr)
                )
                (func (export "sweep_init") (result i64)
                    (call $pack (i32.const 16) (i32.const {m_len}))
                )
                (func (export "sweep_event") (param i32 i32) (result i64)
                    unreachable
                )
            )
            "#
        );
        let wasm = wat::parse_str(&src).unwrap();
        plugins.load_bytes("crasher.wasm", &wasm, &host).unwrap();

        let _ = plugins.dispatch(
            &Event::Login {
                player: json!({"name": "Steve"}),
            },
            &host,
        );
        assert_eq!(host.failures.lock().unwrap().as_slice(), ["crasher"]);
    }

    #[test]
    fn api_1_8_events_serialize_and_dispatch() {
        assert_eq!(API_VERSION, "1.10");
        let host = FakeHost::default();
        let mut plugins = Plugins::none();
        let sub = echo_event_wat(
            r#"{"abi":1,"name":"sub","version":"1.0","events":["disable","server_status","player_command"]}"#,
        );
        let unsub =
            echo_event_wat(r#"{"abi":1,"name":"unsub","version":"1.0","events":["login"]}"#);
        plugins.load_bytes("a.wasm", &sub, &host).unwrap();
        plugins.load_bytes("b.wasm", &unsub, &host).unwrap();

        let _ = plugins.dispatch_to(
            "sub",
            &Event::Disable {
                reason: DisableReason::Unload,
            },
            &host,
        );
        let _ = plugins.dispatch(
            &Event::Disable {
                reason: DisableReason::Shutdown,
            },
            &host,
        );
        let _ = plugins.dispatch(
            &Event::ServerStatus {
                server: "survival".into(),
                online: false,
                players: 0,
            },
            &host,
        );
        let _ = plugins.dispatch(
            &Event::PlayerCommand {
                player: json!({"name": "Alex"}),
                command: "gamemode".into(),
                args: vec!["creative".into()],
            },
            &host,
        );

        assert_eq!(
            host.recorded(),
            vec![
                (
                    "sub".to_string(),
                    json!({"event": "disable", "reason": "unload"}),
                ),
                (
                    "sub".to_string(),
                    json!({"event": "disable", "reason": "shutdown"}),
                ),
                (
                    "sub".to_string(),
                    json!({"event": "server_status", "server": "survival", "online": false, "players": 0}),
                ),
                (
                    "sub".to_string(),
                    json!({"event": "player_command", "player": {"name": "Alex"}, "command": "gamemode", "args": ["creative"]}),
                ),
            ]
        );
    }

    #[test]
    fn api_1_10_vanish_event_serializes_and_dispatches() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();
        let sub = echo_event_wat(r#"{"abi":1,"name":"vsub","version":"1.0","events":["vanish"]}"#);
        plugins.load_bytes("v.wasm", &sub, &host).unwrap();
        let _ = plugins.dispatch(
            &Event::Vanish {
                player: json!({"name": "Notch", "vanished": true}),
                vanished: true,
            },
            &host,
        );
        assert_eq!(
            host.recorded(),
            vec![(
                "vsub".to_string(),
                json!({"event": "vanish", "player": {"name": "Notch", "vanished": true}, "vanished": true}),
            )]
        );
    }

    #[test]
    fn api_1_8_command_aliases_collision_and_reserved_checks() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();

        let p1 = simple_plugin_wat(
            r#"{"abi":1,"name":"one","version":"1.0","events":["command"],"commands":[{"name":"hub","description":"Go to hub","aliases":["h","server","h","bad alias","lobby"]}]}"#,
            Some(r#"{"reply":"ok"}"#),
        );
        let p2 = simple_plugin_wat(
            r#"{"abi":1,"name":"two","version":"1.0","events":["command"],"commands":[{"name":"lobby","description":"clashes with p1 alias"},{"name":"spawn","description":"ok","aliases":["h","s"]}]}"#,
            Some(r#"{"reply":"ok2"}"#),
        );
        plugins.load_bytes("a.wasm", &p1, &host).unwrap();
        plugins.load_bytes("b.wasm", &p2, &host).unwrap();

        let cmds = plugins.commands();
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0].name, "hub");
        assert_eq!(cmds[0].aliases, vec!["h", "lobby"]);
        assert!(cmds[0].matches("HUB"));
        assert!(cmds[0].matches("H"));
        assert!(cmds[0].matches("lobby"));
        assert!(!cmds[0].matches("server"));

        assert_eq!(cmds[1].name, "spawn");
        assert_eq!(cmds[1].aliases, vec!["s"]);
    }

    #[test]
    fn api_1_8_permissions_capability_defaults_false() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();
        let with_perm = simple_plugin_wat(
            r#"{"abi":1,"name":"p_yes","version":"1.0","permissions":true}"#,
            None,
        );
        let without_perm = simple_plugin_wat(r#"{"abi":1,"name":"p_no","version":"1.0"}"#, None);
        plugins.load_bytes("a.wasm", &with_perm, &host).unwrap();
        plugins.load_bytes("b.wasm", &without_perm, &host).unwrap();

        assert!(plugins.permissions_allowed("p_yes"));
        assert!(!plugins.permissions_allowed("p_no"));
        assert!(!plugins.permissions_allowed("missing"));
    }

    #[test]
    fn api_1_9_anticheat_flag_event_and_reserved_commands() {
        let host = FakeHost::default();
        let mut plugins = Plugins::none();
        let sub = echo_event_wat(
            r#"{"abi":1,"name":"ac_sub","version":"1.0","events":["anticheat_flag"],"commands":[{"name":"ac","description":"clashes"},{"name":"anticheat","description":"clashes"},{"name":"myac","description":"ok"}]}"#,
        );
        plugins.load_bytes("a.wasm", &sub, &host).unwrap();

        let cmds = plugins.commands();
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].name, "myac");

        let _ = plugins.dispatch(
            &Event::AnticheatFlag {
                player: json!({"name": "Cheater"}),
                check: "speed".into(),
                vl: 4,
                detail: "horiz=1.5".into(),
                server: "lobby".into(),
            },
            &host,
        );
        assert_eq!(
            host.recorded(),
            vec![(
                "ac_sub".to_string(),
                json!({
                    "event": "anticheat_flag",
                    "player": {"name": "Cheater"},
                    "check": "speed",
                    "vl": 4,
                    "detail": "horiz=1.5",
                    "server": "lobby"
                }),
            )]
        );
    }
}
