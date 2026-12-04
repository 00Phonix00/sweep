# Sweep plugins

Sweep loads plugins compiled to WebAssembly (`.wasm`) from the `plugins/` folder next to
`sweep.toml`. Plugins run in a sandbox (the [wasmi](https://github.com/wasmi-labs/wasmi)
interpreter): they cannot touch files, the network or the rest of the proxy except through
the operations below, and each call has a time and memory limit.

Any language that compiles to `wasm32-unknown-unknown` works. For Rust there is a small
kit, `sweep-pdk` (in `pdk/`), that hides the details on this page.

This page is the contract between Sweep and plugins (ABI version **1**).

## Conventions

- All data crossing the boundary is **UTF-8 JSON**.
- A **packed pointer** is an `i64` holding `(ptr << 32) | len`: a byte range in the
  plugin's memory. `0` means "nothing".
- Text shown to players uses `&` color codes (`&a`, `&l`, `&r`, ...), like the `motd`.

## What a plugin exports

| Export | Signature | Purpose |
| --- | --- | --- |
| `memory` | memory | The plugin's linear memory. |
| `sweep_alloc` | `(len: i32) -> i32` | Allocate `len` bytes; Sweep writes inputs and host-call results there. |
| `sweep_free` | `(ptr: i32, len: i32)` | Optional. Sweep calls it on every buffer it is done with (event input, init/event output). |
| `sweep_init` | `() -> i64` | Called once at load. Returns a packed pointer to the manifest JSON. |
| `sweep_event` | `(ptr: i32, len: i32) -> i64` | Called for each event the plugin subscribed to. Input is the event JSON; returns a packed pointer to a response JSON, or `0` for no response. |

### Manifest (returned by `sweep_init`)

```json
{
  "abi": 1,
  "name": "welcome",
  "version": "1.0.0",
  "events": ["connected", "command"],
  "commands": [
    { "name": "hello", "description": "Say hello", "permission": "welcome.hello" }
  ]
}
```

- `name`: `[a-z0-9_-]`, unique among loaded plugins. Also names its data file.
- `events`: the events below the plugin wants; others are never sent to it.
- `commands`: commands the plugin adds, in game (as `/name`) and in the console.
  `permission` is optional: when set, Sweep checks it before sending the event and tells
  the player they lack permission otherwise (the console always may). Names must not clash
  with Sweep's own commands (`server`, `send`, `glist`, `alert`, `perm`) or another plugin's;
  a clashing command is skipped with a warning.

## What Sweep provides (imports, module `sweep`)

| Import | Signature | Purpose |
| --- | --- | --- |
| `host_call` | `(ptr: i32, len: i32) -> i64` | Run an operation (JSON request below). Returns a packed pointer to the JSON result, allocated with the plugin's `sweep_alloc`; the plugin frees it. `0` means `null`. |
| `log` | `(level: i32, ptr: i32, len: i32)` | Log a UTF-8 message to Sweep's log, prefixed with the plugin name. Levels: 0 debug, 1 info, 2 warn, 3 error. |

A plugin may only import these two functions.

## Players

Wherever a player appears it is this object:

```json
{ "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5", "name": "Notch", "ip": "203.0.113.7",
  "server": "lobby", "protocol": 774 }
```

`server` is `null` while the player is still joining.

## Events (`sweep_event` input)

Every event has an `"event"` field. Responses are optional; a field that does not apply is
ignored. When several plugins respond, plugins are asked in alphabetical order of their
file names and the **first** one that sets a field wins.

| Event | Fields | Response |
| --- | --- | --- |
| `login` | `player` (with `server: null`) | `{"deny": "message"}` refuses the login with that message. |
| `choose_server` | `player`, `server`: where Sweep would send them first | `{"server": "name"}` sends them there instead (must exist). |
| `switch` | `player`, `from`, `to`: before a `/server` or `send` switch | `{"cancel": "message"}` stops it and tells the player why. |
| `kicked` | `player`, `server`, `reason` (plain text), `fallback`: where Sweep would move them, or `null` | `{"fallback": "name"}` moves them there instead; `{"disconnect": "message"}` disconnects them. |
| `connected` | `player`, `server`, `previous` (`null` on join) | none |
| `disconnect` | `player` | none |
| `command` | `player` (`null` from the console), `command`, `args` (array of strings) | `{"reply": "text"}` is shown to the player (or printed on the console). |
| `tab_complete` | `player`, `command`, `args` (the last one is being typed, maybe `""`) | `{"suggestions": ["a", "b"]}` |

## Operations (`host_call` request)

Every request has an `"op"` field.

| Request | Result |
| --- | --- |
| `{"op": "players"}` | array of players |
| `{"op": "player", "name": "Notch"}` (name or UUID) | a player or `null` |
| `{"op": "servers"}` | `[{"name": "lobby", "address": "127.0.0.1:30066", "online": true, "players": 3}]` (`online` is `null` before the first ping; `players` counts players on it through Sweep) |
| `{"op": "message", "player": "Notch", "text": "&aHi"}` (`"player": "*"` for everyone) | `{"ok": true}` (false if not online) |
| `{"op": "send", "player": "Notch", "server": "survival"}` | `{"ok": true}` |
| `{"op": "kick", "player": "Notch", "reason": "&cBye"}` | `{"ok": true}` |
| `{"op": "has_permission", "player": "Notch", "permission": "x.y"}` | `true` / `false`. Works during `login` too (the player's permissions are loaded before that event). Unset permissions are `false`. |
| `{"op": "data_get", "key": "k"}` | the stored JSON value or `null` |
| `{"op": "data_set", "key": "k", "value": <any JSON, null deletes>}` | `{"ok": true}` |

Wherever an operation takes `"player"`, a name (case-insensitive) or a UUID works.

`data_*` store small values per plugin in `plugins/<name>.data.json`.

A malformed request or unknown op returns `{"error": "..."}`.

## Limits

- Each `sweep_init` / `sweep_event` call may use 50 million units of fuel (roughly that
  many instructions); a plugin that runs out is stopped for that call.
- Memory is capped at 64 MiB per plugin.
- A trap, timeout or invalid response is logged and treated as "no response". After 5
  failures in a row the plugin is disabled until Sweep restarts.
- Plugins are loaded at startup. `reload` does not reload plugins.
