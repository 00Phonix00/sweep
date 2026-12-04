//! A player's connection: handshake, status, login, then relaying between the client
//! and its current backend, with server switching via the configuration phase.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use rand::{Rng, RngCore};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use uuid::Uuid;

use crate::admin;
use crate::auth::{self, KeyPair, Profile};
use crate::backend::{self, Player};
use crate::balance;
use crate::bungeecord;
use crate::codec::{Conn, PacketReader, PacketWriter};
use crate::commands;
use crate::component::Text;
use crate::config::Config;
use crate::console;
use crate::limits::Limiter;
use crate::messages;
use crate::metrics::{Metrics, Snapshot, SwitchKind};
use crate::packets::{self, PlayPackets};
use crate::perms::Permissions;
use crate::ping;
use crate::plugins::{Event, Host, MessageSide, Plugins};
use crate::protocol::{Packet, Reader, Writer};
use crate::proxy_protocol;
use crate::seamless::{self as swap, EntityMap, LayoutTable, WorldTracker};
use crate::versions::{self, Ids, p};
use crate::world::Leftovers;

pub struct Proxy {
    cfg: std::sync::RwLock<Arc<Config>>,
    /// Where `reload` reads the config from (None in tests).
    config_path: Option<PathBuf>,
    pub keys: KeyPair,
    pub http: reqwest::Client,
    /// Sent in Login Success since 26.2.
    pub session_id: Uuid,
    pub perms: Arc<Permissions>,
    pub limiter: Limiter,
    pub metrics: Arc<Metrics>,
    plugins: OnceLock<Plugins>,
    players: Mutex<HashMap<Uuid, PlayerEntry>>,
    joining: Mutex<HashMap<Uuid, JoiningEntry>>,
    /// Latest ping result per server name (filled by crate::ping).
    pub statuses: Mutex<BTreeMap<String, ping::Status>>,
    timers: Mutex<HashMap<String, HashMap<String, TimerEntry>>>,
    console_tx: mpsc::UnboundedSender<String>,
    console_rx: Mutex<Option<mpsc::UnboundedReceiver<String>>>,
    data_lock: Mutex<()>,
}

struct TimerEntry {
    due: Instant,
    interval: Option<Duration>,
}

struct PlayerEntry {
    name: String,
    ip: String,
    addr: SocketAddr,
    protocol: i32,
    server: String,
    control: mpsc::UnboundedSender<Control>,
}

struct JoiningEntry {
    name: String,
    ip: String,
    protocol: i32,
}

/// Orders the console gives a player's session.
pub enum Control {
    Send(String),
    Kick(Text),
    Message(Text),
    PluginMessage {
        channel: String,
        data: Vec<u8>,
        to_server: bool,
    },
}

impl Proxy {
    pub fn new(cfg: Config, config_path: Option<PathBuf>, perms: Arc<Permissions>) -> Result<Self> {
        let limiter = Limiter::new(&cfg.limits);
        let (console_tx, console_rx) = mpsc::unbounded_channel();
        Ok(Self {
            cfg: std::sync::RwLock::new(Arc::new(cfg)),
            config_path,
            keys: KeyPair::generate()?,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()?,
            session_id: Uuid::new_v4(),
            perms,
            limiter,
            metrics: Arc::new(Metrics::new()),
            plugins: OnceLock::new(),
            players: Mutex::new(HashMap::new()),
            joining: Mutex::new(HashMap::new()),
            statuses: Mutex::new(BTreeMap::new()),
            timers: Mutex::new(HashMap::new()),
            console_tx,
            console_rx: Mutex::new(Some(console_rx)),
            data_lock: Mutex::new(()),
        })
    }

    pub fn set_plugins(&self, plugins: Plugins) {
        if self.plugins.set(plugins).is_err() {
            tracing::warn!("plugins already set");
        }
    }

    pub fn plugins(&self) -> &Plugins {
        static EMPTY: OnceLock<Plugins> = OnceLock::new();
        self.plugins
            .get()
            .unwrap_or_else(|| EMPTY.get_or_init(Plugins::none))
    }

    pub fn plugins_dir(&self) -> PathBuf {
        let base = match self.config_path.as_deref().and_then(Path::parent) {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        base.join(&self.cfg().plugins_dir)
    }

    pub fn cfg(&self) -> Arc<Config> {
        self.cfg.read().unwrap().clone()
    }

    pub fn reload(&self) -> Result<Vec<String>> {
        let path = self.config_path.as_deref().context("no config file")?;
        let new_cfg = Config::load(path)?;
        let mut warnings = Vec::new();
        self.limiter.set_config(&new_cfg.limits);
        {
            let mut guard = self.cfg.write().unwrap();
            if new_cfg.bind != guard.bind {
                warnings.push("bind address changed: restart Sweep to apply it".into());
            }
            *guard = Arc::new(new_cfg);
        }
        tracing::info!("config reloaded");
        Ok(warnings)
    }

    /// Spawns background tasks for plugin timers and queued plugin console commands.
    pub fn spawn_background(self: &Arc<Self>) {
        let timer_proxy = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            interval.tick().await;
            loop {
                interval.tick().await;
                timer_proxy.tick_timers(Instant::now());
            }
        });

        if let Some(mut rx) = self.console_rx.lock().unwrap().take() {
            let console_proxy = self.clone();
            tokio::spawn(async move {
                while let Some(cmd) = rx.recv().await {
                    match console::execute(&console_proxy, &cmd).await {
                        console::Outcome::Lines(lines) => {
                            for line in lines {
                                tracing::info!("[plugin console] {line}");
                            }
                        }
                        console::Outcome::Stop => {
                            console::shutdown(&console_proxy).await;
                            return;
                        }
                    }
                }
            });
        }
    }

    pub fn tick_timers(&self, now: Instant) {
        let due: Vec<(String, String)> = {
            let mut timers = self.timers.lock().unwrap();
            let mut fired = Vec::new();
            for (plugin, map) in timers.iter_mut() {
                let mut remove = Vec::new();
                for (id, entry) in map.iter_mut() {
                    if entry.due <= now {
                        fired.push((plugin.clone(), id.clone()));
                        if let Some(interval) = entry.interval {
                            entry.due = now + interval;
                        } else {
                            remove.push(id.clone());
                        }
                    }
                }
                for id in remove {
                    map.remove(&id);
                }
            }
            timers.retain(|_, map| !map.is_empty());
            fired
        };
        for (plugin, id) in due {
            self.plugins()
                .dispatch_to(&plugin, &Event::Timer { id }, self);
        }
    }

    fn load_snapshot(&self) -> ProxyLoad {
        let counts = {
            let players = self.players.lock().unwrap();
            let mut map = HashMap::new();
            for p in players.values() {
                if !p.server.is_empty() {
                    *map.entry(p.server.clone()).or_insert(0) += 1;
                }
            }
            map
        };
        let statuses = self.statuses.lock().unwrap().clone();
        ProxyLoad { counts, statuses }
    }

    pub fn expand_targets(&self, names: &[String]) -> Vec<String> {
        let cfg = self.cfg();
        let load = self.load_snapshot();
        let mut rng = rand::thread_rng();
        balance::expand(&cfg.groups, names, &load, &mut |n| {
            if n == 0 { 0 } else { rng.gen_range(0..n) }
        })
    }

    pub fn pick_target(&self, name: &str) -> Option<String> {
        let cfg = self.cfg();
        if cfg.servers.contains_key(name) {
            return Some(name.to_string());
        }
        if !balance::is_group(&cfg.groups, name) {
            return None;
        }
        let load = self.load_snapshot();
        let mut rng = rand::thread_rng();
        balance::pick(&cfg.groups, name, &load, &mut |n| {
            if n == 0 { 0 } else { rng.gen_range(0..n) }
        })
    }

    fn send_bungee_message(&self, player_or_all: &str, text: &bungeecord::MessageText) {
        if player_or_all == "ALL" {
            match text {
                bungeecord::MessageText::Legacy(s) => {
                    let msg = messages::legacy(&s.replace('§', "&"));
                    self.broadcast(|| Control::Message(msg.clone()));
                }
                bungeecord::MessageText::Json(json) => {
                    let players = self.players.lock().unwrap();
                    for p in players.values() {
                        let msg = messages::raw_json(json, p.protocol);
                        let _ = p.control.send(Control::Message(msg));
                    }
                }
            }
            return;
        }
        let players = self.players.lock().unwrap();
        if let Some(p) = players
            .values()
            .find(|p| p.name.eq_ignore_ascii_case(player_or_all))
        {
            let msg = bungee_text(text, p.protocol);
            let _ = p.control.send(Control::Message(msg));
        }
    }

    fn send_bungee_kick(&self, player: &str, reason: &bungeecord::MessageText) {
        let players = self.players.lock().unwrap();
        if let Some(p) = players
            .values()
            .find(|p| p.name.eq_ignore_ascii_case(player))
        {
            let msg = bungee_text(reason, p.protocol);
            let _ = p.control.send(Control::Kick(msg));
        }
    }

    fn send_bungee_forward(&self, servers: &[String], payload: &[u8]) {
        let players = self.players.lock().unwrap();
        for server in servers {
            if let Some(p) = players
                .values()
                .find(|p| p.server.eq_ignore_ascii_case(server))
            {
                let _ = p.control.send(Control::PluginMessage {
                    channel: bungeecord::MODERN_CHANNEL.to_string(),
                    data: payload.to_vec(),
                    to_server: true,
                });
            }
        }
    }

    pub fn online(&self) -> usize {
        self.players.lock().unwrap().len()
    }

    pub fn player_list(&self) -> Vec<(String, String)> {
        let mut list: Vec<(String, String)> = self
            .players
            .lock()
            .unwrap()
            .values()
            .map(|p| (p.name.clone(), p.server.clone()))
            .collect();
        list.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        list
    }

    pub fn server_players(&self, server: &str) -> usize {
        self.players
            .lock()
            .unwrap()
            .values()
            .filter(|p| p.server == server)
            .count()
    }

    pub fn control(&self, name: &str, c: Control) -> bool {
        let parsed_uuid = Uuid::parse_str(name).ok();
        let players = self.players.lock().unwrap();
        let found = if let Some(uuid) = parsed_uuid {
            players.get(&uuid)
        } else {
            players.values().find(|p| p.name.eq_ignore_ascii_case(name))
        };
        found.is_some_and(|p| p.control.send(c).is_ok())
    }

    pub fn broadcast(&self, make: impl Fn() -> Control) -> usize {
        let players = self.players.lock().unwrap();
        let mut count = 0;
        for p in players.values() {
            if p.control.send(make()).is_ok() {
                count += 1;
            }
        }
        count
    }

    pub fn status(&self, server: &str) -> Option<ping::Status> {
        self.statuses.lock().unwrap().get(server).cloned()
    }

    fn sample_players(&self) -> Vec<serde_json::Value> {
        self.players
            .lock()
            .unwrap()
            .iter()
            .take(12)
            .map(|(uuid, p)| {
                serde_json::json!({
                    "name": p.name,
                    "id": uuid.to_string(),
                })
            })
            .collect()
    }

    fn lookup_player_perm(&self, target: &str) -> Option<(Uuid, Option<String>)> {
        let parsed_uuid = Uuid::parse_str(target).ok();
        {
            let players = self.players.lock().unwrap();
            let entry = if let Some(uuid) = parsed_uuid {
                players.get(&uuid).map(|p| (uuid, p))
            } else {
                players
                    .iter()
                    .find(|(_, p)| p.name.eq_ignore_ascii_case(target))
                    .map(|(u, p)| (*u, p))
            };
            if let Some((uuid, p)) = entry {
                let server = (!p.server.is_empty()).then(|| p.server.clone());
                return Some((uuid, server));
            }
        }
        let joining = self.joining.lock().unwrap();
        if let Some(uuid) = parsed_uuid {
            joining.contains_key(&uuid).then_some((uuid, None))
        } else {
            joining
                .iter()
                .find(|(_, j)| j.name.eq_ignore_ascii_case(target))
                .map(|(uuid, _)| (*uuid, None))
        }
    }

    fn plugin_data_path(&self, plugin: &str) -> PathBuf {
        self.plugins_dir().join(format!("{plugin}.data.json"))
    }

    fn plugin_data_get(&self, plugin: &str, key: &str) -> Value {
        let _guard = self.data_lock.lock().unwrap();
        let path = self.plugin_data_path(plugin);
        let Ok(bytes) = std::fs::read(&path) else {
            return Value::Null;
        };
        let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) else {
            return Value::Null;
        };
        map.get(key).cloned().unwrap_or(Value::Null)
    }

    fn plugin_data_set(&self, plugin: &str, key: &str, value: &Value) -> Value {
        let _guard = self.data_lock.lock().unwrap();
        let path = self.plugin_data_path(plugin);
        if value.is_null() && !path.exists() {
            return serde_json::json!({"ok": true});
        }
        let mut map = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                Ok(Value::Object(m)) => m,
                _ => serde_json::Map::new(),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
            Err(e) => return serde_json::json!({"error": format!("read data failed: {e}")}),
        };
        if value.is_null() {
            map.remove(key);
        } else {
            map.insert(key.to_string(), value.clone());
        }
        if let Some(parent) = path.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            return serde_json::json!({"error": format!("create data dir failed: {e}")});
        }
        let out = match serde_json::to_vec_pretty(&Value::Object(map)) {
            Ok(b) => b,
            Err(e) => return serde_json::json!({"error": format!("serialize data failed: {e}")}),
        };
        match std::fs::write(&path, out) {
            Ok(()) => serde_json::json!({"ok": true}),
            Err(e) => serde_json::json!({"error": format!("write data failed: {e}")}),
        }
    }
}

