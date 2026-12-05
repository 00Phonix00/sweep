//! Example Sweep plugin implementing persistent network maintenance mode (API 1.5).

use std::sync::Mutex;

use serde::Deserialize;
use sweep_pdk::{Command, Event, EventKind, Manifest, Plugin, Response, ServerListResponse};

const ENABLED_KEY: &str = "enabled";
const BYPASS_PERMISSION: &str = "maintenance.bypass";
const TOGGLE_PERMISSION: &str = "maintenance.toggle";

const DEFAULT_MOTD: &str = "&c&lMAINTENANCE\n&7The network is currently under maintenance.";
const DEFAULT_VERSION_NAME: &str = "&cMaintenance";
const DEFAULT_DENY_MESSAGE: &str = "&cThe network is in maintenance. Try again later.";

const DEFAULT_CONFIG_TOML: &str = r##"# Sweep maintenance plugin configuration (plugins/maintenance.toml).
# Reload changes with `/maintenance reload` (requires `maintenance.toggle`).
# Maintenance mode state (`on` / `off`) is persisted separately in `plugins/maintenance.data.json`.

# Two-line MOTD shown in the server list while maintenance mode is enabled (`&` color codes).
motd = "&c&lMAINTENANCE\n&7The network is currently under maintenance."

# Version string shown in red in the server list while maintenance mode is enabled.
version_name = "&cMaintenance"

# Disconnect reason shown to players without `maintenance.bypass` when trying to join.
deny_message = "&cThe network is in maintenance. Try again later."
"##;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default)]
struct Config {
    #[serde(default = "default_motd")]
    motd: String,
    #[serde(default = "default_version_name")]
    version_name: String,
    #[serde(default = "default_deny_message")]
    deny_message: String,
}

fn default_motd() -> String {
    DEFAULT_MOTD.to_owned()
}

fn default_version_name() -> String {
    DEFAULT_VERSION_NAME.to_owned()
}

fn default_deny_message() -> String {
    DEFAULT_DENY_MESSAGE.to_owned()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            motd: default_motd(),
            version_name: default_version_name(),
            deny_message: default_deny_message(),
        }
    }
}

static CONFIG: Mutex<Option<Config>> = Mutex::new(None);

struct MaintenancePlugin;

fn with_config<R>(f: impl FnOnce(&Config) -> R) -> R {
    let mut guard = match CONFIG.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    let cfg = guard.get_or_insert_with(|| match sweep_pdk::config::<Config>(DEFAULT_CONFIG_TOML) {
        Ok(cfg) => cfg,
        Err(err) => {
            sweep_pdk::warn!("failed to load maintenance.toml, using defaults: {err}");
            Config::default()
        }
    });
    f(cfg)
}

fn reload_config() -> Response {
    match sweep_pdk::config::<Config>(DEFAULT_CONFIG_TOML) {
        Ok(cfg) => {
            let mut guard = match CONFIG.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            *guard = Some(cfg);
            Response::reply("&aReloaded maintenance configuration.")
        }
        Err(err) => {
            sweep_pdk::warn!("failed to reload maintenance.toml, keeping previous config: {err}");
            Response::reply(format!(
                "&cFailed to reload maintenance.toml: {err}. Keeping previous config."
            ))
        }
    }
}

fn build_server_list_response(cfg: &Config) -> ServerListResponse {
    ServerListResponse::new()
        .motd(&cfg.motd)
        .version_name(&cfg.version_name)
        .version_protocol(-1)
}

fn is_enabled() -> bool {
    match sweep_pdk::data_get::<bool>(ENABLED_KEY) {
        Ok(Some(enabled)) => enabled,
        Ok(None) => false,
        Err(err) => {
            sweep_pdk::warn!("failed to read maintenance state: {err}");
            false
        }
    }
}

fn set_enabled(enabled: bool) -> Result<(), String> {
    sweep_pdk::data_set(ENABLED_KEY, enabled)
        .map_err(|err| format!("failed to persist maintenance state: {err}"))
}

