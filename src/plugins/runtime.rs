//! Wasmi runtime wrapper, host-call bridge, and per-plugin execution state.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::SystemTime;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::Value;
use wasmi::{
    AsContext, Caller, Config, Engine, Extern, Instance, Linker, Memory, Module, Store,
    StoreLimits, StoreLimitsBuilder, TrapCode, TypedFunc,
};

use super::{CommandInfo, Host, PluginInfo, Response};

/// Fuel budget granted to every `sweep_init` and `sweep_event` call.
pub(super) const FUEL_PER_CALL: u64 = 50_000_000;

/// Linear memory limit per plugin (64 MiB).
pub(super) const MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;

/// Maximum consecutive failures before a plugin is disabled.
const MAX_CONSECUTIVE_FAILURES: u32 = 5;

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

/// Raw pointer to the active [`Host`] for the duration of one wasm call.
#[derive(Clone, Copy)]
struct HostPtr(*const dyn Host);

// SAFETY: `HostPtr` is only set inside `HostGuard::new` while the calling thread holds
// exclusive access to the plugin's `Mutex<PluginRuntime>`, and `HostGuard::drop` clears
// it to `None` before either the mutex guard or the `&dyn Host` borrow ends. Because
// `Host: Send + Sync`, sharing `&dyn Host` across threads is sound, and no other thread
// can read `HostPtr` while it is `Some` because `Mutex<PluginRuntime>` guards `Store`.
unsafe impl Send for HostPtr {}

/// Per-instance store data seen by host imports.
pub(super) struct PluginState {
    name: String,
    limits: StoreLimits,
    host: Option<HostPtr>,
}

/// RAII guard binding `&dyn Host` into `Store<PluginState>` for a single call.
struct HostGuard<'a> {
    store: &'a mut Store<PluginState>,
}

