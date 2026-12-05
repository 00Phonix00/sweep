# Plugins

Sweep loads compiled WebAssembly (`.wasm`) plugins from the `plugins_dir` folder (`plugins/` next to `sweep.toml` by default).

## Sandbox and Lifecycle

- Plugins execute inside a [wasmi](https://github.com/wasmi-labs/wasmi) WebAssembly interpreter sandbox. They cannot access the filesystem, network, or proxy internals except through the host operations defined in the plugin ABI.
- Plugins are loaded once at startup; `reload` does not reload plugins.
- Use the `plugins` console command to list loaded plugins and their versions.
- Per-plugin persistent data (`data_get` / `data_set`) is stored in `plugins/<name>.data.json`.

## Resource Limits

- Each `sweep_init` or `sweep_event` call is limited to 50 million units of fuel.
- Linear memory is capped at 64 MiB per plugin.
- Traps, fuel exhaustion, or invalid responses are logged and treated as no response. After 5 consecutive failures, the plugin is disabled until Sweep restarts.

## Next Steps

- [Writing a Plugin in Rust](./plugins-rust.md) using the `sweep-pdk` crate in `pdk/`.
- [Writing a Plugin in TypeScript](./plugins-typescript.md) using the `@sweep/pdk` AssemblyScript kit in `pdk-ts/`.
- [Plugin ABI (v1)](./plugins-abi.md) for the low-level JSON/WebAssembly contract for any language targeting `wasm32-unknown-unknown`.
- [Example Plugins](./plugins-examples.md) included in `plugin-examples/`.