fn make_player_json(
    uuid: Uuid,
    name: &str,
    ip: &str,
    server: Option<&str>,
    protocol: i32,
) -> Value {
    serde_json::json!({
        "uuid": uuid.to_string(),
        "name": name,
        "ip": ip,
        "server": server.filter(|s| !s.is_empty()),
        "protocol": protocol,
    })
}

fn err_json(msg: &str) -> Value {
    serde_json::json!({"error": msg})
}

impl Host for Proxy {
    fn call(&self, plugin: &str, request: &Value) -> Value {
        let Some(op) = request.get("op").and_then(Value::as_str) else {
            return err_json("missing 'op'");
        };
        match op {
            "players" => {
                let list: Vec<Value> = self
                    .players
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|(uuid, p)| {
                        make_player_json(*uuid, &p.name, &p.ip, Some(&p.server), p.protocol)
                    })
                    .collect();
                Value::Array(list)
            }
            "player" => {
                let Some(target) = request.get("name").and_then(Value::as_str) else {
                    return err_json("missing 'name'");
                };
                let parsed_uuid = Uuid::parse_str(target).ok();
                {
                    let players = self.players.lock().unwrap();
                    let found = if let Some(uuid) = parsed_uuid {
                        players.get(&uuid).map(|p| (uuid, p))
                    } else {
                        players
                            .iter()
                            .find(|(_, p)| p.name.eq_ignore_ascii_case(target))
                            .map(|(u, p)| (*u, p))
                    };
                    if let Some((uuid, p)) = found {
                        return make_player_json(uuid, &p.name, &p.ip, Some(&p.server), p.protocol);
                    }
                }
                let joining = self.joining.lock().unwrap();
                let found = if let Some(uuid) = parsed_uuid {
                    joining.get(&uuid).map(|j| (uuid, j))
                } else {
                    joining
                        .iter()
                        .find(|(_, j)| j.name.eq_ignore_ascii_case(target))
                        .map(|(u, j)| (*u, j))
                };
                match found {
                    Some((uuid, j)) => make_player_json(uuid, &j.name, &j.ip, None, j.protocol),
                    None => Value::Null,
                }
            }
            "servers" => {
                let cfg = self.cfg();
                let counts: HashMap<String, usize> = {
                    let players = self.players.lock().unwrap();
                    let mut map = HashMap::new();
                    for p in players.values() {
                        if !p.server.is_empty() {
                            *map.entry(p.server.clone()).or_insert(0) += 1;
                        }
                    }
                    map
                };
                let statuses: BTreeMap<String, ping::Status> =
                    self.statuses.lock().unwrap().clone();
                let list: Vec<Value> = cfg
                    .servers
                    .iter()
                    .map(|(name, addr)| {
                        let online = match statuses.get(name) {
                            Some(s) => Value::Bool(!s.is_offline()),
                            None => Value::Null,
                        };
                        let players = counts.get(name).copied().unwrap_or(0);
                        serde_json::json!({
                            "name": name,
                            "address": addr,
                            "online": online,
                            "players": players,
                        })
                    })
                    .collect();
                Value::Array(list)
            }
            "message" => {
                let Some(player) = request.get("player").and_then(Value::as_str) else {
                    return err_json("missing 'player'");
                };
                let Some(text) = request.get("text").and_then(Value::as_str) else {
                    return err_json("missing 'text'");
                };
                let msg = messages::legacy(text);
                if player == "*" {
                    self.broadcast(|| Control::Message(msg.clone()));
                    return serde_json::json!({"ok": true});
                }
                let ok = self.control(player, Control::Message(msg));
                serde_json::json!({"ok": ok})
            }
            "send" => {
                let Some(player) = request.get("player").and_then(Value::as_str) else {
                    return err_json("missing 'player'");
                };
                let Some(server) = request.get("server").and_then(Value::as_str) else {
                    return err_json("missing 'server'");
                };
                let Some(picked) = self.pick_target(server) else {
                    return serde_json::json!({"ok": false});
                };
                let ok = self.control(player, Control::Send(picked));
                serde_json::json!({"ok": ok})
            }
            "kick" => {
                let Some(player) = request.get("player").and_then(Value::as_str) else {
                    return err_json("missing 'player'");
                };
                let reason = match request.get("reason") {
                    None | Some(Value::Null) => messages::kicked_by_operator(None),
                    Some(Value::String(s)) => messages::legacy(s),
                    Some(_) => return err_json("invalid 'reason'"),
                };
                let ok = self.control(player, Control::Kick(reason));
                serde_json::json!({"ok": ok})
            }
            "has_permission" => {
                let Some(player) = request.get("player").and_then(Value::as_str) else {
                    return err_json("missing 'player'");
                };
                let Some(perm) = request.get("permission").and_then(Value::as_str) else {
                    return err_json("missing 'permission'");
                };
                let allowed = match self.lookup_player_perm(player) {
                    Some((uuid, server)) => {
                        self.perms.check(uuid, perm, server.as_deref()).or(false)
                    }
                    None => false,
                };
                Value::Bool(allowed)
            }
            "data_get" => {
                let Some(key) = request.get("key").and_then(Value::as_str) else {
                    return err_json("missing 'key'");
                };
                self.plugin_data_get(plugin, key)
            }
            "data_set" => {
                let Some(key) = request.get("key").and_then(Value::as_str) else {
                    return err_json("missing 'key'");
                };
                let Some(value) = request.get("value") else {
                    return err_json("missing 'value'");
                };
                self.plugin_data_set(plugin, key, value)
            }
            "schedule" => {
                let Some(id) = request
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    return err_json("missing or empty 'id'");
                };
                let every = request.get("every_secs");
                let after = request.get("after_secs");
                let (secs, repeating) = match (every, after) {
                    (Some(v), None) => match v.as_u64() {
                        Some(n) if n >= 1 => (n, true),
                        _ => return err_json("'every_secs' must be an integer >= 1"),
                    },
                    (None, Some(v)) => match v.as_u64() {
                        Some(n) if n >= 1 => (n, false),
                        _ => return err_json("'after_secs' must be an integer >= 1"),
                    },
                    (Some(_), Some(_)) => {
                        return err_json("specify either 'every_secs' or 'after_secs'");
                    }
                    (None, None) => return err_json("missing 'every_secs' or 'after_secs'"),
                };
                let dur = Duration::from_secs(secs);
                let entry = TimerEntry {
                    due: Instant::now() + dur,
                    interval: repeating.then_some(dur),
                };
                self.timers
                    .lock()
                    .unwrap()
                    .entry(plugin.to_string())
                    .or_default()
                    .insert(id.to_string(), entry);
                serde_json::json!({"ok": true})
            }
            "cancel" => {
                let Some(id) = request.get("id").and_then(Value::as_str) else {
                    return err_json("missing 'id'");
                };
                let removed = self
                    .timers
                    .lock()
                    .unwrap()
                    .get_mut(plugin)
                    .and_then(|map| map.remove(id))
                    .is_some();
                serde_json::json!({"ok": removed})
            }
            "plugin_message" => {
                let Some(player) = request.get("player").and_then(Value::as_str) else {
                    return err_json("missing 'player'");
                };
                let Some(channel) = request.get("channel").and_then(Value::as_str) else {
                    return err_json("missing 'channel'");
                };
                if !is_valid_channel(channel) {
                    return err_json("invalid 'channel'");
                }
                let Some(data_b64) = request.get("data").and_then(Value::as_str) else {
                    return err_json("missing 'data'");
                };
                let Ok(data) = base64::engine::general_purpose::STANDARD.decode(data_b64) else {
                    return err_json("invalid base64 'data'");
                };
                let Some(to) = request.get("to").and_then(Value::as_str) else {
                    return err_json("missing 'to'");
                };
                let to_server = match to {
                    "server" => true,
                    "client" => false,
                    _ => return err_json("invalid 'to' (expected 'server' or 'client')"),
                };
                let parsed_uuid = Uuid::parse_str(player).ok();
                let players = self.players.lock().unwrap();
                let found = if let Some(uuid) = parsed_uuid {
                    players.get(&uuid)
                } else {
                    players
                        .values()
                        .find(|p| p.name.eq_ignore_ascii_case(player))
                };
                let ok = match found {
                    Some(entry) if to_server && entry.server.is_empty() => false,
                    Some(entry) => entry
                        .control
                        .send(Control::PluginMessage {
                            channel: channel.to_string(),
                            data,
                            to_server,
                        })
                        .is_ok(),
                    None => false,
                };
                serde_json::json!({"ok": ok})
            }
            "console" => {
                if !self.plugins().console_allowed(plugin) {
                    return err_json("console op requires \"console\": true in plugin manifest");
                }
                let Some(command) = request.get("command").and_then(Value::as_str) else {
                    return err_json("missing 'command'");
                };
                match self.console_tx.send(command.to_string()) {
                    Ok(()) => serde_json::json!({"queued": true}),
                    Err(_) => err_json("console queue unavailable"),
                }
            }
            other => err_json(&format!("unknown op '{other}'")),
        }
    }
}

