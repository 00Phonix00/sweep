//! Tab list, header/footer, sidebar and boss bars for Sweep (see README.md).

mod config;
mod render;

use std::collections::VecDeque;
use std::sync::Mutex;

use sweep_pdk::{Command, Event, EventKind, Manifest, Player, Plugin, Response};

use crate::config::{
    Config, DEFAULT_CONFIG_TOML, MAX_SIDEBAR_LINES, MIN_REFRESH_MS, VALID_NAMETAG_COLORS,
};
use crate::render::{
    BatchedUpdates, build_connected_hud, build_global_hud, build_reload_batch,
    needs_reload_override,
};

const PLUGIN_NAME: &str = "tab";
const PLUGIN_VERSION: &str = "0.1.0";
const RELOAD_TIMER_ID: &str = "tab_reload_batch";
const RELOAD_TIMER_MS: u64 = 100;
const RELOAD_BATCH_SIZE: usize = 200;
const ADMIN_PERMISSION: &str = "tab.admin";

static STATE: Mutex<Option<PluginState>> = Mutex::new(None);

struct PluginState {
    config: Config,
    initialized: bool,
    pending_reload: VecDeque<Player>,
    reload_old_config: Option<Config>,
    reload_timer_active: bool,
}

impl PluginState {
    fn new() -> Self {
        Self {
            config: Config::default(),
            initialized: false,
            pending_reload: VecDeque::new(),
            reload_old_config: None,
            reload_timer_active: false,
        }
    }
}

struct TabPlugin;

impl Plugin for TabPlugin {
    fn manifest() -> Manifest {
        Manifest::new(PLUGIN_NAME, PLUGIN_VERSION)
            .events([
                EventKind::Connected,
                EventKind::Timer,
                EventKind::Command,
                EventKind::TabComplete,
            ])
            .command(
                Command::new("tab")
                    .description("Manage the tab list and HUD")
                    .permission(ADMIN_PERMISSION),
            )
    }

    fn on_event(event: Event) -> Option<Response> {
        match event {
            Event::Connected { player, .. } => {
                on_connected(player);
                None
            }
            Event::Timer { id } if id == RELOAD_TIMER_ID => {
                on_reload_timer();
                None
            }
            Event::Command { command, args, .. } if command == "tab" => Some(on_command(&args)),
            Event::TabComplete { command, args, .. } if command == "tab" => {
                Some(on_tab_complete(&args))
            }
            _ => None,
        }
    }
}

sweep_pdk::plugin!(TabPlugin);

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
    if cfg.refresh_ms < MIN_REFRESH_MS {
        sweep_pdk::warn!(
            "refresh_ms={} is below {MIN_REFRESH_MS}ms minimum; clamping to {MIN_REFRESH_MS}ms",
            cfg.refresh_ms
        );
    }
    if cfg.sidebar.enabled && cfg.sidebar.lines.len() > MAX_SIDEBAR_LINES {
        sweep_pdk::warn!(
            "sidebar has {} lines; Minecraft supports at most {MAX_SIDEBAR_LINES} (extra lines ignored)",
            cfg.sidebar.lines.len()
        );
    }
    for (idx, bar) in cfg.bossbars.iter().enumerate() {
        if bar.id.is_empty() {
            sweep_pdk::warn!("ignoring bossbars[{idx}] with empty id");
        }
    }
    let color = cfg.nametags.color.trim();
    if !color.is_empty()
        && !VALID_NAMETAG_COLORS
            .iter()
            .any(|valid| valid.eq_ignore_ascii_case(color))
    {
        sweep_pdk::warn!(
            "nametags.color='{color}' is not a valid Minecraft team color (expected one of: {})",
            VALID_NAMETAG_COLORS.join(", ")
        );
    }
}

fn apply_global(cfg: &Config, prev: Option<&Config>) {
    let global = build_global_hud(cfg, prev);

    if let Err(err) = sweep_pdk::hud_settings(&global.settings) {
        sweep_pdk::warn!("failed to apply hud_settings: {err}");
    }

    let groups = if cfg.global_groups.is_empty() {
        None
    } else {
        Some(cfg.global_groups.as_slice())
    };
    if let Err(err) = sweep_pdk::tab_global(groups) {
        sweep_pdk::warn!("failed to apply tab_global: {err}");
    }

    if let Err(err) = sweep_pdk::tab(&[global.tab]) {
        sweep_pdk::warn!("failed to apply default tab update: {err}");
    }
    if let Err(err) = sweep_pdk::nametag(&[global.nametag]) {
        sweep_pdk::warn!("failed to apply default nametag update: {err}");
    }
    if !global.bossbars.is_empty()
        && let Err(err) = sweep_pdk::bossbar(&global.bossbars)
    {
        sweep_pdk::warn!("failed to apply default bossbar updates: {err}");
    }
    if let Err(err) = sweep_pdk::sidebar(&[global.sidebar]) {
        sweep_pdk::warn!("failed to apply default sidebar update: {err}");
    }
}

