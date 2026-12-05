# Bedrock Players (Geyser + Floodgate)

Sweep supports Bedrock Edition players joining through [Geyser](https://geysermc.org/) with `auth-type: floodgate`, without requiring Floodgate on your backend servers.

## Setup

1. **Configure Geyser** (standalone or hosted separately) with `auth-type: floodgate` in Geyser's `config.yml`, pointing `remote.address` and `remote.port` at Sweep's `bind` address.
2. **Copy `key.pem`** from your Floodgate/Geyser setup into the same directory as `sweep.toml` (or set `key_file` in `[floodgate]` relative to `sweep.toml`). The file must be the raw 16-byte AES-128 Floodgate key.
3. **Enable `[floodgate]`** in `sweep.toml`:

```toml
[floodgate]
enabled = true
key_file = "key.pem"
username_prefix = "."
replace_spaces = true
send_floodgate_data = false
```

4. Reload (`reload`) or restart Sweep. If `enabled = true` and `key_file` is missing or not 16 bytes, Sweep refuses to start (on `reload`, Sweep logs an error and keeps the previous key).

## Names, UUIDs, and Authentication

When Geyser sends an encrypted Floodgate token in the Java handshake:

- Sweep decrypts and verifies the AES-128-GCM token using `key.pem` (and raises the handshake hostname limit from 255 to 2048 bytes when `floodgate.enabled = true`). Invalid, tampered, or mismatched-key tokens are refused with `"Invalid Floodgate data"` (or `"Invalid Floodgate data length"`).
- **No Mojang auth:** Sweep skips encryption and Mojang session authentication for verified Bedrock players even when `online_mode = true`.
- **Real IP:** Sweep replaces the connection IP with the Bedrock player's real IP from the Floodgate payload, so rate limits, logs, `player.ip`, and backend forwarding all see the player's actual address.
- **Unlinked accounts:** Sweep derives the Java UUID from the player's Xbox XUID (`00000000-0000-0000-<xuid>`) and builds the username as `<username_prefix><gamertag>` truncated to 16 characters (replacing spaces with `_` when `replace_spaces = true`).
- **Linked Java accounts:** If the player has linked a Java account through Floodgate, Sweep uses their linked Java username and Java UUID instead and fetches their skin from Mojang in the background.

## Backends and `send_floodgate_data`

- **Backends without Floodgate:** Leave `send_floodgate_data = false` (the default). Sweep strips the Floodgate token from the handshake and passes the resolved Java name, UUID, and real IP to backends via your configured `forwarding` mode (`"modern"` or `"legacy"`).
- **Backends running Floodgate:** If your backend servers also run Floodgate (for example, to use the Floodgate plugin API, forms, or Bedrock skin handling), set `send_floodgate_data = true` and place the **same** `key.pem` on those backends. Sweep re-encrypts the Floodgate payload with a fresh random IV (`fromProxy = "1"`) and appends it right after the host in the backend handshake (compatible with both `"modern"` and `"legacy"` forwarding).

## Security Warning

> **Keep `key.pem` strictly secret.**
>
> Anyone who obtains `key.pem` can craft valid Floodgate handshake tokens and log in to Sweep as **any** Bedrock player—or **any linked Java account**—completely bypassing Mojang authentication even when `online_mode = true`. Never commit `key.pem` to version control, share it with untrusted machines, or expose Sweep directly behind untrusted proxies without protecting the key (for example `chmod 600 key.pem`). Sweep never writes the key to logs.

## Plugins

In plugins, `player.bedrock` is `null` for Java players and an object for Bedrock players containing `xuid`, `gamertag`, `version`, `device_os`, `language`, `ui_profile`, `input_mode`, and `linked` (see [Plugin ABI (v1)](./plugins-abi.md)).
