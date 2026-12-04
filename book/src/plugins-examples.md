# Example Plugins

The `plugin-examples/` directory contains two working plugins built with `sweep-pdk`. Prebuilt `.wasm` files (`plugin-welcome.wasm` and `plugin-maintenance.wasm`) are also attached to GitHub Releases.

## Welcome (`plugin-examples/welcome`)

Greets players when they first join the network and adds a `/hello` command.

- Subscribes to `Connected`, `Command`, and `TabComplete`.
- Registers `/hello` with no permission requirement.
- On `Event::Connected`, checks `previous.is_none()` so players are only greeted when joining the network, not when switching between backends.
- On `Event::Command` for `hello`, replies with the player's name and current server (or `"Only players can use /hello."` when run from the console).

## Maintenance (`plugin-examples/maintenance`)

Implements persistent network maintenance mode.

- Subscribes to `Login`, `Command`, and `TabComplete`.
- Registers `/maintenance` gated by the `maintenance.toggle` permission.
- Stores the enabled state under key `"enabled"` via `sweep_pdk::data_get` and `sweep_pdk::data_set` (persisted in `plugins/maintenance.data.json`).
- Supports `/maintenance` (shows current status), `/maintenance on`, and `/maintenance off`, with tab completion for `on` and `off`.
- On `Event::Login`, denies joining players with `&cThe network is in maintenance. Try again later.` unless `sweep_pdk::has_permission(&player.name, "maintenance.bypass")` returns `true`.

## Building the Examples

From inside an example directory (for instance `plugin-examples/welcome`):

```sh
cargo build --release --target wasm32-unknown-unknown
```

Copy the resulting `.wasm` from `target/wasm32-unknown-unknown/release/` into your `plugins/` directory and restart Sweep.
