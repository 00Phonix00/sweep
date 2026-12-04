# Commands

Sweep provides built-in commands for players in game and for operators on the stdin console. Loaded `.wasm` plugins can also register custom commands that work in both places.

## In-Game Commands

Sweep injects permitted proxy commands into the client's command tree so they support tab completion and do not appear as unknown commands.

| Command | Description | Permission | Default |
| --- | --- | --- | --- |
| `/server` | List servers with live online/offline status and player counts. Server names are clickable; offline servers are greyed out. | `sweep.command.server` | Allowed unless `false` |
| `/server <name>` | Switch to backend `<name>`. | `sweep.command.server` and `sweep.server.<name>` | Allowed unless `false` |
| `/send <player\|all> <server>` | Move a player or everyone to `<server>`. | `sweep.command.send` | Denied unless granted |
| `/glist` | List online players, grouped by server. | `sweep.command.glist` | Denied unless granted |
| `/alert <message>` | Broadcast a message to all connected players. | `sweep.command.alert` | Denied unless granted |
| `/perm <...>` | Manage users, groups, and permission nodes. | `sweep.command.perm` | Denied unless granted |

Plugin commands check the `permission` field declared in the plugin's manifest (if any) and are denied unless granted.

## Console Commands

Sweep reads commands from standard input while running. The console runs without permission checks. If stdin reaches EOF (for example when running under `systemd`), Sweep keeps running without a console.

| Command | Description |
| --- | --- |
| `help` | Show the list of built-in console commands. |
| `list` | List online players, grouped by server. |
| `servers` | Show configured backend servers, their ping status, ping latency, and player count via Sweep. |
| `send <player\|all> <server>` | Move a player (or everyone) to a server. |
| `kick <player> [reason]` | Disconnect a player with an optional reason. |
| `alert <message>` | Broadcast a message to all players. |
| `perm <...>` | Manage users, groups, and permissions. |
| `plugins` | List loaded plugins and their versions. |
| `reload` | Reload `sweep.toml` (every setting except `bind`). |
| `stop` | Shut down the proxy cleanly (`end` and `shutdown` are aliases). |
| `<plugin command>` | Run any command registered by a loaded plugin. |

Pressing `Ctrl-C` (`SIGINT`) or running `stop` kicks all connected players with a shutdown message and waits briefly so disconnect packets flush before exiting.
