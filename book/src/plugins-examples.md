# Example Plugins

The `plugin-examples/` directory contains nine working plugins built with `sweep-pdk`. Prebuilt `.wasm` files (`plugin-welcome.wasm`, `plugin-maintenance.wasm`, `plugin-announcer.wasm`, `plugin-tab.wasm`, `plugin-antivpn.wasm`, `plugin-selector.wasm`, `plugin-chat.wasm`, `plugin-motd.wasm` and `plugin-npcs.wasm`) are also attached to GitHub Releases.

## Welcome (`plugin-examples/welcome`)

Greets players when they first join the network and adds a `/hello` command.

- Subscribes to `Connected`, `Command`, and `TabComplete`.
- Registers `/hello` with no permission requirement.
- On `Event::Connected`, checks `previous.is_none()` so players are only greeted when joining the network, not when switching between backends.
- On `Event::Command` for `hello`, replies with the player's name and current server (or `"Only players can use /hello."` when run from the console).

## Maintenance (`plugin-examples/maintenance`)

Implements persistent network maintenance mode with configurable server-list status (plugin API 1.5).

- Subscribes to `Login`, `ServerList`, `Command`, and `TabComplete`.
- Registers `/maintenance` gated by the `maintenance.toggle` permission.
- Stores the enabled state under key `"enabled"` via `sweep_pdk::data_get` and `sweep_pdk::data_set` (persisted in `plugins/maintenance.data.json`), and loads `motd`, `version_name`, and `deny_message` from `plugins/maintenance.toml`.
- Supports `/maintenance` (shows current status), `/maintenance on`, `/maintenance off`, and `/maintenance reload`, with tab completion for `on`, `off`, and `reload`.
- On `Event::Login`, denies joining players with the configured `deny_message` (`&cThe network is in maintenance. Try again later.` by default) unless `sweep_pdk::has_permission(&player.name, "maintenance.bypass")` returns `true`.
- On `Event::ServerList`, when maintenance mode is enabled, replies with `version_name` (`"&cMaintenance"`), `version_protocol = -1`, and the configured `motd`.

## Announcer (`plugin-examples/announcer`)

Broadcasts a rotating list of announcements to every player on a timer (plugin API 1.1).

- Subscribes to `Connected`, `Timer`, `Command`, and `TabComplete`.
- Starts its repeating timer with the `schedule` operation when the first player connects.
- On each `Event::Timer`, sends the next message to everyone (`"player": "*"`).
- `/announcer list`, `/announcer add <text>`, `/announcer remove <n>` and `/announcer interval <seconds>` manage the messages, stored with `data_set`.
- `/announcer` requires the permission `announcer.admin`.

## Tab (`plugin-examples/tab`)

Provides a configurable tab list, header/footer, shared cross-server tab list, player name tags, scoreboard sidebar, boss bars, and text animations from `plugins/tab.toml` (plugin API 1.5).

- Subscribes to `Connected`, `Timer`, `Command`, and `TabComplete`.
- Configures header/footer (with per-server overrides), tab list formatting (with per-group and per-server overrides and weight sorting), `global_groups`, `[nametags]` defaults via `nametag`, optional sidebar, optional boss bars, and `%animation:<name>%` placeholders.
- Registers `/tab reload` (permission `tab.admin`) to reload `plugins/tab.toml` live.
- See [Tab Plugin](./plugins-tab.md) for full configuration, placeholder, and permission details.

## Anti-VPN (`plugin-examples/antivpn`)

Blocks VPNs, proxies, datacenter/hosting IPs, and optionally restricted countries at login time from `plugins/antivpn.toml` (plugin API 1.3).

- Subscribes to `Login`, `HttpResponse`, `Command`, and `TabComplete`, and declares `["proxycheck.io", "ip-api.com"]` in `Manifest::http`.
- Skips local/private/CGNAT IPs, whitelisted players or CIDRs, and players with `antivpn.bypass`, decides cached IPs immediately, and holds uncached logins while querying the configured provider asynchronously.
- Registers `/antivpn` (permission `antivpn.admin`) with `check`, `whitelist add|remove`, `reload`, and `stats`, and notifies online staff with `antivpn.alerts`.
- See [Anti-VPN Plugin](./plugins-antivpn.md) for configuration, privacy notes, commands, and permissions.

