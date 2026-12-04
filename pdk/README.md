# sweep-pdk

Rust Plugin Development Kit for [Sweep](https://github.com/00Phonix00/sweep) WebAssembly plugins (ABI version 1, see `../docs/plugins.md`).

## Setup

Add `sweep-pdk` to your plugin crate (`Cargo.toml`):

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

## Example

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

You can also pass `(manifest, on_event)` functions directly: `sweep_pdk::plugin!(manifest, on_event);`.

## Building and Installing

1. Ensure the `wasm32-unknown-unknown` target is installed:

   ```sh
   rustup target add wasm32-unknown-unknown
   ```

2. Build the release `.wasm` binary:

   ```sh
   cargo build --release --target wasm32-unknown-unknown
   ```

3. Copy `target/wasm32-unknown-unknown/release/<crate_name>.wasm` into Sweep's `plugins/` folder (next to `sweep.toml`) and start Sweep.
