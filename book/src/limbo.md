# Integrated Limbo

Sweep includes a built-in virtual server ("limbo") hosted directly by the proxy with no backend server process required. Players in limbo are held in an empty void world while plugins and proxy features continue to work.

Common uses include holding players when all backend servers are offline (`join_when_down` or `fallback`), building custom queues or auth/verification screens with proxy GUIs and titles, or AFK parking.

## Enabling and Configuration

Limbo is inactive by default. It becomes active when **either**:

- `enabled = true` in the `[limbo]` section of `sweep.toml`, or
- any enabled `.wasm` plugin declares `"limbo": true` in its manifest (re-checked on plugin load, reload, and unload).

When inactive, the limbo name is unknown everywhere (just like an unconfigured server).

```toml
[limbo]
enabled = false
name = "limbo"
gamemode = "spectator"
x = 0.5
y = 100.0
z = 0.5
yaw = 0.0
pitch = 0.0
fallback = false
join_when_down = false
probe = true
listed = false
reconnect = true
reconnect_delay_ms = 250
```

- `name` must be non-empty and must not clash with any server in `[servers]` or group in `[groups]`.
- `gamemode` can be `"spectator"` (default, flying enabled), `"creative"`, `"adventure"`, or `"survival"`.
- `fallback = true` moves players to limbo instead of disconnecting them if a backend kicks them or goes down and no other server is reachable.
- `join_when_down = true` sends joining players to limbo instead of refusing them when every server in `try` is down.
- `listed = true` includes the limbo in `/server` and `/server` tab completion. Even with `listed = false`, `/server <name>`, `/send`, and plugins (`send`, `choose_server`, `kicked` fallback) can send players to limbo while it is active.
- `reconnect = true` (default) automatically moves players who were placed in limbo by `fallback` or `join_when_down` back to their previous server (or `try` server) as soon as a backend recovers. Players moved to limbo deliberately (via `/server`, `/send`, or a plugin) are not auto-reconnected.
- `reconnect_delay_ms` (`250` ms by default) staggers automatic reconnects between players so a recovering backend is not hit by all players at once.

## Registry Capture and Probing

Minecraft 1.20.2+ clients require a full configuration phase (feature flags, known packs, registry data, and tags) plus a Play Login packet matching their protocol version before entering a world.

- **Automatic capture:** While limbo is active, whenever any player connects to a backend server, Sweep records the backend's configuration packets and Play Login packet for that client's protocol version and saves them to `limbo/protocol-<P>.bin` next to `sweep.toml` (loaded at startup).
- **Startup probing (`probe = true`):** At startup and on `reload`, if a backend's protocol version does not have a capture yet, Sweep opens a brief backend connection as a fake player named `SweepLimbo` (using the offline UUID for `SweepLimbo` and your configured `forwarding` mode) to capture its registries and then disconnects.

If a player already in play on a backend is moved to limbo, Sweep clears their old world and puts them straight into limbo without a Login/Respawn screen (no capture file needed). If a player joins **directly** into limbo (via `join_when_down` or `choose_server`) and no capture exists yet for their protocol version, Sweep disconnects them with `"No server is available right now. Please try again later."`.

## Behaviour in Limbo

While in limbo, a player has no backend connection:

- Sweep sends keep-alive packets every 10 seconds and drops unresponsive clients after 30 seconds.
- Players see an empty chunk column around `(x, z)` at the configured spawn position and game mode.
- Proxy commands (`/server`, `/send`, `/glist`, `/alert`, `/kick`, `/reload`, `/perm`, `/plugin`, `/restart`) and plugin commands work normally; unknown commands reply with `"Unknown command."`.
- Proxy GUIs, titles, action bars, sounds, chat messages, boss bars, sidebars, tab lists, name tags, `chat` events, declared `plugin_message` channels, and proxy NPCs whose `server` matches `limbo.name` all work (nothing is forwarded to a backend).
- Moving a player from limbo to a backend server via `/server`, `/send`, or a plugin works like any normal server switch.
