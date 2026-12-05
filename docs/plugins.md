# Sweep plugins

Sweep loads plugins compiled to WebAssembly (`.wasm`) from the `plugins/` folder next to
`sweep.toml`. Plugins run in a sandbox (the [wasmi](https://github.com/wasmi-labs/wasmi)
interpreter): they cannot touch files, the network or the rest of the proxy except through
the operations below, and each call has a time and memory limit.

Any language that compiles to `wasm32-unknown-unknown` works. For Rust there is a small
kit, `sweep-pdk` (in `pdk/`), that hides the details on this page.

This page is the contract between Sweep and plugins (ABI version **1**, API **1.4**).
All features marked **added in 1.1**, **1.2**, **1.3** or **1.4** are optional; existing ABI 1 plugins keep working unchanged.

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
  "ping": 23, "group": "admin", "prefix": "&c[Admin] ", "suffix": null, "weight": 100 }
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

## Events (`sweep_event` input)

Every event has an `"event"` field. Responses are optional; a field that does not apply is
ignored. When several plugins respond, plugins are asked in alphabetical order of their
file names and the **first** one that sets a field wins.

| Event | Fields | Response |
| --- | --- | --- |
| `login` | `player` (with `server: null`) | `{"deny": "message"}` refuses the login with that message. `{"hold": ms}` *(added in 1.3)* pauses the login until the plugin calls `login_decision` (see below). |
| `choose_server` | `player`, `server`: where Sweep would send them first | `{"server": "name"}` sends them there instead (must exist). |
| `switch` | `player`, `from`, `to`: before a `/server` or `send` switch | `{"cancel": "message"}` stops it and tells the player why. |
| `kicked` | `player`, `server`, `reason` (plain text), `fallback`: where Sweep would move them, or `null` | `{"fallback": "name"}` moves them there instead; `{"disconnect": "message"}` disconnects them. |
| `connected` | `player`, `server`, `previous` (`null` on join) | none |
| `disconnect` | `player` | none |
| `command` | `player` (`null` from the console), `command`, `args` (array of strings) | `{"reply": "text"}` is shown to the player (or printed on the console). |
| `tab_complete` | `player`, `command`, `args` (the last one is being typed, maybe `""`) | `{"suggestions": ["a", "b"]}` |
| `chat` *(added in 1.1)* | `player`, `message` (plain text) | none (observe-only) |
| `plugin_message` *(added in 1.1)* | `player`, `channel`, `data` (base64 string), `from` (`"server"` or `"client"`) | none |
| `timer` *(added in 1.1)* | `id` | none |
| `http_response` *(added in 1.3)* | `id`, `status` (number, `0` on error), `body` (string), `error` (string or `null`) | none |
| `gui_click` *(added in 1.4)* | `player`, `id`, `slot`, `click` (`"left"`, `"right"`, `"shift_left"`, `"shift_right"`, `"middle"`, `"number_key"`, `"offhand_swap"`, `"double"`, `"drop"`, `"drop_all"`), `key` (`0`–`8`, present only for `"number_key"`) | none |
| `gui_close` *(added in 1.4)* | `player`, `id`, `reason` (`"player"`, `"replaced"`, or `"switch"`) | none |

Notes on events:

- `chat` is **observe-only**: cancelling or modifying signed chat on the proxy breaks the
  client's signed chat chain (introduced in Minecraft 1.19) and causes kicks. Plugins that
  need to block or rewrite chat must run on the backend server.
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
| `{"op": "console", "command": "..."}` *(added in 1.1)* | `{"queued": true}` (queues the Sweep console command to run asynchronously on the proxy without blocking the calling plugin runtime). Requires `"console": true` in the manifest; otherwise returns `{"error": "..."}`. |

Wherever an operation takes `"player"`, a name (case-insensitive) or a UUID works.

`data_*` store small values per plugin in `plugins/<name>.data.json`.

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
  `1`), optional `name`, optional `lore` (array of strings), and optional `glow` (boolean,
  adds an enchantment glint). Both `name` and `lore` are rendered **non-italic** by
  default.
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

## Limits

- Each `sweep_init` / `sweep_event` call may use 50 million units of fuel (roughly that
  many instructions); a plugin that runs out is stopped for that call.
- Memory is capped at 64 MiB per plugin.
- A trap, timeout or invalid response is logged and treated as "no response". After a
  trap (including running out of fuel) the plugin's memory may be inconsistent, so Sweep
  starts a fresh instance of it (calling `sweep_init` again; its in-memory state is lost,
  its timers and `data_*` values are kept). After 5 failures in a row the plugin is disabled
  until Sweep restarts.
- Plugins are loaded at startup. `reload` does not reload plugins.