struct ProxyLoad {
    counts: HashMap<String, usize>,
    statuses: BTreeMap<String, ping::Status>,
}

impl balance::Load for ProxyLoad {
    fn players(&self, server: &str) -> usize {
        self.counts.get(server).copied().unwrap_or(0)
    }

    fn is_online(&self, server: &str) -> Option<bool> {
        self.statuses.get(server).map(|s| !s.is_offline())
    }
}

impl Snapshot for Proxy {
    fn players_per_server(&self) -> Vec<(String, usize)> {
        let cfg = self.cfg();
        let mut counts: BTreeMap<String, usize> =
            cfg.servers.keys().map(|name| (name.clone(), 0)).collect();
        let players = self.players.lock().unwrap();
        for p in players.values() {
            if !p.server.is_empty() {
                *counts.entry(p.server.clone()).or_insert(0) += 1;
            }
        }
        counts.into_iter().collect()
    }

    fn server_status(&self) -> Vec<(String, Option<bool>, Option<u64>)> {
        let cfg = self.cfg();
        let statuses = self.statuses.lock().unwrap();
        cfg.servers
            .keys()
            .map(|name| match statuses.get(name) {
                Some(ping::Status::Online { ping_ms, .. }) => {
                    (name.clone(), Some(true), Some(*ping_ms))
                }
                Some(ping::Status::Offline(_)) => (name.clone(), Some(false), None),
                None => (name.clone(), None, None),
            })
            .collect()
    }

    fn plugins(&self) -> usize {
        self.plugins().list().len()
    }
}

impl bungeecord::Network for Proxy {
    fn players(&self) -> Vec<bungeecord::PlayerInfo> {
        self.players
            .lock()
            .unwrap()
            .iter()
            .map(|(uuid, p)| bungeecord::PlayerInfo {
                name: p.name.clone(),
                uuid: *uuid,
                addr: p.addr,
                server: p.server.clone(),
            })
            .collect()
    }

    fn servers(&self) -> Vec<bungeecord::ServerInfo> {
        self.cfg()
            .servers
            .iter()
            .map(|(name, address)| bungeecord::ServerInfo {
                name: name.clone(),
                address: address.clone(),
            })
            .collect()
    }
}

fn bungee_text(text: &bungeecord::MessageText, protocol: i32) -> Text {
    match text {
        bungeecord::MessageText::Legacy(s) => messages::legacy(&s.replace('§', "&")),
        bungeecord::MessageText::Json(json) => messages::raw_json(json, protocol),
    }
}

fn is_valid_channel(channel: &str) -> bool {
    let Some((namespace, path)) = channel.split_once(':') else {
        return false;
    };
    !namespace.is_empty()
        && !path.is_empty()
        && namespace
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'))
        && path
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'/' | b'.' | b'-'))
}

/// Removes the player from the joining map when login finishes or aborts.
struct JoiningGuard<'a>(&'a Proxy, Uuid, bool);

impl JoiningGuard<'_> {
    fn disarm(&mut self) {
        if self.2 {
            self.2 = false;
            self.0.joining.lock().unwrap().remove(&self.1);
        }
    }
}

impl Drop for JoiningGuard<'_> {
    fn drop(&mut self) {
        if self.2 {
            self.0.joining.lock().unwrap().remove(&self.1);
        }
    }
}

/// Unloads the user's cached permissions when the session ends.
struct PermsGuard<'a>(&'a Proxy, Uuid);

impl Drop for PermsGuard<'_> {
    fn drop(&mut self) {
        self.0.perms.unload_user(self.1);
    }
}

/// Removes the player from the online set when the session ends, however it ends.
struct OnlineGuard<'a>(&'a Proxy, Uuid);

impl Drop for OnlineGuard<'_> {
    fn drop(&mut self) {
        self.0.players.lock().unwrap().remove(&self.1);
    }
}

struct LoginMetricGuard<'a>(&'a Metrics, bool);

impl Drop for LoginMetricGuard<'_> {
    fn drop(&mut self) {
        if !self.1 {
            self.0.login(false);
        }
    }
}

struct OnlineMetricGuard<'a>(&'a Metrics);

impl Drop for OnlineMetricGuard<'_> {
    fn drop(&mut self) {
        self.0.player_left();
    }
}

async fn run_with_deadline<T>(
    deadline: Option<tokio::time::Instant>,
    fut: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    match deadline {
        Some(d) => tokio::time::timeout_at(d, fut).await.context("timed out")?,
        None => fut.await,
    }
}

pub async fn handle(proxy: Arc<Proxy>, mut stream: TcpStream, mut addr: SocketAddr) -> Result<()> {
    proxy.metrics.connection_opened();
    if proxy.cfg().proxy_protocol {
        match timeout(
            Duration::from_secs(5),
            proxy_protocol::read_header(&mut stream),
        )
        .await
        {
            Err(_) => bail!("PROXY header timeout"),
            Ok(res) => {
                if let Some(real) = res? {
                    addr = real;
                }
            }
        }
    }
    let _conn_guard = match proxy.limiter.on_connect(addr.ip(), Instant::now()) {
        Ok(guard) => guard,
        Err(rej) => {
            tracing::debug!("{addr}: {rej}");
            proxy.metrics.rejected("connection_limit");
            return Ok(());
        }
    };
    let login_timeout = proxy.limiter.login_timeout();
    let login_deadline =
        (!login_timeout.is_zero()).then(|| tokio::time::Instant::now() + login_timeout);
    let mut conn = Conn::new(stream);
    let hs = run_with_deadline(login_deadline, conn.read())
        .await
        .context("handshake")?;
    if hs.id != 0x00 {
        bail!("expected handshake");
    }
    let mut r = hs.reader();
    let protocol = r.varint()?;
    let host = crate::config::normalize_host(&r.string(255)?);
    let _port = r.u16()?;
    match r.varint()? {
        1 => status(&proxy, conn, protocol).await,
        2 | 3 => login(&proxy, conn, protocol, addr, host, login_deadline).await,
        n => bail!("unknown next state {n}"),
    }
}

async fn status(proxy: &Proxy, mut conn: Conn, protocol: i32) -> Result<()> {
    let supported = versions::ids(protocol).is_some();
    for _ in 0..2 {
        let p = timeout(Duration::from_secs(10), conn.read()).await??;
        match p.id {
            0x00 => {
                let cfg = proxy.cfg();
                let mut json = serde_json::json!({
                    "version": {
                        "name": format!("Sweep {}", versions::VERSION_RANGE),
                        "protocol": if supported { protocol } else { versions::MAX_PROTOCOL },
                    },
                    "players": {
                        "max": cfg.max_players,
                        "online": proxy.online(),
                        "sample": proxy.sample_players(),
                    },
                    "description": { "text": cfg.motd_text() },
                });
                if let Some(f) = &cfg.favicon_data {
                    json["favicon"] = f.clone().into();
                }
                let mut w = Writer::new();
                w.string(&json.to_string());
                conn.send(&w.packet(0x00)).await?;
            }
            0x01 => {
                conn.send(&p).await?; // pong: echo the payload
                return Ok(());
            }
            _ => bail!("unexpected status packet"),
        }
    }
    Ok(())
}

async fn login_disconnect(conn: &mut Conn, text: &Text, protocol: i32) -> Result<()> {
    let mut w = Writer::new();
    w.string(&text.to_json(protocol));
    conn.send(&w.packet(0x00)).await
}

