# Sweep

A small Minecraft proxy written in Rust, meant to replace Velocity for simple networks.

- **Versions:** Minecraft 1.20.2 – 26.2 (protocols 764–776), all at once.
- **`/server`** lists servers; **`/server <name>`** moves the player to that server.
- **Mojang authentication** (online mode), compression, and encryption.
- **Player-info forwarding:** `modern` (Velocity/Paper), `legacy` (BungeeCord), or `none`.
- **Fallback:** if a backend kicks a player or crashes, Sweep moves them to the next server in `try`.
- **Seamless switching** (`seamless_switch = true`): changes server with no loading screen at all, like a teleport.
- **Tab completion** for `/server`, and clickable server names in its list.

## Run

```bash
cargo build --release
./target/release/sweep            # uses ./sweep.toml, creating it on first run
./target/release/sweep my.toml    # or a custom path
```

Set `RUST_LOG=debug` for more detailed logs.

## Configure

The first time Sweep runs, it writes a commented `sweep.toml` with a random forwarding secret:

```toml
bind = "0.0.0.0:25565"
motd = "&3A Sweep proxy"
max_players = 500
online_mode = true
compression_threshold = 256
forwarding = "modern"
forwarding_secret = "..."
try = ["lobby"]

[servers]
lobby = "127.0.0.1:30066"
survival = "127.0.0.1:30067"
```

Backend servers must have `online-mode=false` in `server.properties`. Then turn on forwarding on each backend:

- **modern** (recommended, Paper): in `config/paper-global.yml`, set `proxies.velocity.enabled: true`, `online-mode: true`, and `secret:` to the same value as `forwarding_secret`.
- **legacy**: in `spigot.yml`, set `settings.bungeecord: true`.

## How it works

Sweep parses only the packets it needs: handshake, login, a few configuration and play packets, and chat commands. It relays everything else unchanged. Switching servers uses the configuration phase added in 1.20.2: Sweep logs into the new backend first, then sends the client *Start Configuration*. Once the client acknowledges, Sweep replays its settings and brand to the new backend and relays from there. Because the new backend sends a fresh world, no dimension tricks are needed.

With `seamless_switch`, Sweep runs the new backend's configuration phase itself, without the client. It compares the registries, tags and feature flags against what the client already has, ignoring the order Paper happens to send them in. If they match and the new server spawns the player in the same dimension, the client keeps its world, and Sweep:

- unloads the old server's chunks and entities, and removes its effects, scoreboards, tab entries, boss bars and title;
- applies what the new server's join packet says (game mode, view distance, ...) without sending that packet, which is what would trigger the terrain screen;
- swaps the player's entity id in every packet that carries entity ids, because each server gives the player a different id and the client keeps its original one.

If anything differs (another version or datapack), or the new server asks for something the player must answer (resource pack, dialog, code of conduct), Sweep falls back to the normal switch automatically. A switch to a different dimension shows the terrain screen, as a portal would.

The per-version packet layouts for this come from [minecraft-data](https://github.com/PrismarineJS/minecraft-data): `tools/gen_packets.py` generates `src/packets.rs` from it and checks every layout it relies on. Screen-free switching covers 1.20.2-26.1; 26.2 isn't in minecraft-data yet, so it gets the normal switch.

All packet ids are in `src/versions.rs`. Supporting a new Minecraft version usually takes just one more column there.

## Limitations

- Clients older than 1.20.2 are refused, because server switching on those versions works in a completely different way.
- There are no permissions: any player can use `/server`.
- Screen-free switching was tested on 1.21.11; the other versions use generated packet tables and are untested.

## License

Sweep is free software: you can redistribute it and/or modify it under the terms of the
GNU General Public License as published by the Free Software Foundation, either version 3
of the License, or (at your option) any later version. See [LICENSE](LICENSE).
