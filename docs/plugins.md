# Sweep plugins

Sweep loads plugins compiled to WebAssembly (`.wasm`) from the `plugins/` folder next to
`sweep.toml`. Plugins run in a sandbox (the [wasmi](https://github.com/wasmi-labs/wasmi)
interpreter): they cannot touch files, the network or the rest of the proxy except through
the operations below, and each call has a time and memory limit.

Any language that compiles to `wasm32-unknown-unknown` works. For Rust there is a small
kit, `sweep-pdk` (in `pdk/`), that hides the details on this page.

For TypeScript (via [AssemblyScript](https://www.assemblyscript.org/)), there is also a
plugin kit, `@sweep/pdk` (in `pdk-ts/`), providing typed events, responses, and host
helpers for this ABI.

This page is the contract between Sweep and plugins (ABI version **1**, API **1.11**).
All features marked **added in 1.1**, **1.2**, **1.3**, **1.4**, **1.5**, **1.6**, **1.7**, **1.8**, **1.9**, **1.10** or **1.11** are optional; existing ABI 1 plugins keep working unchanged.

## Conventions

- All data crossing the boundary is **UTF-8 JSON**.
- A **packed pointer** is an `i64` holding `(ptr << 32) | len`: a byte range in the
  plugin's memory. `0` means "nothing".
- Text shown to players uses `&` color codes (`&a`, `&l`, `&r`, ...) and 24-bit hex RGB
  codes (`&#RRGGBB`, *added in 1.8*), like the `motd`. `&&` is a literal `&` *(added in
  1.5)*: escape player-written text with it (replace `&` by `&&`) so players cannot inject
  colors. Structured rich-text JSON components (`"component"`) are also supported in
  `message` *(added in 1.8)*.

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
  the player they lack permission otherwise (the console always may). `aliases` *(added in
  1.8)* is an optional array of alternate command names routed to the same canonical
  `command` name in `command` and `tab_complete` events. Names and aliases must not clash
  with Sweep's own commands (`server`, `send`, `glist`, `alert`, `kick`, `reload`, `perm`,
  `plugin`, `restart`, `ac`, `anticheat`, `vanish`, `v`) or another plugin's; a clashing command or alias is skipped with a
  warning.
- `channels` *(added in 1.1)*: optional array of Minecraft plugin-message channel names
  matching `[a-z0-9_.-]+:[a-z0-9_/.-]+` (for example `["myplugin:main"]`). Sweep
  intercepts plugin messages on declared channels in both directions (from the backend
  server and from the client) and sends them as `plugin_message` events instead of
  forwarding them automatically. Invalid channel names fail plugin loading.
- `console` *(added in 1.1)*: optional boolean (`false` by default). Must be `true` for
  the plugin to use the `console` operation.
- `http` *(added in 1.3)*: optional array of host names the plugin may send HTTP requests
  to (for example `["proxycheck.io", "ip-api.com"]`). Exact, case-insensitive match on the
  URL's host; no wildcards. Without it the `http` operation is refused.
- `limbo` *(added in 1.7)*: optional boolean (`false` by default). When `true`, activates
  Sweep's integrated limbo while this plugin is enabled, even if `[limbo].enabled` is
  `false` in `sweep.toml`.
- `permissions` *(added in 1.8)*: optional boolean (`false` by default). Must be `true`
  for the plugin to call permission mutation operations (`perm_user_set`, `perm_user_unset`,
  `perm_user_group_add`, `perm_user_group_remove`).
- `exports` *(added in 1.11)*: optional array of function names this plugin exposes to
  other plugins via the `call` operation (for example `["balance", "withdraw"]`). Calls to
  names not listed here fail with `{"ok": false, "error": "not_exported"}`.
- `depends` *(added in 1.11)*: optional array of plugin names that must be loaded before
  this plugin. Missing hard dependencies or dependency cycles prevent the affected plugins
  from loading (logged as errors).
- `soft_depends` *(added in 1.11)*: optional array of plugin names that, when present, are
  loaded before this plugin; missing soft dependencies are ignored.

Do not call `schedule` or `data_*` inside `sweep_init`: the plugin's manifest `name` is
not registered until `sweep_init` returns.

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
  "server": "lobby", "protocol": 774,
  "ping": 23, "group": "admin", "prefix": "&c[Admin] ", "suffix": null, "weight": 100,
  "bedrock": null, "vanished": false }
```

`server` is `null` while the player is still joining.

*Added in 1.2:*

- `ping`: round-trip time in milliseconds measured by Sweep from keep-alive packets, or
  `null` before the first measurement.
- `group`: the player's primary permission group (`"default"` if unset).
- `prefix` / `suffix`: LuckPerms-style meta, or `null`. Taken from permission nodes
  `prefix.<priority>.<text>` / `suffix.<priority>.<text>` on the player or any group they
  inherit (same rules as permission checks, in the context of the player's current server);
  the highest priority wins, ties go to the nearer holder (user, then groups breadth-first).
  The text keeps its `&` color codes.
- `weight`: the `weight.<n>` node of the primary group (highest `n` if several), `0` if none.
  Useful for sorting.

*Added in 1.7:*

- `bedrock`: `null` for Java players, or an object with Floodgate metadata for Bedrock
  players connecting through Geyser (`auth-type: floodgate`):
  `{"xuid": "2535412345678901", "gamertag": "Steve Bed", "version": "1.21.50", "device_os": 7, "language": "en_US", "ui_profile": 0, "input_mode": 1, "linked": false}`
  (`xuid` Xbox XUID string, `gamertag` raw Bedrock gamertag, `version` Bedrock client version,
  `device_os` / `ui_profile` / `input_mode` Floodgate integer codes, `language` locale
  string, `linked` whether the player is linked to a Java account).

*Added in 1.10:*

- `vanished`: boolean indicating whether the player is currently vanished via Sweep's integrated `/vanish`.

## Events (`sweep_event` input)

Every event has an `"event"` field. Responses are optional; a field that does not apply is
ignored. When several plugins respond, plugins are asked in load order (topological order
by `depends` / `soft_depends`, with alphabetical file-name tie-breaking) and the **first**
one that sets a field wins.

Events are classified into two delivery modes *(introduced in 1.11)*:

- **Awaited**: the response can cancel or modify proxy behaviour. Sweep dispatches the event
  on each subscribed plugin's dedicated worker thread and awaits the result asynchronously
  up to `[plugins].event_timeout_ms` (default `500` ms). On timeout, Sweep logs once per
  plugin per minute, increments `sweep_plugin_timeouts_total`, treats the plugin as having
  returned no response, and keeps traffic flowing.
- **Fire-and-forget**: pure notifications whose response is ignored. Sweep enqueues the
  event onto each subscribed plugin's bounded queue and returns immediately without waiting.
  Per-plugin FIFO ordering is preserved.

| Event | Delivery | Fields | Response |
| --- | --- | --- | --- |
| `login` | Awaited | `player` (with `server: null`) | `{"deny": "message"}` refuses the login with that message. `{"hold": ms}` *(added in 1.3)* pauses the login until the plugin calls `login_decision` (see below). |
| `choose_server` | Awaited | `player`, `server`: where Sweep would send them first | `{"server": "name"}` sends them there instead (must exist; accepts the limbo name while active *(added in 1.7)*). |
| `switch` | Awaited | `player`, `from`, `to`: before a `/server` or `send` switch | `{"cancel": "message"}` stops it and tells the player why (`{"cancel": true}` *(added in 1.5)* cancels silently). |
| `kicked` | Awaited | `player`, `server`, `reason` (plain text), `fallback`: where Sweep would move them, or `null` | `{"fallback": "name"}` moves them there instead (accepts the limbo name while active *(added in 1.7)*); `{"disconnect": "message"}` disconnects them. |
| `connected` | Fire-and-forget | `player`, `server`, `previous` (`null` on join) | none |
| `disconnect` | Fire-and-forget | `player` | none |
| `command` | Awaited | `player` (`null` from the console), `command`, `args` (array of strings) | `{"reply": "text"}` is shown to the player (or printed on the console). |
| `tab_complete` | Awaited | `player`, `command`, `args` (the last one is being typed, maybe `""`) | `{"suggestions": ["a", "b"]}` |
| `chat` *(added in 1.1; response added in 1.5)* | Awaited | `player`, `message` (plain text) | `{"cancel": true}` or `{"cancel": "message"}` *(added in 1.5)* stops forwarding to the backend (a string is shown to the sender as a system message). See [Chat](#chat-added-in-15). |
| `plugin_message` *(added in 1.1)* | Fire-and-forget | `player`, `channel`, `data` (base64 string), `from` (`"server"` or `"client"`) | none |
| `timer` *(added in 1.1)* | Fire-and-forget | `id` | none |
| `http_response` *(added in 1.3)* | Fire-and-forget | `id`, `status` (number, `0` on error), `body` (string), `error` (string or `null`) | none |
| `gui_click` *(added in 1.4)* | Fire-and-forget | `player`, `id`, `slot`, `click` (`"left"`, `"right"`, `"shift_left"`, `"shift_right"`, `"middle"`, `"number_key"`, `"offhand_swap"`, `"double"`, `"drop"`, `"drop_all"`), `key` (`0`–`8`, present only for `"number_key"`) | none |
| `gui_close` *(added in 1.4)* | Fire-and-forget | `player`, `id`, `reason` (`"player"`, `"replaced"`, or `"switch"`) | none |
| `server_list` *(added in 1.5)* | Awaited | `address`, `protocol`, `host` (lowercased virtual host without port) | `{"motd": "...", "online": N, "max": N, "players": [...], "version_name": "...", "version_protocol": -1, "favicon": "data:image/png;base64,..."}` (all fields optional). See [Server list](#server-list-added-in-15). |
| `npc_click` *(added in 1.6)* | Fire-and-forget | `player`, `id`, `click` (`"left"` or `"right"`), `sneaking` (boolean) | none |
| `enable` *(added in 1.7)* | Fire-and-forget | `reason`: `"startup"`, `"load"` or `"reload"` | none |
| `disable` *(added in 1.8)* | Fire-and-forget (drained on unload/reload/shutdown) | `reason`: `"unload"`, `"reload"` or `"shutdown"` | none |
| `server_status` *(added in 1.8)* | Fire-and-forget | `server`, `online` (boolean), `players` (number) | none |
| `player_command` *(added in 1.8)* | Awaited | `player`, `command` (lowercased, without leading `/`), `args` (array of strings) | `{"cancel": true}` or `{"cancel": "message"}` stops forwarding the command to the backend. |
| `anticheat_flag` *(added in 1.9)* | Awaited | `player`, `check` (string), `vl` (number, per-check VL), `detail` (string), `server` (string) | `{"cancel": true}` suppresses the staff alert, punishment, and action for this flag. |
| `vanish` *(added in 1.10)* | Fire-and-forget | `player`, `vanished` (boolean) | none |
| `call` *(added in 1.11)* | Awaited | `from` (calling plugin name), `fn` (exported function name), `args` (arbitrary JSON) | `{"result": <json>}` returned to the caller as `{"ok": true, "result": <json>}`. See [Inter-plugin calls](#inter-plugin-calls-dependencies-and-event-bus-added-in-111). |
| `custom` *(added in 1.11)* | Fire-and-forget | `from` (emitting plugin name), `channel` (string), `data` (arbitrary JSON) | none (delivered to plugins listing `"custom:<channel>"` or `"custom:*"` in `events`). |

Notes on events:

- `chat` *(response added in 1.5)*: signed chat messages (Minecraft 1.19+) **cannot be modified**,
  only **cancelled** with `{"cancel": true}` or `{"cancel": "message"}`. When cancelled, Sweep
  does not forward the chat packet and sends the backend a chat acknowledgement so last-seen-message
  tracking stays in sync. See [Chat](#chat-added-in-15).
- `server_list` *(added in 1.5)* fires when a client requests the status list (ping). No player is
  connected yet, so `player`-targeted operations cannot be used; host-level ops (`proxy`,
  `servers`, `config`, `data_*`, `time`) work normally.
- `plugin_message` is sent only to enabled plugins that both list `"plugin_message"` in
  `events` and declare the matching channel in `channels`. The proxy does not forward
  messages on declared channels unless a plugin explicitly sends them with the
  `plugin_message` operation.
- `http_response` is sent only to the plugin that made the request, if it lists
  `"http_response"` in `events`.
- `timer` is sent only to the single plugin that scheduled `id` (via `Plugins::dispatch_to`),
  provided that plugin is enabled and lists `"timer"` in `events`. Timers are tracked by
  the host, not the wasm runtime.
- `gui_click` and `gui_close` *(added in 1.4)* are sent only to the plugin that owns the
  open menu, provided it lists `"gui_click"` / `"gui_close"` in `events`. `gui_close` is
  not sent on disconnect (`disconnect` covers it) or when the plugin itself calls
  `gui_close`.
- `enable` *(added in 1.7)* is sent once the plugin is registered and may use every
  operation (timers, `data_*`, NPCs...): `"startup"` after all plugins are loaded and the
  proxy listens, `"load"` after `plugin load`, `"reload"` to the new instance after
  `plugin reload`. Use it to set things up instead of waiting for the first `connected`.
- `disable` *(added in 1.8)* is sent right before a plugin is unloaded (`"unload"`),
  replaced by `plugin reload` (`"reload"`), or when the proxy shuts down (`"shutdown"`),
  allowing the plugin to flush state or clean up.
- `server_status` *(added in 1.8)* fires whenever a configured backend server transitions
  between online and offline in Sweep's background ping probe.
- `player_command` *(added in 1.8)* fires for non-proxy/backend commands executed by a
  player. Returning `{"cancel": true}` drops the command silently; returning
  `{"cancel": "message"}` drops it and sends that message (`&` / `&#RRGGBB` codes) to the
  player. Proxy built-in commands and registered plugin commands do not fire
  `player_command`.
- `anticheat_flag` *(added in 1.9)* fires when Sweep's integrated anti-cheat flags a
  non-exempt player. Returning `{"cancel": true}` suppresses alerts, logging, setbacks,
  and punishments for that flag (useful when a plugin implements custom movement abilities
  or minigame mechanics). See [Anticheat](#anticheat-added-in-19).
- `vanish` *(added in 1.10)* fires whenever a player's vanish state changes via `/vanish`,
  the console, or the `vanish` host operation. See [Vanish](#vanish-added-in-110).
- `npc_click` *(added in 1.6)* is sent only to the plugin that owns the NPC, provided it
  lists `"npc_click"` in `events`. Right clicks fire once per click (main hand only), and
  clicks on proxy NPCs are never forwarded to the backend.

## Operations (`host_call` request)

Every request has an `"op"` field.

| Request | Result |
| --- | --- |
| `{"op": "players"}` (optional `"include_vanished": false` *(added in 1.10)*) | array of players (each includes `"vanished": bool`; pass `"include_vanished": false` to omit vanished players) |
| `{"op": "player", "name": "Notch"}` (name or UUID) | a player or `null` |
| `{"op": "servers"}` | `[{"name": "lobby", "address": "127.0.0.1:30066", "online": true, "players": 3}]` (`online` is `null` before the first ping; `players` counts players on it through Sweep). While limbo is active, an extra entry is included with `"address": ""`, `"online": true`, `"players": N`, and `"limbo": true` *(added in 1.7)*. |
| `{"op": "message", "player": "Notch", "text": "&aHi"}` or `"component": {...}` *(added in 1.8)* (`"player": "*"` for everyone; optional `"server"` and `"permission"` filters with `"*"` *(added in 1.5)*) | `{"ok": true}` for a single player (`false` if not online), or `{"ok": true, "sent": N}` for `"*"` *(added in 1.5)*. See [Chat](#chat-added-in-15) and [Rich text](#rich-text-added-in-18). |
| `{"op": "send", "player": "Notch", "server": "survival"}` | `{"ok": true}` (also accepts the limbo name while active *(added in 1.7)*) |
| `{"op": "kick", "player": "Notch", "reason": "&cBye"}` | `{"ok": true}` |
| `{"op": "has_permission", "player": "Notch", "permission": "x.y"}` | `true` / `false`. Works during `login` too (the player's permissions are loaded before that event). Unset permissions are `false`. |
| `{"op": "perm_user_set", "player": "Notch", "permission": "vip.chat", "value": true, "server": "lobby", "expiry_secs": 3600}` *(added in 1.8)* | `{"ok": true}` (`value` defaults to `true`; `server` and `expiry_secs` are optional). Requires `"permissions": true` in the manifest. |
| `{"op": "perm_user_unset", "player": "Notch", "permission": "vip.chat", "server": "lobby"}` *(added in 1.8)* | `{"ok": true, "removed": true}` (`server` optional). Requires `"permissions": true` in the manifest. |
| `{"op": "perm_user_group_add", "player": "Notch", "group": "vip", "server": "lobby", "expiry_secs": 3600}` *(added in 1.8)* | `{"ok": true}` (`server` and `expiry_secs` optional; group must exist). Requires `"permissions": true` in the manifest. |
| `{"op": "perm_user_group_remove", "player": "Notch", "group": "vip", "server": "lobby"}` *(added in 1.8)* | `{"ok": true, "removed": true}` (`server` optional). Requires `"permissions": true` in the manifest. |
| `{"op": "data_get", "key": "k"}` | the stored JSON value or `null` |
| `{"op": "data_set", "key": "k", "value": <any JSON, null deletes>}` | `{"ok": true}` |
| `{"op": "data_keys", "prefix": "user:"}` *(added in 1.8; `prefix` optional)* | array of matching key strings (sorted) in this plugin's KV store. |
| `{"op": "schedule", "id": "name", "every_secs": N}` or `"after_secs": N` *(added in 1.1)*; `"every_ms"` / `"after_ms"` *(added in 1.2, >= 50)* | `{"ok": true}` (`N` >= 1 second; replaces any existing timer owned by this plugin with the same `id`; `every_secs` repeats, `after_secs` fires once). |
| `{"op": "cancel", "id": "name"}` *(added in 1.1)* | `{"ok": true}` (`false` if no active timer with that `id` belongs to this plugin) |
| `{"op": "plugin_message", "player": "Notch", "channel": "myplugin:main", "data": "<base64>", "to": "server"}` (`"to"` is `"server"` or `"client"`) *(added in 1.1)* | `{"ok": true}` (`false` if the player is offline, or `"to": "server"` while the player has no active backend connection; `{"error": "..."}` if `channel`, `data`, or `to` is invalid). |
| `{"op": "proxy"}` *(added in 1.2)* | `{"online": 12, "max": 500, "version": "0.3.0"}` (`max` is `max_players`). |
| `{"op": "time"}` *(added in 1.2)* | `{"unix_ms": 1764851234567}` (wall clock, UTC). |
| `{"op": "config", "default": "<TOML text>"}` *(added in 1.2)* | The contents of `plugins/<name>.toml` as JSON. If the file does not exist, Sweep writes `default` to it first. A file that fails to parse returns `{"error": "..."}`. |
| `{"op": "tab", "updates": [...]}` *(added in 1.2)* | `{"ok": true, "updated": N}` (N = updates whose player is online). See [Tab list and HUD](#tab-list-and-hud-added-in-12). |
| `{"op": "tab_global", "groups": [["lobby", "survival"], ["*"]]}` *(added in 1.2)* | `{"ok": true}`. See below. `"groups": null` turns it off. |
| `{"op": "bossbar", "updates": [...]}` *(added in 1.2)* | `{"ok": true, "updated": N}`. See below. |
| `{"op": "sidebar", "updates": [...]}` *(added in 1.2)* | `{"ok": true, "updated": N}`. See below. |
| `{"op": "hud_settings", ...}` *(added in 1.2)* | `{"ok": true}`. See below. |
| `{"op": "http", "url": "https://...", "method": "GET", "headers": {"k": "v"}, "body": "...", "timeout_ms": 5000}` *(added in 1.3)* | `{"id": 7}`, then an `http_response` event with that `id`. See [HTTP](#http-added-in-13). |
| `{"op": "login_decision", "player": "<uuid or name>", "deny": "message"}` *(added in 1.3)* | `{"ok": true}` (`false` if that player has no login held by this plugin). `"deny": null` (or absent) lets them in. |
| `{"op": "title", "player": "Notch", "title": "&aHi", "subtitle": "&7sub", "fade_in": 10, "stay": 70, "fade_out": 20}` or `"clear": true` *(added in 1.4)* | `{"ok": true, "updated": N}` (`"*"` supported). See [Titles, sounds and menus](#titles-sounds-and-menus-added-in-14). |
| `{"op": "actionbar", "player": "Notch", "text": "&eHello"}` *(added in 1.4)* | `{"ok": true, "updated": N}` (`"*"` supported). See below. |
| `{"op": "sound", "player": "Notch", "sound": "ui.button.click", "category": "master", "volume": 1.0, "pitch": 1.0}` *(added in 1.4)* | `{"ok": true, "updated": N}` (`"*"` supported). See below. |
| `{"op": "stop_sound", "player": "Notch", "sound": "...", "category": "..."}` *(added in 1.4)* | `{"ok": true, "updated": N}` (`"*"` supported; `sound` and `category` are optional). See below. |
| `{"op": "gui_open", "player": "Notch", "id": "main", "title": "&8Menu", "rows": 3, "items": [...]}` *(added in 1.4)* | `{"ok": true}` (`false` if offline; `{"error": "..."}` on invalid input, unknown item, `"*"`, or unsupported client version). See below. |
| `{"op": "gui_set", "player": "Notch", "id": "main", "items": [...]}` *(added in 1.4)* | `{"ok": true}` (`false` if the player has no open menu with `id` owned by this plugin). See below. |
| `{"op": "gui_close", "player": "Notch", "id": "main"}` *(added in 1.4)* | `{"ok": true}` (`false` if the player has no open menu with `id` owned by this plugin). See below. |
| `{"op": "nametag", "updates": [...]}` *(added in 1.5)* | `{"ok": true, "updated": N}` (N = updates whose player is online). See [Name tags](#name-tags-added-in-15). |
| `{"op": "npc_create", "id": "survival", "server": "lobby", "world": "minecraft:overworld", "x": 0.5, "y": 65.0, "z": 3.5, "yaw": 180, "pitch": 0, ...}` *(added in 1.6)* | `{"ok": true}` (replaces any existing NPC with the same `id` owned by this plugin). See [NPCs](#npcs-added-in-16). |
| `{"op": "npc_update", "id": "survival", ...}` *(added in 1.6)* | `{"ok": true}` (`false` if no NPC with that `id` belongs to this plugin). Updates any `npc_create` field except `server` and `world`. See below. |
| `{"op": "npc_remove", "id": "survival"}` *(added in 1.6)* | `{"ok": true}` (`false` if no NPC with that `id` belongs to this plugin). |
| `{"op": "npc_list"}` *(added in 1.6)* | array of NPC objects owned by this plugin. |
| `{"op": "player_position", "player": "Notch"}` *(added in 1.6)* | `{"server": "lobby", "world": "minecraft:overworld", "x": ..., "y": ..., "z": ..., "yaw": ..., "pitch": ...}` or `null` (offline, not in play, or position not known yet). |
| `{"op": "transfer", "player": "Notch", "host": "play.other.net", "port": 25565}` *(added in 1.7)* | `{"ok": true}` (`false` if offline or the client is older than Minecraft 1.20.5; `{"error": "..."}` if `player`, `host`, or `port` is missing or invalid). Sends a Transfer packet (1.20.5+ only) to move the player to another server or proxy. |
| `{"op": "anticheat_info", "player": "Notch"}` *(added in 1.9)* | `{"total": 7, "checks": {"speed": 4, "fly": 3}, "exempt": false}` or `null` if the player is offline. See [Anticheat](#anticheat-added-in-19). |
| `{"op": "anticheat_exempt", "player": "Notch", "seconds": 30, "check": "fly"}` *(added in 1.9)* | `{"ok": true}` (`false` if offline). `seconds` omitted or `0` clears the exemption; `check` omitted applies to all checks. |
| `{"op": "anticheat_reset", "player": "Notch", "check": "speed"}` *(added in 1.9)* | `{"ok": true}` (`false` if offline). `check` is optional; omit to reset all checks. |
| `{"op": "vanish", "player": "Notch", "vanished": true}` *(added in 1.10)* | `{"ok": true}` (`false` if offline). Sets the player's vanish state across the proxy. See [Vanish](#vanish-added-in-110). |
| `{"op": "is_vanished", "player": "Notch"}` *(added in 1.10)* | `true` / `false`. Queries whether the player (name or UUID) is vanished. |
| `{"op": "call", "plugin": "economy", "fn": "balance", "args": <json>}` *(added in 1.11)* | `{"ok": true, "result": <json>}` or `{"ok": false, "error": "not_loaded\|not_exported\|timeout\|cycle"}`. Calls an exported function on another loaded plugin. |
| `{"op": "emit", "channel": "shop:purchase", "data": <json>}` *(added in 1.11)* | `{"ok": true, "delivered": N}`. Broadcasts a fire-and-forget `custom` event to plugins subscribed to `"custom:<channel>"` or `"custom:*"`. |
| `{"op": "console", "command": "..."}` *(added in 1.1)* | `{"queued": true}` (queues the Sweep console command to run asynchronously on the proxy without blocking the calling plugin runtime). Requires `"console": true` in the manifest; otherwise returns `{"error": "..."}`. |

Wherever an operation takes `"player"`, a name (case-insensitive) or a UUID works.

`data_*` store small values per plugin in `plugins/<name>.data.json` using an in-memory cache and atomic write-rename persistence *(added in 1.8)*.

A malformed request or unknown op returns `{"error": "..."}`.

## HTTP *(added in 1.3)*

`http` sends a request in the background and returns at once with an `id`; the result
arrives later as an `http_response` event. This keeps plugin calls fast: Sweep never waits
for the network inside a plugin call.

- Only `http://` and `https://` URLs whose host is listed in the manifest's `http` array.
  Redirects are not followed.
- `method`: `GET` (default), `POST`, `PUT`, `PATCH`, `DELETE` or `HEAD`. `headers` and
  `body` (text) are optional. `timeout_ms`: default 5000, at most 30000.
- At most 32 requests per plugin may be in flight; more return `{"error": "..."}`.
- Response bodies longer than 64 KiB are cut to 64 KiB. Network errors and timeouts give
  `status: 0` and an `error` text.

## Holding a login *(added in 1.3)*

A plugin that needs to look something up before letting a player in (for example over
HTTP) answers the `login` event with `{"hold": ms}` (at most 10000), then later calls
`{"op": "login_decision", "player": "<uuid>", "deny": "message" | null}`.

- Sweep waits until every plugin that held the login has decided, or until the longest
  hold expires. A plugin that doesn't decide in time counts as "allow" (a warning is
  logged), so a slow or broken service never locks players out.
- The first `deny` wins: the player is disconnected with that message (`&` codes).
- `deny` in the same `login` response still refuses at once; `hold` is ignored then.
- Permissions are already loaded while a login is held (`has_permission` works).

## Tab list and HUD *(added in 1.2)*

These operations let a plugin own the tab list header/footer, the names shown in the tab
list, a shared tab list across servers, boss bars and the sidebar. All text uses `&`
color codes; `\n` starts a new line where the client supports it (header, footer).

Each `updates` entry names a `"player"`: a name or UUID, or `"*"`.

- `"*"` sets the **defaults**: they apply to every player, including players who join later.
- A name or UUID sets **overrides** for that one player, which win over the defaults.
- A field that is **absent** leaves that setting unchanged; `null` means "show nothing"
  (as a default, or as an override that hides the default for that player).
- `"reset": true` in a per-player entry first drops all of that player's overrides for
  that operation (for `bossbar`, only the bar named by `id`), so the defaults apply again.
  Other fields in the same entry are then applied as new overrides.

**Text fields are templates.** Sweep fills in the placeholders below for the target player
itself and re-renders every template on its own timer (`refresh_ms`, see `hud_settings`),
sending packets **only when the result changed**. So a plugin sets a template once (for
example when a player joins or switches server) and never needs to re-send it to keep ping,
time or player counts current. Unknown `%...%` tokens are left as they are.

| Placeholder | Value |
| --- | --- |
| `%player%`, `%uuid%` | name, UUID |
| `%server%` | current server |
| `%online%`, `%max%` | players on the proxy, `max_players` |
| `%server_online%` | players on the same server |
| `%ping%` | Sweep's measured ping in ms (`?` before the first) |
| `%ping_colored%` | the ping prefixed with `&a` (< 80), `&e` (< 150), `&6` (< 300) or `&c` |
| `%prefix%`, `%suffix%`, `%group%`, `%weight%` | permission meta (empty when unset) |
| `%time%`, `%date%` | wall clock, formatted with `hud_settings` |
| `%animation:<name>%` | the current frame of an animation from `hud_settings` |

`order` is a number or a template that renders to one (for example `"%weight%"`).

### `hud_settings`

```json
{"op": "hud_settings", "refresh_ms": 1000, "utc_offset_minutes": 60,
 "time_format": "%H:%M:%S", "date_format": "%d/%m/%Y",
 "animations": {"title": {"interval_ms": 250, "frames": ["&bSWEEP", "&3SWEEP"]}}}
```

Every field is optional; absent fields keep their value. Defaults: `refresh_ms` 1000
(minimum 50; templates using an animation are re-rendered at the animation's interval if
it is shorter), offset 0, `%H:%M:%S`, `%d/%m/%Y`, no animations. Formats support `%H %M
%S %d %m %Y` and `%%`. Result: `{"ok": true}`.

### `tab`

```json
{"op": "tab", "updates": [
  {"player": "Notch", "header": "&bMy Network\n&7Online: 12", "footer": "&7lobby", "display": "&c[Admin] &fNotch", "order": 100}
]}
```

- `header` / `footer`: shown at the top/bottom of *this player's* tab list. While set, the
  backend's header/footer is hidden. `null` clears it (the backend's comes back the next time
  the backend sends one).
- `display`: the name shown for *this player* in **everyone's** tab list. `null` clears it.
- `order`: sort position for this player in everyone's tab list; higher values are listed
  first. Minecraft 1.21.2+ only (ignored for older clients). `null` clears it.

### `tab_global`

```json
{"op": "tab_global", "groups": [["lobby", "survival"], ["minigames"]]}
```

Players on servers in the same group see each other in the tab list even when they are on
different servers (with their skin, Sweep's measured ping and their `display`). `["*"]` is
a group containing every server. A server in no group only shows the backend's own list.
`null` turns it off and removes the extra entries.

### `bossbar`

```json
{"op": "bossbar", "updates": [
  {"player": "*", "id": "news", "text": "&eWelcome!", "progress": 1.0, "color": "yellow", "style": "progress"}
]}
```

- `id`: the plugin's own name for the bar (several bars per player are allowed).
- `progress`: `0.0`–`1.0`. `color`: `pink`, `blue`, `red`, `green`, `yellow`, `purple`,
  `white`. `style`: `progress`, `notched_6`, `notched_10`, `notched_12`, `notched_20`.
- The first update for an `id` needs `text`; later updates may change any field.
- `{"player": "...", "id": "...", "remove": true}` removes the bar.

### `sidebar`

```json
{"op": "sidebar", "updates": [
  {"player": "Notch", "title": "&b&lMY NETWORK", "lines": ["&7Rank: &cAdmin", "", "&7Server: &flobby"]}
]}
```

- Up to 15 `lines`, top to bottom. No score numbers are shown (Minecraft 1.20.3+; on 1.20.2
  the numbers are visible and lines are cut to 40 characters).
- While a plugin sidebar is shown, the backend's sidebar is hidden; `"title": null` removes
  the plugin sidebar and brings the backend's back.

Only one plugin should use each of these features: when two plugins set the same thing, the
last call wins.

## Titles, sounds and menus *(added in 1.4)*

These operations send one-shot titles, action bar text, sounds, and chest-style GUI menus.
(Boss bars already exist since API 1.2 via the [`bossbar`](#bossbar) operation.)

`title`, `actionbar`, `sound`, and `stop_sound` accept either a specific player (name or
UUID) or `"*"` to reach every player currently in play, and return
`{"ok": true, "updated": N}` where `N` is the number of players reached (`0` or `1` for a
single player). `title`, `subtitle`, `actionbar` `text` and the GUI `title` support `&`
color codes and the HUD placeholders above (`%player%`, `%server%`, `%online%`, `%ping%`,
...), rendered **once per target player at send time** with the same renderer the HUD uses.
GUI item `name` and `lore` lines support `&` color codes only.

A title or action bar sent to a named player who is still joining or changing servers (for
example from the `connected` event) is kept and shown as soon as they are in the new world.
Sounds sent at that moment are dropped. `"*"` only reaches players already in play.

### `title` and `actionbar`

```json
{"op": "title", "player": "Notch", "title": "&aHi", "subtitle": "&7sub", "fade_in": 10, "stay": 70, "fade_out": 20}
{"op": "title", "player": "*", "clear": true}
{"op": "actionbar", "player": "*", "text": "&eHello, %player%!"}
```

- `title`, `subtitle`, `fade_in`, `stay`, and `fade_out` are all optional. Times are in
  **ticks** (20 ticks = 1 second); whenever `title` or `subtitle` is given, any omitted
  timing field defaults to `10` / `70` / `20`.
- When only `subtitle` is provided, Sweep still sends an empty title (`""`) because
  Minecraft clients only display a subtitle when a title packet arrives.
- `{"op": "title", "player": "...", "clear": true}` clears and resets any active title.
- `actionbar` shows `text` above the hotbar.

### `sound` and `stop_sound`

```json
{"op": "sound", "player": "Notch", "sound": "ui.button.click", "category": "master", "volume": 1.0, "pitch": 1.0}
{"op": "stop_sound", "player": "Notch", "sound": "ui.button.click", "category": "ui"}
```

- `sound` is required; the `minecraft:` namespace is optional (`"ui.button.click"` means
  `"minecraft:ui.button.click"`). The sound plays at the player's own position.
- Optional fields: `category` (default `"master"`), `volume` (`0.0`–`10.0`, default `1.0`),
  and `pitch` (`0.5`–`2.0` clamped, default `1.0`).
- Valid categories: `master`, `music`, `record`, `weather`, `block`, `hostile`, `neutral`,
  `player`, `ambient`, `voice`, and `ui` (`"ui"` maps to `master` on clients below
  Minecraft 1.21.6 / protocol 771).
- `stop_sound` stops playing sounds for the target(s). Both `sound` and `category` are
  optional: omit both to stop all sounds, pass `category` only to stop that category, pass
  `sound` only to stop that sound in any category, or pass both to stop that specific
  sound in that category.

### GUI menus (`gui_open`, `gui_set`, `gui_close`)

```json
{"op": "gui_open", "player": "Notch", "id": "main", "title": "&8Menu", "rows": 3, "items": [
  {"slot": 13, "item": "minecraft:diamond", "count": 1, "name": "&bShop", "lore": ["&7Click me"], "glow": true}
]}
{"op": "gui_set", "player": "Notch", "id": "main", "items": [
  {"slot": 13, "item": "emerald", "name": "&aReady"},
  {"slot": 4, "item": null}
]}
{"op": "gui_close", "player": "Notch", "id": "main"}
```

- Menu operations always target **one specific player** (`"*"` returns an error) and return
  `{"ok": true}` or `{"ok": false}` (if the player is offline, or for `gui_set` /
  `gui_close` if the player has no open menu with that `id` owned by this plugin).
- `id`: the plugin's own menu identifier (string, up to 64 characters).
- `rows`: `1`–`6` (a 9-column chest container with slots `0` through `rows * 9 - 1`).
- Item fields: `slot` (`0..rows * 9 - 1`), `item` (with or without `"minecraft:"`; unknown
  item names return `{"error": "unknown item '...'"}`), optional `count` (`1`–`99`, default
  `1`), optional `name`, optional `lore` (array of strings), optional `glow` (boolean,
  adds an enchantment glint), optional `head` *(added in 1.5)* (base64 `textures` property
  value, as found in a Mojang profile), and optional `head_player` *(added in 1.5)* (player
  name or UUID). Both `name` and `lore` are rendered **non-italic** by default.
  - When `head` or `head_player` is set, `item` defaults to `"player_head"` (setting a
    different `item` returns `{"error": "head requires player_head"}`; setting both `head`
    and `head_player` also returns an error).
  - For `head_player`, if that player is currently online on Sweep, Sweep uses the `textures`
    property from their login profile; when the player is offline, `head_player` falls back
    to a name-only head (1.20.5+ clients resolve the skin themselves, while clients older
    than 1.20.5 show a default skin).
- `gui_set` updates only the listed slots of an open menu in place without reopening the
  window; `{"slot": N, "item": null}` clears a slot.
- `gui_close` closes the open menu owned by this plugin (no `gui_close` event is emitted).
- Opening a menu replaces any backend window or plugin GUI currently open for that player;
  if another plugin owned the previous GUI, that plugin receives `gui_close` with reason
  `"replaced"`.
- **Client version support:** Minecraft 26.2 (protocol 776) does not currently have an item
  table in Sweep, so `gui_open` returns
  `{"error": "GUI menus are not supported for this client version"}` for 26.2 clients.
- **Clicks and events:**
  - Only the plugin that owns the open menu receives `gui_click` and `gui_close` events
    for it.
  - Clicks **never move items**: Sweep intercepts clicks on proxy menus, never forwards them
    to the backend, and resends the menu contents (and resyncs the player inventory when
    needed) to undo client-side item prediction.
  - `gui_click` fires only for slots inside the menu (`0..rows * 9 - 1`). Drag actions,
    clicks outside the window (`-999`), and clicks in the player's own inventory are not
    reported. `click` is one of `left`, `right`, `shift_left`, `shift_right`, `middle`,
    `number_key` (with `"key": 0..8`), `offhand_swap`, `double`, `drop`, or `drop_all`.
  - `gui_close` `reason` is `"player"` (player closed it), `"replaced"` (a backend window or
    another `gui_open` replaced it), or `"switch"` (server switch or configuration phase).
    It is not emitted on disconnect (`disconnect` covers it) or on plugin-initiated
    `gui_close`.

## Server list *(added in 1.5)*

Plugins subscribed to `server_list` are called when a client sends a server list status
request (ping):

```json
{"event": "server_list", "address": "1.2.3.4", "protocol": 774, "host": "play.example.com"}
```

- `address`: the client's IP address.
- `protocol`: the client's Minecraft protocol version (for example `774`).
- `host`: the virtual host string the client sent in the handshake, lowercased and without
  the port.

A plugin may return any subset of the following optional fields (when multiple plugins
respond, the **first** plugin that sets each field wins):

```json
{
  "motd": "&bLine 1\n&7Line 2",
  "online": 120,
  "max": 500,
  "players": ["&aHover line 1", "&7line 2"],
  "version_name": "&cMaintenance",
  "version_protocol": -1,
  "favicon": "data:image/png;base64,..."
}
```

- `motd`: supports `&` color codes and `\n` for the second line; converted to JSON text
  for the client's protocol.
- `online`, `max`: override the reported online and maximum player counts.
- `players`: replaces the player hover sample (at most 20 lines; `&` codes are converted
  to `§` codes on plain sample strings).
- `version_name`, `version_protocol`: override the version string and protocol number.
  Setting `"version_protocol": -1` makes the client display `version_name` in red as
  incompatible. Omitting `version_protocol` keeps Sweep's default protocol handling.
- `favicon`: must start with `"data:image/png;base64,"` and be at most 64 KiB; invalid
  values are ignored.
- Because no player is connected during a status ping, `player`-targeted operations cannot
  be called from `server_list`.

## Chat *(added in 1.5)*

Signed chat messages (Minecraft 1.19+) **cannot be modified** in transit, because changing
the text would invalidate the client's cryptographic signature. Instead, a plugin may
**cancel** a `chat` event:

- Return `{"cancel": true}` to drop the chat message silently.
- Return `{"cancel": "&cYou are muted"}` to drop the message and send that text (`&` codes)
  to the sender as a system message.

When a `chat` event is cancelled, Sweep does not forward the chat packet to the backend
server; instead, if the cancelled packet carried a non-zero `offset`, Sweep sends a chat
acknowledgement (`chat_ack`) to the backend so last-seen-message validation stays in sync
and the player is not kicked on subsequent messages.

### Building a chat format and `message` filters

To replace vanilla/backend chat with custom formatting, subscribe to `chat`, return
`{"cancel": true}`, and broadcast the formatted line yourself with the `message` operation:

```json
{"op": "message", "player": "*", "text": "&c[Admin] &fNotch&7: &fhello", "server": "lobby", "permission": "chat.staff"}
```

- When `"player"` is `"*"`, `message` accepts two optional filters:
  - `"server"`: deliver only to players currently connected to that backend server.
  - `"permission"`: deliver only to online players holding that permission node.
- For `"player": "*"`, `message` returns `{"ok": true, "sent": N}` where `N` is the number
  of players who received the message (`"ok"` is preserved for backwards compatibility).
- Note that `message` does **not** expand `%...%` HUD placeholders—read `player.name`,
  `player.prefix`, `player.suffix`, `player.server`, etc. from the `chat` event's `player`
  object and format the string inside your plugin before calling `message`.

## Name tags *(added in 1.5)*

The `nametag` operation controls the prefix, suffix, name color, and visibility of players'
in-world name tags (above their heads, and name color in the tab list when `tab` `display`
is unset):

```json
{"op": "nametag", "updates": [
  {"player": "*", "prefix": "%prefix%", "suffix": "%suffix%"},
  {"player": "Notch", "prefix": "&c[Admin] ", "suffix": " &7✦", "color": "red", "visible": true, "reset": true}
]}
```

- It follows the exact same `"*"` defaults, per-player overrides, absent = unchanged,
  `null` = clear, and `"reset": true` rules as `tab` (see
  [Tab list and HUD](#tab-list-and-hud-added-in-12)), and returns
  `{"ok": true, "updated": N}`.
- `prefix` and `suffix` are templates rendered per subject player with Sweep's HUD
  placeholders (such as `%prefix%` and `%suffix%`).
- `color` sets the team color (`black`, `dark_blue`, `dark_green`, `dark_aqua`, `dark_red`,
  `dark_purple`, `gold`, `gray`, `dark_gray`, `blue`, `green`, `aqua`, `red`,
  `light_purple`, `yellow`, `white`), coloring the player's name above their head and in
  the tab list when no `tab` `display` is set.
- `visible`: `false` hides the player's name tag (`true` by default).
- **Client team takeover:** name tags are implemented with proxy-managed scoreboard teams
  sent to every client in play (every player with a name tag or a `tab` `order` gets a
  proxy team). Sweep strips those players from backend team `add` / `join` packets so
  backend teams that include the player are **overridden**—meaning any backend team
  collision or visibility rules no longer apply to them.

## NPCs *(added in 1.6)*

Proxy-side NPCs are fake player entities that Sweep adds directly to clients' worlds. They
can display a player skin and floating hologram text above their head, turn to look at
nearby players, and report clicks back to the owning plugin. Because Sweep spawns and
intercepts them at the proxy layer, the backend server never knows they exist.

```json
{"op": "npc_create", "id": "survival", "server": "lobby", "world": "minecraft:overworld",
 "x": 0.5, "y": 65.0, "z": 3.5, "yaw": 180.0, "pitch": 0.0,
 "skin_player": "Notch", "hologram": ["&bSurvival", "&7Click to play"],
 "look_at_players": true}
```

- **IDs and limits:** `id` is scoped to each plugin (up to 64 characters; two plugins may
  both use `"guide"`). Calling `npc_create` with an existing `id` owned by the same plugin
  replaces it. Each plugin may create up to **256** NPCs.
- **Server and world visibility:** each NPC belongs to one backend `server`. `world` is
  optional and matches the dimension name from the Login/Respawn packet (for example
  `"minecraft:overworld"`, `"minecraft:the_nether"`, `"minecraft:the_end"`); omitting
  `world` (or passing `null`) shows the NPC in every world on that server. Sweep
  automatically spawns and respawns visible NPCs across server joins, seamless world
  swaps, and client respawns.
- **Skins:** optional (defaults to Steve/Alex). Provide either:
  - `"skin": {"value": "...", "signature": "..."}`: a Mojang-signed `textures` property.
    Minecraft clients ignore unsigned player skins, so `signature` is required.
  - `"skin_player": "Notch"`: if that player is currently online on Sweep with signed
    textures (online mode), Sweep uses them immediately; otherwise Sweep fetches the
    signed skin from Mojang in the background, caches it in memory for **6 hours** (up to
    **512** entries), and respawns the NPC once resolved (keeping the default skin on
    failure).
- **Holograms:** optional array of up to **8** lines rendered above the NPC (`&` color
  codes; `\n` is not allowed inside a line). Hologram text is static—use `npc_update` to
  refresh dynamic counters.
- **Per-viewer look-at:** `look_at_players` (`true` by default) turns the NPC's head
  toward each viewer within **8 blocks** independently—every player sees the NPC looking at
  *them* when nearby, and returning to its configured `yaw` and `pitch` when further away.
- **Updating and removing:** `npc_update` accepts `id` and any `npc_create` field except
  `server` and `world` (returning `{"ok": false}` for an unknown `id`). `npc_remove`
  despawns and deletes the NPC; `npc_list` returns this plugin's NPCs.
- **Clicks (`npc_click`):** delivered **only** to the plugin that owns the NPC, and never
  forwarded to the backend server. `click` is `"left"` (attack) or `"right"` (main-hand
  interact, reported once per click; offhand and duplicate `interact_at` packets are
  ignored), along with `"sneaking"`.
- **Player position (`player_position`):** `{"op": "player_position", "player": "Notch"}`
  returns `{"server", "world", "x", "y", "z", "yaw", "pitch"}` from tracked client
  movement, or `null` if the player is offline, not in play, or has not reported a
  position yet—useful for `/npc create` commands at the sender's location.
- **Client version support:** NPCs work on Minecraft **1.20.2–26.1** (protocols 764–775).
  Minecraft **26.2** (protocol 776) is not supported yet: NPCs are not shown to 26.2
  clients, though `npc_*` operations still succeed.

## Limbo *(added in 1.7)*

Sweep includes a built-in virtual server (limbo) with no backend connection. It is active
when `[limbo].enabled` is `true` in `sweep.toml` or when any enabled plugin declares
`"limbo": true` in its manifest.

- **Discovery and routing:** while active, `servers` includes the limbo with
  `"limbo": true` (`"address": ""`, `"online": true`), and `send`, `choose_server`, and
  `kicked` `fallback` accept the configured limbo name (`[limbo].name`, `"limbo"` by
  default). When inactive, the limbo name is unknown everywhere.
- **Player state:** entering limbo fires `connected` with `server` set to the limbo name
  (`previous` is the previous server or `null`), sets `player.server` to the limbo name,
  and leaves the player with no backend connection.
- **What works in limbo:**
  - Proxy GUIs (`gui_open`, `gui_set`, `gui_close`, `gui_click`, `gui_close` events).
  - Titles, action bars, sounds, messages, boss bars, sidebars, tab lists, and name tags.
  - The `chat` event (including `{"cancel": true}` / `{"cancel": "..."}`); nothing is
    forwarded to a backend.
  - Proxy and plugin commands (`command`, `tab_complete`); unknown commands show
    `&cUnknown command.`.
  - Proxy NPCs (`npc_create`, `npc_update`, `npc_remove`, `npc_click`) whose `server` is
    the limbo name, plus `player_position` tracking while moving in limbo.
  - Client-to-proxy `plugin_message` events on declared channels (`"to": "server"` in
    `plugin_message` has no backend while in limbo).

## Rich text *(added in 1.8)*

Two rich-text capabilities are available:

1. **Hex RGB colors (`&#RRGGBB`)** work anywhere `&` legacy color codes are accepted (`motd`, `message`, chat/kick/title/HUD templates, etc.), for example `"&#FF55AAHello &fworld"`.
2. **Structured `component` JSON** in the `message` operation (pass `"component"` instead of `"text"`):

```json
{
  "op": "message",
  "player": "Notch",
  "component": {
    "text": "Visit ",
    "color": "#FF55AA",
    "bold": true,
    "click": { "action": "open_url", "value": "https://example.com" },
    "hover": "&eClick to open",
    "extra": [
      {
        "text": "Docs",
        "color": "aqua",
        "underlined": true,
        "click": { "action": "suggest_command", "value": "/help " }
      }
    ]
  }
}
```

- `component` may be a string (parsed as `&` / `&#RRGGBB` text), an array of components, or an object with `text`, `color` (named Minecraft color or `#RRGGBB`), boolean style flags (`bold`, `italic`, `underlined`, `strikethrough`, `obfuscated`), `click` (`run_command`, `suggest_command`, `open_url`, `copy_to_clipboard`), `hover` (nested component), and `extra` (or `children`) array (max nesting depth 16).
- Sweep automatically encodes the component for each recipient's Minecraft protocol version (JSON vs. network NBT, and pre-1.21.5 `clickEvent`/`hoverEvent` vs. 1.21.5+ `click_event`/`hover_event`).

## Permission mutations *(added in 1.8)*

Plugins that declare `"permissions": true` in their manifest may modify player permission nodes and group memberships directly through `perm_user_set`, `perm_user_unset`, `perm_user_group_add`, and `perm_user_group_remove`. Changes are persisted to Sweep's permissions database (SQLite or MySQL/MariaDB) and immediately reflected in permission checks and HUD templates. Without `"permissions": true`, these operations return `{"error": "..."}`.

## Anticheat *(added in 1.9)*

Plugins can integrate with Sweep's proxy-level anti-cheat by subscribing to `"anticheat_flag"` and calling the `anticheat_*` host operations:

- **`anticheat_flag` event:** Delivered synchronously when a non-exempt player triggers a check:
  ```json
  {
    "event": "anticheat_flag",
    "player": { "...": "..." },
    "check": "speed",
    "vl": 4,
    "detail": "horiz=1.50 max=0.95",
    "server": "lobby"
  }
  ```
  Returning `{"cancel": true}` suppresses staff alerts, logging, setbacks, and punishments for that flag (and rolls back punishment crossing state if the flag crossed `punish_vl`).
- **`anticheat_info`:** `{"op": "anticheat_info", "player": "Notch"}` returns `{"total": <u32>, "checks": {"<check>": <vl>, ...}, "exempt": <bool>}` (or `null` when the player is offline). `exempt` is `true` when the player holds `anticheat.bypass_permission` or has any active temporary exemption.
- **`anticheat_exempt`:** `{"op": "anticheat_exempt", "player": "Notch", "seconds": 30, "check": "fly"}` grants a temporary in-memory exemption for `seconds` (omit `seconds` or pass `0` to clear it; omit `check` to cover all checks). Unknown check names return `{"error": "..."}`.
- **`anticheat_reset`:** `{"op": "anticheat_reset", "player": "Notch"}` (or with optional `"check": "speed"`) resets the player's violation levels and punishment crossing state.

## Vanish *(added in 1.10)*

Plugins can inspect and toggle Sweep's proxy-level `/vanish` state:

- **`vanished` field on player objects:** Every `player` JSON object includes `"vanished": true | false`. `{"op": "players"}` returns all online players so plugins can check `player.vanished` directly (or pass `"include_vanished": false` to omit vanished players). Public counts returned by `proxy` (`online`) and `servers` (`players`) exclude vanished players automatically.
- **`vanish` event:** Fired whenever a player's vanish state changes:
  ```json
  {
    "event": "vanish",
    "player": { "...": "...", "vanished": true },
    "vanished": true
  }
  ```
- **`vanish` op:** `{"op": "vanish", "player": "Notch", "vanished": true}` sets an online player's vanish state (updating viewers' tab lists, entities, HUD counts, and `vanish.json` persistence) and returns `{"ok": true}` (or `{"ok": false}` if the player is offline).
- **`is_vanished` op:** `{"op": "is_vanished", "player": "Notch"}` (name or UUID) returns `true` or `false`.

## Inter-plugin calls, dependencies and event bus *(added in 1.11)*

Plugins can expose functions to each other, declare load-order dependencies, and broadcast custom events:

- **Dependencies and load order:**
  - `"depends": ["economy"]`: hard dependencies that must be loaded before this plugin. During startup (`plugins_dir`) or `plugin load` / `plugin reload`, any plugin with a missing hard dependency or participating in a hard-dependency cycle is refused with an error log (unrelated plugins still load).
  - `"soft_depends": ["logger"]`: optional dependencies loaded before this plugin when present and ignored when absent.
  - Topological sorting orders dependencies before dependents, using alphabetical file-name order to break ties (so plugins without dependencies preserve the exact alphabetical order of API 1.0–1.10).
  - Reloading a plugin with dependents keeps dependents loaded (inter-plugin calls fail with `"not_loaded"` while the old instance swaps out and resume once the new instance is active). Unloading a plugin with loaded dependents succeeds and logs/prints a warning listing the affected dependents.
- **Synchronous RPC (`call`):**
  - The callee declares `"exports": ["balance", "withdraw"]` in its manifest (listing `"call"` in `events` is not required).
  - The caller invokes `{"op": "call", "plugin": "economy", "fn": "balance", "args": {"player": "Notch"}}`.
  - Sweep delivers `{"event": "call", "from": "shop", "fn": "balance", "args": {"player": "Notch"}}` on the target plugin's worker thread. The target returns `{"result": <json>}`, which Sweep returns to the caller as `{"ok": true, "result": <json>}`.
  - Failures return `{"ok": false, "error": "..."}` with one of: `"not_loaded"` (plugin missing, disabled, or shutting down), `"not_exported"` (`fn` not in target's `exports`), `"timeout"` (exceeded `[plugins].event_timeout_ms` or target queue full), or `"cycle"` (calling self or re-entering any plugin already on the active call chain).
- **Custom event bus (`emit`):**
  - Any plugin can broadcast `{"op": "emit", "channel": "shop:purchase", "data": {...}}` and immediately receives `{"ok": true, "delivered": N}`.
  - Plugins subscribing to `"custom:shop:purchase"` or `"custom:*"` in their manifest `events` receive `{"event": "custom", "from": "shop", "channel": "shop:purchase", "data": {...}}` fire-and-forget.

## Limits and isolation

- **Dedicated worker threads:** Every loaded plugin runs on its own OS thread (`sweep-plugin-<name>`). WebAssembly never executes on Tokio network worker threads, so a slow plugin cannot stall packet forwarding for unrelated players or other plugins.
- **Bounded queues and timeouts:** Each plugin has a bounded event queue (`[plugins].queue_capacity`, default `4096`). When full, notifications are dropped and awaited events return no response, incrementing `sweep_plugin_events_dropped_total{plugin}`. Awaited events and inter-plugin calls are bounded by `[plugins].event_timeout_ms` (default `500` ms); timeouts log at most once per plugin per minute and increment `sweep_plugin_timeouts_total{plugin}`. Live queue depth and execution latency are exposed as `sweep_plugin_queue_depth{plugin}` and `sweep_plugin_event_duration_seconds{plugin}`.
- Each `sweep_init` / `sweep_event` call may use 50 million units of fuel (roughly that
  many instructions); a plugin that runs out is stopped for that call.
- Memory is capped at 64 MiB per plugin.
- A trap, timeout or invalid response is logged and treated as "no response". After a
  trap (including running out of fuel) the plugin's memory may be inconsistent, so Sweep
  starts a fresh instance of it (calling `sweep_init` again; its in-memory state is lost,
  its timers and `data_*` values are kept). After 5 failures in a row the plugin is disabled
  until reloaded with `plugin reload <name>` or Sweep restarts.
- Plugins are loaded at startup. `reload` does not reload plugins (though `[plugins].event_timeout_ms` updates live); use `plugin reload <name>`
  (or `plugins_auto_reload = true` during development). A reload creates a new instance (in-memory
  state is lost), cancels any queued backlog on the old instance, runs its `disable` event, and releases the old instance's timers, HTTP requests, held logins, open menus
  and NPCs; `data_*` values and the plugin's config file are kept. See the commands page of the book.