fn handle_command(args: &[String]) -> Response {
    if args.is_empty() {
        let state = if is_enabled() { "enabled" } else { "disabled" };
        return Response::reply(format!("Maintenance mode is currently {state}."));
    }

    if args.len() == 1 {
        if args[0].eq_ignore_ascii_case("on") {
            return match set_enabled(true) {
                Ok(()) => Response::reply("Maintenance mode enabled."),
                Err(err) => Response::reply(err),
            };
        }
        if args[0].eq_ignore_ascii_case("off") {
            return match set_enabled(false) {
                Ok(()) => Response::reply("Maintenance mode disabled."),
                Err(err) => Response::reply(err),
            };
        }
        if args[0].eq_ignore_ascii_case("reload") {
            return reload_config();
        }
    }

    Response::reply("Usage: /maintenance [on|off|reload]")
}

fn handle_tab_complete(args: &[String]) -> Response {
    const SUBCOMMANDS: [&str; 3] = ["on", "off", "reload"];
    let suggestions: Vec<&str> = match args {
        [] => SUBCOMMANDS.to_vec(),
        [partial] => {
            let prefix = partial.to_ascii_lowercase();
            SUBCOMMANDS
                .into_iter()
                .filter(|opt| opt.starts_with(&prefix))
                .collect()
        }
        _ => Vec::new(),
    };
    Response::suggestions(suggestions)
}

impl Plugin for MaintenancePlugin {
    fn manifest() -> Manifest {
        Manifest::new("maintenance", "0.1.0")
            .events([
                EventKind::Login,
                EventKind::ServerList,
                EventKind::Command,
                EventKind::TabComplete,
            ])
            .command(
                Command::new("maintenance")
                    .description("Show or toggle network maintenance mode")
                    .permission(TOGGLE_PERMISSION),
            )
    }

    fn on_event(event: Event) -> Option<Response> {
        match event {
            Event::ServerList { .. } => {
                if !is_enabled() {
                    return None;
                }
                let status = with_config(build_server_list_response);
                Some(Response::server_list(status))
            }
            Event::Login { player } => {
                if !is_enabled() {
                    return None;
                }
                let can_bypass = match sweep_pdk::has_permission(&player.name, BYPASS_PERMISSION) {
                    Ok(allowed) => allowed,
                    Err(err) => {
                        sweep_pdk::warn!(
                            "failed to check {BYPASS_PERMISSION} for {}: {err}",
                            player.name
                        );
                        false
                    }
                };
                if can_bypass {
                    None
                } else {
                    let msg = with_config(|cfg| cfg.deny_message.clone());
                    Some(Response::deny(msg))
                }
            }
            Event::Command { command, args, .. } if command == "maintenance" => {
                Some(handle_command(&args))
            }
            Event::TabComplete { command, args, .. } if command == "maintenance" => {
                Some(handle_tab_complete(&args))
            }
            _ => None,
        }
    }
}

sweep_pdk::plugin!(MaintenancePlugin);

#[cfg(test)]
mod tests {
    use sweep_pdk::serde_json::json;

    use super::*;

    #[test]
    fn default_config_and_server_list_response() {
        let cfg = Config::default();
        assert_eq!(cfg.version_name, "&cMaintenance");
        assert_eq!(cfg.motd, DEFAULT_MOTD);
        assert_eq!(cfg.deny_message, DEFAULT_DENY_MESSAGE);

        let sl = build_server_list_response(&cfg);
        assert_eq!(sl.motd.as_deref(), Some(DEFAULT_MOTD));
        assert_eq!(sl.version_name.as_deref(), Some("&cMaintenance"));
        assert_eq!(sl.version_protocol, Some(-1));
    }

    #[test]
    fn partial_config_overrides_only_specified_fields() {
        let cfg: Config = sweep_pdk::serde_json::from_value(json!({
            "motd": "&cDown for updates\n&7Back in 10 minutes!"
        }))
        .expect("deserialize partial maintenance config");

        assert_eq!(cfg.motd, "&cDown for updates\n&7Back in 10 minutes!");
        assert_eq!(cfg.version_name, "&cMaintenance");
        assert_eq!(cfg.deny_message, DEFAULT_DENY_MESSAGE);
    }

    #[test]
    fn tab_complete_suggests_subcommands() {
        let all = handle_tab_complete(&[]);
        assert_eq!(
            all.suggestions,
            Some(vec!["on".to_owned(), "off".to_owned(), "reload".to_owned()])
        );

        let r = handle_tab_complete(&["re".to_owned()]);
        assert_eq!(r.suggestions, Some(vec!["reload".to_owned()]));
    }
}
