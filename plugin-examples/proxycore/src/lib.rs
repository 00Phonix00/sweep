//! ProxyCore plugin for Sweep (API 1.8):
//! - Silent `/lobby` (and configurable aliases)
//! - Global cross-server chat with MiniMessage, gradients, legacy `&` / `&#RRGGBB`, cooldown + bypass, and clickable links
//! - Cross-server `/msg` and `/r` private messaging with silent failures and tab completion

mod config;
mod format;

use std::cell::RefCell;
use std::collections::HashMap;

use sweep_pdk::{Command, Event, EventKind, LogLevel, Manifest, Player, Plugin, Response};

use crate::config::{Config, DEFAULT_CONFIG_TOML};
use crate::format::{Placeholders, render_template};

const PLUGIN_NAME: &str = "proxycore";
const PLUGIN_VERSION: &str = "0.1.0";

thread_local! {
    static STATE: RefCell<PluginState> = RefCell::new(PluginState::new());
}

struct PluginState {
    config_loaded: bool,
    config: Config,
    /// Per-player (UUID -> unix_ms) timestamp of the last allowed global chat message.
    last_chat_ms: HashMap<String, u64>,
    /// Per-player (UUID -> last PM partner UUID).
    last_reply: HashMap<String, String>,
}

impl PluginState {
    fn new() -> Self {
        Self {
            config_loaded: false,
            config: Config::default(),
            last_chat_ms: HashMap::new(),
            last_reply: HashMap::new(),
        }
    }
}

fn with_state<R>(f: impl FnOnce(&mut PluginState) -> R) -> R {
    STATE.with(|cell| f(&mut cell.borrow_mut()))
}

#[cfg(test)]
fn reset_state() {
    STATE.with(|cell| *cell.borrow_mut() = PluginState::new());
}

fn load_config_or_default() -> Config {
    match sweep_pdk::config::<Config>(DEFAULT_CONFIG_TOML) {
        Ok(cfg) => cfg,
        Err(err) => {
            sweep_pdk::warn!("failed to load proxycore.toml, using default config: {err}");
            Config::default()
        }
    }
}

fn ensure_config(state: &mut PluginState) {
    if state.config_loaded {
        return;
    }
    state.config_loaded = true;
    state.config = load_config_or_default();
}

