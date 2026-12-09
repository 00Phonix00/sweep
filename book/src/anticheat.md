# Anti-Cheat

Sweep includes an integrated, lightweight proxy-level anti-cheat that inspects Play-phase packets to catch blatant movement, combat, and protocol cheats before they reach your backend servers.

When `[anticheat] enabled = false`, or when a player holds `bypass_permission`, is in limbo, or is a Bedrock player with `ignore_bedrock = true`, Sweep keeps the connection on the zero-copy raw passthrough path with no per-packet parsing or allocation overhead. The `bypass_permission` lookup is cached per session for 5 seconds and invalidated immediately when permissions change through Sweep.

## Enabling and Basic Configuration

Add or edit `[anticheat]` in `sweep.toml` (hot-reloadable with `/reload` or `SIGHUP`):

```toml
[anticheat]
enabled = true
action = "alert"
setback = true
kick_message = "&cKicked for unfair advantage (<check>)"
vl_kick = 15
vl_decay_secs = 60
punish_commands = []
punish_cooldown_secs = 30
alert_cooldown_ms = 1000
alert_format = "&8[&cAC&8] &e<player> &7flagged &c<check> &8(VL <vl><count>) &7<detail>"
log_file = "logs/anticheat.log"
ignore_bedrock = true
bypass_permission = "sweep.anticheat.bypass"
alert_permission = "sweep.anticheat.alerts"
```

## Checks Reference

Sweep tracks violation levels **per check** (alongside a total VL across all checks). Below are all known checks, what they detect, and false-positive notes.

### Movement Checks