async fn login(
    proxy: &Proxy,
    mut conn: Conn,
    protocol: i32,
    addr: SocketAddr,
    host: String,
    login_deadline: Option<tokio::time::Instant>,
) -> Result<()> {
    let mut login_metric = LoginMetricGuard(&proxy.metrics, false);
    let ready = run_with_deadline(login_deadline, async {
        let start = conn.read().await?;
        let Some(ids) = versions::ids(protocol) else {
            proxy.metrics.rejected("unsupported_version");
            login_disconnect(&mut conn, &messages::unsupported_version(), protocol).await?;
            return Ok(None);
        };
        if start.id != 0x00 {
            bail!("expected login start");
        }
        let mut r = start.reader();
        let name = r.string(16)?;
        if !auth::valid_username(&name) {
            proxy.metrics.rejected("invalid_username");
            login_disconnect(&mut conn, &messages::invalid_username(), protocol).await?;
            return Ok(None);
        }

        if let Err(rej) = proxy.limiter.on_login(addr.ip(), Instant::now()) {
            tracing::debug!("{addr}: {rej}");
            proxy.metrics.rejected("login_rate_limit");
            login_disconnect(
                &mut conn,
                &messages::login_rejected(rej.message()),
                protocol,
            )
            .await?;
            return Ok(None);
        }

        let cfg = proxy.cfg();
        let profile = if cfg.online_mode {
            match authenticate(proxy, &mut conn, &name, protocol).await {
                Ok(p) => p,
                Err(e) => {
                    tracing::info!("{name} ({addr}) failed to authenticate: {e:#}");
                    proxy.metrics.rejected("auth_failed");
                    let _ = login_disconnect(&mut conn, &messages::auth_failed(), protocol).await;
                    return Ok(None);
                }
            }
        } else {
            Profile {
                uuid: auth::offline_uuid(&name),
                name: name.clone(),
                properties: vec![],
            }
        };

        let ip = addr.ip().to_string();
        let already_online = {
            if proxy.players.lock().unwrap().contains_key(&profile.uuid) {
                true
            } else {
                use std::collections::hash_map::Entry;
                let mut joining = proxy.joining.lock().unwrap();
                match joining.entry(profile.uuid) {
                    Entry::Occupied(_) => true,
                    Entry::Vacant(v) => {
                        v.insert(JoiningEntry {
                            name: profile.name.clone(),
                            ip: ip.clone(),
                            protocol,
                        });
                        false
                    }
                }
            }
        };
        if already_online {
            proxy.metrics.rejected("already_connected");
            login_disconnect(&mut conn, &messages::already_connected(), protocol).await?;
            return Ok(None);
        }
        let mut joining_guard = JoiningGuard(proxy, profile.uuid, true);

        if let Err(e) = proxy.perms.load_user(profile.uuid, &profile.name).await {
            tracing::error!("failed to load permissions for {}: {e:#}", profile.name);
            proxy.metrics.rejected("permissions_failed");
            login_disconnect(&mut conn, &messages::permissions_load_failed(), protocol).await?;
            return Ok(None);
        }
        let perms_guard = PermsGuard(proxy, profile.uuid);

        let login_player = make_player_json(profile.uuid, &profile.name, &ip, None, protocol);
        let login_resp = proxy.plugins().dispatch(
            &Event::Login {
                player: login_player,
            },
            proxy,
        );
        if let Some(reason) = login_resp.deny {
            proxy.metrics.rejected("plugin_deny");
            login_disconnect(&mut conn, &messages::legacy(&reason), protocol).await?;
            return Ok(None);
        }

        let (control_tx, control_rx) = mpsc::unbounded_channel();
        let conflict = {
            use std::collections::hash_map::Entry;
            let mut players = proxy.players.lock().unwrap();
            match players.entry(profile.uuid) {
                Entry::Occupied(_) => true,
                Entry::Vacant(v) => {
                    v.insert(PlayerEntry {
                        name: profile.name.clone(),
                        ip,
                        addr,
                        protocol,
                        server: String::new(),
                        control: control_tx,
                    });
                    false
                }
            }
        };
        if conflict {
            proxy.metrics.rejected("already_connected");
            login_disconnect(&mut conn, &messages::already_connected(), protocol).await?;
            return Ok(None);
        }
        let online_guard = OnlineGuard(proxy, profile.uuid);
        joining_guard.disarm();

        let threshold = cfg.compression_threshold;
        if threshold >= 0 {
            let mut w = Writer::new();
            w.varint(threshold);
            conn.send(&w.packet(0x03)).await?;
            conn.set_compression(threshold);
        }

        let mut w = Writer::new();
        w.uuid(&profile.uuid)
            .string(&profile.name)
            .varint(profile.properties.len() as i32);
        for prop in &profile.properties {
            w.string(&prop.name).string(&prop.value);
            match &prop.signature {
                Some(s) => w.bool(true).string(s),
                None => w.bool(false),
            };
        }
        if protocol == p::V1_20_5 || protocol == p::V1_21 {
            w.bool(false); // strict error handling
        }
        if protocol >= p::V26_2 {
            w.uuid(&proxy.session_id);
        }
        conn.send(&w.packet(0x02)).await?;

        loop {
            let p = conn.read().await?;
            if p.id == 0x03 {
                break; // Login Acknowledged: client is now in the configuration state
            }
        }

        Ok(Some((
            ids,
            profile,
            conn,
            control_rx,
            perms_guard,
            online_guard,
        )))
    })
    .await?;

    let Some((ids, profile, conn, control_rx, _perms_guard, _online_guard)) = ready else {
        return Ok(());
    };
    login_metric.1 = true;
    proxy.metrics.login(true);
    proxy.metrics.player_joined();
    let _online_metric = OnlineMetricGuard(&proxy.metrics);

    tracing::info!(
        "{} ({}, {}) connected",
        profile.name,
        addr,
        versions::name(protocol)
    );
    let player = Player {
        profile,
        addr,
        protocol,
    };
    let Conn { reader, writer } = conn;
    let (client_task, client_rx) = spawn_reader(reader);

    let mut session = Session {
        proxy,
        ids,
        player,
        host,
        client: writer,
        client_rx,
        _client_task: client_task,
        control_rx,
        backend: None,
        state: State::Config,
        client_info: None,
        brand: None,
        errors: Vec::new(),
        known_packs: None,
        config_hash: Sha256::new(),
        client_registries: None,
        leftovers: Leftovers::default(),
        settings_sent: false,
        pending_to_client: Vec::new(),
        swallow_known_packs: false,
        play: packets::play_packets(protocol).map(|pp| PlayTables {
            pp,
            cb: LayoutTable::new(pp.cb_entity),
            sb: LayoutTable::new(pp.sb_entity),
        }),
        entity_map: EntityMap::default(),
        world: WorldTracker::default(),
        swap_pending: false,
        pending_swap_metric: false,
        can_receive_chat: false,
        pending_messages: Vec::new(),
    };
    let result = session.run().await;
    let name = session.player.profile.name.clone();
    let disconnect_player = session.player_json();
    drop(session);
    tracing::info!("{name} disconnected");
    proxy.plugins().dispatch(
        &Event::Disconnect {
            player: disconnect_player,
        },
        proxy,
    );
    result
}

async fn authenticate(
    proxy: &Proxy,
    conn: &mut Conn,
    name: &str,
    protocol: i32,
) -> Result<Profile> {
    let mut token = [0u8; 4];
    rand::thread_rng().fill_bytes(&mut token);
    let mut w = Writer::new();
    w.string("")
        .byte_array(&proxy.keys.public_der)
        .byte_array(&token);
    if protocol >= p::V1_20_5 {
        w.bool(true); // should authenticate
    }
    conn.send(&w.packet(0x01)).await?;

    let resp = timeout(Duration::from_secs(30), conn.read()).await??;
    if resp.id != 0x01 {
        bail!("expected encryption response");
    }
    let mut r = resp.reader();
    let secret = proxy.keys.decrypt(r.byte_array(256)?)?;
    let echoed = proxy.keys.decrypt(r.byte_array(256)?)?;
    if echoed != token {
        bail!("verify token mismatch");
    }
    let secret: [u8; 16] = secret.try_into().ok().context("bad shared secret length")?;
    conn.enable_encryption(&secret);

    let hash = auth::server_hash(&secret, &proxy.keys.public_der);
    let profile = auth::has_joined(&proxy.http, name, &hash).await?;
    Ok(profile)
}

/// Aborts the reader task when dropped, closing that half of the socket.
struct TaskGuard(JoinHandle<()>);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Moves a reader into its own task so reads are cancel-safe inside `select!`.
/// The channel closes when the peer disconnects or sends garbage.
fn spawn_reader(mut reader: PacketReader) -> (TaskGuard, mpsc::Receiver<Packet>) {
    let (tx, rx) = mpsc::channel(256);
    let task = tokio::spawn(async move {
        loop {
            match reader.read().await {
                Ok(Some(p)) => {
                    if tx.send(p).await.is_err() {
                        return;
                    }
                }
                Ok(None) => return,
                Err(e) => {
                    tracing::debug!("read error: {e:#}");
                    return;
                }
            }
        }
    });
    (TaskGuard(task), rx)
}

struct Backend {
    name: String,
    writer: PacketWriter,
    rx: mpsc::Receiver<Packet>,
    _task: TaskGuard,
    /// Set once the backend sent a kick, so its disconnect isn't treated as a crash.
    kicked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Client and backend are in the configuration phase.
    Config,
    /// Client and backend are playing.
    Play,
    /// We told the client to reconfigure for a new backend and wait for its acknowledgement.
    Switching,
}

enum Flow {
    Continue,
    Stop,
}

struct Session<'a> {
    proxy: &'a Proxy,
    ids: Ids,
    player: Player,
    host: String,
    client: PacketWriter,
    client_rx: mpsc::Receiver<Packet>,
    _client_task: TaskGuard,
    control_rx: mpsc::UnboundedReceiver<Control>,
    backend: Option<Backend>,
    state: State,
    /// Last Client Information payload, replayed to new backends.
    client_info: Option<Vec<u8>>,
    /// The client's `minecraft:brand` plugin message payload, replayed to new backends.
    brand: Option<Vec<u8>>,
    /// Why each server failed in the most recent `connect_first`.
    errors: Vec<String>,
    /// The client's answer to Select Known Packs, reused for seamless switches.
    known_packs: Option<Vec<u8>>,
    /// Running hash of registry/tag/feature packets in the current configuration phase.
    config_hash: Sha256,
    /// Hash of the registries the client currently has (set when configuration ends).
    client_registries: Option<[u8; 32]>,
    /// Tab entries, boss bars etc. to clear when leaving a server.
    leftovers: Leftovers,
    /// A seamless attempt already sent the client's settings to the new backend.
    settings_sent: bool,
    /// Backend configuration packets to give the client once it re-enters configuration.
    pending_to_client: Vec<Packet>,
    /// The backend already got a Known Packs answer from us; don't forward the client's.
    swallow_known_packs: bool,
    /// Packet tables for screen-free switching (None for versions minecraft-data lacks).
    play: Option<PlayTables>,
    /// Swaps the player's entity id between what the client and the server use.
    entity_map: EntityMap,
    /// Chunks, entities etc. the client has, to clear on a screen-free switch.
    world: WorldTracker,
    /// The new backend's Login packet should be turned into a world swap.
    swap_pending: bool,
    /// Pending switch metric until we know whether `cb_login` swapped worlds.
    pending_swap_metric: bool,
    /// True once the current backend's command tree has reached the client in Play.
    can_receive_chat: bool,
    /// Proxy messages queued while the client is not yet in Play on the current backend.
    pending_messages: Vec<Text>,
}

struct PlayTables {
    pp: &'static PlayPackets,
    cb: LayoutTable,
    sb: LayoutTable,
}

