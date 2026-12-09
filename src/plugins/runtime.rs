//! Wasmi runtime wrapper, dedicated per-plugin worker threads, host-call bridge,
//! and inter-plugin `call`/`emit` dispatch.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::oneshot;
use wasmi::{
    AsContext, Caller, Config, Engine, Extern, Instance, Linker, Memory, Module, Store,
    StoreLimits, StoreLimitsBuilder, TrapCode, TypedFunc,
};

use super::{CommandInfo, Event, Host, PluginInfo, PluginsConfig, Response};

/// Fuel budget granted to every `sweep_init` and `sweep_event` call.
pub(super) const FUEL_PER_CALL: u64 = 50_000_000;

/// Linear memory limit per plugin (64 MiB).
pub(super) const MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;

/// Maximum consecutive failures before a plugin is disabled.
const MAX_CONSECUTIVE_FAILURES: u32 = 5;

/// Minimum interval between timeout warning logs for the same plugin.
const TIMEOUT_LOG_INTERVAL: Duration = Duration::from_secs(60);

/// Maximum channel name length for `emit` / `custom:*` events.
const MAX_CUSTOM_CHANNEL_LEN: usize = 128;

/// Built-in Sweep command names that plugins may not override.
const RESERVED_COMMANDS: &[&str] = &[
    "server",
    "send",
    "glist",
    "alert",
    "kick",
    "reload",
    "perm",
    "plugin",
    "restart",
    "ac",
    "anticheat",
    "vanish",
    "v",
];

static NEXT_PLUGIN_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_instance_id() -> u64 {
    NEXT_PLUGIN_INSTANCE_ID.fetch_add(1, Ordering::Relaxed)
}

/// Snapshot of loaded plugins, runtime settings, and active cross-thread call edges,
/// passed into each plugin job so inter-plugin `call` and `emit` ops work from any
/// plugin worker thread without holding permanent `Arc` cycles.
pub(super) struct PluginRegistry {
    pub(super) plugins: Vec<Arc<LoadedPlugin>>,
    pub(super) config: PluginsConfig,
    pub(super) call_graph: Arc<Mutex<HashMap<String, String>>>,
}

impl PluginRegistry {
    pub(super) fn empty(config: PluginsConfig) -> Arc<Self> {
        Arc::new(Self {
            plugins: Vec::new(),
            config,
            call_graph: Arc::new(Mutex::new(HashMap::new())),
        })
    }
}

/// Context bound into [`PluginState`] for the duration of a single `sweep_init` or
/// `sweep_event` invocation on the plugin's dedicated worker thread.
struct CallContext {
    host: Arc<dyn Host>,
    registry: Arc<PluginRegistry>,
    call_stack: Vec<String>,
    deadline: Option<Instant>,
}

/// Per-instance store data seen by host imports.
pub(super) struct PluginState {
    name: String,
    limits: StoreLimits,
    ctx: Option<CallContext>,
}

/// RAII guard binding a [`CallContext`] into `Store<PluginState>` for a single call.
struct CallGuard<'a> {
    store: &'a mut Store<PluginState>,
}

impl<'a> CallGuard<'a> {
    fn new(store: &'a mut Store<PluginState>, ctx: CallContext) -> Self {
        store.data_mut().ctx = Some(ctx);
        Self { store }
    }
}

impl Drop for CallGuard<'_> {
    fn drop(&mut self) {
        self.store.data_mut().ctx = None;
    }
}

/// RAII guard removing a plugin's active outgoing edge from `call_graph` when an
/// inter-plugin `call` returns or unwinds.
struct CallGraphGuard {
    graph: Arc<Mutex<HashMap<String, String>>>,
    caller: String,
}

impl Drop for CallGraphGuard {
    fn drop(&mut self) {
        self.graph
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.caller);
    }
}

/// Deserialized plugin manifest returned by `sweep_init`.
#[derive(Debug, Deserialize)]
struct RawManifest {
    abi: u32,
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    events: Vec<String>,
    #[serde(default)]
    commands: Vec<CommandInfo>,
    #[serde(default)]
    channels: Vec<String>,
    #[serde(default)]
    console: bool,
    #[serde(default)]
    permissions: bool,
    #[serde(default)]
    http: Vec<String>,
    #[serde(default)]
    limbo: bool,
    #[serde(default)]
    exports: Vec<String>,
    #[serde(default)]
    depends: Vec<String>,
    #[serde(default)]
    soft_depends: Vec<String>,
}

/// Mutable runtime state owned exclusively by the plugin's dedicated OS thread.
struct PluginRuntime {
    instance: Option<PluginInstance>,
    failures: u32,
    enabled: bool,
}

/// Live wasmi store, instance, and typed exports for one plugin instantiation.
struct PluginInstance {
    store: Store<PluginState>,
    _instance: Instance,
    memory: Memory,
    sweep_alloc: TypedFunc<i32, i32>,
    sweep_free: Option<TypedFunc<(i32, i32), ()>>,
    sweep_event: TypedFunc<(i32, i32), i64>,
}

/// Outcome of executing one event on a plugin worker thread.
#[derive(Debug)]
pub(super) enum InvokeOutcome {
    /// Plugin executed without error and returned an optional parsed response.
    Ok(Option<Box<Response>>),
    /// Plugin trapped, exhausted fuel, returned invalid JSON, or was disabled.
    Failed,
    /// Event was cancelled before execution (plugin unloaded/reloaded or deadline passed).
    Cancelled,
}

/// Error returned when a job cannot be enqueued onto a plugin's bounded channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EnqueueError {
    Full,
    Closed,
}

enum ReplyChannel {
    Async(oneshot::Sender<InvokeOutcome>),
    Sync(std_mpsc::SyncSender<InvokeOutcome>),
    None,
}

impl ReplyChannel {
    fn send(self, outcome: InvokeOutcome) {
        match self {
            Self::Async(tx) => {
                let _ = tx.send(outcome);
            }
            Self::Sync(tx) => {
                let _ = tx.send(outcome);
            }
            Self::None => {}
        }
    }
}

