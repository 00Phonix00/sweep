# Example Plugins

The `plugin-examples/` directory contains five working plugins built with `sweep-pdk`. Prebuilt `.wasm` files (`plugin-welcome.wasm`, `plugin-maintenance.wasm`, `plugin-announcer.wasm`, `plugin-tab.wasm` and `plugin-antivpn.wasm`) are also attached to GitHub Releases.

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

## Announcer (`plugin-examples/announcer`)

Broadcasts a rotating list of announcements to every player on a timer (plugin API 1.1).

- Subscribes to `Connected`, `Timer`, `Command`, and `TabComplete`.
- Starts its repeating timer with the `schedule` operation when the first player connects.
- On each `Event::Timer`, sends the next message to everyone (`"player": "*"`).
- `/announcer list`, `/announcer add <text>`, `/announcer remove <n>` and `/announcer interval <seconds>` manage the messages, stored with `data_set`.
- `/announcer` requires the permission `announcer.admin`.

## Tab (`plugin-examples/tab`)

Provides a configurable tab list, header/footer, shared cross-server tab list, scoreboard sidebar, boss bars, and text animations from `plugins/tab.toml` (plugin API 1.2).

- Subscribes to `Connected`, `Timer`, `Command`, and `TabComplete`.
- Configures header/footer (with per-server overrides), tab list formatting (with per-group and per-server overrides and weight sorting), `global_groups`, optional sidebar, optional boss bars, and `%animation:<name>%` placeholders.
- Registers `/tab reload` (permission `tab.admin`) to reload `plugins/tab.toml` live.
- See [Tab Plugin](./plugins-tab.md) for full configuration, placeholder, and permission details.

## Anti-VPN (`plugin-examples/antivpn`)

Blocks VPNs, proxies, datacenter/hosting IPs, and optionally restricted countries at login time from `plugins/antivpn.toml` (plugin API 1.3).

- Subscribes to `Login`, `HttpResponse`, `Command`, and `TabComplete`, and declares `["proxycheck.io", "ip-api.com"]` in `Manifest::http`.
- Skips local/private/CGNAT IPs, whitelisted players or CIDRs, and players with `antivpn.bypass`, decides cached IPs immediately, and holds uncached logins while querying the configured provider asynchronously.
- Registers `/antivpn` (permission `antivpn.admin`) with `check`, `whitelist add|remove`, `reload`, and `stats`, and notifies online staff with `antivpn.alerts`.
- See [Anti-VPN Plugin](./plugins-antivpn.md) for configuration, privacy notes, commands, and permissions.

## Building the Examples

From inside an example directory (for instance `plugin-examples/welcome`):

```sh
cargo build --release --target wasm32-unknown-unknown
```

Copy the resulting `.wasm` from `target/wasm32-unknown-unknown/release/` into your `plugins/` directory and restart Sweep.