enum Seamless {
    /// The new backend is in play; its Login packet will move the client over.
    Done,
    /// Can't switch seamlessly: reconfigure the client and replay these packets.
    Fallback(Vec<Packet>),
}

/// Registry data, tags and feature flags: what must match for a seamless switch.
fn hash_registry_packet(ids: &Ids, hash: &mut Sha256, p: &Packet) {
    if p.id == ids.cfg_cb_registry || p.id == ids.cfg_cb_tags || p.id == ids.cfg_cb_feature_flags {
        // Servers send tags in hash-map order, which differs between runs: compare them
        // sorted. Registry entries are positional (their index is their network id), so
        // those are compared byte for byte.
        let canonical = if p.id == ids.cfg_cb_tags {
            canonical_tags(&p.data).ok()
        } else if p.id == ids.cfg_cb_registry {
            canonical_registry(&p.data).ok()
        } else {
            None
        };
        let data = canonical.as_deref().unwrap_or(&p.data);
        hash.update(p.id.to_be_bytes());
        hash.update((data.len() as u64).to_be_bytes());
        hash.update(data);
    }
}

/// Registry Data with every NBT compound's keys sorted (servers write them in hash-map
/// order). Entry order is kept: it defines the network ids.
fn canonical_registry(data: &[u8]) -> Result<Vec<u8>> {
    let mut r = Reader::new(data);
    let mut w = Writer::new();
    w.string(&r.string(32767)?);
    let n = r.varint()?;
    w.varint(n);
    for _ in 0..n {
        w.string(&r.string(32767)?);
        let has_data = r.bool()?;
        w.bool(has_data);
        if has_data {
            let tag = r.bytes(1)?[0];
            w.bytes(&[tag]);
            crate::world::canonical_nbt(&mut r, tag, &mut w.0, 0)?;
        }
    }
    Ok(w.0)
}

/// The Update Tags payload with registries, tags and entries sorted.
fn canonical_tags(data: &[u8]) -> Result<Vec<u8>> {
    let mut r = Reader::new(data);
    let mut registries = Vec::new();
    for _ in 0..r.varint()? {
        let registry = r.string(32767)?;
        let mut tags = Vec::new();
        for _ in 0..r.varint()? {
            let name = r.string(32767)?;
            let n = r.varint()?;
            let mut entries = Vec::with_capacity(n.max(0) as usize);
            for _ in 0..n {
                entries.push(r.varint()?);
            }
            entries.sort_unstable();
            tags.push((name, entries));
        }
        tags.sort();
        registries.push((registry, tags));
    }
    registries.sort();
    let mut w = Writer::new();
    for (registry, tags) in registries {
        w.string(&registry).varint(tags.len() as i32);
        for (name, entries) in tags {
            w.string(&name).varint(entries.len() as i32);
            for e in entries {
                w.varint(e);
            }
        }
    }
    Ok(w.0)
}

