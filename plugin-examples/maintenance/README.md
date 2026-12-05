# maintenance

Example Sweep plugin (API 1.5) built with `sweep-pdk` implementing persistent network maintenance mode.

- Adds `/maintenance [on|off|reload]` (requires `maintenance.toggle`, or console) to show or toggle maintenance mode and reload `plugins/maintenance.toml`.
- Persists the enabled state under the `enabled` key via `data_get` / `data_set` (`plugins/maintenance.data.json`).
- Suggests `on`, `off`, and `reload` during tab completion.
- On `login`, denies joining players with the configured `deny_message` (`&cThe network is in maintenance. Try again later.` by default) when enabled, unless `has_permission` grants `maintenance.bypass`.
- On `server_list`, when maintenance mode is enabled, replies with `version_name` (`"&cMaintenance"`), `version_protocol = -1` (shown in red by the client), and the configured `motd`.

## Default Configuration (`plugins/maintenance.toml`)

```toml
# Sweep maintenance plugin configuration (plugins/maintenance.toml).
# Reload changes with `/maintenance reload` (requires `maintenance.toggle`).
# Maintenance mode state (`on` / `off`) is persisted separately in `plugins/maintenance.data.json`.

# Two-line MOTD shown in the server list while maintenance mode is enabled (`&` color codes).
motd = "&c&lMAINTENANCE\n&7The network is currently under maintenance."

# Version string shown in red in the server list while maintenance mode is enabled.
version_name = "&cMaintenance"

# Disconnect reason shown to players without `maintenance.bypass` when trying to join.
deny_message = "&cThe network is in maintenance. Try again later."
```

## Build

```sh
cargo build --release --target wasm32-unknown-unknown
```

Copy `target/wasm32-unknown-unknown/release/maintenance.wasm` into Sweep's `plugins/` folder.
