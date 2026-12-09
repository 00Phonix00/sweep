# Integrated Vanish

Sweep includes a proxy-level `/vanish` system that hides vanished staff from every player who lacks `sweep.vanish.see`, across all backend servers, without requiring backend plugins for visibility filtering.

When nobody is vanished, Sweep checks a single global atomic counter and skips all packet filtering at zero cost.

## Commands

| Command | Description | Permission |
| --- | --- | --- |
| `/vanish` (alias `/v`) | Toggle your own vanish state. | `sweep.command.vanish` |
| `/vanish <player>` | Toggle vanish for another player. | `sweep.command.vanish` and `sweep.command.vanish.others` |
| `vanish <player> [on\|off]` (console) | Toggle or explicitly set vanish for a player (or offline UUID). | Console |
| `vanish list` (console) | List currently online vanished players and persisted offline vanished UUIDs. | Console |

## Permissions

| Node | Effect | Default |
| --- | --- | --- |
| `sweep.command.vanish` | Use `/vanish` / `/v` on yourself. | Denied |
| `sweep.command.vanish.others` | Use `/vanish <player>` on other players. | Denied |
| `sweep.vanish.see` | See vanished players normally in tab, in world, in `/glist`, in `/server` counts, and in tab completion. | Denied |
| `sweep.vanish.auto` | Automatically join vanished (configurable via `auto_vanish_permission`). | Denied |

Viewer checks for `sweep.vanish.see` are cached for 5 seconds per session and invalidated immediately whenever permissions change or the viewer switches servers.

## Configuration

Configure `[vanish]` in `sweep.toml`:

```toml
[vanish]
enabled = true
auto_vanish_permission = "sweep.vanish.auto"
actionbar = "&7You are vanished"
storage_file = "vanish.json"
```

- **`enabled`**: Master switch for `/vanish` (`true` by default).
- **`auto_vanish_permission`**: Players holding this permission join vanished automatically. Set to `""` to disable.
- **`actionbar`**: Reminder message (`&` and `&#RRGGBB` color codes supported) sent to vanished players' action bar every 2 seconds while in Play. Set to `""` to disable.
- **`storage_file`**: Path relative to `sweep.toml` where vanished UUIDs are stored atomically (`vanish.json` by default). Vanish state persists across server switches, reconnects, and proxy restarts.

## What Sweep Hides

For every viewer lacking `sweep.vanish.see`:

- **Tab list:** Strips vanished players from backend `player_info_update` packets, sends `player_info_remove` when an online player vanishes, and re-adds them with their stored profile, properties, gamemode, latency, and display name when they unvanish. Sweep's global tab list (`tab_global`) and proxy nametag teams also exclude vanished players.
- **World entities:** Drops `spawn_entity` for vanished players and drops every entity packet referencing their hidden entity ID (movement, rotation, head rotation, teleports, position sync, metadata, equipment, animations, potion effects, velocity, attributes, attach, damage events, hurt animations, entity events, entity sounds), while stripping hidden passengers from `set_passengers` and hidden IDs from `remove_entities`. While hidden, Sweep tracks the entity's latest position, rotation, metadata, and equipment per viewer so unvanishing replays a fresh `spawn_entity` + `head_rotation` + metadata + equipment at their current position immediately.
- **Counts, samples, and suggestions:** Excludes vanished players from server list pings (online count and player sample), `/glist` and `/server` counts for non-staff viewers, HUD placeholders (`%online%`, `%server_online%`), BungeeCord `PlayerCount`/`PlayerList` queries, proxy command tab completion (`/send`, `/kick`, `/perm`), and backend command suggestion packets (such as `/msg <tab>`).

## Backend Servers and Chat Messages

Because Sweep operates at the proxy layer, backend servers still see vanished players normally. This means:

- Proxy-level visibility (tab list, world entities, counts, pings, suggestions, global tab) works consistently across every backend server.
- **Backend-generated chat messages** (such as vanilla/Paper join, quit, advancement, or death broadcasts) are produced by the backend server and are **not** suppressed by Sweep. If you also want backend-side join/quit/death messages or mob targeting suppressed, install a backend vanish plugin on your Paper servers alongside Sweep (or coordinate both via Sweep's plugin API 1.10 `vanish` event and plugin messaging).

## Plugin Integration (API 1.10)

WebAssembly plugins targeting API **1.10** can integrate with `/vanish`:

- Every `player` JSON object includes `"vanished": true | false`.
- Subscribe to the `vanish` event (`{"event": "vanish", "player": ..., "vanished": bool}`) to react when a player vanishes or unvanishes.
- Call `{"op": "vanish", "player": "Notch", "vanished": true}` (`-> {"ok": bool}`) to toggle vanish programmatically.
- Call `{"op": "is_vanished", "player": "Notch"}` (`-> bool`) to query vanish state.
- Pass `"include_vanished": false` to `{"op": "players"}` to filter out vanished players (omitting it returns all players with their `"vanished"` flag).