impl Session<'_> {
    async fn run(&mut self) -> Result<()> {
        let cfg = self.proxy.cfg();
        let tries = self.proxy.expand_targets(&cfg.servers_for(&self.host));
        let preferred = if let Some(first_try) = self.first_candidate(&tries, None) {
            let resp = self.proxy.plugins().dispatch(
                &Event::ChooseServer {
                    player: self.player_json(),
                    server: first_try,
                },
                self.proxy,
            );
            resp.server.filter(|s| cfg.servers.contains_key(s))
        } else {
            None
        };
        if !self
            .connect_first(&tries, None, preferred.as_deref())
            .await?
        {
            let msg = messages::no_server(&self.errors);
            self.disconnect(&msg).await?;
            return Ok(());
        }
        let first = self.current();
        self.proxy.plugins().dispatch(
            &Event::Connected {
                player: self.player_json(),
                server: first.clone(),
                previous: None,
            },
            self.proxy,
        );
        let is_forced = cfg.forced_hosts.get(&self.host).is_some_and(|list| {
            list.iter().any(|entry| {
                entry == &first
                    || balance::members(&cfg.groups, entry).is_some_and(|m| m.contains(&first))
            })
        });
        if is_forced {
            tracing::info!(
                "{} -> {} (forced host {})",
                self.player.profile.name,
                first,
                self.host
            );
        } else {
            tracing::info!("{} -> {}", self.player.profile.name, first);
        }

        loop {
            let backend = self
                .backend
                .as_mut()
                .expect("backend present while running");
            let switching = self.state == State::Switching;
            let flow = tokio::select! {
                p = self.client_rx.recv() => match p {
                    Some(p) => self.on_client(p).await?,
                    None => Flow::Stop,
                },
                p = backend.rx.recv(), if !switching => match p {
                    Some(p) => self.on_backend(p).await?,
                    None => self.on_backend_closed().await?,
                },
                Some(c) = self.control_rx.recv() => self.on_control(c).await?,
            };
            if let Flow::Stop = flow {
                return Ok(());
            }
        }
    }

    async fn on_control(&mut self, c: Control) -> Result<Flow> {
        match c {
            Control::Send(server) => {
                if self.state != State::Play {
                    tracing::info!(
                        "{} is changing servers, ignoring send",
                        self.player.profile.name
                    );
                } else {
                    self.switch_to(&server).await?;
                }
                Ok(Flow::Continue)
            }
            Control::Kick(text) => {
                self.disconnect(&text).await?;
                Ok(Flow::Stop)
            }
            Control::Message(text) => {
                self.message(&text).await?;
                Ok(Flow::Continue)
            }
            Control::PluginMessage {
                channel,
                data,
                to_server,
            } => {
                let mut w = Writer::new();
                w.string(&channel).bytes(&data);
                if to_server {
                    if self.backend.is_some() {
                        let id = match self.state {
                            State::Play => self.ids.play_sb_plugin,
                            State::Config | State::Switching => self.ids.cfg_sb_plugin,
                        };
                        self.send_backend(&w.packet(id)).await?;
                    }
                } else {
                    match self.state {
                        State::Play => {
                            self.send_client(&w.packet(self.ids.play_cb_plugin)).await?;
                        }
                        State::Config => {
                            self.send_client(&w.packet(self.ids.cfg_cb_plugin)).await?;
                        }
                        State::Switching => {
                            self.pending_to_client
                                .push(w.packet(self.ids.cfg_cb_plugin));
                        }
                    }
                }
                Ok(Flow::Continue)
            }
        }
    }

    // ---------------------------------------------------------------- client -> backend

    async fn on_client(&mut self, p: Packet) -> Result<Flow> {
        let ids = self.ids;
        match self.state {
            State::Config => {
                if p.id == ids.cfg_sb_client_info {
                    self.client_info = Some(p.data.clone());
                } else if p.id == ids.cfg_sb_plugin {
                    let mut r = p.reader();
                    if let Ok(channel) = r.string(32767) {
                        if channel == "minecraft:brand" {
                            self.brand = Some(p.data.clone());
                        }
                        if self.handle_plugin_channel(&channel, r.remaining(), MessageSide::Client)
                        {
                            return Ok(Flow::Continue);
                        }
                    }
                } else if Some(p.id) == ids.cfg_sb_known_packs {
                    self.known_packs = Some(p.data.clone());
                    if std::mem::take(&mut self.swallow_known_packs) {
                        return Ok(Flow::Continue);
                    }
                } else if p.id == ids.cfg_sb_finish_ack {
                    self.state = State::Play;
                    self.client_registries =
                        Some(std::mem::take(&mut self.config_hash).finalize().into());
                }
            }
            State::Play => {
                if let Some(t) = &self.play
                    && let Some(layout) = t.sb.get(p.id)
                {
                    let mut p = p;
                    swap::rewrite(&mut p, layout, &self.entity_map);
                    self.send_backend(&p).await?;
                    return Ok(Flow::Continue);
                }
                if p.id == ids.play_sb_config_ack {
                    self.state = State::Config;
                    self.config_hash = Sha256::new();
                    self.world.reset();
                } else if p.id == ids.play_sb_client_info {
                    self.client_info = Some(p.data.clone());
                } else if p.id == ids.play_sb_signed_command
                    || Some(p.id) == ids.play_sb_unsigned_command
                {
                    if self.try_proxy_command(&p).await? {
                        return Ok(Flow::Continue);
                    }
                } else if p.id == ids.play_sb_suggestions_request && self.try_suggest(&p).await? {
                    return Ok(Flow::Continue);
                } else if p.id == ids.play_sb_chat {
                    if let Ok(message) = p.reader().string(256) {
                        self.proxy.plugins().dispatch(
                            &Event::Chat {
                                player: self.player_json(),
                                message,
                            },
                            self.proxy,
                        );
                    }
                } else if p.id == ids.play_sb_plugin {
                    let mut r = p.reader();
                    if let Ok(channel) = r.string(32767)
                        && self.handle_plugin_channel(&channel, r.remaining(), MessageSide::Client)
                    {
                        return Ok(Flow::Continue);
                    }
                }
            }
            State::Switching => {
                if p.id == ids.play_sb_config_ack {
                    self.state = State::Config;
                    self.config_hash = Sha256::new();
                    self.world.reset();
                    if !std::mem::take(&mut self.settings_sent) {
                        self.replay_client_settings().await?;
                    }
                    for p in std::mem::take(&mut self.pending_to_client) {
                        hash_registry_packet(&ids, &mut self.config_hash, &p);
                        self.send_client(&p).await?;
                    }
                }
                // Anything else is play traffic meant for the old server.
                return Ok(Flow::Continue);
            }
        }
        self.send_backend(&p).await?;
        Ok(Flow::Continue)
    }

    async fn send_client(&mut self, p: &Packet) -> Result<()> {
        self.proxy.metrics.bytes(p.data.len() as u64, 0);
        self.client.write(p).await
    }

    async fn send_backend(&mut self, p: &Packet) -> Result<()> {
        if let Some(b) = &mut self.backend {
            self.proxy.metrics.bytes(0, p.data.len() as u64);
            // A write failure means the backend is gone; its reader will report it.
            let _ = b.writer.write(p).await;
        }
        Ok(())
    }

    fn handle_plugin_channel(&self, channel: &str, payload: &[u8], from: MessageSide) -> bool {
        if !self
            .proxy
            .plugins()
            .channels()
            .iter()
            .any(|(_, c)| c == channel)
        {
            return false;
        }
        let data = base64::engine::general_purpose::STANDARD.encode(payload);
        self.proxy.plugins().dispatch(
            &Event::PluginMessage {
                player: self.player_json(),
                channel: channel.to_string(),
                data,
                from,
            },
            self.proxy,
        );
        true
    }

    async fn execute_bungee_actions(
        &mut self,
        channel: &str,
        actions: Vec<bungeecord::Action>,
    ) -> Result<()> {
        for action in actions {
            match action {
                bungeecord::Action::Reply(payload) => {
                    let mut w = Writer::new();
                    w.string(channel).bytes(&payload);
                    self.send_backend(&w.packet(self.ids.play_sb_plugin))
                        .await?;
                }
                bungeecord::Action::Connect { player, server } => {
                    // A group name resolves to one of its servers, like `send`.
                    let target = self.proxy.pick_target(&server).unwrap_or(server);
                    self.proxy.control(&player, Control::Send(target));
                }
                bungeecord::Action::Message {
                    player_or_all,
                    text,
                } => {
                    self.proxy.send_bungee_message(&player_or_all, &text);
                }
                bungeecord::Action::Kick { player, reason } => {
                    self.proxy.send_bungee_kick(&player, &reason);
                }
                bungeecord::Action::Forward {
                    servers, payload, ..
                } => {
                    self.proxy.send_bungee_forward(&servers, &payload);
                }
                bungeecord::Action::ForwardToPlayer { player, payload } => {
                    self.proxy.control(
                        &player,
                        Control::PluginMessage {
                            channel: bungeecord::MODERN_CHANNEL.to_string(),
                            data: payload,
                            to_server: true,
                        },
                    );
                }
            }
        }
        Ok(())
    }

    async fn replay_client_settings(&mut self) -> Result<()> {
        if let Some(info) = self.client_info.clone() {
            self.send_backend(&Packet::new(self.ids.cfg_sb_client_info, info))
                .await?;
        }
        if let Some(brand) = self.brand.clone() {
            self.send_backend(&Packet::new(self.ids.cfg_sb_plugin, brand))
                .await?;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- backend -> client

    async fn on_backend(&mut self, mut p: Packet) -> Result<Flow> {
        match self.state {
            State::Config => {
                if p.id == self.ids.cfg_cb_plugin {
                    let mut r = p.reader();
                    if let Ok(channel) = r.string(32767)
                        && self.handle_plugin_channel(&channel, r.remaining(), MessageSide::Server)
                    {
                        return Ok(Flow::Continue);
                    }
                }
                hash_registry_packet(&self.ids, &mut self.config_hash, &p);
            }
            State::Play => {
                if p.id == self.ids.play_cb_plugin {
                    let mut r = p.reader();
                    if let Ok(channel) = r.string(32767) {
                        let payload = r.remaining();
                        if self.proxy.cfg().bungee_plugin_channel
                            && bungeecord::is_channel(&channel)
                        {
                            match bungeecord::parse(payload) {
                                Ok(req) => {
                                    let sender = bungeecord::SenderInfo {
                                        name: self.player.profile.name.clone(),
                                        uuid: self.player.profile.uuid,
                                        addr: self.player.addr,
                                        server: self.current(),
                                    };
                                    let actions = bungeecord::handle(req, &sender, self.proxy);
                                    self.execute_bungee_actions(&channel, actions).await?;
                                }
                                Err(e) => {
                                    tracing::debug!(
                                        "invalid BungeeCord message on {channel}: {e:#}"
                                    );
                                }
                            }
                            return Ok(Flow::Continue);
                        }
                        if self.handle_plugin_channel(&channel, payload, MessageSide::Server) {
                            return Ok(Flow::Continue);
                        }
                    }
                }
                if self.play_packet_from_backend(&mut p).await? {
                    return Ok(Flow::Continue);
                }
                self.leftovers.observe(&self.ids, self.player.protocol, &p);
            }
            State::Switching => {}
        }
        if self.state == State::Play && p.id == self.ids.play_cb_disconnect {
            // Kicked: try to move the player to a fallback server instead.
            let reason = p.data.clone();
            let from = self
                .backend
                .as_ref()
                .map(|b| b.name.clone())
                .unwrap_or_default();
            let tries = self.proxy.expand_targets(&self.proxy.cfg().try_servers);
            tracing::info!("{} was kicked from {from}", self.player.profile.name);

            let default_fallback = self.first_candidate(&tries, Some(&from));
            let reason_plain = messages::component_to_plain(&reason, self.player.protocol);
            let kicked_resp = self.proxy.plugins().dispatch(
                &Event::Kicked {
                    player: self.player_json(),
                    server: from.clone(),
                    reason: reason_plain,
                    fallback: default_fallback,
                },
                self.proxy,
            );
            if let Some(msg) = kicked_resp.disconnect {
                if let Some(b) = &mut self.backend {
                    b.kicked = true;
                }
                self.disconnect(&messages::legacy(&msg)).await?;
                return Ok(Flow::Stop);
            }
            let preferred = kicked_resp
                .fallback
                .filter(|s| s != &from && self.proxy.cfg().servers.contains_key(s));

            if self
                .connect_first(&tries, Some(&from), preferred.as_deref())
                .await?
            {
                let to = self.current();
                self.message(&messages::kicked(&from, &reason, self.player.protocol, &to))
                    .await?;
                self.proxy.plugins().dispatch(
                    &Event::Connected {
                        player: self.player_json(),
                        server: to,
                        previous: Some(from),
                    },
                    self.proxy,
                );
                self.switch_client(true).await?;
                return Ok(Flow::Continue);
            }
            if let Some(b) = &mut self.backend {
                b.kicked = true;
            }
        } else if self.state == State::Play && p.id == self.ids.play_cb_commands {
            let cmds = self.proxy_commands();
            let out = match commands::inject_commands(&p.data, &cmds) {
                Some(data) => Packet::new(p.id, data),
                None => {
                    if !cmds.is_empty() {
                        tracing::debug!(
                            "unexpected command tree shape; proxy commands will not tab-complete"
                        );
                    }
                    p
                }
            };
            self.send_client(&out).await?;
            self.can_receive_chat = true;
            for text in std::mem::take(&mut self.pending_messages) {
                self.write_chat(&text).await?;
            }
            return Ok(Flow::Continue);
        } else if self.state == State::Config
            && p.id == self.ids.cfg_cb_disconnect
            && let Some(b) = &mut self.backend
        {
            b.kicked = true;
        }
        self.send_client(&p).await?;
        Ok(Flow::Continue)
    }

    /// Entity id rewriting and world tracking for a clientbound play packet.
    /// Returns true if the packet was consumed (a Login turned into a world swap).
    async fn play_packet_from_backend(&mut self, p: &mut Packet) -> Result<bool> {
        let Some(t) = &self.play else {
            return Ok(false);
        };
        let pp = t.pp;
        let protocol = self.player.protocol;
        if Some(p.id) == pp.cb_login {
            let login = swap::parse_login(&p.data, protocol)?;
            if std::mem::take(&mut self.swap_pending)
                && self.world.dimension.as_ref() == Some(&login.dimension)
            {
                let client_id = self.entity_map.client;
                for out in self.world.swap_packets(pp, protocol, client_id, &login)? {
                    self.send_client(&out).await?;
                }
                self.entity_map = EntityMap {
                    client: client_id,
                    server: login.entity_id,
                };
                if let Some(loaded) = pp.sb_player_loaded {
                    self.send_backend(&Packet::new(loaded, vec![])).await?;
                }
                if std::mem::take(&mut self.pending_swap_metric) {
                    self.proxy.metrics.switch(SwitchKind::ScreenFree);
                }
                tracing::debug!(
                    "{}: screen-free switch, entity id {} -> {}",
                    self.player.profile.name,
                    login.entity_id,
                    client_id
                );
                return Ok(true);
            }
            if std::mem::take(&mut self.pending_swap_metric) {
                self.proxy.metrics.switch(SwitchKind::Seamless);
            }
            // A real Login reaches the client: it now uses the server's id.
            self.entity_map = EntityMap::identity(login.entity_id);
        } else if let Some(layout) = t.cb.get(p.id) {
            swap::rewrite(p, layout, &self.entity_map);
        }
        self.world.observe(pp, protocol, self.entity_map.client, p);
        Ok(false)
    }

    async fn on_backend_closed(&mut self) -> Result<Flow> {
        let backend = self.backend.take().expect("backend present");
        if backend.kicked {
            return Ok(Flow::Stop); // the kick was forwarded to the client
        }
        tracing::info!(
            "{} lost connection to {}",
            self.player.profile.name,
            backend.name
        );
        if self.state == State::Play {
            let tries = self.proxy.expand_targets(&self.proxy.cfg().try_servers);
            if self
                .connect_first(&tries, Some(&backend.name), None)
                .await?
            {
                let to = self.current();
                self.message(&messages::went_down(&backend.name, &to))
                    .await?;
                self.proxy.plugins().dispatch(
                    &Event::Connected {
                        player: self.player_json(),
                        server: to,
                        previous: Some(backend.name),
                    },
                    self.proxy,
                );
                self.switch_client(true).await?;
                return Ok(Flow::Continue);
            }
        }
        self.disconnect(&messages::lost_connection(&backend.name))
            .await?;
        Ok(Flow::Stop)
    }

    // ---------------------------------------------------------------- switching

    fn first_candidate(&self, names: &[String], except: Option<&str>) -> Option<String> {
        let mut candidates: Vec<&String> = names
            .iter()
            .filter(|n| Some(n.as_str()) != except)
            .collect();
        let statuses = self.proxy.statuses.lock().unwrap();
        candidates.sort_by_key(|name| {
            statuses
                .get(name.as_str())
                .is_some_and(ping::Status::is_offline)
        });
        candidates.first().map(|s| (*s).clone())
    }

    /// Connects to the first reachable server in `names` (skipping `except`, trying
    /// `preferred` first if given) and makes it the pending backend. Servers known to be
    /// offline are tried last. Returns false if none could be reached.
    async fn connect_first(
        &mut self,
        names: &[String],
        except: Option<&str>,
        preferred: Option<&str>,
    ) -> Result<bool> {
        self.errors.clear();
        let mut rest: Vec<String> = names
            .iter()
            .filter(|n| Some(n.as_str()) != except && Some(n.as_str()) != preferred)
            .cloned()
            .collect();
        {
            let statuses = self.proxy.statuses.lock().unwrap();
            rest.sort_by_key(|name| {
                statuses
                    .get(name.as_str())
                    .is_some_and(ping::Status::is_offline)
            });
        }
        let mut candidates = Vec::with_capacity(rest.len() + 1);
        if let Some(pref) = preferred
            && Some(pref) != except
        {
            candidates.push(pref.to_string());
        }
        candidates.extend(rest);

        for name in candidates {
            match self.open_backend(&name).await {
                Ok(b) => {
                    self.backend = Some(b);
                    self.track_server();
                    return Ok(true);
                }
                Err(e) => {
                    tracing::warn!(
                        "{} could not connect to {name}: {e:#}",
                        self.player.profile.name
                    );
                    self.errors.push(format!("{name}: {e:#}"));
                }
            }
        }
        Ok(false)
    }

    async fn open_backend(&self, name: &str) -> Result<Backend> {
        let cfg = self.proxy.cfg();
        let addr = cfg.servers.get(name).context("unknown server")?;
        let conn = backend::connect(&cfg, addr, &self.player).await?;
        let Conn { reader, writer } = conn;
        let (task, rx) = spawn_reader(reader);
        Ok(Backend {
            name: name.to_owned(),
            writer,
            rx,
            _task: task,
            kicked: false,
        })
    }

    /// The new backend is in place (logged in, in configuration): move the client to it.
    async fn switch_client(&mut self, is_fallback: bool) -> Result<()> {
        self.can_receive_chat = false;
        self.pending_swap_metric = false;
        for p in self.leftovers.cleanup(&self.ids, self.player.protocol) {
            self.send_client(&p).await?;
        }
        if self.proxy.cfg().seamless_switch {
            match self.seamless().await? {
                Seamless::Done => {
                    // Turn the backend's Login into a world swap, if the client's world allows.
                    self.swap_pending = self.play.is_some() && self.world.dimension.is_some();
                    if is_fallback {
                        self.proxy.metrics.switch(SwitchKind::Fallback);
                    } else if self.swap_pending {
                        self.pending_swap_metric = true;
                    } else {
                        self.proxy.metrics.switch(SwitchKind::Seamless);
                    }
                    return Ok(());
                }
                Seamless::Fallback(packets) => {
                    tracing::info!(
                        "{}: seamless switch not possible, reconfiguring",
                        self.player.profile.name
                    );
                    self.settings_sent = true;
                    self.swallow_known_packs = packets
                        .iter()
                        .any(|p| Some(p.id) == self.ids.cfg_cb_known_packs);
                    self.pending_to_client = packets;
                }
            }
        }
        self.proxy.metrics.switch(if is_fallback {
            SwitchKind::Fallback
        } else {
            SwitchKind::Reconfigure
        });
        self.send_client(&Packet::new(self.ids.play_cb_start_config, vec![]))
            .await?;
        self.state = State::Switching;
        self.swap_pending = false;
        Ok(())
    }

    /// Runs the new backend's configuration phase without the client. If it sends the
    /// same registries the client already has, the client can stay in play and simply
    /// receive the backend's Login packet: no reconfiguration, no loading screen.
    async fn seamless(&mut self) -> Result<Seamless> {
        let ids = self.ids;
        let Some(expected) = self.client_registries else {
            return Ok(Seamless::Fallback(vec![]));
        };
        self.replay_client_settings().await?;
        let known_packs = self.known_packs.clone();
        let backend = self.backend.as_mut().expect("backend present");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut hash = Sha256::new();
        let mut buffered = Vec::new();
        loop {
            let p = match tokio::time::timeout_at(deadline, backend.rx.recv()).await {
                Err(_) => {
                    tracing::debug!("seamless: timed out waiting for the backend's configuration");
                    return Ok(Seamless::Fallback(buffered));
                }
                Ok(None) => return Ok(Seamless::Done), // gone: the main loop reports it
                Ok(Some(p)) => p,
            };
            let w = &mut backend.writer;
            if p.id == ids.cfg_cb_keepalive {
                let _ = w.write(&Packet::new(ids.cfg_sb_keepalive, p.data)).await;
            } else if p.id == ids.cfg_cb_ping {
                let _ = w.write(&Packet::new(ids.cfg_sb_pong, p.data)).await;
            } else if Some(p.id) == ids.cfg_cb_known_packs {
                let answer = known_packs.clone().unwrap_or_else(|| p.data.clone());
                let _ = w
                    .write(&Packet::new(ids.cfg_sb_known_packs.unwrap(), answer))
                    .await;
                // Kept in case we fall back: the client must see the request too, since the
                // registry data that follows depends on it. Its answer is then swallowed.
                buffered.push(p);
            } else if Some(p.id) == ids.cfg_cb_cookie_request {
                let key = p.reader().string(32767)?;
                let mut resp = Writer::new();
                resp.string(&key).bool(false);
                let _ = w
                    .write(&resp.packet(ids.cfg_sb_cookie_response.unwrap()))
                    .await;
            } else if p.id == ids.cfg_cb_finish {
                let got: [u8; 32] = hash.finalize().into();
                if got == expected {
                    let _ = w.write(&Packet::new(ids.cfg_sb_finish_ack, vec![])).await;
                    return Ok(Seamless::Done);
                }
                let ids_seen: Vec<String> = buffered
                    .iter()
                    .map(|p| format!("0x{:02X}({})", p.id, p.data.len()))
                    .collect();
                tracing::debug!(
                    "seamless: registries differ; backend sent {}",
                    ids_seen.join(" ")
                );
                buffered.push(p);
                return Ok(Seamless::Fallback(buffered));
            } else if p.id == ids.cfg_cb_disconnect {
                backend.kicked = true;
                buffered.push(p);
                return Ok(Seamless::Fallback(buffered));
            } else if p.id == ids.cfg_cb_resource_pack
                || Some(p.id) == ids.cfg_cb_show_dialog
                || Some(p.id) == ids.cfg_cb_code_of_conduct
            {
                // Needs the player to answer: let the real client handle the configuration.
                tracing::debug!("seamless: backend sent interactive packet 0x{:02X}", p.id);
                buffered.push(p);
                return Ok(Seamless::Fallback(buffered));
            } else {
                hash_registry_packet(&ids, &mut hash, &p);
                buffered.push(p);
            }
        }
    }

    async fn switch_to(&mut self, target: &str) -> Result<()> {
        let current = self.current();
        if !self.proxy.cfg().servers.contains_key(target) {
            return self.message(&messages::unknown_server(target)).await;
        }
        if current == target {
            return self.message(&messages::already_on(target)).await;
        }
        let resp = self.proxy.plugins().dispatch(
            &Event::Switch {
                player: self.player_json(),
                from: current.clone(),
                to: target.to_string(),
            },
            self.proxy,
        );
        if let Some(reason) = resp.cancel {
            return self.message(&messages::legacy(&reason)).await;
        }
        self.message(&messages::connecting(target)).await?;
        match self.open_backend(target).await {
            Ok(b) => {
                tracing::info!(
                    "{} switched {current} -> {target}",
                    self.player.profile.name
                );
                self.backend = Some(b); // drops (disconnects) the old backend
                self.track_server();
                self.proxy.plugins().dispatch(
                    &Event::Connected {
                        player: self.player_json(),
                        server: target.to_string(),
                        previous: Some(current),
                    },
                    self.proxy,
                );
                self.switch_client(false).await
            }
            Err(e) => {
                self.message(&messages::connect_failed(target, &format!("{e:#}")))
                    .await
            }
        }
    }

    // ---------------------------------------------------------------- commands

    fn has_perm(&self, node: &str, default: bool) -> bool {
        let cur = self.current();
        let srv = (!cur.is_empty()).then_some(cur.as_str());
        self.proxy
            .perms
            .check(self.player.profile.uuid, node, srv)
            .or(default)
    }

    fn player_json(&self) -> Value {
        let cur = self.current();
        make_player_json(
            self.player.profile.uuid,
            &self.player.profile.name,
            &self.player.addr.ip().to_string(),
            Some(&cur),
            self.player.protocol,
        )
    }

    fn proxy_commands(&self) -> Vec<String> {
        let mut cmds = Vec::new();
        if self.has_perm("sweep.command.server", true) {
            cmds.push("server".into());
        }
        if self.has_perm("sweep.command.send", false) {
            cmds.push("send".into());
        }
        if self.has_perm("sweep.command.glist", false) {
            cmds.push("glist".into());
        }
        if self.has_perm("sweep.command.alert", false) {
            cmds.push("alert".into());
        }
        if self.has_perm("sweep.command.perm", false) {
            cmds.push("perm".into());
        }
        for cmd in self.proxy.plugins().commands() {
            if cmd
                .permission
                .as_deref()
                .is_none_or(|p| self.has_perm(p, false))
            {
                cmds.push(cmd.name);
            }
        }
        cmds
    }

    /// Handles proxy commands. Returns true if the command was consumed.
    async fn try_proxy_command(&mut self, p: &Packet) -> Result<bool> {
        let mut r = p.reader();
        let command = r.string(32767)?;
        let trimmed = command.trim();
        let (cmd_raw, rest) = match trimmed.split_once(char::is_whitespace) {
            Some((c, r)) => (c, r.trim_start()),
            None => (trimmed, ""),
        };
        let cmd_lower = cmd_raw.to_ascii_lowercase();

        enum Kind {
            Server,
            Send,
            Glist,
            Alert,
            Perm,
            Plugin(crate::plugins::CommandInfo),
        }

        let kind = match cmd_lower.as_str() {
            "server" => Kind::Server,
            "send" => Kind::Send,
            "glist" => Kind::Glist,
            "alert" => Kind::Alert,
            "perm" => Kind::Perm,
            _ => match self
                .proxy
                .plugins()
                .commands()
                .into_iter()
                .find(|c| c.name.eq_ignore_ascii_case(cmd_raw))
            {
                Some(c) => Kind::Plugin(c),
                None => return Ok(false),
            },
        };

        if p.id == self.ids.play_sb_signed_command {
            self.acknowledge_chat(&mut r).await?;
        }

        match kind {
            Kind::Server => {
                if !self.has_perm("sweep.command.server", true) {
                    self.message(&messages::no_permission()).await?;
                    return Ok(true);
                }
                let mut args = rest.split_whitespace();
                match args.next() {
                    Some(target) => {
                        if !self.proxy.cfg().has_target(target) {
                            self.message(&messages::unknown_server(target)).await?;
                            return Ok(true);
                        }
                        if !self.has_perm(&format!("sweep.server.{target}"), true) {
                            self.message(&messages::no_server_permission(target))
                                .await?;
                            return Ok(true);
                        }
                        let Some(picked) = self.proxy.pick_target(target) else {
                            self.message(&messages::unknown_server(target)).await?;
                            return Ok(true);
                        };
                        if picked != target
                            && !self.has_perm(&format!("sweep.server.{picked}"), true)
                        {
                            self.message(&messages::no_server_permission(&picked))
                                .await?;
                            return Ok(true);
                        }
                        self.switch_to(&picked).await?;
                    }
                    None => {
                        let cfg = self.proxy.cfg();
                        let entries: Vec<messages::ServerEntry<'_>> = cfg
                            .servers
                            .keys()
                            .filter(|name| self.has_perm(&format!("sweep.server.{name}"), true))
                            .map(|name| messages::ServerEntry {
                                name,
                                players: self.proxy.server_players(name),
                                offline: self.proxy.status(name).is_some_and(|s| s.is_offline()),
                            })
                            .collect();
                        let msg = messages::server_list(&self.current(), &entries);
                        self.message(&msg).await?;
                    }
                }
            }
            Kind::Send => {
                if !self.has_perm("sweep.command.send", false) {
                    self.message(&messages::no_permission()).await?;
                    return Ok(true);
                }
                let lines = console::cmd_send(self.proxy, rest);
                if !lines.is_empty() {
                    self.message(&messages::command_lines(&lines)).await?;
                }
            }
            Kind::Glist => {
                if !self.has_perm("sweep.command.glist", false) {
                    self.message(&messages::no_permission()).await?;
                    return Ok(true);
                }
                let lines = console::cmd_list(self.proxy);
                if !lines.is_empty() {
                    self.message(&messages::command_lines(&lines)).await?;
                }
            }
            Kind::Alert => {
                if !self.has_perm("sweep.command.alert", false) {
                    self.message(&messages::no_permission()).await?;
                    return Ok(true);
                }
                let lines = console::cmd_alert(self.proxy, rest);
                if !lines.is_empty() {
                    self.message(&messages::command_lines(&lines)).await?;
                }
            }
            Kind::Perm => {
                if !self.has_perm("sweep.command.perm", false) {
                    self.message(&messages::no_permission()).await?;
                    return Ok(true);
                }
                let args: Vec<&str> = rest.split_whitespace().collect();
                let lines = admin::perm_command(&self.proxy.perms, &args).await;
                if !lines.is_empty() {
                    self.message(&messages::command_lines(&lines)).await?;
                }
            }
            Kind::Plugin(cmd) => {
                if let Some(perm) = &cmd.permission
                    && !self.has_perm(perm, false)
                {
                    self.message(&messages::no_permission()).await?;
                    return Ok(true);
                }
                let args: Vec<String> = rest.split_whitespace().map(str::to_string).collect();
                let resp = self.proxy.plugins().dispatch(
                    &Event::Command {
                        player: Some(self.player_json()),
                        command: cmd.name,
                        args,
                    },
                    self.proxy,
                );
                if let Some(reply) = resp.reply {
                    self.message(&messages::legacy(&reply)).await?;
                }
            }
        }
        Ok(true)
    }

    /// Answers tab-completion for permitted proxy commands. Returns true if handled.
    async fn try_suggest(&mut self, p: &Packet) -> Result<bool> {
        let mut r = p.reader();
        let transaction = r.varint()?;
        let text = r.string(32500)?;
        let Some(body) = text.strip_prefix('/') else {
            return Ok(false);
        };
        let Some((cmd_raw, rest)) = body.split_once(' ') else {
            return Ok(false);
        };
        let cmd_lower = cmd_raw.to_ascii_lowercase();

        if cmd_lower == "server" {
            if !self.has_perm("sweep.command.server", true) {
                return Ok(false);
            }
            let start = text.len() - rest.len();
            let current = self.current();
            let cfg = self.proxy.cfg();
            let matches: Vec<(String, bool)> = if rest.contains(' ') {
                vec![]
            } else {
                let prefix = rest.to_lowercase();
                let mut items: Vec<(String, bool)> = cfg
                    .servers
                    .keys()
                    .filter(|n| {
                        n.to_lowercase().starts_with(&prefix)
                            && self.has_perm(&format!("sweep.server.{n}"), true)
                    })
                    .map(|n| {
                        let offline = self.proxy.status(n).is_some_and(|s| s.is_offline());
                        (n.clone(), offline)
                    })
                    .collect();
                for (group, group_members) in &cfg.groups.groups {
                    if group.to_lowercase().starts_with(&prefix)
                        && self.has_perm(&format!("sweep.server.{group}"), true)
                    {
                        let all_offline = group_members
                            .iter()
                            .all(|m| self.proxy.status(m).is_some_and(|s| s.is_offline()));
                        items.push((group.clone(), all_offline));
                    }
                }
                items.sort_by(|a, b| a.0.cmp(&b.0));
                items
            };
            let mut w = Writer::new();
            w.varint(transaction)
                .varint(start as i32)
                .varint(rest.len() as i32)
                .varint(matches.len() as i32);
            for (name, offline) in matches {
                let tooltip = messages::suggestion_tooltip(name == current, offline)
                    .encode(self.player.protocol);
                w.string(&name).bool(true).bytes(&tooltip);
            }
            self.send_client(&w.packet(self.ids.play_cb_suggestions))
                .await?;
            return Ok(true);
        }

        let (args, prefix_len) = split_suggest_args(rest);
        let start = text.len() - prefix_len;

        let suggestions: Option<Vec<String>> = match cmd_lower.as_str() {
            "send" => {
                if !self.has_perm("sweep.command.send", false) {
                    return Ok(false);
                }
                let prefix = args.last().copied().unwrap_or("").to_ascii_lowercase();
                let list = match args.len() {
                    1 => {
                        let mut candidates: Vec<String> = self
                            .proxy
                            .player_list()
                            .into_iter()
                            .map(|(n, _)| n)
                            .collect();
                        candidates.push("all".into());
                        candidates.sort();
                        candidates.dedup();
                        candidates
                            .into_iter()
                            .filter(|c| c.to_ascii_lowercase().starts_with(&prefix))
                            .collect()
                    }
                    2 => {
                        let cfg = self.proxy.cfg();
                        let mut targets: Vec<String> = cfg
                            .servers
                            .keys()
                            .chain(cfg.groups.groups.keys())
                            .filter(|s| s.to_ascii_lowercase().starts_with(&prefix))
                            .cloned()
                            .collect();
                        targets.sort();
                        targets
                    }
                    _ => Vec::new(),
                };
                Some(list)
            }
            "perm" => {
                if !self.has_perm("sweep.command.perm", false) {
                    return Ok(false);
                }
                let online: Vec<String> = self
                    .proxy
                    .player_list()
                    .into_iter()
                    .map(|(n, _)| n)
                    .collect();
                Some(admin::perm_suggestions(&self.proxy.perms, &online, &args))
            }
            "glist" => self.has_perm("sweep.command.glist", false).then(Vec::new),
            "alert" => self.has_perm("sweep.command.alert", false).then(Vec::new),
            _ => {
                let cmd = self
                    .proxy
                    .plugins()
                    .commands()
                    .into_iter()
                    .find(|c| c.name.eq_ignore_ascii_case(cmd_raw));
                match cmd {
                    Some(c) => {
                        if let Some(perm) = &c.permission
                            && !self.has_perm(perm, false)
                        {
                            return Ok(false);
                        }
                        let resp = self.proxy.plugins().dispatch(
                            &Event::TabComplete {
                                player: self.player_json(),
                                command: c.name,
                                args: args.into_iter().map(str::to_string).collect(),
                            },
                            self.proxy,
                        );
                        Some(resp.suggestions.unwrap_or_default())
                    }
                    None => None,
                }
            }
        };

        let Some(matches) = suggestions else {
            return Ok(false);
        };
        let mut w = Writer::new();
        w.varint(transaction)
            .varint(start as i32)
            .varint(prefix_len as i32)
            .varint(matches.len() as i32);
        for item in matches {
            w.string(&item).bool(false);
        }
        self.send_client(&w.packet(self.ids.play_cb_suggestions))
            .await?;
        Ok(true)
    }

    fn current(&self) -> String {
        self.backend
            .as_ref()
            .map(|b| b.name.clone())
            .unwrap_or_default()
    }

    fn track_server(&self) {
        let server = self.current();
        if let Some(entry) = self
            .proxy
            .players
            .lock()
            .unwrap()
            .get_mut(&self.player.profile.uuid)
        {
            entry.server = server;
        }
    }

    /// The backend tracks which chat messages the client has seen; when we swallow a
    /// signed command we forward its acknowledgement so that tracking stays in sync.
    async fn acknowledge_chat(&mut self, r: &mut Reader<'_>) -> Result<()> {
        r.i64()?; // timestamp
        r.i64()?; // salt
        let signatures = r.varint()?;
        for _ in 0..signatures {
            r.string(16)?;
            r.bytes(256)?;
        }
        let offset = r.varint()?;
        if offset > 0 {
            let mut w = Writer::new();
            w.varint(offset);
            self.send_backend(&w.packet(self.ids.play_sb_chat_ack))
                .await?;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- output

    async fn message(&mut self, text: &Text) -> Result<()> {
        if self.state != State::Play || !self.can_receive_chat {
            self.pending_messages.push(text.clone());
            return Ok(());
        }
        self.write_chat(text).await
    }

    async fn write_chat(&mut self, text: &Text) -> Result<()> {
        let data = with_overlay(text.encode(self.player.protocol));
        self.send_client(&Packet::new(self.ids.play_cb_system_chat, data))
            .await
    }

    async fn disconnect(&mut self, text: &Text) -> Result<()> {
        self.proxy.metrics.kick();
        let id = match self.state {
            State::Config => self.ids.cfg_cb_disconnect,
            State::Play | State::Switching => self.ids.play_cb_disconnect,
        };
        let _ = self
            .send_client(&Packet::new(id, text.encode(self.player.protocol)))
            .await;
        Ok(())
    }
}

fn split_suggest_args(rest: &str) -> (Vec<&str>, usize) {
    if rest.is_empty() || rest.ends_with(char::is_whitespace) {
        let mut args: Vec<&str> = rest.split_whitespace().collect();
        args.push("");
        (args, 0)
    } else {
        let args: Vec<&str> = rest.split_whitespace().collect();
        let prefix_len = args.last().map_or(0, |s| s.len());
        (args, prefix_len)
    }
}

/// System chat payload: component followed by the "overlay" (action bar) flag.
fn with_overlay(mut component: Vec<u8>) -> Vec<u8> {
    component.push(0);
    component
}
