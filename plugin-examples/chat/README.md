# chat

Sweep plugin (API 1.5) providing formatted global or per-server chat, word filtering, anti-spam, persistent mutes, and a staff chat channel.

## Features

- **Chat formatting:** cancels incoming `chat` events (`{"cancel": true}`) and broadcasts formatted lines via `message` (`broadcast` for `"global"`, or `message_server` for `"server"`). Reads `prefix`, `suffix`, `group`, and `server` directly from the `chat` event's `player` JSON.
- **Word filter:** case-insensitive word replacement using `*` (`[filter]`).
- **Anti-spam:** configurable minimum interval (`cooldown_ms`) and repeat-message blocking (`block_repeat`) under `[spam]`.
- **Persistent mutes:** `/mute <player> [minutes] [reason]`, `/unmute <player>`, and `/mutes` stored in `plugins/chat.data.json` via `data_set` / `data_get`, checked before broadcasting chat.
- **Staff chat:** `/sc <message>` delivers to online players holding `chat.staff` using the `message` operation's `permission` filter.
- **Live reload:** `/chat reload` reloads `plugins/chat.toml`.

## Install

1. Copy `plugin-chat.wasm` (or build from source below and copy `target/wasm32-unknown-unknown/release/chat.wasm`) into Sweep's `plugins/` folder next to `sweep.toml`.
2. Start Sweep. On the first chat message or command, Sweep writes `plugins/chat.toml` with the default configuration below if it does not already exist.

### Build from source

```sh
cargo build --release --target wasm32-unknown-unknown
```

## Commands and Permissions

| Command | Description | Permission |
| --- | --- | --- |
| `/mute <player> [minutes] [reason]` | Mute a player permanently or for `minutes` | `chat.mute` |
| `/unmute <player>` | Remove a player's mute | `chat.mute` |
| `/mutes` | List active mutes and remaining durations | `chat.mute` |
| `/sc <message>` | Send a message to online staff | `chat.staff` |
| `/chat reload` | Reload `plugins/chat.toml` | `chat.admin` |
| (chatting) | Use `&` color codes in your own messages (otherwise they show as typed) | `chat.color` |

## Default Configuration (`plugins/chat.toml`)

```toml
# Sweep chat plugin configuration (plugins/chat.toml).
# Reload changes in-game or from the console with `/chat reload` (requires `chat.admin`).
#
# Text uses `&` color codes (`&a`, `&b`, `&l`, `&r`, ...).
# Chat format placeholders:
#   %prefix%   Player's permission prefix (from `player.prefix`, empty if unset)
#   %suffix%   Player's permission suffix (from `player.suffix`, empty if unset)
#   %group%    Player's primary permission group
#   %server%   Player's current backend server name
#   {player}   Player username
#   {message}  Chat message (after word filtering)

# Broadcast scope:
# - "global": every player on the proxy receives chat messages
# - "server": only players on the sender's current backend server receive chat messages
scope = "global"

# Format applied to every player chat message.
format = "%prefix%{player}%suffix%&7: &f{message}"

# Case-insensitive word filter (matched words are replaced with `*`).
[filter]
enabled = true
words = []

# Anti-spam protections.
[spam]
enabled = true
# Minimum interval in milliseconds between messages from the same player (0 disables).
cooldown_ms = 1000
# Block sending the exact same message twice in a row (case-insensitive).
block_repeat = true
# Messages sent to the player when blocked by anti-spam (`{seconds}` = remaining seconds).
cooldown_message = "&cPlease wait {seconds}s before chatting again."
repeat_message = "&cPlease do not repeat the same message."

# Mute messages (mutes are persisted in `plugins/chat.data.json`).
[mutes]
# Available placeholders: `{duration}` (e.g. " for 5m 10s" or ""), `{reason}`.
muted_message = "&cYou are muted{duration}&c: &f{reason}"
default_reason = "No reason given"

# Staff chat (`/sc <message>`, requires `chat.staff`).
[staff]
format = "&8[&bStaff&8] %prefix%{player}%suffix%&7: &f{message}"
```
