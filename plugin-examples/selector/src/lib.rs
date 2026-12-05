//! Server selector GUI, welcome titles, action bar, and click sounds for Sweep (API 1.4).

mod config;
mod menu;

use std::collections::HashMap;
use std::sync::Mutex;

use sweep_pdk::{Command, Event, EventKind, Manifest, Player, Plugin, Response, ServerInfo, Sound};

use crate::config::{Config, DEFAULT_CONFIG_TOML, MAX_ROWS, MIN_REFRESH_MS, MIN_ROWS};
use crate::menu::{
    ClickDecision, MENU_ID, build_menu, build_refresh_items, build_welcome_title, decide_click,
    format_welcome_text,
};

const PLUGIN_NAME: &str = "selector";
const PLUGIN_VERSION: &str = "0.1.0";
const ADMIN_PERMISSION: &str = "selector.admin";
const REFRESH_TIMER_ID: &str = "selector_refresh";

static STATE: Mutex<Option<PluginState>> = Mutex::new(None);

#[derive(Clone, Debug)]
struct OpenMenu {
    server: Option<String>,
}

struct PluginState {
    initialized: bool,
    config: Config,
    open_menus: HashMap<String, OpenMenu>,
    refresh_timer_active: bool,
}

impl PluginState {
    fn new() -> Self {
        Self {
            initialized: false,
            config: Config::default(),
            open_menus: HashMap::new(),
            refresh_timer_active: false,
        }
    }
}

struct SelectorPlugin;

impl Plugin for SelectorPlugin {
    fn manifest() -> Manifest {
        Manifest::new(PLUGIN_NAME, PLUGIN_VERSION)
            .events([
                EventKind::Connected,
                EventKind::Disconnect,
                EventKind::Command,
                EventKind::TabComplete,
                EventKind::Timer,
                EventKind::GuiClick,
                EventKind::GuiClose,
            ])
            .command(Command::new("servers").description("Open the server selector menu"))
            .command(Command::new("menu").description("Open the server selector menu"))
    }

    fn on_event(event: Event) -> Option<Response> {
        match event {
            Event::Connected { player, server, .. } => {
                on_connected(player, server);
                None
            }
            Event::Disconnect { player } => {
                on_disconnect(&player.uuid);
                None
            }
            Event::Command {
                player,
                command,
                args,
            } if is_selector_command(&command) => on_command(player.as_ref(), &args),
            Event::TabComplete {
                player,
                command,
                args,
            } if is_selector_command(&command) => Some(on_tab_complete(&player, &args)),
            Event::Timer { id } if id == REFRESH_TIMER_ID => {
                on_refresh_timer();
                None
            }
            Event::GuiClick {
                player, id, slot, ..
            } if id == MENU_ID => {
                on_gui_click(&player, slot);
                None
            }
            Event::GuiClose { player, id, .. } if id == MENU_ID => {
                on_gui_close(&player.uuid);
                None
            }
            _ => None,
        }
    }
}

sweep_pdk::plugin!(SelectorPlugin);

fn is_selector_command(command: &str) -> bool {
    command == "servers" || command == "menu"
}

fn with_state<R>(f: impl FnOnce(&mut PluginState) -> R) -> R {
    let mut guard = match STATE.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    let state = guard.get_or_insert_with(PluginState::new);
    f(state)
}

fn load_config_checked() -> Result<Config, sweep_pdk::Error> {
    let cfg: Config = sweep_pdk::config(DEFAULT_CONFIG_TOML)?;
    warn_config_anomalies(&cfg);
    Ok(cfg)
}

fn warn_config_anomalies(cfg: &Config) {
    if !(MIN_ROWS..=MAX_ROWS).contains(&cfg.rows) {
        sweep_pdk::warn!(
            "rows={} is outside {MIN_ROWS}..={MAX_ROWS}; clamping to {}",
            cfg.rows,
            cfg.clamped_rows()
        );
    }
    if cfg.refresh_ms < MIN_REFRESH_MS {
        sweep_pdk::warn!(
            "refresh_ms={} is below {MIN_REFRESH_MS}ms minimum; clamping to {MIN_REFRESH_MS}ms",
            cfg.refresh_ms
        );
    }
    let slots = cfg.slot_count();
    for (name, entry) in &cfg.servers {
        if entry.slot >= slots {
            sweep_pdk::warn!(
                "server `{name}` slot {} is out of range for {} rows (0..{}); ignoring",
                entry.slot,
                cfg.clamped_rows(),
                slots
            );
        }
    }
}

