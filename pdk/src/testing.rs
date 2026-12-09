//! Native unit-testing harness for Sweep Rust plugins.
//!
//! Available on non-`wasm32` targets so plugin authors can run `cargo test` against full
//! [`Plugin::on_event`](crate::Plugin::on_event) flows without a live Sweep proxy.
//!
//! # Example
//!
//! ```
//! use sweep_pdk::testing::{MockHost, test_player};
//! use sweep_pdk::{Event, EventKind, Manifest, Plugin, Response};
//!
//! struct Greeter;
//!
//! impl Plugin for Greeter {
//!     fn manifest() -> Manifest {
//!         Manifest::new("greeter", "0.1.0").event(EventKind::Connected)
//!     }
//!
//!     fn on_event(event: Event) -> Option<Response> {
//!         if let Event::Connected { player, previous: None, .. } = event {
//!             let _ = sweep_pdk::message(&player.name, "&aWelcome!");
//!         }
//!         None
//!     }
//! }
//!
//! let mut host = MockHost::new().with_player(test_player("Notch"));
//! let resp = host.dispatch::<Greeter>(Event::Connected {
//!     player: test_player("Notch"),
//!     server: "lobby".into(),
//!     previous: None,
//! });
//! assert!(resp.is_none());
//! assert_eq!(
//!     host.messages(),
//!     vec![("Notch".to_owned(), "&aWelcome!".to_owned())]
//! );
//! ```

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::Plugin;
use crate::abi::{Error, LogLevel};
use crate::host::ProxyInfo;
use crate::types::{Event, Manifest, Player, Response, ServerInfo};

type CustomHandler = Box<dyn FnMut(&Value) -> Option<Value>>;

thread_local! {
    static ACTIVE_HOST: RefCell<Option<MockHost>> = const { RefCell::new(None) };
}

/// Dispatches a `host_call` on non-`wasm32` targets to the active thread-local [`MockHost`].
///
/// Panics if no [`MockHost`] is active on the current thread.
pub(crate) fn dispatch_host_call(request: &Value) -> Result<Value, Error> {
    ACTIVE_HOST.with(|cell| {
        let mut slot = cell.borrow_mut();
        let host = slot.as_mut().expect(
            "sweep::host_call is only available on wasm32 targets or inside sweep_pdk::testing::MockHost::run",
        );
        Ok(host.handle_call(request))
    })
}

/// Records a `sweep.log` call on non-`wasm32` targets if a [`MockHost`] is active.
///
/// When no [`MockHost`] is active, this is a no-op so non-mock unit tests can still
/// exercise error paths cleanly.
pub(crate) fn record_log(level: LogLevel, message: &str) {
    ACTIVE_HOST.with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut()
            && let Some(host) = slot.as_mut()
        {
            host.logs.push((level, message.to_owned()));
        }
    });
}

/// In-memory mock of the Sweep plugin host for native `cargo test` unit tests.
///
/// Use [`MockHost::run`] or [`MockHost::dispatch`] to activate the mock host on the current
/// thread while executing plugin code. Each thread has its own active mock host, so tests
/// running in parallel under `cargo test` do not interfere with each other.
pub struct MockHost {
    players: Vec<Player>,
    servers: Vec<ServerInfo>,
    permissions: BTreeSet<(String, String)>,
    user_groups: BTreeSet<(String, String)>,
    data: BTreeMap<String, Value>,
    config: Option<Value>,
    proxy_info: Option<ProxyInfo>,
    time_ms: u64,
    http_next_id: u64,
    console_outputs: BTreeMap<String, Vec<String>>,
    custom_handler: Option<CustomHandler>,
    host_calls: Vec<Value>,
    logs: Vec<(LogLevel, String)>,
}

impl Default for MockHost {
    fn default() -> Self {
        Self::new()
    }
}

