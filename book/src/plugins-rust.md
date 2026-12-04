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
- **Logging:** `log_debug`, `log_info`, `log_warn`, `log_error`, and the formatting macros `sweep_pdk::debug!`, `info!`, `warn!`, `error!`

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
