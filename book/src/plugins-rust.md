# Writing a Plugin in Rust

Any language that compiles to `wasm32-unknown-unknown` can target Sweep's plugin ABI. For Rust, the repository provides the `sweep-pdk` crate in `pdk/`, which handles memory allocation, JSON serialization, and WebAssembly exports.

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

`sweep_pdk` exposes typed wrappers over Sweep's `host_call` and `log` imports:

- **Players and servers:** `players()`, `player(name_or_uuid)`, `servers()`
- **Actions:** `message(player, text)`, `broadcast(text)`, `send(player, server)`, `kick(player, reason)`
- **Permissions:** `has_permission(player, permission)`
- **Per-plugin JSON storage (`plugins/<name>.data.json`):** `data_get(key)`, `data_set(key, value)`, `data_delete(key)`
- **Config, proxy info, and time (1.2):** `config(default_toml)`, `proxy_info()`, `time_ms()`
- **Timers:** `schedule_every(id, secs)`, `schedule_after(id, secs)`, `schedule_every_ms(id, ms)`, `schedule_after_ms(id, ms)`, `cancel(id)`
- **Tab list and HUD (1.2):** `hud_settings(settings)`, `tab(updates)`, `tab_global(groups)`, `bossbar(updates)`, `sidebar(updates)`
- **Logging:** `log_debug`, `log_info`, `log_warn`, `log_error`, and the formatting macros `sweep_pdk::debug!`, `info!`, `warn!`, `error!`

## Tab list and HUD

Sweep 1.2 lets plugins own the tab list header/footer, display names, cross-server global tab groups, boss bars, and the sidebar. All text fields (and `order_template`) are **templates** rendered natively by Sweep per player on its own timer (`hud_settings`), sending packets only when the rendered output changes. Set persistent defaults with `"*"`, and apply per-player overrides on `connected` (using `.reset()` so stale overrides from a previous server are dropped):

```rust
use std::sync::atomic::{AtomicBool, Ordering};
use sweep_pdk::{
    Animation, BarColor, BarStyle, BossBarUpdate, Event, EventKind, HudSettings, Manifest,
    SidebarUpdate, TabUpdate,
};

static INITIALIZED: AtomicBool = AtomicBool::new(false);

fn manifest() -> Manifest {
    Manifest::new("hud", "1.0.0").event(EventKind::Connected)
}

fn on_event(event: Event) -> Option<sweep_pdk::Response> {
    let Event::Connected { player, server, .. } = event else {
        return None;
    };

    if !INITIALIZED.swap(true, Ordering::Relaxed) {
        let _ = sweep_pdk::hud_settings(
            &HudSettings::new()
                .refresh_ms(1000)
                .animation("title", Animation::new(250, vec!["&bMY NETWORK".into(), "&3MY NETWORK".into()])),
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
    None
}

sweep_pdk::plugin!(manifest, on_event);
```

## Building and Installing

1. Install the `wasm32-unknown-unknown` target:

   ```sh
   rustup target add wasm32-unknown-unknown
   ```

2. Build the release `.wasm` module:

   ```sh
   cargo build --release --target wasm32-unknown-unknown
   ```

3. Copy `target/wasm32-unknown-unknown/release/<crate_name>.wasm` into Sweep's `plugins/` folder (next to `sweep.toml`) and start Sweep.