fn ensure_initialized(state: &mut PluginState) {
    if state.initialized {
        return;
    }
    state.initialized = true;
    match load_config_checked() {
        Ok(cfg) => state.config = cfg,
        Err(err) => {
            sweep_pdk::warn!("failed to load selector.toml, using default config: {err}");
            state.config = Config::default();
        }
    }
}

fn start_refresh_timer_if_needed(state: &mut PluginState) {
    if state.refresh_timer_active || state.open_menus.is_empty() {
        return;
    }
    let interval_ms = state.config.clamped_refresh_ms();
    match sweep_pdk::schedule_every_ms(REFRESH_TIMER_ID, interval_ms) {
        Ok(()) => state.refresh_timer_active = true,
        Err(err) => sweep_pdk::warn!("failed to schedule refresh timer ({interval_ms}ms): {err}"),
    }
}

fn stop_refresh_timer_if_empty(state: &mut PluginState) {
    if !state.open_menus.is_empty() || !state.refresh_timer_active {
        return;
    }
    if let Err(err) = sweep_pdk::cancel(REFRESH_TIMER_ID) {
        sweep_pdk::warn!("failed to cancel refresh timer: {err}");
    }
    state.refresh_timer_active = false;
}

fn drop_open_menu(state: &mut PluginState, uuid: &str) {
    if state.open_menus.remove(uuid).is_some() {
        stop_refresh_timer_if_empty(state);
    }
}

fn fetch_servers() -> Vec<ServerInfo> {
    match sweep_pdk::servers() {
        Ok(list) => list,
        Err(err) => {
            sweep_pdk::warn!("failed to query servers: {err}");
            Vec::new()
        }
    }
}

fn play_sound_if_set(player_uuid: &str, sound_name: &str) {
    if sound_name.is_empty() {
        return;
    }
    if let Err(err) = sweep_pdk::sound(player_uuid, Sound::new(sound_name)) {
        sweep_pdk::warn!("failed to play sound `{sound_name}`: {err}");
    }
}

fn on_connected(player: Player, server: String) {
    with_state(|state| {
        ensure_initialized(state);
        drop_open_menu(state, &player.uuid);

        let welcome = &state.config.welcome;
        if let Some(title) = build_welcome_title(welcome, &player.name, &server)
            && let Err(err) = sweep_pdk::title(&player.uuid, title)
        {
            sweep_pdk::warn!("failed to send welcome title to {}: {err}", player.name);
        }

        if welcome.actionbar_enabled && !welcome.actionbar.is_empty() {
            let text = format_welcome_text(&welcome.actionbar, &player.name, &server);
            if let Err(err) = sweep_pdk::actionbar(&player.uuid, &text) {
                sweep_pdk::warn!("failed to send welcome actionbar to {}: {err}", player.name);
            }
        }
    });
}

fn on_disconnect(uuid: &str) {
    with_state(|state| {
        drop_open_menu(state, uuid);
    });
}

fn on_gui_close(uuid: &str) {
    with_state(|state| {
        drop_open_menu(state, uuid);
    });
}

fn on_command(player: Option<&Player>, args: &[String]) -> Option<Response> {
    if args.len() == 1 && args[0].eq_ignore_ascii_case("reload") {
        if let Some(p) = player {
            match sweep_pdk::has_permission(&p.name, ADMIN_PERMISSION) {
                Ok(true) => {}
                Ok(false) => {
                    return Some(Response::reply(
                        "&cYou do not have permission to reload selector.",
                    ));
                }
                Err(err) => {
                    sweep_pdk::warn!("permission check failed for {}: {err}", p.name);
                    return Some(Response::reply("&cCould not verify permissions."));
                }
            }
        }
        return Some(with_state(reload_config));
    }

    if !args.is_empty() {
        return Some(Response::reply(
            "&eUsage: &f/servers &7or &f/servers reload",
        ));
    }

    let Some(p) = player else {
        return Some(Response::reply(
            "Only players can open the server selector menu. Use '/servers reload' to reload config.",
        ));
    };

    with_state(|state| {
        ensure_initialized(state);
        if !state.config.permission.is_empty() {
            match sweep_pdk::has_permission(&p.name, &state.config.permission) {
                Ok(true) => {}
                Ok(false) => {
                    return Some(Response::reply(
                        "&cYou do not have permission to open the server menu.",
                    ));
                }
                Err(err) => {
                    sweep_pdk::warn!("permission check failed for {}: {err}", p.name);
                    return Some(Response::reply("&cCould not verify permissions."));
                }
            }
        }

        let servers = fetch_servers();
        let menu = build_menu(&state.config, &servers, p.server.as_deref());
        match sweep_pdk::gui_open(&p.uuid, &menu) {
            Ok(true) => {
                state.open_menus.insert(
                    p.uuid.clone(),
                    OpenMenu {
                        server: p.server.clone(),
                    },
                );
                start_refresh_timer_if_needed(state);
                None
            }
            Ok(false) => Some(Response::reply(
                "&cUnable to open the server menu right now.",
            )),
            Err(err) => {
                sweep_pdk::warn!("gui_open failed for {}: {err}", p.name);
                Some(Response::reply(format!("&cCould not open menu: {err}")))
            }
        }
    })
}

