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
| `/kick <player> [reason]` | Disconnect a player with an optional reason. | `sweep.command.kick` | Denied unless granted |
| `/reload` | Reload `sweep.toml` (every setting except `bind`). | `sweep.command.reload` | Denied unless granted |
| `/perm <...>` | Manage users, groups, and permission nodes. | `sweep.command.perm` | Denied unless granted |
| `/plugin <list\|load\|reload\|unload> ...` | Manage plugins without restarting (see the console command below). | `sweep.command.plugin` | Denied unless granted |
| `/ac <alerts\|info\|reset\|exempt\|top\|checks>` | Manage Sweep's integrated anti-cheat (alias `/anticheat`). | `sweep.command.anticheat` | Denied unless granted |
| `/vanish [player]` | Toggle vanish for yourself or another player (alias `/v`). | `sweep.command.vanish` (others: `sweep.command.vanish.others`) | Denied unless granted |
| `/restart` | Restart Sweep without dropping 1.20.5+ clients (Unix only; Linux and macOS). | `sweep.command.restart` | Denied unless granted |

Plugin commands check the `permission` field declared in the plugin's manifest (if any) and are denied unless granted.

## Console Commands

Sweep reads commands from standard input while running. The console runs without permission checks. If stdin reaches EOF (for example when running under `systemd` or Docker), Sweep keeps running without a console; you can still run any console command remotely over a local Unix socket using `control_socket` and `sweep ctl <command>` (see [Operations](./operations.md#headless-control-socket-sweep-ctl)).

| Command | Description |
| --- | --- |
| `help` | Show the list of built-in console commands. |
| `list` | List online players, grouped by server. |
| `servers` | Show configured backend servers, their ping status, ping latency, and player count via Sweep. |
| `send <player\|all> <server>` | Move a player (or everyone) to a server. |
| `kick <player> [reason]` | Disconnect a player with an optional reason. |
| `alert <message>` | Broadcast a message to all players. |
| `perm <...>` | Manage users, groups, and permissions. |
| `ac <info\|reset\|exempt\|top\|checks>` | Inspect and manage Sweep's integrated anti-cheat (alias `anticheat`). |
| `vanish <player\|list>` | Toggle vanish for a player or list vanished players (alias `v`). |
| `plugins` | List loaded plugins and their versions. |
| `plugin list` | List plugins with version, file, enabled/disabled state and subscribed events. |
| `plugin load <file.wasm>` | Load a new plugin file from `plugins_dir`. |
| `plugin reload <name\|all>` | Re-read a plugin's `.wasm` from disk and swap it in. The old instance keeps running if the new one fails to load. |
| `plugin unload <name>` | Unload a plugin. |
| `reload` | Reload `sweep.toml` (every setting except `bind`). |
| `restart` | Restart Sweep without dropping 1.20.5+ clients (Unix only; prints an error on Windows). |
| `stop` | Shut down the proxy cleanly (`end` and `shutdown` are aliases). |
| `<plugin command>` | Run any command registered by a loaded plugin. |

### Reloading plugins

`plugin reload` loads and initialises the new instance first; only if that succeeds does it replace the old one, which keeps its place in the plugin order (the order decides which plugin's answer wins). Before the swap Sweep releases what the old instance owned: its timers, in-flight HTTP requests (late answers are dropped), logins it was holding (let through as if timed out), menus it opened (closed without a `gui_close` event) and its NPCs. Its `data_*` values and `plugins/<name>.toml` stay. Tab list, HUD, boss bar, sidebar and name tag settings a plugin set are not tracked per plugin and stay until changed. Players' command trees are refreshed when the plugin's commands change.

Pressing `Ctrl-C` (`SIGINT`), sending `SIGTERM`, or running `stop` kicks all connected players with a shutdown message and waits briefly so disconnect packets flush before exiting. Sending `SIGHUP` on Unix reloads `sweep.toml` just like `reload`.