impl MockHost {
    /// Creates an empty [`MockHost`] with sensible defaults.
    pub fn new() -> Self {
        Self {
            players: Vec::new(),
            servers: Vec::new(),
            permissions: BTreeSet::new(),
            user_groups: BTreeSet::new(),
            data: BTreeMap::new(),
            config: None,
            proxy_info: None,
            time_ms: 1_700_000_000_000,
            http_next_id: 0,
            console_outputs: BTreeMap::new(),
            custom_handler: None,
            host_calls: Vec::new(),
            logs: Vec::new(),
        }
    }

    /// Registers an online player returned by `players()` and `player()`.
    pub fn with_player(mut self, player: Player) -> Self {
        self.players.push(player);
        self
    }

    /// Registers multiple online players.
    pub fn with_players(mut self, players: impl IntoIterator<Item = Player>) -> Self {
        self.players.extend(players);
        self
    }

    /// Registers a backend server returned by `servers()`.
    pub fn with_server(mut self, server: ServerInfo) -> Self {
        self.servers.push(server);
        self
    }

    /// Registers multiple backend servers.
    pub fn with_servers(mut self, servers: impl IntoIterator<Item = ServerInfo>) -> Self {
        self.servers.extend(servers);
        self
    }

    /// Grants `permission` to `player` (matched by name case-insensitively or UUID).
    ///
    /// Granting `"*"` matches any permission check for that player.
    pub fn with_permission(
        mut self,
        player: impl Into<String>,
        permission: impl Into<String>,
    ) -> Self {
        self.permissions
            .insert((player.into().to_ascii_lowercase(), permission.into()));
        self
    }

    /// Seeds a key/value entry in the plugin's persistent data store (`data_get` / `data_set`).
    pub fn with_data(mut self, key: impl Into<String>, value: Value) -> Self {
        if value.is_null() {
            self.data.remove(&key.into());
        } else {
            self.data.insert(key.into(), value);
        }
        self
    }

    /// Seeds a serializable value in the plugin's persistent data store.
    pub fn with_data_serialized<T: Serialize>(self, key: impl Into<String>, value: &T) -> Self {
        let json_val = serde_json::to_value(value).expect("serialize mock data value");
        self.with_data(key, json_val)
    }

    /// Sets the JSON object returned by `config(...)`.
    pub fn with_config(mut self, config: Value) -> Self {
        self.config = Some(config);
        self
    }

    /// Sets the [`ProxyInfo`] returned by `proxy_info()`.
    pub fn with_proxy_info(mut self, info: ProxyInfo) -> Self {
        self.proxy_info = Some(info);
        self
    }

    /// Sets the Unix timestamp in milliseconds returned by `time_ms()`.
    pub fn with_time_ms(mut self, unix_ms: u64) -> Self {
        self.time_ms = unix_ms;
        self
    }

    /// Sets the output lines returned by `console(command)`.
    pub fn with_console_output<I, S>(mut self, command: impl Into<String>, lines: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.console_outputs
            .insert(command.into(), lines.into_iter().map(Into::into).collect());
        self
    }

    /// Installs a custom interceptor invoked for every `host_call` before the built-in mock.
    ///
    /// Return `Some(value)` to override the response (including `json!({ "error": "..." })`),
    /// or `None` to fall back to the built-in mock behavior.
    pub fn with_handler<F>(mut self, handler: F) -> Self
    where
        F: FnMut(&Value) -> Option<Value> + 'static,
    {
        self.custom_handler = Some(Box::new(handler));
        self
    }

    /// Runs `f` with this [`MockHost`] active on the current thread.
    ///
    /// Restores the previous thread-local state even if `f` panics.
    pub fn run<F, R>(&mut self, f: F) -> R
    where
        F: FnOnce() -> R,
    {
        struct RestoreGuard<'a> {
            target: &'a mut MockHost,
            previous: Option<MockHost>,
        }