enum PluginJob {
    Event {
        event_bytes: Vec<u8>,
        host: Arc<dyn Host>,
        registry: Arc<PluginRegistry>,
        call_stack: Vec<String>,
        deadline: Option<Instant>,
        reply: ReplyChannel,
    },
    Flush {
        reply: ReplyChannel,
    },
    Wake,
}

struct DisableShutdownJob {
    event_bytes: Option<Vec<u8>>,
    host: Arc<dyn Host>,
    registry: Arc<PluginRegistry>,
    done: oneshot::Sender<()>,
}

struct WorkerShared {
    name: String,
    engine: Engine,
    linker: Linker<PluginState>,
    module: Module,
    enabled: Arc<AtomicBool>,
    queue_depth: Arc<AtomicUsize>,
    cancelled: Arc<AtomicBool>,
    shutdown_disable: Arc<Mutex<Option<DisableShutdownJob>>>,
}

/// One loaded WebAssembly plugin backed by a dedicated OS worker thread and bounded queue.
pub(super) struct LoadedPlugin {
    pub(super) id: u64,
    pub(super) file_name: String,
    pub(super) file_stamp: Option<(SystemTime, u64)>,
    pub(super) name: String,
    pub(super) version: String,
    pub(super) events: Vec<String>,
    pub(super) commands: Vec<CommandInfo>,
    pub(super) channels: Vec<String>,
    pub(super) console: bool,
    pub(super) permissions: bool,
    http: Vec<String>,
    pub(super) limbo: bool,
    pub(super) exports: Vec<String>,
    pub(super) depends: Vec<String>,
    pub(super) soft_depends: Vec<String>,
    enabled: Arc<AtomicBool>,
    accepting: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    queue_depth: Arc<AtomicUsize>,
    tx: std_mpsc::SyncSender<PluginJob>,
    shutdown_disable: Arc<Mutex<Option<DisableShutdownJob>>>,
    last_timeout_log: Mutex<(Option<Instant>, u64)>,
}

impl Drop for LoadedPlugin {
    fn drop(&mut self) {
        self.accepting.store(false, Ordering::Release);
        self.cancelled.store(true, Ordering::Release);
        let _ = self.tx.try_send(PluginJob::Wake);
    }
}

enum EventCallError {
    Trap(anyhow::Error),
    Other(anyhow::Error),
}

impl EventCallError {
    fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::Trap(err) | Self::Other(err) => err,
        }
    }
}

/// Builds the shared wasmi [`Engine`] with fuel metering enabled.
pub(super) fn build_engine() -> Engine {
    let mut config = Config::default();
    config.consume_fuel(true);
    config.compilation_mode(wasmi::CompilationMode::Eager);
    Engine::new(&config)
}

/// Builds the [`Linker`] containing only `sweep.host_call` and `sweep.log`.
pub(super) fn build_linker(engine: &Engine) -> Result<Linker<PluginState>> {
    let mut linker = Linker::new(engine);
    linker
        .func_wrap("sweep", "host_call", host_call)
        .context("failed to register sweep.host_call")?;
    linker
        .func_wrap("sweep", "log", host_log)
        .context("failed to register sweep.log")?;
    Ok(linker)
}

impl PluginInstance {
    /// Instantiates `module` with fresh store limits and fuel, runs `sweep_init`,
    /// and validates the manifest ABI version.
    fn instantiate(
        engine: &Engine,
        linker: &Linker<PluginState>,
        module: &Module,
        plugin_label: &str,
        host: Arc<dyn Host>,
        config: PluginsConfig,
    ) -> Result<(Self, RawManifest)> {
        let state = PluginState {
            name: plugin_label.to_string(),
            limits: StoreLimitsBuilder::new()
                .memory_size(MEMORY_LIMIT_BYTES)
                .memories(1)
                .build(),
            ctx: None,
        };
        let mut store = Store::new(engine, state);
        store.limiter(|s| &mut s.limits);
        store.set_fuel(FUEL_PER_CALL)?;

        let init_ctx = || CallContext {
            host: Arc::clone(&host),
            registry: PluginRegistry::empty(config.clone()),
            call_stack: vec![plugin_label.to_string()],
            deadline: None,
        };

        let instance = {
            let guard = CallGuard::new(&mut store, init_ctx());
            linker
                .instantiate_and_start(&mut *guard.store, module)
                .with_context(|| format!("failed to instantiate plugin `{plugin_label}`"))?
        };

        let memory = instance
            .get_memory(&store, "memory")
            .ok_or_else(|| anyhow!("plugin `{plugin_label}` missing exported `memory`"))?;
        let sweep_alloc = instance
            .get_typed_func::<i32, i32>(&store, "sweep_alloc")
            .with_context(|| format!("plugin `{plugin_label}` missing or invalid `sweep_alloc`"))?;
        let sweep_free = match instance.get_export(&store, "sweep_free") {
            Some(_) => Some(
                instance
                    .get_typed_func::<(i32, i32), ()>(&store, "sweep_free")
                    .with_context(|| {
                        format!("plugin `{plugin_label}` has invalid `sweep_free` signature")
                    })?,
            ),
            None => None,
        };
        let sweep_init = instance
            .get_typed_func::<(), i64>(&store, "sweep_init")
            .with_context(|| format!("plugin `{plugin_label}` missing or invalid `sweep_init`"))?;
        let sweep_event = instance
            .get_typed_func::<(i32, i32), i64>(&store, "sweep_event")
            .with_context(|| format!("plugin `{plugin_label}` missing or invalid `sweep_event`"))?;

        store.set_fuel(FUEL_PER_CALL)?;
        let manifest_bytes = {
            let guard = CallGuard::new(&mut store, init_ctx());
            let packed = sweep_init
                .call(&mut *guard.store, ())
                .with_context(|| format!("`sweep_init` failed in `{plugin_label}`"))?;
            let (ptr, len) = unpack_ptr(packed).ok_or_else(|| {
                anyhow!("`sweep_init` returned null manifest pointer in `{plugin_label}`")
            })?;
            let bytes =
                read_guest_bytes(&memory, &*guard.store, ptr as i32, len as i32).map_err(|_| {
                    anyhow!(
                        "`sweep_init` returned out-of-bounds manifest pointer in `{plugin_label}`"
                    )
                })?;
            if let Some(free_fn) = sweep_free {
                free_fn
                    .call(&mut *guard.store, (ptr as i32, len as i32))
                    .with_context(|| {
                        format!("`sweep_free` failed after init in `{plugin_label}`")
                    })?;
            }
            bytes
        };

        let manifest: RawManifest = serde_json::from_slice(&manifest_bytes)
            .with_context(|| format!("invalid manifest JSON in `{plugin_label}`"))?;

        if manifest.abi != 1 {
            bail!(
                "unsupported plugin ABI {} in `{plugin_label}` (expected 1)",
                manifest.abi
            );
        }

        let plugin_instance = Self {
            store,
            _instance: instance,
            memory,
            sweep_alloc,
            sweep_free,
            sweep_event,
        };
        Ok((plugin_instance, manifest))
    }
}