| Check | What it detects | Notes and False-Positive Guidance |
| --- | --- | --- |
| `bad_packets` | Impossible pitch (`|pitch| > 90`), `NaN`/infinite coordinates or rotations, and out-of-bounds coordinates (`> 3e7`). | Always active (even during grace). Cannot false-positive on unmodified vanilla clients. |
| `fly` | Vertical gravity prediction violations, stationary mid-air hovering, slow-glide bobbing, and ground-spoofed vertical climbs. | Creative/spectator mode, `allow_flying` abilities, server teleports, and knockback velocity are exempt. Custom backend flight plugins that do not set `allow_flying` should grant temporary exemptions via `/ac exempt` or the plugin API. |
| `nofall` | Spoofed `on_ground = true` while falling, including off-`1/64`-grid ground spoofing. | When `world_tracking = true` (protocols 764–777), GroundSpoof is checked directly against tracked supporting blocks (`solid_below`): claiming `on_ground = true` over air flags after a 2-tick buffer, while confirmed solid support (including stairs, slabs, carpets, beds, and snow layers with non-`1/64` heights) never triggers the `1/64`-grid rule. Unloaded chunks fall back to the `1/64`-grid heuristic. |
| `speed` | Single-tick horizontal spikes (`> max_horizontal_speed`), sustained high speed, and mid-air horizontal air-drag violations (`bhop`/`strafe`). | With `world_tracking = true`, ice / packed ice / blue ice below the player (plus a 1-second grace after leaving) raises horizontal speed limits and exempts air-drag, and water/fluids relax speed and exempt air-drag. Raise `max_horizontal_speed` (default `0.95`) or adjust `[anticheat.checks.speed]` if your backends give very high custom speeds. |
| `clicktp` | Single-tick 3D teleports exceeding `max_teleport_distance` (default `4.0` blocks) without a server teleport packet. | Protected by server teleport and velocity grace windows. |
| `blink` | Withholding movement packets (`>= 600ms` silence) followed by a rapid burst covering `> 3` blocks. | Severe client lag spikes followed by TCP flush can occasionally resemble Blink; keep `vl_kick` / `punish_vl` above a single flag. |
| `timer` | Game-clock acceleration (`> 1.0x` tick rate) and Blink packet flushes. Each movement packet advances the player's clock by one 50ms tick; the clock is anchored to the send time of the last proxy ping the client answered (Sweep sends a tiny ping about every 250ms while anticheat is active), and flags when it runs more than 120ms ahead of real time. | Network freezes, Wi-Fi hiccups and client lag spikes never flag: the ping replies travel in the same ordered stream as the movement packets, so a delayed burst carries its own timing. Bursts after freezes longer than 5s can flag once. |
| `highjump` | Impossible takeoff velocity (`dy > 0.65`) or mid-air height exceeding Jump Boost II (`> 2.65` blocks above takeoff). | Scaled by `jump_strength`, Jump Boost, and `gravity`. With `world_tracking = true`, bubble columns and slime/bed bounce arcs (scaled by fall height) are automatically exempt. Custom jump pads without a velocity packet may still need exemptions. |
| `step` | Instant ground-to-ground vertical steps exceeding vanilla `0.62` blocks. | Vanilla slabs (`0.5`) and full step height (`0.6`) pass, scaled by `step_height`. With `world_tracking = true`, stepping onto `short` blocks (stairs, slabs, snow layers, chests, enchanting tables) and onto 1.5-tall fences/walls is allowed. |
| `spider` | Sustained straight-up wall climbs faster than vanilla ladders/vines (`0.1176` b/tick). | Exempt during flight abilities and grace. With `world_tracking = true`, climbing real ladders, vines, and scaffolding is explicitly exempt while open-air climbs at ladder speeds are caught by `fly`. |
| `phase` | Moving horizontally more than `0.5` blocks in a single tick into a full solid block (shrunk player AABB overlapping `SOLID` when the previous position did not), buffered over 2 ticks with setback. | Only active when `world_tracking = true` and the surrounding chunks are loaded and known (skipped on partial `short`/`tall` blocks like stairs, slabs, trapdoors, fences, and fence gates, and during grace). |
| `velocity` | Anti-knockback (ignoring or severely reducing server-applied `entity_velocity` knockback). | Confirmed via play `ping`/`pong` transactions so anti-knockback is evaluated right after the client receives the velocity packet rather than across uncertain RTT. High latency or immediately colliding with a wall/cobweb can still reduce observed knockback; tune `weight` or `punish_vl` conservatively on high-ping networks. |
| `elytra` | Elytra-fly hacks: hovering, constant-altitude fast flight, unboosted vertical climbing, and impossible glide speeds while fall-flying. | Uses vanilla fall-flying lift/drag/gravity equations (`0.99`/`0.98` drag, `0.08` gravity), mechanical energy conservation (`y + v^2 / (2g)`), and firework rocket boost tracking (`use_item` + hotbar `set_slot`). Legit gliding, diving, pulling up after a dive, and firework boosts are allowed; violations rubberband with setback. |
| `vehicle` | Boat speed hacks, boat-fly (hovering/rising in open air with no water or bubble column for > 10 ticks when world tracking is active), and rideable mount (`horse`, `donkey`, `mule`, `camel`, `llama`, `pig`, `strider`) speed hacks and sustained air hovering. | Tracks vehicle entity types from `spawn_entity` and respects ice under boats (lenient `4.5` b/tick on ice or when world environment is unknown) and horse/camel jump arcs. Minecarts and unknown/flying mounts are skipped. Setbacks send a clientbound `vehicle_move` to the last valid vehicle position and drop the cheated packet. |

### Transaction-Based Latency Compensation

When anti-cheat is active for a player, Sweep uses Grim-style play `ping`/`pong` transactions to synchronize server-side physics state changes (`entity_velocity`, explosion knockback, `entity_effect`/`remove_entity_effect`, `update_attributes`, `abilities`, gamemode changes, own `entity_metadata` flags, `set_passengers` / vehicle destruction, `respawn`, `player_position`, and `vehicle_move` corrections) instead of relying on blind multi-second grace windows:

- Immediately after forwarding a physics-changing backend packet to the client, Sweep injects a clientbound Play `ping` carrying an ID from Sweep's proxy-reserved negative range (`[i32::MIN + 0x1000, i32::MIN + 0x0100_0FFF]`).
- Matching serverbound `pong` replies are swallowed by the proxy (never forwarded to the backend), while backend ping/pong IDs pass through untouched.
- While a transaction is in flight, checks accept the lenient union of old and new physics; once `pong` arrives, the exact new state takes effect and the measured transaction RTT is used for combat lag compensation (`reach`, `killaura`, `hitboxes`) in place of keep-alive ping.
- Pending transactions are bounded to `256` per player and cleared on Configuration / server switch. If a client fails to answer pings within `5` seconds, Sweep falls back to legacy time-based grace windows until a `pong` arrives; only a client that stays silent for `30` seconds is flagged `bad_packets` (`no transaction reply`), once, with low VL (vanilla answers pings on its main thread, so a client frozen by chunk loading briefly stops answering).
- Zero extra packets are sent when `[anticheat] enabled = false` or the player is bypassed, Bedrock, or in limbo.