fn clean_command_name(name: &str, fallback: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn clean_aliases(aliases: &[String]) -> Vec<String> {
    aliases
        .iter()
        .map(|a| a.trim())
        .filter(|a| !a.is_empty())
        .map(str::to_owned)
        .collect()
}

fn matches_command(input: &str, primary: &str, aliases: &[String]) -> bool {
    input.eq_ignore_ascii_case(primary)
        || aliases.iter().any(|a| input.eq_ignore_ascii_case(a))
}

pub struct ProxyCorePlugin;

impl Plugin for ProxyCorePlugin {
    fn manifest() -> Manifest {
        // Sweep activates HostGuard during `sweep_init`, so `config()` is callable here;
        // fall back cleanly to defaults if unavailable.
        let cfg = load_config_or_default();
        with_state(|state| {
            state.config = cfg.clone();
            state.config_loaded = true;
        });

        let lobby_name = clean_command_name(&cfg.lobby.command_name, "lobby");
        let lobby_aliases = clean_aliases(&cfg.lobby.command_aliases);

        let msg_name = clean_command_name(&cfg.msg.command_name, "msg");
        let msg_aliases = clean_aliases(&cfg.msg.command_aliases);

        let reply_name = clean_command_name(&cfg.msg.reply_command_name, "reply");
        let reply_aliases = clean_aliases(&cfg.msg.reply_command_aliases);

        // Intentionally omit `.permission(...)` on the lobby manifest Command so Sweep
        // does not emit a "No permission" message; permission is checked silently in `on_event`.
        Manifest::new(PLUGIN_NAME, PLUGIN_VERSION)
            .events([
                EventKind::Chat,
                EventKind::Command,
                EventKind::TabComplete,
                EventKind::Disconnect,
            ])
            .command(
                Command::new(lobby_name)
                    .description("Send yourself to the lobby server")
                    .aliases(lobby_aliases),
            )
            .command(
                Command::new(msg_name)
                    .description("Send a private message to another player")
                    .aliases(msg_aliases),
            )
            .command(
                Command::new(reply_name)
                    .description("Reply to the last private message")
                    .aliases(reply_aliases),
            )
    }

    fn on_event(event: Event) -> Option<Response> {
        match event {
            Event::Chat { player, message } => on_chat(&player, &message),
            Event::Command {
                player,
                command,
                args,
            } => on_command(player.as_ref(), &command, &args),
            Event::TabComplete {
                player,
                command,
                args,
            } => on_tab_complete(&player, &command, &args),
            Event::Disconnect { player } => {
                on_disconnect(&player.uuid);
                None
            }
            _ => None,
        }
    }
}

sweep_pdk::plugin!(ProxyCorePlugin);

fn on_disconnect(uuid: &str) {
    with_state(|state| {
        state.last_reply.remove(uuid);
    });
}

fn on_chat(player: &Player, message: &str) -> Option<Response> {
    let now = sweep_pdk::time_ms().unwrap_or(0);

    let cfg = with_state(|state| {
        ensure_config(state);
        state.config.clone()
    });

    if !cfg.chat.enabled {
        return None;
    }

    // Cooldown check
    if cfg.chat.delay_seconds > 0 {
        let bypassed = cfg.chat.delay_bypass_permissions.iter().any(|perm| {
            !perm.is_empty() && sweep_pdk::has_permission(&player.uuid, perm).unwrap_or(false)
        });

        if !bypassed {
            let delay_ms = cfg.chat.delay_seconds.saturating_mul(1000);
            let remaining_secs = with_state(|state| {
                if let Some(&last_ms) = state.last_chat_ms.get(&player.uuid)
                    && now >= last_ms
                {
                    let elapsed = now - last_ms;
                    if elapsed < delay_ms {
                        return Some((delay_ms - elapsed).div_ceil(1000));
                    }
                }
                state.last_chat_ms.insert(player.uuid.clone(), now);
                None
            });

            if let Some(remaining) = remaining_secs {
                if cfg.chat.debug_cancellations {
                    sweep_pdk::log(
                        LogLevel::Info,
                        &format!(
                            "[proxycore] Cancelled chat from {} ({}s remaining): {}",
                            player.name, remaining, message
                        ),
                    );
                }
                if !cfg.chat.delay_message.is_empty() {
                    let comp = render_template(
                        &cfg.chat.delay_message,
                        &Placeholders {
                            player: &player.name,
                            message: None,
                            server: player.server.as_deref().unwrap_or(""),
                            delay: Some(remaining),
                        },
                        None,
                    );
                    let _ = sweep_pdk::message_component(&player.uuid, &comp);
                }
                return Some(Response::cancel_chat());
            }
        }
    }

    let comp = render_template(
        &cfg.chat.format,
        &Placeholders {
            player: &player.name,
            message: Some(message),
            server: player.server.as_deref().unwrap_or(""),
            delay: None,
        },
        Some(&cfg.chat.links),
    );
    if let Err(err) = sweep_pdk::broadcast_component(&comp) {
        sweep_pdk::warn!("failed to broadcast chat component: {err}");
    }

    Some(Response::cancel_chat())
}

fn on_command(player: Option<&Player>, command: &str, args: &[String]) -> Option<Response> {
    let cfg = with_state(|state| {
        ensure_config(state);
        state.config.clone()
    });

    let lobby_name = clean_command_name(&cfg.lobby.command_name, "lobby");
    if matches_command(command, &lobby_name, &cfg.lobby.command_aliases) {
        if let Some(p) = player {
            cmd_lobby(p, &cfg);
        }
        return None;
    }

    let msg_name = clean_command_name(&cfg.msg.command_name, "msg");
    if matches_command(command, &msg_name, &cfg.msg.command_aliases) {
        if let Some(p) = player {
            cmd_msg(p, args, &cfg);
        }
        return None;
    }

    let reply_name = clean_command_name(&cfg.msg.reply_command_name, "reply");
    if matches_command(command, &reply_name, &cfg.msg.reply_command_aliases) {
        if let Some(p) = player {
            cmd_reply(p, args, &cfg);
        }
        return None;
    }

    None
}

/// Strictly silent `/lobby` command: no output on success, already on target,
/// missing/offline server, or missing permission.
fn cmd_lobby(player: &Player, cfg: &Config) {
    if !cfg.lobby.permission.is_empty()
        && !sweep_pdk::has_permission(&player.uuid, &cfg.lobby.permission).unwrap_or(false)
    {
        return;
    }

    let target_name = cfg.lobby.target_server.trim();
    if target_name.is_empty() {
        return;
    }

    if player
        .server
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case(target_name))
    {
        return;
    }

    let Ok(servers) = sweep_pdk::servers() else {
        return;
    };

    let Some(target) = servers
        .into_iter()
        .find(|s| s.name.eq_ignore_ascii_case(target_name) && s.online == Some(true))
    else {
        return;
    };

    let _ = sweep_pdk::send(&player.uuid, &target.name);
}

