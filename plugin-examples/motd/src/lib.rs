//! Rotating/random MOTD, hover sample, per-host overrides, and fake-max plugin for Sweep (API 1.5).

mod config;
mod render;

use std::sync::Mutex;

use sweep_pdk::{Command, Event, EventKind, Manifest, Plugin, ProxyInfo, Response};

use crate::config::{Config, DEFAULT_CONFIG_TOML, SelectionMode};
use crate::render::{MotdSelector, build_server_list_response};

const PLUGIN_NAME: &str = "motd";
const PLUGIN_VERSION: &str = "0.1.0";
const ADMIN_PERMISSION: &str = "motd.admin";

static STATE: Mutex<Option<PluginState>> = Mutex::new(None);

struct PluginState {
    initialized: bool,
    config: Config,
    selector: MotdSelector,
}

impl PluginState {
    fn new() -> Self {
        Self {
            initialized: false,
            config: Config::default(),
            selector: MotdSelector::new(),
        }
    }
}

struct MotdPlugin;

impl Plugin for MotdPlugin {
    fn manifest() -> Manifest {
        Manifest::new(PLUGIN_NAME, PLUGIN_VERSION)
            .events([
                EventKind::ServerList,
                EventKind::Command,
                EventKind::TabComplete,
            ])
            .command(
                Command::new("motd")
                    .description("Reload the MOTD configuration")
                    .permission(ADMIN_PERMISSION),
            )
    }

    fn on_event(event: Event) -> Option<Response> {
        match event {
            Event::ServerList { host, .. } => Some(on_server_list(&host)),
            Event::Command { command, args, .. } if command == "motd" => Some(on_command(&args)),
            Event::TabComplete { command, args, .. } if command == "motd" => {
                Some(on_tab_complete(&args))
            }
            _ => None,
        }
    }
}

sweep_pdk::plugin!(MotdPlugin);

fn with_state<R>(f: impl FnOnce(&mut PluginState) -> R) -> R {
    let mut guard = match STATE.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    let state = guard.get_or_insert_with(PluginState::new);
    f(state)
}

fn ensure_config(state: &mut PluginState) {
    if state.initialized {
        return;
    }
    state.initialized = true;
    match sweep_pdk::config::<Config>(DEFAULT_CONFIG_TOML) {
        Ok(cfg) => state.config = cfg,
        Err(err) => {
            sweep_pdk::warn!("failed to load motd.toml, using default config: {err}");
            state.config = Config::default();
        }
    }
}

fn on_server_list(host: &str) -> Response {
    let proxy = match sweep_pdk::proxy_info() {
        Ok(info) => info,
        Err(err) => {
            sweep_pdk::warn!("failed to fetch proxy_info for server_list: {err}");
            ProxyInfo {
                online: 0,
                max: 0,
                version: String::new(),
            }
        }
    };
    let seed_ms = sweep_pdk::time_ms().unwrap_or(0);

    with_state(|state| {
        ensure_config(state);
        let resp =
            build_server_list_response(&state.config, &mut state.selector, &proxy, host, seed_ms);
        Response::server_list(resp)
    })
}

fn on_command(args: &[String]) -> Response {
    if args.len() == 1 && args[0].eq_ignore_ascii_case("reload") {
        return with_state(reload_config);
    }
    Response::reply("&eUsage: &f/motd reload")
}

fn reload_config(state: &mut PluginState) -> Response {
    match sweep_pdk::config::<Config>(DEFAULT_CONFIG_TOML) {
        Ok(cfg) => {
            state.config = cfg;
            state.initialized = true;
            let mode = match state.config.mode {
                SelectionMode::Rotate => "rotate",
                SelectionMode::Random => "random",
            };
            Response::reply(format!(
                "&aReloaded MOTD config &7(mode: {mode}, motds: {}, hosts: {}).",
                state.config.motds.len(),
                state.config.hosts.len()
            ))
        }
        Err(err) => {
            sweep_pdk::warn!("failed to reload motd.toml, keeping previous config: {err}");
            Response::reply(format!(
                "&cFailed to reload motd.toml: {err}. Keeping previous config."
            ))
        }
    }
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