        impl Drop for RestoreGuard<'_> {
            fn drop(&mut self) {
                ACTIVE_HOST.with(|cell| {
                    let mut slot = cell.borrow_mut();
                    if let Some(current) = slot.take() {
                        *self.target = current;
                    }
                    *slot = self.previous.take();
                });
            }
        }

        let moved = std::mem::take(self);
        let previous = ACTIVE_HOST.with(|cell| cell.borrow_mut().replace(moved));
        let _guard = RestoreGuard {
            target: self,
            previous,
        };
        f()
    }

    /// Calls `P::manifest()` with this [`MockHost`] active on the current thread.
    pub fn manifest<P: Plugin>(&mut self) -> Manifest {
        self.run(P::manifest)
    }

    /// Calls `P::on_event(event)` with this [`MockHost`] active on the current thread.
    pub fn dispatch<P: Plugin>(&mut self, event: Event) -> Option<Response> {
        self.run(|| P::on_event(event))
    }

    /// Returns every raw JSON request passed to `host_call`.
    pub fn host_calls(&self) -> &[Value] {
        &self.host_calls
    }

    /// Returns every raw JSON request whose `"op"` field matches `op`.
    pub fn calls_for(&self, op: &str) -> Vec<&Value> {
        self.host_calls
            .iter()
            .filter(|req| req.get("op").and_then(Value::as_str) == Some(op))
            .collect()
    }

    /// Returns every `(LogLevel, message)` recorded via `sweep.log` / `info!` / `warn!` / etc.
    pub fn logs(&self) -> &[(LogLevel, String)] {
        &self.logs
    }

    /// Returns all `(player, text)` pairs sent via the `"message"` op.
    pub fn messages(&self) -> Vec<(String, String)> {
        self.calls_for("message")
            .into_iter()
            .filter_map(|req| {
                let player = req.get("player")?.as_str()?.to_owned();
                let text = req.get("text")?.as_str()?.to_owned();
                Some((player, text))
            })
            .collect()
    }

    /// Returns all `(player, server)` pairs sent via the `"send"` op.
    pub fn sent_servers(&self) -> Vec<(String, String)> {
        self.calls_for("send")
            .into_iter()
            .filter_map(|req| {
                let player = req.get("player")?.as_str()?.to_owned();
                let server = req.get("server")?.as_str()?.to_owned();
                Some((player, server))
            })
            .collect()
    }

    /// Returns all `(player, reason)` pairs sent via the `"kick"` op.
    pub fn kicks(&self) -> Vec<(String, String)> {
        self.calls_for("kick")
            .into_iter()
            .filter_map(|req| {
                let player = req.get("player")?.as_str()?.to_owned();
                let reason = req.get("reason")?.as_str()?.to_owned();
                Some((player, reason))
            })
            .collect()
    }

    /// Returns the current persistent data store map.
    pub fn data(&self) -> &BTreeMap<String, Value> {
        &self.data
    }

    /// Reads and deserializes `key` from the mock data store, returning `None` if absent.
    pub fn data_value<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        self.data
            .get(key)
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
    }

    /// Returns the current list of mocked players.
    pub fn players(&self) -> &[Player] {
        &self.players
    }

    /// Clears recorded `host_calls` and `logs` while preserving state (`players`, `data`, etc.).
    pub fn clear_recorded(&mut self) {
        self.host_calls.clear();
        self.logs.clear();
    }

    fn find_player_index(&self, name_or_uuid: &str) -> Option<usize> {
        self.players.iter().position(|p| {
            p.name.eq_ignore_ascii_case(name_or_uuid) || p.uuid.eq_ignore_ascii_case(name_or_uuid)
        })
    }

    fn player_has_permission(&self, name_or_uuid: &str, permission: &str) -> bool {
        let key_lower = name_or_uuid.to_ascii_lowercase();
        if self
            .permissions
            .contains(&(key_lower.clone(), permission.to_owned()))
            || self.permissions.contains(&(key_lower, "*".to_owned()))
        {
            return true;
        }
        if let Some(idx) = self.find_player_index(name_or_uuid) {
            let p = &self.players[idx];
            let by_name = p.name.to_ascii_lowercase();
            let by_uuid = p.uuid.to_ascii_lowercase();
            return self
                .permissions
                .contains(&(by_name.clone(), permission.to_owned()))
                || self.permissions.contains(&(by_name, "*".to_owned()))
                || self
                    .permissions
                    .contains(&(by_uuid.clone(), permission.to_owned()))
                || self.permissions.contains(&(by_uuid, "*".to_owned()));
        }
        false
    }

    fn player_online_or_unseeded(&self, name_or_uuid: &str) -> bool {
        self.players.is_empty() || self.find_player_index(name_or_uuid).is_some()
    }

    fn handle_call(&mut self, request: &Value) -> Value {
        self.host_calls.push(request.clone());

        if let Some(handler) = self.custom_handler.as_mut()
            && let Some(resp) = handler(request)
        {
            return resp;
        }

        let op = request.get("op").and_then(Value::as_str).unwrap_or("");
        match op {
            "players" => serde_json::to_value(&self.players).unwrap_or_else(|_| json!([])),
            "player" => {
                let target = request.get("name").and_then(Value::as_str).unwrap_or("");
                match self.find_player_index(target) {
                    Some(idx) => serde_json::to_value(&self.players[idx]).unwrap_or(Value::Null),
                    None => Value::Null,
                }
            }
            "servers" => serde_json::to_value(&self.servers).unwrap_or_else(|_| json!([])),
            "message" => {
                let target = request.get("player").and_then(Value::as_str).unwrap_or("");
                if target == "*" {
                    let server_filter = request.get("server").and_then(Value::as_str);
                    let perm_filter = request.get("permission").and_then(Value::as_str);
                    let sent = self
                        .players
                        .iter()
                        .filter(|p| server_filter.is_none_or(|s| p.server.as_deref() == Some(s)))
                        .filter(|p| {
                            perm_filter.is_none_or(|perm| self.player_has_permission(&p.name, perm))
                        })
                        .count();
                    json!({ "ok": true, "sent": sent })
                } else {
                    json!({ "ok": self.player_online_or_unseeded(target) })
                }
            }
            "send" => {
                let target = request.get("player").and_then(Value::as_str).unwrap_or("");
                let server = request.get("server").and_then(Value::as_str).unwrap_or("");
                if let Some(idx) = self.find_player_index(target) {
                    self.players[idx].server = Some(server.to_owned());
                    json!({ "ok": true })
                } else {
                    json!({ "ok": self.players.is_empty() })
                }
            }
            "kick" | "transfer" | "plugin_message" => {
                let target = request.get("player").and_then(Value::as_str).unwrap_or("");
                json!({ "ok": self.player_online_or_unseeded(target) })
            }
            "has_permission" => {
                let target = request.get("player").and_then(Value::as_str).unwrap_or("");
                let perm = request
                    .get("permission")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                Value::Bool(self.player_has_permission(target, perm))
            }
            "data_get" => {
                let key = request.get("key").and_then(Value::as_str).unwrap_or("");
                self.data.get(key).cloned().unwrap_or(Value::Null)
            }
            "data_set" => {
                let key = request.get("key").and_then(Value::as_str).unwrap_or("");
                let val = request.get("value").cloned().unwrap_or(Value::Null);
                if val.is_null() {
                    self.data.remove(key);
                } else {
                    self.data.insert(key.to_owned(), val);
                }
                json!({ "ok": true })
            }
            "data_keys" => {
                let prefix = request.get("prefix").and_then(Value::as_str);
                let keys: Vec<&String> = self
                    .data
                    .keys()
                    .filter(|k| prefix.is_none_or(|p| k.starts_with(p)))
                    .collect();
                json!(keys)
            }
            "perm_user_set" => {
                let target = request
                    .get("player")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let perm = request
                    .get("permission")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let value = request
                    .get("value")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if value {
                    self.permissions.insert((target, perm));
                } else {
                    self.permissions.remove(&(target, perm));
                }
                json!({ "ok": true })
            }
            "perm_user_unset" => {
                let target = request
                    .get("player")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let perm = request
                    .get("permission")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let removed = self.permissions.remove(&(target, perm));
                json!({ "ok": true, "removed": removed })
            }
            "perm_user_group_add" => {
                let target = request
                    .get("player")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let group = request
                    .get("group")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                self.user_groups.insert((target, group));
                json!({ "ok": true })
            }
            "perm_user_group_remove" => {
                let target = request
                    .get("player")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let group = request
                    .get("group")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let removed = self.user_groups.remove(&(target, group));
                json!({ "ok": true, "removed": removed })
            }
            "schedule" | "cancel" | "login_decision" | "hud_settings" | "tab_global"
            | "gui_open" | "gui_set" | "gui_close" | "npc_create" | "npc_update" | "npc_remove" => {
                json!({ "ok": true })
            }
            "console" => {
                let cmd = request.get("command").and_then(Value::as_str).unwrap_or("");
                let lines = self.console_outputs.get(cmd).cloned().unwrap_or_default();
                json!({ "lines": lines })
            }
            "proxy" => match &self.proxy_info {
                Some(info) => json!({
                    "online": info.online,
                    "max": info.max,
                    "version": info.version,
                }),
                None => json!({
                    "online": self.players.len(),
                    "max": 100,
                    "version": "0.0.0-mock",
                }),
            },
            "time" => json!({ "unix_ms": self.time_ms }),
            "config" => self.config.clone().unwrap_or_else(|| json!({})),
            "http" => {
                self.http_next_id += 1;
                json!({ "id": self.http_next_id })
            }
            "tab" | "bossbar" | "sidebar" | "nametag" | "title" | "actionbar" | "sound"
            | "stop_sound" => {
                let target = request.get("player").and_then(Value::as_str);
                let updated = match target {
                    Some("*") => self.players.len(),
                    Some(name) => usize::from(self.player_online_or_unseeded(name)),
                    None => request
                        .get("updates")
                        .and_then(Value::as_array)
                        .map_or(1, Vec::len),
                };
                json!({ "ok": true, "updated": updated })
            }
            "npc_list" => json!([]),
            "player_position" | "anticheat_info" => Value::Null,
            "is_vanished" => {
                let target = request.get("player").and_then(Value::as_str).unwrap_or("");
                let vanished = self
                    .players
                    .iter()
                    .find(|p| p.name.eq_ignore_ascii_case(target) || p.uuid == target)
                    .is_some_and(|p| p.vanished);
                Value::Bool(vanished)
            }
            "vanish" => {
                let target = request.get("player").and_then(Value::as_str).unwrap_or("");
                let vanished = request
                    .get("vanished")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if let Some(p) = self
                    .players
                    .iter_mut()
                    .find(|p| p.name.eq_ignore_ascii_case(target) || p.uuid == target)
                {
                    p.vanished = vanished;
                    json!({ "ok": true })
                } else {
                    json!({ "ok": false })
                }
            }
            "call" => json!({ "ok": true, "result": Value::Null }),
            "emit" => json!({ "ok": true, "delivered": 0 }),
            _ => json!({ "ok": true }),
        }
    }
}

