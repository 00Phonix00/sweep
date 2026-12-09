# Writing a Plugin in Rust

Any language that compiles to `wasm32-unknown-unknown` can target Sweep's plugin ABI (v1, API 1.11). For Rust, the repository provides the `sweep-pdk` crate in `pdk/`, which handles memory allocation, JSON serialization, WebAssembly exports, and native unit testing.

## Project Setup

Create a library crate with `crate-type = ["cdylib"]` and add `sweep-pdk` as a dependency:

```toml
[package]
name = "my-plugin"
version = "0.1.0"
edition = "2024"

[workspace]

[lib]
crate-type = ["cdylib"]

[dependencies]
sweep-pdk = { path = "../../pdk" }

[profile.release]
opt-level = "s"
lto = true
strip = true
```

## Implementing `Plugin`

Implement `sweep_pdk::Plugin` and invoke `sweep_pdk::plugin!(MyPlugin);`:

```rust
use sweep_pdk::{Command, Event, EventKind, Manifest, Plugin, Response};

struct HelloPlugin;

impl Plugin for HelloPlugin {
    fn manifest() -> Manifest {
        Manifest::new("hello", "0.1.0")
            .event(EventKind::Connected)
            .command(Command::new("hello").description("Say hello"))
    }

    fn on_event(event: Event) -> Option<Response> {
        match event {
            Event::Connected { player, previous, .. } => {
                if previous.is_none() {
                    let _ = sweep_pdk::message(&player.name, "&aWelcome!");
                }
                None
            }
            Event::Command { player, .. } => {
                let name = player.map(|p| p.name).unwrap_or_else(|| "console".into());
                Some(Response::reply(format!("Hello, {name}!")))
            }
            _ => None,
        }
    }
}

sweep_pdk::plugin!(HelloPlugin);
```

You can also pass standalone functions instead of a trait implementation: `sweep_pdk::plugin!(manifest, on_event);`.

## Available Host Helpers

`sweep_pdk` exposes typed wrappers over Sweep's `host_call` and `log` imports (API 1.0–1.11):

- **Players and servers:** `players()`, `player(name_or_uuid)`, `servers()`, `player_position(player)`
- **Actions and rich text:** `message(player, text)`, `broadcast(text)`, `message_component(player, component)`, `broadcast_component(component)`, `message_component_with(component, filter)`, `send(player, server)`, `kick(player, reason)`, `transfer(player, host, port)`
- **Permissions:** `has_permission(player, permission)`, plus mutation ops (with `Manifest::permissions(true)`): `perm_user_set(...)`, `perm_user_unset(...)`, `perm_user_group_add(...)`, `perm_user_group_remove(...)`
- **Per-plugin JSON storage (`plugins/<name>.data.json`):** `data_get(key)`, `data_set(key, value)`, `data_delete(key)`, `data_keys(prefix)`
- **Config, proxy info, time, HTTP, console:** `config(default_toml)`, `proxy_info()`, `time_ms()`, `http(req)`, `login_decision(player, deny)`, `console(command)`
- **Timers:** `schedule_every(id, secs)`, `schedule_after(id, secs)`, `schedule_every_ms(id, ms)`, `schedule_after_ms(id, ms)`, `cancel(id)`
- **Tab list, HUD, and name tags:** `hud_settings(settings)`, `tab(updates)`, `tab_global(groups)`, `bossbar(updates)`, `sidebar(updates)`, `nametag(updates)`
- **Titles, sounds, menus, and NPCs:** `title`, `actionbar`, `sound`, `stop_sound`, `gui_open`, `gui_set`, `gui_close`, `npc_create`, `npc_update`, `npc_remove`, `npc_list`
- **Anti-cheat and vanish (API 1.9–1.10):** `anticheat_info`, `anticheat_exempt`, `anticheat_reset`, `vanish`, `is_vanished`
- **Inter-plugin calls and custom events (API 1.11):** `call::<A, R>(plugin, fn_name, &args)`, `call_raw(plugin, fn_name, &args)`, `emit(channel, &data)`, plus `Manifest::export` / `exports`, `depend` / `depends`, `soft_depend` / `soft_depends`, `custom_event`, `all_custom_events`, `Event::Call`, `Event::Custom`, and `Response::result` / `Response::result_json`
- **Logging:** `log_debug`, `log_info`, `log_warn`, `log_error`, and the formatting macros `sweep_pdk::debug!`, `info!`, `warn!`, `error!`