## Selector (`plugin-examples/selector`)

Provides a `/servers` (`/menu`) GUI server selector (with optional custom `head` textures), live player counts and status refresh, click sounds, and configurable welcome titles and action bars from `plugins/selector.toml` (plugin API 1.5).

- Subscribes to `Connected`, `Disconnect`, `Command`, `TabComplete`, `Timer`, `GuiClick`, and `GuiClose`.
- Opens a chest menu configured in `plugins/selector.toml` (defaults: `lobby` on slot 11 and `survival` on slot 15; each entry also accepts an optional `head` base64 texture), highlights the player's current server with glow and `&aYou are here` lore, plays `ui.button.click` when switching or `entity.villager.no` when already there, and refreshes open menus every 2 seconds via `gui_set`.
- Shows a configurable welcome title (`&b{server}` / `&7Welcome!`) and action bar when players connect.
- Registers `/servers` and `/menu` with no permission required by default (`permission = ""`), plus `/servers reload` (`selector.admin`).
- See [Selector Plugin](./plugins-selector.md) for configuration and command details.

## Chat (`plugin-examples/chat`)

Provides formatted global or per-server chat, case-insensitive word filtering, anti-spam, persistent mutes, and a staff chat channel from `plugins/chat.toml` (plugin API 1.5).

- Subscribes to `Chat`, `Disconnect`, `Command`, and `TabComplete`.
- Cancels incoming signed chat and broadcasts formatted lines (`%prefix%{player}%suffix%&7: &f{message}`) globally or to the sender's current server (`scope = "global" | "server"`).
- Filters words case-insensitively with `*`, enforces anti-spam cooldowns and repeat-message blocking, persists mutes via `data_set` (`/mute`, `/unmute`, `/mutes`, permission `chat.mute`), and provides `/sc <message>` (`chat.staff`) and `/chat reload` (`chat.admin`).
- See [Chat Plugin](./plugins-chat.md) for configuration, command, and permission details.

## MOTD (`plugin-examples/motd`)

Provides rotating or random 2-line MOTDs, customizable hover lines, per-virtual-host overrides, and an optional fake max player count from `plugins/motd.toml` (plugin API 1.5).

- Subscribes to `ServerList`, `Command`, and `TabComplete`.
- Answers `server_list` pings with sequential (`rotate`) or `random` 2-line MOTDs, custom `players` hover lines (`{online}`, `{max}`, `{host}`), optional `[hosts."..."]` overrides, and optional `fake_max_offset` (`max = online + N`).
- Registers `/motd reload` (permission `motd.admin`).
- See [MOTD Plugin](./plugins-motd.md) for configuration and command details.

## NPCs (`plugin-examples/npcs`)

Spawns proxy-side NPCs with dynamic holograms, player-tracking heads, click actions, and in-game `/npc` management from `plugins/npcs.toml` and `plugins/npcs.data.json` (plugin API 1.6).

- Subscribes to `Connected`, `Disconnect`, `NpcClick`, `Timer`, `Command`, and `TabComplete`, and enables `"console": true` in its manifest.
- Merges `[npc.<id>]` entries from `plugins/npcs.toml` with in-game creations and skin changes persisted via `data_set`, refreshes holograms using `{players}` / `{status}` every 5 seconds (`npc_update` only when changed), and dispatches `server`, `message`, or `command` actions on `npc_click` with a 1-second per-player cooldown.
- Registers `/npc create`, `/npc remove`, `/npc list`, `/npc skin`, and `/npc reload` (permission `npcs.admin`).
- See [NPCs Plugin](./plugins-npcs.md) for configuration, action, and command details.

## Inter-Plugin Example: Economy + Shop (API 1.11)

Two plugins can cooperate cleanly using `exports`, `depends`, `call`, and `emit` without sharing memory or files:

### `economy` plugin (exports `balance` and `withdraw`)