### World Tracking (`world_tracking = true`)

When `world_tracking` is enabled (the default), Sweep maintains a compact per-player block-class map of nearby loaded chunks across all supported protocols (`764–777`, 1.20.2–26.3; unloaded chunks transparently fall back to the stateless heuristics):

- **Fluids, climbables, and slowing/sticky blocks:** Touching water, lava, bubble columns, climbables (ladders, vines, scaffolding), cobwebs, powder snow, honey block sides, or sweet berry bushes exempts `fly` gravity/hover, `spider`, `highjump` (bubble columns), `nofall`, and horizontal air-drag, with a short ~0.5 s grace after leaving (1 s for bubble columns). Conversely, fake ladder/water climbs in open air are no longer exempted by speed-pattern guesses.
- **Slime, bed, and shelf mushroom bounces:** Landing on a slime block, bed, or (26.3+) shelf mushroom exempts `nofall` and grants an upward bounce-arc exemption (~1.5 s+, scaled by fall height) for `highjump` and `fly`.
- **Ice surfaces:** Standing on ice, packed ice, or blue ice (and for 1 s after leaving) raises horizontal `speed` limits and exempts air-drag so sprint-jumping on blue ice never false-positives.
- **Short and tall collision shapes:** `step` allows stepping onto `short` blocks (stairs, slabs, snow layers, chests) and climbing onto 1.5-tall `tall` blocks (fences, walls).
- **Exact GroundSpoof:** Replaces the `1/64`-grid heuristic with real `solid_below` support checks—zero false positives on stairs/slabs/carpets while catching spoofed `on_ground = true` over air after a 2-tick buffer.
- **Phase detection:** Enables the `phase` check against full `SOLID` blocks.

### Combat Checks

| Check | What it detects | Notes and False-Positive Guidance |
| --- | --- | --- |
| `reach` | Melee attacks exceeding `max_reach` blocks (default `3.4`) across lag-compensated entity position history. | Creative mode is exempt. Automatically scales with the `entity_interaction_range` attribute (1.20.5+) when above `3.0`: `max_reach + (interaction_range - 3.0)`. Keep `max_reach` above `3.0` (`3.3`–`3.5`) to account for latency and entity interpolation. |
| `killaura` | Multi-target aura (`>= 3` distinct entities attacked within `100ms`) and back-attacks aimed away from the target. | Uses entity position history to tolerate fast strafing. |
| `hitboxes` | Melee attacks whose look ray misses the target's generously expanded hitbox across recent positions. | Expanded bounds absorb normal client/server desync. |
| `autoclicker` | Abnormally high click rates (CPS) or robotic click-interval consistency. | Legitimate jitter/butterfly/drag clicking can produce high CPS on PvP servers; prefer alerting first or tuning `[anticheat.checks.autoclicker]`. |
| `noswing` | Attacking entities without sending the corresponding arm-swing (`swing` on 764–776, `punch` on 777 / 26.3) packet. | Always sent by unmodified vanilla clients on melee attacks. |
| `aim` | Rotation heuristics (snaps, impossible GCD/pitch patterns, or robotic aim smoothing). | High DPI mice or touchpad/controller input can produce unusual deltas, so `aim` only alerts by default: it never punishes unless you set `[anticheat.checks.aim] punish_vl`. |

### Protocol, Interaction, and Inventory Checks

| Check | What it detects | Notes and False-Positive Guidance |
| --- | --- | --- |
| `multi_interact` | Attacking or interacting while a container/inventory window is open. | Should never occur on unmodified vanilla clients. |
| `badpackets_slot` | Invalid held hotbar slot indices (outside `0..=8`) or duplicate redundant slot selections. | Protocol-level check; zero false positives on vanilla clients. |
| `badpackets_action` | Invalid or impossible `entity_action` packets (e.g., out-of-range action IDs or conflicting states). | Protocol-level check. |
| `inventory` | Clicking container/inventory slots while actively moving or sprinting (`InvMove`). | Brief residual movement on the tick an inventory opens is tolerated; sustained movement while clicking flags. |
| `invalid_interact` | Interacting with self (`entity_id == player_entity_id`) or impossible/invalid entity targets. | Protocol-level check; cannot happen on unmodified vanilla clients. |

