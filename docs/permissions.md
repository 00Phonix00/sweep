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

**Preserved but ignored by Sweep:** world-specific nodes and nodes with other contexts are left untouched in the database.

**Not supported:** tracks, meta/prefix/suffix, and group weights (inheritance is resolved breadth-first in the order parents were added).

## Permission nodes

| Node | Effect | Default |
| --- | --- | --- |
| `sweep.command.server` | Use `/server` | Allowed unless set to `false` |
| `sweep.server.<name>` | Join `<name>` with `/server` | Allowed unless set to `false` |
| `sweep.command.send` | Use `/send` | Denied unless granted |
| `sweep.command.glist` | Use `/glist` | Denied unless granted |
| `sweep.command.alert` | Use `/alert` | Denied unless granted |
| `sweep.command.perm` | Use `/perm` | Denied unless granted |

Plugin commands check the permission declared by the plugin (denied unless granted). The console can run everything without permission checks.

## Commands

Run permission commands in game with `/perm ...` or from the console with `perm ...`:

```text
/perm user <player> info
/perm user <player> permission set <node> [true|false] [server=<name>] [expiry=<duration>]
/perm user <player> permission unset <node> [server=<name>]
/perm user <player> parent add <group>
/perm user <player> parent remove <group>
/perm user <player> parent set <group>

/perm group <group> create
/perm group <group> delete
/perm group <group> info
/perm group <group> permission set <node> [true|false] [server=<name>] [expiry=<duration>]
/perm group <group> permission unset <node> [server=<name>]
/perm group <group> parent add <group>
/perm group <group> parent remove <group>

/perm groups
```

- `parent set <group>` makes `<group>` the player's primary group and removes other parents.
- Durations accept `s`, `m`, `h`, `d` and combinations such as `30s`, `10m`, `2h`, `7d`, or `1d12h`.

In-game admin commands match the console commands:

- `/send <player|all> <server>` — move a player (or everyone) to a server.
- `/glist` — list online players per server.
- `/alert <message>` — broadcast a message to all players.

## Quick start

In the Sweep console (or in game if you have `sweep.command.perm`), create a `staff` group with Sweep's admin permissions, add a player to it, and restrict an `admin` server so only staff can join it:

```text
perm group staff create
perm group staff permission set sweep.command.* true
perm group staff permission set sweep.server.admin true
perm group default permission set sweep.server.admin false
perm user Notch parent add staff
```
