# FAQ and Limitations

## Which Minecraft versions are supported?

Sweep supports Minecraft **1.20.2 through 26.3** (protocol versions 764-777) simultaneously. Clients older than 1.20.2 are refused because server switching on older versions does not have the configuration phase and works in a completely different way.

## Does screen-free switching work on every version?

Screen-free switching (`seamless_switch = true`) covers all supported versions: Minecraft 1.20.2–26.3 (protocols 764–777).

Screen-free switching was tested on Minecraft 1.21.11; other versions use packet layout tables generated from `minecraft-data` and are untested. Whenever Sweep detects mismatched registries, tags, feature flags, a dimension change, or an interactive configuration packet (resource pack, dialog, or code of conduct), it falls back to the normal switch automatically.

## What does `reload` apply?

Running `reload` in the console, `/reload` in game (`sweep.command.reload`), or sending `SIGHUP` on Unix re-reads `sweep.toml` and applies every setting except `bind` (changing the listen address requires restarting Sweep).

`reload` does **not** reload `.wasm` plugins. To load, reload, or unload plugins without restarting Sweep, use `plugin load <file.wasm>`, `plugin reload <name|all>`, or `plugin unload <name>` (in the console or in game with `sweep.command.plugin`), or set `plugins_auto_reload = true` during development.

## Can I share an SQLite permissions database with Paper backends?

Only if Sweep and every backend server run on the same host. Across separate machines, LuckPerms on backends cannot safely share an SQLite file, so use a shared MySQL or MariaDB database in `[permissions]` (`storage = "mysql://user:password@host:3306/luckperms"`) with matching `table_prefix` and server names.

## Why did my plugin get disabled?

If a plugin traps, exceeds the 50-million fuel limit, exceeds the 64 MiB memory cap, or returns an invalid response 5 times in a row, Sweep disables it. Check Sweep's log output for details, fix the issue, and run `plugin reload <name>` (or restart Sweep) to load a fresh instance.

## Reporting a bug

To report a crash or bug, include a Sweep diagnostic report bundle alongside your reproduction steps:

1. **If Sweep panicked:** check `crash-reports/` next to `sweep.toml` (or the directory configured under `[diagnostics] crash_dir`) for `crash-YYYYMMDD-HHMMSS-<id>.txt`. Sweep also logs the exact file path when the panic is caught.
2. **For non-crash bugs:** generate an on-demand bundle using any of:
   - Console: `report`
   - Headless CLI: `sweep ctl report`
   - In game: `/sweep report` (requires `sweep.command.report`)
3. **Review and attach:** Sweep automatically redacts secrets, passwords, tokens, keys, and URL credentials, replaces player IPs with hash prefixes, and omits player names unless `[diagnostics] include_player_names = true`. Review the `.txt` file to confirm nothing sensitive remains, then open a bug report on [GitHub Issues](https://github.com/00Phonix00/sweep/issues/new?template=bug_report.yml) with the report file, `sweep --version`, and steps to reproduce.