```rust
use sweep_pdk::{serde_json::json, Command, Event, EventKind, Manifest, Plugin, Response};

struct EconomyPlugin;

impl Plugin for EconomyPlugin {
    fn manifest() -> Manifest {
        Manifest::new("economy", "1.0.0")
            .exports(["balance", "withdraw"])
            .event(EventKind::Command)
            .command(Command::new("balance").description("Check your balance"))
    }

    fn on_event(event: Event) -> Option<Response> {
        match event {
            Event::Call { func, args, .. } => {
                let player = args["player"].as_str()?;
                let key = format!("bal:{player}");
                let current: i64 = sweep_pdk::data_get(&key).ok().flatten().unwrap_or(100);
                match func.as_str() {
                    "balance" => Some(Response::result(json!(current))),
                    "withdraw" => {
                        let amount = args["amount"].as_i64().unwrap_or(0);
                        if amount <= 0 || current < amount {
                            return Some(Response::result(json!({ "ok": false, "balance": current })));
                        }
                        let next = current - amount;
                        let _ = sweep_pdk::data_set(&key, next);
                        Some(Response::result(json!({ "ok": true, "balance": next })))
                    }
                    _ => None,
                }
            }
            Event::Command { player: Some(p), .. } => {
                let bal: i64 = sweep_pdk::data_get(&format!("bal:{}", p.name))
                    .ok()
                    .flatten()
                    .unwrap_or(100);
                Some(Response::reply(format!("&aBalance: &f${bal}")))
            }
            _ => None,
        }
    }
}

sweep_pdk::plugin!(EconomyPlugin);
```

### `shop` plugin (depends on `economy`, calls `withdraw`, emits `shop:purchase`)

```rust
use sweep_pdk::{serde_json::{json, Value}, Command, Event, EventKind, Manifest, Plugin, Response};

struct ShopPlugin;

impl Plugin for ShopPlugin {
    fn manifest() -> Manifest {
        Manifest::new("shop", "1.0.0")
            .depend("economy")
            .event(EventKind::Command)
            .command(Command::new("buy").description("Buy an item from the proxy shop"))
    }

    fn on_event(event: Event) -> Option<Response> {
        let Event::Command { player: Some(player), args, .. } = event else {
            return None;
        };
        let item = args.first().map(String::as_str).unwrap_or("rank");
        let price = 25i64;

        match sweep_pdk::call::<_, Value>(
            "economy",
            "withdraw",
            &json!({ "player": player.name, "amount": price }),
        ) {
            Ok(res) if res["ok"].as_bool() == Some(true) => {
                let _ = sweep_pdk::emit(
                    "shop:purchase",
                    &json!({ "player": player.name, "item": item, "price": price }),
                );
                let remaining = res["balance"].as_i64().unwrap_or(0);
                Some(Response::reply(format!(
                    "&aPurchased &f{item} &afor ${price}! Remaining balance: &f${remaining}"
                )))
            }
            Ok(res) => {
                let bal = res["balance"].as_i64().unwrap_or(0);
                Some(Response::reply(format!(
                    "&cNot enough funds (need ${price}, have ${bal})."
                )))
            }
            Err(err) => Some(Response::reply(format!("&cEconomy unavailable: {err}"))),
        }
    }
}

sweep_pdk::plugin!(ShopPlugin);
```

Any analytics or logging plugin can subscribe with `.custom_event("shop:purchase")` (or `.all_custom_events()`) to receive `Event::Custom` broadcasts whenever a purchase succeeds.

## Building the Examples

From inside an example directory (for instance `plugin-examples/welcome`):

```sh
cargo build --release --target wasm32-unknown-unknown
```

Copy the resulting `.wasm` from `target/wasm32-unknown-unknown/release/` into your `plugins/` directory and run `plugin load <file.wasm>` (or `plugin reload <name>`, or restart Sweep).

## TypeScript Examples (`pdk-ts/examples/`)

The TypeScript (AssemblyScript) PDK in `pdk-ts/examples/` includes three additional example plugins:

- **`hello` (`pdk-ts/examples/hello`):** greets new players, adds `/hello` with persistent visit counting (`dataGet`/`dataSet`), filters a banned word in chat, and runs a repeating timer.
- **`hub` (`pdk-ts/examples/hub`):** loads its configuration from `plugins/hub.toml` on `EventKind.Enable`, provides `/hub` to return players to the lobby, and falls back to the lobby on `EventKind.Kicked`.
- **`motd` (`pdk-ts/examples/motd`):** toggles persistent maintenance mode via `/maintenance` (with tab completion), customizes the server list ping (`EventKind.ServerList`), and blocks non-bypass logins while maintenance is active.

Build and test all TypeScript examples from `pdk-ts/` with `npm test` (or `npm run build:examples`).