fn reload_config(state: &mut PluginState) -> Response {
    let new_cfg = match load_config_checked() {
        Ok(cfg) => cfg,
        Err(err) => {
            sweep_pdk::warn!("failed to reload selector.toml, keeping previous config: {err}");
            return Response::reply(format!(
                "&cFailed to reload selector.toml: {err}. Keeping previous config."
            ));
        }
    };

    state.config = new_cfg;
    state.initialized = true;

    // Close any open menus so row/title/slot layout changes take effect cleanly on reopen.
    let open_uuids: Vec<String> = state.open_menus.keys().cloned().collect();
    for uuid in open_uuids {
        let _ = sweep_pdk::gui_close(&uuid, MENU_ID);
    }
    state.open_menus.clear();
    stop_refresh_timer_if_empty(state);

    Response::reply(format!(
        "&aReloaded selector config &7(servers: {}, rows: {}, refresh: {}ms).",
        state.config.servers.len(),
        state.config.clamped_rows(),
        state.config.clamped_refresh_ms()
    ))
}

fn on_refresh_timer() {
    with_state(|state| {
        if state.open_menus.is_empty() {
            // Also covers a timer left over from before a plugin restart (state was reset).
            state.refresh_timer_active = true;
            stop_refresh_timer_if_empty(state);
            return;
        }

        let servers = fetch_servers();
        let open: Vec<(String, Option<String>)> = state
            .open_menus
            .iter()
            .map(|(uuid, info)| (uuid.clone(), info.server.clone()))
            .collect();

        for (uuid, current_server) in open {
            let items = build_refresh_items(&state.config, &servers, current_server.as_deref());
            match sweep_pdk::gui_set(&uuid, MENU_ID, &items) {
                Ok(true) => {}
                Ok(false) => {
                    state.open_menus.remove(&uuid);
                }
                Err(err) => {
                    sweep_pdk::warn!("gui_set failed for {uuid}: {err}");
                    state.open_menus.remove(&uuid);
                }
            }
        }

        stop_refresh_timer_if_empty(state);
    });
}

fn on_gui_click(player: &Player, slot: u8) {
    with_state(|state| {
        ensure_initialized(state);
        match decide_click(&state.config, player.server.as_deref(), slot) {
            ClickDecision::Ignore => {}
            ClickDecision::AlreadyHere => {
                play_sound_if_set(&player.uuid, &state.config.already_here_sound);
            }
            ClickDecision::Connect { server } => {
                play_sound_if_set(&player.uuid, &state.config.click_sound);
                if let Err(err) = sweep_pdk::send(&player.uuid, &server) {
                    sweep_pdk::warn!("failed to send {} to `{server}`: {err}", player.name);
                }
                if let Err(err) = sweep_pdk::gui_close(&player.uuid, MENU_ID) {
                    sweep_pdk::warn!("failed to close menu for {}: {err}", player.name);
                }
                drop_open_menu(state, &player.uuid);
            }
        }
    });
}

fn on_tab_complete(player: &Player, args: &[String]) -> Response {
    let can_reload = sweep_pdk::has_permission(&player.name, ADMIN_PERMISSION).unwrap_or(false);
    if !can_reload {
        return Response::suggestions(std::iter::empty::<&str>());
    }
    let suggestions = match args {
        [] => vec!["reload".to_owned()],
        [partial] if "reload".starts_with(&partial.to_ascii_lowercase()) => {
            vec!["reload".to_owned()]
        }
        _ => Vec::new(),
    };
    Response::suggestions(suggestions)
}
