//! Example Sweep plugin implementing persistent network maintenance mode.

use sweep_pdk::{Command, Event, EventKind, Manifest, Plugin, Response};

const ENABLED_KEY: &str = "enabled";
const BYPASS_PERMISSION: &str = "maintenance.bypass";
const TOGGLE_PERMISSION: &str = "maintenance.toggle";
const DENY_MESSAGE: &str = "&cThe network is in maintenance. Try again later.";

struct MaintenancePlugin;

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
    }

    Response::reply("Usage: /maintenance [on|off]")
}

fn handle_tab_complete(args: &[String]) -> Response {
    let suggestions: Vec<&str> = match args {
        [] => vec!["on", "off"],
        [partial] => {
            let prefix = partial.to_ascii_lowercase();
            ["on", "off"]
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
            .events([EventKind::Login, EventKind::Command, EventKind::TabComplete])
            .command(
                Command::new("maintenance")
                    .description("Show or toggle network maintenance mode")
                    .permission(TOGGLE_PERMISSION),
            )
    }

    fn on_event(event: Event) -> Option<Response> {
        match event {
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
                    Some(Response::deny(DENY_MESSAGE))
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
