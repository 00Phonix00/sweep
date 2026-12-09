# Plugins

Sweep loads compiled WebAssembly (`.wasm`) plugins from the `plugins_dir` folder (`plugins/` next to `sweep.toml` by default).

## Sandbox and Lifecycle

- Plugins execute inside a [wasmi](https://github.com/wasmi-labs/wasmi) WebAssembly interpreter sandbox. They cannot access the filesystem, network, or proxy internals except through the host operations defined in the plugin ABI (API **1.11**).
- Every loaded plugin runs on its own dedicated OS thread with a bounded event queue (`[plugins].queue_capacity`, default `4096`). WebAssembly never runs on Tokio network worker threads, keeping packet forwarding isolated from slow plugins.
- Pure notifications (`connected`, `disconnect`, `timer`, `vanish`, `custom`, etc.) are dispatched fire-and-forget; response-bearing events (`login`, `chat`, `command`, `switch`, `kicked`, `call`, etc.) are awaited up to `[plugins].event_timeout_ms` (default `500` ms).
- Plugins may declare `"depends"`, `"soft_depends"`, and `"exports"` in their manifests to enforce topological load order, call each other synchronously with `call`, and broadcast custom events with `emit`.
- Plugins are loaded at startup and can be hot-loaded, reloaded, or unloaded at runtime with `plugin load <file.wasm>`, `plugin reload <name|all>`, and `plugin unload <name>` (or automatically watched every 2 seconds with `plugins_auto_reload = true`). Unloading a plugin that other loaded plugins depend on prints a warning; reloading keeps dependents loaded.
- Use `plugins` or `plugin list` in the console (or `/plugin list` with `sweep.command.plugin`) to list loaded plugins, their versions, state, subscribed events, exports, and dependencies.
- Per-plugin persistent data (`data_get` / `data_set` / `data_keys`) is cached in memory and written atomically to `plugins/<name>.data.json`.

## Resource Limits and Metrics

- Each `sweep_init` or `sweep_event` call is limited to 50 million units of fuel.
- Linear memory is capped at 64 MiB per plugin.
- Awaited events and inter-plugin calls time out after `[plugins].event_timeout_ms` (default `500` ms); timeout warnings are rate-limited to once per plugin per minute and treated as no response.
- When a plugin's bounded queue (`[plugins].queue_capacity`, default `4096`) is full, notifications are dropped and awaited events return no response.
- Traps, fuel exhaustion, or invalid responses are logged and treated as no response. After 5 consecutive failures, the plugin is disabled until reloaded with `plugin reload <name>` or Sweep restarts.
- Prometheus exposes per-plugin metrics: `sweep_plugin_failures_total`, `sweep_plugin_events_dropped_total`, `sweep_plugin_timeouts_total`, `sweep_plugin_queue_depth`, and `sweep_plugin_event_duration_seconds`.

## Next Steps

- [Writing a Plugin in Rust](./plugins-rust.md) using the `sweep-pdk` crate in `pdk/`.
- [Writing a Plugin in TypeScript](./plugins-typescript.md) using the `@sweep/pdk` AssemblyScript kit in `pdk-ts/`.
- [Plugin ABI (v1)](./plugins-abi.md) for the low-level JSON/WebAssembly contract for any language targeting `wasm32-unknown-unknown`.
- [Example Plugins](./plugins-examples.md) included in `plugin-examples/`.