impl<'a> HostGuard<'a> {
    fn new(store: &'a mut Store<PluginState>, host: &'a dyn Host) -> Self {
        let ptr: *const (dyn Host + 'a) = host;
        // SAFETY: Erasing `'a` to `'static` is sound because `HostGuard` keeps this
        // pointer populated strictly within `'a` (the duration of this call) and
        // `Drop` resets `host` to `None` before `host: &'a dyn Host` or the `Mutex`
        // guard is released.
        let static_ptr: *const (dyn Host + 'static) = unsafe { std::mem::transmute(ptr) };
        store.data_mut().host = Some(HostPtr(static_ptr));
        Self { store }
    }
}

impl Drop for HostGuard<'_> {
    fn drop(&mut self) {
        self.store.data_mut().host = None;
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
}

/// Mutable runtime state protected by a per-plugin mutex.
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

/// One loaded WebAssembly plugin.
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
    enabled: AtomicBool,
    engine: Engine,
    linker: Linker<PluginState>,
    module: Module,
    runtime: Mutex<PluginRuntime>,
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
        host: &dyn Host,
    ) -> Result<(Self, RawManifest)> {
        let state = PluginState {
            name: plugin_label.to_string(),
            limits: StoreLimitsBuilder::new()
                .memory_size(MEMORY_LIMIT_BYTES)
                .memories(1)
                .build(),
            host: None,
        };
        let mut store = Store::new(engine, state);
        store.limiter(|s| &mut s.limits);
        store.set_fuel(FUEL_PER_CALL)?;

        let instance = {
            let guard = HostGuard::new(&mut store, host);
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
            let guard = HostGuard::new(&mut store, host);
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
    /// Compiles, validates, instantiates, and initializes one wasm plugin.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn load(
        engine: &Engine,
        linker: &Linker<PluginState>,
        id: u64,
        file_name: &str,
        known_name: Option<&str>,
        wasm: &[u8],
        file_stamp: Option<(SystemTime, u64)>,
        host: &dyn Host,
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
        let plugin_label = known_name.unwrap_or(file_stem);
        let (mut instance, manifest) =
            match PluginInstance::instantiate(engine, linker, &module, plugin_label, host) {
                Ok(pair) => pair,
                Err(err) => {
                    host.on_plugin_failure(plugin_label);
                    return Err(err);
                }
            };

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

        instance.store.data_mut().name = manifest.name.clone();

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

        Ok(Self {
            id,
            file_name: file_name.to_string(),
            file_stamp,
            name: manifest.name,
            version: manifest.version,
            events: manifest.events,
            commands: accepted_commands,
            channels: accepted_channels,
            console: manifest.console,
            permissions: manifest.permissions,
            http: accepted_http,
            limbo: manifest.limbo,
            enabled: AtomicBool::new(true),
            engine: engine.clone(),
            linker: linker.clone(),
            module,
            runtime: Mutex::new(PluginRuntime {
                instance: Some(instance),
                failures: 0,
                enabled: true,
            }),
        })
    }

    pub(super) fn info(&self) -> PluginInfo {
        PluginInfo {
            name: self.name.clone(),
            version: self.version.clone(),
            file: self.file_name.clone(),
            enabled: self.is_enabled(),
            events: self.events.clone(),
        }
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub(super) fn subscribes_to(&self, event_name: &str) -> bool {
        self.events.iter().any(|e| e == event_name)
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

    /// Invokes `sweep_event` with serialized event JSON, tracking consecutive failures
    /// and restarting the wasm instance from the compiled module after a trap.
    pub(super) fn invoke_event(&self, event_bytes: &[u8], host: &dyn Host) -> Option<Response> {
        if !self.is_enabled() {
            return None;
        }
        let mut rt = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if !rt.enabled {
            return None;
        }
        let instance = rt.instance.as_mut()?;

        match Self::invoke_event_inner(instance, event_bytes, host) {
            Ok(resp) => {
                rt.failures = 0;
                resp
            }
            Err(err) => {
                host.on_plugin_failure(&self.name);
                let is_trap = matches!(err, EventCallError::Trap(_));
                let err = err.into_anyhow();
                rt.failures += 1;
                if rt.failures >= MAX_CONSECUTIVE_FAILURES {
                    rt.enabled = false;
                    rt.instance = None;
                    self.enabled.store(false, Ordering::Release);
                    tracing::error!(
                        "[plugin {}] disabled after {} consecutive failures (last error: {err:#})",
                        self.name,
                        rt.failures
                    );
                } else {
                    tracing::warn!(
                        "[plugin {}] event call failed ({}/{}): {err:#}",
                        self.name,
                        rt.failures,
                        MAX_CONSECUTIVE_FAILURES
                    );
                    if is_trap {
                        // Drop the trapped instance first so its linear memory is freed
                        // before allocating a fresh Store and Instance.
                        rt.instance = None;
                        match self.reinstantiate(host) {
                            Ok(new_instance) => {
                                rt.instance = Some(new_instance);
                                tracing::warn!("[plugin {}] restarted after a trap", self.name);
                            }
                            Err(restart_err) => {
                                rt.enabled = false;
                                self.enabled.store(false, Ordering::Release);
                                tracing::error!(
                                    "[plugin {}] disabled after failed restart following trap: {restart_err:#}",
                                    self.name
                                );
                            }
                        }
                    }
                }
                None
            }
        }
    }

    fn reinstantiate(&self, host: &dyn Host) -> Result<PluginInstance> {
        let (instance, manifest) = PluginInstance::instantiate(
            &self.engine,
            &self.linker,
            &self.module,
            &self.name,
            host,
        )?;
        if manifest.name != self.name {
            bail!(
                "manifest name `{}` does not match original name `{}`",
                manifest.name,
                self.name
            );
        }
        Ok(instance)
    }

    fn invoke_event_inner(
        instance: &mut PluginInstance,
        event_bytes: &[u8],
        host: &dyn Host,
    ) -> std::result::Result<Option<Response>, EventCallError> {
        instance
            .store
            .set_fuel(FUEL_PER_CALL)
            .map_err(|err| EventCallError::Other(err.into()))?;
        let guard = HostGuard::new(&mut instance.store, host);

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
                    EventCallError::Trap(
                        anyhow!(err).context("`sweep_free` failed on event output"),
                    )
                })?;
        }

        let response: Response = serde_json::from_slice(&out_bytes).map_err(|err| {
            EventCallError::Other(anyhow!(err).context("invalid response JSON from `sweep_event`"))
        })?;
        Ok(Some(response))
    }
}

fn is_valid_plugin_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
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
            let host_ptr = caller
                .data()
                .host
                .ok_or_else(|| wasmi::Error::new("host unavailable outside plugin call"))?
                .0;
            // SAFETY: `HostGuard` guarantees `host_ptr` is valid for this call and `Host: Sync`.
            let host = unsafe { &*host_ptr };
            host.call(&plugin_name, &req)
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
