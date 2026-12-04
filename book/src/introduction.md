# Sweep

Sweep is a small Minecraft proxy written in Rust, meant to replace Velocity for simple networks.

## Features

- **Minecraft versions:** supports 1.20.2 through 26.2 (protocols 764-776) simultaneously.
- **Server switching:** `/server` lists servers with live online/offline status and clickable names; `/server <name>` moves the player to that server.
- **Seamless switching:** when `seamless_switch = true`, switches between compatible servers without showing a loading screen.
- **Authentication and transport:** Mojang online-mode authentication, zlib compression, and encryption.
- **Player-info forwarding:** `modern` (Velocity/Paper), `legacy` (BungeeCord), or `none`.
- **Fallback:** if a backend kicks a player or crashes, Sweep moves them to the next server in `try`.
- **Forced hosts:** routes players to specific servers based on the domain they connected with.
- **Operator console:** reads commands from stdin, with live `reload` of `sweep.toml` and clean shutdown.
- **Admin commands:** `/send`, `/glist`, `/alert`, and `/perm` in game and on the console, with tab completion.
- **Permissions:** LuckPerms-compatible SQL permissions (SQLite or shared MySQL/MariaDB).
- **WebAssembly plugins:** sandboxed `.wasm` plugins for events, custom commands, and server routing.
- **PROXY protocol:** v1 and v2 support for running behind TCPShield, HAProxy, nginx, or load balancers.

## License

Sweep is free software licensed under the GNU General Public License, version 3 or later.