/// Builds a [`Player`] fixture with sensible defaults for unit tests.
pub fn test_player(name: impl Into<String>) -> Player {
    let name = name.into();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let uuid = format!(
        "{:08x}-{:04x}-4{:03x}-8{:03x}-{:012x}",
        (hash >> 32) as u32,
        ((hash >> 16) & 0xffff) as u16,
        (hash & 0x0fff) as u16,
        ((hash >> 4) & 0x0fff) as u16,
        hash & 0xffff_ffff_ffff,
    );
    Player {
        uuid,
        name,
        ip: "127.0.0.1".to_owned(),
        server: Some("lobby".to_owned()),
        protocol: 774,
        ping: Some(20),
        group: "default".to_owned(),
        prefix: None,
        suffix: None,
        weight: 0,
        bedrock: None,
        vanished: false,
    }
}

/// Builds an online [`ServerInfo`] fixture with sensible defaults for unit tests.
pub fn test_server(name: impl Into<String>) -> ServerInfo {
    ServerInfo {
        name: name.into(),
        address: "127.0.0.1:25565".to_owned(),
        online: Some(true),
        players: 0,
        limbo: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{
        HttpRequest, MessageFilter, broadcast, config, console, data_delete, data_get, data_set,
        has_permission, http, kick, message, message_permission, message_server, message_with,
        player, players, proxy_info, schedule_every, send, servers, time_ms,
    };
    use crate::types::{Command, EventKind};

    struct DemoPlugin;

    impl Plugin for DemoPlugin {
        fn manifest() -> Manifest {
            Manifest::new("demo", "1.0.0")
                .events([EventKind::Connected, EventKind::Command, EventKind::Chat])
                .command(Command::new("hub").description("Return to lobby"))
                .command(Command::new("visits").permission("demo.visits"))
        }

        fn on_event(event: Event) -> Option<Response> {
            match event {
                Event::Connected {
                    player: p,
                    previous: None,
                    ..
                } => {
                    let count: u32 = data_get::<u32>("visits").ok().flatten().unwrap_or(0) + 1;
                    let _ = data_set("visits", count);
                    let _ = message(&p.name, &format!("&aWelcome, {}! Visit #{count}", p.name));
                    crate::log_info(&format!("greeted {}", p.name));
                    None
                }
                Event::Command {
                    player: Some(p),
                    command,
                    args,
                } if command == "hub" => {
                    if p.server.as_deref() == Some("lobby") {
                        return Some(Response::reply("&eYou are already in the lobby."));
                    }
                    let target = args.first().map(String::as_str).unwrap_or("lobby");
                    if send(&p.name, target).unwrap_or(false) {
                        Some(Response::reply(format!("&aSending you to {target}...")))
                    } else {
                        Some(Response::reply("&cCould not send you to the lobby."))
                    }
                }
                Event::Command {
                    player: Some(p),
                    command,
                    ..
                } if command == "visits" => {
                    if !has_permission(&p.name, "demo.visits").unwrap_or(false) {
                        return Some(Response::reply("&cNo permission."));
                    }
                    let count: u32 = data_get::<u32>("visits").ok().flatten().unwrap_or(0);
                    Some(Response::reply(format!("&bTotal visits: {count}")))
                }
                Event::Chat { message, .. } if message.contains("bad") => {
                    Some(Response::cancel_chat_with("&cWatch your language!"))
                }
                _ => None,
            }
        }
    }

    #[test]
    fn mock_host_runs_full_plugin_lifecycle() {
        let mut notch = test_player("Notch");
        notch.server = Some("survival".to_owned());

        let mut host = MockHost::new()
            .with_player(notch.clone())
            .with_server(test_server("lobby"))
            .with_server(test_server("survival"))
            .with_permission("Notch", "demo.visits");

        let manifest = host.manifest::<DemoPlugin>();
        assert_eq!(manifest.name, "demo");
        assert_eq!(manifest.commands.len(), 2);

        // 1. First join increments visit counter, sends welcome message, and logs info.
        let resp = host.dispatch::<DemoPlugin>(Event::Connected {
            player: notch.clone(),
            server: "survival".to_owned(),
            previous: None,
        });
        assert!(resp.is_none());
        assert_eq!(host.data_value::<u32>("visits"), Some(1));
        assert_eq!(
            host.messages(),
            vec![("Notch".to_owned(), "&aWelcome, Notch! Visit #1".to_owned())]
        );
        assert_eq!(host.logs(), &[(LogLevel::Info, "greeted Notch".to_owned())]);

        // 2. /hub sends player to lobby and updates mock player's server.
        host.clear_recorded();
        let hub_resp = host.dispatch::<DemoPlugin>(Event::Command {
            player: Some(notch.clone()),
            command: "hub".to_owned(),
            args: vec![],
        });
        assert_eq!(hub_resp, Some(Response::reply("&aSending you to lobby...")));
        assert_eq!(
            host.sent_servers(),
            vec![("Notch".to_owned(), "lobby".to_owned())]
        );
        assert_eq!(host.players()[0].server.as_deref(), Some("lobby"));

        // 3. /visits checks permission and reads persisted counter.
        let visits_resp = host.dispatch::<DemoPlugin>(Event::Command {
            player: Some(notch.clone()),
            command: "visits".to_owned(),
            args: vec![],
        });
        assert_eq!(visits_resp, Some(Response::reply("&bTotal visits: 1")));

        // 4. Unauthorized player is denied /visits.
        let alex = test_player("Alex");
        let denied = host.dispatch::<DemoPlugin>(Event::Command {
            player: Some(alex),
            command: "visits".to_owned(),
            args: vec![],
        });
        assert_eq!(denied, Some(Response::reply("&cNo permission.")));

        // 5. Chat filter cancels bad messages.
        let chat_resp = host.dispatch::<DemoPlugin>(Event::Chat {
            player: notch,
            message: "this is bad".to_owned(),
        });
        assert_eq!(
            chat_resp,
            Some(Response::cancel_chat_with("&cWatch your language!"))
        );
    }

    #[test]
    fn mock_host_built_in_ops_cover_queries_filters_and_state() {
        let mut p1 = test_player("Alice");
        p1.server = Some("lobby".to_owned());
        let mut p2 = test_player("Bob");
        p2.server = Some("survival".to_owned());

        let mut host = MockHost::new()
            .with_players([p1.clone(), p2.clone()])
            .with_servers([test_server("lobby"), test_server("survival")])
            .with_permission("Alice", "staff.chat")
            .with_permission("Bob", "*")
            .with_config(json!({ "motd": "Hello" }))
            .with_proxy_info(ProxyInfo {
                online: 2,
                max: 250,
                version: "0.4.0".to_owned(),
            })
            .with_time_ms(1_765_000_000_000)
            .with_console_output("glist", ["2 players online"]);

        host.run(|| {
            assert_eq!(players().unwrap().len(), 2);
            assert_eq!(player("alice").unwrap().unwrap().name, "Alice");
            assert_eq!(player(&p2.uuid).unwrap().unwrap().name, "Bob");
            assert!(player("Nobody").unwrap().is_none());
            assert_eq!(servers().unwrap().len(), 2);

            assert!(has_permission("Alice", "staff.chat").unwrap());
            assert!(!has_permission("Alice", "admin.ban").unwrap());
            assert!(has_permission("Bob", "anything.at.all").unwrap());

            assert!(message("Alice", "hi").unwrap());
            assert!(!message("Offline", "hi").unwrap());
            assert!(broadcast("all").unwrap());
            assert_eq!(message_server("lobby", "lobby only").unwrap(), 1);
            assert_eq!(message_permission("staff.chat", "staff only").unwrap(), 2);
            assert_eq!(
                message_with(
                    "combo",
                    &MessageFilter::new()
                        .server("survival")
                        .permission("staff.chat")
                )
                .unwrap(),
                1
            );

            assert!(kick("Alice", "bye").unwrap());
            assert!(!kick("Offline", "bye").unwrap());

            data_set("k", json!({ "n": 42 })).unwrap();
            assert_eq!(data_get::<Value>("k").unwrap(), Some(json!({ "n": 42 })));
            data_delete("k").unwrap();
            assert_eq!(data_get::<Value>("k").unwrap(), None);

            schedule_every("tick", 5).unwrap();
            assert_eq!(console("glist").unwrap(), vec!["2 players online"]);
            assert_eq!(proxy_info().unwrap().max, 250);
            assert_eq!(time_ms().unwrap(), 1_765_000_000_000);
            let cfg: Value = config("motd = \"default\"\n").unwrap();
            assert_eq!(cfg["motd"], "Hello");

            let id1 = http(&HttpRequest::get("https://example.com/a")).unwrap();
            let id2 = http(&HttpRequest::get("https://example.com/b")).unwrap();
            assert_eq!((id1, id2), (1, 2));
        });

        assert_eq!(host.kicks().len(), 2);
        assert_eq!(host.calls_for("http").len(), 2);
        assert!(host.data().is_empty());
    }

    #[test]
    fn mock_host_custom_handler_can_override_or_return_errors() {
        let mut host = MockHost::new().with_handler(|req| {
            if req.get("op").and_then(Value::as_str) == Some("http") {
                return Some(json!({ "error": "host not allowed" }));
            }
            None
        });

        host.run(|| {
            let err = http(&HttpRequest::get("https://blocked.example")).unwrap_err();
            assert!(matches!(err, Error::Host(msg) if msg == "host not allowed"));
            // Unhandled ops still fall back to built-in behavior.
            assert_eq!(time_ms().unwrap(), 1_700_000_000_000);
        });
    }

    #[test]
    fn mock_host_restores_state_after_panic() {
        let mut host = MockHost::new().with_player(test_player("Notch"));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            host.run(|| {
                let _ = message("Notch", "before panic");
                panic!("boom");
            });
        }));
        assert!(result.is_err());
        // Recorded calls prior to panic are preserved and thread-local is cleaned up.
        assert_eq!(
            host.messages(),
            vec![("Notch".to_owned(), "before panic".to_owned())]
        );
    }

    #[test]
    #[should_panic(expected = "MockHost::run")]
    fn host_call_outside_mock_host_panics() {
        let _ = players();
    }

    #[test]
    fn mock_host_supports_api_1_8_ops() {
        use crate::host::{
            TextComponent, broadcast_component, data_keys, message_component,
            message_component_with, perm_user_group_add, perm_user_group_remove, perm_user_set,
            perm_user_unset,
        };

        let mut host = MockHost::new()
            .with_player(test_player("Notch"))
            .with_data("user:a", json!(1))
            .with_data("user:b", json!(2))
            .with_data("cfg:x", json!(true));

        host.run(|| {
            assert_eq!(data_keys(None).unwrap(), vec!["cfg:x", "user:a", "user:b"]);
            assert_eq!(data_keys(Some("user:")).unwrap(), vec!["user:a", "user:b"]);

            let comp = TextComponent::text("Click me")
                .color("#00FFAA")
                .run_command("/hub");
            assert!(message_component("Notch", &comp).unwrap());
            assert!(broadcast_component(&comp).unwrap());
            assert_eq!(
                message_component_with(&comp, &MessageFilter::new().server("lobby")).unwrap(),
                1
            );

            assert!(!has_permission("Notch", "vip.fly").unwrap());
            perm_user_set("Notch", "vip.fly", true, None, Some(60)).unwrap();
            assert!(has_permission("Notch", "vip.fly").unwrap());
            assert!(perm_user_unset("Notch", "vip.fly", None).unwrap());
            assert!(!perm_user_unset("Notch", "vip.fly", None).unwrap());
            assert!(!has_permission("Notch", "vip.fly").unwrap());

            perm_user_group_add("Notch", "vip", None, None).unwrap();
            assert!(perm_user_group_remove("Notch", "vip", None).unwrap());
            assert!(!perm_user_group_remove("Notch", "vip", None).unwrap());
        });
    }
}