### Block-Interaction Checks

| Check | What it detects | Notes and False-Positive Guidance |
| --- | --- | --- |
| `fastbreak` | Breaking non-instant blocks faster than the fastest legitimate vanilla tool + Efficiency V + Haste II bound (scaled by observed Haste, `block_break_speed`, and `mining_efficiency` attributes), attempting to finish breaking unbreakable blocks (e.g. bedrock), or sending `finish_digging` without a matching `start_digging`. | Requires `world_tracking = true` (protocols 764–777). Instant-break blocks (hardness 0, bamboo) and creative/spectator mode are exempt; buffered (3 in 30 s) with 1 tick + transaction RTT jitter tolerance. |
| `nuker` | Breaking 4+ distinct block positions within 50 ms (or 3 distinct positions buffered across 2 bursts in 10 s) or breaking blocks past ~6 blocks from the player's eye. | Scales distance limit with `block_interaction_range` (1.20.5+) and creative mode; exempt during teleport/login grace and in vehicles. |
| `block_reach` | Dig starts (`player_action`) or block placements/interactions (`use_item_on`) beyond vanilla reach (`4.5` survival / `5.0` creative, or `block_interaction_range` attribute on 1.20.5+, plus `0.5` margin). | Drops offending dig-start packets; `use_item_on` packets are only dropped when distance exceeds `8.0` blocks to avoid client prediction desyncs. |
| `wallinteract` | Digging or interacting with a block when every visibility ray from the eye to the clicked face and block center passes strictly through a full `SOLID` block. | Requires `world_tracking = true` (protocols 764–777); unloaded/`UNKNOWN` cells, recently dug blocks, 1x1 crawl poses, and partial blocks (`SHORT`/`TALL`) are skipped. Buffered (3 in 10 s). |
| `fastplace` | Sustained `use_item_on` rates above 16/s for 2 seconds (with automatic deduplication of vanilla off-hand fallback packets). | Never drops placement packets. |
| `scaffold` | Bridging heuristics on the block layer below the player: identical/rounded cursor coordinates across 8 consecutive placements, looking away (`pitch < -5` or > 90° horizontally) while placing (3 in 10 s), or uncrouched bridging faster than `0.30` b/tick while placing every tick for > 2 s. | Heuristic check: **alert-only by default** (never punishes unless `[anticheat.checks.scaffold] punish_vl` is explicitly set). |

## Violation Model and Per-Check Overrides

Each check maintains its own violation level (VL) and decays independently by `1` every `vl_decay_secs` seconds (`0` disables decay). A player's total VL is the sum of all active per-check VLs.

You can override thresholds and VL weights for any known check using `[anticheat.checks.<check>]`:

```toml
[anticheat.checks.speed]
vl_alert = 2      # Minimum check VL before alerts are sent (default: 1)
vl_setback = 2    # Minimum check VL before rubberband setbacks apply (default: 0 = always)
punish_vl = 20    # Check VL that triggers punishment (default: top-level vl_kick; aim: never)
weight = 1.0      # Multiplier applied to each flag's VL increment (default: 1.0)

[anticheat.checks.bad_packets]
punish_vl = 5
weight = 1.0
```

Unknown check names under `[anticheat.checks.*]` are rejected on startup and `/reload` so typos are caught immediately.

## Punishments

Sweep supports two punishment modes when a check's VL reaches its `punish_vl` (or top-level `vl_kick`):

1. **Built-in kick (compatible default):** Leave `punish_commands = []` and set `action = "kick"`. Sweep disconnects the player with `kick_message` (supporting `&` color codes and `<check>`). Set `action = "alert"` with `punish_commands = []` for alert-only mode.
2. **Custom proxy console commands:** Populate `punish_commands` with one or more proxy console commands. Each command runs through the exact same executor as the Sweep console (supporting built-in commands like `kick`, `send`, `alert`, `perm`, `ac`, and any registered plugin command).

Available placeholders in `punish_commands`: `<player>`, `<uuid>`, `<check>`, `<vl>`, `<server>`.

Examples:

```toml
# Kick with a custom reason:
punish_commands = [
  "kick <player> &cUnfair advantage (<check>, VL <vl>)"
]

# Notify staff, move to limbo, or call a ban plugin command:
punish_commands = [
  "send <player> limbo",
  "ban <player> 1d Automated anti-cheat (<check>)"
]
punish_cooldown_secs = 30
```