fn cmd_msg(sender: &Player, args: &[String], cfg: &Config) {
    if args.len() < 2 {
        return;
    }

    let target_query = &args[0];
    let message = args[1..].join(" ");
    if message.trim().is_empty() {
        return;
    }

    let Ok(Some(target)) = sweep_pdk::player(target_query) else {
        return;
    };

    if target.uuid.eq_ignore_ascii_case(&sender.uuid) {
        return;
    }

    deliver_private_message(sender, &target, &message, cfg);
}

fn cmd_reply(sender: &Player, args: &[String], cfg: &Config) {
    if args.is_empty() {
        return;
    }

    let message = args.join(" ");
    if message.trim().is_empty() {
        return;
    }

    let partner_uuid = with_state(|state| state.last_reply.get(&sender.uuid).cloned());
    let Some(partner_uuid) = partner_uuid else {
        return;
    };

    let Ok(Some(target)) = sweep_pdk::player(&partner_uuid) else {
        return;
    };

    if target.uuid.eq_ignore_ascii_case(&sender.uuid) {
        return;
    }

    deliver_private_message(sender, &target, &message, cfg);
}

fn deliver_private_message(sender: &Player, target: &Player, message: &str, cfg: &Config) {
    with_state(|state| {
        state
            .last_reply
            .insert(sender.uuid.clone(), target.uuid.clone());
        state
            .last_reply
            .insert(target.uuid.clone(), sender.uuid.clone());
    });

    let sender_comp = render_template(
        &cfg.msg.format_sender,
        &Placeholders {
            player: &target.name,
            message: Some(message),
            server: target.server.as_deref().unwrap_or(""),
            delay: Some(cfg.chat.delay_seconds),
        },
        Some(&cfg.chat.links),
    );
    let receiver_comp = render_template(
        &cfg.msg.format_receiver,
        &Placeholders {
            player: &sender.name,
            message: Some(message),
            server: sender.server.as_deref().unwrap_or(""),
            delay: Some(cfg.chat.delay_seconds),
        },
        Some(&cfg.chat.links),
    );

    let _ = sweep_pdk::message_component(&sender.uuid, &sender_comp);
    let _ = sweep_pdk::message_component(&target.uuid, &receiver_comp);
}

fn on_tab_complete(player: &Player, command: &str, args: &[String]) -> Option<Response> {
    let cfg = with_state(|state| {
        ensure_config(state);
        state.config.clone()
    });

    let msg_name = clean_command_name(&cfg.msg.command_name, "msg");
    if matches_command(command, &msg_name, &cfg.msg.command_aliases) && args.len() <= 1 {
        let prefix = args
            .first()
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        let players = sweep_pdk::players().unwrap_or_default();
        let mut suggestions: Vec<String> = players
            .into_iter()
            .filter(|p| !p.uuid.eq_ignore_ascii_case(&player.uuid))
            .map(|p| p.name)
            .filter(|name| name.to_ascii_lowercase().starts_with(&prefix))
            .collect();
        suggestions.sort();
        return Some(Response::suggestions(suggestions));
    }

    None
}

#[cfg(test)]
mod tests;
