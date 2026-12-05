# sweep-pdk

Rust Plugin Development Kit for [Sweep](https://github.com/00Phonix00/sweep) WebAssembly plugins (ABI version 1, API 1.7, see `../docs/plugins.md`).

## Setup

Add `sweep-pdk` to your plugin crate (`Cargo.toml`):

```toml
[package]
name = "my-plugin"
version = "0.1.0"
edition = "2024"

[workspace]

[lib]
crate-type = ["cdylib"]

[dependencies]
sweep-pdk = { path = "../../pdk" }

[profile.release]
opt-level = "s"
lto = true
strip = true
```

## Example

```rust
use sweep_pdk::{Command, Event, EventKind, Manifest, Plugin, Response};

struct HelloPlugin;

impl Plugin for HelloPlugin {
    fn manifest() -> Manifest {
        Manifest::new("hello", "0.1.0")
            .event(EventKind::Connected)
            .command(Command::new("hello").description("Say hello"))
    }

    fn on_event(event: Event) -> Option<Response> {
        match event {
            Event::Connected { player, previous, .. } => {
                if previous.is_none() {
                    let _ = sweep_pdk::message(&player.name, "&aWelcome!");
                }
                None
            }
            Event::Command { player, .. } => {
                let name = player.map(|p| p.name).unwrap_or_else(|| "console".into());
                Some(Response::reply(format!("Hello, {name}!")))
            }
            _ => None,
        }
    }
}

sweep_pdk::plugin!(HelloPlugin);
```

You can also pass `(manifest, on_event)` functions directly: `sweep_pdk::plugin!(manifest, on_event);`.

## API 1.1 features

- **Timers:** schedule repeating or one-shot timers with `sweep_pdk::schedule_every(id, secs)` and `sweep_pdk::schedule_after(id, secs)` (minimum 1 second; cancel with `sweep_pdk::cancel(id)`). Subscribe to `EventKind::Timer` and match `Event::Timer { id }`.
- **Chat (observe-only):** subscribe to `EventKind::Chat` and match `Event::Chat { player, message }`.
- **Plugin messages:** declare channels in your manifest with `.channel("myplugin:main")` and subscribe to `EventKind::PluginMessage`. Decode incoming `Event::PluginMessage { player, channel, data, from }` payloads with `sweep_pdk::base64_decode(&data)`, and send messages with `sweep_pdk::plugin_message(&player.name, "myplugin:main", bytes, MessageSide::Server)`.
- **Console commands:** opt in with `.console(true)` in `Manifest`, then run `sweep_pdk::console("glist")` to get output lines.

## API 1.2 features

- **HUD settings and native templates:** configure Sweep's native template renderer once with `sweep_pdk::hud_settings(&HudSettings::new().refresh_ms(1000).utc_offset_minutes(0).animation(...))`. All text fields (and `TabUpdate::order_template`) are templates rendered per player on Sweep's own timer (`%player%`, `%server%`, `%online%`, `%max%`, `%ping_colored%`, `%prefix%`, `%group%`, `%weight%`, `%time%`, `%date%`, `%animation:<name>%`).
- **Tab list:** set persistent `"*"` defaults or per-player overrides for header/footer, display names, and sort order (1.21.2+, fixed `.order(i32)` or `.order_template("%weight%")`) with `sweep_pdk::tab(&[TabUpdate::new(...).reset().header(...).footer(...).display(...).order_template(...)])`. Use `clear_*()` (or `Patch::Clear`) to hide a field, and `.reset()` on per-player entries to drop stale overrides.
- **Global tab list:** share tab entries across backend servers with `sweep_pdk::tab_global(Some(&[vec!["*".into()]]))`, or pass `None` to disable.
- **Boss bars:** show, update, or remove bars (`"*"` defaults or per-player overrides, with `.reset()` to drop overrides for `id`) via `sweep_pdk::bossbar(&[BossBarUpdate::show(player, id, text).progress(1.0).color(BarColor::Yellow).style(BarStyle::Progress)])`.
- **Sidebar:** display up to 15 lines without score numbers (1.20.3+) with `sweep_pdk::sidebar(&[SidebarUpdate::show(player, title, lines)])`, `SidebarUpdate::new(player).reset()` to drop per-player overrides, or `SidebarUpdate::remove(player)` to restore the backend's sidebar.
- **TOML config:** load `plugins/<name>.toml` (creating it from defaults if missing) with `sweep_pdk::config::<MyConfig>(DEFAULT_TOML)`.
- **Proxy info and wall clock:** query online/max counts and version with `sweep_pdk::proxy_info()`, and UTC milliseconds since epoch with `sweep_pdk::time_ms()`.
- **Millisecond timers:** schedule repeating or one-shot timers with `sweep_pdk::schedule_every_ms(id, ms)` and `sweep_pdk::schedule_after_ms(id, ms)` (minimum 50 ms).

```rust
use sweep_pdk::{
    Animation, BarColor, BarStyle, BossBarUpdate, HudSettings, SidebarUpdate, TabUpdate,
};

fn setup_defaults() {
    let _ = sweep_pdk::hud_settings(
        &HudSettings::new()
            .refresh_ms(1000)
            .animation("title", Animation::new(250, vec!["&bMY NETWORK".into(), "&3MY NETWORK".into()])),
    );
    let _ = sweep_pdk::tab_global(Some(&[vec!["*".into()]]));
    let _ = sweep_pdk::tab(&[TabUpdate::new("*")
        .header("%animation:title%\n&7Online: &f%online%&7/&f%max%")
        .footer("&7Server: &f%server% &8| &7Ping: %ping_colored%ms")
        .display("%prefix%%player%%suffix%")
        .order_template("%weight%")]);
    let _ = sweep_pdk::bossbar(&[BossBarUpdate::show("*", "news", "&eWelcome, &f%player%&e!")
        .progress(1.0)
        .color(BarColor::Yellow)
        .style(BarStyle::Progress)]);
    let _ = sweep_pdk::sidebar(&[SidebarUpdate::show(
        "*",
        "%animation:title%",
        vec!["&7Group: &f%group%".into(), "&7Server: &f%server%".into()],
    )]);
}

fn on_player_connected(player: &str, server: &str) {
    // Drop any previous server's overrides, and hide the sidebar on "minigames".
    let sidebar = if server == "minigames" {
        SidebarUpdate::remove(player).reset()
    } else {
        SidebarUpdate::new(player).reset()
    };
    let _ = sweep_pdk::tab(&[TabUpdate::new(player).reset()]);
    let _ = sweep_pdk::sidebar(&[sidebar]);
}
```

## API 1.3 features

- **Asynchronous HTTP requests:** allow target host names in your manifest with `.http(["proxycheck.io", "ip-api.com"])`, subscribe to `EventKind::HttpResponse`, and start requests with `sweep_pdk::http(&HttpRequest::get(url).header(...).timeout_ms(5000))` (or `HttpRequest::post(url).body(...)`). Sweep returns a request `id` immediately and delivers the result later as `Event::HttpResponse { id, status, body, error }`.
- **Login holds:** return `Some(Response::hold(4000))` (up to 10000 ms) from `Event::Login` to pause the login while an async check runs, then finish with `sweep_pdk::login_decision(&player.uuid, None)` to allow or `sweep_pdk::login_decision(&player.uuid, Some("&cDenied"))` to refuse.

## API 1.4 features

- **Titles and action bar:** show titles/subtitles with tick timings via `sweep_pdk::title(player, Title::new().title("&aHi").subtitle("&7sub").times(10, 70, 20))`, clear with `sweep_pdk::clear_title(player)`, or send hotbar text with `sweep_pdk::actionbar(player, "&eHello")` (supports `"*"`, `&` codes, and HUD placeholders).
- **Sounds:** play sounds at a player with `sweep_pdk::sound(player, Sound::new("ui.button.click").category(SoundCategory::Ui).volume(1.0).pitch(1.0))` and stop them with `sweep_pdk::stop_sound(player, None, None)` (also supports `"*"`).
- **GUI menus:** build chest menus with `Menu::new("main", "&8Menu", 3).item(13, MenuItem::new("diamond").name("&bShop").lore(["&7x"]).glow(true).count(2))`, open with `sweep_pdk::gui_open(player, &menu)`, update slots in place with `sweep_pdk::gui_set(player, "main", &[(13, None)])`, and close with `sweep_pdk::gui_close(player, "main")`. Subscribe to `EventKind::GuiClick` and `EventKind::GuiClose`.

## API 1.5 features

- **Player heads in menus:** use `MenuItem::head(textures)` for custom base64 textures or `MenuItem::head_player(name_or_uuid)` for a player's skin (falls back to a name-only head when offline).
- **Server list:** subscribe to `EventKind::ServerList`, match `Event::ServerList { address, protocol, host }`, and answer with `Response::server_list(ServerListResponse::new().motd(...).online(...).max(...).players([...]).version_name(...).version_protocol(-1).favicon(...))`.
- **Chat control and filtered messages:** cancel `Event::Chat` with `Response::cancel_chat()` or `Response::cancel_chat_with("&cMuted")`, and broadcast filtered messages with `sweep_pdk::message_server(server, text)`, `sweep_pdk::message_permission(perm, text)`, or `sweep_pdk::message_with(text, &MessageFilter::new()...)`.
- **Name tags:** set `"*"` defaults or per-player overrides with `sweep_pdk::nametag(&[NameTagUpdate::new("*").prefix("%prefix%").suffix("%suffix%").color(NameTagColor::Red)])`.

## API 1.6 features

- **Proxy-side NPCs:** build fake player entities with `Npc::new(id, server).world(...).position(x, y, z).rotation(yaw, pitch).skin_player("Notch").hologram([...]).look_at_players(true)`, spawn or replace them with `sweep_pdk::npc_create(&npc)`, update them in place with `sweep_pdk::npc_update(&NpcUpdate::new(id).hologram([...]))`, remove with `sweep_pdk::npc_remove(id)`, and list with `sweep_pdk::npc_list()`.
- **NPC clicks:** subscribe to `EventKind::NpcClick` and match `Event::NpcClick { player, id, click, sneaking }` (`NpcClick::Left` / `NpcClick::Right`).
- **Player position:** query a player's current server, dimension, coordinates, and look angles with `sweep_pdk::player_position(&player.uuid)`.

## API 1.7 features

- **Lifecycle enable event:** subscribe to `EventKind::Enable` and match `Event::Enable { reason }` (`EnableReason::Startup`, `Load`, or `Reload`) to initialize timers, NPCs, or data right after the proxy starts or the plugin is loaded/reloaded.
- **Integrated limbo:** opt in with `.limbo(true)` on `Manifest` to activate Sweep's virtual limbo; `sweep_pdk::servers()` marks the limbo entry with `limbo: true`, and `send` / `choose_server` / `kicked` fallback accept the limbo name while active.
- **Bedrock player metadata:** `Player::bedrock` is `Some(BedrockInfo)` for players joining via Geyser + Floodgate (with `xuid`, `gamertag`, `version`, `device_os`, `language`, `ui_profile`, `input_mode`, and `linked`), or `None` for Java players.
- **Client transfer:** send Minecraft 1.20.5+ players to another server or proxy with `sweep_pdk::transfer(&player.name, "play.other.net", 25565)`.

## Building and Installing

1. Ensure the `wasm32-unknown-unknown` target is installed:

   ```sh
   rustup target add wasm32-unknown-unknown
   ```

2. Build the release `.wasm` binary:

   ```sh
   cargo build --release --target wasm32-unknown-unknown
   ```

3. Copy `target/wasm32-unknown-unknown/release/<crate_name>.wasm` into Sweep's `plugins/` folder (next to `sweep.toml`) and start Sweep.