Punishment safeguards:
- **Once per crossing:** A check triggers punishment at most once when crossing `punish_vl`. It will not trigger again for that check until the check's VL decays below `punish_vl` (or is reset with `/ac reset`).
- **Per-player cooldown:** `punish_cooldown_secs` (default `30`, `0` disables) prevents firing multiple punishments for the same player within the cooldown window.

## Staff Alerts

Staff members holding `alert_permission` (`sweep.anticheat.alerts`) receive in-game alerts by default:

- **Rate-limiting and aggregation:** At most one alert is sent per player and check within `alert_cooldown_ms` (default `1000` ms). Repeated flags during the cooldown are counted and displayed on the next alert as `x5`.
- **Configurable format:** `alert_format` supports `&` / `&#RRGGBB` colors and placeholders `<player>`, `<check>`, `<vl>`, `<detail>`, `<server>`, `<ping>`, and `<count>` (empty when there were no suppressed repeats, ` xN` otherwise).
- **Interactive hover and click:** Hovering an alert displays the flag detail, server, ping, and client brand/version (if known). Clicking the alert runs `/server <server>` to jump to the player's server.
- **Session toggle:** Staff can mute or unmute alerts for their current session with `/ac alerts`.

## Staff Command (`/ac`)

Command `/ac` (alias `/anticheat`) works both in-game (requiring `sweep.command.anticheat`) and from the proxy console, with tab completion for subcommands, online players, and check names:

| Subcommand | Description |
| --- | --- |
| `/ac alerts` | Toggle in-game anti-cheat alerts on/off for your session (in-game only). |
| `/ac info <player>` | Show per-check VLs, total VL, last 5 flags with age, ping, protocol/brand, Bedrock status, and active exemptions. |
| `/ac reset <player> [check]` | Reset all VLs (or a single check's VL) for an online player. |
| `/ac exempt <player> <seconds\|off> [check]` | Grant or clear an in-memory temporary exemption for a player (all checks or one check). |
| `/ac top` | List online players sorted by total VL. |
| `/ac checks` | List all checks, their enabled status, and effective alert/setback/punish/weight settings. |

Use the global `/reload` command (or `SIGHUP`) to reload `[anticheat]` settings from `sweep.toml`.

## Permissions

| Permission | Description | Default |
| --- | --- | --- |
| `sweep.anticheat.bypass` | Bypass all anti-cheat checks (configurable via `bypass_permission`). | Denied unless granted |
| `sweep.anticheat.alerts` | Receive in-game anti-cheat alerts (configurable via `alert_permission`). | Denied unless granted |
| `sweep.command.anticheat` | Use `/ac` and `/anticheat` in-game. | Denied unless granted |

## JSON-Lines Log File and Metrics

Every non-exempt, non-cancelled flag is appended as a JSON line to `log_file` (default `"logs/anticheat.log"`, resolved relative to `sweep.toml`; set `log_file = ""` to disable). Parent directories are created automatically.

Writes happen on a background task fed by a bounded channel (`1024` entries) so disk I/O never blocks player sessions. If the channel fills up, excess records are dropped and counted.

Example log line:

```json
{"time":"2026-12-08T18:30:05.142Z","uuid":"069a79f4-44e9-4726-a5be-fca90e38aaf5","name":"Steve","server":"survival","check":"speed","vl":4,"detail":"horiz=1.50 max=0.95","ping":32}
```

When `[metrics]` is enabled, Sweep exports:
- `sweep_anticheat_flags_total{check="<check>"}` — total flags per check.
- `sweep_anticheat_punishments_total{check="<check>"}` — total punishments triggered per check.
- `sweep_anticheat_log_dropped_total` — total JSONL log entries dropped due to a full queue.

## Plugin Integration (API 1.9)

WebAssembly plugins targeting API **1.9** can:
- Subscribe to the `anticheat_flag` event (`player`, `check`, `vl`, `detail`, `server`) and optionally return `{"cancel": true}` to suppress alerts, logging, setbacks, and punishments for custom mechanics.
- Query and control anti-cheat state via the `anticheat_info`, `anticheat_exempt`, and `anticheat_reset` host operations.

See [Plugin ABI (v1)](./plugins-abi.md) for the exact wire format and PDK helpers.
