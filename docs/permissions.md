# Sweep permissions

Sweep uses LuckPerms' SQL database schema for users, groups, and permission nodes. You can manage permissions directly from Sweep's console or in game with `/perm`, or share a MySQL/MariaDB database with LuckPerms on your backend servers.

## Storage

Configure `[permissions]` in `sweep.toml`:

```toml
[permissions]
storage = "sqlite:luckperms-sqlite.db"
table_prefix = "luckperms_"
sync_interval_secs = 30
```

- `storage`: `"sqlite:luckperms-sqlite.db"` (path relative to `sweep.toml`, created if missing) or `"mysql://user:password@host:3306/luckperms"`.
- `table_prefix`: table name prefix, `"luckperms_"` by default.
- `sync_interval_secs`: how often Sweep re-reads groups and online players from the database to pick up changes made by LuckPerms on backends (`30` by default).

### Sharing with backend servers

To share ranks and permissions network-wide, point Sweep and LuckPerms on every Paper backend at the same MySQL or MariaDB database (`storage-method: mysql` in LuckPerms' config, with the same `table_prefix`).

With SQLite, only Sweep uses the database file. LuckPerms on backends cannot safely share an SQLite file across machines (it only works if every server runs on the same host), so MySQL/MariaDB is recommended when sharing.

## What Sweep understands

- **Users and groups**, with inheritance through `group.<name>` nodes. Every new player gets the `default` group, like LuckPerms.
- **Permission nodes** with `true` or `false` values.
- **Wildcards**: `a.b.*` and `*`.
- **Server-specific nodes**: `server=<name>`, matched against Sweep's server names in `[servers]`. Name your servers in `sweep.toml` the same as LuckPerms' `server` setting on each backend.
- **Temporary nodes**: nodes with an `expiry` timestamp.
- **Meta (`prefix`, `suffix`, `weight`)**: LuckPerms-style `prefix.<priority>.<text>`, `suffix.<priority>.<text>`, and `weight.<n>` nodes. Highest priority wins; ties go to the nearer holder (user, then inherited groups breadth-first).

**Preserved but ignored by Sweep:** world-specific nodes and nodes with other contexts are left untouched in the database.

**Not supported:** tracks (inheritance is always resolved breadth-first in the order parents were added).

### Meta node format

Like LuckPerms, meta is stored as ordinary permission nodes in the same tables:

- `prefix.<priority>.<text>` / `suffix.<priority>.<text>` (value `true`). Inside `<text>`, the delimiter characters `.`, `/`, `-`, and `$` are backslash-escaped (`\.`, `\/`, `\-`, `\$`), for example `prefix.100.&c[Admin\.] ` for `&c[Admin.] `. `&` color codes are preserved.
- `weight.<n>` on a group (the highest active `n` on the player's primary group is exposed to plugins as `weight`; `0` if none).

## Permission nodes

| Node | Effect | Default |
| --- | --- | --- |
| `sweep.command.server` | Use `/server` | Allowed unless set to `false` |
| `sweep.server.<name>` | Join `<name>` with `/server` | Allowed unless set to `false` |
| `sweep.command.send` | Use `/send` | Denied unless granted |
| `sweep.command.glist` | Use `/glist` | Denied unless granted |
| `sweep.command.alert` | Use `/alert` | Denied unless granted |
| `sweep.command.kick` | Use `/kick` | Denied unless granted |
| `sweep.command.reload` | Use `/reload` | Denied unless granted |
| `sweep.command.perm` | Use `/perm` | Denied unless granted |
| `sweep.command.plugin` | Use `/plugin` (`list`, `load`, `reload`, `unload`) | Denied unless granted |
| `sweep.command.restart` | Use `/restart` (Unix zero-downtime restart) | Denied unless granted |
| `sweep.bypass.max_players` | Join even when `max_players` is reached | Denied unless granted |
| `sweep.anticheat.bypass` | Bypass all integrated anti-cheat checks (configurable via `anticheat.bypass_permission`) | Denied unless granted |
| `sweep.anticheat.alerts` | Receive in-game anti-cheat flag alerts (configurable via `anticheat.alert_permission`) | Denied unless granted |
| `sweep.command.anticheat` | Use `/ac` (alias `/anticheat`) staff anti-cheat commands | Denied unless granted |
| `sweep.command.vanish` | Use `/vanish` (alias `/v`) to toggle your own vanish state | Denied unless granted |
| `sweep.command.vanish.others` | Use `/vanish <player>` to toggle another player's vanish state | Denied unless granted |
| `sweep.vanish.see` | See vanished players normally in tab, world, `/glist`, `/server`, and tab completion | Denied unless granted |
| `sweep.vanish.auto` | Automatically join the proxy vanished (configurable via `vanish.auto_vanish_permission`) | Denied unless granted |

Plugin commands check the permission declared by the plugin (denied unless granted). The console can run everything without permission checks.

## Commands

Run permission commands in game with `/perm ...` or from the console with `perm ...`:

```text
/perm user <player> info
/perm user <player> permission set <node> [true|false] [server=<name>] [expiry=<duration>]
/perm user <player> permission unset <node> [server=<name>]
/perm user <player> permission check <node> [server=<name>]
/perm user <player> parent add <group>
/perm user <player> parent remove <group>
/perm user <player> parent set <group>
/perm user <player> meta info
/perm user <player> meta setprefix <priority> <text...>
/perm user <player> meta setsuffix <priority> <text...>
/perm user <player> meta removeprefix <priority>
/perm user <player> meta removesuffix <priority>

/perm group <group> create
/perm group <group> delete
/perm group <group> info
/perm group <group> permission set <node> [true|false] [server=<name>] [expiry=<duration>]
/perm group <group> permission unset <node> [server=<name>]
/perm group <group> parent add <group>
/perm group <group> parent remove <group>
/perm group <group> setweight <n>
/perm group <group> meta info
/perm group <group> meta setprefix <priority> <text...>
/perm group <group> meta setsuffix <priority> <text...>
/perm group <group> meta removeprefix <priority>
/perm group <group> meta removesuffix <priority>

/perm groups
/perm sync
```

- `permission check <node> [server=<name>]` evaluates a player's effective permission (including group inheritance, wildcards, server context, and expiry) and explains which node matched.
- `/perm sync` immediately refreshes groups and online players from the database without waiting for `sync_interval_secs`.
- `parent set <group>` makes `<group>` the player's primary group and removes other parents.
- `meta setprefix` / `setsuffix` join the remaining arguments with spaces, strip one pair of surrounding `"..."` quotes (so trailing spaces like `"&c[Admin] "` are kept), keep `&` color codes, and replace any existing global prefix/suffix of the same priority on that user or group.
- `setweight <n>` replaces any `weight.*` node on the group.
- Durations accept `s`, `m`, `h`, `d` and combinations such as `30s`, `10m`, `2h`, `7d`, or `1d12h`.

In-game admin commands match the console commands:

- `/send <player|all> <server>` — move a player (or everyone) to a server.
- `/glist` — list online players per server.
- `/alert <message>` — broadcast a message to all players.
- `/kick <player> [reason]` — disconnect a player.
- `/ac <alerts|info|reset|exempt|top|checks>` — inspect and manage the integrated anti-cheat (alias `/anticheat`).
- `/vanish [player]` — toggle vanish for yourself or another player (alias `/v`).
- `/reload` — reload `sweep.toml`.

## Quick start

In the Sweep console (or in game if you have `sweep.command.perm`), create a `staff` group with Sweep's admin permissions, add a player to it, and restrict an `admin` server so only staff can join it:

```text
perm group staff create
perm group staff permission set sweep.command.* true
perm group staff permission set sweep.server.admin true
perm group default permission set sweep.server.admin false
perm user Notch parent add staff
```
