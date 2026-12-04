# maintenance

Example Sweep plugin built with `sweep-pdk`.

- Adds `/maintenance [on|off]` (requires `maintenance.toggle`, or console) to show or toggle maintenance mode.
- Persists the state under the `enabled` key via `data_get` / `data_set`.
- Suggests `on` and `off` during tab completion.
- On `login`, denies joining players with `&cThe network is in maintenance. Try again later.` when enabled, unless `has_permission` grants `maintenance.bypass`.

## Build

```sh
cargo build --release --target wasm32-unknown-unknown
```

Copy `target/wasm32-unknown-unknown/release/maintenance.wasm` into Sweep's `plugins/` folder.