impl LoadedPlugin {
    /// Compiles, validates, instantiates, and starts a dedicated worker thread for one wasm plugin.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn load(
        engine: &Engine,
        linker: &Linker<PluginState>,
        id: u64,
        file_name: &str,
        known_name: Option<&str>,
        wasm: &[u8],
        file_stamp: Option<(SystemTime, u64)>,
        host: Arc<dyn Host>,
        config: PluginsConfig,
        existing_names: &[&str],
        existing_commands: &[&str],
    ) -> Result<Self> {
        let module = Module::new(engine, wasm)
            .with_context(|| format!("failed to parse wasm module `{file_name}`"))?;

        for import in module.imports() {
            if import.module() != "sweep" || !matches!(import.name(), "host_call" | "log") {
                bail!(
                    "plugin `{file_name}` imports unsupported `{}.{}` (only `sweep.host_call` and `sweep.log` are allowed)",
                    import.module(),
                    import.name()
                );
            }
        }

        let file_stem = file_name.strip_suffix(".wasm").unwrap_or(file_name);
        let plugin_label = known_name.unwrap_or(file_stem).to_string();

        let queue_capacity = config.queue_capacity.max(1);
        let (tx, rx) = std_mpsc::sync_channel::<PluginJob>(queue_capacity);
        let (init_tx, init_rx) = std_mpsc::sync_channel::<Result<RawManifest>>(1);
        let (ready_tx, ready_rx) = std_mpsc::sync_channel::<Option<String>>(1);

        let enabled = Arc::new(AtomicBool::new(true));
        let accepting = Arc::new(AtomicBool::new(true));
        let cancelled = Arc::new(AtomicBool::new(false));
        let queue_depth = Arc::new(AtomicUsize::new(0));
        let shutdown_disable: Arc<Mutex<Option<DisableShutdownJob>>> = Arc::new(Mutex::new(None));

        let thread_name = format!("sweep-plugin-{plugin_label}");
        let w_engine = engine.clone();
        let w_linker = linker.clone();
        let w_module = module.clone();
        let w_label = plugin_label.clone();
        let w_host = Arc::clone(&host);
        let w_config = config.clone();
        let w_enabled = Arc::clone(&enabled);
        let w_queue_depth = Arc::clone(&queue_depth);
        let w_cancelled = Arc::clone(&cancelled);
        let w_shutdown_disable = Arc::clone(&shutdown_disable);

        std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                let (mut instance, manifest) = match PluginInstance::instantiate(
                    &w_engine, &w_linker, &w_module, &w_label, w_host, w_config,
                ) {
                    Ok(pair) => pair,
                    Err(err) => {
                        let _ = init_tx.send(Err(err));
                        return;
                    }
                };
                if init_tx.send(Ok(manifest)).is_err() {
                    return;
                }
                let Ok(Some(confirmed_name)) = ready_rx.recv() else {
                    return;
                };
                instance.store.data_mut().name = confirmed_name.clone();
                let mut runtime = PluginRuntime {
                    instance: Some(instance),
                    failures: 0,
                    enabled: true,
                };
                let shared = WorkerShared {
                    name: confirmed_name,
                    engine: w_engine,
                    linker: w_linker,
                    module: w_module,
                    enabled: w_enabled,
                    queue_depth: w_queue_depth,
                    cancelled: w_cancelled,
                    shutdown_disable: w_shutdown_disable,
                };
                plugin_worker_loop(&mut runtime, &shared, rx);
            })
            .with_context(|| format!("failed to spawn worker thread for plugin `{file_name}`"))?;

        let manifest = match init_rx.recv() {
            Ok(Ok(manifest)) => manifest,
            Ok(Err(err)) => {
                host.on_plugin_failure(&plugin_label);
                return Err(err);
            }
            Err(_) => {
                host.on_plugin_failure(&plugin_label);
                bail!("plugin `{plugin_label}` worker thread exited during initialization");
            }
        };

        let validation: Result<Self> = (|| {
            if !is_valid_plugin_name(&manifest.name) {
                bail!(
                    "invalid plugin name `{}` in `{file_name}` (must match [a-z0-9_-]+)",
                    manifest.name
                );
            }
            if let Some(expected_name) = known_name
                && manifest.name != expected_name
            {
                bail!(
                    "reloaded plugin `{file_name}` changed name from `{expected_name}` to `{}`",
                    manifest.name
                );
            }
            if existing_names.contains(&manifest.name.as_str()) {
                bail!("duplicate plugin name `{}` in `{file_name}`", manifest.name);
            }

            let mut accepted_commands = Vec::new();
            let mut seen_local: Vec<String> = Vec::new();
            let is_taken = |name: &str, seen_local: &[String]| {
                name.is_empty()
                    || name.chars().any(char::is_whitespace)
                    || RESERVED_COMMANDS
                        .iter()
                        .any(|r| r.eq_ignore_ascii_case(name))
                    || existing_commands
                        .iter()
                        .any(|c| c.eq_ignore_ascii_case(name))
                    || seen_local.iter().any(|c| c.eq_ignore_ascii_case(name))
            };
            for mut cmd in manifest.commands {
                if is_taken(&cmd.name, &seen_local) {
                    tracing::warn!(
                        "[plugin {}] skipping clashing or invalid command `{}`",
                        manifest.name,
                        cmd.name
                    );
                    continue;
                }
                seen_local.push(cmd.name.clone());
                let mut accepted_aliases = Vec::new();
                for alias in std::mem::take(&mut cmd.aliases) {
                    if is_taken(&alias, &seen_local) {
                        tracing::warn!(
                            "[plugin {}] skipping clashing or invalid command alias `{alias}` for `{}`",
                            manifest.name,
                            cmd.name
                        );
                        continue;
                    }
                    seen_local.push(alias.clone());
                    accepted_aliases.push(alias);
                }
                cmd.aliases = accepted_aliases;
                cmd.plugin = manifest.name.clone();
                accepted_commands.push(cmd);
            }

            let mut accepted_channels = Vec::new();
            for channel in manifest.channels {
                if !is_valid_channel(&channel) {
                    bail!(
                        "invalid plugin channel `{channel}` in `{file_name}` (must match [a-z0-9_.-]+:[a-z0-9_/.-]+)"
                    );
                }
                if !accepted_channels.contains(&channel) {
                    accepted_channels.push(channel);
                }
            }

            let mut accepted_http = Vec::new();
            for host in manifest.http {
                if !is_valid_http_host(&host) {
                    bail!("invalid http host `{host}` in `{file_name}`");
                }
                let lower = host.to_ascii_lowercase();
                if !accepted_http.contains(&lower) {
                    accepted_http.push(lower);
                }
            }

            let mut accepted_exports = Vec::new();
            for exp in manifest.exports {
                if !is_valid_export_name(&exp) {
                    bail!("invalid export name `{exp}` in `{file_name}`");
                }
                if !accepted_exports.contains(&exp) {
                    accepted_exports.push(exp);
                }
            }

            let mut accepted_depends = Vec::new();
            for dep in manifest.depends {
                if !is_valid_plugin_name(&dep) {
                    bail!("invalid dependency name `{dep}` in `{file_name}`");
                }
                if !accepted_depends.contains(&dep) {
                    accepted_depends.push(dep);
                }
            }

            let mut accepted_soft_depends = Vec::new();
            for sdep in manifest.soft_depends {
                if !is_valid_plugin_name(&sdep) {
                    bail!("invalid soft_depends name `{sdep}` in `{file_name}`");
                }
                if !accepted_soft_depends.contains(&sdep) {
                    accepted_soft_depends.push(sdep);
                }
            }

            let name = manifest.name;
            let _ = ready_tx.send(Some(name.clone()));

            Ok(Self {
                id,
                file_name: file_name.to_string(),
                file_stamp,
                name,
                version: manifest.version,
                events: manifest.events,
                commands: accepted_commands,
                channels: accepted_channels,
                console: manifest.console,
                permissions: manifest.permissions,
                http: accepted_http,
                limbo: manifest.limbo,
                exports: accepted_exports,
                depends: accepted_depends,
                soft_depends: accepted_soft_depends,
                enabled,
                accepting,
                cancelled,
                queue_depth,
                tx,
                shutdown_disable,
                last_timeout_log: Mutex::new((None, 0)),
            })
        })();

        if validation.is_err() {
            let _ = ready_tx.send(None);
        }
        validation
    }

    pub(super) fn info(&self) -> PluginInfo {
        PluginInfo {
            name: self.name.clone(),
            version: self.version.clone(),
            file: self.file_name.clone(),
            enabled: self.is_enabled(),
            events: self.events.clone(),
            exports: self.exports.clone(),
            depends: self.depends.clone(),
            soft_depends: self.soft_depends.clone(),
        }
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub(super) fn is_accepting(&self) -> bool {
        self.accepting.load(Ordering::Acquire)
    }

    pub(super) fn queue_depth(&self) -> usize {
        self.queue_depth.load(Ordering::Relaxed)
    }

    pub(super) fn subscribes_to(&self, event_name: &str) -> bool {
        self.events.iter().any(|e| e == event_name)
    }

    pub(super) fn subscribes_to_custom(&self, channel: &str) -> bool {
        self.events
            .iter()
            .any(|e| e == "custom:*" || e.strip_prefix("custom:") == Some(channel))
    }

    pub(super) fn owns_command(&self, command: &str) -> bool {
        self.commands.iter().any(|c| c.matches(command))
    }

    pub(super) fn declares_channel(&self, channel: &str) -> bool {
        self.channels.iter().any(|c| c == channel)
    }

    pub(super) fn allows_http_host(&self, host: &str) -> bool {
        let lower = host.to_ascii_lowercase();
        self.http.iter().any(|h| h == &lower)
    }

    pub(super) fn exports_fn(&self, func: &str) -> bool {
        self.exports.iter().any(|e| e == func)
    }

    /// Logs a timeout warning for this plugin at most once per minute.
    pub(super) fn log_timeout_rate_limited(&self, event_name: &str) {
        let now = Instant::now();
        let mut guard = self
            .last_timeout_log
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let should_log = match guard.0 {
            Some(prev) => now.duration_since(prev) >= TIMEOUT_LOG_INTERVAL,
            None => true,
        };
        if should_log {
            let suppressed = guard.1;
            guard.0 = Some(now);
            guard.1 = 0;
            drop(guard);
            if suppressed > 0 {
                tracing::warn!(
                    "[plugin {}] event `{event_name}` timed out ({suppressed} previous timeout(s) suppressed in the last minute)",
                    self.name
                );
            } else {
                tracing::warn!(
                    "[plugin {}] event `{event_name}` timed out (further timeout warnings suppressed for 60s)",
                    self.name
                );
            }
        } else {
            guard.1 = guard.1.saturating_add(1);
        }
    }

    /// Enqueues a fire-and-forget notification onto this plugin's bounded queue.
    pub(super) fn enqueue_notify(
        &self,
        event_bytes: Vec<u8>,
        host: Arc<dyn Host>,
        registry: Arc<PluginRegistry>,
    ) -> std::result::Result<(), EnqueueError> {
        if !self.is_enabled() || !self.is_accepting() {
            return Err(EnqueueError::Closed);
        }
        let job = PluginJob::Event {
            event_bytes,
            host,
            registry,
            call_stack: vec![self.name.clone()],
            deadline: None,
            reply: ReplyChannel::None,
        };
        self.try_send_event(job)
    }

    /// Enqueues an awaited event onto this plugin's bounded queue, returning a oneshot receiver.
    pub(super) fn enqueue_awaited(
        &self,
        event_bytes: Vec<u8>,
        host: Arc<dyn Host>,
        registry: Arc<PluginRegistry>,
        deadline: Instant,
    ) -> std::result::Result<oneshot::Receiver<InvokeOutcome>, EnqueueError> {
        if !self.is_enabled() || !self.is_accepting() {
            return Err(EnqueueError::Closed);
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        let job = PluginJob::Event {
            event_bytes,
            host,
            registry,
            call_stack: vec![self.name.clone()],
            deadline: Some(deadline),
            reply: ReplyChannel::Async(reply_tx),
        };
        self.try_send_event(job)?;
        Ok(reply_rx)
    }

    /// Enqueues an event and waits synchronously for its outcome (used for inter-plugin `call`
    /// on plugin threads and blocking unit-test helpers).
    pub(super) fn invoke_sync(
        &self,
        event_bytes: Vec<u8>,
        host: Arc<dyn Host>,
        registry: Arc<PluginRegistry>,
        call_stack: Vec<String>,
        timeout: Duration,
    ) -> std::result::Result<InvokeOutcome, SyncInvokeError> {
        if !self.is_enabled() || !self.is_accepting() {
            return Err(SyncInvokeError::Closed);
        }
        let (reply_tx, reply_rx) = std_mpsc::sync_channel(1);
        let deadline = Instant::now() + timeout;
        let job = PluginJob::Event {
            event_bytes,
            host,
            registry,
            call_stack,
            deadline: Some(deadline),
            reply: ReplyChannel::Sync(reply_tx),
        };
        if let Err(err) = self.try_send_event(job) {
            return Err(match err {
                EnqueueError::Full => SyncInvokeError::Full,
                EnqueueError::Closed => SyncInvokeError::Closed,
            });
        }
        match reply_rx.recv_timeout(timeout) {
            Ok(outcome) => Ok(outcome),
            Err(std_mpsc::RecvTimeoutError::Timeout) => Err(SyncInvokeError::Timeout),
            Err(std_mpsc::RecvTimeoutError::Disconnected) => Err(SyncInvokeError::Closed),
        }
    }

    /// Enqueues a flush sentinel so callers can wait until all prior queued jobs complete.
    pub(super) fn flush_async(&self) -> Option<oneshot::Receiver<InvokeOutcome>> {
        if !self.is_accepting() {
            return None;
        }
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(PluginJob::Flush {
                reply: ReplyChannel::Async(tx),
            })
            .ok()?;
        Some(rx)
    }

    /// Synchronously waits until all prior queued jobs on this plugin complete.
    #[cfg(test)]
    pub(super) fn flush_sync(&self) {
        if !self.is_accepting() {
            return;
        }
        let (tx, rx) = std_mpsc::sync_channel(1);
        if self
            .tx
            .send(PluginJob::Flush {
                reply: ReplyChannel::Sync(tx),
            })
            .is_ok()
        {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
    }

    /// Stops accepting new events, cancels any queued backlog, delivers an optional final
    /// `disable` event on the worker thread, and terminates the worker thread cleanly.
    pub(super) fn shutdown_with_disable(
        &self,
        event_bytes: Option<Vec<u8>>,
        host: Arc<dyn Host>,
        registry: Arc<PluginRegistry>,
    ) -> oneshot::Receiver<()> {
        let (done_tx, done_rx) = oneshot::channel();
        self.accepting.store(false, Ordering::Release);
        {
            let mut slot = self
                .shutdown_disable
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *slot = Some(DisableShutdownJob {
                event_bytes,
                host,
                registry,
                done: done_tx,
            });
        }
        self.cancelled.store(true, Ordering::Release);
        let _ = self.tx.try_send(PluginJob::Wake);
        done_rx
    }

    /// Immediately stops accepting events and cancels queued work without running `disable`.
    pub(super) fn shutdown_immediate(&self) {
        self.accepting.store(false, Ordering::Release);
        self.cancelled.store(true, Ordering::Release);
        let _ = self.tx.try_send(PluginJob::Wake);
    }

    fn try_send_event(&self, job: PluginJob) -> std::result::Result<(), EnqueueError> {
        self.queue_depth.fetch_add(1, Ordering::AcqRel);
        match self.tx.try_send(job) {
            Ok(()) => Ok(()),
            Err(std_mpsc::TrySendError::Full(_)) => {
                self.queue_depth.fetch_sub(1, Ordering::AcqRel);
                Err(EnqueueError::Full)
            }
            Err(std_mpsc::TrySendError::Disconnected(_)) => {
                self.queue_depth.fetch_sub(1, Ordering::AcqRel);
                Err(EnqueueError::Closed)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SyncInvokeError {
    Full,
    Closed,
    Timeout,
}

fn plugin_worker_loop(
    runtime: &mut PluginRuntime,
    shared: &WorkerShared,
    rx: std_mpsc::Receiver<PluginJob>,
) {
    loop {
        if shared.cancelled.load(Ordering::Acquire) {
            drain_cancelled_jobs(&rx, shared);
            run_shutdown_disable(runtime, shared);
            break;
        }

        match rx.recv() {
            Ok(PluginJob::Event {
                event_bytes,
                host,
                registry,
                call_stack,
                deadline,
                reply,
            }) => {
                shared.queue_depth.fetch_sub(1, Ordering::AcqRel);
                if shared.cancelled.load(Ordering::Acquire) {
                    reply.send(InvokeOutcome::Cancelled);
                    continue;
                }
                if let Some(dl) = deadline
                    && Instant::now() >= dl
                {
                    reply.send(InvokeOutcome::Cancelled);
                    continue;
                }
                let started = Instant::now();
                let outcome = invoke_event_on_worker(
                    runtime,
                    shared,
                    &event_bytes,
                    Arc::clone(&host),
                    registry,
                    call_stack,
                    deadline,
                );
                host.on_plugin_event_duration(&shared.name, started.elapsed());
                reply.send(outcome);
            }
            Ok(PluginJob::Flush { reply }) => {
                reply.send(InvokeOutcome::Ok(None));
            }
            Ok(PluginJob::Wake) => {}
            Err(_) => {
                run_shutdown_disable(runtime, shared);
                break;
            }
        }
    }
}

fn drain_cancelled_jobs(rx: &std_mpsc::Receiver<PluginJob>, shared: &WorkerShared) {
    while let Ok(job) = rx.try_recv() {
        match job {
            PluginJob::Event { reply, .. } => {
                shared.queue_depth.fetch_sub(1, Ordering::AcqRel);
                reply.send(InvokeOutcome::Cancelled);
            }
            PluginJob::Flush { reply } => {
                reply.send(InvokeOutcome::Ok(None));
            }
            PluginJob::Wake => {}
        }
    }
}

fn run_shutdown_disable(runtime: &mut PluginRuntime, shared: &WorkerShared) {
    let job = shared
        .shutdown_disable
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(disable) = job {
        if let Some(event_bytes) = disable.event_bytes
            && runtime.enabled
        {
            let started = Instant::now();
            let _ = invoke_event_on_worker(
                runtime,
                shared,
                &event_bytes,
                Arc::clone(&disable.host),
                disable.registry,
                vec![shared.name.clone()],
                None,
            );
            disable
                .host
                .on_plugin_event_duration(&shared.name, started.elapsed());
        }
        let _ = disable.done.send(());
    }
}

fn invoke_event_on_worker(
    runtime: &mut PluginRuntime,
    shared: &WorkerShared,
    event_bytes: &[u8],
    host: Arc<dyn Host>,
    registry: Arc<PluginRegistry>,
    call_stack: Vec<String>,
    deadline: Option<Instant>,
) -> InvokeOutcome {
    if !runtime.enabled {
        return InvokeOutcome::Failed;
    }
    let Some(instance) = runtime.instance.as_mut() else {
        return InvokeOutcome::Failed;
    };

    let config = registry.config.clone();
    let ctx = CallContext {
        host: Arc::clone(&host),
        registry,
        call_stack,
        deadline,
    };

    match invoke_event_inner(instance, event_bytes, ctx) {
        Ok(resp) => {
            runtime.failures = 0;
            InvokeOutcome::Ok(resp.map(Box::new))
        }
        Err(err) => {
            host.on_plugin_failure(&shared.name);
            let is_trap = matches!(err, EventCallError::Trap(_));
            let err = err.into_anyhow();
            runtime.failures += 1;
            if runtime.failures >= MAX_CONSECUTIVE_FAILURES {
                runtime.enabled = false;
                runtime.instance = None;
                shared.enabled.store(false, Ordering::Release);
                tracing::error!(
                    "[plugin {}] disabled after {} consecutive failures (last error: {err:#})",
                    shared.name,
                    runtime.failures
                );
            } else {
                tracing::warn!(
                    "[plugin {}] event call failed ({}/{}): {err:#}",
                    shared.name,
                    runtime.failures,
                    MAX_CONSECUTIVE_FAILURES
                );
                if is_trap {
                    // Drop the trapped instance first so its linear memory is freed
                    // before allocating a fresh Store and Instance.
                    runtime.instance = None;
                    match reinstantiate(shared, host, config) {
                        Ok(new_instance) => {
                            runtime.instance = Some(new_instance);
                            tracing::warn!("[plugin {}] restarted after a trap", shared.name);
                        }
                        Err(restart_err) => {
                            runtime.enabled = false;
                            shared.enabled.store(false, Ordering::Release);
                            tracing::error!(
                                "[plugin {}] disabled after failed restart following trap: {restart_err:#}",
                                shared.name
                            );
                        }
                    }
                }
            }
            InvokeOutcome::Failed
        }
    }
}

fn reinstantiate(
    shared: &WorkerShared,
    host: Arc<dyn Host>,
    config: PluginsConfig,
) -> Result<PluginInstance> {
    let (mut instance, manifest) = PluginInstance::instantiate(
        &shared.engine,
        &shared.linker,
        &shared.module,
        &shared.name,
        host,
        config,
    )?;
    if manifest.name != shared.name {
        bail!(
            "manifest name `{}` does not match original name `{}`",
            manifest.name,
            shared.name
        );
    }
    instance.store.data_mut().name = shared.name.clone();
    Ok(instance)
}

fn invoke_event_inner(
    instance: &mut PluginInstance,
    event_bytes: &[u8],
    ctx: CallContext,
) -> std::result::Result<Option<Response>, EventCallError> {
    instance
        .store
        .set_fuel(FUEL_PER_CALL)
        .map_err(|err| EventCallError::Other(err.into()))?;
    let guard = CallGuard::new(&mut instance.store, ctx);

    let in_len = i32::try_from(event_bytes.len())
        .map_err(|_| EventCallError::Other(anyhow!("event JSON exceeds i32::MAX")))?;
    let in_ptr = instance
        .sweep_alloc
        .call(&mut *guard.store, in_len)
        .map_err(|err| {
            EventCallError::Trap(anyhow!(err).context("`sweep_alloc` failed for event input"))
        })?;
    if in_ptr == 0 && !event_bytes.is_empty() {
        return Err(EventCallError::Other(anyhow!(
            "`sweep_alloc` returned null"
        )));
    }
    instance
        .memory
        .write(&mut *guard.store, (in_ptr as u32) as usize, event_bytes)
        .map_err(|_| EventCallError::Other(anyhow!("out-of-bounds write for event input")))?;

    let packed = instance
        .sweep_event
        .call(&mut *guard.store, (in_ptr, in_len))
        .map_err(|err| EventCallError::Trap(anyhow!(err).context("`sweep_event` trapped")))?;

    if let Some(free_fn) = instance.sweep_free {
        free_fn
            .call(&mut *guard.store, (in_ptr, in_len))
            .map_err(|err| {
                EventCallError::Trap(anyhow!(err).context("`sweep_free` failed on event input"))
            })?;
    }

    let Some((out_ptr, out_len)) = unpack_ptr(packed) else {
        return Ok(None);
    };
    let out_bytes = read_guest_bytes(
        &instance.memory,
        &*guard.store,
        out_ptr as i32,
        out_len as i32,
    )
    .map_err(|_| {
        EventCallError::Other(anyhow!(
            "`sweep_event` returned out-of-bounds response pointer"
        ))
    })?;

    if let Some(free_fn) = instance.sweep_free {
        free_fn
            .call(&mut *guard.store, (out_ptr as i32, out_len as i32))
            .map_err(|err| {
                EventCallError::Trap(anyhow!(err).context("`sweep_free` failed on event output"))
            })?;
    }

    let response: Response = serde_json::from_slice(&out_bytes).map_err(|err| {
        EventCallError::Other(anyhow!(err).context("invalid response JSON from `sweep_event`"))
    })?;
    Ok(Some(response))
}

fn handle_inter_plugin_call(caller_name: &str, ctx: &CallContext, req: &Value) -> Value {
    let Some(target_name) = req.get("plugin").and_then(Value::as_str) else {
        return serde_json::json!({ "ok": false, "error": "missing 'plugin'" });
    };
    let Some(func_name) = req.get("fn").and_then(Value::as_str) else {
        return serde_json::json!({ "ok": false, "error": "missing 'fn'" });
    };
    let args = req.get("args").cloned().unwrap_or(Value::Null);

    let Some(target) = ctx
        .registry
        .plugins
        .iter()
        .find(|p| p.name == target_name)
        .cloned()
    else {
        return serde_json::json!({ "ok": false, "error": "not_loaded" });
    };
    if !target.is_enabled() || !target.is_accepting() {
        return serde_json::json!({ "ok": false, "error": "not_loaded" });
    }
    if !target.exports_fn(func_name) {
        return serde_json::json!({ "ok": false, "error": "not_exported" });
    }

    // Direct or transitive re-entry along this call chain.
    if ctx.call_stack.iter().any(|p| p == target_name) {
        return serde_json::json!({ "ok": false, "error": "cycle" });
    }

    // Cross-thread cycle detection (e.g. thread A calling B while thread B calls A).
    let _graph_guard = {
        let mut graph = ctx
            .registry
            .call_graph
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut cur = target_name;
        while let Some(next) = graph.get(cur) {
            if next == caller_name {
                return serde_json::json!({ "ok": false, "error": "cycle" });
            }
            cur = next.as_str();
        }
        graph.insert(caller_name.to_string(), target_name.to_string());
        CallGraphGuard {
            graph: Arc::clone(&ctx.registry.call_graph),
            caller: caller_name.to_string(),
        }
    };

    let base_timeout = Duration::from_millis(ctx.registry.config.event_timeout_ms.max(1));
    let wait = match ctx.deadline {
        Some(dl) => dl
            .saturating_duration_since(Instant::now())
            .min(base_timeout),
        None => base_timeout,
    };
    if wait.is_zero() {
        ctx.host.on_plugin_timeout(target_name);
        target.log_timeout_rate_limited("call");
        return serde_json::json!({ "ok": false, "error": "timeout" });
    }

    let event = Event::Call {
        from: caller_name.to_string(),
        func: func_name.to_string(),
        args,
    };
    let Ok(event_bytes) = serde_json::to_vec(&event) else {
        return serde_json::json!({ "ok": false, "error": "failed to serialize call args" });
    };

    let mut next_stack = ctx.call_stack.clone();
    next_stack.push(target_name.to_string());

    match target.invoke_sync(
        event_bytes,
        Arc::clone(&ctx.host),
        Arc::clone(&ctx.registry),
        next_stack,
        wait,
    ) {
        Ok(InvokeOutcome::Ok(resp)) => {
            let result = resp.and_then(|r| r.result).unwrap_or(Value::Null);
            serde_json::json!({ "ok": true, "result": result })
        }
        Ok(InvokeOutcome::Cancelled) | Err(SyncInvokeError::Closed) => {
            serde_json::json!({ "ok": false, "error": "not_loaded" })
        }
        Ok(InvokeOutcome::Failed) => {
            serde_json::json!({ "ok": false, "error": "failed" })
        }
        Err(SyncInvokeError::Full) => {
            ctx.host.on_plugin_event_dropped(target_name);
            serde_json::json!({ "ok": false, "error": "timeout" })
        }
        Err(SyncInvokeError::Timeout) => {
            ctx.host.on_plugin_timeout(target_name);
            target.log_timeout_rate_limited("call");
            serde_json::json!({ "ok": false, "error": "timeout" })
        }
    }
}

fn handle_inter_plugin_emit(caller_name: &str, ctx: &CallContext, req: &Value) -> Value {
    let Some(channel) = req.get("channel").and_then(Value::as_str) else {
        return serde_json::json!({ "error": "missing 'channel'" });
    };
    if channel.is_empty()
        || channel.len() > MAX_CUSTOM_CHANNEL_LEN
        || channel.chars().any(char::is_whitespace)
    {
        return serde_json::json!({ "error": "invalid 'channel'" });
    }
    let data = req.get("data").cloned().unwrap_or(Value::Null);

    let event = Event::Custom {
        from: caller_name.to_string(),
        channel: channel.to_string(),
        data,
    };
    let Ok(event_bytes) = serde_json::to_vec(&event) else {
        return serde_json::json!({ "error": "failed to serialize custom event" });
    };

    let mut delivered = 0usize;
    for plugin in &ctx.registry.plugins {
        if !plugin.is_enabled() || !plugin.subscribes_to_custom(channel) {
            continue;
        }
        match plugin.enqueue_notify(
            event_bytes.clone(),
            Arc::clone(&ctx.host),
            Arc::clone(&ctx.registry),
        ) {
            Ok(()) => delivered += 1,
            Err(EnqueueError::Full) => {
                ctx.host.on_plugin_event_dropped(&plugin.name);
            }
            Err(EnqueueError::Closed) => {}
        }
    }

    serde_json::json!({ "ok": true, "delivered": delivered })
}

fn is_valid_plugin_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn is_valid_export_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(
            |b| matches!(b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'.' | b':'),
        )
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

fn is_valid_http_host(host: &str) -> bool {
    !host.is_empty()
        && !host.contains('/')
        && !host.contains(':')
        && !host.chars().any(char::is_whitespace)
}

fn pack_ptr(ptr: u32, len: u32) -> i64 {
    (((ptr as u64) << 32) | (len as u64)) as i64
}

fn unpack_ptr(packed: i64) -> Option<(u32, u32)> {
    if packed == 0 {
        return None;
    }
    let raw = packed as u64;
    Some(((raw >> 32) as u32, raw as u32))
}

fn read_guest_bytes(
    memory: &Memory,
    ctx: impl AsContext,
    ptr: i32,
    len: i32,
) -> Result<Vec<u8>, wasmi::Error> {
    let data = memory.data(ctx.as_context());
    let start = (ptr as u32) as usize;
    let len = (len as u32) as usize;
    let end = start
        .checked_add(len)
        .ok_or_else(|| wasmi::Error::from(TrapCode::MemoryOutOfBounds))?;
    let slice = data
        .get(start..end)
        .ok_or_else(|| wasmi::Error::from(TrapCode::MemoryOutOfBounds))?;
    Ok(slice.to_vec())
}

fn host_call(mut caller: Caller<'_, PluginState>, ptr: i32, len: i32) -> Result<i64, wasmi::Error> {
    let memory = caller
        .get_export("memory")
        .and_then(Extern::into_memory)
        .ok_or_else(|| wasmi::Error::new("plugin missing exported `memory`"))?;
    let req_bytes = read_guest_bytes(&memory, &caller, ptr, len)?;

    let result = match serde_json::from_slice::<Value>(&req_bytes) {
        Ok(req) => {
            let plugin_name = caller.data().name.clone();
            let ctx = caller
                .data()
                .ctx
                .as_ref()
                .ok_or_else(|| wasmi::Error::new("host unavailable outside plugin call"))?;
            match req.get("op").and_then(Value::as_str) {
                Some("call") => handle_inter_plugin_call(&plugin_name, ctx, &req),
                Some("emit") => handle_inter_plugin_emit(&plugin_name, ctx, &req),
                _ => {
                    let host = Arc::clone(&ctx.host);
                    host.call(&plugin_name, &req)
                }
            }
        }
        Err(err) => serde_json::json!({ "error": format!("invalid request JSON: {err}") }),
    };

    if result.is_null() {
        return Ok(0);
    }

    let out_bytes = serde_json::to_vec(&result)
        .map_err(|err| wasmi::Error::new(format!("failed to serialize host_call result: {err}")))?;
    let out_len = i32::try_from(out_bytes.len())
        .map_err(|_| wasmi::Error::new("host_call result too large"))?;

    let alloc_fn = caller
        .get_export("sweep_alloc")
        .and_then(Extern::into_func)
        .ok_or_else(|| wasmi::Error::new("plugin missing `sweep_alloc` export"))?
        .typed::<i32, i32>(&caller)?;

    let out_ptr = alloc_fn.call(&mut caller, out_len)?;
    if out_ptr == 0 && !out_bytes.is_empty() {
        return Err(wasmi::Error::new("plugin `sweep_alloc` returned null"));
    }

    memory
        .write(&mut caller, (out_ptr as u32) as usize, &out_bytes)
        .map_err(|_| wasmi::Error::from(TrapCode::MemoryOutOfBounds))?;
    Ok(pack_ptr(out_ptr as u32, out_bytes.len() as u32))
}

fn host_log(
    caller: Caller<'_, PluginState>,
    level: i32,
    ptr: i32,
    len: i32,
) -> Result<(), wasmi::Error> {
    let memory = caller
        .get_export("memory")
        .and_then(Extern::into_memory)
        .ok_or_else(|| wasmi::Error::new("plugin missing exported `memory`"))?;
    let bytes = read_guest_bytes(&memory, &caller, ptr, len)?;
    let text = String::from_utf8_lossy(&bytes);
    let name = &caller.data().name;
    match level {
        0 => tracing::debug!("[plugin {name}] {text}"),
        1 => tracing::info!("[plugin {name}] {text}"),
        2 => tracing::warn!("[plugin {name}] {text}"),
        3 => tracing::error!("[plugin {name}] {text}"),
        _ => tracing::info!("[plugin {name}] {text}"),
    }
    Ok(())
}