fn send_batched(updates: &BatchedUpdates) {
    if !updates.tab.is_empty()
        && let Err(err) = sweep_pdk::tab(&updates.tab)
    {
        sweep_pdk::warn!("failed to send tab updates: {err}");
    }
    if !updates.bossbars.is_empty()
        && let Err(err) = sweep_pdk::bossbar(&updates.bossbars)
    {
        sweep_pdk::warn!("failed to send bossbar updates: {err}");
    }
    if !updates.sidebar.is_empty()
        && let Err(err) = sweep_pdk::sidebar(&updates.sidebar)
    {
        sweep_pdk::warn!("failed to send sidebar updates: {err}");
    }
}

fn stop_reload_batch(state: &mut PluginState) {
    state.pending_reload.clear();
    state.reload_old_config = None;
    if state.reload_timer_active {
        if let Err(err) = sweep_pdk::cancel(RELOAD_TIMER_ID) {
            sweep_pdk::warn!("failed to cancel reload timer: {err}");
        }
        state.reload_timer_active = false;
    }
}

fn process_reload_chunk(state: &mut PluginState) {
    let count = state.pending_reload.len().min(RELOAD_BATCH_SIZE);
    if count == 0 {
        stop_reload_batch(state);
        return;
    }

    let chunk: Vec<Player> = state.pending_reload.drain(..count).collect();
    let old_cfg = state.reload_old_config.as_ref().unwrap_or(&state.config);
    let updates = build_reload_batch(&state.config, old_cfg, &chunk);
    send_batched(&updates);

    if state.pending_reload.is_empty() {
        stop_reload_batch(state);
    }
}

fn on_connected(player: Player) {
    with_state(|state| {
        if !state.initialized {
            match load_config_checked() {
                Ok(cfg) => state.config = cfg,
                Err(err) => {
                    sweep_pdk::warn!("failed to load tab.toml, using default config: {err}");
                    state.config = Config::default();
                }
            }
            state.initialized = true;
            apply_global(&state.config, None);
        }

        if !state.pending_reload.is_empty() {
            state.pending_reload.retain(|p| p.uuid != player.uuid);
            if state.pending_reload.is_empty() {
                stop_reload_batch(state);
            }
        }

        let updates = build_connected_hud(&state.config, &player);
        send_batched(&updates);
    });
}

fn on_reload_timer() {
    with_state(|state| {
        if !state.initialized {
            stop_reload_batch(state);
            return;
        }
        process_reload_chunk(state);
    });
}

fn on_command(args: &[String]) -> Response {
    if args.len() == 1 && args[0].eq_ignore_ascii_case("reload") {
        return with_state(reload_config);
    }
    Response::reply("&eUsage: &f/tab reload")
}

fn reload_config(state: &mut PluginState) -> Response {
    let new_cfg = match load_config_checked() {
        Ok(cfg) => cfg,
        Err(err) => {
            sweep_pdk::warn!("failed to reload tab.toml, keeping previous config: {err}");
            return Response::reply(format!(
                "&cFailed to reload tab.toml: {err}. Keeping previous config."
            ));
        }
    };

    let old_cfg = state.initialized.then(|| state.config.clone());
    state.config = new_cfg;
    state.initialized = true;

    apply_global(&state.config, old_cfg.as_ref());

    stop_reload_batch(state);
    match sweep_pdk::players() {
        Ok(players) if !players.is_empty() => {
            let compare_old = old_cfg.unwrap_or_else(|| state.config.clone());
            let matching: VecDeque<Player> = players
                .into_iter()
                .filter(|p| needs_reload_override(&state.config, &compare_old, p))
                .collect();
            if !matching.is_empty() {
                state.pending_reload = matching;
                state.reload_old_config = Some(compare_old);
                process_reload_chunk(state);
                if !state.pending_reload.is_empty() {
                    match sweep_pdk::schedule_every_ms(RELOAD_TIMER_ID, RELOAD_TIMER_MS) {
                        Ok(()) => state.reload_timer_active = true,
                        Err(err) => {
                            sweep_pdk::warn!(
                                "failed to schedule reload batch timer ({RELOAD_TIMER_MS}ms): {err}"
                            );
                        }
                    }
                }
            }
        }
        Ok(_) => {}
        Err(err) => {
            sweep_pdk::warn!("failed to fetch online players during reload: {err}");
        }
    }

    let global_status = if state.config.global_groups.is_empty() {
        "off"
    } else {
        "on"
    };
    let sidebar_status = if state.config.sidebar.enabled {
        "on"
    } else {
        "off"
    };
    Response::reply(format!(
        "&aReloaded tab config &7(refresh: {}ms, global: {global_status}, sidebar: {sidebar_status}, bossbars: {}).",
        state.config.refresh_ms.max(MIN_REFRESH_MS),
        state.config.bossbars.len()
    ))
}

fn on_tab_complete(args: &[String]) -> Response {
    let suggestions = match args {
        [] => vec!["reload".to_owned()],
        [partial] if "reload".starts_with(&partial.to_ascii_lowercase()) => {
            vec!["reload".to_owned()]
        }
        _ => Vec::new(),
    };
    Response::suggestions(suggestions)
}
