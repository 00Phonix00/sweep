# FAQ and Limitations

## Which Minecraft versions are supported?

Sweep supports Minecraft **1.20.2 through 26.2** (protocol versions 764-776) simultaneously. Clients older than 1.20.2 are refused because server switching on older versions does not have the configuration phase and works in a completely different way.

## Does screen-free switching work on every version?

Screen-free switching (`seamless_switch = true`) covers Minecraft 1.20.2-26.1. Minecraft 26.2 is not in `minecraft-data` yet, so 26.2 clients automatically use the normal configuration-phase switch.

Screen-free switching was tested on Minecraft 1.21.11; other versions use packet layout tables generated from `minecraft-data` and are untested. Whenever Sweep detects mismatched registries, tags, feature flags, a dimension change, or an interactive configuration packet (resource pack, dialog, or code of conduct), it falls back to the normal switch automatically.

## What does `reload` apply?

Running `reload` in the console, `/reload` in game (`sweep.command.reload`), or sending `SIGHUP` on Unix re-reads `sweep.toml` and applies every setting except `bind` (changing the listen address requires restarting Sweep).

`reload` does **not** reload `.wasm` plugins. To load, reload, or unload plugins without restarting Sweep, use `plugin load <file.wasm>`, `plugin reload <name|all>`, or `plugin unload <name>` (in the console or in game with `sweep.command.plugin`), or set `plugins_auto_reload = true` during development.

## Can I share an SQLite permissions database with Paper backends?

Only if Sweep and every backend server run on the same host. Across separate machines, LuckPerms on backends cannot safely share an SQLite file, so use a shared MySQL or MariaDB database in `[permissions]` (`storage = "mysql://user:password@host:3306/luckperms"`) with matching `table_prefix` and server names.

## Why did my plugin get disabled?

If a plugin traps, exceeds the 50-million fuel limit, exceeds the 64 MiB memory cap, or returns an invalid response 5 times in a row, Sweep disables it. Check Sweep's log output for details, fix the issue, and run `plugin reload <name>` (or restart Sweep) to load a fresh instance.