Commands support `.alias(...)` / `.aliases(...)`, and plugins can subscribe to lifecycle and proxy events including `Event::Enable`, `Event::Disable`, `Event::ServerStatus`, and cancellable `Event::PlayerCommand`.

## Tab list and HUD

Sweep lets plugins own the tab list header/footer, display names, cross-server global tab groups, boss bars, and the sidebar. All text fields (and `order_template`) are **templates** rendered natively by Sweep per player on its own timer (`hud_settings`), sending packets only when the rendered output changes. Set persistent defaults on `Event::Enable` using `"*"`, and apply per-player overrides on `Event::Connected` (using `.reset()` so stale overrides from a previous server are dropped):

```rust
use sweep_pdk::{
    Animation, BarColor, BarStyle, BossBarUpdate, Event, EventKind, HudSettings, Manifest,
    SidebarUpdate, TabUpdate,
};

fn manifest() -> Manifest {
    Manifest::new("hud", "1.0.0")
        .event(EventKind::Enable)
        .event(EventKind::Connected)
}

fn on_event(event: Event) -> Option<sweep_pdk::Response> {
    match event {
        Event::Enable { .. } => {
            let _ = sweep_pdk::hud_settings(
                &HudSettings::new()
                    .refresh_ms(1000)
                    .animation(
                        "title",
                        Animation::new(250, vec!["&bMY NETWORK".into(), "&3MY NETWORK".into()]),
                    ),
            );
            let _ = sweep_pdk::tab_global(Some(&[vec!["*".into()]]));
            let _ = sweep_pdk::tab(&[TabUpdate::new("*")
                .header("%animation:title%\n&7Online: &f%online%&7/&f%max%")
                .footer("&7Server: &f%server% &8| &7Ping: %ping_colored%ms")
                .display("%prefix%%player%%suffix%")
                .order_template("%weight%")]);
            let _ = sweep_pdk::bossbar(&[BossBarUpdate::show("*", "news", "&eWelcome, &f%player%&e!")
                .progress(1.0)
                .color(BarColor::Yellow)
                .style(BarStyle::Progress)]);
            let _ = sweep_pdk::sidebar(&[SidebarUpdate::show(
                "*",
                "%animation:title%",
                vec!["&7Group: &f%group%".into(), "&7Server: &f%server%".into()],
            )]);
        }
        Event::Connected { player, server, .. } => {
            // Per-player overrides (starting with .reset() to clear any previous server's overrides).
            let tab_override = if server == "lobby" {
                TabUpdate::new(&player.name).reset().header("&b&lLOBBY")
            } else {
                TabUpdate::new(&player.name).reset()
            };
            let sidebar_override = if server == "minigames" {
                SidebarUpdate::remove(&player.name).reset()
            } else {
                SidebarUpdate::new(&player.name).reset()
            };
            let _ = sweep_pdk::tab(&[tab_override]);
            let _ = sweep_pdk::sidebar(&[sidebar_override]);
        }
        _ => {}
    }
    None
}

sweep_pdk::plugin!(manifest, on_event);
```

## Unit Testing (`sweep_pdk::testing::MockHost`)

On non-`wasm32` targets, `sweep-pdk` provides `sweep_pdk::testing::MockHost` so you can run native `cargo test` unit tests against your `Plugin::on_event` implementation without a live Sweep proxy:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use sweep_pdk::testing::{MockHost, test_player};

    #[test]
    fn greets_new_player() {
        let mut host = MockHost::new().with_player(test_player("Notch"));
        let resp = host.dispatch::<HelloPlugin>(Event::Connected {
            player: test_player("Notch"),
            server: "lobby".into(),
            previous: None,
        });
        assert!(resp.is_none());
        assert_eq!(
            host.messages(),
            vec![("Notch".to_owned(), "&aWelcome!".to_owned())]
        );
    }
}
```

`MockHost` runs thread-locally (so parallel `cargo test` tests never interfere) and records messages, kicks, transfers, KV storage, permissions, timers, and logs.

## Building and Installing

1. Install the `wasm32-unknown-unknown` target:

   ```sh
   rustup target add wasm32-unknown-unknown
   ```

2. Build the release `.wasm` module:

   ```sh
   cargo build --release --target wasm32-unknown-unknown
   ```

3. Copy `target/wasm32-unknown-unknown/release/<crate_name>.wasm` into Sweep's `plugins/` folder (next to `sweep.toml`) and load it live with `plugin load <file.wasm>` (or `plugin reload <name>`, or enable `plugins_auto_reload = true` in `sweep.toml` during development).
