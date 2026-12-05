# Plugins

Sweep loads compiled WebAssembly (`.wasm`) plugins from the `plugins_dir` folder (`plugins/` next to `sweep.toml` by default).

## Sandbox and Lifecycle

- Plugins execute inside a [wasmi](https://github.com/wasmi-labs/wasmi) WebAssembly interpreter sandbox. They cannot access the filesystem, network, or proxy internals except through the host operations defined in the plugin ABI (API **1.8**).
- Plugins are loaded at startup and can be hot-loaded, reloaded, or unloaded at runtime with `plugin load <file.wasm>`, `plugin reload <name|all>`, and `plugin unload <name>` (or automatically watched every 2 seconds with `plugins_auto_reload = true`).
- Use `plugins` or `plugin list` in the console (or `/plugin list` with `sweep.command.plugin`) to list loaded plugins, their versions, state, and subscribed events.
- Per-plugin persistent data (`data_get` / `data_set` / `data_keys`) is cached in memory and written atomically to `plugins/<name>.data.json`.

## Resource Limits

- Each `sweep_init` or `sweep_event` call is limited to 50 million units of fuel.
- Linear memory is capped at 64 MiB per plugin.
- Traps, fuel exhaustion, or invalid responses are logged and treated as no response. After 5 consecutive failures, the plugin is disabled until reloaded with `plugin reload <name>` or Sweep restarts.

## Next Steps

- [Writing a Plugin in Rust](./plugins-rust.md) using the `sweep-pdk` crate in `pdk/`.
- [Writing a Plugin in TypeScript](./plugins-typescript.md) using the `@sweep/pdk` AssemblyScript kit in `pdk-ts/`.
- [Plugin ABI (v1)](./plugins-abi.md) for the low-level JSON/WebAssembly contract for any language targeting `wasm32-unknown-unknown`.
- [Example Plugins](./plugins-examples.md) included in `plugin-examples/`.
