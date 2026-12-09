//! A player's connection: handshake, status, login, then relaying between the client
//! and its current backend, with server switching via the configuration phase.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use hmac::{Hmac, Mac};
use rand::{Rng, RngCore};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::timeout;
use uuid::Uuid;

use crate::gui;

use crate::admin;
use crate::anticheat::{self, AntiCheatState, world::World as AntiCheatWorld};
use crate::auth::{self, KeyPair, Profile, Property};
use crate::backend::{self, Player};
use crate::balance;
use crate::bungeecord;
use crate::codec::{self, Conn, NonBlockingWriteErr, PacketReader, PacketWriter, RawPacket};
use crate::commands;
use crate::component::Text;
use crate::config::Config;
use crate::console;
use crate::floodgate::{self, FloodgateData, FloodgateError};
use crate::hud;
use crate::items::GuiItem;
use crate::limbo;
use crate::limits::Limiter;
use crate::messages;
use crate::metrics::{Metrics, Snapshot, SwitchKind};
use crate::npc;
use crate::packets::{self, PlayPackets};
use crate::perms::{Node as PermNode, Permissions};
use crate::ping;
use crate::plugins::{DisableReason, EnableReason, Event, Host, MessageSide, PluginInfo, Plugins};
use crate::protocol::{Packet, Reader, Writer};
use crate::proxy_protocol;
use crate::seamless::{self as swap, EntityMap, LayoutTable, WorldTracker};
use crate::tab;
use crate::vanish;
use crate::versions::{self, Ids, p};
use crate::world::Leftovers;

/// Runtime-toggleable proxy subsystems controlled via `feature disable|enable`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feature {
    AntiCheat,
    Vanish,
    Plugins,
    Limbo,
}

impl Feature {
    pub const ALL: [Self; 4] = [Self::AntiCheat, Self::Vanish, Self::Plugins, Self::Limbo];

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "anticheat" | "ac" => Some(Self::AntiCheat),
            "vanish" => Some(Self::Vanish),
            "plugins" => Some(Self::Plugins),
            "limbo" => Some(Self::Limbo),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AntiCheat => "anticheat",
            Self::Vanish => "vanish",
            Self::Plugins => "plugins",
            Self::Limbo => "limbo",
        }
    }
}

struct FeatureSwitches {
    anticheat: AtomicBool,
    vanish: AtomicBool,
    plugins: AtomicBool,
    limbo: AtomicBool,
}

impl Default for FeatureSwitches {
    fn default() -> Self {
        Self {
            anticheat: AtomicBool::new(true),
            vanish: AtomicBool::new(true),
            plugins: AtomicBool::new(true),
            limbo: AtomicBool::new(true),
        }
    }
}

pub struct Proxy {
    cfg: std::sync::RwLock<Arc<Config>>,
    cfg_epoch: AtomicU64,
    anticheat_enabled: AtomicBool,
    ac_world_tracking: AtomicBool,
    vanish_enabled: AtomicBool,
    /// Where `reload` reads the config from (None in tests).
    config_path: Option<PathBuf>,
    pub keys: KeyPair,
    pub http: reqwest::Client,
    plugin_http: reqwest::Client,
    self_ref: OnceLock<Weak<Proxy>>,
    runtime_handle: OnceLock<tokio::runtime::Handle>,
    /// Sent in Login Success since 26.2.
    pub session_id: Uuid,
    pub perms: Arc<Permissions>,
    pub limiter: Limiter,
    pub metrics: Arc<Metrics>,
    plugins: std::sync::RwLock<Arc<Plugins>>,
    empty_plugins: Arc<Plugins>,
    features: FeatureSwitches,
    startup_enabled: AtomicBool,
    shutdown_disabled: AtomicBool,
    plugin_op_lock: tokio::sync::Mutex<()>,
    init_instances: Mutex<HashMap<String, u64>>,
    seen_plugin_files: Mutex<HashMap<String, (SystemTime, u64)>>,
    players: Mutex<HashMap<Uuid, PlayerEntry>>,
    joining: Mutex<HashMap<Uuid, JoiningEntry>>,
    login_holds: Mutex<HashMap<Uuid, LoginHold>>,
    /// Latest ping result per server name (filled by crate::ping).
    pub statuses: Mutex<BTreeMap<String, ping::Status>>,
    timers: Mutex<HashMap<String, HashMap<String, TimerEntry>>>,
    next_http_id: AtomicU64,
    http_inflight: Mutex<HashMap<String, HashMap<u64, u64>>>,
    console_tx: mpsc::Sender<String>,
    console_rx: Mutex<Option<mpsc::Receiver<String>>>,
    data_cache: Mutex<HashMap<String, serde_json::Map<String, Value>>>,
    data_tmp_seq: AtomicU64,
    looks: tab::Looks,
    global_groups: std::sync::RwLock<Option<Vec<Vec<String>>>>,
    /// Last shared tab entry per player, reused while unchanged so sessions can skip it
    /// by pointer comparison.
    global_entries: Mutex<HashMap<Uuid, Arc<tab::Entry>>>,
    global_dirty: AtomicBool,
    global_active: AtomicBool,
    ping_dirty: AtomicBool,
    last_ping_sync: Mutex<Option<Instant>>,
    hud: Mutex<hud::HudState>,
    hud_dirty: AtomicBool,
    hud_interval_ms: AtomicU64,
    last_hud_render: Mutex<Option<Instant>>,
    next_session_seq: AtomicU64,
    next_gui_seq: AtomicU64,
    npcs: std::sync::RwLock<HashMap<(String, String), NpcEntry>>,
    pending_skins: Mutex<HashMap<(String, String), u64>>,
    next_skin_req_id: AtomicU64,
    skin_cache: Mutex<HashMap<String, SkinCacheEntry>>,
    fetch_skins: bool,
    pub limbo: limbo::CaptureStore,
    limbo_ka_interval_ms: AtomicU64,
    limbo_ka_timeout_ms: AtomicU64,
    resume_key: [u8; 32],
    active_connections: AtomicUsize,
    pre_login_connections: AtomicUsize,
    pre_login_buffer_bytes: AtomicUsize,
    connections_notify: tokio::sync::Notify,
    restarting: AtomicBool,
    restarting_watch: tokio::sync::watch::Sender<bool>,
    restart_tx: OnceLock<mpsc::Sender<()>>,
    control_socket_path: OnceLock<PathBuf>,
    ac_logger: anticheat::AcLogger,
    ac_log_rx: Mutex<Option<mpsc::Receiver<(PathBuf, anticheat::AcLogEntry)>>>,
    perm_epoch: AtomicU64,
    pub vanish: vanish::VanishStore,
    last_vanish_actionbar: Mutex<Option<Instant>>,
}

#[derive(Clone, Debug)]
struct TrackedPosition {
    world: Option<String>,
    x: f64,
    y: f64,
    z: f64,
    yaw: f32,
    pitch: f32,
}

struct SkinCacheEntry {
    skin: npc::Skin,
    fetched_at: Instant,
}

struct SpawnedNpc {
    npc: Arc<npc::Npc>,
    yaw_b: i8,
    pitch_b: i8,
}

struct NpcEntry {
    npc: Arc<npc::Npc>,
    instance_id: Option<u64>,
}

struct TimerEntry {
    due: Instant,
    interval: Option<Duration>,
    instance_id: Option<u64>,
}

/// Tracks a player placed in fallback limbo so they can be automatically reconnected
/// when their previous/preferred backend or a `try` server recovers.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LimboFallback {
    target: Option<String>,
    host: String,
}

/// Chooses which recovered backend (if any) a fallback-limbo player should reconnect to.
/// Prefers the player's specific `target` (previous/preferred server), then falls back to
/// their `forced_hosts` and `try` list (expanding server groups).
fn pick_limbo_reconnect_target(
    cfg: &Config,
    fb: &LimboFallback,
    recovered: &[String],
) -> Option<String> {
    if let Some(target) = &fb.target
        && recovered.iter().any(|r| r == target)
    {
        return Some(target.clone());
    }
    for entry in cfg.servers_for(&fb.host) {
        if recovered.iter().any(|r| r == &entry) {
            return Some(entry);
        }
        if let Some(members) = balance::members(&cfg.groups, &entry) {
            for member in members {
                if recovered.iter().any(|r| r == member) {
                    return Some(member.clone());
                }
            }
        }
    }
    None
}

struct PlayerEntry {
    name: String,
    ip: String,
    addr: SocketAddr,
    protocol: i32,
    server: String,
    limbo_fallback: Option<LimboFallback>,
    properties: Arc<Vec<Property>>,
    ping: Arc<AtomicU32>,
    in_play: Arc<AtomicBool>,
    position: Arc<Mutex<Option<TrackedPosition>>>,
    session_seq: u64,
    control: mpsc::UnboundedSender<Control>,
    open_gui: Option<gui::OpenGuiMeta>,
    bedrock: Option<FloodgateData>,
    ac_snapshot: Arc<Mutex<anticheat::AcSnapshot>>,
    ac_alerts_enabled: bool,
}

struct JoiningEntry {
    session_seq: u64,
    name: String,
    ip: String,
    protocol: i32,
    bedrock: Option<FloodgateData>,
}

struct LoginHold {
    pending: Vec<String>,
    deny: Option<String>,
    notify: Arc<tokio::sync::Notify>,
}

const DEFAULT_HTTP_TIMEOUT_MS: u64 = 5_000;
const MAX_HTTP_TIMEOUT_MS: u64 = 30_000;
const MAX_HTTP_INFLIGHT_PER_PLUGIN: usize = 32;
const MAX_HTTP_BODY_BYTES: usize = 64 * 1024;
const MAX_LOGIN_HOLD_MS: u64 = 10_000;
const MAX_NPCS_PER_PLUGIN: usize = 256;
const MAX_NPC_ID_CHARS: usize = 64;
const MAX_NPC_HOLOGRAM_LINES: usize = 8;
const MAX_SKIN_CACHE: usize = 512;
const SKIN_CACHE_TTL: Duration = Duration::from_secs(6 * 3600);
const NPC_RIGHT_CLICK_DEBOUNCE: Duration = Duration::from_millis(100);
pub(crate) const CONSOLE_COMMAND_QUEUE_CAPACITY: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundCategory {
    Master,
    Music,
    Record,
    Weather,
    Block,
    Hostile,
    Neutral,
    Player,
    Ambient,
    Voice,
    Ui,
}

impl SoundCategory {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "master" => Some(Self::Master),
            "music" => Some(Self::Music),
            "record" => Some(Self::Record),
            "weather" => Some(Self::Weather),
            "block" => Some(Self::Block),
            "hostile" => Some(Self::Hostile),
            "neutral" => Some(Self::Neutral),
            "player" => Some(Self::Player),
            "ambient" => Some(Self::Ambient),
            "voice" => Some(Self::Voice),
            "ui" => Some(Self::Ui),
            _ => None,
        }
    }

    fn wire_id(self, protocol: i32) -> i32 {
        match self {
            Self::Master => 0,
            Self::Music => 1,
            Self::Record => 2,
            Self::Weather => 3,
            Self::Block => 4,
            Self::Hostile => 5,
            Self::Neutral => 6,
            Self::Player => 7,
            Self::Ambient => 8,
            Self::Voice => 9,
            Self::Ui => {
                if protocol < p::V1_21_6 {
                    0
                } else {
                    10
                }
            }
        }
    }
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
    TabHeaderFooter {
        header: Option<Text>,
        footer: Option<Text>,
    },
    LookChanged(Uuid, tab::Look),
    TabGlobal(Vec<Arc<tab::Entry>>),
    BossBar {
        key: String,
        bar: Option<tab::Bar>,
    },
    Sidebar(Option<(Text, Vec<Text>)>),
    Title {
        title: Option<Text>,
        subtitle: Option<Text>,
        times: Option<(i32, i32, i32)>,
    },
    TitleClear,
    ActionBar(Text),
    Sound {
        sound: String,
        category: SoundCategory,
        volume: f32,
        pitch: f32,
    },
    StopSound {
        sound: Option<String>,
        category: Option<SoundCategory>,
    },
    GuiOpen {
        seq: u64,
        plugin: String,
        id: String,
        title: Text,
        rows: u8,
        items: Vec<Option<GuiItem>>,
    },
    GuiSet {
        seq: u64,
        updates: Vec<(usize, Option<GuiItem>)>,
    },
    GuiClose {
        seq: u64,
    },
    NpcChanged(Arc<npc::Npc>),
    NpcRemoved {
        plugin: String,
        id: String,
    },
    RefreshCommands,
    Transfer {
        host: String,
        port: u16,
    },
    Restart,
    #[cfg(test)]
    InspectAcWorld(Box<dyn FnOnce(&AntiCheatWorld) + Send>),
    AntiCheatReset {
        check: Option<String>,
    },
    AntiCheatExempt {
        until: Option<Instant>,
        check: Option<String>,
    },
    VanishChanged {
        uuid: Uuid,
        vanished: bool,
        profile: vanish::VanishPlayerProfile,
    },
    VanishPlayerLeft(Uuid),
}

impl Proxy {
    pub fn new(cfg: Config, config_path: Option<PathBuf>, perms: Arc<Permissions>) -> Result<Self> {
        let mut resume_key = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut resume_key);
        let limiter = Limiter::new(&cfg.limits);
        let (console_tx, console_rx) = mpsc::channel(CONSOLE_COMMAND_QUEUE_CAPACITY);
        let (ac_logger, ac_log_rx) =
            anticheat::AcLogger::new(anticheat::staff::AC_LOG_CHANNEL_CAPACITY);
        let (restarting_watch, _) = tokio::sync::watch::channel(false);
        let vanish_path = if cfg.vanish.storage_file.trim().is_empty() {
            None
        } else {
            let base = match config_path.as_deref().and_then(Path::parent) {
                Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
                _ => {
                    let p = Path::new(&cfg.plugins_dir);
                    if p.is_absolute()
                        && let Some(parent) = p.parent()
                    {
                        parent.to_path_buf()
                    } else {
                        PathBuf::from(".")
                    }
                }
            };
            Some(base.join(&cfg.vanish.storage_file))
        };
        let vanish = vanish::VanishStore::open(vanish_path);
        let plugins_cfg = cfg.plugins.clone();
        let runtime_handle = OnceLock::new();
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            let _ = runtime_handle.set(h);
        }
        let anticheat_enabled = cfg.anticheat.enabled;
        let ac_world_tracking = cfg.anticheat.enabled && cfg.anticheat.world_tracking;
        let vanish_enabled = cfg.vanish.enabled;
        let proxy = Self {
            cfg: std::sync::RwLock::new(Arc::new(cfg)),
            cfg_epoch: AtomicU64::new(0),
            anticheat_enabled: AtomicBool::new(anticheat_enabled),
            ac_world_tracking: AtomicBool::new(ac_world_tracking),
            vanish_enabled: AtomicBool::new(vanish_enabled),
            config_path,
            keys: KeyPair::generate()?,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()?,
            plugin_http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()?,
            self_ref: OnceLock::new(),
            runtime_handle,
            session_id: Uuid::new_v4(),
            perms,
            limiter,
            metrics: Arc::new(Metrics::new()),
            plugins: std::sync::RwLock::new(Arc::new(Plugins::with_config(plugins_cfg))),
            empty_plugins: Arc::new(Plugins::none()),
            features: FeatureSwitches::default(),
            startup_enabled: AtomicBool::new(false),
            shutdown_disabled: AtomicBool::new(false),
            plugin_op_lock: tokio::sync::Mutex::new(()),
            init_instances: Mutex::new(HashMap::new()),
            seen_plugin_files: Mutex::new(HashMap::new()),
            players: Mutex::new(HashMap::new()),
            joining: Mutex::new(HashMap::new()),
            login_holds: Mutex::new(HashMap::new()),
            statuses: Mutex::new(BTreeMap::new()),
            timers: Mutex::new(HashMap::new()),
            next_http_id: AtomicU64::new(1),
            http_inflight: Mutex::new(HashMap::new()),
            console_tx,
            console_rx: Mutex::new(Some(console_rx)),
            data_cache: Mutex::new(HashMap::new()),
            data_tmp_seq: AtomicU64::new(0),
            looks: tab::Looks::default(),
            global_groups: std::sync::RwLock::new(None),
            global_entries: Mutex::new(HashMap::new()),
            global_dirty: AtomicBool::new(false),
            global_active: AtomicBool::new(false),
            ping_dirty: AtomicBool::new(false),
            last_ping_sync: Mutex::new(None),
            hud: Mutex::new(hud::HudState::default()),
            hud_dirty: AtomicBool::new(false),
            hud_interval_ms: AtomicU64::new(hud::DEFAULT_REFRESH_MS),
            last_hud_render: Mutex::new(None),
            next_session_seq: AtomicU64::new(1),
            next_gui_seq: AtomicU64::new(1),
            npcs: std::sync::RwLock::new(HashMap::new()),
            pending_skins: Mutex::new(HashMap::new()),
            next_skin_req_id: AtomicU64::new(1),
            skin_cache: Mutex::new(HashMap::new()),
            fetch_skins: !cfg!(test),
            limbo: limbo::CaptureStore::default(),
            limbo_ka_interval_ms: AtomicU64::new(limbo::KEEPALIVE_INTERVAL.as_millis() as u64),
            limbo_ka_timeout_ms: AtomicU64::new(limbo::KEEPALIVE_TIMEOUT.as_millis() as u64),
            resume_key,
            active_connections: AtomicUsize::new(0),
            pre_login_connections: AtomicUsize::new(0),
            pre_login_buffer_bytes: AtomicUsize::new(0),
            connections_notify: tokio::sync::Notify::new(),
            restarting: AtomicBool::new(false),
            restarting_watch,
            restart_tx: OnceLock::new(),
            control_socket_path: OnceLock::new(),
            ac_logger,
            ac_log_rx: Mutex::new(Some(ac_log_rx)),
            perm_epoch: AtomicU64::new(0),
            vanish,
            last_vanish_actionbar: Mutex::new(None),
        };
        proxy.limbo.load_from_dir(&proxy.limbo_dir());
        Ok(proxy)
    }

    pub fn set_resume_key(&mut self, key: [u8; 32]) {
        self.resume_key = key;
    }

    pub fn resume_key(&self) -> [u8; 32] {
        self.resume_key
    }

    pub fn set_restart_tx(&self, tx: mpsc::Sender<()>) {
        let _ = self.restart_tx.set(tx);
    }

    pub fn set_control_socket_path(&self, path: PathBuf) {
        let _ = self.control_socket_path.set(path);
    }

    pub fn cleanup_control_socket(&self) {
        if let Some(path) = self.control_socket_path.get() {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Triggers a zero-downtime restart if a restart handler is registered and not already running.
    pub fn request_restart(&self) -> bool {
        if self.restarting.swap(true, Ordering::AcqRel) {
            return false;
        }
        if let Some(tx) = self.restart_tx.get()
            && tx.try_send(()).is_ok()
        {
            true
        } else {
            self.restarting.store(false, Ordering::Release);
            false
        }
    }

    /// Re-enables normal operation after a failed restart exec.
    pub fn cancel_restart(&self) {
        self.restarting_watch.send_replace(false);
        self.restarting.store(false, Ordering::Release);
    }

    /// Signals all active connections to drain (sending resume cookies + transfers to 1.20.5+
    /// players in play, disconnecting everyone else) and waits until all connections close or
    /// `max_wait` elapses.
    pub async fn drain_for_restart(&self, max_wait: Duration) {
        self.restarting_watch.send_replace(true);
        self.broadcast(|| Control::Restart);
        let deadline = tokio::time::Instant::now() + max_wait;
        loop {
            let notified = self.connections_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.active_connections.load(Ordering::Acquire) == 0 {
                break;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                tracing::warn!(
                    "restart drain timed out with {} connection(s) still open",
                    self.active_connections.load(Ordering::Relaxed)
                );
                break;
            }
        }
    }

    fn track_connection(&self) -> ActiveConnGuard<'_> {
        self.active_connections.fetch_add(1, Ordering::AcqRel);
        ActiveConnGuard(self)
    }

    fn subscribe_restart(&self) -> tokio::sync::watch::Receiver<bool> {
        self.restarting_watch.subscribe()
    }

    fn record_plugin_config_stamp(&self, plugin_name: &str) {
        let cfg_file = format!("{plugin_name}.toml");
        let path = self.plugins_dir().join(&cfg_file);
        if let Ok(meta) = std::fs::metadata(&path)
            && meta.is_file()
            && let Ok(modified) = meta.modified()
        {
            self.seen_plugin_files
                .lock()
                .unwrap()
                .insert(cfg_file, (modified, meta.len()));
        }
    }

    pub fn set_plugins(&self, plugins: Plugins) {
        let stamps = plugins.file_stamps();
        let names: Vec<String> = plugins.list().into_iter().map(|(name, _)| name).collect();
        {
            let mut seen = self.seen_plugin_files.lock().unwrap();
            for (file, mtime, len) in stamps {
                seen.insert(file, (mtime, len));
            }
        }
        for name in &names {
            self.record_plugin_config_stamp(name);
        }
        *self.plugins.write().unwrap() = Arc::new(plugins);
        self.probe_all_backends();
    }

    pub fn loaded_plugins(&self) -> Arc<Plugins> {
        self.plugins.read().unwrap().clone()
    }

    pub fn plugins(&self) -> Arc<Plugins> {
        if !self.features.plugins.load(Ordering::Relaxed) {
            return Arc::clone(&self.empty_plugins);
        }
        self.plugins.read().unwrap().clone()
    }

    /// Returns whether `feature` is enabled by the runtime kill switch.
    pub fn feature_enabled(&self, feature: Feature) -> bool {
        match feature {
            Feature::AntiCheat => self.features.anticheat.load(Ordering::Relaxed),
            Feature::Vanish => self.features.vanish.load(Ordering::Relaxed),
            Feature::Plugins => self.features.plugins.load(Ordering::Relaxed),
            Feature::Limbo => self.features.limbo.load(Ordering::Relaxed),
        }
    }

    /// Enables or disables `feature` at runtime without restarting. Returns the previous state.
    pub fn set_feature_enabled(&self, feature: Feature, enabled: bool) -> bool {
        let prev = match feature {
            Feature::AntiCheat => self.features.anticheat.swap(enabled, Ordering::AcqRel),
            Feature::Vanish => self.features.vanish.swap(enabled, Ordering::AcqRel),
            Feature::Plugins => self.features.plugins.swap(enabled, Ordering::AcqRel),
            Feature::Limbo => self.features.limbo.swap(enabled, Ordering::AcqRel),
        };
        if prev != enabled {
            if matches!(feature, Feature::Vanish | Feature::Plugins) {
                self.mark_global_dirty();
                self.mark_hud_dirty();
                self.broadcast(|| Control::RefreshCommands);
            }
            if matches!(feature, Feature::Limbo) && enabled {
                self.probe_all_backends();
            }
        }
        prev
    }

    /// Returns whether vanish is active (both configured and not kill-switched off).
    #[inline]
    pub fn vanish_enabled(&self) -> bool {
        self.feature_enabled(Feature::Vanish) && self.vanish_enabled.load(Ordering::Relaxed)
    }

    /// Number of currently open pre-login connections (handshake/status/login).
    pub fn pre_login_connections(&self) -> usize {
        self.pre_login_connections.load(Ordering::Acquire)
    }

    /// Estimated read-buffer bytes accounted to currently open pre-login connections.
    pub fn pre_login_buffer_bytes(&self) -> usize {
        self.pre_login_buffer_bytes.load(Ordering::Acquire)
    }

    pub fn host_arc(&self) -> Option<Arc<dyn Host>> {
        self.self_ref
            .get()
            .and_then(Weak::upgrade)
            .map(|p| p as Arc<dyn Host>)
    }

    fn runtime_handle(&self) -> Option<tokio::runtime::Handle> {
        tokio::runtime::Handle::try_current()
            .ok()
            .or_else(|| self.runtime_handle.get().cloned())
    }

    /// Dispatches a plugin event asynchronously (awaited events wait up to `event_timeout_ms`;
    /// pure notifications return immediately via fire-and-forget).
    pub async fn dispatch_plugin(&self, event: &Event) -> crate::plugins::Response {
        let Some(host) = self.host_arc() else {
            return crate::plugins::Response::default();
        };
        self.plugins().dispatch(event, host).await
    }

    /// Dispatches a `login` event to all subscribed plugins asynchronously.
    pub async fn dispatch_plugin_login(
        &self,
        event: &Event,
    ) -> (crate::plugins::Response, Vec<(String, u64)>) {
        let Some(host) = self.host_arc() else {
            return (crate::plugins::Response::default(), Vec::new());
        };
        self.plugins().dispatch_login(event, host).await
    }

    /// Enqueues a fire-and-forget plugin notification without awaiting execution.
    pub fn notify_plugin(&self, event: &Event) {
        if let Some(host) = self.host_arc() {
            self.plugins().notify(event, host);
        }
    }

    /// Enqueues a fire-and-forget notification for a single named plugin without awaiting.
    pub fn notify_plugin_to(&self, plugin: &str, event: &Event) {
        if let Some(host) = self.host_arc() {
            self.plugins().notify_to(plugin, event, host);
        }
    }

    /// Delivers `{"event":"enable","reason":"startup"}` once to all subscribed plugins
    /// in load order after proxy startup is ready (fire-and-forget).
    pub fn dispatch_startup_enable(&self) {
        if self.startup_enabled.swap(true, Ordering::AcqRel) {
            return;
        }
        self.notify_plugin(&Event::Enable {
            reason: EnableReason::Startup,
        });
    }

    /// Delivers `{"event":"disable","reason":"shutdown"}` once to all subscribed plugins
    /// and cleanly shuts down their worker threads right before the proxy shuts down.
    pub async fn dispatch_shutdown_disable(&self) {
        if self.shutdown_disabled.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(host) = self.host_arc() {
            self.plugins().dispatch_shutdown_all(host).await;
        }
    }

    fn current_instance_id(&self, plugin: &str) -> Option<u64> {
        if let Some(&id) = self.init_instances.lock().unwrap().get(plugin) {
            return Some(id);
        }
        self.plugins().instance_id(plugin)
    }

    /// Releases runtime resources (timers, in-flight HTTP ids, NPCs) owned by a specific
    /// `instance_id` of `plugin_name`.
    fn release_instance_resources(&self, plugin_name: &str, instance_id: u64) {
        {
            let mut timers = self.timers.lock().unwrap();
            if let Some(map) = timers.get_mut(plugin_name) {
                map.retain(|_, entry| entry.instance_id != Some(instance_id));
                if map.is_empty() {
                    timers.remove(plugin_name);
                }
            }
        }
        {
            let mut inflight = self.http_inflight.lock().unwrap();
            if let Some(map) = inflight.get_mut(plugin_name) {
                map.retain(|_, inst_id| *inst_id != instance_id);
                if map.is_empty() {
                    inflight.remove(plugin_name);
                }
            }
        }

        let removed_npcs: Vec<String> = {
            let mut npcs = self.npcs.write().unwrap();
            let ids: Vec<String> = npcs
                .iter()
                .filter(|((p, _), entry)| {
                    p == plugin_name && entry.instance_id == Some(instance_id)
                })
                .map(|((_, id), _)| id.clone())
                .collect();
            if !ids.is_empty() {
                let mut pending = self.pending_skins.lock().unwrap();
                for id in &ids {
                    let key = (plugin_name.to_string(), id.clone());
                    npcs.remove(&key);
                    pending.remove(&key);
                }
            }
            ids
        };
        for id in removed_npcs {
            self.broadcast(|| Control::NpcRemoved {
                plugin: plugin_name.to_string(),
                id: id.clone(),
            });
        }
    }

    /// Releases proxy-owned runtime resources belonging to the `old_instance_id` instance of
    /// `plugin_name` (timers, in-flight HTTP ids, NPCs) plus plugin-level login holds and open
    /// GUI menus. Data files and `<plugin>.toml` stay.
    fn release_plugin_resources(&self, plugin_name: &str, old_instance_id: u64) {
        self.release_instance_resources(plugin_name, old_instance_id);

        let notifies: Vec<Arc<tokio::sync::Notify>> = {
            let mut holds = self.login_holds.lock().unwrap();
            let mut out = Vec::new();
            for entry in holds.values_mut() {
                let before = entry.pending.len();
                entry.pending.retain(|p| p != plugin_name);
                if entry.pending.len() != before && entry.pending.is_empty() {
                    out.push(Arc::clone(&entry.notify));
                }
            }
            out
        };
        for n in notifies {
            n.notify_one();
        }

        let gui_closes: Vec<(mpsc::UnboundedSender<Control>, u64)> = {
            let mut players = self.players.lock().unwrap();
            let mut out = Vec::new();
            for entry in players.values_mut() {
                if entry
                    .open_gui
                    .as_ref()
                    .is_some_and(|g| g.plugin == plugin_name)
                {
                    let seq = entry.open_gui.take().unwrap().seq;
                    out.push((entry.control.clone(), seq));
                }
            }
            out
        };
        for (tx, seq) in gui_closes {
            let _ = tx.send(Control::GuiClose { seq });
        }
    }

    pub async fn load_plugin_file(&self, file_name: &str) -> Result<PluginInfo> {
        validate_plugin_file_name(file_name)?;
        let _op_guard = self.plugin_op_lock.lock().await;

        let snap = self.loaded_plugins();
        if snap.find_by_file(file_name).is_some() {
            bail!("plugin file `{file_name}` is already loaded");
        }

        let path = self.plugins_dir().join(file_name);
        let meta = tokio::fs::metadata(&path)
            .await
            .with_context(|| format!("failed to read plugin `{}`", path.display()))?;
        let stamp = meta.modified().ok().map(|m| (m, meta.len()));
        let bytes = tokio::fs::read(&path)
            .await
            .with_context(|| format!("failed to read plugin `{}`", path.display()))?;

        let host = self
            .host_arc()
            .context("proxy host handle unavailable; call bind_self() first")?;
        let new_id = Plugins::next_instance_id();
        let snap_for_load = Arc::clone(&snap);
        let file_name_owned = file_name.to_string();
        let host_for_load = Arc::clone(&host);
        let prepared = tokio::task::spawn_blocking(move || {
            snap_for_load.prepare_load_with_id(
                &file_name_owned,
                new_id,
                &bytes,
                stamp,
                host_for_load,
            )
        })
        .await
        .context("plugin load worker panicked")??;
        let info = prepared.info();
        let new_plugins = snap.with_loaded(prepared)?;

        if let Some(stamp) = stamp {
            self.seen_plugin_files
                .lock()
                .unwrap()
                .insert(file_name.to_string(), stamp);
        }
        self.record_plugin_config_stamp(&info.name);

        let old_cmds = snap.commands();
        let new_cmds = new_plugins.commands();
        {
            let mut guard = self.plugins.write().unwrap();
            *guard = Arc::new(new_plugins);
        }
        if old_cmds != new_cmds {
            self.broadcast(|| Control::RefreshCommands);
        }
        self.probe_all_backends();
        tracing::info!("loaded plugin {} {} ({file_name})", info.name, info.version);
        drop(_op_guard);
        let plugins = self.plugins();
        if plugins.instance_id(&info.name) == Some(new_id) {
            plugins.notify_to(
                &info.name,
                &Event::Enable {
                    reason: EnableReason::Load,
                },
                host,
            );
        }
        Ok(info)
    }

    pub async fn reload_plugin_by_name(&self, name: &str) -> Result<PluginInfo> {
        let _op_guard = self.plugin_op_lock.lock().await;

        let snap = self.loaded_plugins();
        let existing = snap
            .find_by_name_or_file(name)
            .with_context(|| format!("unknown plugin `{name}`"))?;
        let file_name = existing.file;
        let old_name = existing.name;
        let old_id = snap
            .instance_id(&old_name)
            .with_context(|| format!("unknown plugin `{name}`"))?;

        let path = self.plugins_dir().join(&file_name);
        let meta = tokio::fs::metadata(&path)
            .await
            .with_context(|| format!("failed to read plugin `{}`", path.display()))?;
        let stamp = meta.modified().ok().map(|m| (m, meta.len()));
        let bytes = tokio::fs::read(&path)
            .await
            .with_context(|| format!("failed to read plugin `{}`", path.display()))?;

        let host = self
            .host_arc()
            .context("proxy host handle unavailable; call bind_self() first")?;
        let new_id = Plugins::next_instance_id();
        let mut init_guard = InitInstanceGuard::set(self, &old_name, new_id);
        let snap_for_reload = Arc::clone(&snap);
        let old_name_owned = old_name.clone();
        let host_for_reload = Arc::clone(&host);
        let prepared = tokio::task::spawn_blocking(move || {
            snap_for_reload.prepare_reload_with_id(
                &old_name_owned,
                new_id,
                &bytes,
                stamp,
                host_for_reload,
            )
        })
        .await
        .context("plugin reload worker panicked")??;
        let info = prepared.info();
        let new_plugins = snap.with_reloaded(&old_name, prepared)?;

        if let Some(stamp) = stamp {
            self.seen_plugin_files
                .lock()
                .unwrap()
                .insert(file_name.clone(), stamp);
        }
        self.record_plugin_config_stamp(&info.name);

        let old_cmds = snap.commands();
        let new_cmds = new_plugins.commands();
        snap.dispatch_disable_and_shutdown(&old_name, DisableReason::Reload, Arc::clone(&host))
            .await;
        {
            let mut guard = self.plugins.write().unwrap();
            self.release_plugin_resources(&old_name, old_id);
            *guard = Arc::new(new_plugins);
            init_guard.clear();
        }
        if old_cmds != new_cmds {
            self.broadcast(|| Control::RefreshCommands);
        }
        self.probe_all_backends();
        tracing::info!(
            "reloaded plugin {} {} ({file_name})",
            info.name,
            info.version
        );
        drop(_op_guard);
        let plugins = self.plugins();
        if plugins.instance_id(&info.name) == Some(new_id) {
            plugins.notify_to(
                &info.name,
                &Event::Enable {
                    reason: EnableReason::Reload,
                },
                host,
            );
        }
        Ok(info)
    }

    pub async fn unload_plugin(&self, name: &str) -> Result<Vec<String>> {
        let _op_guard = self.plugin_op_lock.lock().await;

        let snap = self.loaded_plugins();
        let existing = snap
            .find_by_name_or_file(name)
            .with_context(|| format!("unknown plugin `{name}`"))?;
        let old_id = snap
            .instance_id(&existing.name)
            .with_context(|| format!("unknown plugin `{name}`"))?;
        let dependents = snap.dependents(&existing.name);
        if !dependents.is_empty() {
            tracing::warn!(
                "unloading plugin `{}` while dependent plugin(s) are still loaded: {}",
                existing.name,
                dependents.join(", ")
            );
        }
        let new_plugins = snap.without_plugin(&existing.name)?;

        let old_cmds = snap.commands();
        let new_cmds = new_plugins.commands();
        if let Some(host) = self.host_arc() {
            snap.dispatch_disable_and_shutdown(&existing.name, DisableReason::Unload, host)
                .await;
        }
        {
            let mut guard = self.plugins.write().unwrap();
            self.release_plugin_resources(&existing.name, old_id);
            *guard = Arc::new(new_plugins);
        }
        if old_cmds != new_cmds {
            self.broadcast(|| Control::RefreshCommands);
        }
        tracing::info!("unloaded plugin {} ({})", existing.name, existing.file);
        Ok(dependents)
    }

    /// Checks `plugins_dir` once for changed or newly added `.wasm` files when
    /// `plugins_auto_reload` is enabled.
    pub async fn check_plugins_auto_reload_once(&self) {
        if !self.cfg().plugins_auto_reload {
            return;
        }
        let dir = self.plugins_dir();
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.seen_plugin_files.lock().unwrap().clear();
                return;
            }
            Err(err) => {
                tracing::warn!("auto-reload failed to read `{}`: {err:#}", dir.display());
                return;
            }
        };

        let mut disk_files: Vec<(String, (SystemTime, u64))> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let ext = path.extension().and_then(|s| s.to_str());
            if matches!(ext, Some("wasm") | Some("toml"))
                && let Ok(meta) = entry.metadata()
                && meta.is_file()
                && let Ok(modified) = meta.modified()
            {
                let file_name = entry.file_name().to_string_lossy().into_owned();
                disk_files.push((file_name, (modified, meta.len())));
            }
        }
        disk_files.sort_by(|a, b| a.0.cmp(&b.0));

        let changed_or_new: Vec<String> = {
            let mut seen = self.seen_plugin_files.lock().unwrap();
            let disk_names: HashSet<&str> = disk_files.iter().map(|(n, _)| n.as_str()).collect();
            seen.retain(|name, _| disk_names.contains(name.as_str()));

            let mut out = Vec::new();
            for (name, stamp) in disk_files {
                if seen.get(&name) != Some(&stamp) {
                    seen.insert(name.clone(), stamp);
                    out.push(name);
                }
            }
            out
        };

        let mut reloaded_plugins: HashSet<String> = HashSet::new();
        for file_name in changed_or_new.iter().filter(|f| f.ends_with(".wasm")) {
            let existing_name = self
                .loaded_plugins()
                .find_by_file(file_name)
                .map(|p| p.name);
            if let Some(name) = existing_name {
                reloaded_plugins.insert(name.clone());
                if let Err(err) = self.reload_plugin_by_name(&name).await {
                    tracing::error!("auto-reload of `{file_name}` failed: {err:#}");
                }
            } else if let Err(err) = self.load_plugin_file(file_name).await {
                tracing::error!("auto-load of `{file_name}` failed: {err:#}");
            } else if let Some(loaded) = self.loaded_plugins().find_by_file(file_name) {
                reloaded_plugins.insert(loaded.name);
            }
        }

        for file_name in changed_or_new.iter().filter(|f| f.ends_with(".toml")) {
            let Some(stem) = file_name.strip_suffix(".toml") else {
                continue;
            };
            let existing_name = self.loaded_plugins().find_by_name(stem).map(|p| p.name);
            if let Some(name) = existing_name
                && !reloaded_plugins.contains(&name)
                && let Err(err) = self.reload_plugin_by_name(&name).await
            {
                tracing::error!(
                    "auto-reload of `{name}` after `{file_name}` change failed: {err:#}"
                );
            }
        }
    }

    pub fn spawn_auto_reload(self: &Arc<Self>, interval_dur: Duration) {
        let proxy = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(interval_dur);
            interval.tick().await;
            loop {
                interval.tick().await;
                proxy.check_plugins_auto_reload_once().await;
            }
        });
    }

    pub fn plugins_dir(&self) -> PathBuf {
        let base = match self.config_path.as_deref().and_then(Path::parent) {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        base.join(&self.cfg().plugins_dir)
    }

    pub fn data_dir(&self) -> PathBuf {
        match self.config_path.as_deref().and_then(Path::parent) {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => {
                let cfg = self.cfg();
                let p = Path::new(&cfg.plugins_dir);
                if p.is_absolute()
                    && let Some(parent) = p.parent()
                {
                    return parent.to_path_buf();
                }
                PathBuf::from(".")
            }
        }
    }

    pub fn limbo_dir(&self) -> PathBuf {
        self.data_dir().join("limbo")
    }

    pub fn limbo_active(&self) -> bool {
        self.feature_enabled(Feature::Limbo)
            && (self.cfg().limbo.enabled || self.plugins().wants_limbo())
    }

    pub fn is_limbo_name(&self, name: &str) -> bool {
        self.limbo_active() && name == self.cfg().limbo.name
    }

    pub fn is_concrete_target(&self, name: &str) -> bool {
        self.cfg().servers.contains_key(name) || self.is_limbo_name(name)
    }

    pub fn has_target(&self, name: &str) -> bool {
        self.cfg().has_target(name) || self.is_limbo_name(name)
    }

    #[cfg(test)]
    pub(crate) fn set_limbo_keepalive(&self, interval: Duration, timeout: Duration) {
        self.limbo_ka_interval_ms
            .store(interval.as_millis().max(1) as u64, Ordering::Relaxed);
        self.limbo_ka_timeout_ms
            .store(timeout.as_millis().max(1) as u64, Ordering::Relaxed);
    }

    pub fn spawn_probe_backend(&self, name: String, addr: String) {
        if !self.limbo_active() || !self.cfg().limbo.probe {
            return;
        }
        let Some(proxy) = self.self_ref.get().and_then(Weak::upgrade) else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move {
            let cfg = proxy.cfg();
            let dir = proxy.limbo_dir();
            limbo::probe_backend(&cfg, &proxy.limbo, &dir, &name, &addr).await;
        });
    }

    pub fn probe_all_backends(&self) {
        if !self.limbo_active() || !self.cfg().limbo.probe {
            return;
        }
        let cfg = self.cfg();
        for (name, addr) in &cfg.servers {
            self.spawn_probe_backend(name.clone(), addr.clone());
        }
    }

    /// Reconnects fallback-limbo players waiting on any server in `recovered` (or their
    /// `forced_hosts` / `try` list), staggered by `limbo.reconnect_delay_ms`.
    pub fn spawn_limbo_reconnect(&self, recovered: Vec<String>) {
        if recovered.is_empty() || !self.limbo_active() || self.restarting.load(Ordering::Acquire) {
            return;
        }
        let cfg = self.cfg();
        if !cfg.limbo.reconnect {
            return;
        }
        let limbo_name = cfg.limbo.name.clone();
        let delay = Duration::from_millis(cfg.limbo.reconnect_delay_ms);
        let mut plan: Vec<(u64, Uuid, String, mpsc::UnboundedSender<Control>)> = {
            let players = self.players.lock().unwrap();
            players
                .iter()
                .filter_map(|(&uuid, entry)| {
                    if entry.server != limbo_name {
                        return None;
                    }
                    let fb = entry.limbo_fallback.as_ref()?;
                    let target = pick_limbo_reconnect_target(&cfg, fb, &recovered)?;
                    Some((entry.session_seq, uuid, target, entry.control.clone()))
                })
                .collect()
        };
        if plan.is_empty() {
            return;
        }
        // Reconnect longest-waiting players first.
        plan.sort_by_key(|(seq, _, _, _)| *seq);

        let proxy = self.self_ref.get().and_then(Weak::upgrade);
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            for (_, _, target, tx) in plan {
                let _ = tx.send(Control::Send(target));
            }
            return;
        };
        handle.spawn(async move {
            for (idx, (_, uuid, target, fallback_tx)) in plan.into_iter().enumerate() {
                if idx > 0 && !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                if let Some(proxy) = &proxy {
                    if proxy.restarting.load(Ordering::Acquire) {
                        break;
                    }
                    let cfg = proxy.cfg();
                    if !proxy.limbo_active() || !cfg.limbo.reconnect {
                        break;
                    }
                    let tx = {
                        let players = proxy.players.lock().unwrap();
                        players.get(&uuid).and_then(|entry| {
                            (entry.server == cfg.limbo.name && entry.limbo_fallback.is_some())
                                .then(|| entry.control.clone())
                        })
                    };
                    if let Some(tx) = tx {
                        let _ = tx.send(Control::Send(target));
                    }
                } else {
                    let _ = fallback_tx.send(Control::Send(target));
                }
            }
        });
    }

    pub fn cfg(&self) -> Arc<Config> {
        self.cfg.read().unwrap().clone()
    }

    #[inline]
    fn cfg_epoch(&self) -> u64 {
        self.cfg_epoch.load(Ordering::Acquire)
    }

    #[inline]
    fn anticheat_enabled_fast(&self) -> bool {
        self.features.anticheat.load(Ordering::Relaxed)
            && self.anticheat_enabled.load(Ordering::Relaxed)
    }

    #[inline]
    fn ac_world_tracking_fast(&self) -> bool {
        self.features.anticheat.load(Ordering::Relaxed)
            && self.ac_world_tracking.load(Ordering::Relaxed)
    }

    /// Panic-safe snapshot of proxy state for crash and diagnostic reports.
    pub fn diagnostics_snapshot(&self) -> crate::crash::ProxyDiagnostics {
        let cfg = self.cfg.try_read().ok().map(|g| Arc::clone(&*g));
        let data_dir = match self.config_path.as_deref().and_then(Path::parent) {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => cfg
                .as_deref()
                .and_then(|c| {
                    let p = Path::new(&c.plugins_dir);
                    p.is_absolute().then(|| p.parent()).flatten()
                })
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(".")),
        };
        let players = self.players.try_lock().ok().map(|guard| {
            guard
                .values()
                .map(|p| crate::crash::PlayerDiag {
                    name: p.name.clone(),
                    ip: p.ip.clone(),
                    protocol: p.protocol,
                    server: p.server.clone(),
                })
                .collect()
        });
        let plugins_arc = self.plugins.try_read().ok().map(|g| Arc::clone(&*g));
        let plugins = plugins_arc.as_deref().map(Plugins::list);
        let limbo_active = cfg
            .as_deref()
            .map(|c| c.limbo.enabled || plugins_arc.as_deref().is_some_and(Plugins::wants_limbo));
        crate::crash::ProxyDiagnostics {
            config_path: self.config_path.clone(),
            data_dir,
            cfg,
            players,
            plugins,
            limbo_active,
        }
    }

    pub fn reload(&self) -> Result<Vec<String>> {
        let path = self.config_path.as_deref().context("no config file")?;
        let old_key = self.cfg().floodgate.key.clone();
        let (new_cfg, mut warnings) = Config::load_for_reload(path, old_key.as_ref())?;
        self.limiter.set_config(&new_cfg.limits);
        {
            let mut guard = self.cfg.write().unwrap();
            if new_cfg.bind != guard.bind {
                warnings.push("bind address changed: restart Sweep to apply it".into());
            }
            if new_cfg.metrics != guard.metrics {
                warnings.push("[metrics] changed: restart Sweep to apply it".into());
            }
            if new_cfg.permissions != guard.permissions {
                warnings.push("[permissions] changed: restart Sweep to apply it".into());
            }
            if new_cfg.plugins_dir != guard.plugins_dir {
                warnings.push("plugins_dir changed: restart Sweep to apply it".into());
            }
            if new_cfg.plugins != guard.plugins {
                if new_cfg.plugins.queue_capacity != guard.plugins.queue_capacity {
                    warnings.push(
                        "plugins.queue_capacity changed: reload plugins to apply to existing plugins"
                            .into(),
                    );
                }
                let mut p_guard = self.plugins.write().unwrap();
                *p_guard = Arc::new(p_guard.with_updated_config(new_cfg.plugins.clone()));
            }
            if new_cfg.control_socket != guard.control_socket {
                warnings.push("control_socket changed: restart Sweep to apply it".into());
            }
            let ac_enabled = new_cfg.anticheat.enabled;
            let ac_world = ac_enabled && new_cfg.anticheat.world_tracking;
            let v_enabled = new_cfg.vanish.enabled;
            *guard = Arc::new(new_cfg);
            self.anticheat_enabled.store(ac_enabled, Ordering::Release);
            self.ac_world_tracking.store(ac_world, Ordering::Release);
            self.vanish_enabled.store(v_enabled, Ordering::Release);
            self.cfg_epoch.fetch_add(1, Ordering::Release);
        }
        tracing::info!("config reloaded");
        self.probe_all_backends();
        Ok(warnings)
    }

    pub fn bind_self(self: &Arc<Self>) {
        let _ = self.self_ref.set(Arc::downgrade(self));
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            let _ = self.runtime_handle.set(h);
        }
    }

    /// Spawns background tasks for plugin timers, global tab list, and queued plugin console commands.
    pub fn spawn_background(self: &Arc<Self>) {
        self.bind_self();
        self.probe_all_backends();
        let timer_proxy = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(50));
            interval.tick().await;
            loop {
                interval.tick().await;
                let now = Instant::now();
                timer_proxy.tick_timers(now);
                timer_proxy.tick_hud(now);
                timer_proxy.tick_global(now);
                timer_proxy.tick_vanish_actionbar(now);
            }
        });

        self.spawn_auto_reload(Duration::from_secs(2));

        if let Some(rx) = self.ac_log_rx.lock().unwrap().take() {
            tokio::spawn(anticheat::staff::run_log_writer(rx));
        }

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
                        console::Outcome::Restart => {
                            if !console_proxy.request_restart() {
                                tracing::warn!("[plugin console] restart is unavailable");
                            }
                        }
                    }
                }
            });
        }
    }

    pub fn tick_timers(&self, now: Instant) {
        let initializing = self.init_instances.lock().unwrap().clone();
        let due: Vec<(String, String, Option<u64>)> = {
            let mut timers = self.timers.lock().unwrap();
            let mut fired = Vec::new();
            for (plugin, map) in timers.iter_mut() {
                let init_id = initializing.get(plugin).copied();
                let mut remove = Vec::new();
                for (id, entry) in map.iter_mut() {
                    if init_id.is_some() && entry.instance_id == init_id {
                        continue;
                    }
                    if entry.due <= now {
                        fired.push((plugin.clone(), id.clone(), entry.instance_id));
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
        for (plugin, id, expected_instance) in due {
            let plugins = self.plugins();
            if let Some(expected) = expected_instance
                && plugins.instance_id(&plugin) != Some(expected)
            {
                continue;
            }
            if let Some(host) = self.host_arc() {
                plugins.notify_to(&plugin, &Event::Timer { id }, host);
            }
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
        if self.limbo_active() && name == cfg.limbo.name {
            return Some(cfg.limbo.name.clone());
        }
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

    pub fn visible_online(&self) -> usize {
        if !self.vanish_enabled() || !self.vanish.has_online_vanished() {
            return self.online();
        }
        self.players
            .lock()
            .unwrap()
            .keys()
            .filter(|&&u| !self.vanish.is_online_vanished(u))
            .count()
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

    pub fn visible_player_list(&self) -> Vec<(String, String)> {
        if !self.vanish_enabled() || !self.vanish.has_online_vanished() {
            return self.player_list();
        }
        let mut list: Vec<(String, String)> = self
            .players
            .lock()
            .unwrap()
            .iter()
            .filter(|(u, _)| !self.vanish.is_online_vanished(**u))
            .map(|(_, p)| (p.name.clone(), p.server.clone()))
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

    pub fn visible_server_players(&self, server: &str) -> usize {
        if !self.vanish_enabled() || !self.vanish.has_online_vanished() {
            return self.server_players(server);
        }
        self.players
            .lock()
            .unwrap()
            .iter()
            .filter(|(u, p)| p.server == server && !self.vanish.is_online_vanished(**u))
            .count()
    }

    pub fn is_vanished(&self, uuid: Uuid) -> bool {
        self.vanish.is_vanished(uuid)
    }

    pub fn on_vanish_player_join(&self, uuid: Uuid, name: &str) -> bool {
        let cfg = self.cfg();
        if !self.feature_enabled(Feature::Vanish) || !cfg.vanish.enabled {
            return false;
        }
        let auto = !cfg.vanish.auto_vanish_permission.is_empty()
            && self
                .perms
                .check(uuid, &cfg.vanish.auto_vanish_permission, None)
                .or(false);
        self.vanish.on_player_join(uuid, name, auto)
    }

    fn on_vanish_player_leave(&self, uuid: Uuid) {
        if self.vanish.on_player_leave(uuid) {
            let controls: Vec<mpsc::UnboundedSender<Control>> = self
                .players
                .lock()
                .unwrap()
                .iter()
                .filter(|(u, _)| **u != uuid)
                .map(|(_, p)| p.control.clone())
                .collect();
            for tx in controls {
                let _ = tx.send(Control::VanishPlayerLeft(uuid));
            }
        }
    }

    /// Sets vanish state for an online player `uuid`, notifying viewers, updating tab/HUD,
    /// persisting `vanish.json`, and dispatching `Event::Vanish`. Returns `false` if offline.
    pub fn set_vanish_online(
        &self,
        uuid: Uuid,
        vanished: bool,
        notify_player: bool,
        from_plugin: bool,
    ) -> bool {
        let snap = {
            let players = self.players.lock().unwrap();
            let Some(p) = players.get(&uuid) else {
                return false;
            };
            let pos = p
                .position
                .lock()
                .unwrap()
                .as_ref()
                .map(|t| (t.x, t.y, t.z, t.yaw, t.pitch));
            let ping_raw = p.ping.load(Ordering::Relaxed);
            let latency = if ping_raw == u32::MAX {
                0
            } else {
                ping_raw.min(i32::MAX as u32) as i32
            };
            let profile = vanish::VanishPlayerProfile {
                name: p.name.clone(),
                properties: Arc::clone(&p.properties),
                latency,
                server: p.server.clone(),
                pos,
            };
            let self_ctrl = p.control.clone();
            let other_ctrls: Vec<mpsc::UnboundedSender<Control>> = players
                .iter()
                .filter(|(u, _)| **u != uuid)
                .map(|(_, other)| other.control.clone())
                .collect();
            let ip = p.ip.clone();
            let protocol = p.protocol;
            let bedrock = p.bedrock.clone();
            (
                profile,
                self_ctrl,
                other_ctrls,
                ip,
                protocol,
                ping_raw,
                bedrock,
            )
        };
        let (profile, self_ctrl, other_ctrls, ip, protocol, ping_raw, bedrock) = snap;
        let changed = self
            .vanish
            .set_vanished(uuid, Some(&profile.name), vanished);
        if !changed {
            return true;
        }
        for tx in other_ctrls {
            let _ = tx.send(Control::VanishChanged {
                uuid,
                vanished,
                profile: profile.clone(),
            });
        }
        if notify_player {
            let msg = if vanished {
                messages::legacy("&7You are now &cvanished")
            } else {
                messages::legacy("&7You are now &avisible")
            };
            let _ = self_ctrl.send(Control::Message(msg));
        }
        let ab_cfg = self.cfg().vanish.actionbar.clone();
        if vanished && !ab_cfg.is_empty() {
            let _ = self_ctrl.send(Control::ActionBar(messages::legacy(&ab_cfg)));
        } else if !vanished && !ab_cfg.is_empty() {
            let _ = self_ctrl.send(Control::ActionBar(Text::new()));
        }
        self.mark_global_dirty();
        self.mark_hud_dirty();

        let player_json = self.make_player_json(
            uuid,
            &profile.name,
            &ip,
            Some(&profile.server),
            protocol,
            ping_raw,
            bedrock.as_ref(),
        );
        let ev = Event::Vanish {
            player: player_json,
            vanished,
        };
        let _ = from_plugin;
        self.notify_plugin(&ev);
        true
    }

    /// Toggles (or sets) vanish for `target` (name or UUID). Returns `Ok((display_name, new_state, is_online))`.
    pub fn toggle_vanish_target(
        &self,
        target: &str,
        explicit: Option<bool>,
        notify_player: bool,
    ) -> std::result::Result<(String, bool, bool), String> {
        let online = {
            let players = self.players.lock().unwrap();
            find_player_with_uuid(&players, target).map(|(u, p)| (u, p.name.clone()))
        };
        if let Some((uuid, name)) = online {
            let next = explicit.unwrap_or_else(|| !self.is_vanished(uuid));
            self.set_vanish_online(uuid, next, notify_player, false);
            return Ok((name, next, true));
        }
        if let Ok(uuid) = Uuid::parse_str(target) {
            let next = explicit.unwrap_or_else(|| !self.is_vanished(uuid));
            self.vanish.set_vanished(uuid, None, next);
            return Ok((uuid.to_string(), next, false));
        }
        Err(format!("{target} is not online"))
    }

    pub fn vanish_list_lines(&self) -> Vec<String> {
        let online_vanished = self.vanish.online_list();
        let persisted = self.vanish.persisted_uuids();
        let online_set: HashSet<Uuid> = online_vanished.iter().map(|(u, _)| *u).collect();
        let offline: Vec<Uuid> = persisted
            .into_iter()
            .filter(|u| !online_set.contains(u))
            .collect();
        if online_vanished.is_empty() && offline.is_empty() {
            return vec!["no players are vanished".into()];
        }
        let server_by_uuid: HashMap<Uuid, String> = {
            let players = self.players.lock().unwrap();
            online_vanished
                .iter()
                .filter_map(|(u, _)| players.get(u).map(|p| (*u, p.server.clone())))
                .collect()
        };
        let total = online_vanished.len() + offline.len();
        let mut lines = vec![format!(
            "{total} vanished player(s) ({} online)",
            online_vanished.len()
        )];
        for (u, name) in online_vanished {
            let srv = server_by_uuid
                .get(&u)
                .filter(|s| !s.is_empty())
                .map(String::as_str)
                .unwrap_or("(connecting)");
            lines.push(format!("  {name} ({srv}) [online]"));
        }
        for u in offline {
            lines.push(format!("  {u} [offline]"));
        }
        lines
    }

    pub fn tick_vanish_actionbar(&self, now: Instant) {
        if !self.vanish.has_online_vanished() {
            return;
        }
        let due = {
            let last = *self.last_vanish_actionbar.lock().unwrap();
            last.is_none_or(|t| now.saturating_duration_since(t) >= vanish::ACTIONBAR_INTERVAL)
        };
        if !due {
            return;
        }
        *self.last_vanish_actionbar.lock().unwrap() = Some(now);
        let cfg = self.cfg();
        if !self.feature_enabled(Feature::Vanish)
            || !cfg.vanish.enabled
            || cfg.vanish.actionbar.is_empty()
        {
            return;
        }
        let text = messages::legacy(&cfg.vanish.actionbar);
        let targets: Vec<mpsc::UnboundedSender<Control>> = {
            let players = self.players.lock().unwrap();
            players
                .iter()
                .filter(|(u, p)| {
                    p.in_play.load(Ordering::Acquire) && self.vanish.is_online_vanished(**u)
                })
                .map(|(_, p)| p.control.clone())
                .collect()
        };
        for tx in targets {
            let _ = tx.send(Control::ActionBar(text.clone()));
        }
    }

    fn op_vanish(&self, request: &Value) -> Value {
        let Some(target) = request.get("player").and_then(Value::as_str) else {
            return err_json("missing 'player'");
        };
        let Some(vanished) = request.get("vanished").and_then(Value::as_bool) else {
            return err_json("missing or invalid 'vanished'");
        };
        let found = {
            let players = self.players.lock().unwrap();
            find_player_with_uuid(&players, target).map(|(u, _)| u)
        };
        let Some(uuid) = found else {
            return serde_json::json!({"ok": false});
        };
        let ok = self.set_vanish_online(uuid, vanished, false, true);
        serde_json::json!({"ok": ok})
    }

    fn op_is_vanished(&self, request: &Value) -> Value {
        let Some(target) = request.get("player").and_then(Value::as_str) else {
            return err_json("missing 'player'");
        };
        let found = {
            let players = self.players.lock().unwrap();
            find_player_with_uuid(&players, target).map(|(u, _)| u)
        };
        if let Some(uuid) = found {
            return Value::Bool(self.is_vanished(uuid));
        }
        if let Ok(uuid) = Uuid::parse_str(target) {
            return Value::Bool(self.is_vanished(uuid));
        }
        Value::Bool(false)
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

    pub fn bump_perm_epoch(&self) {
        self.perm_epoch.fetch_add(1, Ordering::Release);
    }

    pub fn perm_epoch(&self) -> u64 {
        self.perm_epoch.load(Ordering::Acquire)
    }

    pub fn enqueue_console_command(&self, cmd: String) -> bool {
        match self.console_tx.try_send(cmd) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::warn!("console command queue full; dropping command");
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    pub fn log_anticheat(&self, entry: anticheat::AcLogEntry) {
        let cfg = self.cfg();
        let path_str = cfg.anticheat.log_file.trim();
        if path_str.is_empty() {
            return;
        }
        let path = self.data_dir().join(path_str);
        if !self.ac_logger.try_log(path, entry) {
            self.metrics.anticheat_log_dropped();
        }
    }

    pub fn ac_log_dropped(&self) -> u64 {
        self.ac_logger.dropped()
    }

    pub fn toggle_ac_alerts(&self, uuid: Uuid) -> Option<bool> {
        let mut players = self.players.lock().unwrap();
        let entry = players.get_mut(&uuid)?;
        entry.ac_alerts_enabled = !entry.ac_alerts_enabled;
        Some(entry.ac_alerts_enabled)
    }

    pub fn ac_player_summary(&self, target: &str) -> Option<anticheat::staff::PlayerAcSummary> {
        let cfg = self.cfg();
        let now = Instant::now();
        let (uuid, name, server, protocol, ping_raw, bedrock, snap_arc) = {
            let players = self.players.lock().unwrap();
            let (uuid, entry) = find_player_with_uuid(&players, target)?;
            (
                uuid,
                entry.name.clone(),
                entry.server.clone(),
                entry.protocol,
                entry.ping.load(Ordering::Relaxed),
                entry.bedrock.is_some(),
                Arc::clone(&entry.ac_snapshot),
            )
        };
        let bypass_perm = !cfg.anticheat.bypass_permission.is_empty()
            && self
                .perms
                .check(
                    uuid,
                    &cfg.anticheat.bypass_permission,
                    (!server.is_empty()).then_some(server.as_str()),
                )
                .or(false);
        let snapshot = snap_arc
            .lock()
            .unwrap()
            .decayed_at(cfg.anticheat.vl_decay_secs, now);
        Some(anticheat::staff::PlayerAcSummary {
            uuid,
            name,
            server,
            protocol,
            ping_ms: (ping_raw != u32::MAX).then_some(ping_raw),
            bedrock,
            bypass_perm,
            snapshot,
        })
    }

    pub fn ac_all_summaries(&self) -> Vec<anticheat::staff::PlayerAcSummary> {
        let cfg = self.cfg();
        let now = Instant::now();
        let raw: Vec<_> = {
            let players = self.players.lock().unwrap();
            players
                .iter()
                .map(|(&uuid, entry)| {
                    (
                        uuid,
                        entry.name.clone(),
                        entry.server.clone(),
                        entry.protocol,
                        entry.ping.load(Ordering::Relaxed),
                        entry.bedrock.is_some(),
                        Arc::clone(&entry.ac_snapshot),
                    )
                })
                .collect()
        };
        raw.into_iter()
            .map(
                |(uuid, name, server, protocol, ping_raw, bedrock, snap_arc)| {
                    let bypass_perm = !cfg.anticheat.bypass_permission.is_empty()
                        && self
                            .perms
                            .check(
                                uuid,
                                &cfg.anticheat.bypass_permission,
                                (!server.is_empty()).then_some(server.as_str()),
                            )
                            .or(false);
                    let snapshot = snap_arc
                        .lock()
                        .unwrap()
                        .decayed_at(cfg.anticheat.vl_decay_secs, now);
                    anticheat::staff::PlayerAcSummary {
                        uuid,
                        name,
                        server,
                        protocol,
                        ping_ms: (ping_raw != u32::MAX).then_some(ping_raw),
                        bedrock,
                        bypass_perm,
                        snapshot,
                    }
                },
            )
            .collect()
    }

    pub fn ac_reset(&self, target: &str, check: Option<&str>) -> Option<String> {
        let (name, snap_arc, control) = {
            let players = self.players.lock().unwrap();
            let entry = find_player_entry(&players, target)?;
            (
                entry.name.clone(),
                Arc::clone(&entry.ac_snapshot),
                entry.control.clone(),
            )
        };
        snap_arc.lock().unwrap().reset(check);
        let _ = control.send(Control::AntiCheatReset {
            check: check.map(str::to_string),
        });
        Some(name)
    }

    pub fn ac_exempt(
        &self,
        target: &str,
        duration: Option<Duration>,
        check: Option<&str>,
    ) -> Option<String> {
        let until = duration.map(|d| Instant::now() + d);
        let (name, snap_arc, control) = {
            let players = self.players.lock().unwrap();
            let entry = find_player_entry(&players, target)?;
            (
                entry.name.clone(),
                Arc::clone(&entry.ac_snapshot),
                entry.control.clone(),
            )
        };
        snap_arc.lock().unwrap().set_exempt(check, until);
        let _ = control.send(Control::AntiCheatExempt {
            until,
            check: check.map(str::to_string),
        });
        Some(name)
    }

    pub fn alert_anticheat(&self, alert_perm: &str, text: Text) {
        if alert_perm.is_empty() {
            return;
        }
        let players = self.players.lock().unwrap();
        for (uuid, entry) in players.iter() {
            if !entry.ac_alerts_enabled {
                continue;
            }
            let server = (!entry.server.is_empty()).then_some(entry.server.as_str());
            if self.perms.check(*uuid, alert_perm, server).or(false) {
                let _ = entry.control.send(Control::Message(text.clone()));
            }
        }
    }

    pub fn status(&self, server: &str) -> Option<ping::Status> {
        self.statuses.lock().unwrap().get(server).cloned()
    }

    #[cfg(test)]
    pub(crate) fn set_player_properties(&self, uuid: Uuid, properties: Vec<Property>) {
        if let Some(entry) = self.players.lock().unwrap().get_mut(&uuid) {
            entry.properties = Arc::new(properties);
        }
    }

    #[cfg(test)]
    pub(crate) async fn inspect_ac_world<R: Send + 'static>(
        &self,
        uuid: Uuid,
        f: impl FnOnce(&AntiCheatWorld) -> R + Send + 'static,
    ) -> Option<R> {
        let tx = self.players.lock().unwrap().get(&uuid)?.control.clone();
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        tx.send(Control::InspectAcWorld(Box::new(move |w| {
            let _ = reply_tx.send(f(w));
        })))
        .ok()?;
        reply_rx.await.ok()
    }

    fn sample_players(&self) -> Vec<serde_json::Value> {
        let hide = self.vanish.has_online_vanished();
        self.players
            .lock()
            .unwrap()
            .iter()
            .filter(|(uuid, _)| !hide || !self.vanish.is_online_vanished(**uuid))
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

    fn load_plugin_data_locked<'a>(
        &self,
        cache: &'a mut HashMap<String, serde_json::Map<String, Value>>,
        plugin: &str,
    ) -> std::result::Result<&'a mut serde_json::Map<String, Value>, std::io::Error> {
        if !cache.contains_key(plugin) {
            let path = self.plugin_data_path(plugin);
            let map = match std::fs::read(&path) {
                Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                    Ok(Value::Object(m)) => m,
                    _ => serde_json::Map::new(),
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
                Err(e) => return Err(e),
            };
            cache.insert(plugin.to_string(), map);
        }
        Ok(cache.get_mut(plugin).expect("just inserted"))
    }

    fn plugin_data_get(&self, plugin: &str, key: &str) -> Value {
        let mut cache = self.data_cache.lock().unwrap();
        let Ok(map) = self.load_plugin_data_locked(&mut cache, plugin) else {
            return Value::Null;
        };
        map.get(key).cloned().unwrap_or(Value::Null)
    }

    fn plugin_data_keys(&self, plugin: &str, prefix: Option<&str>) -> Value {
        let mut cache = self.data_cache.lock().unwrap();
        let Ok(map) = self.load_plugin_data_locked(&mut cache, plugin) else {
            return Value::Array(Vec::new());
        };
        let mut keys: Vec<String> = map
            .keys()
            .filter(|k| prefix.is_none_or(|p| k.starts_with(p)))
            .cloned()
            .collect();
        keys.sort();
        Value::Array(keys.into_iter().map(Value::String).collect())
    }

    fn plugin_data_set(&self, plugin: &str, key: &str, value: &Value) -> Value {
        let mut cache = self.data_cache.lock().unwrap();
        let path = self.plugin_data_path(plugin);
        let map = match self.load_plugin_data_locked(&mut cache, plugin) {
            Ok(m) => m,
            Err(e) => return serde_json::json!({"error": format!("read data failed: {e}")}),
        };
        if value.is_null() && !map.contains_key(key) && !path.exists() {
            return serde_json::json!({"ok": true});
        }
        let prev = if value.is_null() {
            map.remove(key)
        } else {
            map.insert(key.to_string(), value.clone())
        };
        let out = match serde_json::to_vec_pretty(&Value::Object(map.clone())) {
            Ok(b) => b,
            Err(e) => {
                match prev {
                    Some(old) => {
                        map.insert(key.to_string(), old);
                    }
                    None => {
                        map.remove(key);
                    }
                }
                return serde_json::json!({"error": format!("serialize data failed: {e}")});
            }
        };
        if let Some(parent) = path.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            match prev {
                Some(old) => {
                    map.insert(key.to_string(), old);
                }
                None => {
                    map.remove(key);
                }
            }
            return serde_json::json!({"error": format!("create data dir failed: {e}")});
        }
        let seq = self.data_tmp_seq.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".{plugin}.data.json.tmp.{}.{seq}", std::process::id());
        let tmp_path = path.with_file_name(tmp_name);
        if let Err(e) =
            std::fs::write(&tmp_path, &out).and_then(|()| std::fs::rename(&tmp_path, &path))
        {
            let _ = std::fs::remove_file(&tmp_path);
            match prev {
                Some(old) => {
                    map.insert(key.to_string(), old);
                }
                None => {
                    map.remove(key);
                }
            }
            return serde_json::json!({"error": format!("write data failed: {e}")});
        }
        serde_json::json!({"ok": true})
    }

    pub fn mark_global_dirty(&self) {
        self.global_dirty.store(true, Ordering::Release);
    }

    pub fn mark_ping_dirty(&self) {
        self.ping_dirty.store(true, Ordering::Release);
    }

    pub fn mark_hud_dirty(&self) {
        self.hud_dirty.store(true, Ordering::Release);
    }

    pub fn tick_hud(&self, now: Instant) {
        let dirty = self.hud_dirty.swap(false, Ordering::AcqRel);
        let interval_ms = self
            .hud_interval_ms
            .load(Ordering::Acquire)
            .max(hud::MIN_REFRESH_MS);
        let due = if dirty {
            true
        } else {
            let last = *self.last_hud_render.lock().unwrap();
            let threshold = Duration::from_millis(interval_ms.saturating_sub(5));
            last.is_none_or(|t| now.saturating_duration_since(t) >= threshold)
        };
        if !due {
            return;
        }

        if self.hud.lock().unwrap().is_idle() {
            *self.last_hud_render.lock().unwrap() = Some(now);
            return;
        }

        let (online_count, server_counts, snaps) = self.snapshot_players();

        struct PlayMeta {
            uuid_str: String,
            meta: crate::perms::Meta,
        }

        let mut in_play_indices = Vec::new();
        let mut play_metas = Vec::new();
        for (idx, s) in snaps.iter().enumerate() {
            if !s.in_play {
                continue;
            }
            let (uuid_str, meta) = self.resolve_player_meta(s);
            in_play_indices.push(idx);
            play_metas.push(PlayMeta { uuid_str, meta });
        }

        let max_players = self.cfg().max_players.max(0) as usize;
        let now_ms = current_now_ms();

        let changes: Vec<(usize, hud::RenderedActions)> = {
            let server_online: HashMap<&str, usize> = server_counts
                .iter()
                .map(|(k, &v)| (k.as_str(), v))
                .collect();
            let inputs: Vec<hud::PlayerRenderInput<'_>> = in_play_indices
                .iter()
                .zip(play_metas.iter())
                .map(|(&snap_idx, pm)| {
                    let s = &snaps[snap_idx];
                    hud::PlayerRenderInput {
                        uuid: s.uuid,
                        session_seq: s.session_seq,
                        ctx: Self::player_context(s, &pm.uuid_str, &pm.meta),
                    }
                })
                .collect();
            let mut hud = self.hud.lock().unwrap();
            hud.render_all(online_count, max_players, server_online, now_ms, &inputs)
        };

        *self.last_hud_render.lock().unwrap() = Some(now);

        let mut sends: Vec<(mpsc::UnboundedSender<Control>, Control)> = Vec::new();
        let mut look_updates: Vec<(Uuid, tab::Look)> = Vec::new();

        for (in_play_pos, actions) in changes {
            let s = &snaps[in_play_indices[in_play_pos]];
            if let Some((header, footer)) = actions.header_footer {
                sends.push((
                    s.control.clone(),
                    Control::TabHeaderFooter { header, footer },
                ));
            }
            if let Some(look) = actions.look {
                look_updates.push((s.uuid, look));
            }
            for (key, bar) in actions.bars {
                sends.push((s.control.clone(), Control::BossBar { key, bar }));
            }
            if let Some(sb) = actions.sidebar {
                sends.push((s.control.clone(), Control::Sidebar(sb)));
            }
        }

        for (uuid, look) in look_updates {
            if self.looks.set(uuid, look.clone()) {
                self.mark_global_dirty();
                for s in &snaps {
                    sends.push((s.control.clone(), Control::LookChanged(uuid, look.clone())));
                }
            }
        }

        for (tx, msg) in sends {
            let _ = tx.send(msg);
        }
    }

    fn snapshot_players(&self) -> (usize, HashMap<String, usize>, Vec<PlayerSnap>) {
        let hide = self.vanish.has_online_vanished();
        let players = self.players.lock().unwrap();
        let mut visible_online = 0usize;
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut list = Vec::with_capacity(players.len());
        for (&uuid, p) in players.iter() {
            let vanished = hide && self.vanish.is_online_vanished(uuid);
            if !vanished {
                visible_online += 1;
                if !p.server.is_empty() {
                    *counts.entry(p.server.clone()).or_insert(0) += 1;
                }
            }
            list.push(PlayerSnap {
                uuid,
                session_seq: p.session_seq,
                name: p.name.clone(),
                server: p.server.clone(),
                protocol: p.protocol,
                ping: match p.ping.load(Ordering::Relaxed) {
                    u32::MAX => None,
                    v => Some(v),
                },
                in_play: p.in_play.load(Ordering::Acquire),
                control: p.control.clone(),
            });
        }
        (visible_online, counts, list)
    }

    fn resolve_player_meta(&self, s: &PlayerSnap) -> (String, crate::perms::Meta) {
        let srv = (!s.server.is_empty()).then_some(s.server.as_str());
        let meta = self
            .perms
            .meta(s.uuid, srv)
            .unwrap_or_else(|| crate::perms::Meta {
                group: crate::perms::DEFAULT_GROUP.to_string(),
                prefix: None,
                suffix: None,
                weight: 0,
            });
        (s.uuid.to_string(), meta)
    }

    fn player_context<'a>(
        s: &'a PlayerSnap,
        uuid_str: &'a str,
        meta: &'a crate::perms::Meta,
    ) -> hud::PlayerContext<'a> {
        hud::PlayerContext {
            name: &s.name,
            uuid: uuid_str,
            server: &s.server,
            ping: s.ping,
            prefix: meta.prefix.as_deref().unwrap_or(""),
            suffix: meta.suffix.as_deref().unwrap_or(""),
            group: &meta.group,
            weight: meta.weight,
        }
    }

    fn render_for_targets(
        &self,
        target: &str,
        mut build: impl FnMut(&hud::PlayerContext<'_>, &hud::TickContext<'_>) -> Control,
    ) -> usize {
        let (online_count, server_counts, snaps) = self.snapshot_players();
        let parsed_uuid = if target == "*" {
            None
        } else {
            Uuid::parse_str(target).ok()
        };
        let matching: Vec<&PlayerSnap> = snaps
            .iter()
            .filter(|s| {
                // "*" reaches players in play; a named player may still be joining or
                // switching, and their session queues titles until they are in play.
                if target == "*" {
                    s.in_play
                } else {
                    match parsed_uuid {
                        Some(u) => s.uuid == u,
                        None => s.name.eq_ignore_ascii_case(target),
                    }
                }
            })
            .collect();
        if matching.is_empty() {
            return 0;
        }

        let metas: Vec<(String, crate::perms::Meta)> = matching
            .iter()
            .map(|s| self.resolve_player_meta(s))
            .collect();
        let max_players = self.cfg().max_players.max(0) as usize;
        let now_ms = current_now_ms();
        let server_online: HashMap<&str, usize> = server_counts
            .iter()
            .map(|(k, &v)| (k.as_str(), v))
            .collect();

        let controls: Vec<Control> = {
            let hud = self.hud.lock().unwrap();
            let tick = hud::TickContext::new(
                online_count,
                max_players,
                server_online,
                now_ms,
                &hud.settings,
            );
            matching
                .iter()
                .zip(metas.iter())
                .map(|(s, (uuid_str, meta))| {
                    let pctx = Self::player_context(s, uuid_str, meta);
                    build(&pctx, &tick)
                })
                .collect()
        };

        let mut sent = 0usize;
        for (s, ctrl) in matching.into_iter().zip(controls) {
            if s.control.send(ctrl).is_ok() {
                sent += 1;
            }
        }
        sent
    }

    fn send_play_control(&self, target: &str, mut make: impl FnMut() -> Control) -> usize {
        let players = self.players.lock().unwrap();
        if target == "*" {
            let mut count = 0usize;
            for p in players.values() {
                if p.in_play.load(Ordering::Acquire) && p.control.send(make()).is_ok() {
                    count += 1;
                }
            }
            return count;
        }
        let found = find_player_entry(&players, target);
        match found {
            Some(p) if p.control.send(make()).is_ok() => 1,
            _ => 0,
        }
    }

    pub fn tick_global(&self, now: Instant) {
        let dirty = self.global_dirty.swap(false, Ordering::AcqRel);
        let ping_due = if self.ping_dirty.load(Ordering::Acquire) {
            let last = *self.last_ping_sync.lock().unwrap();
            // Ping-only changes refresh the shared tab list every 5 s (vanilla: 30 s).
            last.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(5))
        } else {
            false
        };
        if !dirty && !ping_due {
            return;
        }
        if self.ping_dirty.swap(false, Ordering::AcqRel) {
            *self.last_ping_sync.lock().unwrap() = Some(now);
        }

        let groups = self.global_groups.read().unwrap().clone();
        let Some(groups) = groups.filter(|g| !g.is_empty()) else {
            if self.global_active.swap(false, Ordering::AcqRel) {
                let controls: Vec<mpsc::UnboundedSender<Control>> = self
                    .players
                    .lock()
                    .unwrap()
                    .values()
                    .map(|p| p.control.clone())
                    .collect();
                for tx in controls {
                    let _ = tx.send(Control::TabGlobal(Vec::new()));
                }
            }
            return;
        };
        self.global_active.store(true, Ordering::Release);

        struct SnapshotPlayer {
            uuid: Uuid,
            name: String,
            server: String,
            properties: Arc<Vec<Property>>,
            ping: u32,
            control: mpsc::UnboundedSender<Control>,
        }

        struct Viewer {
            uuid: Uuid,
            server: String,
            entry: Arc<tab::Entry>,
            control: mpsc::UnboundedSender<Control>,
        }

        let snapshot: Vec<SnapshotPlayer> = {
            let players = self.players.lock().unwrap();
            players
                .iter()
                .filter(|(_, p)| p.in_play.load(Ordering::Acquire) && !p.server.is_empty())
                .map(|(uuid, p)| SnapshotPlayer {
                    uuid: *uuid,
                    name: p.name.clone(),
                    server: p.server.clone(),
                    properties: Arc::clone(&p.properties),
                    ping: p.ping.load(Ordering::Relaxed),
                    control: p.control.clone(),
                })
                .collect()
        };

        let mut cache = self.global_entries.lock().unwrap();
        let viewers: Vec<Viewer> = snapshot
            .into_iter()
            .map(|p| {
                let look = self.looks.get(p.uuid).unwrap_or_default();
                let latency = if p.ping == u32::MAX {
                    0
                } else {
                    p.ping.min(i32::MAX as u32) as i32
                };
                let fresh = tab::Entry {
                    uuid: p.uuid,
                    name: p.name,
                    properties: p.properties,
                    latency,
                    look,
                };
                let entry = match cache.get(&p.uuid) {
                    Some(old) if **old == fresh => Arc::clone(old),
                    _ => {
                        let e = Arc::new(fresh);
                        cache.insert(p.uuid, Arc::clone(&e));
                        e
                    }
                };
                Viewer {
                    uuid: p.uuid,
                    server: p.server,
                    entry,
                    control: p.control,
                }
            })
            .collect();
        let online: std::collections::HashSet<Uuid> = viewers.iter().map(|v| v.uuid).collect();
        cache.retain(|uuid, _| online.contains(uuid));
        drop(cache);

        let any_vanished = self.vanish.has_online_vanished();
        for viewer in &viewers {
            let viewer_can_see = !any_vanished
                || self
                    .perms
                    .check(
                        viewer.uuid,
                        vanish::PERM_SEE,
                        (!viewer.server.is_empty()).then_some(viewer.server.as_str()),
                    )
                    .or(false);
            let wanted: Vec<Arc<tab::Entry>> = viewers
                .iter()
                .filter(|other| {
                    other.uuid != viewer.uuid
                        && shares_group(&groups, &viewer.server, &other.server)
                        && (viewer_can_see || !self.vanish.is_online_vanished(other.uuid))
                })
                .map(|other| Arc::clone(&other.entry))
                .collect();
            let _ = viewer.control.send(Control::TabGlobal(wanted));
        }
    }

    fn plugin_config(&self, plugin: &str, default_toml: &str) -> Value {
        let _guard = self.data_cache.lock().unwrap();
        let path = self.plugins_dir().join(format!("{plugin}.toml"));
        let text = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(parent) = path.parent()
                    && let Err(e) = std::fs::create_dir_all(parent)
                {
                    return err_json(&format!("create config dir failed: {e}"));
                }
                if let Err(e) = std::fs::write(&path, default_toml) {
                    return err_json(&format!("write config failed: {e}"));
                }
                default_toml.to_string()
            }
            Err(e) => return err_json(&format!("read config failed: {e}")),
        };
        let parsed: toml::Value = match toml::from_str(&text) {
            Ok(v) => v,
            Err(e) => return err_json(&format!("parse config failed: {e}")),
        };
        match toml_to_json(parsed) {
            Ok(v) => v,
            Err(msg) => err_json(msg),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_player_json(
        &self,
        uuid: Uuid,
        name: &str,
        ip: &str,
        server: Option<&str>,
        protocol: i32,
        ping_raw: u32,
        bedrock: Option<&FloodgateData>,
    ) -> Value {
        let srv = server.filter(|s| !s.is_empty());
        let meta = self
            .perms
            .meta(uuid, srv)
            .unwrap_or_else(|| crate::perms::Meta {
                group: crate::perms::DEFAULT_GROUP.to_string(),
                prefix: None,
                suffix: None,
                weight: 0,
            });
        let ping = (ping_raw != u32::MAX).then_some(ping_raw);
        let bedrock_json = bedrock
            .map(FloodgateData::to_plugin_json)
            .unwrap_or(Value::Null);
        serde_json::json!({
            "uuid": uuid.to_string(),
            "name": name,
            "ip": ip,
            "server": srv,
            "protocol": protocol,
            "ping": ping,
            "group": meta.group,
            "prefix": meta.prefix,
            "suffix": meta.suffix,
            "weight": meta.weight,
            "bedrock": bedrock_json,
            "vanished": self.vanish.is_vanished(uuid),
        })
    }

    fn resolve_target(
        &self,
        players: &HashMap<Uuid, PlayerEntry>,
        target: &hud::TargetPlayer,
    ) -> hud::ResolvedTarget {
        match target {
            hud::TargetPlayer::All => hud::ResolvedTarget::All(players.len()),
            hud::TargetPlayer::One(name) => {
                let found = if let Ok(uuid) = Uuid::parse_str(name) {
                    players.get(&uuid).map(|p| (uuid, p.session_seq))
                } else {
                    players
                        .iter()
                        .find(|(_, p)| p.name.eq_ignore_ascii_case(name))
                        .map(|(&u, p)| (u, p.session_seq))
                };
                hud::ResolvedTarget::One(found)
            }
        }
    }

    fn op_tab(&self, request: &Value) -> Value {
        let Some(arr) = request.get("updates").and_then(Value::as_array) else {
            return err_json("missing 'updates' array");
        };
        let mut parsed = Vec::with_capacity(arr.len());
        for item in arr {
            match hud::parse_tab_update(item) {
                Ok(u) => parsed.push(u),
                Err(msg) => return err_json(&msg),
            }
        }

        let resolved: Vec<(hud::ParsedTabUpdate, hud::ResolvedTarget)> = {
            let players = self.players.lock().unwrap();
            parsed
                .into_iter()
                .map(|u| {
                    let target = self.resolve_target(&players, &u.player);
                    (u, target)
                })
                .collect()
        };

        let (updated, interval_ms) = {
            let mut hud = self.hud.lock().unwrap();
            let updated = hud.apply_tab(&resolved);
            let interval_ms = hud.effective_refresh_ms();
            (updated, interval_ms)
        };
        self.hud_interval_ms.store(interval_ms, Ordering::Release);
        self.mark_hud_dirty();
        serde_json::json!({"ok": true, "updated": updated})
    }

    fn op_nametag(&self, request: &Value) -> Value {
        let Some(arr) = request.get("updates").and_then(Value::as_array) else {
            return err_json("missing 'updates' array");
        };
        let mut parsed = Vec::with_capacity(arr.len());
        for item in arr {
            match hud::parse_nametag_update(item) {
                Ok(u) => parsed.push(u),
                Err(msg) => return err_json(&msg),
            }
        }

        let resolved: Vec<(hud::ParsedNameTagUpdate, hud::ResolvedTarget)> = {
            let players = self.players.lock().unwrap();
            parsed
                .into_iter()
                .map(|u| {
                    let target = self.resolve_target(&players, &u.player);
                    (u, target)
                })
                .collect()
        };

        let (updated, interval_ms) = {
            let mut hud = self.hud.lock().unwrap();
            let updated = hud.apply_nametag(&resolved);
            let interval_ms = hud.effective_refresh_ms();
            (updated, interval_ms)
        };
        self.hud_interval_ms.store(interval_ms, Ordering::Release);
        self.mark_hud_dirty();
        serde_json::json!({"ok": true, "updated": updated})
    }

    fn op_tab_global(&self, request: &Value) -> Value {
        let Some(raw_groups) = request.get("groups") else {
            return err_json("missing 'groups'");
        };
        let next = if raw_groups.is_null() {
            None
        } else {
            let Some(outer) = raw_groups.as_array() else {
                return err_json("'groups' must be an array or null");
            };
            let mut groups = Vec::with_capacity(outer.len());
            for g in outer {
                let Some(inner) = g.as_array() else {
                    return err_json("each group must be an array of server names");
                };
                let mut names = Vec::with_capacity(inner.len());
                for s in inner {
                    let Some(name) = s.as_str() else {
                        return err_json("server name in 'groups' must be a string");
                    };
                    names.push(name.to_string());
                }
                groups.push(names);
            }
            if groups.is_empty() {
                None
            } else {
                Some(groups)
            }
        };

        let changed = {
            let mut guard = self.global_groups.write().unwrap();
            if *guard != next {
                *guard = next;
                true
            } else {
                false
            }
        };
        if changed {
            self.mark_global_dirty();
        }
        serde_json::json!({"ok": true})
    }

    fn op_bossbar(&self, plugin: &str, request: &Value) -> Value {
        let Some(arr) = request.get("updates").and_then(Value::as_array) else {
            return err_json("missing 'updates' array");
        };
        let mut parsed = Vec::with_capacity(arr.len());
        for item in arr {
            match hud::parse_bossbar_update(item) {
                Ok(u) => parsed.push(u),
                Err(msg) => return err_json(&msg),
            }
        }

        let resolved: Vec<(hud::ParsedBossBarUpdate, hud::ResolvedTarget)> = {
            let players = self.players.lock().unwrap();
            parsed
                .into_iter()
                .map(|u| {
                    let target = self.resolve_target(&players, &u.player);
                    (u, target)
                })
                .collect()
        };

        let (updated, interval_ms) = {
            let mut hud = self.hud.lock().unwrap();
            let updated = match hud.apply_bossbar(plugin, &resolved) {
                Ok(n) => n,
                Err(msg) => return err_json(&msg),
            };
            let interval_ms = hud.effective_refresh_ms();
            (updated, interval_ms)
        };
        self.hud_interval_ms.store(interval_ms, Ordering::Release);
        self.mark_hud_dirty();
        serde_json::json!({"ok": true, "updated": updated})
    }

    fn op_sidebar(&self, request: &Value) -> Value {
        let Some(arr) = request.get("updates").and_then(Value::as_array) else {
            return err_json("missing 'updates' array");
        };
        let mut parsed = Vec::with_capacity(arr.len());
        for item in arr {
            match hud::parse_sidebar_update(item) {
                Ok(u) => parsed.push(u),
                Err(msg) => return err_json(&msg),
            }
        }

        let resolved: Vec<(hud::ParsedSidebarUpdate, hud::ResolvedTarget)> = {
            let players = self.players.lock().unwrap();
            parsed
                .into_iter()
                .map(|u| {
                    let target = self.resolve_target(&players, &u.player);
                    (u, target)
                })
                .collect()
        };

        let (updated, interval_ms) = {
            let mut hud = self.hud.lock().unwrap();
            let updated = match hud.apply_sidebar(&resolved) {
                Ok(n) => n,
                Err(msg) => return err_json(&msg),
            };
            let interval_ms = hud.effective_refresh_ms();
            (updated, interval_ms)
        };
        self.hud_interval_ms.store(interval_ms, Ordering::Release);
        self.mark_hud_dirty();
        serde_json::json!({"ok": true, "updated": updated})
    }

    fn op_hud_settings(&self, request: &Value) -> Value {
        let interval_ms = {
            let mut hud = self.hud.lock().unwrap();
            if let Err(msg) = hud.settings.apply_json(request) {
                return err_json(&msg);
            }
            hud.effective_refresh_ms()
        };
        self.hud_interval_ms.store(interval_ms, Ordering::Release);
        self.mark_hud_dirty();
        serde_json::json!({"ok": true})
    }

    fn op_http(&self, plugin: &str, request: &Value) -> Value {
        let Some(url_str) = request.get("url").and_then(Value::as_str) else {
            return err_json("missing 'url'");
        };
        let Ok(url) = reqwest::Url::parse(url_str) else {
            return err_json("invalid 'url'");
        };
        if !matches!(url.scheme(), "http" | "https") {
            return err_json("only http:// and https:// URLs are allowed");
        }
        let Some(host) = url.host_str() else {
            return err_json("URL missing host");
        };
        let Some(instance_id) = self.current_instance_id(plugin) else {
            return err_json(&format!("host '{host}' is not allowed"));
        };
        if !self.plugins().http_allowed(plugin, host) {
            return err_json(&format!("host '{host}' is not allowed"));
        }

        let method = match request.get("method") {
            None | Some(Value::Null) => reqwest::Method::GET,
            Some(Value::String(s)) => match s.to_ascii_uppercase().as_str() {
                "GET" => reqwest::Method::GET,
                "POST" => reqwest::Method::POST,
                "PUT" => reqwest::Method::PUT,
                "PATCH" => reqwest::Method::PATCH,
                "DELETE" => reqwest::Method::DELETE,
                "HEAD" => reqwest::Method::HEAD,
                _ => return err_json("unsupported HTTP 'method'"),
            },
            Some(_) => return err_json("invalid 'method'"),
        };

        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(raw_headers) = request.get("headers")
            && !raw_headers.is_null()
        {
            let Some(map) = raw_headers.as_object() else {
                return err_json("'headers' must be an object");
            };
            for (k, v) in map {
                let Some(val_str) = v.as_str() else {
                    return err_json(&format!("header '{k}' value must be a string"));
                };
                let Ok(name) = reqwest::header::HeaderName::from_bytes(k.as_bytes()) else {
                    return err_json(&format!("invalid header name '{k}'"));
                };
                let Ok(val) = reqwest::header::HeaderValue::from_str(val_str) else {
                    return err_json(&format!("invalid header value for '{k}'"));
                };
                headers.insert(name, val);
            }
        }

        let body = match request.get("body") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return err_json("'body' must be a string"),
        };

        let timeout_ms = match request.get("timeout_ms") {
            None | Some(Value::Null) => DEFAULT_HTTP_TIMEOUT_MS,
            Some(v) => match v.as_u64() {
                Some(ms) if (1..=MAX_HTTP_TIMEOUT_MS).contains(&ms) => ms,
                _ => return err_json("'timeout_ms' must be an integer between 1 and 30000"),
            },
        };

        let Some(proxy) = self.self_ref.get().and_then(Weak::upgrade) else {
            return err_json("http runtime unavailable");
        };
        let Some(handle) = self.runtime_handle() else {
            return err_json("tokio runtime unavailable");
        };

        let id = self.next_http_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut inflight = self.http_inflight.lock().unwrap();
            let map = inflight.entry(plugin.to_string()).or_default();
            if map.len() >= MAX_HTTP_INFLIGHT_PER_PLUGIN {
                return err_json("too many in-flight HTTP requests (max 32)");
            }
            map.insert(id, instance_id);
        }

        let plugin_name = plugin.to_string();
        handle.spawn(async move {
            let mut guard = HttpInflightGuard {
                proxy: Arc::clone(&proxy),
                plugin: plugin_name.clone(),
                id,
                active: true,
            };

            let timeout_dur = Duration::from_millis(timeout_ms);
            let mut builder = proxy
                .plugin_http
                .request(method, url)
                .headers(headers)
                .timeout(timeout_dur);
            if let Some(body) = body {
                builder = builder.body(body);
            }

            let event = match tokio::time::timeout(timeout_dur, run_plugin_http(builder)).await {
                Ok(Ok((status, body))) => Event::HttpResponse {
                    id,
                    status,
                    body,
                    error: None,
                },
                Ok(Err(err)) => Event::HttpResponse {
                    id,
                    status: 0,
                    body: String::new(),
                    error: Some(err.to_string()),
                },
                Err(_) => Event::HttpResponse {
                    id,
                    status: 0,
                    body: String::new(),
                    error: Some("request timed out".to_string()),
                },
            };

            // If this HTTP request was started inside `sweep_init` during a reload, wait for
            // the reload swap to finish (or abort) before checking the active instance id.
            let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while proxy
                .init_instances
                .lock()
                .unwrap()
                .get(&plugin_name)
                .copied()
                == Some(instance_id)
                && tokio::time::Instant::now() < wait_deadline
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }

            if guard.take() {
                let plugins = proxy.plugins();
                if plugins.instance_id(&plugin_name) == Some(instance_id) {
                    plugins.notify_to(&plugin_name, &event, Arc::clone(&proxy) as Arc<dyn Host>);
                }
            }
        });

        serde_json::json!({"id": id})
    }

    fn op_login_decision(&self, plugin: &str, request: &Value) -> Value {
        let Some(player) = request.get("player").and_then(Value::as_str) else {
            return err_json("missing 'player'");
        };
        let deny = match request.get("deny") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return err_json("invalid 'deny'"),
        };

        let target_uuid = if let Ok(uuid) = Uuid::parse_str(player) {
            Some(uuid)
        } else {
            let joining = self.joining.lock().unwrap();
            joining
                .iter()
                .find(|(_, j)| j.name.eq_ignore_ascii_case(player))
                .map(|(u, _)| *u)
        };
        let Some(uuid) = target_uuid else {
            return serde_json::json!({"ok": false});
        };

        let notify = {
            let mut holds = self.login_holds.lock().unwrap();
            let Some(entry) = holds.get_mut(&uuid) else {
                return serde_json::json!({"ok": false});
            };
            let Some(pos) = entry.pending.iter().position(|p| p == plugin) else {
                return serde_json::json!({"ok": false});
            };
            entry.pending.remove(pos);
            if let Some(reason) = deny
                && entry.deny.is_none()
            {
                entry.deny = Some(reason);
            }
            entry.pending.is_empty().then(|| Arc::clone(&entry.notify))
        };
        if let Some(n) = notify {
            n.notify_one();
        }
        serde_json::json!({"ok": true})
    }

    fn op_title(&self, request: &Value) -> Value {
        let Some(player) = request
            .get("player")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return err_json("missing or empty 'player'");
        };
        let clear = match request.get("clear") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return err_json("invalid 'clear'"),
        };
        if clear {
            let updated = self.send_play_control(player, || Control::TitleClear);
            return serde_json::json!({"ok": true, "updated": updated});
        }

        let title_tpl = match parse_opt_str(request, "title") {
            Ok(v) => v,
            Err(msg) => return err_json(&msg),
        };
        let subtitle_tpl = match parse_opt_str(request, "subtitle") {
            Ok(v) => v,
            Err(msg) => return err_json(&msg),
        };
        let fade_in = match parse_opt_ticks(request, "fade_in") {
            Ok(v) => v,
            Err(msg) => return err_json(&msg),
        };
        let stay = match parse_opt_ticks(request, "stay") {
            Ok(v) => v,
            Err(msg) => return err_json(&msg),
        };
        let fade_out = match parse_opt_ticks(request, "fade_out") {
            Ok(v) => v,
            Err(msg) => return err_json(&msg),
        };

        if title_tpl.is_none()
            && subtitle_tpl.is_none()
            && fade_in.is_none()
            && stay.is_none()
            && fade_out.is_none()
        {
            return err_json("title op requires 'title', 'subtitle', 'clear', or timings");
        }

        let has_text = title_tpl.is_some() || subtitle_tpl.is_some();
        let times = Some((
            fade_in.unwrap_or(10),
            stay.unwrap_or(70),
            fade_out.unwrap_or(20),
        ));

        let updated = self.render_for_targets(player, |pctx, tick| {
            let title = if has_text {
                Some(match title_tpl {
                    Some(tpl) => hud::render_text(tpl, pctx, tick),
                    None => Text::new(),
                })
            } else {
                None
            };
            let subtitle = subtitle_tpl.map(|tpl| hud::render_text(tpl, pctx, tick));
            Control::Title {
                title,
                subtitle,
                times,
            }
        });
        serde_json::json!({"ok": true, "updated": updated})
    }

    fn op_actionbar(&self, request: &Value) -> Value {
        let Some(player) = request
            .get("player")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return err_json("missing or empty 'player'");
        };
        let Some(text_tpl) = request.get("text").and_then(Value::as_str) else {
            return err_json("missing or invalid 'text'");
        };
        let updated = self.render_for_targets(player, |pctx, tick| {
            Control::ActionBar(hud::render_text(text_tpl, pctx, tick))
        });
        serde_json::json!({"ok": true, "updated": updated})
    }

    fn op_sound(&self, request: &Value) -> Value {
        let Some(player) = request
            .get("player")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return err_json("missing or empty 'player'");
        };
        let Some(raw_sound) = request.get("sound").and_then(Value::as_str) else {
            return err_json("missing or invalid 'sound'");
        };
        let sound = match normalize_sound(raw_sound) {
            Ok(s) => s,
            Err(msg) => return err_json(msg),
        };
        let category = match request.get("category") {
            None | Some(Value::Null) => SoundCategory::Master,
            Some(Value::String(s)) => match SoundCategory::parse(s) {
                Some(c) => c,
                None => return err_json("invalid 'category'"),
            },
            Some(_) => return err_json("invalid 'category'"),
        };
        let volume = match request.get("volume") {
            None | Some(Value::Null) => 1.0f32,
            Some(v) => match v
                .as_f64()
                .filter(|n| n.is_finite() && (0.0..=10.0).contains(n))
            {
                Some(n) => n as f32,
                None => return err_json("invalid 'volume' (must be 0.0..=10.0)"),
            },
        };
        let pitch = match request.get("pitch") {
            None | Some(Value::Null) => 1.0f32,
            Some(v) => match v.as_f64().filter(|n| n.is_finite()) {
                Some(n) => (n as f32).clamp(0.5, 2.0),
                None => return err_json("invalid 'pitch'"),
            },
        };

        let updated = self.send_play_control(player, || Control::Sound {
            sound: sound.clone(),
            category,
            volume,
            pitch,
        });
        serde_json::json!({"ok": true, "updated": updated})
    }

    fn op_stop_sound(&self, request: &Value) -> Value {
        let Some(player) = request
            .get("player")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return err_json("missing or empty 'player'");
        };
        let sound = match request.get("sound") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => match normalize_sound(s) {
                Ok(norm) => Some(norm),
                Err(msg) => return err_json(msg),
            },
            Some(_) => return err_json("invalid 'sound'"),
        };
        let category = match request.get("category") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => match SoundCategory::parse(s) {
                Some(c) => Some(c),
                None => return err_json("invalid 'category'"),
            },
            Some(_) => return err_json("invalid 'category'"),
        };

        let updated = self.send_play_control(player, || Control::StopSound {
            sound: sound.clone(),
            category,
        });
        serde_json::json!({"ok": true, "updated": updated})
    }

    fn op_gui_open(&self, plugin: &str, request: &Value) -> Value {
        let mut parsed = match gui::parse_gui_open(request) {
            Ok(p) => p,
            Err(msg) => return err_json(&msg),
        };
        let (online_count, server_counts, snaps) = self.snapshot_players();
        let parsed_uuid = Uuid::parse_str(&parsed.player).ok();
        let Some(snap) = snaps.iter().find(|s| match parsed_uuid {
            Some(u) => s.uuid == u,
            None => s.name.eq_ignore_ascii_case(&parsed.player),
        }) else {
            return serde_json::json!({"ok": false});
        };
        if !snap.in_play {
            return serde_json::json!({"ok": false});
        }

        {
            let players = self.players.lock().unwrap();
            resolve_player_heads(&players, &mut parsed.items);
        }

        let slots = match gui::build_menu_slots(snap.protocol, parsed.rows, parsed.items) {
            Ok(s) => s,
            Err(msg) => return err_json(&msg),
        };

        let (uuid_str, meta) = self.resolve_player_meta(snap);
        let max_players = self.cfg().max_players.max(0) as usize;
        let now_ms = current_now_ms();
        let server_online: HashMap<&str, usize> = server_counts
            .iter()
            .map(|(k, &v)| (k.as_str(), v))
            .collect();
        let title = {
            let hud = self.hud.lock().unwrap();
            let tick = hud::TickContext::new(
                online_count,
                max_players,
                server_online,
                now_ms,
                &hud.settings,
            );
            let pctx = Self::player_context(snap, &uuid_str, &meta);
            hud::render_text(&parsed.title, &pctx, &tick)
        };

        let seq = self.next_gui_seq.fetch_add(1, Ordering::Relaxed);
        let mut players = self.players.lock().unwrap();
        let Some(entry) = players.get_mut(&snap.uuid) else {
            return serde_json::json!({"ok": false});
        };
        if entry.session_seq != snap.session_seq || !entry.in_play.load(Ordering::Acquire) {
            return serde_json::json!({"ok": false});
        }
        let ctrl = Control::GuiOpen {
            seq,
            plugin: plugin.to_string(),
            id: parsed.id.clone(),
            title,
            rows: parsed.rows,
            items: slots,
        };
        if entry.control.send(ctrl).is_err() {
            return serde_json::json!({"ok": false});
        }
        entry.open_gui = Some(gui::OpenGuiMeta {
            seq,
            plugin: plugin.to_string(),
            id: parsed.id,
            rows: parsed.rows,
        });
        serde_json::json!({"ok": true})
    }

    fn op_gui_set(&self, plugin: &str, request: &Value) -> Value {
        let mut parsed = match gui::parse_gui_set(request) {
            Ok(p) => p,
            Err(msg) => return err_json(&msg),
        };
        let players = self.players.lock().unwrap();
        let Some(entry) = find_player_entry(&players, &parsed.player) else {
            return serde_json::json!({"ok": false});
        };
        if !entry.in_play.load(Ordering::Acquire) {
            return serde_json::json!({"ok": false});
        }
        let Some(meta) = &entry.open_gui else {
            return serde_json::json!({"ok": false});
        };
        if meta.plugin != plugin || meta.id != parsed.id {
            return serde_json::json!({"ok": false});
        }
        resolve_player_heads(&players, &mut parsed.items);
        if let Err(msg) = gui::validate_slot_updates(entry.protocol, meta.rows, &parsed.items) {
            return err_json(&msg);
        }
        let ok = entry
            .control
            .send(Control::GuiSet {
                seq: meta.seq,
                updates: parsed.items,
            })
            .is_ok();
        serde_json::json!({"ok": ok})
    }

    fn op_gui_close(&self, plugin: &str, request: &Value) -> Value {
        let parsed = match gui::parse_gui_close(request) {
            Ok(p) => p,
            Err(msg) => return err_json(&msg),
        };
        let mut players = self.players.lock().unwrap();
        let Some(entry) = find_player_entry_mut(&mut players, &parsed.player) else {
            return serde_json::json!({"ok": false});
        };
        if !entry.in_play.load(Ordering::Acquire) {
            return serde_json::json!({"ok": false});
        }
        let Some(meta) = &entry.open_gui else {
            return serde_json::json!({"ok": false});
        };
        if meta.plugin != plugin || meta.id != parsed.id {
            return serde_json::json!({"ok": false});
        }
        let seq = meta.seq;
        entry.open_gui = None;
        let ok = entry.control.send(Control::GuiClose { seq }).is_ok();
        serde_json::json!({"ok": ok})
    }

    fn op_npc_create(&self, plugin: &str, request: &Value) -> Value {
        let Some(obj) = request.as_object() else {
            return err_json("npc_create request must be an object");
        };
        let id = match parse_npc_id(obj) {
            Ok(id) => id,
            Err(msg) => return err_json(&msg),
        };
        let server = match obj
            .get("server")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            Some(s) => s.to_string(),
            None => return err_json("missing or empty 'server'"),
        };
        let world = match obj.get("world") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(Value::String(_)) => return err_json("empty 'world'"),
            Some(_) => return err_json("invalid 'world'"),
        };
        let x = match parse_req_f64(obj, "x") {
            Ok(v) => v,
            Err(msg) => return err_json(&msg),
        };
        let y = match parse_req_f64(obj, "y") {
            Ok(v) => v,
            Err(msg) => return err_json(&msg),
        };
        let z = match parse_req_f64(obj, "z") {
            Ok(v) => v,
            Err(msg) => return err_json(&msg),
        };
        let yaw = match parse_opt_f32(obj, "yaw") {
            Ok(v) => v.unwrap_or(0.0),
            Err(msg) => return err_json(&msg),
        };
        let pitch = match parse_opt_f32(obj, "pitch") {
            Ok(v) => v.unwrap_or(0.0),
            Err(msg) => return err_json(&msg),
        };
        let hologram = match parse_npc_hologram(obj) {
            Ok(Some(h)) => h,
            Ok(None) => Vec::new(),
            Err(msg) => return err_json(&msg),
        };
        let look_at_players = match obj.get("look_at_players") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(b)) => *b,
            Some(_) => return err_json("invalid 'look_at_players'"),
        };
        let skin_spec = match parse_npc_skin_spec(obj) {
            Ok(s) => s,
            Err(msg) => return err_json(&msg),
        };

        let (skin, fetch_target) = match skin_spec {
            NpcSkinPatch::Keep | NpcSkinPatch::Clear => (None, None),
            NpcSkinPatch::Direct(s) => (Some(s), None),
            NpcSkinPatch::Player(name) => match self.resolve_skin_player(&name) {
                Some(s) => (Some(s), None),
                None => (None, Some(name)),
            },
        };

        let npc = Arc::new(npc::Npc::new(
            plugin,
            id.clone(),
            server,
            world,
            x,
            y,
            z,
            yaw,
            pitch,
            skin,
            hologram,
            look_at_players,
        ));
        let key = (plugin.to_string(), id.clone());
        let skin_req_id = fetch_target
            .as_ref()
            .map(|_| self.next_skin_req_id.fetch_add(1, Ordering::Relaxed));
        let owner_id = self.current_instance_id(plugin);

        {
            let mut npcs = self.npcs.write().unwrap();
            if !npcs.contains_key(&key)
                && npcs.keys().filter(|(p, _)| p == plugin).count() >= MAX_NPCS_PER_PLUGIN
            {
                return err_json("NPC limit reached (max 256 per plugin)");
            }
            npcs.insert(
                key.clone(),
                NpcEntry {
                    npc: Arc::clone(&npc),
                    instance_id: owner_id,
                },
            );
            let mut pending = self.pending_skins.lock().unwrap();
            if let Some(req_id) = skin_req_id {
                pending.insert(key, req_id);
            } else {
                pending.remove(&key);
            }
        }

        self.broadcast(|| Control::NpcChanged(Arc::clone(&npc)));
        if let (Some(target), Some(req_id)) = (fetch_target, skin_req_id) {
            self.spawn_skin_fetch(plugin, &id, npc.uuid, &target, req_id);
        }
        serde_json::json!({"ok": true})
    }

    fn op_npc_update(&self, plugin: &str, request: &Value) -> Value {
        let Some(obj) = request.as_object() else {
            return err_json("npc_update request must be an object");
        };
        let id = match parse_npc_id(obj) {
            Ok(id) => id,
            Err(msg) => return err_json(&msg),
        };
        if obj.contains_key("server") || obj.contains_key("world") {
            return err_json("'server' and 'world' cannot be updated");
        }
        let x = match parse_patch_f64(obj, "x") {
            Ok(v) => v,
            Err(msg) => return err_json(&msg),
        };
        let y = match parse_patch_f64(obj, "y") {
            Ok(v) => v,
            Err(msg) => return err_json(&msg),
        };
        let z = match parse_patch_f64(obj, "z") {
            Ok(v) => v,
            Err(msg) => return err_json(&msg),
        };
        let yaw = match parse_patch_f32(obj, "yaw") {
            Ok(v) => v,
            Err(msg) => return err_json(&msg),
        };
        let pitch = match parse_patch_f32(obj, "pitch") {
            Ok(v) => v,
            Err(msg) => return err_json(&msg),
        };
        let hologram = match parse_npc_hologram(obj) {
            Ok(h) => h,
            Err(msg) => return err_json(&msg),
        };
        let look_at_players = match obj.get("look_at_players") {
            None => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => return err_json("invalid 'look_at_players'"),
        };
        let skin_spec = match parse_npc_skin_spec(obj) {
            Ok(s) => s,
            Err(msg) => return err_json(&msg),
        };

        let mut fetch_target = None;
        let resolved_skin: Option<Option<npc::Skin>> = match skin_spec {
            NpcSkinPatch::Keep => None,
            NpcSkinPatch::Clear => Some(None),
            NpcSkinPatch::Direct(s) => Some(Some(s)),
            NpcSkinPatch::Player(name) => match self.resolve_skin_player(&name) {
                Some(s) => Some(Some(s)),
                None => {
                    fetch_target = Some(name);
                    Some(None)
                }
            },
        };

        let key = (plugin.to_string(), id.clone());
        let skin_req_id = fetch_target
            .as_ref()
            .map(|_| self.next_skin_req_id.fetch_add(1, Ordering::Relaxed));

        let is_skin_patched = resolved_skin.is_some();
        let owner_id = self.current_instance_id(plugin);
        let updated = {
            let mut npcs = self.npcs.write().unwrap();
            let Some(existing) = npcs.get(&key) else {
                return serde_json::json!({"ok": false});
            };
            let existing_owner = existing.instance_id;
            let mut next = (*existing.npc).clone();
            if let Some(v) = x {
                next.x = v;
            }
            if let Some(v) = y {
                next.y = v;
            }
            if let Some(v) = z {
                next.z = v;
            }
            if let Some(v) = yaw {
                next.yaw = v;
            }
            if let Some(v) = pitch {
                next.pitch = v;
            }
            if let Some(h) = hologram {
                next.hologram = h;
            }
            if let Some(l) = look_at_players {
                next.look_at_players = l;
            }
            if let Some(s) = resolved_skin {
                next.skin = s;
            }
            let arc = Arc::new(next);
            npcs.insert(
                key.clone(),
                NpcEntry {
                    npc: Arc::clone(&arc),
                    instance_id: owner_id.or(existing_owner),
                },
            );

            let mut pending = self.pending_skins.lock().unwrap();
            if let Some(req_id) = skin_req_id {
                pending.insert(key, req_id);
            } else if is_skin_patched {
                pending.remove(&key);
            }
            arc
        };

        self.broadcast(|| Control::NpcChanged(Arc::clone(&updated)));
        if let (Some(target), Some(req_id)) = (fetch_target, skin_req_id) {
            self.spawn_skin_fetch(plugin, &id, updated.uuid, &target, req_id);
        }
        serde_json::json!({"ok": true})
    }

    fn op_npc_remove(&self, plugin: &str, request: &Value) -> Value {
        let Some(obj) = request.as_object() else {
            return err_json("npc_remove request must be an object");
        };
        let id = match parse_npc_id(obj) {
            Ok(id) => id,
            Err(msg) => return err_json(&msg),
        };
        let key = (plugin.to_string(), id.clone());
        let removed = {
            let mut npcs = self.npcs.write().unwrap();
            let removed = npcs.remove(&key).is_some();
            if removed {
                self.pending_skins.lock().unwrap().remove(&key);
            }
            removed
        };
        if removed {
            self.broadcast(|| Control::NpcRemoved {
                plugin: plugin.to_string(),
                id: id.clone(),
            });
        }
        serde_json::json!({"ok": removed})
    }

    fn op_npc_list(&self, plugin: &str) -> Value {
        let mut items: Vec<Arc<npc::Npc>> = {
            let npcs = self.npcs.read().unwrap();
            npcs.iter()
                .filter(|((p, _), _)| p == plugin)
                .map(|(_, entry)| Arc::clone(&entry.npc))
                .collect()
        };
        items.sort_by(|a, b| a.id.cmp(&b.id));
        Value::Array(items.iter().map(|n| npc_to_json(n)).collect())
    }

    fn resolve_perm_user_uuid(&self, player: &str) -> std::result::Result<Uuid, String> {
        if let Some((uuid, _)) = self.lookup_player_perm(player) {
            return Ok(uuid);
        }
        let perms = Arc::clone(&self.perms);
        let target = player.to_string();
        let found = block_on_runtime(self.runtime_handle(), async move {
            perms.find_user(&target).await
        })?
        .map_err(|e| format!("failed to look up player '{player}': {e:#}"))?;
        found
            .map(|u| u.uuid)
            .ok_or_else(|| format!("unknown player '{player}'"))
    }

    fn op_perm_user_set(&self, plugin: &str, request: &Value) -> Value {
        if !self.plugins().permissions_allowed(plugin) {
            return err_json(
                "permission mutation ops require \"permissions\": true in plugin manifest",
            );
        }
        let Some(player) = request
            .get("player")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return err_json("missing or empty 'player'");
        };
        let Some(permission) = request
            .get("permission")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_whitespace))
        else {
            return err_json("missing or invalid 'permission'");
        };
        let value = match request.get("value") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(b)) => *b,
            Some(_) => return err_json("invalid 'value'"),
        };
        let server = match parse_opt_perm_server(request) {
            Ok(s) => s,
            Err(e) => return err_json(&e),
        };
        let expiry = match parse_opt_expiry_secs(request) {
            Ok(e) => e,
            Err(e) => return err_json(&e),
        };
        let uuid = match self.resolve_perm_user_uuid(player) {
            Ok(u) => u,
            Err(e) => return err_json(&e),
        };
        let mut node = PermNode::new(permission);
        node.value = value;
        node.server = server;
        node.expiry = expiry;
        let perms = Arc::clone(&self.perms);
        match block_on_runtime(self.runtime_handle(), async move {
            perms.set_user_node(uuid, node).await
        }) {
            Ok(Ok(())) => {
                self.bump_perm_epoch();
                self.mark_hud_dirty();
                serde_json::json!({"ok": true})
            }
            Ok(Err(e)) => err_json(&format!("failed to set permission: {e:#}")),
            Err(e) => err_json(&e),
        }
    }

    fn op_perm_user_unset(&self, plugin: &str, request: &Value) -> Value {
        if !self.plugins().permissions_allowed(plugin) {
            return err_json(
                "permission mutation ops require \"permissions\": true in plugin manifest",
            );
        }
        let Some(player) = request
            .get("player")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return err_json("missing or empty 'player'");
        };
        let Some(permission) = request
            .get("permission")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_whitespace))
        else {
            return err_json("missing or invalid 'permission'");
        };
        let server = match parse_opt_perm_server(request) {
            Ok(s) => s,
            Err(e) => return err_json(&e),
        };
        let uuid = match self.resolve_perm_user_uuid(player) {
            Ok(u) => u,
            Err(e) => return err_json(&e),
        };
        let perms = Arc::clone(&self.perms);
        let key = permission.to_string();
        match block_on_runtime(self.runtime_handle(), async move {
            perms.unset_user_node(uuid, &key, server.as_deref()).await
        }) {
            Ok(Ok(removed)) => {
                if removed {
                    self.bump_perm_epoch();
                    self.mark_hud_dirty();
                }
                serde_json::json!({"ok": true, "removed": removed})
            }
            Ok(Err(e)) => err_json(&format!("failed to unset permission: {e:#}")),
            Err(e) => err_json(&e),
        }
    }

    fn op_perm_user_group_add(&self, plugin: &str, request: &Value) -> Value {
        if !self.plugins().permissions_allowed(plugin) {
            return err_json(
                "permission mutation ops require \"permissions\": true in plugin manifest",
            );
        }
        let Some(player) = request
            .get("player")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return err_json("missing or empty 'player'");
        };
        let Some(group) = request
            .get("group")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_whitespace))
        else {
            return err_json("missing or invalid 'group'");
        };
        let group_lower = group.to_ascii_lowercase();
        if self.perms.group(&group_lower).is_none() {
            return err_json(&format!("unknown group '{group_lower}'"));
        }
        let server = match parse_opt_perm_server(request) {
            Ok(s) => s,
            Err(e) => return err_json(&e),
        };
        let expiry = match parse_opt_expiry_secs(request) {
            Ok(e) => e,
            Err(e) => return err_json(&e),
        };
        let uuid = match self.resolve_perm_user_uuid(player) {
            Ok(u) => u,
            Err(e) => return err_json(&e),
        };
        let mut node = PermNode::inherit(&group_lower);
        node.server = server;
        node.expiry = expiry;
        let perms = Arc::clone(&self.perms);
        match block_on_runtime(self.runtime_handle(), async move {
            perms.set_user_node(uuid, node).await
        }) {
            Ok(Ok(())) => {
                self.bump_perm_epoch();
                self.mark_hud_dirty();
                serde_json::json!({"ok": true})
            }
            Ok(Err(e)) => err_json(&format!("failed to add group: {e:#}")),
            Err(e) => err_json(&e),
        }
    }

    fn op_perm_user_group_remove(&self, plugin: &str, request: &Value) -> Value {
        if !self.plugins().permissions_allowed(plugin) {
            return err_json(
                "permission mutation ops require \"permissions\": true in plugin manifest",
            );
        }
        let Some(player) = request
            .get("player")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return err_json("missing or empty 'player'");
        };
        let Some(group) = request
            .get("group")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_whitespace))
        else {
            return err_json("missing or invalid 'group'");
        };
        let group_lower = group.to_ascii_lowercase();
        let server = match parse_opt_perm_server(request) {
            Ok(s) => s,
            Err(e) => return err_json(&e),
        };
        let uuid = match self.resolve_perm_user_uuid(player) {
            Ok(u) => u,
            Err(e) => return err_json(&e),
        };
        let perms = Arc::clone(&self.perms);
        let key = format!("group.{group_lower}");
        match block_on_runtime(self.runtime_handle(), async move {
            perms.unset_user_node(uuid, &key, server.as_deref()).await
        }) {
            Ok(Ok(removed)) => {
                if removed {
                    self.bump_perm_epoch();
                    self.mark_hud_dirty();
                }
                serde_json::json!({"ok": true, "removed": removed})
            }
            Ok(Err(e)) => err_json(&format!("failed to remove group: {e:#}")),
            Err(e) => err_json(&e),
        }
    }

    fn op_anticheat_info(&self, request: &Value) -> Value {
        let Some(target) = request
            .get("player")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return err_json("missing or empty 'player'");
        };
        let Some(summary) = self.ac_player_summary(target) else {
            return Value::Null;
        };
        let now = Instant::now();
        let exempt = summary.bypass_perm || summary.snapshot.has_temp_exemption(now);
        let checks: serde_json::Map<String, Value> = summary
            .snapshot
            .check_vls
            .into_iter()
            .map(|(k, v)| (k.to_string(), Value::from(v)))
            .collect();
        serde_json::json!({
            "total": summary.snapshot.total_vl,
            "checks": Value::Object(checks),
            "exempt": exempt,
        })
    }

    fn op_anticheat_exempt(&self, request: &Value) -> Value {
        let Some(target) = request
            .get("player")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return err_json("missing or empty 'player'");
        };
        let duration = match request.get("seconds") {
            None | Some(Value::Null) => None,
            Some(v) => match v.as_u64() {
                Some(0) => None,
                Some(secs) => Some(Duration::from_secs(secs)),
                None => return err_json("invalid 'seconds' (expected non-negative integer)"),
            },
        };
        let check = match request.get("check") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.is_empty() => {
                if !anticheat::is_known_check(s) {
                    return err_json(&format!("unknown check '{s}'"));
                }
                Some(s.as_str())
            }
            Some(_) => return err_json("invalid 'check'"),
        };
        let ok = self.ac_exempt(target, duration, check).is_some();
        serde_json::json!({"ok": ok})
    }

    fn op_anticheat_reset(&self, request: &Value) -> Value {
        let Some(target) = request
            .get("player")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return err_json("missing or empty 'player'");
        };
        let check = match request.get("check") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.is_empty() => {
                if !anticheat::is_known_check(s) {
                    return err_json(&format!("unknown check '{s}'"));
                }
                Some(s.as_str())
            }
            Some(_) => return err_json("invalid 'check'"),
        };
        let ok = self.ac_reset(target, check).is_some();
        serde_json::json!({"ok": ok})
    }

    fn op_player_position(&self, request: &Value) -> Value {
        let Some(target) = request
            .get("player")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return err_json("missing or empty 'player'");
        };
        let found = {
            let players = self.players.lock().unwrap();
            let Some(entry) = find_player_entry(&players, target) else {
                return Value::Null;
            };
            if !entry.in_play.load(Ordering::Acquire) || entry.server.is_empty() {
                return Value::Null;
            }
            (entry.server.clone(), Arc::clone(&entry.position))
        };
        let (server, pos_arc) = found;
        let guard = pos_arc.lock().unwrap();
        let Some(pos) = guard.as_ref() else {
            return Value::Null;
        };
        serde_json::json!({
            "server": server,
            "world": pos.world,
            "x": pos.x,
            "y": pos.y,
            "z": pos.z,
            "yaw": pos.yaw,
            "pitch": pos.pitch,
        })
    }

    fn op_transfer(&self, request: &Value) -> Value {
        let Some(player) = request.get("player").and_then(Value::as_str) else {
            return err_json("missing 'player'");
        };
        let Some(host) = request
            .get("host")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return err_json("missing or empty 'host'");
        };
        let Some(port_u64) = request.get("port").and_then(Value::as_u64) else {
            return err_json("missing or invalid 'port'");
        };
        let Some(port) = u16::try_from(port_u64).ok().filter(|&p| p > 0) else {
            return err_json("invalid 'port'");
        };
        let players = self.players.lock().unwrap();
        let ok = match find_player_entry(&players, player) {
            Some(entry) if entry.protocol >= p::V1_20_5 => entry
                .control
                .send(Control::Transfer {
                    host: host.to_string(),
                    port,
                })
                .is_ok(),
            _ => false,
        };
        serde_json::json!({"ok": ok})
    }

    fn resolve_skin_player(&self, target: &str) -> Option<npc::Skin> {
        {
            let players = self.players.lock().unwrap();
            if let Some((_, entry)) = find_player_with_uuid(&players, target)
                && let Some(prop) = entry.properties.iter().find(|p| p.name == "textures")
                && let Some(sig) = &prop.signature
                && !prop.value.is_empty()
                && !sig.is_empty()
            {
                return Some(npc::Skin {
                    value: prop.value.clone(),
                    signature: sig.clone(),
                });
            }
        }
        self.cached_skin(target)
    }

    fn cached_skin(&self, target: &str) -> Option<npc::Skin> {
        let key = target.to_ascii_lowercase();
        let now = Instant::now();
        let mut cache = self.skin_cache.lock().unwrap();
        if let Some(entry) = cache.get(&key) {
            if now.duration_since(entry.fetched_at) < SKIN_CACHE_TTL {
                return Some(entry.skin.clone());
            }
            cache.remove(&key);
        }
        None
    }

    fn cache_skin(&self, target: &str, skin: npc::Skin) {
        let key = target.to_ascii_lowercase();
        let now = Instant::now();
        let mut cache = self.skin_cache.lock().unwrap();
        cache.retain(|_, v| now.duration_since(v.fetched_at) < SKIN_CACHE_TTL);
        if !cache.contains_key(&key)
            && cache.len() >= MAX_SKIN_CACHE
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, v)| v.fetched_at)
                .map(|(k, _)| k.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(
            key,
            SkinCacheEntry {
                skin,
                fetched_at: now,
            },
        );
    }

    fn spawn_linked_skin_fetch(&self, uuid: &str) {
        if !self.fetch_skins {
            return;
        }
        let Some(proxy) = self.self_ref.get().and_then(Weak::upgrade) else {
            return;
        };
        let Some(handle) = self.runtime_handle() else {
            return;
        };
        let target = uuid.to_string();
        handle.spawn(async move {
            if let Some(skin) = fetch_mojang_skin(&proxy.http, &target).await {
                proxy.cache_skin(&target, skin);
            }
        });
    }

    fn spawn_skin_fetch(&self, plugin: &str, id: &str, npc_uuid: Uuid, target: &str, req_id: u64) {
        // Skip Mojang network calls in unit tests (online player skins and cache still work).
        if !self.fetch_skins {
            return;
        }
        let Some(proxy) = self.self_ref.get().and_then(Weak::upgrade) else {
            return;
        };
        let Some(handle) = self.runtime_handle() else {
            return;
        };
        let plugin = plugin.to_string();
        let id = id.to_string();
        let target = target.to_string();
        handle.spawn(async move {
            let Some(skin) = fetch_mojang_skin(&proxy.http, &target).await else {
                return;
            };
            proxy.cache_skin(&target, skin.clone());
            let updated = {
                let key = (plugin, id);
                let mut npcs = proxy.npcs.write().unwrap();
                let mut pending = proxy.pending_skins.lock().unwrap();
                if pending.get(&key) != Some(&req_id) {
                    None
                } else if let Some(cur) = npcs.get(&key)
                    && cur.npc.uuid == npc_uuid
                {
                    pending.remove(&key);
                    let mut next = (*cur.npc).clone();
                    next.skin = Some(skin);
                    let arc = Arc::new(next);
                    let instance_id = cur.instance_id;
                    npcs.insert(
                        key,
                        NpcEntry {
                            npc: Arc::clone(&arc),
                            instance_id,
                        },
                    );
                    Some(arc)
                } else {
                    None
                }
            };
            if let Some(npc) = updated {
                proxy.broadcast(|| Control::NpcChanged(Arc::clone(&npc)));
            }
        });
    }
}

enum NpcSkinPatch {
    Keep,
    Clear,
    Direct(npc::Skin),
    Player(String),
}

fn parse_npc_id(obj: &serde_json::Map<String, Value>) -> std::result::Result<String, String> {
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing or empty 'id'".to_string())?;
    if id.chars().count() > MAX_NPC_ID_CHARS {
        return Err(format!(
            "'id' must be at most {MAX_NPC_ID_CHARS} characters"
        ));
    }
    Ok(id.to_string())
}

fn parse_req_f64(
    obj: &serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<f64, String> {
    obj.get(field)
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .ok_or_else(|| format!("missing or invalid '{field}'"))
}

fn parse_opt_f32(
    obj: &serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<Option<f32>, String> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite())
            .map(|n| Some(n as f32))
            .ok_or_else(|| format!("invalid '{field}'")),
    }
}

fn parse_patch_f64(
    obj: &serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<Option<f64>, String> {
    match obj.get(field) {
        None => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite())
            .map(Some)
            .ok_or_else(|| format!("invalid '{field}'")),
    }
}

fn parse_patch_f32(
    obj: &serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<Option<f32>, String> {
    match obj.get(field) {
        None => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite())
            .map(|n| Some(n as f32))
            .ok_or_else(|| format!("invalid '{field}'")),
    }
}

fn parse_npc_hologram(
    obj: &serde_json::Map<String, Value>,
) -> std::result::Result<Option<Vec<String>>, String> {
    match obj.get("hologram") {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(Vec::new())),
        Some(Value::Array(arr)) => {
            if arr.len() > MAX_NPC_HOLOGRAM_LINES {
                return Err(format!(
                    "'hologram' may have at most {MAX_NPC_HOLOGRAM_LINES} lines"
                ));
            }
            let mut lines = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str() else {
                    return Err("'hologram' entries must be strings".to_string());
                };
                if s.contains('\n') {
                    return Err("'hologram' lines must not contain '\\n'".to_string());
                }
                lines.push(s.to_string());
            }
            Ok(Some(lines))
        }
        Some(_) => Err("'hologram' must be an array or null".to_string()),
    }
}

fn parse_npc_skin_spec(
    obj: &serde_json::Map<String, Value>,
) -> std::result::Result<NpcSkinPatch, String> {
    let raw_skin = obj.get("skin");
    let raw_player = obj.get("skin_player");
    let has_skin = raw_skin.is_some_and(|v| !v.is_null());
    let has_player = raw_player.is_some_and(|v| !v.is_null());
    if has_skin && has_player {
        return Err("cannot set both 'skin' and 'skin_player'".to_string());
    }
    if let Some(v) = raw_skin
        && !v.is_null()
    {
        let skin_obj = v.as_object().ok_or_else(|| "invalid 'skin'".to_string())?;
        let value = skin_obj
            .get("value")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "'skin' requires non-empty 'value'".to_string())?
            .to_string();
        let signature = skin_obj
            .get("signature")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "'skin' requires non-empty 'signature'".to_string())?
            .to_string();
        return Ok(NpcSkinPatch::Direct(npc::Skin { value, signature }));
    }
    if let Some(v) = raw_player
        && !v.is_null()
    {
        let name = v
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "invalid 'skin_player'".to_string())?
            .to_string();
        return Ok(NpcSkinPatch::Player(name));
    }
    if raw_skin.is_some() || raw_player.is_some() {
        Ok(NpcSkinPatch::Clear)
    } else {
        Ok(NpcSkinPatch::Keep)
    }
}

fn npc_to_json(npc: &npc::Npc) -> Value {
    let skin = npc.skin.as_ref().map(|s| {
        serde_json::json!({
            "value": s.value,
            "signature": s.signature,
        })
    });
    serde_json::json!({
        "id": npc.id,
        "server": npc.server,
        "world": npc.world,
        "x": npc.x,
        "y": npc.y,
        "z": npc.z,
        "yaw": npc.yaw,
        "pitch": npc.pitch,
        "skin": skin,
        "hologram": npc.hologram,
        "look_at_players": npc.look_at_players,
    })
}

#[derive(serde::Deserialize)]
struct MojangUuidResp {
    id: String,
}

#[derive(serde::Deserialize)]
struct MojangProfileResp {
    #[serde(default)]
    properties: Vec<Property>,
}

async fn fetch_mojang_skin(http: &reqwest::Client, target: &str) -> Option<npc::Skin> {
    let id = if let Ok(uuid) = Uuid::parse_str(target) {
        uuid.simple().to_string()
    } else if auth::valid_username(target) {
        let url = format!("https://api.mojang.com/users/profiles/minecraft/{target}");
        let resp = match http.get(url).send().await {
            Ok(r) => r,
            Err(e) => {
                tracing::debug!("skin lookup failed for {target}: {e:#}");
                return None;
            }
        };
        if !resp.status().is_success() {
            tracing::debug!("skin lookup for {target} returned {}", resp.status());
            return None;
        }
        match resp.json::<MojangUuidResp>().await {
            Ok(body) if !body.id.is_empty() => body.id,
            Ok(_) => return None,
            Err(e) => {
                tracing::debug!("invalid Mojang profile JSON for {target}: {e:#}");
                return None;
            }
        }
    } else {
        return None;
    };

    let url =
        format!("https://sessionserver.mojang.com/session/minecraft/profile/{id}?unsigned=false");
    let resp = match http.get(url).send().await {
        Ok(r) => r,
        Err(e) => {
            tracing::debug!("sessionserver skin fetch failed for {target}: {e:#}");
            return None;
        }
    };
    if !resp.status().is_success() {
        tracing::debug!(
            "sessionserver skin fetch for {target} returned {}",
            resp.status()
        );
        return None;
    }
    let profile: MojangProfileResp = match resp.json().await {
        Ok(p) => p,
        Err(e) => {
            tracing::debug!("invalid sessionserver JSON for {target}: {e:#}");
            return None;
        }
    };
    let prop = profile
        .properties
        .into_iter()
        .find(|p| p.name == "textures")?;
    let sig = prop.signature.filter(|s| !s.is_empty())?;
    if prop.value.is_empty() {
        return None;
    }
    Some(npc::Skin {
        value: prop.value,
        signature: sig,
    })
}

struct PlayerSnap {
    uuid: Uuid,
    session_seq: u64,
    name: String,
    server: String,
    protocol: i32,
    ping: Option<u32>,
    in_play: bool,
    control: mpsc::UnboundedSender<Control>,
}

fn current_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn find_player_with_uuid<'a>(
    players: &'a HashMap<Uuid, PlayerEntry>,
    target: &str,
) -> Option<(Uuid, &'a PlayerEntry)> {
    if let Ok(uuid) = Uuid::parse_str(target) {
        players.get(&uuid).map(|p| (uuid, p))
    } else {
        players
            .iter()
            .find(|(_, p)| p.name.eq_ignore_ascii_case(target))
            .map(|(&uuid, p)| (uuid, p))
    }
}

fn resolve_player_heads(
    players: &HashMap<Uuid, PlayerEntry>,
    items: &mut [(usize, Option<GuiItem>)],
) {
    gui::resolve_heads(items, |target| {
        find_player_with_uuid(players, target).map(|(uuid, p)| {
            let textures = p
                .properties
                .iter()
                .find(|prop| prop.name == "textures")
                .map(|prop| prop.value.clone());
            (p.name.clone(), uuid, textures)
        })
    });
}

fn find_player_entry<'a>(
    players: &'a HashMap<Uuid, PlayerEntry>,
    target: &str,
) -> Option<&'a PlayerEntry> {
    find_player_with_uuid(players, target).map(|(_, p)| p)
}

fn find_player_entry_mut<'a>(
    players: &'a mut HashMap<Uuid, PlayerEntry>,
    target: &str,
) -> Option<&'a mut PlayerEntry> {
    if let Ok(uuid) = Uuid::parse_str(target) {
        players.get_mut(&uuid)
    } else {
        players
            .values_mut()
            .find(|p| p.name.eq_ignore_ascii_case(target))
    }
}

fn parse_opt_str<'a>(
    request: &'a Value,
    field: &str,
) -> std::result::Result<Option<&'a str>, String> {
    match request.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(format!("invalid '{field}'")),
    }
}

fn parse_opt_ticks(request: &Value, field: &str) -> std::result::Result<Option<i32>, String> {
    match request.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .filter(|&n| n >= 0)
            .map(Some)
            .ok_or_else(|| format!("invalid '{field}' (must be non-negative integer)")),
    }
}

fn normalize_sound(s: &str) -> std::result::Result<String, &'static str> {
    if s.is_empty() {
        return Err("missing or empty 'sound'");
    }
    if let Some((ns, path)) = s.split_once(':') {
        if ns.is_empty() || path.is_empty() {
            return Err("invalid 'sound'");
        }
        Ok(s.to_string())
    } else {
        Ok(format!("minecraft:{s}"))
    }
}

fn shares_group(groups: &[Vec<String>], a: &str, b: &str) -> bool {
    let matches = |group: &[String], srv: &str| group.iter().any(|s| s == "*" || s == srv);
    groups.iter().any(|g| matches(g, a) && matches(g, b))
}

fn toml_to_json(v: toml::Value) -> Result<Value, &'static str> {
    Ok(match v {
        toml::Value::String(s) => Value::String(s),
        toml::Value::Integer(i) => Value::Number(i.into()),
        toml::Value::Float(f) => serde_json::Number::from_f64(f)
            .map(Value::Number)
            .ok_or("non-finite float in config")?,
        toml::Value::Boolean(b) => Value::Bool(b),
        toml::Value::Datetime(dt) => Value::String(dt.to_string()),
        toml::Value::Array(arr) => Value::Array(
            arr.into_iter()
                .map(toml_to_json)
                .collect::<Result<_, _>>()?,
        ),
        toml::Value::Table(tbl) => {
            let mut map = serde_json::Map::with_capacity(tbl.len());
            for (k, val) in tbl {
                map.insert(k, toml_to_json(val)?);
            }
            Value::Object(map)
        }
    })
}

fn block_on_runtime<F, T>(
    handle: Option<tokio::runtime::Handle>,
    fut: F,
) -> std::result::Result<T, String>
where
    F: std::future::Future<Output = T> + Send,
    T: Send,
{
    let handle = handle.ok_or_else(|| "async runtime unavailable".to_string())?;
    // When executing on a dedicated plugin OS thread (not inside a Tokio worker),
    // `handle.block_on` can run directly without `block_in_place` or spawning a thread.
    if tokio::runtime::Handle::try_current().is_err() {
        return Ok(handle.block_on(fut));
    }
    match handle.runtime_flavor() {
        tokio::runtime::RuntimeFlavor::MultiThread => {
            Ok(tokio::task::block_in_place(|| handle.block_on(fut)))
        }
        _ => std::thread::scope(|s| {
            let h = handle.clone();
            s.spawn(move || h.block_on(fut))
                .join()
                .map_err(|_| "permission task panicked".to_string())
        }),
    }
}

fn parse_opt_perm_server(request: &Value) -> std::result::Result<Option<String>, String> {
    match request.get("server") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.is_empty() && !s.chars().any(char::is_whitespace) => {
            Ok(Some(s.to_ascii_lowercase()))
        }
        Some(_) => Err("invalid 'server'".into()),
    }
}

fn parse_opt_expiry_secs(request: &Value) -> std::result::Result<Option<i64>, String> {
    match request.get("expiry_secs") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let Some(secs) = v.as_u64().filter(|&n| n >= 1) else {
                return Err("'expiry_secs' must be a positive integer".into());
            };
            let secs = i64::try_from(secs).map_err(|_| "'expiry_secs' is too large".to_string())?;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let exp = now
                .checked_add(secs)
                .ok_or_else(|| "'expiry_secs' overflow".to_string())?;
            Ok(Some(exp))
        }
    }
}

fn err_json(msg: &str) -> Value {
    serde_json::json!({"error": msg})
}

impl Host for Proxy {
    fn on_plugin_failure(&self, plugin: &str) {
        self.metrics.plugin_failure(plugin);
    }

    fn on_plugin_event_dropped(&self, plugin: &str) {
        self.metrics.plugin_event_dropped(plugin);
    }

    fn on_plugin_timeout(&self, plugin: &str) {
        self.metrics.plugin_timeout(plugin);
    }

    fn on_plugin_event_duration(&self, plugin: &str, duration: Duration) {
        self.metrics.plugin_event_duration(plugin, duration);
    }

    fn call(&self, plugin: &str, request: &Value) -> Value {
        let Some(op) = request.get("op").and_then(Value::as_str) else {
            return err_json("missing 'op'");
        };
        match op {
            "players" => {
                let include_vanished = request
                    .get("include_vanished")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                struct Snap {
                    uuid: Uuid,
                    name: String,
                    ip: String,
                    server: String,
                    protocol: i32,
                    ping: u32,
                    bedrock: Option<FloodgateData>,
                }
                let snapshot: Vec<Snap> = self
                    .players
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(uuid, _)| include_vanished || !self.vanish.is_online_vanished(**uuid))
                    .map(|(uuid, p)| Snap {
                        uuid: *uuid,
                        name: p.name.clone(),
                        ip: p.ip.clone(),
                        server: p.server.clone(),
                        protocol: p.protocol,
                        ping: p.ping.load(Ordering::Relaxed),
                        bedrock: p.bedrock.clone(),
                    })
                    .collect();
                let list: Vec<Value> = snapshot
                    .into_iter()
                    .map(|s| {
                        self.make_player_json(
                            s.uuid,
                            &s.name,
                            &s.ip,
                            Some(&s.server),
                            s.protocol,
                            s.ping,
                            s.bedrock.as_ref(),
                        )
                    })
                    .collect();
                Value::Array(list)
            }
            "player" => {
                let Some(target) = request.get("name").and_then(Value::as_str) else {
                    return err_json("missing 'name'");
                };
                let parsed_uuid = Uuid::parse_str(target).ok();
                let found_online = {
                    let players = self.players.lock().unwrap();
                    let found = if let Some(uuid) = parsed_uuid {
                        players.get(&uuid).map(|p| (uuid, p))
                    } else {
                        players
                            .iter()
                            .find(|(_, p)| p.name.eq_ignore_ascii_case(target))
                            .map(|(u, p)| (*u, p))
                    };
                    found.map(|(uuid, p)| {
                        (
                            uuid,
                            p.name.clone(),
                            p.ip.clone(),
                            p.server.clone(),
                            p.protocol,
                            p.ping.load(Ordering::Relaxed),
                            p.bedrock.clone(),
                        )
                    })
                };
                if let Some((uuid, name, ip, server, protocol, ping, bedrock)) = found_online {
                    return self.make_player_json(
                        uuid,
                        &name,
                        &ip,
                        Some(&server),
                        protocol,
                        ping,
                        bedrock.as_ref(),
                    );
                }
                let found_joining = {
                    let joining = self.joining.lock().unwrap();
                    let found = if let Some(uuid) = parsed_uuid {
                        joining.get(&uuid).map(|j| (uuid, j))
                    } else {
                        joining
                            .iter()
                            .find(|(_, j)| j.name.eq_ignore_ascii_case(target))
                            .map(|(u, j)| (*u, j))
                    };
                    found.map(|(uuid, j)| {
                        (
                            uuid,
                            j.name.clone(),
                            j.ip.clone(),
                            j.protocol,
                            j.bedrock.clone(),
                        )
                    })
                };
                match found_joining {
                    Some((uuid, name, ip, protocol, bedrock)) => self.make_player_json(
                        uuid,
                        &name,
                        &ip,
                        None,
                        protocol,
                        u32::MAX,
                        bedrock.as_ref(),
                    ),
                    None => Value::Null,
                }
            }
            "servers" => {
                let cfg = self.cfg();
                let hide = self.vanish.has_online_vanished();
                let counts: HashMap<String, usize> = {
                    let players = self.players.lock().unwrap();
                    let mut map = HashMap::new();
                    for (&uuid, p) in players.iter() {
                        if !p.server.is_empty() && (!hide || !self.vanish.is_online_vanished(uuid))
                        {
                            *map.entry(p.server.clone()).or_insert(0) += 1;
                        }
                    }
                    map
                };
                let statuses: BTreeMap<String, ping::Status> =
                    self.statuses.lock().unwrap().clone();
                let mut list: Vec<Value> = cfg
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
                if self.limbo_active() {
                    let players = counts.get(&cfg.limbo.name).copied().unwrap_or(0);
                    list.push(serde_json::json!({
                        "name": cfg.limbo.name,
                        "address": "",
                        "online": true,
                        "players": players,
                        "limbo": true,
                    }));
                }
                Value::Array(list)
            }
            "message" => {
                let Some(player) = request.get("player").and_then(Value::as_str) else {
                    return err_json("missing 'player'");
                };
                let msg = if let Some(comp) = request.get("component").filter(|v| !v.is_null()) {
                    match Text::from_component_json(comp) {
                        Ok(t) => t,
                        Err(e) => return err_json(&e),
                    }
                } else if let Some(text) = request.get("text").and_then(Value::as_str) {
                    messages::legacy(text)
                } else {
                    return err_json("missing 'text' or 'component'");
                };
                if player == "*" {
                    let server_filter = match parse_opt_str(request, "server") {
                        Ok(s) => s,
                        Err(msg) => return err_json(&msg),
                    };
                    let perm_filter = match parse_opt_str(request, "permission") {
                        Ok(s) => s,
                        Err(msg) => return err_json(&msg),
                    };
                    let candidates: Vec<(Uuid, String, mpsc::UnboundedSender<Control>)> = {
                        let players = self.players.lock().unwrap();
                        players
                            .iter()
                            .filter(|(_, p)| {
                                server_filter
                                    .is_none_or(|srv| !p.server.is_empty() && p.server == srv)
                            })
                            .map(|(&uuid, p)| (uuid, p.server.clone(), p.control.clone()))
                            .collect()
                    };
                    let mut sent = 0usize;
                    for (uuid, srv, tx) in candidates {
                        if let Some(perm) = perm_filter {
                            let srv_opt = (!srv.is_empty()).then_some(srv.as_str());
                            if !self.perms.check(uuid, perm, srv_opt).or(false) {
                                continue;
                            }
                        }
                        if tx.send(Control::Message(msg.clone())).is_ok() {
                            sent += 1;
                        }
                    }
                    return serde_json::json!({"ok": true, "sent": sent});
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
            "data_keys" => {
                let prefix = match parse_opt_str(request, "prefix") {
                    Ok(p) => p,
                    Err(msg) => return err_json(&msg),
                };
                self.plugin_data_keys(plugin, prefix)
            }
            "schedule" => {
                let Some(id) = request
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    return err_json("missing or empty 'id'");
                };
                let specs = [
                    request
                        .get("every_secs")
                        .map(|v| ("every_secs", v, true, false)),
                    request
                        .get("after_secs")
                        .map(|v| ("after_secs", v, false, false)),
                    request.get("every_ms").map(|v| ("every_ms", v, true, true)),
                    request
                        .get("after_ms")
                        .map(|v| ("after_ms", v, false, true)),
                ];
                let present: Vec<_> = specs.into_iter().flatten().collect();
                let (dur, repeating) = match present.as_slice() {
                    [(name, val, repeating, is_ms)] => {
                        let min = if *is_ms { 50 } else { 1 };
                        let Some(n) = val.as_u64().filter(|&n| n >= min) else {
                            return err_json(&format!("'{name}' must be an integer >= {min}"));
                        };
                        let dur = if *is_ms {
                            Duration::from_millis(n)
                        } else {
                            Duration::from_secs(n)
                        };
                        (dur, *repeating)
                    }
                    [] => {
                        return err_json(
                            "missing 'every_secs', 'after_secs', 'every_ms', or 'after_ms'",
                        );
                    }
                    _ => {
                        return err_json(
                            "specify only one of 'every_secs', 'after_secs', 'every_ms', or 'after_ms'",
                        );
                    }
                };
                let entry = TimerEntry {
                    due: Instant::now() + dur,
                    interval: repeating.then_some(dur),
                    instance_id: self.current_instance_id(plugin),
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
                let limbo_name = self.limbo_active().then(|| self.cfg().limbo.name.clone());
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
                    Some(entry)
                        if to_server
                            && (entry.server.is_empty()
                                || limbo_name.as_deref() == Some(entry.server.as_str())) =>
                    {
                        false
                    }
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
            "proxy" => serde_json::json!({
                "online": self.visible_online(),
                "max": self.cfg().max_players.max(0),
                "version": env!("CARGO_PKG_VERSION"),
            }),
            "time" => {
                let unix_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                serde_json::json!({"unix_ms": unix_ms})
            }
            "config" => {
                let Some(default_toml) = request.get("default").and_then(Value::as_str) else {
                    return err_json("missing 'default'");
                };
                self.plugin_config(plugin, default_toml)
            }
            "tab" => self.op_tab(request),
            "tab_global" => self.op_tab_global(request),
            "nametag" => self.op_nametag(request),
            "bossbar" => self.op_bossbar(plugin, request),
            "sidebar" => self.op_sidebar(request),
            "hud_settings" => self.op_hud_settings(request),
            "title" => self.op_title(request),
            "actionbar" => self.op_actionbar(request),
            "sound" => self.op_sound(request),
            "stop_sound" => self.op_stop_sound(request),
            "gui_open" => self.op_gui_open(plugin, request),
            "gui_set" => self.op_gui_set(plugin, request),
            "gui_close" => self.op_gui_close(plugin, request),
            "npc_create" => self.op_npc_create(plugin, request),
            "npc_update" => self.op_npc_update(plugin, request),
            "npc_remove" => self.op_npc_remove(plugin, request),
            "npc_list" => self.op_npc_list(plugin),
            "player_position" => self.op_player_position(request),
            "transfer" => self.op_transfer(request),
            "http" => self.op_http(plugin, request),
            "login_decision" => self.op_login_decision(plugin, request),
            "console" => {
                if !self.plugins().console_allowed(plugin) {
                    return err_json("console op requires \"console\": true in plugin manifest");
                }
                let Some(command) = request.get("command").and_then(Value::as_str) else {
                    return err_json("missing 'command'");
                };
                match self.console_tx.try_send(command.to_string()) {
                    Ok(()) => serde_json::json!({"queued": true}),
                    Err(mpsc::error::TrySendError::Full(_)) => err_json("console queue full"),
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        err_json("console queue unavailable")
                    }
                }
            }
            "perm_user_set" => self.op_perm_user_set(plugin, request),
            "perm_user_unset" => self.op_perm_user_unset(plugin, request),
            "perm_user_group_add" => self.op_perm_user_group_add(plugin, request),
            "perm_user_group_remove" => self.op_perm_user_group_remove(plugin, request),
            "anticheat_info" => self.op_anticheat_info(request),
            "anticheat_exempt" => self.op_anticheat_exempt(request),
            "anticheat_reset" => self.op_anticheat_reset(request),
            "vanish" => self.op_vanish(request),
            "is_vanished" => self.op_is_vanished(request),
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
        self.loaded_plugins().list().len()
    }

    fn plugin_queue_depths(&self) -> Vec<(String, usize)> {
        self.plugins().queue_depths()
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

    fn visible_players(&self) -> Vec<bungeecord::PlayerInfo> {
        let hide = self.vanish.has_online_vanished();
        self.players
            .lock()
            .unwrap()
            .iter()
            .filter(|(uuid, _)| !hide || !self.vanish.is_online_vanished(**uuid))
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

fn validate_plugin_file_name(file_name: &str) -> Result<()> {
    let path = Path::new(file_name);
    let mut comps = path.components();
    match (comps.next(), comps.next()) {
        (Some(std::path::Component::Normal(_)), None)
            if path.extension().and_then(|s| s.to_str()) == Some("wasm") =>
        {
            Ok(())
        }
        _ => bail!("invalid plugin file name `{file_name}` (expected `<name>.wasm` in plugins/)"),
    }
}

/// Clears an initializing instance id override (and any partial resources it created) if
/// reload fails or panics before swapping into `Proxy::plugins`.
struct InitInstanceGuard<'a> {
    proxy: &'a Proxy,
    plugin: String,
    id: u64,
    active: bool,
}

impl<'a> InitInstanceGuard<'a> {
    fn set(proxy: &'a Proxy, plugin: &str, id: u64) -> Self {
        proxy
            .init_instances
            .lock()
            .unwrap()
            .insert(plugin.to_string(), id);
        Self {
            proxy,
            plugin: plugin.to_string(),
            id,
            active: true,
        }
    }

    fn clear(&mut self) {
        if self.active {
            self.active = false;
            self.proxy
                .init_instances
                .lock()
                .unwrap()
                .remove(&self.plugin);
        }
    }
}

impl Drop for InitInstanceGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            self.proxy
                .init_instances
                .lock()
                .unwrap()
                .remove(&self.plugin);
            self.proxy.release_instance_resources(&self.plugin, self.id);
        }
    }
}

/// Tracks a plugin's in-flight HTTP request id and drops it on every exit path.
struct HttpInflightGuard {
    proxy: Arc<Proxy>,
    plugin: String,
    id: u64,
    active: bool,
}

impl HttpInflightGuard {
    fn take(&mut self) -> bool {
        if !self.active {
            return false;
        }
        self.active = false;
        let mut inflight = self.proxy.http_inflight.lock().unwrap();
        let Some(map) = inflight.get_mut(&self.plugin) else {
            return false;
        };
        let was_present = map.remove(&self.id).is_some();
        if map.is_empty() {
            inflight.remove(&self.plugin);
        }
        was_present
    }
}

impl Drop for HttpInflightGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = self.take();
        }
    }
}

async fn run_plugin_http(
    builder: reqwest::RequestBuilder,
) -> std::result::Result<(u16, String), reqwest::Error> {
    let mut resp = builder.send().await?;
    let status = resp.status().as_u16();
    let mut buf = Vec::new();
    while buf.len() < MAX_HTTP_BODY_BYTES {
        match resp.chunk().await? {
            Some(chunk) => {
                let remaining = MAX_HTTP_BODY_BYTES - buf.len();
                let take = chunk.len().min(remaining);
                buf.extend_from_slice(&chunk[..take]);
            }
            None => break,
        }
    }
    Ok((status, String::from_utf8_lossy(&buf).into_owned()))
}

/// Removes a pending login hold if the login future aborts or finishes early.
struct LoginHoldGuard<'a>(&'a Proxy, Uuid, bool);

impl LoginHoldGuard<'_> {
    fn take(&mut self) -> Option<LoginHold> {
        if self.2 {
            self.2 = false;
            self.0.login_holds.lock().unwrap().remove(&self.1)
        } else {
            None
        }
    }
}

impl Drop for LoginHoldGuard<'_> {
    fn drop(&mut self) {
        if self.2 {
            self.0.login_holds.lock().unwrap().remove(&self.1);
        }
    }
}

/// Removes the player from the joining map when login finishes or aborts.
struct JoiningGuard<'a>(&'a Proxy, Uuid, u64, bool);

impl JoiningGuard<'_> {
    fn disarm(&mut self) {
        if self.3 {
            self.3 = false;
            let mut joining = self.0.joining.lock().unwrap();
            if joining
                .get(&self.1)
                .is_some_and(|j| j.session_seq == self.2)
            {
                joining.remove(&self.1);
            }
        }
    }
}

impl Drop for JoiningGuard<'_> {
    fn drop(&mut self) {
        if self.3 {
            let mut joining = self.0.joining.lock().unwrap();
            if joining
                .get(&self.1)
                .is_some_and(|j| j.session_seq == self.2)
            {
                joining.remove(&self.1);
            }
        }
    }
}

/// Unloads the user's cached permissions when the session ends.
struct PermsGuard<'a>(&'a Proxy, Uuid, u64);

impl Drop for PermsGuard<'_> {
    fn drop(&mut self) {
        let other_active = self
            .0
            .players
            .lock()
            .unwrap()
            .get(&self.1)
            .is_some_and(|p| p.session_seq != self.2)
            || self
                .0
                .joining
                .lock()
                .unwrap()
                .get(&self.1)
                .is_some_and(|j| j.session_seq != self.2);
        if !other_active {
            self.0.perms.unload_user(self.1);
        }
    }
}

/// Removes the player from the online set when the session ends, however it ends.
struct OnlineGuard<'a>(&'a Proxy, Uuid, u64);

impl Drop for OnlineGuard<'_> {
    fn drop(&mut self) {
        let removed_current = {
            let mut players = self.0.players.lock().unwrap();
            if players
                .get(&self.1)
                .is_some_and(|p| p.session_seq == self.2)
            {
                players.remove(&self.1);
                true
            } else {
                false
            }
        };
        if removed_current {
            self.0.on_vanish_player_leave(self.1);
        }
        if removed_current && self.0.looks.set(self.1, tab::Look::default()) {
            let controls: Vec<mpsc::UnboundedSender<Control>> = self
                .0
                .players
                .lock()
                .unwrap()
                .values()
                .map(|p| p.control.clone())
                .collect();
            for tx in controls {
                let _ = tx.send(Control::LookChanged(self.1, tab::Look::default()));
            }
        }
        let interval_ms = {
            let mut hud = self.0.hud.lock().unwrap();
            hud.remove_player(self.1, self.2);
            hud.effective_refresh_ms()
        };
        self.0.hud_interval_ms.store(interval_ms, Ordering::Release);
        self.0.mark_global_dirty();
        self.0.mark_hud_dirty();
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

struct ActiveConnGuard<'a>(&'a Proxy);

impl Drop for ActiveConnGuard<'_> {
    fn drop(&mut self) {
        if self.0.active_connections.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.connections_notify.notify_waiters();
        }
    }
}

pub const RESUME_COOKIE_KEY: &str = "sweep:resume";
const RESUME_COOKIE_VERSION: u8 = 1;
const RESUME_COOKIE_TTL_MS: u64 = 60_000;

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn encode_hex_key(key: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in key {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

pub fn decode_hex_key(s: &str) -> Option<[u8; 32]> {
    let bytes = s.trim().as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let hex_val = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = (hex_val(bytes[2 * i])? << 4) | hex_val(bytes[2 * i + 1])?;
    }
    Some(out)
}

/// Encodes a signed `sweep:resume` cookie payload:
/// `version(1) || uuid(16) || expires_unix_ms(8 BE) || server_len(2 BE) || server_utf8 || hmac_sha256(32)`.
pub fn encode_resume_cookie(
    key: &[u8; 32],
    server: &str,
    uuid: Uuid,
    expires_unix_ms: u64,
) -> Vec<u8> {
    let server_bytes = server.as_bytes();
    let server_len = u16::try_from(server_bytes.len()).expect("server name fits in u16");
    let mut out = Vec::with_capacity(1 + 16 + 8 + 2 + server_bytes.len() + 32);
    out.push(RESUME_COOKIE_VERSION);
    out.extend_from_slice(uuid.as_bytes());
    out.extend_from_slice(&expires_unix_ms.to_be_bytes());
    out.extend_from_slice(&server_len.to_be_bytes());
    out.extend_from_slice(server_bytes);
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("32-byte key");
    mac.update(&out);
    out.extend_from_slice(&mac.finalize().into_bytes());
    out
}

/// Verifies a `sweep:resume` cookie payload (HMAC, expiry, UUID) and returns the server name.
pub fn verify_resume_cookie(
    key: &[u8; 32],
    payload: &[u8],
    expected_uuid: Uuid,
    now_ms: u64,
) -> Option<String> {
    if payload.len() < 1 + 16 + 8 + 2 + 32 {
        return None;
    }
    let (body, sig) = payload.split_at(payload.len() - 32);
    let mut mac = Hmac::<Sha256>::new_from_slice(key).ok()?;
    mac.update(body);
    mac.verify_slice(sig).ok()?;
    if body[0] != RESUME_COOKIE_VERSION {
        return None;
    }
    let uuid = Uuid::from_slice(&body[1..17]).ok()?;
    if uuid != expected_uuid {
        return None;
    }
    let expires_unix_ms = u64::from_be_bytes(body[17..25].try_into().ok()?);
    if now_ms > expires_unix_ms {
        return None;
    }
    let server_len = u16::from_be_bytes(body[25..27].try_into().ok()?) as usize;
    if body.len() != 27 + server_len {
        return None;
    }
    let server = std::str::from_utf8(&body[27..]).ok()?;
    (!server.is_empty()).then(|| server.to_string())
}

pub fn resolve_transfer_target(
    handshake_host: &str,
    handshake_port: u16,
    bind: &str,
) -> (String, u16) {
    let (bind_host, bind_port) = parse_bind_host_port(bind);
    let host = if !handshake_host.is_empty() {
        handshake_host.to_string()
    } else if !bind_host.is_empty() {
        bind_host
    } else {
        "127.0.0.1".to_string()
    };
    let port = if handshake_port != 0 {
        handshake_port
    } else if bind_port != 0 {
        bind_port
    } else {
        25565
    };
    (host, port)
}

fn parse_bind_host_port(bind: &str) -> (String, u16) {
    if let Ok(sa) = bind.parse::<SocketAddr>() {
        let host = if sa.ip().is_unspecified() {
            match sa {
                SocketAddr::V4(_) => "127.0.0.1".to_string(),
                SocketAddr::V6(_) => "::1".to_string(),
            }
        } else {
            sa.ip().to_string()
        };
        return (host, sa.port());
    }
    if let Some((h, p)) = bind.rsplit_once(':')
        && let Ok(port) = p.parse::<u16>()
    {
        let h = h.trim_start_matches('[').trim_end_matches(']');
        return (h.to_string(), port);
    }
    (String::new(), 0)
}

/// Initial read buffer allocation tracked per pre-login connection (matches `PacketReader`'s
/// 1 KiB initial reserve before a full frame arrives).
const PRE_LOGIN_INITIAL_BUF_BYTES: usize = 1024;

struct PreLoginGuard<'a> {
    proxy: &'a Proxy,
    bytes: usize,
}

impl<'a> PreLoginGuard<'a> {
    fn new(proxy: &'a Proxy, bytes: usize) -> Self {
        proxy.pre_login_connections.fetch_add(1, Ordering::AcqRel);
        proxy
            .pre_login_buffer_bytes
            .fetch_add(bytes, Ordering::AcqRel);
        Self { proxy, bytes }
    }
}

impl Drop for PreLoginGuard<'_> {
    fn drop(&mut self) {
        self.proxy
            .pre_login_connections
            .fetch_sub(1, Ordering::AcqRel);
        self.proxy
            .pre_login_buffer_bytes
            .fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

enum DeadlineError {
    TimedOut,
    Other(anyhow::Error),
}

async fn run_with_deadline_typed<T>(
    deadline: Option<tokio::time::Instant>,
    fut: impl std::future::Future<Output = Result<T>>,
) -> std::result::Result<T, DeadlineError> {
    match deadline {
        Some(d) => match tokio::time::timeout_at(d, fut).await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(DeadlineError::Other(e)),
            Err(_) => Err(DeadlineError::TimedOut),
        },
        None => fut.await.map_err(DeadlineError::Other),
    }
}

fn is_eof_or_io_error(err: &anyhow::Error) -> bool {
    err.downcast_ref::<std::io::Error>().is_some()
        || err.chain().any(|c| c.to_string() == "connection closed")
}

pub async fn handle(proxy: Arc<Proxy>, mut stream: TcpStream, mut addr: SocketAddr) -> Result<()> {
    proxy.bind_self();
    let _active_guard = proxy.track_connection();
    proxy.metrics.connection_opened();
    let mut restart_rx = proxy.subscribe_restart();
    if *restart_rx.borrow() {
        return Ok(());
    }
    if proxy.cfg().expects_proxy_protocol(addr.ip()) {
        match timeout(
            Duration::from_secs(5),
            proxy_protocol::read_header(&mut stream),
        )
        .await
        {
            Err(_) => {
                proxy.metrics.disconnect("proxy_header_timeout");
                bail!("PROXY header timeout");
            }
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
    let pre_login_guard = PreLoginGuard::new(&proxy, PRE_LOGIN_INITIAL_BUF_BYTES);
    let login_timeout = proxy.limiter.login_timeout();
    let login_deadline =
        (!login_timeout.is_zero()).then(|| tokio::time::Instant::now() + login_timeout);
    let mut conn = Conn::new(stream);
    conn.set_max_frame(codec::PRE_LOGIN_MAX_FRAME);
    let hs = tokio::select! {
        biased;
        res = run_with_deadline_typed(login_deadline, conn.read()) => match res {
            Ok(p) => p,
            Err(DeadlineError::TimedOut) => {
                proxy.metrics.disconnect("login_timeout");
                bail!("handshake timed out");
            }
            Err(DeadlineError::Other(e)) => {
                if !is_eof_or_io_error(&e) {
                    proxy.metrics.disconnect("protocol_error");
                }
                return Err(e.context("handshake"));
            }
        },
        _ = restart_rx.wait_for(|&v| v) => return Ok(()),
    };
    if hs.id != 0x00 {
        proxy.metrics.disconnect("protocol_error");
        bail!("expected handshake");
    }
    let cfg = proxy.cfg();
    let max_host = if cfg.floodgate.enabled {
        floodgate::MAX_HANDSHAKE_HOST_LEN
    } else {
        255
    };
    let mut r = hs.reader();
    let protocol = r.varint()?;
    let raw_host = r.string(max_host)?;
    if cfg.floodgate.enabled && raw_host.len() > floodgate::MAX_HANDSHAKE_HOST_LEN {
        proxy.metrics.disconnect("protocol_error");
        bail!("string too long");
    }
    let port = r.u16()?;
    let next_state = r.varint()?;
    let (clean_host, floodgate_part) = if cfg.floodgate.enabled {
        let (rest, fg) = floodgate::split_handshake_address(&raw_host);
        (rest, fg.map(str::to_owned))
    } else {
        (raw_host, None)
    };
    let host = crate::config::normalize_host(&clean_host);
    match next_state {
        1 => status(&proxy, conn, protocol, addr, host).await,
        2 => {
            login(
                &proxy,
                conn,
                protocol,
                addr,
                host,
                floodgate_part,
                port,
                false,
                login_deadline,
                pre_login_guard,
            )
            .await
        }
        3 => {
            if !proxy.cfg().accept_transfers {
                proxy.metrics.rejected("transfers_disabled");
                let _ =
                    login_disconnect(&mut conn, &messages::transfers_disabled(), protocol).await;
                return Ok(());
            }
            login(
                &proxy,
                conn,
                protocol,
                addr,
                host,
                floodgate_part,
                port,
                true,
                login_deadline,
                pre_login_guard,
            )
            .await
        }
        n => {
            proxy.metrics.disconnect("protocol_error");
            bail!("unknown next state {n}");
        }
    }
}

fn legacy_codes_to_section(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '&'
            && let Some(&next) = chars.peek()
            && matches!(
                next.to_ascii_lowercase(),
                '0'..='9' | 'a'..='f' | 'k'..='o' | 'r'
            )
        {
            out.push('§');
            out.push(next);
            chars.next();
            continue;
        }
        out.push(ch);
    }
    out
}

async fn status(
    proxy: &Proxy,
    mut conn: Conn,
    protocol: i32,
    addr: SocketAddr,
    host: String,
) -> Result<()> {
    let supported = versions::ids(protocol).is_some();
    let mut restart_rx = proxy.subscribe_restart();
    for _ in 0..2 {
        let p = tokio::select! {
            biased;
            res = timeout(Duration::from_secs(10), conn.read()) => match res {
                Ok(Ok(p)) => p,
                Ok(Err(e)) => return Err(e),
                Err(_) => {
                    proxy.metrics.disconnect("status_timeout");
                    bail!("status timed out");
                }
            },
            _ = restart_rx.wait_for(|&v| v) => return Ok(()),
        };
        match p.id {
            0x00 => {
                let resp = proxy
                    .dispatch_plugin(&Event::ServerList {
                        address: addr.ip().to_string(),
                        protocol,
                        host: host.clone(),
                    })
                    .await;
                let cfg = proxy.cfg();
                let passthrough = match cfg.ping_passthrough {
                    crate::config::PingPassthrough::Disabled => None,
                    crate::config::PingPassthrough::Description
                    | crate::config::PingPassthrough::All => {
                        let candidates = proxy.expand_targets(&cfg.servers_for(&host));
                        let statuses = proxy.statuses.lock().unwrap();
                        candidates
                            .into_iter()
                            .find_map(|name| match statuses.get(&name) {
                                Some(s @ ping::Status::Online { .. }) => Some(s.clone()),
                                _ => None,
                            })
                    }
                };
                let pass_all = cfg.ping_passthrough == crate::config::PingPassthrough::All;
                let version_name = resp
                    .version_name
                    .as_deref()
                    .map(legacy_codes_to_section)
                    .or_else(|| {
                        if pass_all {
                            match &passthrough {
                                Some(ping::Status::Online { version_name, .. }) => {
                                    version_name.clone()
                                }
                                _ => None,
                            }
                        } else {
                            None
                        }
                    })
                    .unwrap_or_else(|| format!("Sweep {}", versions::VERSION_RANGE));
                let version_protocol = resp
                    .version_protocol
                    .or(if pass_all {
                        match &passthrough {
                            Some(ping::Status::Online {
                                version_protocol, ..
                            }) => *version_protocol,
                            _ => None,
                        }
                    } else {
                        None
                    })
                    .unwrap_or(if supported {
                        protocol
                    } else {
                        versions::MAX_PROTOCOL
                    });
                let max_players = resp
                    .max
                    .or_else(|| {
                        if pass_all {
                            match &passthrough {
                                Some(ping::Status::Online { max, .. }) => Some(i64::from(*max)),
                                _ => None,
                            }
                        } else {
                            None
                        }
                    })
                    .unwrap_or_else(|| i64::from(cfg.max_players));
                let online_players = resp
                    .online
                    .or_else(|| {
                        if pass_all {
                            match &passthrough {
                                Some(ping::Status::Online { players, .. }) => {
                                    let vanished_n = if proxy.vanish_enabled() {
                                        proxy.vanish.online_count() as i64
                                    } else {
                                        0
                                    };
                                    Some((i64::from(*players) - vanished_n).max(0))
                                }
                                _ => None,
                            }
                        } else {
                            None
                        }
                    })
                    .unwrap_or_else(|| proxy.visible_online() as i64);
                let sample = match resp.players {
                    Some(lines) => lines
                        .into_iter()
                        .take(20)
                        .map(|line| {
                            serde_json::json!({
                                "name": legacy_codes_to_section(&line),
                                "id": "00000000-0000-0000-0000-000000000000",
                            })
                        })
                        .collect(),
                    None if pass_all => match &passthrough {
                        Some(ping::Status::Online { sample, .. }) => {
                            if proxy.vanish_enabled() && proxy.vanish.has_online_vanished() {
                                sample
                                    .iter()
                                    .filter(|entry| {
                                        let by_id = entry["id"]
                                            .as_str()
                                            .and_then(|s| Uuid::parse_str(s).ok())
                                            .is_some_and(|u| proxy.vanish.is_online_vanished(u));
                                        let by_name = entry["name"].as_str().is_some_and(|n| {
                                            proxy.vanish.is_online_vanished_name(n)
                                        });
                                        !by_id && !by_name
                                    })
                                    .cloned()
                                    .collect()
                            } else {
                                sample.clone()
                            }
                        }
                        _ => proxy.sample_players(),
                    },
                    None => proxy.sample_players(),
                };
                let description = match resp.motd {
                    Some(motd) => {
                        let rendered = messages::legacy(&motd).to_json(protocol);
                        serde_json::from_str::<Value>(&rendered)
                            .unwrap_or_else(|_| serde_json::json!({ "text": cfg.motd_text() }))
                    }
                    None => match &passthrough {
                        Some(ping::Status::Online {
                            description: Some(desc),
                            ..
                        }) => desc.clone(),
                        _ => serde_json::json!({ "text": cfg.motd_text() }),
                    },
                };
                let mut json = serde_json::json!({
                    "version": {
                        "name": version_name,
                        "protocol": version_protocol,
                    },
                    "players": {
                        "max": max_players,
                        "online": online_players,
                        "sample": sample,
                    },
                    "description": description,
                });
                let favicon = resp
                    .favicon
                    .filter(|f| {
                        let ok = f.starts_with("data:image/png;base64,") && f.len() <= 64 * 1024;
                        if !ok {
                            tracing::debug!("ignoring invalid plugin server_list favicon");
                        }
                        ok
                    })
                    .or_else(|| {
                        if pass_all {
                            match &passthrough {
                                Some(ping::Status::Online { favicon, .. }) => favicon.clone(),
                                _ => None,
                            }
                        } else {
                            None
                        }
                    })
                    .or_else(|| cfg.favicon_data.clone());
                if let Some(f) = favicon {
                    json["favicon"] = f.into();
                }
                let mut w = Writer::new();
                w.string(&json.to_string());
                if timeout(Duration::from_secs(10), conn.send(&w.packet(0x00)))
                    .await
                    .is_err()
                {
                    proxy.metrics.disconnect("status_timeout");
                    bail!("status write timed out");
                }
            }
            0x01 => {
                if timeout(Duration::from_secs(10), conn.send(&p))
                    .await
                    .is_err()
                {
                    proxy.metrics.disconnect("status_timeout");
                    bail!("status pong write timed out");
                }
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

struct ReadyLogin<'a> {
    ids: Ids,
    profile: Profile,
    /// The player's address (Floodgate replaces the IP with the Bedrock player's).
    addr: SocketAddr,
    floodgate_data: Option<FloodgateData>,
    control_rx: mpsc::UnboundedReceiver<Control>,
    ping: Arc<AtomicU32>,
    in_play: Arc<AtomicBool>,
    position: Arc<Mutex<Option<TrackedPosition>>>,
    ac_snapshot: Arc<Mutex<anticheat::AcSnapshot>>,
    _online_guard: OnlineGuard<'a>,
    _perms_guard: PermsGuard<'a>,
    resume_server: Option<String>,
}

async fn login_inner<'a>(
    proxy: &'a Proxy,
    conn: &mut Conn,
    protocol: i32,
    mut addr: SocketAddr,
    floodgate_part: Option<String>,
    is_transfer: bool,
) -> Result<Option<ReadyLogin<'a>>> {
    let start = conn.read().await?;
    let Some(ids) = versions::ids(protocol) else {
        proxy.metrics.rejected("unsupported_version");
        login_disconnect(conn, &messages::unsupported_version(), protocol).await?;
        return Ok(None);
    };
    if start.id != 0x00 {
        bail!("expected login start");
    }
    let mut r = start.reader();
    let name = r.string(if floodgate_part.is_some() { 64 } else { 16 })?;

    let cfg = proxy.cfg();
    let floodgate_data = if let Some(raw_fg) = floodgate_part.as_deref() {
        let Some(key) = cfg.floodgate.key.as_ref() else {
            tracing::warn!("{addr}: Invalid Floodgate data (missing key)");
            proxy.metrics.rejected("invalid_floodgate_data");
            login_disconnect(conn, &messages::invalid_floodgate_data(), protocol).await?;
            return Ok(None);
        };
        match FloodgateData::decrypt(raw_fg, &key.0) {
            Ok(data) => {
                addr = SocketAddr::new(data.ip, addr.port());
                Some(data)
            }
            Err(err) => {
                tracing::warn!("{addr}: {}", err.client_message());
                proxy.metrics.rejected("invalid_floodgate_data");
                let msg = match err {
                    FloodgateError::InvalidData => messages::invalid_floodgate_data(),
                    FloodgateError::InvalidLength => messages::invalid_floodgate_data_length(),
                };
                login_disconnect(conn, &msg, protocol).await?;
                return Ok(None);
            }
        }
    } else {
        if !auth::valid_username(&name) {
            proxy.metrics.rejected("invalid_username");
            login_disconnect(conn, &messages::invalid_username(), protocol).await?;
            return Ok(None);
        }
        None
    };

    if let Err(rej) = proxy.limiter.on_login(addr.ip(), Instant::now()) {
        tracing::debug!("{addr}: {rej}");
        proxy.metrics.rejected("login_rate_limit");
        login_disconnect(conn, &messages::login_rejected(rej.message()), protocol).await?;
        return Ok(None);
    }

    let profile = if let Some(fg) = floodgate_data.as_ref() {
        let (uuid, derived_name) =
            fg.java_identity(&cfg.floodgate.username_prefix, cfg.floodgate.replace_spaces);
        let properties = if fg.linked.is_some() {
            let uuid_str = uuid.to_string();
            if let Some(skin) = proxy.cached_skin(&uuid_str) {
                vec![Property {
                    name: "textures".into(),
                    value: skin.value,
                    signature: Some(skin.signature),
                }]
            } else {
                proxy.spawn_linked_skin_fetch(&uuid_str);
                vec![]
            }
        } else {
            vec![]
        };
        Profile {
            uuid,
            name: derived_name,
            properties,
        }
    } else if cfg.online_mode {
        let client_ip = cfg.prevent_proxy_connections.then_some(addr.ip());
        match authenticate(proxy, conn, &name, protocol, client_ip).await {
            Ok(p) => p,
            Err(e) => {
                tracing::info!("{name} ({addr}) failed to authenticate: {e:#}");
                proxy.metrics.rejected("auth_failed");
                let _ = login_disconnect(conn, &messages::auth_failed(), protocol).await;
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
    let session_seq = proxy.next_session_seq.fetch_add(1, Ordering::Relaxed);
    let already_online = {
        if !cfg.kick_existing_player && proxy.players.lock().unwrap().contains_key(&profile.uuid) {
            true
        } else {
            use std::collections::hash_map::Entry;
            let mut joining = proxy.joining.lock().unwrap();
            match joining.entry(profile.uuid) {
                Entry::Occupied(_) => true,
                Entry::Vacant(v) => {
                    v.insert(JoiningEntry {
                        session_seq,
                        name: profile.name.clone(),
                        ip: ip.clone(),
                        protocol,
                        bedrock: floodgate_data.clone(),
                    });
                    false
                }
            }
        }
    };
    if already_online {
        proxy.metrics.rejected("already_connected");
        login_disconnect(conn, &messages::already_connected(), protocol).await?;
        return Ok(None);
    }
    let mut joining_guard = JoiningGuard(proxy, profile.uuid, session_seq, true);

    if let Err(e) = proxy.perms.load_user(profile.uuid, &profile.name).await {
        tracing::error!("failed to load permissions for {}: {e:#}", profile.name);
        proxy.metrics.rejected("permissions_failed");
        login_disconnect(conn, &messages::permissions_load_failed(), protocol).await?;
        return Ok(None);
    }
    let perms_guard = PermsGuard(proxy, profile.uuid, session_seq);

    let bypass_max_players = proxy
        .perms
        .check(profile.uuid, "sweep.bypass.max_players", None)
        .or(false);
    if cfg.max_players > 0 && !bypass_max_players {
        let is_full = {
            let players = proxy.players.lock().unwrap();
            let replacing_self = cfg.kick_existing_player && players.contains_key(&profile.uuid);
            let effective_online = players.len().saturating_sub(usize::from(replacing_self));
            effective_online >= cfg.max_players as usize
        };
        if is_full {
            proxy.metrics.rejected("server_full");
            login_disconnect(conn, &messages::server_full(), protocol).await?;
            return Ok(None);
        }
    }

    let login_player = proxy.make_player_json(
        profile.uuid,
        &profile.name,
        &ip,
        None,
        protocol,
        u32::MAX,
        floodgate_data.as_ref(),
    );
    let (login_resp, holds) = proxy
        .dispatch_plugin_login(&Event::Login {
            player: login_player,
        })
        .await;
    if let Some(reason) = login_resp.deny {
        proxy.metrics.rejected("plugin_deny");
        login_disconnect(conn, &messages::legacy(&reason), protocol).await?;
        return Ok(None);
    } else if !holds.is_empty() {
        let max_hold_ms = holds
            .iter()
            .map(|(_, ms)| (*ms).min(MAX_LOGIN_HOLD_MS))
            .max()
            .unwrap_or(0);
        let pending: Vec<String> = holds.into_iter().map(|(name, _)| name).collect();
        let notify = Arc::new(tokio::sync::Notify::new());
        {
            let mut map = proxy.login_holds.lock().unwrap();
            map.insert(
                profile.uuid,
                LoginHold {
                    pending,
                    deny: None,
                    notify: Arc::clone(&notify),
                },
            );
        }
        let mut hold_guard = LoginHoldGuard(proxy, profile.uuid, true);
        let hold_deadline = tokio::time::Instant::now() + Duration::from_millis(max_hold_ms);

        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let done = {
                let map = proxy.login_holds.lock().unwrap();
                map.get(&profile.uuid).is_none_or(|h| h.pending.is_empty())
            };
            if done {
                break;
            }
            tokio::select! {
                biased;
                _ = &mut notified => {}
                _ = tokio::time::sleep_until(hold_deadline) => break,
                pkt = conn.read() => {
                    match pkt {
                        Ok(p) => bail!("unexpected packet 0x{:02X} during login hold", p.id),
                        Err(e) => return Err(e),
                    }
                }
            }
        }

        if let Some(entry) = hold_guard.take() {
            if !entry.pending.is_empty() {
                tracing::warn!(
                    "login hold timed out for {} ({}) waiting on: {}",
                    profile.name,
                    profile.uuid,
                    entry.pending.join(", ")
                );
            }
            if let Some(reason) = entry.deny {
                proxy.metrics.rejected("plugin_deny");
                login_disconnect(conn, &messages::legacy(&reason), protocol).await?;
                return Ok(None);
            }
        }
    }

    let (control_tx, control_rx) = mpsc::unbounded_channel();
    let ping = Arc::new(AtomicU32::new(u32::MAX));
    let in_play = Arc::new(AtomicBool::new(false));
    let position = Arc::new(Mutex::new(None));
    let ac_snapshot = Arc::new(Mutex::new(anticheat::AcSnapshot::default()));
    let properties = Arc::new(profile.properties.clone());
    enum InsertOutcome {
        Inserted(Option<mpsc::UnboundedSender<Control>>),
        AlreadyConnected,
        ServerFull,
    }
    let insert_outcome = {
        let cfg = proxy.cfg();
        let mut players = proxy.players.lock().unwrap();
        let existing = players.contains_key(&profile.uuid);
        if existing && !cfg.kick_existing_player {
            InsertOutcome::AlreadyConnected
        } else {
            let effective_online = players.len().saturating_sub(usize::from(existing));
            if cfg.max_players > 0
                && !bypass_max_players
                && effective_online >= cfg.max_players as usize
            {
                InsertOutcome::ServerFull
            } else {
                let old_control = players
                    .insert(
                        profile.uuid,
                        PlayerEntry {
                            name: profile.name.clone(),
                            ip,
                            addr,
                            protocol,
                            server: String::new(),
                            limbo_fallback: None,
                            properties,
                            ping: ping.clone(),
                            in_play: in_play.clone(),
                            position: position.clone(),
                            session_seq,
                            control: control_tx,
                            open_gui: None,
                            bedrock: floodgate_data.clone(),
                            ac_snapshot: ac_snapshot.clone(),
                            ac_alerts_enabled: true,
                        },
                    )
                    .map(|old| old.control);
                InsertOutcome::Inserted(old_control)
            }
        }
    };
    match insert_outcome {
        InsertOutcome::Inserted(old_control) => {
            if let Some(tx) = old_control {
                let _ = tx.send(Control::Kick(messages::logged_in_elsewhere()));
            }
        }
        InsertOutcome::AlreadyConnected => {
            proxy.metrics.rejected("already_connected");
            login_disconnect(conn, &messages::already_connected(), protocol).await?;
            return Ok(None);
        }
        InsertOutcome::ServerFull => {
            proxy.metrics.rejected("server_full");
            login_disconnect(conn, &messages::server_full(), protocol).await?;
            return Ok(None);
        }
    }
    let online_guard = OnlineGuard(proxy, profile.uuid, session_seq);
    joining_guard.disarm();
    proxy.on_vanish_player_join(profile.uuid, &profile.name);

    let mut resume_server = None;
    if is_transfer
        && let Some(req_id) = ids.login_cb_cookie_request
        && let Some(resp_id) = ids.login_sb_cookie_response
    {
        let mut cw = Writer::new();
        cw.string(RESUME_COOKIE_KEY);
        conn.send(&cw.packet(req_id)).await?;
        let resp = conn.read().await?;
        if resp.id != resp_id {
            bail!(
                "expected cookie response 0x{resp_id:02X}, got 0x{:02X}",
                resp.id
            );
        }
        let mut cr = resp.reader();
        let key = cr.string(32767)?;
        if cr.bool()? {
            let payload = cr.byte_array(5120)?;
            if key == RESUME_COOKIE_KEY
                && let Some(server) =
                    verify_resume_cookie(&proxy.resume_key, payload, profile.uuid, now_unix_ms())
                && proxy.cfg().servers.contains_key(&server)
            {
                resume_server = Some(server);
            }
        }
    }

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

    Ok(Some(ReadyLogin {
        ids,
        profile,
        addr,
        floodgate_data,
        control_rx,
        ping,
        in_play,
        position,
        ac_snapshot,
        _perms_guard: perms_guard,
        _online_guard: online_guard,
        resume_server,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn login(
    proxy: &Proxy,
    mut conn: Conn,
    protocol: i32,
    addr: SocketAddr,
    host: String,
    floodgate_part: Option<String>,
    port: u16,
    is_transfer: bool,
    login_deadline: Option<tokio::time::Instant>,
    pre_login_guard: PreLoginGuard<'_>,
) -> Result<()> {
    let mut login_metric = LoginMetricGuard(&proxy.metrics, false);
    let mut restart_rx = proxy.subscribe_restart();
    if *restart_rx.borrow() {
        proxy.metrics.disconnect("restart");
        let _ = login_disconnect(&mut conn, &messages::restarting(), protocol).await;
        return Ok(());
    }
    enum LoginOutcome<'a> {
        Done(Option<Box<ReadyLogin<'a>>>),
        Restarted,
    }
    let outcome = tokio::select! {
        biased;
        res = run_with_deadline_typed(login_deadline, login_inner(
            proxy,
            &mut conn,
            protocol,
            addr,
            floodgate_part,
            is_transfer,
        )) => match res {
            Ok(ready) => LoginOutcome::Done(ready.map(Box::new)),
            Err(DeadlineError::TimedOut) => {
                proxy.metrics.disconnect("login_timeout");
                bail!("login timed out");
            }
            Err(DeadlineError::Other(e)) => {
                if !is_eof_or_io_error(&e) {
                    proxy.metrics.disconnect("protocol_error");
                }
                return Err(e);
            }
        },
        _ = restart_rx.wait_for(|&v| v) => LoginOutcome::Restarted,
    };
    let ReadyLogin {
        ids,
        profile,
        addr,
        floodgate_data,
        control_rx,
        ping,
        in_play,
        position,
        ac_snapshot,
        _perms_guard,
        _online_guard,
        resume_server,
    } = match outcome {
        LoginOutcome::Done(Some(ready)) => *ready,
        LoginOutcome::Done(None) => return Ok(()),
        LoginOutcome::Restarted => {
            proxy.metrics.disconnect("restart");
            let _ = login_disconnect(&mut conn, &messages::restarting(), protocol).await;
            return Ok(());
        }
    };
    drop(pre_login_guard);
    conn.set_max_frame(codec::MAX_FRAME);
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
    let player_uuid = profile.uuid;
    let player = Player {
        profile,
        addr,
        protocol,
        floodgate: floodgate_data,
    };
    let init_cfg = proxy.cfg();
    let init_cfg_epoch = proxy.cfg_epoch();
    let Conn { reader, writer } = conn;
    let client_read_timeout = play_read_timeout(&init_cfg);
    let now_tokio = tokio::time::Instant::now();
    let play = packets::play_packets(protocol).map(|pp| PlayTables {
        pp,
        cb: LayoutTable::new(pp.cb_entity),
        sb: LayoutTable::new(pp.sb_entity),
    });
    let cb_inspect = build_cb_inspect_table(&ids, play.as_ref());
    let sb_inspect = build_sb_inspect_table(&ids, play.as_ref());
    let client = OutboundWriter::new(writer, init_cfg.limits.client_send_buffer_bytes);

    let mut session = Session {
        proxy,
        ids,
        player,
        host,
        port,
        resume_server,
        client,
        client_reader: reader,
        client_read_timeout,
        last_client_read: now_tokio,
        control_rx,
        backend: None,
        state: State::Config,
        config_deadline: None,
        failed_config_backends: HashSet::new(),
        client_info: None,
        brand: None,
        errors: Vec::new(),
        known_packs: None,
        config_hash: Sha256::new(),
        client_registries: None,
        leftovers: Leftovers::default(),
        settings_sent: false,
        pending_to_client: Vec::new(),
        pending_from_client: VecDeque::new(),
        swallow_known_packs: false,
        play,
        cb_inspect,
        sb_inspect,
        decompress: None,
        decode_scratch: Vec::new(),
        pending_bytes_to_client: 0,
        pending_bytes_to_backend: 0,
        cfg_cache: std::cell::RefCell::new((init_cfg_epoch, init_cfg)),
        entity_map: EntityMap::default(),
        world: WorldTracker::default(),
        swap_pending: false,
        pending_swap_metric: false,
        can_receive_chat: false,
        pending_messages: Vec::new(),
        view: tab::View::new(protocol, ids),
        ping,
        in_play,
        keepalives: VecDeque::new(),
        pending_hud: PendingHud::default(),
        pending_effects: Vec::new(),
        awaiting_login: true,
        open_menu: None,
        backend_window: None,
        position,
        pos: None,
        spawned_npcs: HashMap::new(),
        last_right_click: None,
        last_backend_commands: None,
        in_limbo: None,
        limbo_fallback: None,
        has_been_in_play: false,
        limbo_teleport_id: 1,
        limbo_last_ack: now_tokio,
        limbo_next_ka: now_tokio,
        pending_capture: Vec::new(),
        dimension_heights: HashMap::new(),
        pending_transfer: None,
        anticheat: AntiCheatState::default(),
        ac_world: AntiCheatWorld::new(protocol),
        ac_snapshot,
        ac_alerts: anticheat::AlertLimiter::new(),
        ac_bypass_cache: std::cell::Cell::new(None),
        vanish_view: vanish::VanishView::new(player_uuid, protocol, ids),
    };
    let result = session.run().await;
    let name = session.player.profile.name.clone();
    let disconnect_player = session.player_json();
    drop(session);
    tracing::info!("{name} disconnected");
    proxy.notify_plugin(&Event::Disconnect {
        player: disconnect_player,
    });
    result
}

async fn authenticate(
    proxy: &Proxy,
    conn: &mut Conn,
    name: &str,
    protocol: i32,
    client_ip: Option<std::net::IpAddr>,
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
    let profile = auth::has_joined(&proxy.http, name, &hash, client_ip).await?;
    Ok(profile)
}

fn play_read_timeout(cfg: &Config) -> Option<Duration> {
    (cfg.read_timeout_secs > 0).then(|| Duration::from_secs(cfg.read_timeout_secs))
}

fn backend_login_timeout(cfg: &Config) -> Option<Duration> {
    (cfg.timeouts.backend_login_ms > 0)
        .then(|| Duration::from_millis(cfg.timeouts.backend_login_ms))
}

fn backend_idle_timeout(cfg: &Config) -> Option<Duration> {
    (cfg.timeouts.backend_idle_ms > 0).then(|| Duration::from_millis(cfg.timeouts.backend_idle_ms))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadStopReason {
    Eof,
    Timeout,
    ProtocolError,
    IoError,
}

fn classify_read_error(err: &anyhow::Error) -> ReadStopReason {
    if err.downcast_ref::<std::io::Error>().is_some() {
        ReadStopReason::IoError
    } else {
        ReadStopReason::ProtocolError
    }
}

/// Maximum number of already-buffered packets drained per socket wakeup before
/// flushing and returning to `tokio::select!` for fairness across directions.
const FORWARD_BURST_LIMIT: usize = 64;

enum ReadEvent {
    Packet(RawPacket),
    Closed(ReadStopReason),
}

/// Reads the next framed packet directly from `reader` (cancel-safe inside `tokio::select!`).
async fn read_packet_event(reader: &mut PacketReader) -> ReadEvent {
    match reader.read_raw().await {
        Ok(Some(p)) => ReadEvent::Packet(p),
        Ok(None) => ReadEvent::Closed(ReadStopReason::Eof),
        Err(e) => {
            tracing::debug!("read error: {e:#}");
            ReadEvent::Closed(classify_read_error(&e))
        }
    }
}

/// Synchronously pops the next already-buffered frame from `reader`.
#[inline]
fn try_read_packet_event(reader: &mut PacketReader) -> Option<ReadEvent> {
    match reader.try_read_raw() {
        Ok(Some(p)) => Some(ReadEvent::Packet(p)),
        Ok(None) => None,
        Err(e) => {
            tracing::debug!("read error: {e:#}");
            Some(ReadEvent::Closed(classify_read_error(&e)))
        }
    }
}

/// Non-blocking, bounded-memory coalescing writer wrapping [`PacketWriter`].
///
/// Decouples socket backpressure from the session event loop without spawning a
/// background task: outgoing frames are coalesced and pushed via `try_write`, and
/// any `WouldBlock` remainder is bounded by `max_bytes` and drained by polling
/// [`OutboundWriter::flush_ready`] inside `tokio::select!`.
struct OutboundWriter {
    writer: PacketWriter,
    max_bytes: usize,
}

impl OutboundWriter {
    fn new(writer: PacketWriter, max_bytes: usize) -> Self {
        Self { writer, max_bytes }
    }

    #[inline]
    fn has_pending(&self) -> bool {
        self.writer.has_pending()
    }

    #[inline]
    fn is_backpressured(&self) -> bool {
        self.writer.is_backpressured()
    }

    #[inline]
    fn queue_packet(&mut self, pkt: &Packet) -> std::result::Result<(), NonBlockingWriteErr> {
        self.writer.queue_bounded(pkt, self.max_bytes)
    }

    #[inline]
    fn queue_raw(&mut self, raw: RawPacket) -> std::result::Result<(), NonBlockingWriteErr> {
        self.writer.queue_raw_bounded(raw, self.max_bytes)
    }

    #[inline]
    fn send_packet_now(&mut self, pkt: &Packet) -> std::result::Result<(), NonBlockingWriteErr> {
        self.writer.queue_bounded(pkt, self.max_bytes)?;
        self.try_flush()
    }

    #[inline]
    fn try_flush(&mut self) -> std::result::Result<(), NonBlockingWriteErr> {
        self.writer
            .try_flush()
            .map(|_| ())
            .map_err(|e| NonBlockingWriteErr::Closed(e.to_string()))
    }

    /// Waits for socket writability and drains pending bytes synchronously. Cancel-safe.
    async fn flush_ready(&mut self) -> std::io::Result<bool> {
        self.writer.flush_ready().await
    }

    /// Waits up to `max_wait` for pending bytes to finish writing to the socket.
    async fn flush(&mut self, max_wait: Duration) {
        if self.writer.has_pending() {
            let _ = tokio::time::timeout(max_wait, self.writer.flush()).await;
        }
    }

    /// Immediately drops any buffered pending bytes.
    fn abort_now(&mut self) {
        self.writer.clear_pending();
    }
}

enum BackendIoEvent {
    Read(ReadEvent),
    Flushed(std::io::Result<bool>),
}

/// Polls backend reads and pending backend writes concurrently.
/// Cancel-safe: both inner branches (`PacketReader::read_raw` and `OwnedWriteHalf::writable`)
/// are cancel-safe.
async fn poll_backend_io(
    backend: &mut Option<Backend>,
    read_enabled: bool,
    write_enabled: bool,
) -> BackendIoEvent {
    let Some(b) = backend.as_mut() else {
        return std::future::pending().await;
    };
    if !write_enabled {
        return if read_enabled {
            BackendIoEvent::Read(read_packet_event(&mut b.reader).await)
        } else {
            std::future::pending().await
        };
    }
    let reader = &mut b.reader;
    let writer = &mut b.writer;
    tokio::select! {
        ev = read_packet_event(reader), if read_enabled => BackendIoEvent::Read(ev),
        res = writer.flush_ready() => BackendIoEvent::Flushed(res),
    }
}

const CB_ALWAYS: u8 = 1 << 0;
const CB_ANTICHEAT: u8 = 1 << 1;
const CB_AC_WORLD: u8 = 1 << 2;
const CB_ENTITY_REWRITE: u8 = 1 << 3;
const CB_VANISH_SUGGEST: u8 = 1 << 4;
const CB_MAP_CHUNK: u8 = 1 << 5;

const SB_ALWAYS: u8 = 1 << 0;
const SB_ANTICHEAT: u8 = 1 << 1;
const SB_ENTITY_REWRITE: u8 = 1 << 2;
const SB_MOVE_POS: u8 = 1 << 3;
/// Proxy transaction pongs: swallowed even after anticheat turns off mid-session.
const SB_AC_PONG: u8 = 1 << 4;
/// Teleport confirms: proxy setback confirms are swallowed even after anticheat turns off.
const SB_AC_CONFIRM: u8 = 1 << 5;

fn set_mask(table: &mut [u8; 256], id: i32, bit: u8) {
    if (0..256).contains(&id) {
        table[id as usize] |= bit;
    }
}

fn set_mask_opt(table: &mut [u8; 256], id: Option<i32>, bit: u8) {
    if let Some(id) = id {
        set_mask(table, id, bit);
    }
}

fn build_cb_inspect_table(ids: &Ids, play: Option<&PlayTables>) -> [u8; 256] {
    let mut t = [0u8; 256];
    for id in [
        ids.play_cb_login,
        ids.play_cb_plugin,
        ids.play_cb_open_screen,
        ids.play_cb_container_close,
        ids.play_cb_keepalive,
        ids.play_cb_player_info_update,
        ids.play_cb_player_info_remove,
        ids.play_cb_boss_bar,
        ids.play_cb_header_footer,
        ids.play_cb_display_objective,
        ids.play_cb_update_objectives,
        ids.play_cb_teams,
        ids.play_cb_disconnect,
        ids.play_cb_commands,
    ] {
        set_mask(&mut t, id, CB_ALWAYS);
    }
    for id in [
        ids.play_cb_position,
        ids.play_cb_abilities,
        ids.play_cb_game_state_change,
        ids.play_cb_entity_velocity,
        ids.play_cb_entity_effect,
        ids.play_cb_remove_entity_effect,
        ids.play_cb_update_attributes,
        ids.play_cb_entity_metadata,
        ids.play_cb_set_passengers,
        ids.play_cb_vehicle_move,
        ids.play_cb_container_set_slot,
        ids.play_cb_container_content,
        ids.play_cb_respawn,
        ids.play_cb_spawn_entity,
        ids.play_cb_rel_entity_move,
        ids.play_cb_entity_move_look,
        ids.play_cb_entity_teleport,
        ids.play_cb_remove_entities,
        ids.play_cb_held_item_slot,
        ids.play_cb_update_health,
        ids.play_cb_open_horse_window,
    ] {
        set_mask(&mut t, id, CB_ANTICHEAT);
    }
    set_mask_opt(&mut t, ids.play_cb_explosion, CB_ANTICHEAT);
    set_mask_opt(&mut t, ids.play_cb_entity_position_sync, CB_ANTICHEAT);

    for id in [
        ids.play_cb_map_chunk,
        ids.play_cb_unload_chunk,
        ids.play_cb_block_change,
        ids.play_cb_multi_block_change,
        ids.play_cb_update_view_position,
    ] {
        set_mask(&mut t, id, CB_AC_WORLD);
    }

    if let Some(pt) = play {
        let pp = pt.pp;
        for id in [
            pp.cb_login,
            pp.cb_respawn,
            pp.cb_spawn_entity,
            pp.cb_spawn_entity_experience_orb,
            pp.cb_entity_destroy,
            pp.cb_map_chunk,
            pp.cb_unload_chunk,
            pp.cb_entity_effect,
            pp.cb_remove_entity_effect,
            pp.cb_scoreboard_objective,
            pp.cb_teams,
        ] {
            set_mask_opt(&mut t, id, CB_ALWAYS);
        }
        set_mask_opt(&mut t, pp.cb_map_chunk, CB_MAP_CHUNK);
        for &(id, _) in pp.cb_entity {
            set_mask(&mut t, id, CB_ENTITY_REWRITE);
        }
        set_mask(&mut t, ids.play_cb_suggestions, CB_VANISH_SUGGEST);
    }
    t
}

fn build_sb_inspect_table(ids: &Ids, play: Option<&PlayTables>) -> [u8; 256] {
    let mut t = [0u8; 256];
    for id in [
        ids.play_sb_container_click,
        ids.play_sb_container_close,
        ids.play_sb_interact,
        ids.play_sb_move_pos,
        ids.play_sb_move_pos_rot,
        ids.play_sb_config_ack,
        ids.play_sb_keepalive,
        ids.play_sb_client_info,
        ids.play_sb_signed_command,
        ids.play_sb_suggestions_request,
        ids.play_sb_chat,
        ids.play_sb_plugin,
    ] {
        set_mask(&mut t, id, SB_ALWAYS);
    }
    set_mask_opt(&mut t, ids.play_sb_attack, SB_ALWAYS);
    set_mask_opt(&mut t, ids.play_sb_unsigned_command, SB_ALWAYS);
    set_mask(&mut t, ids.play_sb_pong, SB_AC_PONG);
    set_mask(&mut t, ids.play_sb_teleport_confirm, SB_AC_CONFIRM);
    set_mask(&mut t, ids.play_sb_move_pos, SB_MOVE_POS);
    set_mask(&mut t, ids.play_sb_move_pos_rot, SB_MOVE_POS);

    for id in [
        ids.play_sb_move_rot,
        ids.play_sb_move_ground,
        ids.play_sb_teleport_confirm,
        ids.play_sb_pong,
        ids.play_sb_vehicle_move,
        ids.play_sb_use_item,
        ids.play_sb_player_action,
        ids.play_sb_use_item_on,
        ids.play_sb_entity_action,
    ] {
        set_mask(&mut t, id, SB_ANTICHEAT);
    }
    set_mask_opt(&mut t, ids.play_sb_held_item_slot, SB_ANTICHEAT);
    set_mask_opt(&mut t, ids.play_sb_player_input, SB_ANTICHEAT);
    set_mask_opt(&mut t, ids.play_sb_swing, SB_ANTICHEAT);

    if let Some(pt) = play {
        for &(id, _) in pt.pp.sb_entity {
            set_mask(&mut t, id, SB_ENTITY_REWRITE);
        }
    }
    t
}

struct Backend {
    name: String,
    writer: OutboundWriter,
    reader: PacketReader,
    idle_timeout: Option<Duration>,
    last_read: tokio::time::Instant,
    stop_reason: Option<ReadStopReason>,
    /// Set when a non-blocking write fails (buffer exceeded or socket error) so the main loop
    /// drops the backend and triggers fallback immediately.
    write_failed: bool,
    /// Set once the backend sent a kick, so its disconnect isn't treated as a crash.
    kicked: bool,
    /// Set once a specific backend timeout/fault metric was recorded for this connection.
    metrics_recorded: bool,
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

enum CommandOutcome {
    NotHandled,
    Continue,
    Stop,
}

enum BackendPlay {
    Continue,
    Swapped,
    Dropped,
}

enum AntiCheatAction {
    Allow,
    Drop,
    Disconnect,
}

struct Session<'a> {
    proxy: &'a Proxy,
    ids: Ids,
    player: Player,
    host: String,
    port: u16,
    resume_server: Option<String>,
    client: OutboundWriter,
    client_reader: PacketReader,
    client_read_timeout: Option<Duration>,
    last_client_read: tokio::time::Instant,
    control_rx: mpsc::UnboundedReceiver<Control>,
    backend: Option<Backend>,
    state: State,
    /// Deadline for the current backend configuration / switching phase.
    config_deadline: Option<tokio::time::Instant>,
    /// Backends that already failed during the current config/fallback cycle (prevents loops).
    failed_config_backends: HashSet<String>,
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
    /// Client packets read while waiting for a cookie response during `open_backend`.
    pending_from_client: VecDeque<RawPacket>,
    /// The backend already got a Known Packs answer from us; don't forward the client's.
    swallow_known_packs: bool,
    /// Packet tables for screen-free switching (None for versions minecraft-data lacks).
    play: Option<PlayTables>,
    /// Precomputed bitmasks for O(1) clientbound Play packet inspection decisions.
    cb_inspect: [u8; 256],
    /// Precomputed bitmasks for O(1) serverbound Play packet inspection decisions.
    sb_inspect: [u8; 256],
    /// Lazily-initialized reusable zlib decompressor for inspected compressed frames.
    decompress: Option<flate2::Decompress>,
    /// Reusable scratch buffer for decoding inspected compressed frames.
    decode_scratch: Vec<u8>,
    /// Batched payload byte counters flushed to `Proxy::metrics` once per burst.
    pending_bytes_to_client: u64,
    pending_bytes_to_backend: u64,
    /// Per-session cached `Arc<Config>` refreshed only when `Proxy::cfg_epoch` advances.
    cfg_cache: std::cell::RefCell<(u64, Arc<Config>)>,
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
    /// Plugin-controlled tab list, boss bars, and sidebar state.
    view: tab::View,
    /// Measured keep-alive round-trip time in ms (`u32::MAX` = unknown), shared with `PlayerEntry`.
    ping: Arc<AtomicU32>,
    /// Whether this client is currently in PLAY state, shared with `PlayerEntry`.
    in_play: Arc<AtomicBool>,
    /// Recent clientbound PLAY keep-alive ids and send timestamps.
    keepalives: VecDeque<(i64, Instant)>,
    /// HUD updates received while in Config or Switching, applied once back in Play.
    pending_hud: PendingHud,
    /// Title / action bar packets kept until the client has the backend's Login packet
    /// (capped at MAX_PENDING_EFFECTS).
    pending_effects: Vec<Packet>,
    /// True from the start of a configuration phase until the backend's first play packet
    /// (its Login) reaches the client.
    awaiting_login: bool,
    /// Currently open proxy-hosted GUI menu, if any.
    open_menu: Option<gui::OpenMenu>,
    /// Currently open backend container window id (if known), used to close/resync safely.
    backend_window: Option<i32>,
    /// Latest tracked player position in PLAY, shared with `PlayerEntry` for `player_position`.
    position: Arc<Mutex<Option<TrackedPosition>>>,
    /// Local copy of tracked player `(x, y, z, yaw, pitch)` for look-at calculations.
    pos: Option<(f64, f64, f64, f32, f32)>,
    /// Proxy NPCs currently spawned on this client, keyed by `(plugin, id)`.
    spawned_npcs: HashMap<(String, String), SpawnedNpc>,
    /// Last NPC right-click `(key, time)` for 100 ms dual-hand debounce.
    last_right_click: Option<((String, String), Instant)>,
    /// Last unmodified command tree packet received from the current backend in Play.
    last_backend_commands: Option<Vec<u8>>,
    /// Set to the limbo server name while the session is hosted in the integrated limbo.
    in_limbo: Option<String>,
    /// Set when the player entered limbo as a fallback (crash/kick/down) so backend recovery
    /// can reconnect them automatically; `None` for manual or plugin-initiated limbo.
    limbo_fallback: Option<LimboFallback>,
    /// True once the client has reached Play at least once (used to distinguish initial join
    /// failures from switch failures).
    has_been_in_play: bool,
    /// Monotonic teleport id for limbo `position` packets.
    limbo_teleport_id: i32,
    /// Last time the client answered (or entered) limbo keep-alive tracking.
    limbo_last_ack: tokio::time::Instant,
    /// Next scheduled limbo keep-alive send/timeout check.
    limbo_next_ka: tokio::time::Instant,
    /// Config packets accumulated during backend configuration until Play `login` arrives.
    pending_capture: Vec<Packet>,
    /// Dimension kind bytes -> chunk section count extracted from `registry_data`.
    dimension_heights: HashMap<Vec<u8>, usize>,
    /// Deferred transfer received while switching servers.
    pending_transfer: Option<(String, u16)>,
    /// Integrated proxy-level anti-cheat state.
    anticheat: AntiCheatState,
    /// Lightweight per-player block world tracker for the anti-cheat.
    ac_world: AntiCheatWorld,
    /// Shared per-player anti-cheat snapshot for `/ac` commands and plugin ops.
    ac_snapshot: Arc<Mutex<anticheat::AcSnapshot>>,
    /// Per-session alert rate-limiter and repeat aggregator.
    ac_alerts: anticheat::AlertLimiter,
    /// 5-second cache of the `bypass_permission` check for `anticheat_active`.
    ac_bypass_cache: std::cell::Cell<Option<AcBypassCache>>,
    /// Per-viewer vanish filtering, permission cache, and unvanish replay state.
    vanish_view: vanish::VanishView,
}

#[derive(Clone, Copy)]
struct AcBypassCache {
    bypassed: bool,
    checked_at: Instant,
    perm_epoch: u64,
    key_hash: u64,
}

const AC_BYPASS_CACHE_TTL: Duration = Duration::from_secs(5);

fn hash_bypass_key(perm: &str, server: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    perm.hash(&mut h);
    0xffu8.hash(&mut h);
    server.hash(&mut h);
    h.finish()
}

#[derive(Default)]
struct PendingHud {
    header_footer: Option<(Option<Text>, Option<Text>)>,
    bars: HashMap<String, Option<tab::Bar>>,
    sidebar: Option<Option<(Text, Vec<Text>)>>,
    global: Option<Vec<Arc<tab::Entry>>>,
    looks: HashMap<Uuid, tab::Look>,
}

/// Most title/action-bar packets kept for a player who is not in play yet.
const MAX_PENDING_EFFECTS: usize = 16;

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
    /// Backend disconnected during seamless configuration.
    BackendClosed,
    /// Backend stalled and timed out during seamless configuration.
    TimedOut,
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

struct SessionCookieFetcher<'a> {
    proxy: &'a Proxy,
    ids: Ids,
    can_forward: bool,
    client: &'a mut OutboundWriter,
    client_reader: &'a mut PacketReader,
    pending_from_client: &'a mut VecDeque<RawPacket>,
}

impl backend::CookieFetcher for SessionCookieFetcher<'_> {
    async fn fetch(&mut self, key: String) -> Result<Option<Vec<u8>>> {
        if !self.can_forward || key == RESUME_COOKIE_KEY {
            return Ok(None);
        }
        let req_id = self.ids.cfg_cb_cookie_request.unwrap();
        let resp_id = self.ids.cfg_sb_cookie_response.unwrap();
        let mut w = Writer::new();
        w.string(&key);
        let pkt = w.packet(req_id);
        self.proxy.metrics.bytes(pkt.data.len() as u64, 0);
        self.client
            .send_packet_now(&pkt)
            .map_err(|e| anyhow::anyhow!("client write failed during cookie fetch: {e:?}"))?;
        loop {
            let ev = tokio::select! {
                ev = read_packet_event(self.client_reader) => ev,
                res = self.client.flush_ready(), if self.client.has_pending() => {
                    res.context("client write failed during cookie fetch")?;
                    continue;
                }
            };
            let raw = match ev {
                ReadEvent::Packet(raw) => raw,
                ReadEvent::Closed(_) => {
                    bail!("client disconnected while waiting for cookie response");
                }
            };
            if raw.id == resp_id {
                let p = raw.decode()?;
                let resp_key = p.reader().string(32767)?;
                if resp_key == key {
                    return Ok(Some(p.data));
                }
                tracing::debug!(
                    "ignoring unexpected cookie response for {resp_key:?} (expected {key:?})"
                );
            } else {
                self.pending_from_client.push_back(raw);
            }
        }
    }
}

impl Session<'_> {
    async fn run(&mut self) -> Result<()> {
        let cfg = self.proxy.cfg();
        let tries = self.proxy.expand_targets(&cfg.servers_for(&self.host));
        let resumed = self
            .resume_server
            .clone()
            .filter(|s| cfg.servers.contains_key(s));
        let proposed = resumed
            .clone()
            .or_else(|| self.first_candidate(&tries, None));
        let preferred = if let Some(first_try) = proposed {
            let resp = self
                .proxy
                .dispatch_plugin(&Event::ChooseServer {
                    player: self.player_json(),
                    server: first_try,
                })
                .await;
            resp.server
                .filter(|s| self.proxy.is_concrete_target(s))
                .or(resumed)
        } else {
            None
        };
        let want_limbo = preferred
            .as_deref()
            .is_some_and(|s| self.proxy.is_limbo_name(s));
        let mut restart_rx = self.proxy.subscribe_restart();
        let connected = if want_limbo {
            Some(false)
        } else if *restart_rx.borrow() {
            None
        } else {
            tokio::select! {
                biased;
                res = self.connect_first(&tries, None, preferred.as_deref()) => Some(res?),
                _ = restart_rx.wait_for(|&v| v) => None,
            }
        };
        let Some(connected) = connected else {
            self.disconnect_with_reason(&messages::restarting(), "restart")
                .await?;
            return Ok(());
        };
        if want_limbo {
            if !self.enter_limbo_from_config(None, None).await? {
                self.disconnect_with_reason(
                    &messages::no_server_available(),
                    "no_server_available",
                )
                .await?;
                return Ok(());
            }
            tracing::info!("{} -> {}", self.player.profile.name, self.current());
        } else if !connected {
            if self.proxy.limbo_active() && cfg.limbo.join_when_down {
                let fb = LimboFallback {
                    target: preferred.filter(|s| !self.proxy.is_limbo_name(s)),
                    host: self.host.clone(),
                };
                if !self.enter_limbo_from_config(None, Some(fb)).await? {
                    self.disconnect_with_reason(
                        &messages::no_server_available(),
                        "no_server_available",
                    )
                    .await?;
                    return Ok(());
                }
                tracing::info!("{} -> {}", self.player.profile.name, self.current());
            } else {
                let msg = messages::no_server(&self.errors);
                self.disconnect_with_reason(&msg, "no_server_available")
                    .await?;
                return Ok(());
            }
        } else {
            let first = self.current();
            self.arm_config_deadline();
            self.proxy.notify_plugin(&Event::Connected {
                player: self.player_json(),
                server: first.clone(),
                previous: None,
            });
            let is_forced = cfg.forced_host_servers(&self.host).is_some_and(|list| {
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
        }

        let now = tokio::time::Instant::now();
        self.last_client_read = now;
        if let Some(b) = self.backend.as_mut() {
            b.last_read = now;
        }
        let deadline_sleep = tokio::time::sleep_until(now);
        tokio::pin!(deadline_sleep);
        let mut armed_deadline: Option<tokio::time::Instant> = None;
        let limbo_sleep = tokio::time::sleep_until(self.limbo_next_ka);
        tokio::pin!(limbo_sleep);
        let mut limbo_armed: Option<tokio::time::Instant> = None;

        loop {
            if !self.pending_from_client.is_empty() {
                while let Some(p) = self.pending_from_client.pop_front() {
                    if let Flow::Stop = self.on_client(p).await? {
                        let _ = self.flush_io_nonblocking().await;
                        return Ok(());
                    }
                    if self.backend.as_ref().is_some_and(|b| b.write_failed)
                        && let Flow::Stop = self.on_backend_closed().await?
                    {
                        let _ = self.flush_io_nonblocking().await;
                        return Ok(());
                    }
                }
                self.flush_io_nonblocking().await?;
                if self.backend.as_ref().is_some_and(|b| b.write_failed)
                    && let Flow::Stop = self.on_backend_closed().await?
                {
                    let _ = self.flush_io_nonblocking().await;
                    return Ok(());
                }
            }
            let switching = self.state == State::Switching;
            let in_limbo_play =
                self.backend.is_none() && self.in_limbo.is_some() && self.state == State::Play;
            if in_limbo_play && limbo_armed != Some(self.limbo_next_ka) {
                limbo_sleep.as_mut().reset(self.limbo_next_ka);
                limbo_armed = Some(self.limbo_next_ka);
            }
            let config_deadline = if self.backend.is_some() && self.state != State::Play {
                self.config_deadline
            } else {
                None
            };
            let client_idle_dl = self.client_read_timeout.map(|d| self.last_client_read + d);
            let backend_idle_dl = if !switching {
                self.backend
                    .as_ref()
                    .and_then(|b| b.idle_timeout.map(|d| b.last_read + d))
            } else {
                None
            };
            let next_deadline = [config_deadline, client_idle_dl, backend_idle_dl]
                .into_iter()
                .flatten()
                .min();
            if let Some(dl) = next_deadline
                && armed_deadline.is_none_or(|a| dl < a)
            {
                deadline_sleep.as_mut().reset(dl);
                armed_deadline = Some(dl);
            }
            let client_has_pending = self.client.has_pending();
            let backend_read_enabled = !switching && self.backend.is_some();
            let backend_has_pending = self
                .backend
                .as_ref()
                .is_some_and(|b| b.writer.has_pending());
            let flow = tokio::select! {
                ev = read_packet_event(&mut self.client_reader) => match ev {
                    ReadEvent::Packet(p) => {
                        if self.client_read_timeout.is_some() {
                            self.last_client_read = tokio::time::Instant::now();
                        }
                        let mut f = self.on_client(p).await?;
                        if self.backend.as_ref().is_some_and(|b| b.write_failed) {
                            f = self.on_backend_closed().await?;
                        } else if matches!(f, Flow::Continue)
                            && self.state == State::Play
                            && !self
                                .backend
                                .as_ref()
                                .is_some_and(|b| b.writer.is_backpressured())
                        {
                            for _ in 1..FORWARD_BURST_LIMIT {
                                match try_read_packet_event(&mut self.client_reader) {
                                    Some(ReadEvent::Packet(next)) => {
                                        f = self.on_client(next).await?;
                                        if self.backend.as_ref().is_some_and(|b| b.write_failed) {
                                            f = self.on_backend_closed().await?;
                                            break;
                                        }
                                        if !matches!(f, Flow::Continue)
                                            || self.state != State::Play
                                            || self
                                                .backend
                                                .as_ref()
                                                .is_some_and(|b| b.writer.is_backpressured())
                                        {
                                            break;
                                        }
                                    }
                                    Some(ReadEvent::Closed(reason)) => {
                                        self.record_client_read_stop(reason);
                                        f = Flow::Stop;
                                        break;
                                    }
                                    None => break,
                                }
                            }
                        }
                        f
                    }
                    ReadEvent::Closed(reason) => {
                        self.record_client_read_stop(reason);
                        Flow::Stop
                    }
                },
                io_ev = poll_backend_io(&mut self.backend, backend_read_enabled, backend_has_pending), if backend_read_enabled || backend_has_pending => match io_ev {
                    BackendIoEvent::Read(ReadEvent::Packet(p)) => {
                        if let Some(b) = self.backend.as_mut()
                            && b.idle_timeout.is_some()
                        {
                            b.last_read = tokio::time::Instant::now();
                        }
                        let mut f = self.on_backend(p).await?;
                        if matches!(f, Flow::Continue)
                            && self.state == State::Play
                            && !self.awaiting_login
                            && !self.client.is_backpressured()
                        {
                            for _ in 1..FORWARD_BURST_LIMIT {
                                let next = match self.backend.as_mut() {
                                    Some(b) => try_read_packet_event(&mut b.reader),
                                    None => break,
                                };
                                match next {
                                    Some(ReadEvent::Packet(pkt)) => {
                                        f = self.on_backend(pkt).await?;
                                        if !matches!(f, Flow::Continue)
                                            || self.state != State::Play
                                            || self.awaiting_login
                                            || self.client.is_backpressured()
                                        {
                                            break;
                                        }
                                    }
                                    Some(ReadEvent::Closed(reason)) => {
                                        if let Some(b) = self.backend.as_mut() {
                                            b.stop_reason = Some(reason);
                                        }
                                        f = self.on_backend_closed().await?;
                                        break;
                                    }
                                    None => break,
                                }
                            }
                        }
                        f
                    }
                    BackendIoEvent::Read(ReadEvent::Closed(reason)) => {
                        if let Some(b) = self.backend.as_mut() {
                            b.stop_reason = Some(reason);
                        }
                        self.on_backend_closed().await?
                    }
                    BackendIoEvent::Flushed(res) => {
                        if res.is_err() {
                            self.on_backend_closed().await?
                        } else {
                            Flow::Continue
                        }
                    }
                },
                res = self.client.flush_ready(), if client_has_pending => {
                    if let Err(e) = res {
                        self.proxy.metrics.disconnect("client_write_error");
                        bail!("client write failed: {e}");
                    }
                    Flow::Continue
                }
                Some(c) = self.control_rx.recv() => {
                    let f = self.on_control(c).await?;
                    if matches!(f, Flow::Continue)
                        && self.backend.as_ref().is_some_and(|b| b.write_failed)
                    {
                        self.on_backend_closed().await?
                    } else {
                        f
                    }
                }
                _ = &mut limbo_sleep, if in_limbo_play => {
                    limbo_armed = None;
                    self.on_limbo_keepalive_tick().await?
                }
                _ = &mut deadline_sleep, if next_deadline.is_some() => {
                    armed_deadline = None;
                    let now = tokio::time::Instant::now();
                    if config_deadline.is_some_and(|d| now >= d) {
                        self.on_config_timeout().await?
                    } else if self
                        .client_read_timeout
                        .is_some_and(|d| now.saturating_duration_since(self.last_client_read) >= d)
                    {
                        tracing::debug!(
                            "client read timed out after {:?}",
                            self.client_read_timeout.unwrap()
                        );
                        self.record_client_read_stop(ReadStopReason::Timeout);
                        Flow::Stop
                    } else if !switching
                        && self.backend.as_ref().is_some_and(|b| {
                            b.idle_timeout
                                .is_some_and(|d| now.saturating_duration_since(b.last_read) >= d)
                        })
                    {
                        if let Some(b) = self.backend.as_mut() {
                            tracing::debug!(
                                "backend {} read timed out after {:?}",
                                b.name,
                                b.idle_timeout.unwrap()
                            );
                            b.stop_reason = Some(ReadStopReason::Timeout);
                        }
                        self.on_backend_closed().await?
                    } else {
                        Flow::Continue
                    }
                }
            };
            self.flush_io_nonblocking().await?;
            if matches!(flow, Flow::Continue)
                && self.backend.as_ref().is_some_and(|b| b.write_failed)
            {
                let f2 = self.on_backend_closed().await?;
                self.flush_io_nonblocking().await?;
                if let Flow::Stop = f2 {
                    return Ok(());
                }
            }
            if let Flow::Stop = flow {
                return Ok(());
            }
        }
    }

    fn arm_config_deadline(&mut self) {
        self.config_deadline =
            backend_login_timeout(&self.proxy.cfg()).map(|d| tokio::time::Instant::now() + d);
    }

    fn record_client_read_stop(&self, stop: ReadStopReason) {
        let reason = match stop {
            ReadStopReason::Timeout => "client_read_timeout",
            ReadStopReason::ProtocolError => "client_protocol_error",
            ReadStopReason::IoError => "client_io_error",
            ReadStopReason::Eof => "client_eof",
        };
        self.proxy.metrics.disconnect(reason);
    }

    async fn on_config_timeout(&mut self) -> Result<Flow> {
        self.config_deadline = None;
        if self.state == State::Switching {
            tracing::warn!(
                "{} timed out waiting for client configuration ack",
                self.player.profile.name
            );
            self.disconnect_with_reason(&messages::timed_out(), "client_config_timeout")
                .await?;
            return Ok(Flow::Stop);
        }
        if let Some(b) = self.backend.as_mut() {
            tracing::warn!(
                "{} backend {} timed out during configuration",
                self.player.profile.name,
                b.name
            );
            self.proxy.metrics.disconnect("backend_config_timeout");
            b.metrics_recorded = true;
        }
        self.on_backend_closed().await
    }

    fn reset_limbo_timers(&mut self) {
        let now = tokio::time::Instant::now();
        let interval = Duration::from_millis(
            self.proxy
                .limbo_ka_interval_ms
                .load(Ordering::Relaxed)
                .max(1),
        );
        let timeout = Duration::from_millis(
            self.proxy
                .limbo_ka_timeout_ms
                .load(Ordering::Relaxed)
                .max(1),
        );
        self.limbo_last_ack = now;
        self.limbo_next_ka = now + interval.min(timeout);
    }

    async fn on_limbo_keepalive_tick(&mut self) -> Result<Flow> {
        let now = tokio::time::Instant::now();
        let interval = Duration::from_millis(
            self.proxy
                .limbo_ka_interval_ms
                .load(Ordering::Relaxed)
                .max(1),
        );
        let timeout = Duration::from_millis(
            self.proxy
                .limbo_ka_timeout_ms
                .load(Ordering::Relaxed)
                .max(1),
        );
        if now.duration_since(self.limbo_last_ack) >= timeout {
            tracing::info!("{} timed out in limbo", self.player.profile.name);
            self.disconnect_with_reason(&messages::timed_out(), "limbo_timeout")
                .await?;
            return Ok(Flow::Stop);
        }
        let id: i64 = rand::random();
        if self.keepalives.len() >= 8 {
            self.keepalives.pop_front();
        }
        self.keepalives.push_back((id, Instant::now()));
        self.send_client(&Packet::new(
            self.ids.play_cb_keepalive,
            id.to_be_bytes().to_vec(),
        ))
        .await?;
        let deadline = self.limbo_last_ack + timeout;
        self.limbo_next_ka = (now + interval).min(deadline);
        Ok(Flow::Continue)
    }

    fn record_limbo_position(&mut self, cfg: &limbo::LimboConfig) {
        self.pos = Some((cfg.x, cfg.y, cfg.z, cfg.yaw, cfg.pitch));
        let world = self.world.dimension.as_ref().map(|d| d.name.clone());
        *self.position.lock().unwrap() = Some(TrackedPosition {
            world,
            x: cfg.x,
            y: cfg.y,
            z: cfg.z,
            yaw: cfg.yaw,
            pitch: cfg.pitch,
        });
    }

    /// Case A: moves an already-in-play player into limbo without a Login/Respawn screen.
    async fn enter_limbo_from_play(
        &mut self,
        previous: Option<String>,
        fallback: Option<LimboFallback>,
    ) -> Result<()> {
        let cfg = self.proxy.cfg();
        let limbo_name = cfg.limbo.name.clone();
        self.backend = None;
        self.config_deadline = None;
        self.failed_config_backends.clear();
        self.in_limbo = Some(limbo_name.clone());
        self.limbo_fallback = fallback;
        self.track_server();
        self.can_receive_chat = false;
        self.awaiting_login = true;
        self.last_backend_commands = Some(limbo::empty_command_tree());
        self.pending_swap_metric = false;
        self.pending_capture.clear();
        self.keepalives.clear();
        self.clear_pos();
        self.anticheat.on_reset(Instant::now());
        self.ac_world.clear();
        self.vanish_view.on_world_reset(true);
        self.last_right_click = None;
        self.clear_gui_on_switch(true).await?;
        for p in self.leftovers.cleanup(&self.ids, self.player.protocol) {
            self.send_client(&p).await?;
        }
        if let Some(t) = &self.play {
            let pkts = self
                .world
                .clear_world_packets(t.pp, self.entity_map.client)?;
            for p in pkts {
                self.send_client(&p).await?;
            }
        }
        for pkt in self.view.after_switch(false) {
            self.send_client(&pkt).await?;
        }

        self.proxy.notify_plugin(&Event::Connected {
            player: self.player_json(),
            server: limbo_name,
            previous,
        });

        let mut sections =
            limbo::section_count_for(&self.dimension_heights, self.world.dimension.as_ref());
        if self.dimension_heights.is_empty()
            && let Some(cap) = self.proxy.limbo.get(self.player.protocol)
        {
            sections =
                limbo::section_count_for(&cap.dimension_heights, self.world.dimension.as_ref());
        }

        let tp_id = self.limbo_teleport_id;
        self.limbo_teleport_id = self.limbo_teleport_id.wrapping_add(1).max(1);
        let (cx, cz) = cfg.limbo.chunk_coords();
        let cmds = self.proxy_commands();
        for pkt in limbo::enter_play_packets(
            &self.ids,
            self.player.protocol,
            &cfg.limbo,
            sections,
            tp_id,
            &cmds,
        ) {
            self.send_client(&pkt).await?;
        }
        self.world.track_chunk(cx, cz);
        self.record_limbo_position(&cfg.limbo);
        self.can_receive_chat = true;
        for text in std::mem::take(&mut self.pending_messages) {
            self.write_chat(&text).await?;
        }
        self.flush_pending_effects().await?;
        self.reset_limbo_timers();
        Ok(())
    }

    /// Case B: replays captured configuration and Play Login for a client in `State::Config`.
    /// Returns `Ok(false)` if no capture exists for the client's protocol.
    async fn enter_limbo_from_config(
        &mut self,
        previous: Option<String>,
        fallback: Option<LimboFallback>,
    ) -> Result<bool> {
        let Some(capture) = self.proxy.limbo.get(self.player.protocol) else {
            return Ok(false);
        };
        let cfg = self.proxy.cfg();
        let limbo_name = cfg.limbo.name.clone();
        self.backend = None;
        self.config_deadline = None;
        self.failed_config_backends.clear();
        self.in_limbo = Some(limbo_name.clone());
        self.limbo_fallback = fallback;
        self.track_server();
        self.can_receive_chat = false;
        self.awaiting_login = true;
        self.last_backend_commands = Some(limbo::empty_command_tree());
        self.pending_swap_metric = false;
        self.pending_capture.clear();
        self.keepalives.clear();
        self.clear_pos();
        self.anticheat.on_reset(Instant::now());
        self.ac_world.on_config_start();
        self.vanish_view.on_world_reset(true);
        self.spawned_npcs.clear();
        self.last_right_click = None;
        self.config_hash = Sha256::new();
        self.dimension_heights = capture.dimension_heights.clone();

        let ids = self.ids;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        for pk in &capture.config_packets {
            hash_registry_packet(&ids, &mut self.config_hash, pk);
            self.send_client(pk).await?;
            if Some(pk.id) == ids.cfg_cb_known_packs {
                loop {
                    let c_pkt = self
                        .read_client_until(
                            deadline,
                            "timed out waiting for known packs",
                            "client disconnected during limbo known packs",
                        )
                        .await?
                        .decode()?;
                    if self.handle_limbo_config_client_packet(&c_pkt) {
                        continue;
                    }
                    if Some(c_pkt.id) == ids.cfg_sb_known_packs {
                        self.known_packs = Some(c_pkt.data);
                        break;
                    }
                }
            }
        }

        self.send_client(&Packet::new(ids.cfg_cb_finish, vec![]))
            .await?;
        loop {
            let c_pkt = self
                .read_client_until(
                    deadline,
                    "timed out waiting for finish configuration ack",
                    "client disconnected during limbo configuration",
                )
                .await?
                .decode()?;
            if self.handle_limbo_config_client_packet(&c_pkt) {
                continue;
            }
            if Some(c_pkt.id) == ids.cfg_sb_known_packs {
                self.known_packs = Some(c_pkt.data);
            } else if c_pkt.id == ids.cfg_sb_finish_ack {
                break;
            }
        }

        self.state = State::Play;
        self.has_been_in_play = true;
        self.client_registries = Some(std::mem::take(&mut self.config_hash).finalize().into());
        self.in_play.store(true, Ordering::Release);
        self.proxy.mark_global_dirty();
        self.proxy.mark_hud_dirty();

        let login_pkt = limbo::rewrite_login_packet(
            &ids,
            self.player.protocol,
            &capture.login_packet,
            limbo::PROXY_ENTITY_ID,
            cfg.limbo.gamemode,
        )?;
        let login_info = swap::parse_login(&login_pkt.data, self.player.protocol)?;
        self.entity_map = EntityMap::identity(limbo::PROXY_ENTITY_ID);
        self.world = WorldTracker::default();
        self.world.dimension = Some(login_info.dimension.clone());
        self.send_client(&login_pkt).await?;

        let sections =
            limbo::section_count_for(&self.dimension_heights, self.world.dimension.as_ref());
        let tp_id = self.limbo_teleport_id;
        self.limbo_teleport_id = self.limbo_teleport_id.wrapping_add(1).max(1);
        let (cx, cz) = cfg.limbo.chunk_coords();
        let cmds = self.proxy_commands();
        for pkt in limbo::enter_play_packets(
            &ids,
            self.player.protocol,
            &cfg.limbo,
            sections,
            tp_id,
            &cmds,
        ) {
            self.send_client(&pkt).await?;
        }
        self.world.track_chunk(cx, cz);
        self.record_limbo_position(&cfg.limbo);

        for pkt in self.view.after_switch(true) {
            self.send_client(&pkt).await?;
        }
        self.flush_pending_hud().await?;
        let looks = self.visible_looks();
        for pkt in self.view.set_all_looks(&looks) {
            self.send_client(&pkt).await?;
        }
        self.can_receive_chat = true;
        for text in std::mem::take(&mut self.pending_messages) {
            self.write_chat(&text).await?;
        }

        self.proxy.notify_plugin(&Event::Connected {
            player: self.player_json(),
            server: limbo_name,
            previous,
        });

        self.flush_pending_effects().await?;
        self.reset_limbo_timers();
        Ok(true)
    }

    fn handle_limbo_config_client_packet(&mut self, p: &Packet) -> bool {
        if p.id == self.ids.cfg_sb_client_info {
            self.client_info = Some(p.data.clone());
            return true;
        }
        if p.id == self.ids.cfg_sb_plugin {
            let mut r = p.reader();
            if let Ok(channel) = r.string(32767) {
                if channel == "minecraft:brand" {
                    self.brand = Some(p.data.clone());
                }
                self.handle_plugin_channel(&channel, r.remaining(), MessageSide::Client);
            }
            return true;
        }
        p.id == self.ids.cfg_sb_keepalive || p.id == self.ids.cfg_sb_pong
    }

    async fn on_control(&mut self, c: Control) -> Result<Flow> {
        match c {
            Control::Send(server) => {
                if self.state != State::Play {
                    tracing::info!(
                        "{} is changing servers, ignoring send",
                        self.player.profile.name
                    );
                    Ok(Flow::Continue)
                } else {
                    self.switch_to(&server).await
                }
            }
            Control::Kick(text) => {
                self.disconnect_with_reason(&text, "operator_kick").await?;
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
            Control::TabHeaderFooter { header, footer } => {
                if self.state == State::Play {
                    for pkt in self.view.set_header_footer(header, footer) {
                        self.send_client(&pkt).await?;
                    }
                } else {
                    self.pending_hud.header_footer = Some((header, footer));
                }
                Ok(Flow::Continue)
            }
            Control::LookChanged(uuid, look) => {
                if uuid != self.player.profile.uuid
                    && self.proxy.vanish.is_online_vanished(uuid)
                    && !self.can_see_vanished()
                {
                    return Ok(Flow::Continue);
                }
                if self.state == State::Play {
                    for pkt in self.view.look_changed(uuid, &look) {
                        self.send_client(&pkt).await?;
                    }
                } else {
                    self.pending_hud.looks.insert(uuid, look);
                }
                Ok(Flow::Continue)
            }
            Control::TabGlobal(mut entries) => {
                if self.proxy.vanish.has_online_vanished() && !self.can_see_vanished() {
                    let me = self.player.profile.uuid;
                    entries
                        .retain(|e| e.uuid == me || !self.proxy.vanish.is_online_vanished(e.uuid));
                }
                if self.state == State::Play {
                    for pkt in self.view.set_global(&entries) {
                        self.send_client(&pkt).await?;
                    }
                } else {
                    self.pending_hud.global = Some(entries);
                }
                Ok(Flow::Continue)
            }
            Control::BossBar { key, bar } => {
                if self.state == State::Play {
                    for pkt in self.view.set_bar(&key, bar) {
                        self.send_client(&pkt).await?;
                    }
                } else {
                    self.pending_hud.bars.insert(key, bar);
                }
                Ok(Flow::Continue)
            }
            Control::Sidebar(sb) => {
                if self.state == State::Play {
                    for pkt in self.view.set_sidebar(sb) {
                        self.send_client(&pkt).await?;
                    }
                } else {
                    self.pending_hud.sidebar = Some(sb);
                }
                Ok(Flow::Continue)
            }
            Control::Title {
                title,
                subtitle,
                times,
            } => {
                let mut pkts = Vec::new();
                if let Some((fade_in, stay, fade_out)) = times {
                    let mut w = Writer::new();
                    w.bytes(&fade_in.to_be_bytes())
                        .bytes(&stay.to_be_bytes())
                        .bytes(&fade_out.to_be_bytes());
                    pkts.push(w.packet(self.ids.play_cb_title_times));
                }
                if let Some(sub) = subtitle {
                    pkts.push(Packet::new(
                        self.ids.play_cb_title_subtitle,
                        sub.encode(self.player.protocol),
                    ));
                }
                if let Some(t) = title {
                    pkts.push(Packet::new(
                        self.ids.play_cb_title_text,
                        t.encode(self.player.protocol),
                    ));
                }
                self.send_or_queue_effects(pkts).await?;
                Ok(Flow::Continue)
            }
            Control::TitleClear => {
                let mut w = Writer::new();
                w.bool(true);
                let pkt = w.packet(self.ids.play_cb_title_clear);
                self.send_or_queue_effects(vec![pkt]).await?;
                Ok(Flow::Continue)
            }
            Control::ActionBar(text) => {
                let pkt = Packet::new(
                    self.ids.play_cb_action_bar,
                    text.encode(self.player.protocol),
                );
                self.send_or_queue_effects(vec![pkt]).await?;
                Ok(Flow::Continue)
            }
            Control::Sound {
                sound,
                category,
                volume,
                pitch,
            } => {
                if self.state == State::Play {
                    let seed = rand::random::<i64>();
                    let mut w = Writer::new();
                    w.varint(0)
                        .string(&sound)
                        .bool(false)
                        .varint(category.wire_id(self.player.protocol))
                        .varint(self.entity_map.client)
                        .bytes(&volume.to_be_bytes())
                        .bytes(&pitch.to_be_bytes())
                        .bytes(&seed.to_be_bytes());
                    self.send_client(&w.packet(self.ids.play_cb_entity_sound))
                        .await?;
                }
                Ok(Flow::Continue)
            }
            Control::StopSound { sound, category } => {
                if self.state == State::Play {
                    let flags = match (&category, &sound) {
                        (None, None) => 0u8,
                        (Some(_), None) => 1u8,
                        (None, Some(_)) => 2u8,
                        (Some(_), Some(_)) => 3u8,
                    };
                    let mut w = Writer::new();
                    w.bytes(&[flags]);
                    if let Some(cat) = category {
                        w.varint(cat.wire_id(self.player.protocol));
                    }
                    if let Some(snd) = sound {
                        w.string(&snd);
                    }
                    self.send_client(&w.packet(self.ids.play_cb_stop_sound))
                        .await?;
                }
                Ok(Flow::Continue)
            }
            Control::GuiOpen {
                seq,
                plugin,
                id,
                title,
                rows,
                items,
            } => {
                if self.state != State::Play {
                    self.clear_proxy_open_gui(seq);
                    return Ok(Flow::Continue);
                }
                if let Some(wid) = self.backend_window.take() {
                    self.anticheat.on_cb_container_close(wid);
                    let pkt = gui::encode_sb_container_close(&self.ids, self.player.protocol, wid);
                    self.send_backend(&pkt).await?;
                }
                let prev = self.open_menu.take();
                let mut menu = gui::OpenMenu::new(seq, plugin.clone(), id.clone(), rows, items);
                let content_pkt = menu.next_content_packet(&self.ids, self.player.protocol);
                self.open_menu = Some(menu);
                if let Some(old) = prev
                    && (old.plugin != plugin || old.id != id)
                {
                    self.proxy.notify_plugin_to(
                        &old.plugin,
                        &Event::GuiClose {
                            player: self.player_json(),
                            id: old.id,
                            reason: "replaced".to_string(),
                        },
                    );
                }
                let open_pkt =
                    gui::encode_open_screen(&self.ids, self.player.protocol, rows, &title);
                self.send_client(&open_pkt).await?;
                if let Ok(pkt) = content_pkt {
                    self.send_client(&pkt).await?;
                }
                Ok(Flow::Continue)
            }
            Control::GuiSet { seq, updates } => {
                if self.state == State::Play {
                    let pkt = if let Some(menu) = self.open_menu.as_mut()
                        && menu.seq == seq
                    {
                        menu.apply_updates(updates);
                        menu.next_content_packet(&self.ids, self.player.protocol)
                            .ok()
                    } else {
                        None
                    };
                    if let Some(pkt) = pkt {
                        self.send_client(&pkt).await?;
                    }
                }
                Ok(Flow::Continue)
            }
            Control::GuiClose { seq } => {
                if self.state == State::Play
                    && self.open_menu.as_ref().is_some_and(|m| m.seq == seq)
                {
                    self.open_menu = None;
                    let pkt = gui::encode_cb_container_close(
                        &self.ids,
                        self.player.protocol,
                        gui::PROXY_WINDOW_ID,
                    );
                    self.send_client(&pkt).await?;
                }
                Ok(Flow::Continue)
            }
            Control::NpcChanged(npc) => {
                if npc::entity_data(self.player.protocol).is_some() {
                    if self.is_npc_visible(&npc) {
                        self.upsert_spawned_npc(npc).await?;
                    } else {
                        let key = (npc.plugin.clone(), npc.id.clone());
                        if let Some(old) = self.spawned_npcs.remove(&key)
                            && self.state == State::Play
                        {
                            for pkt in npc::despawn_packets(&old.npc, self.player.protocol) {
                                self.send_client(&pkt).await?;
                            }
                        }
                    }
                }
                Ok(Flow::Continue)
            }
            Control::NpcRemoved { plugin, id } => {
                if npc::entity_data(self.player.protocol).is_some()
                    && let Some(old) = self.spawned_npcs.remove(&(plugin, id))
                    && self.state == State::Play
                {
                    for pkt in npc::despawn_packets(&old.npc, self.player.protocol) {
                        self.send_client(&pkt).await?;
                    }
                }
                Ok(Flow::Continue)
            }
            Control::RefreshCommands => {
                if self.state == State::Play
                    && !self.awaiting_login
                    && let Some(raw) = &self.last_backend_commands
                {
                    let cmds = self.proxy_commands();
                    let data = commands::inject_commands(raw, &cmds).unwrap_or_else(|| raw.clone());
                    self.send_client(&Packet::new(self.ids.play_cb_commands, data))
                        .await?;
                }
                Ok(Flow::Continue)
            }
            Control::Transfer { host, port } => match self.state {
                State::Play => {
                    if let Some(id) = self.ids.play_cb_transfer {
                        let mut w = Writer::new();
                        w.string(&host).varint(port as i32);
                        let _ = self.send_client(&w.packet(id)).await;
                        self.client.flush(Duration::from_millis(500)).await;
                    }
                    self.proxy.metrics.disconnect("transfer");
                    Ok(Flow::Stop)
                }
                State::Config => {
                    if let Some(id) = self.ids.cfg_cb_transfer {
                        let mut w = Writer::new();
                        w.string(&host).varint(port as i32);
                        let _ = self.send_client(&w.packet(id)).await;
                        self.client.flush(Duration::from_millis(500)).await;
                    }
                    self.proxy.metrics.disconnect("transfer");
                    Ok(Flow::Stop)
                }
                State::Switching => {
                    self.pending_transfer = Some((host, port));
                    Ok(Flow::Continue)
                }
            },
            Control::Restart => {
                if self.state == State::Play
                    && self.player.protocol >= p::V1_20_5
                    && let server = self.current()
                    && !server.is_empty()
                    && let (Some(cookie_id), Some(transfer_id)) =
                        (self.ids.play_cb_store_cookie, self.ids.play_cb_transfer)
                {
                    let expires = now_unix_ms().saturating_add(RESUME_COOKIE_TTL_MS);
                    let payload = encode_resume_cookie(
                        &self.proxy.resume_key,
                        &server,
                        self.player.profile.uuid,
                        expires,
                    );
                    let mut cw = Writer::new();
                    cw.string(RESUME_COOKIE_KEY).byte_array(&payload);
                    let _ = self.send_client(&cw.packet(cookie_id)).await;

                    let (host, port) =
                        resolve_transfer_target(&self.host, self.port, &self.proxy.cfg().bind);
                    let mut tw = Writer::new();
                    tw.string(&host).varint(port as i32);
                    let _ = self.send_client(&tw.packet(transfer_id)).await;
                    self.client.flush(Duration::from_millis(500)).await;
                    self.proxy.metrics.disconnect("restart");
                    Ok(Flow::Stop)
                } else {
                    self.disconnect_with_reason(&messages::restarting(), "restart")
                        .await?;
                    Ok(Flow::Stop)
                }
            }
            #[cfg(test)]
            Control::InspectAcWorld(f) => {
                f(&self.ac_world);
                Ok(Flow::Continue)
            }
            Control::AntiCheatReset { check } => {
                self.anticheat.reset_vl(check.as_deref());
                let mut snap = self.ac_snapshot.lock().unwrap();
                snap.sync_vls(self.anticheat.all_vls_with_decay());
                if check.is_none() {
                    snap.recent_flags.clear();
                }
                Ok(Flow::Continue)
            }
            Control::AntiCheatExempt { until, check } => {
                self.anticheat.set_exempt(check.as_deref(), until);
                self.ac_snapshot
                    .lock()
                    .unwrap()
                    .set_exempt(check.as_deref(), until);
                Ok(Flow::Continue)
            }
            Control::VanishChanged {
                uuid,
                vanished,
                profile,
            } => {
                if self.state == State::Play
                    && self.proxy.vanish_enabled()
                    && self.in_limbo.is_none()
                    && uuid != self.player.profile.uuid
                    && !self.can_see_vanished()
                {
                    if vanished {
                        let was_backend_tab = self.view.has_backend_tab(uuid);
                        for pkt in self.view.hide_player_tab(uuid) {
                            self.leftovers
                                .observe(&self.ids, self.player.protocol, &pkt);
                            self.send_client(&pkt).await?;
                        }
                        for pkt in
                            self.vanish_view
                                .on_player_vanished(uuid, &profile, was_backend_tab)
                        {
                            if let Some(t) = &self.play {
                                self.world.observe(
                                    t.pp,
                                    self.player.protocol,
                                    self.entity_map.client,
                                    &pkt,
                                );
                            }
                            self.send_client(&pkt).await?;
                        }
                    } else {
                        let same_server =
                            !profile.server.is_empty() && profile.server == self.current_str();
                        let look = self.proxy.looks.get(uuid);
                        let replay = self.vanish_view.on_player_unvanished(
                            uuid,
                            &profile,
                            same_server,
                            look.as_ref(),
                        );
                        if let Some(tab_pkt) = replay.tab_packet {
                            self.leftovers
                                .observe(&self.ids, self.player.protocol, &tab_pkt);
                            self.view.note_backend_tab_added(uuid);
                            self.send_client(&tab_pkt).await?;
                        }
                        if let Some(look) = look {
                            for pkt in self.view.look_changed(uuid, &look) {
                                self.send_client(&pkt).await?;
                            }
                        }
                        for pkt in replay.entity_packets {
                            if let Some(t) = &self.play {
                                self.world.observe(
                                    t.pp,
                                    self.player.protocol,
                                    self.entity_map.client,
                                    &pkt,
                                );
                            }
                            self.send_client(&pkt).await?;
                        }
                    }
                }
                Ok(Flow::Continue)
            }
            Control::VanishPlayerLeft(uuid) => {
                self.vanish_view.on_vanished_player_left(uuid);
                Ok(Flow::Continue)
            }
        }
    }

    fn clear_proxy_open_gui(&self, seq: u64) {
        let mut players = self.proxy.players.lock().unwrap();
        if let Some(entry) = players.get_mut(&self.player.profile.uuid)
            && entry.open_gui.as_ref().is_some_and(|g| g.seq == seq)
        {
            entry.open_gui = None;
        }
    }

    /// Forgets open windows when the player changes servers. `client_in_play` is true when the
    /// client stays in the play state (a seamless switch), so screens are not closed for it:
    /// close them, or the client keeps a window nobody handles any more.
    async fn clear_gui_on_switch(&mut self, client_in_play: bool) -> Result<()> {
        let backend_window = self.backend_window.take();
        if let Some(wid) = backend_window {
            self.anticheat.on_cb_container_close(wid);
        }
        if client_in_play {
            let proxy_open = self.open_menu.is_some().then_some(gui::PROXY_WINDOW_ID);
            for wid in [proxy_open, backend_window].into_iter().flatten() {
                let pkt = gui::encode_cb_container_close(&self.ids, self.player.protocol, wid);
                self.send_client(&pkt).await?;
            }
        }
        if let Some(menu) = self.open_menu.take() {
            self.clear_proxy_open_gui(menu.seq);
            self.proxy.notify_plugin_to(
                &menu.plugin,
                &Event::GuiClose {
                    player: self.player_json(),
                    id: menu.id,
                    reason: "switch".to_string(),
                },
            );
        }
        Ok(())
    }

    fn handle_player_gui_close(&mut self) {
        if let Some(menu) = self.open_menu.take() {
            self.clear_proxy_open_gui(menu.seq);
            self.proxy.notify_plugin_to(
                &menu.plugin,
                &Event::GuiClose {
                    player: self.player_json(),
                    id: menu.id,
                    reason: "player".to_string(),
                },
            );
        }
    }

    async fn handle_gui_click(&mut self, click: gui::ParsedClick) -> Result<()> {
        let Some(menu) = self.open_menu.as_mut() else {
            // A proxy window the client still shows but no plugin owns: close it.
            let pkt = gui::encode_cb_container_close(
                &self.ids,
                self.player.protocol,
                gui::PROXY_WINDOW_ID,
            );
            return self.send_client(&pkt).await;
        };
        let rows = menu.rows;
        let max_slots = i16::from(rows) * 9;
        let plugin = menu.plugin.clone();
        let id = menu.id.clone();
        let content_pkt = menu
            .next_content_packet(&self.ids, self.player.protocol)
            .ok();

        let click_event = if click.slot >= 0 && click.slot < max_slots && click.mode != 5 {
            gui::map_click(click.mode, click.button).map(|(name, key)| Event::GuiClick {
                player: self.player_json(),
                id,
                slot: i32::from(click.slot),
                click: name.to_string(),
                key,
            })
        } else {
            None
        };

        let needs_resync = self.backend_window.is_none()
            && gui::click_may_touch_player_inventory(rows, click.slot, click.mode);

        if let Some(ev) = click_event {
            self.proxy.notify_plugin_to(&plugin, &ev);
        }

        if let Some(pkt) = content_pkt {
            self.send_client(&pkt).await?;
        }
        if needs_resync {
            let resync = gui::encode_backend_resync_click(&self.ids, self.player.protocol);
            self.send_backend(&resync).await?;
        }
        Ok(())
    }

    /// Sends title / action bar packets now in play, or keeps them for when the player
    /// gets there (a plugin often sends them from `connected`, before the client is in play).
    async fn send_or_queue_effects(&mut self, pkts: Vec<Packet>) -> Result<()> {
        if self.state == State::Play && !self.awaiting_login {
            for pkt in &pkts {
                self.send_client(pkt).await?;
            }
        } else {
            let effects = &mut self.pending_effects;
            effects.extend(pkts);
            let excess = effects.len().saturating_sub(MAX_PENDING_EFFECTS);
            effects.drain(..excess);
        }
        Ok(())
    }

    async fn flush_pending_hud(&mut self) -> Result<()> {
        let pending = std::mem::take(&mut self.pending_hud);
        if let Some((h, f)) = pending.header_footer {
            for pkt in self.view.set_header_footer(h, f) {
                self.send_client(&pkt).await?;
            }
        }
        let hide_vanished = self.proxy.vanish.has_online_vanished() && !self.can_see_vanished();
        let me = self.player.profile.uuid;
        if let Some(mut entries) = pending.global {
            if hide_vanished {
                entries.retain(|e| e.uuid == me || !self.proxy.vanish.is_online_vanished(e.uuid));
            }
            for pkt in self.view.set_global(&entries) {
                self.send_client(&pkt).await?;
            }
        }
        for (uuid, look) in pending.looks {
            if hide_vanished && uuid != me && self.proxy.vanish.is_online_vanished(uuid) {
                continue;
            }
            for pkt in self.view.look_changed(uuid, &look) {
                self.send_client(&pkt).await?;
            }
        }
        for (key, bar) in pending.bars {
            for pkt in self.view.set_bar(&key, bar) {
                self.send_client(&pkt).await?;
            }
        }
        if let Some(sb) = pending.sidebar {
            for pkt in self.view.set_sidebar(sb) {
                self.send_client(&pkt).await?;
            }
        }
        Ok(())
    }

    // ---------------------------------------------------------------- client -> backend

    fn anticheat_active_with_cfg(&self, cfg: &Config) -> bool {
        if !self.proxy.feature_enabled(Feature::AntiCheat)
            || !cfg.anticheat.enabled
            || self.in_limbo.is_some()
        {
            return false;
        }
        if cfg.anticheat.ignore_bedrock && self.player.floodgate.is_some() {
            return false;
        }
        let bypass = &cfg.anticheat.bypass_permission;
        if !bypass.is_empty() {
            let server = self.current_str();
            let key_hash = hash_bypass_key(bypass, server);
            let perm_epoch = self.proxy.perm_epoch();
            let now = Instant::now();
            if let Some(cached) = self.ac_bypass_cache.get()
                && cached.perm_epoch == perm_epoch
                && cached.key_hash == key_hash
                && now.saturating_duration_since(cached.checked_at) < AC_BYPASS_CACHE_TTL
            {
                return !cached.bypassed;
            }
            let server_opt = (!server.is_empty()).then_some(server);
            let bypassed = self
                .proxy
                .perms
                .check(self.player.profile.uuid, bypass, server_opt)
                .or(false);
            self.ac_bypass_cache.set(Some(AcBypassCache {
                bypassed,
                checked_at: now,
                perm_epoch,
                key_hash,
            }));
            if bypassed {
                return false;
            }
        }
        true
    }

    async fn read_client_until(
        &mut self,
        deadline: tokio::time::Instant,
        timeout_msg: &'static str,
        closed_msg: &'static str,
    ) -> Result<RawPacket> {
        tokio::time::timeout_at(deadline, async {
            loop {
                let ev = tokio::select! {
                    ev = read_packet_event(&mut self.client_reader) => ev,
                    res = self.client.flush_ready(), if self.client.has_pending() => {
                        res.context("client write failed during limbo configuration")?;
                        continue;
                    }
                };
                match ev {
                    ReadEvent::Packet(raw) => return Ok(raw),
                    ReadEvent::Closed(_) => bail!("{closed_msg}"),
                }
            }
        })
        .await
        .context(timeout_msg)?
    }

    #[inline]
    fn with_cached_cfg<R>(&self, f: impl FnOnce(&Config) -> R) -> R {
        let epoch = self.proxy.cfg_epoch();
        let mut cache = self.cfg_cache.borrow_mut();
        if cache.0 != epoch {
            cache.1 = self.proxy.cfg();
            cache.0 = epoch;
        }
        f(&cache.1)
    }

    #[inline]
    fn anticheat_active(&self) -> bool {
        if !self.proxy.anticheat_enabled_fast() || self.in_limbo.is_some() {
            return false;
        }
        self.with_cached_cfg(|cfg| self.anticheat_active_with_cfg(cfg))
    }

    #[inline]
    fn ac_world_tracking_active(&self) -> bool {
        if !self.proxy.ac_world_tracking_fast()
            || !self.ac_world.is_supported()
            || self.in_limbo.is_some()
        {
            return false;
        }
        self.with_cached_cfg(|cfg| {
            cfg.anticheat.world_tracking && self.anticheat_active_with_cfg(cfg)
        })
    }

    async fn handle_anticheat_violation(
        &mut self,
        v: anticheat::Violation,
        drop_without_setback: bool,
    ) -> Result<AntiCheatAction> {
        if v.exempt {
            return Ok(AntiCheatAction::Allow);
        }
        let cfg = self.proxy.cfg();
        let now = Instant::now();
        let server = self.current();

        // Re-verify bypass permission fresh before acting on a violation so a player
        // who was just granted bypass permission (e.g. via external DB sync or API)
        // is never flagged or kicked during the 5s cache window.
        let bypass = &cfg.anticheat.bypass_permission;
        if !bypass.is_empty() {
            let server_opt = (!server.is_empty()).then_some(server.as_str());
            let bypassed = self
                .proxy
                .perms
                .check(self.player.profile.uuid, bypass, server_opt)
                .or(false);
            self.ac_bypass_cache.set(Some(AcBypassCache {
                bypassed,
                checked_at: now,
                perm_epoch: self.proxy.perm_epoch(),
                key_hash: hash_bypass_key(bypass, &server),
            }));
            if bypassed {
                self.anticheat.rollback_violation(&v);
                self.anticheat.reset_vl(Some(v.check));
                self.ac_snapshot
                    .lock()
                    .unwrap()
                    .sync_vls(self.anticheat.all_vls_with_decay());
                return Ok(AntiCheatAction::Allow);
            }
        }

        // Dispatch plugin event asynchronously on dedicated plugin threads; a plugin returning
        // {"cancel": true} rolls back VL, setback, and punishment state and suppresses alerts &
        // punishments.
        let plugin_resp = self
            .proxy
            .dispatch_plugin(&Event::AnticheatFlag {
                player: self.player_json(),
                check: v.check.to_string(),
                vl: v.vl,
                detail: v.detail.clone(),
                server: server.clone(),
            })
            .await;
        if plugin_resp
            .cancel
            .as_ref()
            .is_some_and(|c| c.is_cancelled())
        {
            self.anticheat.rollback_violation(&v);
            return Ok(AntiCheatAction::Allow);
        }

        let ping_raw = self.ping.load(Ordering::Relaxed);
        let ping_ms = (ping_raw != u32::MAX).then_some(ping_raw);
        let brand = self
            .brand
            .as_deref()
            .and_then(anticheat::staff::parse_client_brand);

        self.proxy.metrics.anticheat_flag(v.check);
        {
            let mut snap = self.ac_snapshot.lock().unwrap();
            snap.sync_vls(self.anticheat.all_vls_with_decay());
            snap.push_flag(v.check, v.vl, v.detail.clone(), now);
            if brand.is_some() {
                snap.brand = brand.clone();
            }
        }

        self.proxy.log_anticheat(anticheat::AcLogEntry::now(
            self.player.profile.uuid,
            self.player.profile.name.clone(),
            server.clone(),
            v.check,
            v.vl,
            v.detail.clone(),
            ping_ms,
        ));

        tracing::warn!(
            "[AC] {} flagged {} (VL {}) on {}: {}",
            self.player.profile.name,
            v.check,
            v.vl,
            server,
            v.detail
        );

        if v.should_alert {
            let cooldown = Duration::from_millis(cfg.anticheat.alert_cooldown_ms);
            if let Some(count) = self.ac_alerts.record(v.check, cooldown, now) {
                let alert = anticheat::staff::build_alert_text(
                    &cfg.anticheat.alert_format,
                    &anticheat::staff::AlertContext {
                        player: &self.player.profile.name,
                        check: v.check,
                        vl: v.vl,
                        detail: &v.detail,
                        server: &server,
                        ping_ms,
                        protocol: self.player.protocol,
                        brand: brand.as_deref(),
                        bedrock: self.player.floodgate.is_some(),
                        count,
                    },
                );
                self.proxy
                    .alert_anticheat(&cfg.anticheat.alert_permission, alert);
            }
        }

        match v.action {
            anticheat::ViolationAction::Kick => {
                self.proxy.metrics.anticheat_punishment(v.check);
                let reason = messages::legacy(&cfg.anticheat.kick_reason(v.check));
                self.disconnect_with_reason(&reason, "anticheat_kick")
                    .await?;
                return Ok(AntiCheatAction::Disconnect);
            }
            anticheat::ViolationAction::Commands => {
                self.proxy.metrics.anticheat_punishment(v.check);
                for template in &cfg.anticheat.punish_commands {
                    let cmd = anticheat::staff::format_punish_command(
                        template,
                        &self.player.profile.name,
                        self.player.profile.uuid,
                        v.check,
                        v.vl,
                        &server,
                    );
                    if !cmd.is_empty() {
                        self.proxy.enqueue_console_command(cmd);
                    }
                }
            }
            anticheat::ViolationAction::None => {}
        }

        if let Some(sb) = v.setback {
            let pkt = anticheat::encode_cb_position(
                self.ids.play_cb_position,
                self.player.protocol,
                sb.x,
                sb.y,
                sb.z,
                sb.yaw,
                sb.pitch,
                sb.teleport_id,
            );
            self.send_client(&pkt).await?;
            return Ok(AntiCheatAction::Drop);
        }
        if let Some(vsb) = v.vehicle_setback {
            let pkt = anticheat::encode_cb_vehicle_move(
                self.ids.play_cb_vehicle_move,
                vsb.x,
                vsb.y,
                vsb.z,
                vsb.yaw,
                vsb.pitch,
            );
            self.send_client(&pkt).await?;
            return Ok(AntiCheatAction::Drop);
        }
        if drop_without_setback {
            return Ok(AntiCheatAction::Drop);
        }
        Ok(AntiCheatAction::Allow)
    }

    async fn check_client_anticheat(&mut self, p: &Packet) -> Result<AntiCheatAction> {
        let ids = self.ids;
        let now = Instant::now();
        if p.id == ids.play_sb_pong {
            if let Some(tx_id) = anticheat::parse_sb_pong(&p.data)
                && anticheat::latency::is_proxy_transaction_id(tx_id)
            {
                let cfg = self.proxy.cfg();
                if let Some(v) = self
                    .anticheat
                    .on_transaction_pong(&cfg.anticheat, tx_id, now)
                {
                    return self.handle_anticheat_violation(v, true).await;
                }
                return Ok(AntiCheatAction::Drop);
            }
            return Ok(AntiCheatAction::Allow);
        }
        if p.id == ids.play_sb_vehicle_move {
            if let Some(vm) = anticheat::parse_sb_vehicle_move(&p.data, self.player.protocol) {
                let track_world = self.ac_world_tracking_active();
                if track_world && vm.x.is_finite() && vm.z.is_finite() {
                    self.ac_world.on_player_pos(vm.x, vm.z);
                }
                let env = if track_world && vm.x.is_finite() && vm.y.is_finite() && vm.z.is_finite()
                {
                    anticheat::MoveEnv::sample_vehicle(
                        &self.ac_world,
                        self.anticheat.last_vehicle_pos(),
                        (vm.x, vm.y, vm.z),
                    )
                } else {
                    anticheat::MoveEnv::unknown()
                };
                let cfg = self.proxy.cfg();
                if let Some(v) = self.anticheat.check_vehicle_move(
                    &cfg.anticheat,
                    vm,
                    &env,
                    self.player.protocol,
                    now,
                ) {
                    let drop_bad = v.check == "bad_packets";
                    return self.handle_anticheat_violation(v, drop_bad).await;
                }
            }
            return Ok(AntiCheatAction::Allow);
        }
        if p.id == ids.play_sb_use_item {
            let hand = anticheat::parse_sb_use_item_hand(&p.data).unwrap_or(0);
            self.anticheat.on_use_item(hand, now);
            return Ok(AntiCheatAction::Allow);
        }
        if p.id == ids.play_sb_teleport_confirm {
            let tid = anticheat::parse_sb_teleport_confirm(&p.data);
            let cfg = self.proxy.cfg();
            match self
                .anticheat
                .on_teleport_confirm_checked(&cfg.anticheat, tid, now)
            {
                anticheat::TeleportConfirmResult::AbsorbSetback => {
                    return Ok(AntiCheatAction::Drop);
                }
                anticheat::TeleportConfirmResult::AcceptBackend => {
                    return Ok(AntiCheatAction::Allow);
                }
                anticheat::TeleportConfirmResult::Unknown(v) => {
                    if let Some(v) = v {
                        return self.handle_anticheat_violation(v, true).await;
                    }
                    return Ok(AntiCheatAction::Drop);
                }
            }
        }
        if Some(p.id) == ids.play_sb_held_item_slot {
            if let Some(slot) = anticheat::packets::parse_sb_held_item_slot(&p.data) {
                let cfg = self.proxy.cfg();
                if let Some((v, drop)) =
                    self.anticheat
                        .check_held_item_slot(&cfg.anticheat, slot, now)
                {
                    return self.handle_anticheat_violation(v, drop).await;
                }
            }
            return Ok(AntiCheatAction::Allow);
        }
        if p.id == ids.play_sb_entity_action {
            if let Some(mut action) = anticheat::packets::parse_sb_entity_action(&p.data) {
                action.entity_id = self.entity_map.map(action.entity_id);
                let cfg = self.proxy.cfg();
                if let Some((v, drop)) = self.anticheat.check_entity_action(
                    &cfg.anticheat,
                    action,
                    self.player.protocol,
                    now,
                ) {
                    let act = self.handle_anticheat_violation(v, drop).await?;
                    if !matches!(act, AntiCheatAction::Allow) {
                        return Ok(act);
                    }
                }
            }
            if let Some(sneaking) =
                anticheat::parse_sb_entity_action_sneak(&p.data, self.player.protocol)
            {
                self.anticheat.on_sneak(sneaking);
            }
            return Ok(AntiCheatAction::Allow);
        }
        if p.id == ids.play_sb_container_click {
            if let Ok(click) = gui::parse_sb_click(&p.data, self.player.protocol) {
                if click.window_id == 0 {
                    self.anticheat.on_inventory_bulk_change();
                }
                let cfg = self.proxy.cfg();
                if let Some(v) = self
                    .anticheat
                    .check_container_click(&cfg.anticheat, click, now)
                {
                    return self.handle_anticheat_violation(v, false).await;
                }
            }
            return Ok(AntiCheatAction::Allow);
        }
        if p.id == ids.play_sb_container_close {
            if let Some(wid) = anticheat::packets::parse_window_close(&p.data, self.player.protocol)
            {
                self.anticheat.on_sb_container_close(wid);
            }
            return Ok(AntiCheatAction::Allow);
        }
        if p.id == ids.play_sb_interact {
            if let Some(pkt) = anticheat::packets::parse_sb_interact(&p.data, self.player.protocol)
            {
                let eid = self.entity_map.map(pkt.entity_id);
                let cfg = self.proxy.cfg();
                if let Some((v, drop)) =
                    self.anticheat
                        .check_interact(&cfg.anticheat, eid, pkt.is_attack, now)
                {
                    return self.handle_anticheat_violation(v, drop).await;
                }
                if pkt.is_attack {
                    let ping_ms = match self.ping.load(Ordering::Relaxed) {
                        u32::MAX => 100,
                        ms => ms,
                    };
                    if let Some(v) = self.anticheat.check_attack_with_swing(
                        &cfg.anticheat,
                        eid,
                        ping_ms,
                        ids.play_sb_swing.is_some(),
                        now,
                    ) {
                        return self.handle_anticheat_violation(v, true).await;
                    }
                    if let Some(v) = self.anticheat.on_aim_attack(&cfg.anticheat, now) {
                        return self.handle_anticheat_violation(v, false).await;
                    }
                }
            }
            return Ok(AntiCheatAction::Allow);
        }
        if Some(p.id) == ids.play_sb_attack {
            if let Some(raw_eid) = anticheat::parse_sb_attack(&p.data) {
                let eid = self.entity_map.map(raw_eid);
                let cfg = self.proxy.cfg();
                if let Some((v, drop)) =
                    self.anticheat
                        .check_interact(&cfg.anticheat, eid, true, now)
                {
                    return self.handle_anticheat_violation(v, drop).await;
                }
                let ping_ms = match self.ping.load(Ordering::Relaxed) {
                    u32::MAX => 100,
                    ms => ms,
                };
                if let Some(v) = self.anticheat.check_attack_with_swing(
                    &cfg.anticheat,
                    eid,
                    ping_ms,
                    ids.play_sb_swing.is_some(),
                    now,
                ) {
                    return self.handle_anticheat_violation(v, true).await;
                }
                if let Some(v) = self.anticheat.on_aim_attack(&cfg.anticheat, now) {
                    return self.handle_anticheat_violation(v, false).await;
                }
            }
            return Ok(AntiCheatAction::Allow);
        }
        if Some(p.id) == ids.play_sb_swing {
            let cfg = self.proxy.cfg();
            if let Some(v) = self.anticheat.on_swing(&cfg.anticheat, now) {
                return self.handle_anticheat_violation(v, false).await;
            }
            return Ok(AntiCheatAction::Allow);
        }
        if p.id == ids.play_sb_player_action {
            if let Some(act) = anticheat::interact::parse_sb_player_action(&p.data) {
                self.anticheat
                    .on_player_action_for_protocol(act.status, self.player.protocol);
                let cfg = self.proxy.cfg();
                let ping_ms = match self.ping.load(Ordering::Relaxed) {
                    u32::MAX => 100,
                    ms => ms,
                };
                let world = self.ac_world_tracking_active().then_some(&self.ac_world);
                if let Some((v, drop)) = self.anticheat.check_player_action_for_protocol(
                    &cfg.anticheat,
                    act,
                    self.player.protocol,
                    world,
                    ping_ms,
                    now,
                ) {
                    return self.handle_anticheat_violation(v, drop).await;
                }
            } else if let Ok(raw_status) = p.reader().varint() {
                self.anticheat
                    .on_player_action_for_protocol(raw_status, self.player.protocol);
            }
            return Ok(AntiCheatAction::Allow);
        }
        if p.id == ids.play_sb_use_item_on {
            if let Some(use_on) = anticheat::interact::parse_sb_use_item_on(&p.data) {
                let cfg = self.proxy.cfg();
                let world = self.ac_world_tracking_active().then_some(&self.ac_world);
                if let Some((v, drop)) =
                    self.anticheat
                        .check_use_item_on(&cfg.anticheat, use_on, world, now)
                {
                    return self.handle_anticheat_violation(v, drop).await;
                }
            }
            return Ok(AntiCheatAction::Allow);
        }
        if Some(p.id) == ids.play_sb_player_input {
            if let Some(sneaking) = anticheat::parse_sb_player_input_sneak(&p.data) {
                self.anticheat.on_sneak(sneaking);
            }
            return Ok(AntiCheatAction::Allow);
        }
        let mv = if p.id == ids.play_sb_move_pos {
            anticheat::parse_move_pos(&p.data, self.player.protocol)
        } else if p.id == ids.play_sb_move_pos_rot {
            anticheat::parse_move_pos_rot(&p.data, self.player.protocol)
        } else if p.id == ids.play_sb_move_rot {
            anticheat::parse_move_rot(&p.data, self.player.protocol)
        } else if p.id == ids.play_sb_move_ground {
            anticheat::parse_move_ground(&p.data, self.player.protocol)
        } else {
            return Ok(AntiCheatAction::Allow);
        };
        let Some(mv) = mv else {
            return Ok(AntiCheatAction::Allow);
        };
        let cfg = self.proxy.cfg();
        if let Some(tx_id) = self.anticheat.maybe_clock_ping(&cfg.anticheat, now) {
            let ping = anticheat::encode_cb_ping(self.ids.play_cb_ping, tx_id);
            self.send_client(&ping).await?;
        }
        let track_world = self.ac_world_tracking_active();
        if let Some((x, _, z)) = mv.pos
            && track_world
        {
            self.ac_world.on_player_pos(x, z);
        }
        self.anticheat.on_move_rotation(mv.rot);
        let env = if track_world {
            let old_pos = self.anticheat.last_pos();
            if let Some(new_pos) = mv.pos.or(old_pos) {
                anticheat::MoveEnv::sample(
                    &self.ac_world,
                    old_pos,
                    new_pos,
                    self.anticheat.player_height(),
                )
            } else {
                anticheat::MoveEnv::unknown()
            }
        } else {
            anticheat::MoveEnv::unknown()
        };
        if let Some(v) = self.anticheat.check_move(&cfg.anticheat, mv, &env, now) {
            return self.handle_anticheat_violation(v, false).await;
        }
        if let Some((yaw, pitch)) = mv.rot
            && let Some(v) = self
                .anticheat
                .check_aim_rotation(&cfg.anticheat, yaw, pitch, now)
        {
            return self.handle_anticheat_violation(v, false).await;
        }
        Ok(AntiCheatAction::Allow)
    }

    fn observe_backend_anticheat(&mut self, p: &Packet) -> Option<i32> {
        use anticheat::latency::TransactionEvent;

        let ids = self.ids;
        let now = Instant::now();
        let track_world = self.ac_world.is_supported() && self.proxy.cfg().anticheat.world_tracking;
        if p.id == ids.play_cb_login {
            if let Ok(info) = swap::parse_login(&p.data, self.player.protocol) {
                self.anticheat.on_login(info.entity_id, info.game_mode, now);
                if track_world {
                    self.ac_world
                        .on_login(Some(&info.dimension), Some(info.view_distance));
                }
            } else if let Ok(eid) = p.reader().i32() {
                self.anticheat.on_login(eid, 0, now);
                if track_world {
                    self.ac_world.on_login(None, None);
                }
            }
        } else if p.id == ids.play_cb_respawn {
            let gm = anticheat::parse_cb_respawn_gamemode(&p.data, self.player.protocol);
            if track_world {
                let dim = swap::parse_respawn_dimension(&p.data, self.player.protocol).ok();
                self.ac_world.on_respawn(dim.as_ref());
            }
            return self
                .anticheat
                .queue_transaction(TransactionEvent::Respawn { gamemode: gm }, now);
        } else if p.id == ids.play_cb_position {
            self.anticheat.on_aim_teleport();
            if let Some(sp) = anticheat::parse_cb_position(&p.data, self.player.protocol) {
                let tid = anticheat::parse_cb_position_teleport_id(&p.data, self.player.protocol);
                if track_world && !sp.rel_x && !sp.rel_z {
                    self.ac_world.on_player_pos(sp.x, sp.z);
                }
                return self.anticheat.queue_transaction(
                    TransactionEvent::ServerPosition {
                        pos: sp,
                        teleport_id: tid,
                    },
                    now,
                );
            }
        } else if p.id == ids.play_cb_abilities {
            if let Some(allow) = anticheat::parse_cb_abilities(&p.data) {
                return self.anticheat.queue_transaction(
                    TransactionEvent::Abilities {
                        flying_allowed: allow,
                    },
                    now,
                );
            }
        } else if p.id == ids.play_cb_game_state_change {
            if let Some(gm) = anticheat::parse_cb_game_event_gamemode(&p.data) {
                return self
                    .anticheat
                    .queue_transaction(TransactionEvent::Gamemode { gamemode: gm }, now);
            }
        } else if p.id == ids.play_cb_entity_velocity
            && anticheat::parse_leading_varint(&p.data) == self.anticheat.entity_id()
            && self.anticheat.entity_id().is_some()
        {
            let ev = if let Some((_, vx, vy, vz)) =
                anticheat::parse_cb_entity_velocity(&p.data, self.player.protocol)
            {
                TransactionEvent::Velocity { vx, vy, vz }
            } else {
                TransactionEvent::VelocityUntyped
            };
            return self.anticheat.queue_transaction(ev, now);
        } else if p.id == ids.play_cb_entity_effect
            && anticheat::parse_leading_varint(&p.data) == self.anticheat.entity_id()
            && self.anticheat.entity_id().is_some()
        {
            if let Some(eff) = anticheat::parse_cb_entity_effect(&p.data, self.player.protocol) {
                return self.anticheat.queue_transaction(
                    TransactionEvent::EntityEffect {
                        effect_id: eff.effect_id,
                        amplifier: eff.amplifier,
                        duration_ticks: eff.duration_ticks,
                    },
                    now,
                );
            }
        } else if p.id == ids.play_cb_remove_entity_effect
            && anticheat::parse_leading_varint(&p.data) == self.anticheat.entity_id()
            && self.anticheat.entity_id().is_some()
        {
            if let Some((_, effect_id)) =
                anticheat::parse_cb_remove_entity_effect(&p.data, self.player.protocol)
            {
                return self
                    .anticheat
                    .queue_transaction(TransactionEvent::RemoveEntityEffect { effect_id }, now);
            }
        } else if p.id == ids.play_cb_update_attributes
            && anticheat::parse_leading_varint(&p.data) == self.anticheat.entity_id()
            && self.anticheat.entity_id().is_some()
        {
            if let Some((_, attrs)) =
                anticheat::parse_cb_update_attributes(&p.data, self.player.protocol)
                && !attrs.is_empty()
            {
                return self
                    .anticheat
                    .queue_transaction(TransactionEvent::UpdateAttributes(attrs), now);
            }
        } else if p.id == ids.play_cb_entity_metadata
            && anticheat::parse_leading_varint(&p.data) == self.anticheat.entity_id()
            && self.anticheat.entity_id().is_some()
        {
            if let Some(flags) =
                anticheat::parse_cb_entity_metadata_flags(&p.data, self.player.protocol)
            {
                return self
                    .anticheat
                    .queue_transaction(TransactionEvent::EntityMetadata(flags), now);
            }
        } else if p.id == ids.play_cb_set_passengers {
            if let Some((vehicle_id, passengers)) = anticheat::parse_cb_set_passengers(&p.data)
                && self
                    .anticheat
                    .set_passengers_involves_self(vehicle_id, &passengers)
            {
                return self.anticheat.queue_transaction(
                    TransactionEvent::SetPassengers {
                        vehicle_id,
                        passengers,
                    },
                    now,
                );
            }
        } else if Some(p.id) == ids.play_cb_explosion {
            if let Some(Some((kx, ky, kz))) =
                anticheat::parse_cb_explosion(&p.data, self.player.protocol)
                && kx.is_finite()
                && ky.is_finite()
                && kz.is_finite()
                && (kx * kx + ky * ky + kz * kz) > 1e-12
            {
                return self
                    .anticheat
                    .queue_transaction(TransactionEvent::Explosion { kx, ky, kz }, now);
            }
        } else if p.id == ids.play_cb_vehicle_move {
            if let Some((x, y, z)) = anticheat::parse_cb_vehicle_move(&p.data) {
                return self
                    .anticheat
                    .queue_transaction(TransactionEvent::VehicleServerMove { x, y, z }, now);
            }
        } else if p.id == ids.play_cb_spawn_entity {
            if let Some((eid, etype, x, y, z)) = anticheat::parse_cb_spawn_entity(&p.data) {
                self.anticheat
                    .on_entity_spawn(eid, etype, x, y, z, self.player.protocol, now);
            }
        } else if p.id == ids.play_cb_rel_entity_move || p.id == ids.play_cb_entity_move_look {
            if let Some((eid, dx, dy, dz)) =
                anticheat::parse_cb_entity_rel_move_for_protocol(&p.data, self.player.protocol)
            {
                self.anticheat.on_entity_rel_move(eid, dx, dy, dz, now);
            }
        } else if p.id == ids.play_cb_entity_teleport {
            if let Some((eid, sp)) =
                anticheat::parse_cb_entity_teleport(&p.data, self.player.protocol)
            {
                self.anticheat.on_entity_teleport(eid, sp, now);
            }
        } else if Some(p.id) == ids.play_cb_entity_position_sync {
            if let Some((eid, x, y, z)) =
                anticheat::parse_cb_entity_position_sync_for_protocol(&p.data, self.player.protocol)
            {
                self.anticheat.on_entity_position_sync(eid, x, y, z, now);
            }
        } else if p.id == ids.play_cb_entity_metadata {
            if let Some(eid) = anticheat::parse_cb_entity_metadata_id(&p.data)
                && self.anticheat.is_scalable_entity(eid)
                && let Some((_, size)) =
                    anticheat::parse_cb_entity_metadata_slime_size(&p.data, self.player.protocol)
            {
                self.anticheat.on_entity_slime_size(eid, size);
            }
        } else if p.id == ids.play_cb_remove_entities
            && let Some(eids) = anticheat::parse_cb_remove_entities(&p.data)
        {
            self.anticheat.on_entities_remove(&eids);
            if self.anticheat.remove_entities_involves_vehicle(&eids) {
                return self
                    .anticheat
                    .queue_transaction(TransactionEvent::VehicleRemoved { entity_ids: eids }, now);
            }
        } else if p.id == ids.play_cb_held_item_slot {
            if let Some(slot) =
                anticheat::packets::parse_cb_held_item_slot(&p.data, self.player.protocol)
            {
                self.anticheat.on_cb_held_item_slot(slot);
            }
        } else if p.id == ids.play_cb_container_set_slot {
            if let Some((wid, slot, item_id)) =
                anticheat::parse_cb_container_set_slot(&p.data, self.player.protocol)
            {
                self.anticheat
                    .on_cb_set_slot(wid, slot, item_id, self.player.protocol);
            }
        } else if p.id == ids.play_cb_container_content {
            if let Some(wid) =
                anticheat::parse_container_close_window_id(&p.data, self.player.protocol)
                && wid == 0
            {
                self.anticheat.on_inventory_bulk_change();
            }
        } else if p.id == ids.play_cb_update_health {
            if let Some(health) = anticheat::packets::parse_cb_update_health(&p.data) {
                self.anticheat.on_update_health(health);
            }
        } else if p.id == ids.play_cb_open_screen {
            if let Some((wid, menu_type)) = anticheat::packets::parse_cb_open_screen(&p.data) {
                self.anticheat
                    .on_open_screen(wid, menu_type, self.player.protocol);
            }
        } else if p.id == ids.play_cb_open_horse_window {
            if let Some(wid) =
                anticheat::packets::parse_cb_open_horse_window(&p.data, self.player.protocol)
            {
                self.anticheat.on_open_horse_window(wid);
            }
        } else if p.id == ids.play_cb_container_close
            && let Some(wid) = anticheat::packets::parse_window_close(&p.data, self.player.protocol)
        {
            self.anticheat.on_cb_container_close(wid);
        } else if track_world {
            if p.id == ids.play_cb_map_chunk {
                self.ac_world.on_chunk_data(&p.data);
            } else if p.id == ids.play_cb_unload_chunk {
                self.ac_world.on_unload_chunk(&p.data);
            } else if p.id == ids.play_cb_block_change {
                self.ac_world.on_block_change(&p.data);
            } else if p.id == ids.play_cb_multi_block_change {
                self.ac_world.on_multi_block_change(&p.data);
            } else if p.id == ids.play_cb_update_view_position {
                self.ac_world.on_view_position(&p.data);
            }
        }
        None
    }

    #[inline]
    fn sb_inspect_mask(&self, id: i32) -> u8 {
        if (0..256).contains(&id) {
            self.sb_inspect[id as usize]
        } else {
            0
        }
    }

    #[inline]
    fn sb_mask_needs_inspect(&self, mask: u8) -> bool {
        if mask == 0 {
            return false;
        }
        if (mask & SB_ALWAYS) != 0 {
            return true;
        }
        if (mask & SB_ANTICHEAT) != 0 && self.anticheat_active() {
            return true;
        }
        if ((mask & SB_AC_PONG) != 0 && self.anticheat.has_sent_proxy_pings())
            || ((mask & SB_AC_CONFIRM) != 0 && self.anticheat.has_pending_setbacks())
        {
            return true;
        }
        if (mask & SB_ENTITY_REWRITE) != 0 && !self.entity_map.is_identity() {
            return true;
        }
        false
    }

    #[inline]
    fn decode_raw(&mut self, raw: &RawPacket) -> Result<Packet> {
        if raw.uncompressed_payload().is_some() {
            return raw.decode();
        }
        let dec = self
            .decompress
            .get_or_insert_with(|| flate2::Decompress::new(true));
        raw.decode_with_scratch(dec, &mut self.decode_scratch)
    }

    async fn on_client(&mut self, raw: RawPacket) -> Result<Flow> {
        if self.state == State::Play {
            let mask = self.sb_inspect_mask(raw.id);
            if (mask & SB_MOVE_POS) != 0
                && !self.anticheat_active()
                && let Some(payload) = raw.uncompressed_payload()
            {
                self.record_player_move_bytes(raw.id, payload).await?;
                self.send_backend_raw_queued(raw).await?;
                return Ok(Flow::Continue);
            }
            if !self.sb_mask_needs_inspect(mask) {
                self.send_backend_raw_queued(raw).await?;
                return Ok(Flow::Continue);
            }
        }
        let p = match self.decode_raw(&raw) {
            Ok(p) => p,
            Err(e) => {
                tracing::debug!(
                    "{} client packet decode error: {e:#}",
                    self.player.profile.name
                );
                self.proxy.metrics.disconnect("client_protocol_error");
                return Ok(Flow::Stop);
            }
        };
        let ids = self.ids;
        match self.state {
            State::Config => {
                if p.id == ids.cfg_sb_client_info {
                    self.client_info = Some(p.data.clone());
                } else if p.id == ids.cfg_sb_plugin {
                    let mut r = p.reader();
                    if let Ok(channel) = r.string(32767) {
                        if channel == "minecraft:brand" {
                            if let Some(parsed) = anticheat::staff::parse_client_brand(&p.data) {
                                self.ac_snapshot.lock().unwrap().brand = Some(parsed);
                            }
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
                    self.config_deadline = None;
                    self.failed_config_backends.clear();
                    self.has_been_in_play = true;
                    self.client_registries =
                        Some(std::mem::take(&mut self.config_hash).finalize().into());
                    self.in_play.store(true, Ordering::Release);
                    self.proxy.mark_global_dirty();
                    self.proxy.mark_hud_dirty();
                    for pkt in self.view.after_switch(true) {
                        self.send_client(&pkt).await?;
                    }
                    self.flush_pending_hud().await?;
                    let looks = self.visible_looks();
                    for pkt in self.view.set_all_looks(&looks) {
                        self.send_client(&pkt).await?;
                    }
                }
            }
            State::Play => {
                if p.id == ids.play_sb_container_click {
                    if let Ok(click) = gui::parse_sb_click(&p.data, self.player.protocol) {
                        if click.window_id == gui::PROXY_WINDOW_ID {
                            self.handle_gui_click(click).await?;
                            return Ok(Flow::Continue);
                        }
                    } else if let Ok(wid) =
                        gui::read_window_id(&mut p.reader(), self.player.protocol)
                        && wid == gui::PROXY_WINDOW_ID
                    {
                        return Ok(Flow::Continue);
                    }
                } else if p.id == ids.play_sb_container_close
                    && let Ok(wid) = gui::read_window_id(&mut p.reader(), self.player.protocol)
                {
                    if wid == gui::PROXY_WINDOW_ID {
                        self.handle_player_gui_close();
                        return Ok(Flow::Continue);
                    }
                    self.backend_window = None;
                }
                if npc::entity_data(self.player.protocol).is_some()
                    && (p.id == ids.play_sb_interact || Some(p.id) == ids.play_sb_attack)
                    && self.handle_npc_interact(&p).await?
                {
                    return Ok(Flow::Continue);
                }
                if !self.awaiting_login && self.anticheat_active() {
                    match self.check_client_anticheat(&p).await? {
                        AntiCheatAction::Allow => {}
                        AntiCheatAction::Drop => return Ok(Flow::Continue),
                        AntiCheatAction::Disconnect => return Ok(Flow::Stop),
                    }
                } else if !self.awaiting_login {
                    // If anticheat was disabled via /reload or the player gained the bypass
                    // permission mid-session, still swallow any proxy-injected pong or setback
                    // teleport confirm so synthetic proxy IDs are never forwarded to the backend.
                    if p.id == ids.play_sb_pong
                        && self.anticheat.has_sent_proxy_pings()
                        && let Some(pong_id) = anticheat::parse_sb_pong(&p.data)
                        && anticheat::latency::is_proxy_transaction_id(pong_id)
                    {
                        let cfg = self.proxy.cfg();
                        let _ = self.anticheat.on_transaction_pong(
                            &cfg.anticheat,
                            pong_id,
                            Instant::now(),
                        );
                        return Ok(Flow::Continue);
                    }
                    if p.id == ids.play_sb_teleport_confirm
                        && self.anticheat.has_pending_setbacks()
                        && let Some(tid) = anticheat::parse_sb_teleport_confirm(&p.data)
                        && self.anticheat.try_absorb_setback_confirm(tid)
                    {
                        return Ok(Flow::Continue);
                    }
                }
                if p.id == ids.play_sb_move_pos || p.id == ids.play_sb_move_pos_rot {
                    self.record_player_move(&p).await?;
                }
                if let Some(t) = &self.play
                    && let Some(layout) = t.sb.get(p.id)
                {
                    let mut p = p;
                    swap::rewrite(&mut p, layout, &self.entity_map);
                    self.send_backend_queued(&p).await?;
                    return Ok(Flow::Continue);
                }
                if p.id == ids.play_sb_config_ack {
                    self.state = State::Config;
                    self.arm_config_deadline();
                    self.awaiting_login = true;
                    self.in_play.store(false, Ordering::Release);
                    self.proxy.mark_global_dirty();
                    self.config_hash = Sha256::new();
                    self.pending_capture.clear();
                    self.dimension_heights.clear();
                    self.world.reset();
                    self.keepalives.clear();
                    self.spawned_npcs.clear();
                    self.clear_pos();
                    self.anticheat.on_reset(Instant::now());
                    self.ac_world.on_config_start();
                    self.vanish_view.on_world_reset(true);
                    self.last_right_click = None;
                    // The client left play: it closes its screens itself.
                    self.clear_gui_on_switch(false).await?;
                } else if p.id == ids.play_sb_keepalive {
                    if let Ok(id) = p.reader().i64()
                        && let Some(pos) = self.keepalives.iter().position(|(k, _)| *k == id)
                    {
                        let (_, sent) = self.keepalives.remove(pos).unwrap();
                        let ms = sent.elapsed().as_millis().min((u32::MAX - 1) as u128) as u32;
                        let prev = self.ping.swap(ms, Ordering::Relaxed);
                        self.limbo_last_ack = tokio::time::Instant::now();
                        self.proxy.mark_ping_dirty();
                        if prev == u32::MAX {
                            self.proxy.mark_hud_dirty();
                        }
                    }
                } else if p.id == ids.play_sb_client_info {
                    self.client_info = Some(p.data.clone());
                } else if p.id == ids.play_sb_signed_command
                    || Some(p.id) == ids.play_sb_unsigned_command
                {
                    match self.try_proxy_command(&p).await? {
                        CommandOutcome::Continue => return Ok(Flow::Continue),
                        CommandOutcome::Stop => return Ok(Flow::Stop),
                        CommandOutcome::NotHandled => {}
                    }
                    if self.backend.is_none() {
                        self.message(&messages::unknown_command()).await?;
                        return Ok(Flow::Continue);
                    }
                    let mut r = p.reader();
                    if let Ok(raw_cmd) = r.string(32767) {
                        let trimmed = raw_cmd.trim();
                        let (cmd_name, rest) = match trimmed.split_once(char::is_whitespace) {
                            Some((c, rest)) => (c, rest.trim_start()),
                            None => (trimmed, ""),
                        };
                        let args: Vec<String> =
                            rest.split_whitespace().map(str::to_string).collect();
                        let resp = self
                            .proxy
                            .dispatch_plugin(&Event::PlayerCommand {
                                player: self.player_json(),
                                command: cmd_name.to_string(),
                                args,
                            })
                            .await;
                        if let Some(cancel) = resp.cancel
                            && cancel.is_cancelled()
                        {
                            if p.id == ids.play_sb_signed_command {
                                self.acknowledge_chat(&mut r).await?;
                            }
                            if let Some(msg) = cancel.message() {
                                self.message(&messages::legacy(msg)).await?;
                            }
                            return Ok(Flow::Continue);
                        }
                    }
                } else if p.id == ids.play_sb_suggestions_request && self.try_suggest(&p).await? {
                    return Ok(Flow::Continue);
                } else if p.id == ids.play_sb_chat {
                    let mut r = p.reader();
                    if let Ok(message) = r.string(256) {
                        let offset = parse_chat_offset(&mut r).unwrap_or(0);
                        let resp = self
                            .proxy
                            .dispatch_plugin(&Event::Chat {
                                player: self.player_json(),
                                message,
                            })
                            .await;
                        if let Some(cancel) = resp.cancel
                            && cancel.is_cancelled()
                        {
                            if offset > 0 {
                                let mut w = Writer::new();
                                w.varint(offset);
                                self.send_backend(&w.packet(ids.play_sb_chat_ack)).await?;
                            }
                            if let Some(msg) = cancel.message() {
                                self.message(&messages::legacy(msg)).await?;
                            }
                            return Ok(Flow::Continue);
                        }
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
                    self.arm_config_deadline();
                    if let Some(b) = self.backend.as_mut() {
                        b.last_read = tokio::time::Instant::now();
                    }
                    self.awaiting_login = true;
                    self.config_hash = Sha256::new();
                    self.world.reset();
                    self.spawned_npcs.clear();
                    self.clear_pos();
                    self.anticheat.on_reset(Instant::now());
                    self.ac_world.on_config_start();
                    self.vanish_view.on_world_reset(true);
                    self.last_right_click = None;
                    if let Some((host, port)) = self.pending_transfer.take() {
                        if let Some(id) = self.ids.cfg_cb_transfer {
                            let mut w = Writer::new();
                            w.string(&host).varint(port as i32);
                            let _ = self.send_client(&w.packet(id)).await;
                            self.client.flush(Duration::from_millis(500)).await;
                        }
                        self.proxy.metrics.disconnect("transfer");
                        return Ok(Flow::Stop);
                    }
                    if !std::mem::take(&mut self.settings_sent) {
                        self.replay_client_settings().await?;
                    }
                    for p in std::mem::take(&mut self.pending_to_client) {
                        if p.id == ids.cfg_cb_registry && self.ac_world_tracking_active() {
                            self.ac_world.on_registry_data(&p.data);
                        }
                        hash_registry_packet(&ids, &mut self.config_hash, &p);
                        self.send_client(&p).await?;
                    }
                }
                // Anything else is play traffic meant for the old server.
                return Ok(Flow::Continue);
            }
        }
        self.send_backend_queued(&p).await?;
        Ok(Flow::Continue)
    }

    #[inline]
    fn flush_metrics(&mut self) {
        if self.pending_bytes_to_client != 0 || self.pending_bytes_to_backend != 0 {
            self.proxy
                .metrics
                .bytes(self.pending_bytes_to_client, self.pending_bytes_to_backend);
            self.pending_bytes_to_client = 0;
            self.pending_bytes_to_backend = 0;
        }
    }

    fn handle_client_write_err(&mut self, err: NonBlockingWriteErr) -> anyhow::Error {
        match err {
            NonBlockingWriteErr::BufferExceeded { queued, limit } => {
                tracing::warn!(
                    "{} client outbound buffer exceeded ({queued} > {limit} bytes), disconnecting",
                    self.player.profile.name
                );
                self.proxy.metrics.disconnect("client_send_buffer_exceeded");
                self.proxy.metrics.kick();
                self.client.abort_now();
                anyhow::anyhow!("client outbound buffer exceeded ({queued} > {limit} bytes)")
            }
            NonBlockingWriteErr::Closed(e) => {
                self.proxy.metrics.disconnect("client_write_error");
                anyhow::anyhow!("client write failed: {e}")
            }
        }
    }

    fn handle_backend_write_err(&mut self, err: NonBlockingWriteErr) {
        if let Some(b) = self.backend.as_mut() {
            match err {
                NonBlockingWriteErr::BufferExceeded { queued, limit } => {
                    tracing::warn!(
                        "{} backend {} outbound buffer exceeded ({queued} > {limit} bytes), dropping backend",
                        self.player.profile.name,
                        b.name
                    );
                    self.proxy
                        .metrics
                        .disconnect("backend_send_buffer_exceeded");
                    b.metrics_recorded = true;
                }
                NonBlockingWriteErr::Closed(_) => {}
            }
            b.writer.abort_now();
            b.write_failed = true;
        }
    }

    async fn flush_io_nonblocking(&mut self) -> Result<()> {
        self.flush_metrics();
        if let Err(err) = self.client.try_flush() {
            return Err(self.handle_client_write_err(err));
        }
        if let Some(b) = &mut self.backend
            && !b.write_failed
            && let Err(err) = b.writer.try_flush()
        {
            self.handle_backend_write_err(err);
        }
        Ok(())
    }

    async fn send_client(&mut self, p: &Packet) -> Result<()> {
        self.pending_bytes_to_client += p.data.len() as u64;
        self.flush_metrics();
        if let Err(err) = self.client.send_packet_now(p) {
            return Err(self.handle_client_write_err(err));
        }
        Ok(())
    }

    async fn send_client_queued(&mut self, p: &Packet) -> Result<()> {
        self.pending_bytes_to_client += p.data.len() as u64;
        if let Err(err) = self.client.queue_packet(p) {
            return Err(self.handle_client_write_err(err));
        }
        Ok(())
    }

    async fn send_client_raw_queued(&mut self, raw: RawPacket) -> Result<()> {
        self.pending_bytes_to_client += raw.payload_len as u64;
        if let Err(err) = self.client.queue_raw(raw) {
            return Err(self.handle_client_write_err(err));
        }
        Ok(())
    }

    async fn send_backend(&mut self, p: &Packet) -> Result<()> {
        if let Some(b) = &mut self.backend {
            self.pending_bytes_to_backend += p.data.len() as u64;
            if !b.write_failed
                && let Err(err) = b.writer.send_packet_now(p)
            {
                self.handle_backend_write_err(err);
            }
            self.flush_metrics();
        }
        Ok(())
    }

    async fn send_backend_queued(&mut self, p: &Packet) -> Result<()> {
        if let Some(b) = &mut self.backend {
            self.pending_bytes_to_backend += p.data.len() as u64;
            if !b.write_failed
                && let Err(err) = b.writer.queue_packet(p)
            {
                self.handle_backend_write_err(err);
            }
        }
        Ok(())
    }

    async fn send_backend_raw_queued(&mut self, raw: RawPacket) -> Result<()> {
        if let Some(b) = &mut self.backend {
            self.pending_bytes_to_backend += raw.payload_len as u64;
            if !b.write_failed
                && let Err(err) = b.writer.queue_raw(raw)
            {
                self.handle_backend_write_err(err);
            }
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
        self.proxy.notify_plugin(&Event::PluginMessage {
            player: self.player_json(),
            channel: channel.to_string(),
            data,
            from,
        });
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

    #[inline]
    fn cb_inspect_mask(&self, id: i32) -> u8 {
        if (0..256).contains(&id) {
            self.cb_inspect[id as usize]
        } else {
            0
        }
    }

    #[inline]
    fn cb_mask_needs_inspect(&self, mask: u8) -> bool {
        if (mask & CB_ALWAYS) != 0 {
            return true;
        }
        if (mask & CB_ANTICHEAT) != 0 && self.anticheat_active() {
            return true;
        }
        if (mask & CB_AC_WORLD) != 0 && self.ac_world_tracking_active() {
            return true;
        }
        if (mask & CB_ENTITY_REWRITE) != 0
            && (!self.entity_map.is_identity() || self.vanish_filter_active())
        {
            return true;
        }
        if (mask & CB_VANISH_SUGGEST) != 0 && self.vanish_filter_active() {
            return true;
        }
        false
    }

    async fn on_backend(&mut self, raw: RawPacket) -> Result<Flow> {
        if self.state == State::Play && !self.awaiting_login {
            let mask = self.cb_inspect_mask(raw.id);
            if mask == 0 {
                self.send_client_raw_queued(raw).await?;
                return Ok(Flow::Continue);
            }
            // Chunk packets are the largest in Play and only need their leading (x, z)
            // coordinates tracked for seamless world unloading: peek 8 bytes and forward raw.
            if (mask & CB_MAP_CHUNK) != 0
                && !self.ac_world_tracking_active()
                && let Ok(coords) = raw.peek_payload::<8>()
            {
                let x = i32::from_be_bytes(coords[0..4].try_into().unwrap());
                let z = i32::from_be_bytes(coords[4..8].try_into().unwrap());
                self.world.track_chunk(x, z);
                self.send_client_raw_queued(raw).await?;
                return Ok(Flow::Continue);
            }
            if !self.cb_mask_needs_inspect(mask) {
                self.send_client_raw_queued(raw).await?;
                return Ok(Flow::Continue);
            }
        }
        let mut p = match self.decode_raw(&raw) {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(
                    "{} backend packet decode error: {e:#}",
                    self.player.profile.name
                );
                if let Some(b) = self.backend.as_mut() {
                    self.proxy.metrics.disconnect("backend_protocol_error");
                    b.metrics_recorded = true;
                }
                return self.on_backend_closed().await;
            }
        };
        let mut pending_ac_ping = None;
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
                if p.id == self.ids.cfg_cb_registry {
                    let parsed = limbo::parse_dimension_heights(
                        self.player.protocol,
                        std::slice::from_ref(&p),
                    );
                    self.dimension_heights.extend(parsed);
                    if self.ac_world_tracking_active() {
                        self.ac_world.on_registry_data(&p.data);
                    }
                }
                if self.proxy.limbo_active()
                    && limbo::is_captured_config_packet(&self.ids, p.id)
                    && self.pending_capture.len() < 4096
                {
                    self.pending_capture.push(p.clone());
                }
                hash_registry_packet(&self.ids, &mut self.config_hash, &p);
            }
            State::Play => {
                if p.id == self.ids.play_cb_login {
                    if self.proxy.limbo_active() && !self.pending_capture.is_empty() {
                        let cfg_pkts = std::mem::take(&mut self.pending_capture);
                        let cap =
                            limbo::Capture::new(self.player.protocol, cfg_pkts, p.data.clone());
                        self.proxy.limbo.insert(cap.clone());
                        if let Err(e) = self
                            .proxy
                            .limbo
                            .save_to_dir(&self.proxy.limbo_dir(), &cap)
                            .await
                        {
                            tracing::debug!(
                                "failed to persist limbo capture for {}: {e:#}",
                                self.player.protocol
                            );
                        }
                    } else {
                        self.pending_capture.clear();
                    }
                }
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
                if self.anticheat_active() {
                    pending_ac_ping = self.observe_backend_anticheat(&p);
                    // Periodic clock-sync ping riding on server traffic (which flows every tick
                    // even while the client holds its own packets): anchors the timer check.
                    if pending_ac_ping.is_none() && !self.awaiting_login {
                        let cfg = self.proxy.cfg();
                        pending_ac_ping = self
                            .anticheat
                            .maybe_clock_ping(&cfg.anticheat, Instant::now());
                    }
                }
                match self.play_packet_from_backend(&mut p).await? {
                    BackendPlay::Swapped => {
                        // A Login turned into a world swap: the client is in the new world now.
                        self.flush_pending_effects().await?;
                        return Ok(Flow::Continue);
                    }
                    BackendPlay::Dropped => {
                        if let Some(tx_id) = pending_ac_ping {
                            let ping = anticheat::encode_cb_ping(self.ids.play_cb_ping, tx_id);
                            self.send_client(&ping).await?;
                        }
                        return Ok(Flow::Continue);
                    }
                    BackendPlay::Continue => {}
                }
                if p.id == self.ids.play_cb_open_screen {
                    if let Ok(wid) = p.reader().varint() {
                        self.backend_window = Some(wid);
                    }
                    if let Some(menu) = self.open_menu.take() {
                        self.clear_proxy_open_gui(menu.seq);
                        self.proxy.notify_plugin_to(
                            &menu.plugin,
                            &Event::GuiClose {
                                player: self.player_json(),
                                id: menu.id,
                                reason: "replaced".to_string(),
                            },
                        );
                    }
                } else if p.id == self.ids.play_cb_container_close {
                    self.backend_window = None;
                }
                if p.id == self.ids.play_cb_keepalive
                    && let Ok(id) = p.reader().i64()
                {
                    if self.keepalives.len() >= 8 {
                        self.keepalives.pop_front();
                    }
                    self.keepalives.push_back((id, Instant::now()));
                }
                self.leftovers.observe(&self.ids, self.player.protocol, &p);
                match self
                    .view
                    .filter_backend(&p, &|uuid| self.proxy.looks.get(uuid))
                {
                    tab::Filter::Pass => {}
                    tab::Filter::Drop => {
                        if let Some(tx_id) = pending_ac_ping {
                            let ping = anticheat::encode_cb_ping(self.ids.play_cb_ping, tx_id);
                            self.send_client(&ping).await?;
                        }
                        return Ok(Flow::Continue);
                    }
                    tab::Filter::Then(extra) => {
                        self.send_client(&p).await?;
                        for pkt in extra {
                            self.send_client(&pkt).await?;
                        }
                        if let Some(tx_id) = pending_ac_ping {
                            let ping = anticheat::encode_cb_ping(self.ids.play_cb_ping, tx_id);
                            self.send_client(&ping).await?;
                        }
                        return Ok(Flow::Continue);
                    }
                    tab::Filter::Replace(pkts) => {
                        for pkt in pkts {
                            self.send_client(&pkt).await?;
                        }
                        if let Some(tx_id) = pending_ac_ping {
                            let ping = anticheat::encode_cb_ping(self.ids.play_cb_ping, tx_id);
                            self.send_client(&ping).await?;
                        }
                        return Ok(Flow::Continue);
                    }
                }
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
            let kicked_resp = self
                .proxy
                .dispatch_plugin(&Event::Kicked {
                    player: self.player_json(),
                    server: from.clone(),
                    reason: reason_plain,
                    fallback: default_fallback,
                })
                .await;
            if let Some(msg) = kicked_resp.disconnect {
                if let Some(b) = &mut self.backend {
                    b.kicked = true;
                }
                self.disconnect_with_reason(&messages::legacy(&msg), "plugin_kick")
                    .await?;
                return Ok(Flow::Stop);
            }
            let preferred = kicked_resp
                .fallback
                .filter(|s| s != &from && self.proxy.is_concrete_target(s));

            if preferred
                .as_deref()
                .is_some_and(|s| self.proxy.is_limbo_name(s))
            {
                let to = self.proxy.cfg().limbo.name.clone();
                self.message(&messages::kicked(&from, &reason, self.player.protocol, &to))
                    .await?;
                self.enter_limbo_from_play(Some(from), None).await?;
                self.proxy.metrics.switch(SwitchKind::Fallback);
                return Ok(Flow::Continue);
            }

            if self
                .connect_first(&tries, Some(&from), preferred.as_deref())
                .await?
            {
                let to = self.current();
                self.message(&messages::kicked(&from, &reason, self.player.protocol, &to))
                    .await?;
                self.proxy.notify_plugin(&Event::Connected {
                    player: self.player_json(),
                    server: to,
                    previous: Some(from),
                });
                return self.switch_client(true).await;
            }
            if self.proxy.limbo_active() && self.proxy.cfg().limbo.fallback {
                let to = self.proxy.cfg().limbo.name.clone();
                self.message(&messages::kicked(&from, &reason, self.player.protocol, &to))
                    .await?;
                let fb = LimboFallback {
                    target: Some(from.clone()),
                    host: self.host.clone(),
                };
                self.enter_limbo_from_play(Some(from), Some(fb)).await?;
                self.proxy.metrics.switch(SwitchKind::Fallback);
                return Ok(Flow::Continue);
            }
            if let Some(b) = &mut self.backend {
                b.kicked = true;
            }
        } else if self.state == State::Play && p.id == self.ids.play_cb_commands {
            self.last_backend_commands = Some(p.data.clone());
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
            if self.proxy.vanish_enabled() && self.proxy.is_vanished(self.player.profile.uuid) {
                let ab = self.proxy.cfg().vanish.actionbar.clone();
                if !ab.is_empty() {
                    let pkt = Packet::new(
                        self.ids.play_cb_action_bar,
                        messages::legacy(&ab).encode(self.player.protocol),
                    );
                    self.send_client(&pkt).await?;
                }
            }
            return Ok(Flow::Continue);
        } else if self.state == State::Config && p.id == self.ids.cfg_cb_disconnect {
            if self.has_been_in_play
                && self.proxy.limbo_active()
                && self.proxy.cfg().limbo.fallback
                && self.proxy.limbo.has(self.player.protocol)
            {
                let from = self
                    .backend
                    .as_ref()
                    .map(|b| b.name.clone())
                    .unwrap_or_default();
                let to = self.proxy.cfg().limbo.name.clone();
                self.message(&messages::went_down(&from, &to)).await?;
                let fb = LimboFallback {
                    target: (!from.is_empty()).then(|| from.clone()),
                    host: self.host.clone(),
                };
                if self.enter_limbo_from_config(Some(from), Some(fb)).await? {
                    self.proxy.metrics.switch(SwitchKind::Fallback);
                    return Ok(Flow::Continue);
                }
            }
            if let Some(b) = &mut self.backend {
                b.kicked = true;
            }
        }
        let (is_login, is_respawn) = match &self.play {
            Some(t) if self.state == State::Play => {
                (t.pp.cb_login == Some(p.id), t.pp.cb_respawn == Some(p.id))
            }
            _ => (false, false),
        };
        self.send_client_queued(&p).await?;
        if let Some(tx_id) = pending_ac_ping {
            let ping = anticheat::encode_cb_ping(self.ids.play_cb_ping, tx_id);
            self.send_client_queued(&ping).await?;
        }
        // The first play packet after configuration is the backend's Login.
        if self.state == State::Play {
            if is_login || is_respawn {
                self.spawned_npcs.clear();
                self.clear_pos();
                if is_respawn {
                    self.vanish_view.on_world_reset(false);
                }
            }
            if self.awaiting_login {
                self.flush_pending_effects().await?;
            } else if is_login || is_respawn {
                self.sync_npcs().await?;
            }
        }
        Ok(Flow::Continue)
    }

    async fn flush_pending_effects(&mut self) -> Result<()> {
        self.awaiting_login = false;
        for pkt in std::mem::take(&mut self.pending_effects) {
            self.send_client(&pkt).await?;
        }
        self.sync_npcs().await?;
        Ok(())
    }

    fn is_npc_visible(&self, npc: &npc::Npc) -> bool {
        if npc::entity_data(self.player.protocol).is_none()
            || self.state != State::Play
            || self.awaiting_login
        {
            return false;
        }
        if self.current() != npc.server {
            return false;
        }
        match &npc.world {
            None => true,
            Some(w) => self.world.dimension.as_ref().is_some_and(|d| d.name == *w),
        }
    }

    async fn sync_npcs(&mut self) -> Result<()> {
        if npc::entity_data(self.player.protocol).is_none()
            || self.state != State::Play
            || self.awaiting_login
        {
            return Ok(());
        }
        let server = self.current();
        let world = self.world.dimension.as_ref().map(|d| d.name.as_str());
        let desired: Vec<Arc<npc::Npc>> = {
            let npcs = self.proxy.npcs.read().unwrap();
            let mut list: Vec<Arc<npc::Npc>> = npcs
                .values()
                .map(|e| &e.npc)
                .filter(|n| {
                    n.server == server && n.world.as_deref().is_none_or(|w| world == Some(w))
                })
                .cloned()
                .collect();
            list.sort_by(|a, b| a.plugin.cmp(&b.plugin).then_with(|| a.id.cmp(&b.id)));
            list
        };
        let desired_keys: HashSet<(String, String)> = desired
            .iter()
            .map(|n| (n.plugin.clone(), n.id.clone()))
            .collect();
        let stale_keys: Vec<(String, String)> = self
            .spawned_npcs
            .keys()
            .filter(|k| !desired_keys.contains(*k))
            .cloned()
            .collect();
        for k in stale_keys {
            if let Some(old) = self.spawned_npcs.remove(&k) {
                for pkt in npc::despawn_packets(&old.npc, self.player.protocol) {
                    self.send_client(&pkt).await?;
                }
            }
        }
        for npc in desired {
            self.upsert_spawned_npc(npc).await?;
        }
        Ok(())
    }

    async fn upsert_spawned_npc(&mut self, npc: Arc<npc::Npc>) -> Result<()> {
        let protocol = self.player.protocol;
        let key = (npc.plugin.clone(), npc.id.clone());
        let needs_respawn = self.spawned_npcs.get(&key).is_some_and(|old| {
            old.npc.entity_id != npc.entity_id
                || old.npc.uuid != npc.uuid
                || old.npc.skin != npc.skin
        });
        if needs_respawn && let Some(old) = self.spawned_npcs.remove(&key) {
            for pkt in npc::despawn_packets(&old.npc, protocol) {
                self.send_client(&pkt).await?;
            }
        }
        if let Some(existing) = self.spawned_npcs.get_mut(&key) {
            let pos_or_rot_changed = existing.npc.x != npc.x
                || existing.npc.y != npc.y
                || existing.npc.z != npc.z
                || existing.npc.yaw != npc.yaw
                || existing.npc.pitch != npc.pitch;
            let holo_changed = existing.npc.hologram != npc.hologram;
            let had_holo = !existing.npc.hologram.is_empty();
            let mut pkts = Vec::new();
            if pos_or_rot_changed {
                pkts.extend(npc::move_packets(&npc, protocol));
                existing.yaw_b = npc::angle_byte(npc.yaw);
                existing.pitch_b = npc::angle_byte(npc.pitch);
            }
            if holo_changed {
                pkts.extend(npc::hologram_update_packets(&npc, protocol, had_holo));
            }
            existing.npc = npc;
            for pkt in pkts {
                self.send_client(&pkt).await?;
            }
            self.apply_look_for_key(&key).await?;
            return Ok(());
        }

        for pkt in npc::spawn_packets(&npc, protocol) {
            self.send_client(&pkt).await?;
        }
        let spawned = SpawnedNpc {
            yaw_b: npc::angle_byte(npc.yaw),
            pitch_b: npc::angle_byte(npc.pitch),
            npc,
        };
        self.spawned_npcs.insert(key.clone(), spawned);
        self.apply_look_for_key(&key).await?;
        Ok(())
    }

    async fn apply_look_for_key(&mut self, key: &(String, String)) -> Result<()> {
        let protocol = self.player.protocol;
        let pkts = {
            let Some(s) = self.spawned_npcs.get_mut(key) else {
                return Ok(());
            };
            compute_look_update(s, self.pos, protocol)
        };
        for pkt in pkts {
            self.send_client(&pkt).await?;
        }
        Ok(())
    }

    async fn update_npc_looks(&mut self) -> Result<()> {
        let protocol = self.player.protocol;
        let mut pkts = Vec::new();
        for s in self.spawned_npcs.values_mut() {
            pkts.extend(compute_look_update(s, self.pos, protocol));
        }
        for pkt in pkts {
            self.send_client(&pkt).await?;
        }
        Ok(())
    }

    async fn record_player_move(&mut self, p: &Packet) -> Result<()> {
        self.record_player_move_bytes(p.id, &p.data).await
    }

    async fn record_player_move_bytes(&mut self, id: i32, data: &[u8]) -> Result<()> {
        let Some((x, y, z)) = npc::parse_move(data) else {
            return Ok(());
        };
        let (yaw, pitch) = if id == self.ids.play_sb_move_pos_rot && data.len() >= 32 {
            let yaw = f32::from_be_bytes(data[24..28].try_into().unwrap());
            let pitch = f32::from_be_bytes(data[28..32].try_into().unwrap());
            if yaw.is_finite() && pitch.is_finite() {
                (yaw, pitch)
            } else {
                self.pos.map_or((0.0, 0.0), |(_, _, _, yw, pt)| (yw, pt))
            }
        } else {
            self.pos.map_or((0.0, 0.0), |(_, _, _, yw, pt)| (yw, pt))
        };
        self.pos = Some((x, y, z, yaw, pitch));
        let dim_name = self.world.dimension.as_ref().map(|d| d.name.as_str());
        {
            let mut guard = self.position.lock().unwrap();
            match guard.as_mut() {
                Some(tp) if tp.world.as_deref() == dim_name => {
                    tp.x = x;
                    tp.y = y;
                    tp.z = z;
                    tp.yaw = yaw;
                    tp.pitch = pitch;
                }
                _ => {
                    *guard = Some(TrackedPosition {
                        world: dim_name.map(str::to_owned),
                        x,
                        y,
                        z,
                        yaw,
                        pitch,
                    });
                }
            }
        }
        if !self.spawned_npcs.is_empty() && npc::entity_data(self.player.protocol).is_some() {
            self.update_npc_looks().await?;
        }
        Ok(())
    }

    fn clear_pos(&mut self) {
        self.pos = None;
        *self.position.lock().unwrap() = None;
    }

    async fn handle_npc_interact(&mut self, p: &Packet) -> Result<bool> {
        let Ok(target) = p.reader().varint() else {
            return Ok(false);
        };
        let Some((plugin, id)) = self
            .spawned_npcs
            .values()
            .find(|s| {
                s.npc.entity_id == target
                    || (!s.npc.hologram.is_empty() && s.npc.hologram_entity_id() == target)
            })
            .map(|s| (s.npc.plugin.clone(), s.npc.id.clone()))
        else {
            return Ok(false);
        };

        let parsed = if p.id == self.ids.play_sb_interact {
            npc::parse_interact(&p.data, self.player.protocol)
        } else {
            npc::parse_attack(&p.data).map(|t| (t, npc::Click::Left, false))
        };
        if let Some((_, click, sneaking)) = parsed {
            if click == npc::Click::Right {
                let now = Instant::now();
                let key = (plugin.clone(), id.clone());
                if let Some((prev_key, prev_at)) = &self.last_right_click
                    && *prev_key == key
                    && now.duration_since(*prev_at) < NPC_RIGHT_CLICK_DEBOUNCE
                {
                    return Ok(true);
                }
                self.last_right_click = Some((key, now));
            }
            let click_str = match click {
                npc::Click::Left => "left",
                npc::Click::Right => "right",
            };
            self.proxy.notify_plugin_to(
                &plugin,
                &Event::NpcClick {
                    player: self.player_json(),
                    id,
                    click: click_str.to_string(),
                    sneaking,
                },
            );
        }
        // Always drop interact/attack packets targeting proxy NPCs (never forward to backend).
        Ok(true)
    }

    /// Entity id rewriting and world tracking for a clientbound play packet.
    /// Returns true if the packet was consumed (a Login turned into a world swap).
    #[inline]
    fn vanish_filter_active(&self) -> bool {
        self.proxy.vanish_enabled()
            && (self.proxy.vanish.has_online_vanished() || self.vanish_view.has_hidden())
    }

    fn can_see_vanished(&mut self) -> bool {
        // With vanish turned off (config or `feature disable vanish`) nobody is hidden.
        if !self.proxy.vanish_enabled() {
            return true;
        }
        let server = self.current();
        let epoch = self.proxy.perm_epoch();
        let uuid = self.player.profile.uuid;
        let perms = &self.proxy.perms;
        self.vanish_view
            .can_see_cached(Instant::now(), epoch, &server, || {
                let srv_opt = (!server.is_empty()).then_some(server.as_str());
                perms.check(uuid, vanish::PERM_SEE, srv_opt).or(false)
            })
    }

    fn visible_looks(&mut self) -> Vec<(Uuid, tab::Look)> {
        let all = self.proxy.looks.all();
        if !self.proxy.vanish_enabled()
            || !self.proxy.vanish.has_online_vanished()
            || self.can_see_vanished()
        {
            return all;
        }
        let me = self.player.profile.uuid;
        all.into_iter()
            .filter(|(u, _)| *u == me || !self.proxy.vanish.is_online_vanished(*u))
            .collect()
    }

    fn filter_vanish_backend_packet(
        &mut self,
        p: &mut Packet,
        layout: Option<packets::Layout>,
    ) -> bool {
        if !self.vanish_filter_active() || self.can_see_vanished() {
            if p.id == self.ids.play_cb_spawn_entity {
                let view = &self.view;
                self.vanish_view.observe_visible_spawn(p, |u| view.knows(u));
            } else if p.id == self.ids.play_cb_remove_entities {
                self.vanish_view.observe_visible_destroy(p);
            }
            return false;
        }
        let vanish_store = &self.proxy.vanish;
        let view = &self.view;
        match self.vanish_view.filter_backend(
            p,
            layout,
            &|u| vanish_store.is_online_vanished(u),
            &|n| vanish_store.is_online_vanished_name(n),
            &|u| view.knows(u),
        ) {
            vanish::VanishFilter::Pass => false,
            vanish::VanishFilter::Drop => true,
            vanish::VanishFilter::Replace(new_pkt) => {
                *p = new_pkt;
                false
            }
        }
    }

    async fn play_packet_from_backend(&mut self, p: &mut Packet) -> Result<BackendPlay> {
        let Some(t) = &self.play else {
            return Ok(if self.filter_vanish_backend_packet(p, None) {
                BackendPlay::Dropped
            } else {
                BackendPlay::Continue
            });
        };
        let pp = t.pp;
        let layout = t.cb.get(p.id);
        let protocol = self.player.protocol;
        if Some(p.id) == pp.cb_login {
            self.vanish_view.on_world_reset(true);
            let login = swap::parse_login(&p.data, protocol)?;
            if std::mem::take(&mut self.swap_pending) {
                let client_id = self.entity_map.client;
                if self.world.dimension.as_ref() == Some(&login.dimension) {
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
                    return Ok(BackendPlay::Swapped);
                }
                if let Some(pkts) = self
                    .world
                    .respawn_swap_packets(pp, protocol, client_id, &login)?
                {
                    for out in pkts {
                        self.send_client(&out).await?;
                    }
                    self.entity_map = EntityMap {
                        client: client_id,
                        server: login.entity_id,
                    };
                    self.spawned_npcs.clear();
                    self.clear_pos();
                    if std::mem::take(&mut self.pending_swap_metric) {
                        self.proxy.metrics.switch(SwitchKind::Seamless);
                    }
                    tracing::debug!(
                        "{}: cross-dimension seamless switch to {}, entity id {} -> {}",
                        self.player.profile.name,
                        login.dimension.name,
                        login.entity_id,
                        client_id
                    );
                    return Ok(BackendPlay::Swapped);
                }
                // Fallback if Login payload lacked full CommonPlayerSpawnInfo: still clear
                // tracked scoreboards/teams before forwarding Login in Play state.
                for out in self.world.clear_scoreboard_packets(pp) {
                    self.send_client(&out).await?;
                }
            }
            if std::mem::take(&mut self.pending_swap_metric) {
                self.proxy.metrics.switch(SwitchKind::Seamless);
            }
            // A real Login reaches the client: it now uses the server's id.
            self.entity_map = EntityMap::identity(login.entity_id);
        } else {
            if let Some(layout) = layout {
                swap::rewrite(p, layout, &self.entity_map);
            }
            if self.filter_vanish_backend_packet(p, layout) {
                return Ok(BackendPlay::Dropped);
            }
        }
        self.world.observe(pp, protocol, self.entity_map.client, p);
        Ok(BackendPlay::Continue)
    }

    async fn on_backend_closed(&mut self) -> Result<Flow> {
        let backend = self.backend.take().expect("backend present");
        self.config_deadline = None;
        if backend.kicked {
            self.proxy.metrics.disconnect("backend_kick");
            self.client.flush(Duration::from_millis(500)).await;
            return Ok(Flow::Stop); // the kick was forwarded to the client
        }
        let stop_reason = backend.stop_reason;
        let mut recorded = backend.metrics_recorded;
        if !recorded {
            match stop_reason {
                Some(ReadStopReason::Timeout) => {
                    let label = if self.state == State::Play {
                        "backend_idle_timeout"
                    } else {
                        "backend_config_timeout"
                    };
                    self.proxy.metrics.disconnect(label);
                    recorded = true;
                }
                Some(ReadStopReason::ProtocolError) => {
                    self.proxy.metrics.disconnect("backend_protocol_error");
                    recorded = true;
                }
                _ => {}
            }
        }
        tracing::info!(
            "{} lost connection to {} ({:?})",
            self.player.profile.name,
            backend.name,
            stop_reason.unwrap_or(ReadStopReason::Eof)
        );
        self.failed_config_backends.insert(backend.name.clone());
        if self.state == State::Play {
            let tries: Vec<String> = self
                .proxy
                .expand_targets(&self.proxy.cfg().try_servers)
                .into_iter()
                .filter(|s| !self.failed_config_backends.contains(s))
                .collect();
            if self
                .connect_first(&tries, Some(&backend.name), None)
                .await?
            {
                let to = self.current();
                self.message(&messages::went_down(&backend.name, &to))
                    .await?;
                self.proxy.notify_plugin(&Event::Connected {
                    player: self.player_json(),
                    server: to,
                    previous: Some(backend.name),
                });
                return self.switch_client(true).await;
            }
            if self.proxy.limbo_active() && self.proxy.cfg().limbo.fallback {
                let to = self.proxy.cfg().limbo.name.clone();
                self.message(&messages::went_down(&backend.name, &to))
                    .await?;
                let fb = LimboFallback {
                    target: Some(backend.name.clone()),
                    host: self.host.clone(),
                };
                self.enter_limbo_from_play(Some(backend.name), Some(fb))
                    .await?;
                self.proxy.metrics.switch(SwitchKind::Fallback);
                return Ok(Flow::Continue);
            }
        } else if self.state == State::Config {
            let cfg = self.proxy.cfg();
            let raw_tries = if self.has_been_in_play {
                self.proxy.expand_targets(&cfg.try_servers)
            } else {
                self.proxy.expand_targets(&cfg.servers_for(&self.host))
            };
            let tries: Vec<String> = raw_tries
                .into_iter()
                .filter(|s| !self.failed_config_backends.contains(s))
                .collect();
            if self
                .connect_first(&tries, Some(&backend.name), None)
                .await?
            {
                let to = self.current();
                self.config_hash = Sha256::new();
                self.pending_capture.clear();
                self.dimension_heights.clear();
                self.ac_world.on_config_start();
                self.anticheat.on_reset(Instant::now());
                self.vanish_view.on_world_reset(true);
                self.arm_config_deadline();
                self.message(&messages::went_down(&backend.name, &to))
                    .await?;
                self.proxy.notify_plugin(&Event::Connected {
                    player: self.player_json(),
                    server: to,
                    previous: Some(backend.name),
                });
                self.replay_client_settings().await?;
                self.proxy.metrics.switch(SwitchKind::Fallback);
                return Ok(Flow::Continue);
            }
            let allow_limbo = if self.has_been_in_play {
                cfg.limbo.fallback
            } else {
                cfg.limbo.join_when_down
            };
            if self.proxy.limbo_active()
                && allow_limbo
                && self.proxy.limbo.has(self.player.protocol)
            {
                let to = cfg.limbo.name.clone();
                self.message(&messages::went_down(&backend.name, &to))
                    .await?;
                let fb = LimboFallback {
                    target: Some(backend.name.clone()),
                    host: self.host.clone(),
                };
                if self
                    .enter_limbo_from_config(Some(backend.name.clone()), Some(fb))
                    .await?
                {
                    self.proxy.metrics.switch(SwitchKind::Fallback);
                    return Ok(Flow::Continue);
                }
            }
        }
        if !recorded {
            self.proxy.metrics.disconnect("backend_lost");
        }
        self.disconnect_no_metric(&messages::lost_connection(&backend.name))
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
                    self.in_limbo = None;
                    self.limbo_fallback = None;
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

    async fn open_backend(&mut self, name: &str) -> Result<Backend> {
        let cfg = self.proxy.cfg();
        let addr = cfg.servers.get(name).context("unknown server")?;
        let fetcher = SessionCookieFetcher {
            proxy: self.proxy,
            ids: self.ids,
            can_forward: self.state == State::Config
                && self.ids.cfg_cb_cookie_request.is_some()
                && self.ids.cfg_sb_cookie_response.is_some(),
            client: &mut self.client,
            client_reader: &mut self.client_reader,
            pending_from_client: &mut self.pending_from_client,
        };
        let conn = match backend::connect_with_cookies(&cfg, addr, &self.player, fetcher).await {
            Ok(conn) => conn,
            Err(e) => {
                if backend::is_login_timeout(&e) {
                    self.proxy.metrics.disconnect("backend_login_timeout");
                }
                return Err(e);
            }
        };
        let Conn { reader, writer } = conn;
        let writer = OutboundWriter::new(writer, cfg.limits.client_send_buffer_bytes);
        Ok(Backend {
            name: name.to_owned(),
            writer,
            reader,
            idle_timeout: backend_idle_timeout(&cfg),
            last_read: tokio::time::Instant::now(),
            stop_reason: None,
            write_failed: false,
            kicked: false,
            metrics_recorded: false,
        })
    }

    /// The new backend is in place (logged in, in configuration): move the client to it.
    async fn switch_client(&mut self, is_fallback: bool) -> Result<Flow> {
        self.can_receive_chat = false;
        self.last_backend_commands = None;
        self.pending_swap_metric = false;
        self.pending_capture.clear();
        self.keepalives.clear();
        self.clear_pos();
        self.last_right_click = None;
        self.vanish_view.on_world_reset(true);
        let client_in_play = self.state == State::Play;
        self.clear_gui_on_switch(client_in_play).await?;
        for p in self.leftovers.cleanup(&self.ids, self.player.protocol) {
            self.send_client(&p).await?;
        }
        if self.proxy.cfg().seamless_switch && self.play.is_some() {
            match self.seamless().await? {
                Seamless::Done => {
                    self.failed_config_backends.clear();
                    self.anticheat.on_reset(Instant::now());
                    self.ac_world.clear();
                    for pkt in self.view.after_switch(false) {
                        self.send_client(&pkt).await?;
                    }
                    self.awaiting_login = true;
                    // Turn the backend's Login into a world swap, if the client's world allows.
                    self.swap_pending = self.play.is_some() && self.world.dimension.is_some();
                    if is_fallback {
                        self.proxy.metrics.switch(SwitchKind::Fallback);
                    } else if self.swap_pending {
                        self.pending_swap_metric = true;
                    } else {
                        self.proxy.metrics.switch(SwitchKind::Seamless);
                    }
                    return Ok(Flow::Continue);
                }
                Seamless::BackendClosed => {
                    return Box::pin(self.on_backend_closed()).await;
                }
                Seamless::TimedOut => {
                    if let Some(b) = self.backend.as_mut() {
                        tracing::warn!(
                            "{} backend {} timed out during seamless configuration",
                            self.player.profile.name,
                            b.name
                        );
                        self.proxy.metrics.disconnect("backend_config_timeout");
                        b.metrics_recorded = true;
                    }
                    return Box::pin(self.on_backend_closed()).await;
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
        self.in_play.store(false, Ordering::Release);
        self.proxy.mark_global_dirty();
        self.proxy.metrics.switch(if is_fallback {
            SwitchKind::Fallback
        } else {
            SwitchKind::Reconfigure
        });
        self.send_client(&Packet::new(self.ids.play_cb_start_config, vec![]))
            .await?;
        self.state = State::Switching;
        self.arm_config_deadline();
        self.awaiting_login = true;
        self.spawned_npcs.clear();
        self.swap_pending = false;
        Ok(Flow::Continue)
    }

    /// Runs the new backend's configuration phase without the client. If it sends the
    /// same registries the client already has, the client can stay in play and simply
    /// receive the backend's Login packet: no reconfiguration, no loading screen.
    async fn seamless(&mut self) -> Result<Seamless> {
        let ids = self.ids;
        let Some(expected) = self.client_registries else {
            return Ok(Seamless::Fallback(vec![]));
        };
        let capture_active = self.proxy.limbo_active();
        let ac_world_active = self.ac_world_tracking_active();
        self.replay_client_settings().await?;
        let known_packs = self.known_packs.clone();
        let mut captured = Vec::new();
        let mut new_heights = HashMap::new();
        let mut new_ac_bounds = HashMap::new();
        let seamless_timeout =
            backend_login_timeout(&self.proxy.cfg()).unwrap_or(Duration::from_secs(5));
        let backend = self.backend.as_mut().expect("backend present");
        let deadline = tokio::time::Instant::now() + seamless_timeout;
        let mut hash = Sha256::new();
        let mut buffered = Vec::new();
        loop {
            let ev = match tokio::time::timeout_at(deadline, async {
                loop {
                    let ev = tokio::select! {
                        ev = read_packet_event(&mut backend.reader) => ev,
                        res = backend.writer.flush_ready(), if backend.writer.has_pending() => {
                            if res.is_err() {
                                return ReadEvent::Closed(ReadStopReason::IoError);
                            }
                            continue;
                        }
                    };
                    return ev;
                }
            })
            .await
            {
                Err(_) => {
                    tracing::debug!("seamless: timed out waiting for the backend's configuration");
                    return Ok(Seamless::TimedOut);
                }
                Ok(ev) => ev,
            };
            let p = match ev {
                ReadEvent::Closed(reason) => {
                    backend.stop_reason = Some(reason);
                    return Ok(Seamless::BackendClosed);
                }
                ReadEvent::Packet(raw) => match raw.decode() {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::warn!("seamless: backend packet decode error: {e:#}");
                        self.proxy.metrics.disconnect("backend_protocol_error");
                        backend.metrics_recorded = true;
                        return Ok(Seamless::BackendClosed);
                    }
                },
            };
            let w = &mut backend.writer;
            if p.id == ids.cfg_cb_keepalive {
                let _ = w.send_packet_now(&Packet::new(ids.cfg_sb_keepalive, p.data));
            } else if p.id == ids.cfg_cb_ping {
                let _ = w.send_packet_now(&Packet::new(ids.cfg_sb_pong, p.data));
            } else if Some(p.id) == ids.cfg_cb_known_packs {
                if capture_active && captured.len() < 4096 {
                    captured.push(p.clone());
                }
                let answer = known_packs.clone().unwrap_or_else(|| p.data.clone());
                let _ = w.send_packet_now(&Packet::new(ids.cfg_sb_known_packs.unwrap(), answer));
                // Kept in case we fall back: the client must see the request too, since the
                // registry data that follows depends on it. Its answer is then swallowed.
                buffered.push(p);
            } else if Some(p.id) == ids.cfg_cb_cookie_request {
                let key = p.reader().string(32767)?;
                if key == RESUME_COOKIE_KEY {
                    let mut resp = Writer::new();
                    resp.string(&key).bool(false);
                    let _ = w.send_packet_now(&resp.packet(ids.cfg_sb_cookie_response.unwrap()));
                } else {
                    // Needs the player to answer: let the real client handle the configuration.
                    tracing::debug!("seamless: backend requested cookie {key:?}, falling back");
                    self.pending_capture = captured;
                    self.dimension_heights.extend(new_heights);
                    buffered.push(p);
                    return Ok(Seamless::Fallback(buffered));
                }
            } else if p.id == ids.cfg_cb_finish {
                self.pending_capture = captured;
                if !new_heights.is_empty() {
                    self.dimension_heights = new_heights;
                }
                if !new_ac_bounds.is_empty() {
                    self.ac_world.extend_dimension_bounds(new_ac_bounds);
                }
                let got: [u8; 32] = hash.finalize().into();
                if got == expected {
                    let _ = w.send_packet_now(&Packet::new(ids.cfg_sb_finish_ack, vec![]));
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
                self.pending_capture = captured;
                self.dimension_heights.extend(new_heights);
                buffered.push(p);
                return Ok(Seamless::Fallback(buffered));
            } else {
                if p.id == ids.cfg_cb_registry {
                    new_heights.extend(limbo::parse_dimension_heights(
                        self.player.protocol,
                        std::slice::from_ref(&p),
                    ));
                    if ac_world_active {
                        new_ac_bounds.extend(anticheat::world::parse_dimension_bounds(
                            self.player.protocol,
                            &p.data,
                        ));
                    }
                }
                if capture_active
                    && limbo::is_captured_config_packet(&ids, p.id)
                    && captured.len() < 4096
                {
                    captured.push(p.clone());
                }
                hash_registry_packet(&ids, &mut hash, &p);
                buffered.push(p);
            }
        }
    }

    async fn switch_to(&mut self, target: &str) -> Result<Flow> {
        self.failed_config_backends.clear();
        let current = self.current();
        if !self.proxy.is_concrete_target(target) {
            self.message(&messages::unknown_server(target)).await?;
            return Ok(Flow::Continue);
        }
        if current == target {
            self.message(&messages::already_on(target)).await?;
            return Ok(Flow::Continue);
        }
        let resp = self
            .proxy
            .dispatch_plugin(&Event::Switch {
                player: self.player_json(),
                from: current.clone(),
                to: target.to_string(),
            })
            .await;
        if let Some(cancel) = resp.cancel
            && cancel.is_cancelled()
        {
            if let Some(reason) = cancel.message() {
                self.message(&messages::legacy(reason)).await?;
            }
            return Ok(Flow::Continue);
        }
        self.message(&messages::connecting(target)).await?;
        if self.proxy.is_limbo_name(target) {
            tracing::info!(
                "{} switched {current} -> {target}",
                self.player.profile.name
            );
            self.enter_limbo_from_play(Some(current), None).await?;
            self.proxy.metrics.switch(SwitchKind::Seamless);
            return Ok(Flow::Continue);
        }
        match self.open_backend(target).await {
            Ok(b) => {
                tracing::info!(
                    "{} switched {current} -> {target}",
                    self.player.profile.name
                );
                self.backend = Some(b); // drops (disconnects) the old backend
                self.in_limbo = None;
                self.limbo_fallback = None;
                self.track_server();
                self.proxy.notify_plugin(&Event::Connected {
                    player: self.player_json(),
                    server: target.to_string(),
                    previous: Some(current),
                });
                self.switch_client(false).await
            }
            Err(e) => {
                self.message(&messages::connect_failed(target, &format!("{e:#}")))
                    .await?;
                Ok(Flow::Continue)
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
        self.proxy.make_player_json(
            self.player.profile.uuid,
            &self.player.profile.name,
            &self.player.addr.ip().to_string(),
            Some(&cur),
            self.player.protocol,
            self.ping.load(Ordering::Relaxed),
            self.player.floodgate.as_ref(),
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
        if self.has_perm("sweep.command.kick", false) {
            cmds.push("kick".into());
        }
        if self.has_perm("sweep.command.reload", false) {
            cmds.push("reload".into());
        }
        if self.has_perm("sweep.command.perm", false) {
            cmds.push("perm".into());
        }
        if self.has_perm("sweep.command.plugin", false) {
            cmds.push("plugin".into());
        }
        if self.has_perm("sweep.command.anticheat", false) {
            cmds.push("ac".into());
            cmds.push("anticheat".into());
        }
        if self.proxy.vanish_enabled() && self.has_perm(vanish::PERM_COMMAND, false) {
            cmds.push("vanish".into());
            cmds.push("v".into());
        }
        if self.has_perm("sweep.command.restart", false) {
            cmds.push("restart".into());
        }
        if self.has_perm("sweep.command.report", false) {
            cmds.push("sweep".into());
        }
        for cmd in self.proxy.plugins().commands() {
            if cmd
                .permission
                .as_deref()
                .is_none_or(|p| self.has_perm(p, false))
            {
                cmds.push(cmd.name);
                cmds.extend(cmd.aliases);
            }
        }
        cmds
    }

    /// Handles proxy commands.
    async fn try_proxy_command(&mut self, p: &Packet) -> Result<CommandOutcome> {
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
            Kick,
            Reload,
            Perm,
            PluginAdmin,
            AntiCheat,
            Vanish,
            Restart,
            Sweep,
            Plugin(crate::plugins::CommandInfo),
        }

        let kind = match cmd_lower.as_str() {
            "server" => Kind::Server,
            "send" => Kind::Send,
            "glist" => Kind::Glist,
            "alert" => Kind::Alert,
            "kick" => Kind::Kick,
            "reload" => Kind::Reload,
            "perm" => Kind::Perm,
            "plugin" => Kind::PluginAdmin,
            "ac" | "anticheat" => Kind::AntiCheat,
            "vanish" | "v" => Kind::Vanish,
            "restart" => Kind::Restart,
            "sweep" => Kind::Sweep,
            _ => match self
                .proxy
                .plugins()
                .commands()
                .into_iter()
                .find(|c| c.matches(cmd_raw))
            {
                Some(c) => Kind::Plugin(c),
                None => return Ok(CommandOutcome::NotHandled),
            },
        };

        if p.id == self.ids.play_sb_signed_command {
            self.acknowledge_chat(&mut r).await?;
        }

        match kind {
            Kind::Server => {
                if !self.has_perm("sweep.command.server", true) {
                    self.message(&messages::no_permission()).await?;
                    return Ok(CommandOutcome::Continue);
                }
                let mut args = rest.split_whitespace();
                match args.next() {
                    Some(target) => {
                        if !self.proxy.has_target(target) {
                            self.message(&messages::unknown_server(target)).await?;
                            return Ok(CommandOutcome::Continue);
                        }
                        if !self.has_perm(&format!("sweep.server.{target}"), true) {
                            self.message(&messages::no_server_permission(target))
                                .await?;
                            return Ok(CommandOutcome::Continue);
                        }
                        let Some(picked) = self.proxy.pick_target(target) else {
                            self.message(&messages::unknown_server(target)).await?;
                            return Ok(CommandOutcome::Continue);
                        };
                        if picked != target
                            && !self.has_perm(&format!("sweep.server.{picked}"), true)
                        {
                            self.message(&messages::no_server_permission(&picked))
                                .await?;
                            return Ok(CommandOutcome::Continue);
                        }
                        return Ok(match self.switch_to(&picked).await? {
                            Flow::Continue => CommandOutcome::Continue,
                            Flow::Stop => CommandOutcome::Stop,
                        });
                    }
                    None => {
                        let can_see = self.can_see_vanished();
                        let cfg = self.proxy.cfg();
                        let mut entries: Vec<messages::ServerEntry<'_>> = cfg
                            .servers
                            .keys()
                            .filter(|name| self.has_perm(&format!("sweep.server.{name}"), true))
                            .map(|name| messages::ServerEntry {
                                name,
                                players: if can_see {
                                    self.proxy.server_players(name)
                                } else {
                                    self.proxy.visible_server_players(name)
                                },
                                offline: self.proxy.status(name).is_some_and(|s| s.is_offline()),
                            })
                            .collect();
                        if self.proxy.limbo_active()
                            && cfg.limbo.listed
                            && self.has_perm(&format!("sweep.server.{}", cfg.limbo.name), true)
                        {
                            entries.push(messages::ServerEntry {
                                name: &cfg.limbo.name,
                                players: if can_see {
                                    self.proxy.server_players(&cfg.limbo.name)
                                } else {
                                    self.proxy.visible_server_players(&cfg.limbo.name)
                                },
                                offline: false,
                            });
                        }
                        let msg = messages::server_list(&self.current(), &entries);
                        self.message(&msg).await?;
                    }
                }
            }
            Kind::Send => {
                if !self.has_perm("sweep.command.send", false) {
                    self.message(&messages::no_permission()).await?;
                    return Ok(CommandOutcome::Continue);
                }
                let lines = console::cmd_send(self.proxy, rest);
                if !lines.is_empty() {
                    self.message(&messages::command_lines(&lines)).await?;
                }
            }
            Kind::Glist => {
                if !self.has_perm("sweep.command.glist", false) {
                    self.message(&messages::no_permission()).await?;
                    return Ok(CommandOutcome::Continue);
                }
                let can_see = self.can_see_vanished();
                let lines = console::cmd_list_for(self.proxy, can_see);
                if !lines.is_empty() {
                    self.message(&messages::command_lines(&lines)).await?;
                }
            }
            Kind::Alert => {
                if !self.has_perm("sweep.command.alert", false) {
                    self.message(&messages::no_permission()).await?;
                    return Ok(CommandOutcome::Continue);
                }
                let lines = console::cmd_alert(self.proxy, rest);
                if !lines.is_empty() {
                    self.message(&messages::command_lines(&lines)).await?;
                }
            }
            Kind::Kick => {
                if !self.has_perm("sweep.command.kick", false) {
                    self.message(&messages::no_permission()).await?;
                    return Ok(CommandOutcome::Continue);
                }
                let lines = console::cmd_kick(self.proxy, rest);
                if !lines.is_empty() {
                    self.message(&messages::command_lines(&lines)).await?;
                }
            }
            Kind::Reload => {
                if !self.has_perm("sweep.command.reload", false) {
                    self.message(&messages::no_permission()).await?;
                    return Ok(CommandOutcome::Continue);
                }
                let lines = console::cmd_reload(self.proxy);
                if !lines.is_empty() {
                    self.message(&messages::command_lines(&lines)).await?;
                }
            }
            Kind::Perm => {
                if !self.has_perm("sweep.command.perm", false) {
                    self.message(&messages::no_permission()).await?;
                    return Ok(CommandOutcome::Continue);
                }
                let args: Vec<&str> = rest.split_whitespace().collect();
                let lines = admin::perm_command(&self.proxy.perms, &args).await;
                self.proxy.bump_perm_epoch();
                self.proxy.mark_hud_dirty();
                if !lines.is_empty() {
                    self.message(&messages::command_lines(&lines)).await?;
                }
            }
            Kind::PluginAdmin => {
                if !self.has_perm("sweep.command.plugin", false) {
                    self.message(&messages::no_permission()).await?;
                    return Ok(CommandOutcome::Continue);
                }
                let args: Vec<&str> = rest.split_whitespace().collect();
                let lines = admin::plugin_command(self.proxy, &args).await;
                if !lines.is_empty() {
                    self.message(&messages::command_lines(&lines)).await?;
                }
            }
            Kind::AntiCheat => {
                if !self.has_perm("sweep.command.anticheat", false) {
                    self.message(&messages::no_permission()).await?;
                    return Ok(CommandOutcome::Continue);
                }
                let args: Vec<&str> = rest.split_whitespace().collect();
                let lines =
                    anticheat::staff::ac_command(self.proxy, &args, Some(self.player.profile.uuid));
                if !lines.is_empty() {
                    self.message(&messages::command_lines(&lines)).await?;
                }
            }
            Kind::Vanish => {
                if !self.proxy.vanish_enabled() {
                    self.message(&messages::legacy("&cVanish is disabled."))
                        .await?;
                    return Ok(CommandOutcome::Continue);
                }
                if !self.has_perm(vanish::PERM_COMMAND, false) {
                    self.message(&messages::no_permission()).await?;
                    return Ok(CommandOutcome::Continue);
                }
                let args: Vec<&str> = rest.split_whitespace().collect();
                match args.as_slice() {
                    [] => {
                        let me = self.player.profile.uuid;
                        let next = !self.proxy.is_vanished(me);
                        self.proxy.set_vanish_online(me, next, true, false);
                    }
                    [target] => {
                        let is_self = target.eq_ignore_ascii_case(&self.player.profile.name)
                            || Uuid::parse_str(target).is_ok_and(|u| u == self.player.profile.uuid);
                        if is_self {
                            let me = self.player.profile.uuid;
                            let next = !self.proxy.is_vanished(me);
                            self.proxy.set_vanish_online(me, next, true, false);
                        } else {
                            if !self.has_perm(vanish::PERM_COMMAND_OTHERS, false) {
                                self.message(&messages::no_permission()).await?;
                                return Ok(CommandOutcome::Continue);
                            }
                            match self.proxy.toggle_vanish_target(target, None, true) {
                                Ok((name, vanished, _)) => {
                                    let msg = if vanished {
                                        format!("&7{name} is now &cvanished")
                                    } else {
                                        format!("&7{name} is now &avisible")
                                    };
                                    self.message(&messages::legacy(&msg)).await?;
                                }
                                Err(err) => {
                                    self.message(&messages::legacy(&format!("&c{err}"))).await?;
                                }
                            }
                        }
                    }
                    _ => {
                        self.message(&messages::legacy("&7Usage: /vanish [player]"))
                            .await?;
                    }
                }
            }
            Kind::Restart => {
                if !self.has_perm("sweep.command.restart", false) {
                    self.message(&messages::no_permission()).await?;
                    return Ok(CommandOutcome::Continue);
                }
                #[cfg(not(unix))]
                {
                    self.message(&messages::command_lines(&[
                        "restart is only supported on Linux and macOS".into(),
                    ]))
                    .await?;
                }
                #[cfg(unix)]
                {
                    if !self.proxy.request_restart() {
                        self.message(&messages::command_lines(&[
                            "restart is already in progress or unavailable".into(),
                        ]))
                        .await?;
                    }
                }
            }
            Kind::Sweep => {
                if !self.has_perm("sweep.command.report", false) {
                    self.message(&messages::no_permission()).await?;
                    return Ok(CommandOutcome::Continue);
                }
                let lines = crate::crash::in_game_sweep_command(self.proxy, rest);
                if !lines.is_empty() {
                    self.message(&messages::command_lines(&lines)).await?;
                }
            }
            Kind::Plugin(cmd) => {
                if let Some(perm) = &cmd.permission
                    && !self.has_perm(perm, false)
                {
                    self.message(&messages::no_permission()).await?;
                    return Ok(CommandOutcome::Continue);
                }
                let args: Vec<String> = rest.split_whitespace().map(str::to_string).collect();
                let resp = self
                    .proxy
                    .dispatch_plugin(&Event::Command {
                        player: Some(self.player_json()),
                        command: cmd.name,
                        args,
                    })
                    .await;
                if let Some(reply) = resp.reply {
                    self.message(&messages::legacy(&reply)).await?;
                }
            }
        }
        Ok(CommandOutcome::Continue)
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
                if self.proxy.limbo_active()
                    && cfg.limbo.listed
                    && cfg.limbo.name.to_lowercase().starts_with(&prefix)
                    && self.has_perm(&format!("sweep.server.{}", cfg.limbo.name), true)
                {
                    items.push((cfg.limbo.name.clone(), false));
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
                        let can_see = self.can_see_vanished();
                        let players = if can_see {
                            self.proxy.player_list()
                        } else {
                            self.proxy.visible_player_list()
                        };
                        let mut candidates: Vec<String> =
                            players.into_iter().map(|(n, _)| n).collect();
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
                        if self.proxy.limbo_active()
                            && cfg.limbo.name.to_ascii_lowercase().starts_with(&prefix)
                        {
                            targets.push(cfg.limbo.name.clone());
                        }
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
                let can_see = self.can_see_vanished();
                let players = if can_see {
                    self.proxy.player_list()
                } else {
                    self.proxy.visible_player_list()
                };
                let online: Vec<String> = players.into_iter().map(|(n, _)| n).collect();
                Some(admin::perm_suggestions(&self.proxy.perms, &online, &args))
            }
            "plugin" => {
                if !self.has_perm("sweep.command.plugin", false) {
                    return Ok(false);
                }
                Some(admin::plugin_suggestions(self.proxy, &args))
            }
            "ac" | "anticheat" => {
                if !self.has_perm("sweep.command.anticheat", false) {
                    return Ok(false);
                }
                Some(anticheat::staff::ac_suggestions(self.proxy, &args))
            }
            "kick" => {
                if !self.has_perm("sweep.command.kick", false) {
                    return Ok(false);
                }
                let prefix = args.last().copied().unwrap_or("").to_ascii_lowercase();
                let list = match args.len() {
                    1 => {
                        let can_see = self.can_see_vanished();
                        let players = if can_see {
                            self.proxy.player_list()
                        } else {
                            self.proxy.visible_player_list()
                        };
                        let mut candidates: Vec<String> =
                            players.into_iter().map(|(n, _)| n).collect();
                        candidates.sort();
                        candidates.dedup();
                        candidates
                            .into_iter()
                            .filter(|c| c.to_ascii_lowercase().starts_with(&prefix))
                            .collect()
                    }
                    _ => Vec::new(),
                };
                Some(list)
            }
            "vanish" | "v" => {
                if !self.proxy.vanish_enabled() || !self.has_perm(vanish::PERM_COMMAND, false) {
                    return Ok(false);
                }
                let list = if args.len() == 1 && self.has_perm(vanish::PERM_COMMAND_OTHERS, false) {
                    let prefix = args[0].to_ascii_lowercase();
                    let mut candidates: Vec<String> = self
                        .proxy
                        .player_list()
                        .into_iter()
                        .map(|(n, _)| n)
                        .collect();
                    candidates.sort();
                    candidates.dedup();
                    candidates
                        .into_iter()
                        .filter(|c| c.to_ascii_lowercase().starts_with(&prefix))
                        .collect()
                } else {
                    Vec::new()
                };
                Some(list)
            }
            "reload" => self.has_perm("sweep.command.reload", false).then(Vec::new),
            "glist" => self.has_perm("sweep.command.glist", false).then(Vec::new),
            "alert" => self.has_perm("sweep.command.alert", false).then(Vec::new),
            "restart" => self.has_perm("sweep.command.restart", false).then(Vec::new),
            "sweep" => self
                .has_perm("sweep.command.report", false)
                .then(|| crate::crash::sweep_suggestions(&args)),
            _ => {
                let cmd = self
                    .proxy
                    .plugins()
                    .commands()
                    .into_iter()
                    .find(|c| c.matches(cmd_raw));
                match cmd {
                    Some(c) => {
                        if let Some(perm) = &c.permission
                            && !self.has_perm(perm, false)
                        {
                            return Ok(false);
                        }
                        let resp = self
                            .proxy
                            .dispatch_plugin(&Event::TabComplete {
                                player: self.player_json(),
                                command: c.name,
                                args: args.into_iter().map(str::to_string).collect(),
                            })
                            .await;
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

    fn current_str(&self) -> &str {
        if let Some(b) = &self.backend {
            &b.name
        } else if let Some(name) = &self.in_limbo {
            name
        } else {
            ""
        }
    }

    fn current(&self) -> String {
        self.current_str().to_string()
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
            entry.limbo_fallback = if self.in_limbo.is_some() {
                self.limbo_fallback.clone()
            } else {
                None
            };
        }
        self.proxy.mark_global_dirty();
        self.proxy.mark_hud_dirty();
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

    async fn disconnect_with_reason(&mut self, text: &Text, reason: &'static str) -> Result<()> {
        self.proxy.metrics.disconnect(reason);
        self.disconnect_no_metric(text).await
    }

    async fn disconnect_no_metric(&mut self, text: &Text) -> Result<()> {
        self.proxy.metrics.kick();
        let id = match self.state {
            State::Config => self.ids.cfg_cb_disconnect,
            State::Play | State::Switching => self.ids.play_cb_disconnect,
        };
        let _ = self
            .send_client(&Packet::new(id, text.encode(self.player.protocol)))
            .await;
        self.client.flush(Duration::from_millis(500)).await;
        Ok(())
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        self.flush_metrics();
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

fn parse_chat_offset(r: &mut Reader<'_>) -> Result<i32> {
    r.i64()?; // timestamp
    r.i64()?; // salt
    if r.bool()? {
        r.bytes(256)?; // signature
    }
    r.varint()
}

fn compute_look_update(
    s: &mut SpawnedNpc,
    pos: Option<(f64, f64, f64, f32, f32)>,
    protocol: i32,
) -> Vec<Packet> {
    let target = if s.npc.look_at_players
        && let Some((px, py, pz, _, _)) = pos
    {
        npc::look_angles(&s.npc, px, py, pz)
    } else {
        None
    };
    let (yaw, pitch) = target.unwrap_or((s.npc.yaw, s.npc.pitch));
    let yb = npc::angle_byte(yaw);
    let pb = npc::angle_byte(pitch);
    if yb != s.yaw_b || pb != s.pitch_b {
        s.yaw_b = yb;
        s.pitch_b = pb;
        npc::look_packets(&s.npc, protocol, yaw, pitch)
    } else {
        Vec::new()
    }
}

/// System chat payload: component followed by the "overlay" (action bar) flag.
fn with_overlay(mut component: Vec<u8>) -> Vec<u8> {
    component.push(0);
    component
}

#[cfg(test)]
mod limbo_reconnect_tests {
    use super::*;
    use std::collections::BTreeMap;

    fn test_config() -> Config {
        Config {
            bind: String::new(),
            motd: "test".into(),
            max_players: 10,
            online_mode: false,
            prevent_proxy_connections: false,
            kick_existing_player: false,
            compression_threshold: 64,
            forwarding: crate::config::Forwarding::None,
            forwarding_secret: String::new(),
            favicon: None,
            ping_passthrough: Default::default(),
            seamless_switch: false,
            try_servers: vec!["lobbies".into()],
            servers: BTreeMap::from([
                ("lobby1".into(), "127.0.0.1:25566".into()),
                ("lobby2".into(), "127.0.0.1:25567".into()),
                ("survival".into(), "127.0.0.1:25568".into()),
                ("creative".into(), "127.0.0.1:25569".into()),
            ]),
            forced_hosts: BTreeMap::from([(
                "survival.example.com".into(),
                vec!["survival".into()],
            )]),
            proxy_protocol: false,
            proxy_protocol_trusted: Vec::new(),
            proxy_protocol_trusted_cidrs: Vec::new(),
            permissions: Default::default(),
            plugins_dir: "plugins".into(),
            plugins_auto_reload: false,
            plugins: Default::default(),
            control_socket: None,
            read_timeout_secs: 30,
            bungee_plugin_channel: true,
            accept_transfers: true,
            limits: Default::default(),
            timeouts: Default::default(),
            groups: crate::balance::GroupsConfig {
                strategy: crate::balance::Strategy::First,
                groups: BTreeMap::from([(
                    "lobbies".into(),
                    vec!["lobby1".into(), "lobby2".into()],
                )]),
            },
            metrics: Default::default(),
            limbo: Default::default(),
            floodgate: Default::default(),
            anticheat: Default::default(),
            vanish: Default::default(),
            diagnostics: Default::default(),
            favicon_data: None,
        }
    }

    #[test]
    fn pick_reconnect_prefers_previous_target_then_forced_hosts_then_try_group() {
        let cfg = test_config();

        // Prefers explicit previous target even when a `try` server also recovers.
        let fb = LimboFallback {
            target: Some("survival".into()),
            host: "play.example.com".into(),
        };
        assert_eq!(
            pick_limbo_reconnect_target(&cfg, &fb, &["lobby1".into(), "survival".into()]),
            Some("survival".into())
        );

        // Falls back to `try` group member when previous target is not in `recovered`.
        assert_eq!(
            pick_limbo_reconnect_target(&cfg, &fb, &["lobby2".into()]),
            Some("lobby2".into())
        );

        // Unrelated server recovery does not trigger reconnect.
        assert_eq!(
            pick_limbo_reconnect_target(&cfg, &fb, &["creative".into()]),
            None
        );

        // Respects forced_hosts when target is None (e.g. join_when_down).
        let fb_forced = LimboFallback {
            target: None,
            host: "survival.example.com".into(),
        };
        assert_eq!(
            pick_limbo_reconnect_target(&cfg, &fb_forced, &["lobby1".into(), "survival".into()]),
            Some("survival".into())
        );
    }
}

#[cfg(test)]
mod forwarding_hot_path_tests {
    use super::*;
    use crate::protocol::write_varint;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write as _;
    use tokio::net::TcpListener;

    fn ref_needs_inspect_cb(
        ids: &Ids,
        play: Option<&PlayTables>,
        id: i32,
        ac: bool,
        ac_world: bool,
        remap: bool,
        vanish: bool,
    ) -> bool {
        if id == ids.play_cb_login
            || id == ids.play_cb_plugin
            || id == ids.play_cb_open_screen
            || id == ids.play_cb_container_close
            || id == ids.play_cb_keepalive
            || id == ids.play_cb_player_info_update
            || id == ids.play_cb_player_info_remove
            || id == ids.play_cb_boss_bar
            || id == ids.play_cb_header_footer
            || id == ids.play_cb_display_objective
            || id == ids.play_cb_update_objectives
            || id == ids.play_cb_teams
            || id == ids.play_cb_disconnect
            || id == ids.play_cb_commands
        {
            return true;
        }
        if (id == ids.play_cb_position
            || id == ids.play_cb_abilities
            || id == ids.play_cb_game_state_change
            || id == ids.play_cb_entity_velocity
            || id == ids.play_cb_entity_effect
            || id == ids.play_cb_remove_entity_effect
            || id == ids.play_cb_update_attributes
            || id == ids.play_cb_entity_metadata
            || id == ids.play_cb_set_passengers
            || Some(id) == ids.play_cb_explosion
            || id == ids.play_cb_vehicle_move
            || id == ids.play_cb_container_set_slot
            || id == ids.play_cb_container_content
            || id == ids.play_cb_respawn
            || id == ids.play_cb_spawn_entity
            || id == ids.play_cb_rel_entity_move
            || id == ids.play_cb_entity_move_look
            || id == ids.play_cb_entity_teleport
            || Some(id) == ids.play_cb_entity_position_sync
            || id == ids.play_cb_remove_entities
            || id == ids.play_cb_held_item_slot
            || id == ids.play_cb_update_health
            || id == ids.play_cb_open_horse_window)
            && ac
        {
            return true;
        }
        if (id == ids.play_cb_map_chunk
            || id == ids.play_cb_unload_chunk
            || id == ids.play_cb_block_change
            || id == ids.play_cb_multi_block_change
            || id == ids.play_cb_update_view_position)
            && ac_world
        {
            return true;
        }
        if let Some(t) = play {
            let pp = t.pp;
            let opt = Some(id);
            if opt == pp.cb_login
                || opt == pp.cb_respawn
                || opt == pp.cb_spawn_entity
                || opt == pp.cb_spawn_entity_experience_orb
                || opt == pp.cb_entity_destroy
                || opt == pp.cb_map_chunk
                || opt == pp.cb_unload_chunk
                || opt == pp.cb_entity_effect
                || opt == pp.cb_remove_entity_effect
                || opt == pp.cb_scoreboard_objective
                || opt == pp.cb_teams
            {
                return true;
            }
            if remap && t.cb.get(id).is_some() {
                return true;
            }
            if vanish && (id == ids.play_cb_suggestions || t.cb.get(id).is_some()) {
                return true;
            }
        }
        false
    }

    fn ref_needs_inspect_sb(
        ids: &Ids,
        play: Option<&PlayTables>,
        id: i32,
        ac: bool,
        remap: bool,
    ) -> bool {
        if id == ids.play_sb_container_click
            || id == ids.play_sb_container_close
            || id == ids.play_sb_interact
            || Some(id) == ids.play_sb_attack
            || id == ids.play_sb_move_pos
            || id == ids.play_sb_move_pos_rot
            || id == ids.play_sb_config_ack
            || id == ids.play_sb_keepalive
            || id == ids.play_sb_client_info
            || id == ids.play_sb_signed_command
            || Some(id) == ids.play_sb_unsigned_command
            || id == ids.play_sb_suggestions_request
            || id == ids.play_sb_chat
            || id == ids.play_sb_plugin
        {
            return true;
        }
        if (id == ids.play_sb_move_rot
            || id == ids.play_sb_move_ground
            || id == ids.play_sb_teleport_confirm
            || id == ids.play_sb_pong
            || id == ids.play_sb_vehicle_move
            || id == ids.play_sb_use_item
            || Some(id) == ids.play_sb_held_item_slot
            || id == ids.play_sb_player_action
            || id == ids.play_sb_use_item_on
            || id == ids.play_sb_entity_action
            || Some(id) == ids.play_sb_player_input
            || Some(id) == ids.play_sb_swing)
            && ac
        {
            return true;
        }
        if remap && play.is_some_and(|t| t.sb.get(id).is_some()) {
            return true;
        }
        false
    }

    #[test]
    fn inspect_tables_match_reference_predicate_all_versions() {
        for proto in versions::MIN_PROTOCOL..=versions::MAX_PROTOCOL {
            let ids = versions::ids(proto).expect("supported protocol");
            let play = packets::play_packets(proto).map(|pp| PlayTables {
                pp,
                cb: LayoutTable::new(pp.cb_entity),
                sb: LayoutTable::new(pp.sb_entity),
            });
            let cb_table = build_cb_inspect_table(&ids, play.as_ref());
            let sb_table = build_sb_inspect_table(&ids, play.as_ref());

            for id in 0..256i32 {
                let cb_mask = cb_table[id as usize];
                let sb_mask = sb_table[id as usize];
                for ac in [false, true] {
                    for ac_world in [false, true] {
                        for remap in [false, true] {
                            for vanish in [false, true] {
                                let got_cb = (cb_mask & CB_ALWAYS) != 0
                                    || ((cb_mask & CB_ANTICHEAT) != 0 && ac)
                                    || ((cb_mask & CB_AC_WORLD) != 0 && ac_world)
                                    || ((cb_mask & CB_ENTITY_REWRITE) != 0 && (remap || vanish))
                                    || ((cb_mask & CB_VANISH_SUGGEST) != 0 && vanish);
                                let exp_cb = ref_needs_inspect_cb(
                                    &ids,
                                    play.as_ref(),
                                    id,
                                    ac,
                                    ac_world,
                                    remap,
                                    vanish,
                                );
                                assert_eq!(
                                    got_cb, exp_cb,
                                    "cb_inspect mismatch proto={proto} id=0x{id:02X} ac={ac} ac_world={ac_world} remap={remap} vanish={vanish}"
                                );
                            }
                            let got_sb = (sb_mask & SB_ALWAYS) != 0
                                || ((sb_mask & SB_ANTICHEAT) != 0 && ac)
                                || ((sb_mask & SB_ENTITY_REWRITE) != 0 && remap);
                            let exp_sb = ref_needs_inspect_sb(&ids, play.as_ref(), id, ac, remap);
                            assert_eq!(
                                got_sb, exp_sb,
                                "sb_inspect mismatch proto={proto} id=0x{id:02X} ac={ac} remap={remap}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn proxy_reload_updates_atomic_anticheat_flags() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("sweep.toml");
        std::fs::write(
            &cfg_path,
            r#"
bind = "127.0.0.1:0"
motd = "test"
max_players = 10
online_mode = false
compression_threshold = 256
forwarding = "none"
try = ["lobby"]
[servers]
lobby = "127.0.0.1:25566"
[anticheat]
enabled = false
world_tracking = false
"#,
        )
        .unwrap();
        let cfg = Config::load(&cfg_path).unwrap();
        let perms = Arc::new(
            Permissions::open(
                &crate::perms::PermissionsConfig {
                    storage: "sqlite:perms.db".into(),
                    ..Default::default()
                },
                dir.path(),
            )
            .await
            .unwrap(),
        );
        let proxy = Proxy::new(cfg, Some(cfg_path.clone()), perms).unwrap();
        assert!(!proxy.anticheat_enabled_fast());
        assert!(!proxy.ac_world_tracking_fast());
        assert_eq!(proxy.cfg_epoch(), 0);

        std::fs::write(
            &cfg_path,
            r#"
bind = "127.0.0.1:0"
motd = "test"
max_players = 10
online_mode = false
compression_threshold = 256
forwarding = "none"
try = ["lobby"]
[servers]
lobby = "127.0.0.1:25566"
[anticheat]
enabled = true
world_tracking = true
"#,
        )
        .unwrap();
        proxy.reload().unwrap();
        assert!(proxy.anticheat_enabled_fast());
        assert!(proxy.ac_world_tracking_fast());
        assert_eq!(proxy.cfg_epoch(), 1);

        // Kill switch disables anticheat_enabled_fast/ac_world_tracking_fast immediately.
        proxy.set_feature_enabled(Feature::AntiCheat, false);
        assert!(!proxy.anticheat_enabled_fast());
        assert!(!proxy.ac_world_tracking_fast());
        proxy.set_feature_enabled(Feature::AntiCheat, true);
        assert!(proxy.anticheat_enabled_fast());
        assert!(proxy.ac_world_tracking_fast());
    }

    fn encode_level9_compressed_frame(id: i32, payload: &[u8]) -> Vec<u8> {
        let mut body = Vec::with_capacity(payload.len() + 5);
        write_varint(&mut body, id);
        body.extend_from_slice(payload);
        let mut inner = Vec::new();
        write_varint(&mut inner, body.len() as i32);
        let mut enc = ZlibEncoder::new(inner, Compression::best());
        enc.write_all(&body).unwrap();
        let inner = enc.finish().unwrap();
        let mut wire = Vec::new();
        write_varint(&mut wire, inner.len() as i32);
        wire.extend_from_slice(&inner);
        wire
    }

    fn make_play_login(ids: &Ids, entity_id: i32) -> Packet {
        let mut w = Writer::new();
        w.bytes(&entity_id.to_be_bytes())
            .bool(false)
            .varint(1)
            .string("minecraft:overworld")
            .varint(20)
            .varint(10)
            .varint(10)
            .bool(false)
            .bool(true)
            .bool(false)
            .varint(0)
            .string("minecraft:overworld")
            .bytes(&0i64.to_be_bytes())
            .bytes(&[0u8, 255u8])
            .bool(false)
            .bool(false)
            .bool(false)
            .varint(0)
            .bool(false);
        w.packet(ids.play_cb_login)
    }

    async fn accept_simple_backend(
        listener: &TcpListener,
        ids: Ids,
        threshold: i32,
        entity_id: i32,
    ) -> Conn {
        let (s, _) = listener.accept().await.unwrap();
        let mut c = Conn::new(s);
        let _hs = c.read().await.unwrap();
        let _start = c.read().await.unwrap();
        if threshold >= 0 {
            let mut w = Writer::new();
            w.varint(threshold);
            c.send(&w.packet(0x03)).await.unwrap();
            c.set_compression(threshold);
        }
        c.send(&Packet::new(0x02, vec![])).await.unwrap();
        assert_eq!(c.read().await.unwrap().id, 0x03);
        c.send(&Packet::new(ids.cfg_cb_registry, b"same-reg".to_vec()))
            .await
            .unwrap();
        c.send(&Packet::new(ids.cfg_cb_finish, vec![]))
            .await
            .unwrap();
        loop {
            if c.read().await.unwrap().id == ids.cfg_sb_finish_ack {
                break;
            }
        }
        c.send(&make_play_login(&ids, entity_id)).await.unwrap();
        c.send(&Packet::new(ids.play_cb_commands, vec![1, 0, 0, 0]))
            .await
            .unwrap();
        c
    }

    async fn start_forwarding_test_proxy(
        threshold: i32,
        anticheat: crate::anticheat::AntiCheatConfig,
        servers: BTreeMap<String, String>,
        plugin_wasm: Option<(&str, Vec<u8>)>,
    ) -> (SocketAddr, Arc<Proxy>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let first = servers.keys().next().unwrap().clone();
        let mut cfg = Config {
            bind: String::new(),
            motd: "test".into(),
            max_players: 10,
            online_mode: false,
            prevent_proxy_connections: false,
            kick_existing_player: false,
            compression_threshold: threshold,
            forwarding: crate::config::Forwarding::None,
            forwarding_secret: String::new(),
            favicon: None,
            ping_passthrough: Default::default(),
            seamless_switch: true,
            try_servers: vec![first],
            servers,
            forced_hosts: BTreeMap::new(),
            proxy_protocol: false,
            proxy_protocol_trusted: Vec::new(),
            proxy_protocol_trusted_cidrs: Vec::new(),
            favicon_data: None,
            permissions: Default::default(),
            plugins_dir: dir.path().join("plugins").to_string_lossy().into_owned(),
            plugins_auto_reload: false,
            control_socket: None,
            read_timeout_secs: 30,
            bungee_plugin_channel: true,
            accept_transfers: true,
            limits: crate::limits::LimitsConfig {
                exempt: vec!["127.0.0.0/8".into(), "::1".into()],
                ..Default::default()
            },
            timeouts: Default::default(),
            plugins: Default::default(),
            groups: Default::default(),
            metrics: Default::default(),
            limbo: Default::default(),
            floodgate: Default::default(),
            anticheat,
            vanish: Default::default(),
            diagnostics: Default::default(),
        };
        cfg.prepare(Path::new(".")).unwrap();
        let perms = Arc::new(
            Permissions::open(
                &crate::perms::PermissionsConfig {
                    storage: "sqlite:perms.db".into(),
                    ..Default::default()
                },
                dir.path(),
            )
            .await
            .unwrap(),
        );
        let proxy = Arc::new(Proxy::new(cfg, None, perms).unwrap());
        if let Some((fname, wasm)) = plugin_wasm {
            let pdir = dir.path().join("plugins");
            std::fs::create_dir_all(&pdir).unwrap();
            std::fs::write(pdir.join(fname), wasm).unwrap();
            let plugins = Plugins::load_dir(&pdir, proxy.clone()).unwrap();
            proxy.set_plugins(plugins);
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let p_accept = proxy.clone();
        tokio::spawn(async move {
            while let Ok((s, a)) = listener.accept().await {
                let p = p_accept.clone();
                tokio::spawn(async move {
                    let _ = handle(p, s, a).await;
                });
            }
        });
        (addr, proxy, dir)
    }

    async fn connect_client_play(addr: SocketAddr, ids: Ids, threshold: i32, name: &str) -> Conn {
        let mut c = Conn::new(TcpStream::connect(addr).await.unwrap());
        let mut w = Writer::new();
        w.varint(767).string("localhost").u16(25565).varint(2);
        c.send(&w.packet(0x00)).await.unwrap();
        let mut w = Writer::new();
        w.string(name).uuid(&Uuid::from_u128(77));
        c.send(&w.packet(0x00)).await.unwrap();
        if threshold >= 0 {
            let comp = c.read().await.unwrap();
            assert_eq!(comp.id, 0x03);
            c.set_compression(comp.reader().varint().unwrap());
        }
        assert_eq!(c.read().await.unwrap().id, 0x02);
        c.send(&Packet::new(0x03, vec![])).await.unwrap();
        loop {
            if c.read().await.unwrap().id == ids.cfg_cb_finish {
                break;
            }
        }
        c.send(&Packet::new(ids.cfg_sb_finish_ack, vec![]))
            .await
            .unwrap();
        loop {
            if c.read().await.unwrap().id == ids.play_cb_commands {
                break;
            }
        }
        c
    }

    /// WAT plugin subscribing to `chat`: cancels any message containing `'!'` with a custom
    /// reply and allows other chat messages through unchanged.
    fn chat_filter_plugin_wasm() -> Vec<u8> {
        let manifest = r#"{"abi":1,"name":"chatfilter","version":"1.0.0","events":["chat"]}"#;
        let cancel_resp = r#"{"cancel":"blocked by plugin"}"#;
        let allow_resp = r#"{}"#;
        let src = format!(
            r#"
            (module
                (memory (export "memory") 1)
                (global $heap (mut i32) (i32.const 4096))
                (data (i32.const 16) "{m_esc}")
                (data (i32.const 512) "{c_esc}")
                (data (i32.const 768) "{a_esc}")
                (func $pack (param $p i32) (param $l i32) (result i64)
                    (i64.or (i64.shl (i64.extend_i32_u (local.get $p)) (i64.const 32))
                            (i64.extend_i32_u (local.get $l))))
                (func (export "sweep_alloc") (param $len i32) (result i32)
                    (local $p i32)
                    (local.set $p (global.get $heap))
                    (global.set $heap (i32.add (local.get $p) (local.get $len)))
                    (local.get $p))
                (func (export "sweep_free") (param i32) (param i32))
                (func (export "sweep_init") (result i64)
                    (call $pack (i32.const 16) (i32.const {m_len})))
                (func (export "sweep_event") (param $ptr i32) (param $len i32) (result i64)
                    ;; Look for '!' (ASCII 33) in event JSON to cancel.
                    (local $i i32)
                    (block $done
                        (loop $loop
                            (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
                            (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (local.get $i))) (i32.const 33))
                                (then (return (call $pack (i32.const 512) (i32.const {c_len})))))
                            (local.set $i (i32.add (local.get $i) (i32.const 1)))
                            (br $loop)))
                    (call $pack (i32.const 768) (i32.const {a_len}))))
            "#,
            m_esc = manifest.replace('"', "\\\""),
            m_len = manifest.len(),
            c_esc = cancel_resp.replace('"', "\\\""),
            c_len = cancel_resp.len(),
            a_esc = allow_resp.replace('"', "\\\""),
            a_len = allow_resp.len(),
        );
        wat::parse_str(&src).unwrap()
    }

    #[tokio::test]
    async fn e2e_forwarding_byte_identical_entity_remap_and_plugin_chat() {
        let ids = versions::ids(767).unwrap();
        let l_a = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let l_b = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_a = l_a.local_addr().unwrap().to_string();
        let addr_b = l_b.local_addr().unwrap().to_string();

        let (proxy_addr, proxy, _dir) = start_forwarding_test_proxy(
            256,
            Default::default(),
            BTreeMap::from([("a".into(), addr_a), ("b".into(), addr_b)]),
            Some(("chatfilter.wasm", chat_filter_plugin_wasm())),
        )
        .await;

        // Prepare level-9 compressed chunk and uninspected packet to verify verbatim wire bytes.
        let mut chunk_payload = Vec::with_capacity(4096);
        chunk_payload.extend_from_slice(&12i32.to_be_bytes());
        chunk_payload.extend_from_slice(&(-34i32).to_be_bytes());
        chunk_payload.resize(4096, 0x5A);
        let chunk_wire = encode_level9_compressed_frame(ids.play_cb_map_chunk, &chunk_payload);
        let chunk_wire_b = chunk_wire.clone();

        let b_a_task = tokio::spawn(async move {
            let mut b = accept_simple_backend(&l_a, ids, 256, 10).await;
            // Send a burst of 20 small entity movement packets + 1 level-9 compressed chunk.
            for i in 0..20i32 {
                let mut w = Writer::new();
                w.varint(500 + i).bytes(&[0, 16, 0, 0, 0, 8, 1]);
                b.writer
                    .queue(&w.packet(ids.play_cb_rel_entity_move))
                    .await
                    .unwrap();
            }
            b.writer.flush().await.unwrap();
            b.writer.write_raw_test_bytes(&chunk_wire_b).await;

            // Expect client's move_pos_rot (unmodified fast path) and allowed chat ("hello").
            let mv = b.read().await.unwrap();
            assert_eq!(mv.id, ids.play_sb_move_pos_rot);
            assert_eq!(mv.data.len(), 33);

            let chat = b.read().await.unwrap();
            assert_eq!(chat.id, ids.play_sb_chat);
            assert_eq!(chat.reader().string(256).unwrap(), "hello");
            b
        });

        let b_b_task = tokio::spawn(async move {
            let mut b = accept_simple_backend(&l_b, ids, 256, 999).await;
            // Send entity move for the player's server entity ID (999) -> must remap to 10!
            let mut w = Writer::new();
            w.varint(999).bytes(&[0, 32, 0, 0, 0, 16, 1]);
            b.send(&w.packet(ids.play_cb_rel_entity_move))
                .await
                .unwrap();
            // Send entity move for unrelated entity (42) -> must stay 42!
            let mut w = Writer::new();
            w.varint(42).bytes(&[0, 8, 0, 0, 0, 4, 1]);
            b.send(&w.packet(ids.play_cb_rel_entity_move))
                .await
                .unwrap();
            // Read serverbound entity_action targeting client entity 10 -> must remap to 999!
            let sb = b.read().await.unwrap();
            assert_eq!(sb.id, ids.play_sb_entity_action);
            assert_eq!(sb.reader().varint().unwrap(), 999);
            b
        });

        let mut c = connect_client_play(proxy_addr, ids, 256, "Alice").await;

        // 1. Verify burst of 20 entity moves arrived in exact order with exact bytes.
        for i in 0..20i32 {
            let p = c.read().await.unwrap();
            assert_eq!(p.id, ids.play_cb_rel_entity_move);
            let mut r = p.reader();
            assert_eq!(r.varint().unwrap(), 500 + i);
            assert_eq!(r.remaining(), &[0, 16, 0, 0, 0, 8, 1]);
        }

        // 2. Verify compressed chunk arrived with byte-identical level-9 wire bytes!
        let got_chunk = c.reader.read_raw().await.unwrap().unwrap();
        assert_eq!(got_chunk.id, ids.play_cb_map_chunk);
        assert_eq!(got_chunk.raw_frame(), &chunk_wire[..]);

        // 3. Send client movement (fast-path zero-copy) and verify tracked position updates.
        let mut mv = Writer::new();
        mv.bytes(&12.5f64.to_be_bytes())
            .bytes(&70.0f64.to_be_bytes())
            .bytes(&(-8.25f64).to_be_bytes())
            .bytes(&90.0f32.to_be_bytes())
            .bytes(&15.0f32.to_be_bytes())
            .bool(true);
        c.send(&mv.packet(ids.play_sb_move_pos_rot)).await.unwrap();

        // 4. Send blocked chat ("block!") -> plugin cancels and sends system chat reply;
        //    then send allowed chat ("hello") -> reaches backend intact!
        let mut blocked = Writer::new();
        blocked
            .string("block!")
            .bytes(&0i64.to_be_bytes())
            .bytes(&0i64.to_be_bytes())
            .bool(false)
            .varint(0)
            .bytes(&[0, 0, 0]);
        c.send(&blocked.packet(ids.play_sb_chat)).await.unwrap();

        let reply = c.read().await.unwrap();
        assert_eq!(reply.id, ids.play_cb_system_chat);
        assert!(
            reply
                .data
                .windows(b"blocked by plugin".len())
                .any(|w| w == b"blocked by plugin")
        );

        let mut allowed = Writer::new();
        allowed
            .string("hello")
            .bytes(&0i64.to_be_bytes())
            .bytes(&0i64.to_be_bytes())
            .bool(false)
            .varint(0)
            .bytes(&[0, 0, 0]);
        c.send(&allowed.packet(ids.play_sb_chat)).await.unwrap();

        let _b_a = b_a_task.await.unwrap();

        // Verify fast-path move updated player position on Proxy.
        let pos = {
            let players = proxy.players.lock().unwrap();
            let entry = players.values().find(|p| p.name == "Alice").unwrap();
            entry.position.lock().unwrap().clone().unwrap()
        };
        assert_eq!(
            (pos.x, pos.y, pos.z, pos.yaw, pos.pitch),
            (12.5, 70.0, -8.25, 90.0, 15.0)
        );

        // 5. Switch seamlessly to server "b" (entity id 999) and verify entity ID remapping!
        proxy.control("Alice", Control::Send("b".into()));
        // Drain swap packets until we see the remapped entity moves from server b.
        let mut remapped_self = false;
        let mut kept_other = false;
        while !(remapped_self && kept_other) {
            let p = c.read().await.unwrap();
            if p.id == ids.play_cb_rel_entity_move {
                let eid = p.reader().varint().unwrap();
                if eid == 10 {
                    remapped_self = true;
                } else if eid == 42 {
                    kept_other = true;
                }
            }
        }
        // Send serverbound entity_action with client entity ID 10 -> backend b asserts it gets 999.
        let mut act = Writer::new();
        act.varint(10).varint(0).varint(0);
        c.send(&act.packet(ids.play_sb_entity_action))
            .await
            .unwrap();
        let _b_b = b_b_task.await.unwrap();
    }

    #[tokio::test]
    async fn e2e_anticheat_drops_bad_packet_and_forwards_valid_move() {
        let ids = versions::ids(767).unwrap();
        let l_a = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_a = l_a.local_addr().unwrap().to_string();

        let ac_cfg = crate::anticheat::AntiCheatConfig {
            enabled: true,
            ..Default::default()
        };
        let (proxy_addr, _proxy, _dir) =
            start_forwarding_test_proxy(256, ac_cfg, BTreeMap::from([("a".into(), addr_a)]), None)
                .await;

        let b_task = tokio::spawn(async move {
            let mut b = accept_simple_backend(&l_a, ids, 256, 10).await;
            // Expect ONLY the valid move_pos_rot; the invalid held_item_slot (99) must be dropped!
            let p = b.read().await.unwrap();
            assert_eq!(p.id, ids.play_sb_move_pos_rot);
            let x = f64::from_be_bytes(p.data[0..8].try_into().unwrap());
            let pitch = f32::from_be_bytes(p.data[28..32].try_into().unwrap());
            assert_eq!(x, 5.0);
            assert_eq!(pitch, 10.0);
            b
        });

        let mut c = connect_client_play(proxy_addr, ids, 256, "Bob").await;

        // Invalid out-of-range hotbar slot (99, valid is 0..=8) -> bad_packets drops it.
        // This packet is `SB_ANTICHEAT`-only, verifying our bitmask table routes it when enabled.
        let slot_id = ids.play_sb_held_item_slot.unwrap();
        c.send(&Packet::new(slot_id, 99i16.to_be_bytes().to_vec()))
            .await
            .unwrap();

        // Valid movement packet immediately after -> must reach backend intact.
        let mut good = Writer::new();
        good.bytes(&5.0f64.to_be_bytes())
            .bytes(&64.0f64.to_be_bytes())
            .bytes(&2.0f64.to_be_bytes())
            .bytes(&45.0f32.to_be_bytes())
            .bytes(&10.0f32.to_be_bytes())
            .bool(true);
        c.send(&good.packet(ids.play_sb_move_pos_rot))
            .await
            .unwrap();

        let _b = b_task.await.unwrap();
    }

    #[tokio::test]
    async fn stalled_client_writer_never_blocks_control_kick_or_reads() {
        let ids = versions::ids(767).unwrap();
        let l_a = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_a = l_a.local_addr().unwrap().to_string();

        // Large send buffer (8 MiB) so moderate backpressure keeps `client.has_pending() == true`
        // without disconnecting via BufferExceeded, proving control_rx still fires promptly.
        let (proxy_addr, proxy, _dir) = start_forwarding_test_proxy(
            256,
            Default::default(),
            BTreeMap::from([("a".into(), addr_a)]),
            None,
        )
        .await;

        let b_task = tokio::spawn(async move {
            let mut b = accept_simple_backend(&l_a, ids, 256, 10).await;
            // Fill client's TCP receive buffer + proxy TCP send buffer with ~1 MiB of uninspected
            // incompressible frames so proxy's client writer enters WouldBlock backpressure.
            let mut payload = vec![0u8; 8 * 1024];
            for (i, byte) in payload.iter_mut().enumerate() {
                *byte = ((i.wrapping_mul(131) ^ (i >> 3)) & 0xFF) as u8;
            }
            let pkt = Packet::new(0x55, payload);
            for _ in 0..128 {
                if b.send(&pkt).await.is_err() {
                    break;
                }
            }
            b
        });

        let c = connect_client_play(proxy_addr, ids, 256, "StalledCtrl").await;
        // Stop reading on `c` while keeping socket open, wait briefly for backpressure to build.
        let _hold_open = c;
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(proxy.online(), 1);

        // Sending Control::Kick must disconnect the stalled player immediately (not stall behind writes).
        proxy.control("StalledCtrl", Control::Kick(messages::legacy("kicked")));
        let mut gone = false;
        for _ in 0..80 {
            if proxy.online() == 0 {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            gone,
            "stalled client writer must not block Control::Kick from terminating session"
        );
        assert!(proxy.metrics.disconnect_count("operator_kick") >= 1);
        let _ = b_task.await;
    }
}
