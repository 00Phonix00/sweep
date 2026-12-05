//! Chat formatting, word filter, anti-spam, mutes, and staff chat for Sweep (API 1.5).

mod config;
mod format;
mod mutes;
mod spam;

use std::sync::Mutex;

use sweep_pdk::{Command, Event, EventKind, Manifest, Player, Plugin, Response};

use crate::config::{ChatScope, Config, DEFAULT_CONFIG_TOML};
use crate::format::{filter_words, format_console_staff_line, format_player_line};
use crate::mutes::{MuteEntry, MuteStore, format_duration_ms, parse_mute_args};
use crate::spam::{SpamCheck, SpamTracker};

const PLUGIN_NAME: &str = "chat";
const PLUGIN_VERSION: &str = "0.1.0";

const MUTE_PERMISSION: &str = "chat.mute";
const STAFF_PERMISSION: &str = "chat.staff";
const ADMIN_PERMISSION: &str = "chat.admin";
const MUTES_DATA_KEY: &str = "mutes";

static STATE: Mutex<Option<PluginState>> = Mutex::new(None);

struct PluginState {
    initialized: bool,
    config: Config,
    mutes_loaded: bool,
    mutes: MuteStore,
    spam: SpamTracker,
}

impl PluginState {
    fn new() -> Self {
        Self {
            initialized: false,
            config: Config::default(),
            mutes_loaded: false,
            mutes: MuteStore::default(),
            spam: SpamTracker::new(),
        }
    }
}

struct ChatPlugin;

impl Plugin for ChatPlugin {
    fn manifest() -> Manifest {
        Manifest::new(PLUGIN_NAME, PLUGIN_VERSION)
            .events([
                EventKind::Chat,
                EventKind::Disconnect,
                EventKind::Command,
                EventKind::TabComplete,
            ])
            .command(
                Command::new("mute")
                    .description("Mute a player in chat")
                    .permission(MUTE_PERMISSION),
            )
            .command(
                Command::new("unmute")
                    .description("Unmute a player")
                    .permission(MUTE_PERMISSION),
            )
            .command(
                Command::new("mutes")
                    .description("List active chat mutes")
                    .permission(MUTE_PERMISSION),
            )
            .command(
                Command::new("sc")
                    .description("Send a message in staff chat")
                    .permission(STAFF_PERMISSION),
            )
            .command(
                Command::new("chat")
                    .description("Manage the chat plugin")
                    .permission(ADMIN_PERMISSION),
            )
    }

    fn on_event(event: Event) -> Option<Response> {
        match event {
            Event::Chat { player, message } => Some(on_chat(&player, &message)),
            Event::Disconnect { player } => {
                on_disconnect(&player.uuid);
                None
            }
            Event::Command {
                player,
                command,
                args,
            } => on_command(player.as_ref(), &command, &args),
            Event::TabComplete { command, args, .. } => on_tab_complete(&command, &args),
            _ => None,
        }
    }
}

sweep_pdk::plugin!(ChatPlugin);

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
            sweep_pdk::warn!("failed to load chat.toml, using default config: {err}");
            state.config = Config::default();
        }
    }
}

fn ensure_mutes(state: &mut PluginState) {
    if state.mutes_loaded {
        return;
    }
    state.mutes_loaded = true;
    match sweep_pdk::data_get::<MuteStore>(MUTES_DATA_KEY) {
        Ok(Some(store)) => state.mutes = store,
        Ok(None) => state.mutes = MuteStore::default(),
        Err(err) => {
            sweep_pdk::warn!("failed to read mutes from data store: {err}");
            state.mutes = MuteStore::default();
        }
    }
}

fn save_mutes(store: &MuteStore) {
    if let Err(err) = sweep_pdk::data_set(MUTES_DATA_KEY, store) {
        sweep_pdk::warn!("failed to save mutes: {err}");
    }
}

fn now_ms() -> u64 {
    match sweep_pdk::time_ms() {
        Ok(ts) => ts,
        Err(err) => {
            sweep_pdk::warn!("failed to read wall-clock time: {err}");
            0
        }
    }
}

fn on_disconnect(uuid: &str) {
    with_state(|state| {
        state.spam.remove(uuid);
    });
}

/// Lets a player use `&` color codes in chat.
const COLOR_PERMISSION: &str = "chat.color";

/// Makes every `&` literal for Sweep's color-code parser.
fn escape_codes(text: &str) -> String {
    text.replace('&', "&&")
}

fn on_chat(player: &Player, message: &str) -> Response {
    let now = now_ms();
    with_state(|state| {
        ensure_config(state);
        ensure_mutes(state);

        if state.mutes.prune_expired(now) {
            save_mutes(&state.mutes);
        }

        if let Some(mute) = state.mutes.find_active(&player.uuid, &player.name, now) {
            return Response::cancel_chat_with(mute.format_chat_block(&state.config.mutes, now));
        }

        if let SpamCheck::Block(reason) =
            state
                .spam
                .check(&state.config.spam, &player.uuid, message, now)
        {
            return Response::cancel_chat_with(reason);
        }

        let filtered = if state.config.filter.enabled {
            filter_words(message, &state.config.filter.words)
        } else {
            message.to_owned()
        };

        state.spam.record(&player.uuid, message, now);

        // Players type plain text: `&&` keeps their `&` literal so they cannot inject colors
        // (or fake rank tags) unless they have the color permission.
        let filtered = if sweep_pdk::has_permission(&player.uuid, COLOR_PERMISSION).unwrap_or(false)
        {
            filtered
        } else {
            escape_codes(&filtered)
        };

        let formatted = format_player_line(&state.config.format, player, &filtered);
        let send_result = match state.config.scope {
            ChatScope::Global => sweep_pdk::broadcast(&formatted).map(|_| ()),
            ChatScope::Server => match player.server.as_deref() {
                Some(server) => sweep_pdk::message_server(server, &formatted).map(|_| ()),
                None => sweep_pdk::broadcast(&formatted).map(|_| ()),
            },
        };
        if let Err(err) = send_result {
            sweep_pdk::warn!("failed to broadcast chat message: {err}");
        }

        Response::cancel_chat()
    })
}

fn on_command(player: Option<&Player>, command: &str, args: &[String]) -> Option<Response> {
    match command {
        "mute" => Some(cmd_mute(player, args)),
        "unmute" => Some(cmd_unmute(args)),
        "mutes" => Some(cmd_mutes()),
        "sc" => cmd_staff_chat(player, args),
        "chat" => Some(cmd_chat(args)),
        _ => None,
    }
}

fn cmd_mute(issuer: Option<&Player>, args: &[String]) -> Response {
    let parsed = match parse_mute_args(args) {
        Ok(p) => p,
        Err(msg) => return Response::reply(msg),
    };

    let now = now_ms();
    let online_target = sweep_pdk::player(&parsed.target).ok().flatten();

    with_state(|state| {
        ensure_config(state);
        ensure_mutes(state);
        state.mutes.prune_expired(now);

        let reason = parsed
            .reason
            .unwrap_or_else(|| state.config.mutes.default_reason.clone());
        let expires_at_ms = parsed
            .minutes
            .map(|mins| now.saturating_add(mins.saturating_mul(60_000)));
        let by = issuer
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "Console".to_owned());

        let (key, display_name, uuid) = match online_target {
            Some(ref p) => (p.uuid.clone(), p.name.clone(), Some(p.uuid.clone())),
            None => (
                parsed.target.to_ascii_lowercase(),
                parsed.target.clone(),
                None,
            ),
        };

        let entry = MuteEntry {
            name: display_name.clone(),
            uuid,
            expires_at_ms,
            reason: reason.clone(),
            by,
            created_at_ms: now,
        };
        let notice = entry.format_chat_block(&state.config.mutes, now);
        state.mutes.upsert(key, entry);
        save_mutes(&state.mutes);

        if let Some(ref p) = online_target {
            let _ = sweep_pdk::message(&p.uuid, &notice);
        }

        let duration_label = match parsed.minutes {
            Some(mins) => format!(" for {mins}m"),
            None => " permanently".to_owned(),
        };
        Response::reply(format!(
            "&aMuted &f{display_name}&a{duration_label} &7({reason})."
        ))
    })
}

fn cmd_unmute(args: &[String]) -> Response {
    if args.len() != 1 {
        return Response::reply("&eUsage: &f/unmute <player>");
    }
    let target = &args[0];
    let now = now_ms();

    with_state(|state| {
        ensure_mutes(state);
        let pruned = state.mutes.prune_expired(now);
        let removed = state.mutes.remove_target(target);
        if pruned || removed.is_some() {
            save_mutes(&state.mutes);
        }
        match removed {
            Some(entry) => {
                if let Some(ref uuid) = entry.uuid {
                    let _ = sweep_pdk::message(uuid, "&aYou have been unmuted.");
                }
                Response::reply(format!("&aUnmuted &f{}&a.", entry.name))
            }
            None => Response::reply(format!("&c{} is not currently muted.", target)),
        }
    })
}

fn cmd_mutes() -> Response {
    let now = now_ms();
    with_state(|state| {
        ensure_mutes(state);
        if state.mutes.prune_expired(now) {
            save_mutes(&state.mutes);
        }
        if state.mutes.entries.is_empty() {
            return Response::reply("&7There are no active mutes.");
        }
        let mut lines = vec![format!("&eActive mutes ({}):", state.mutes.entries.len())];
        for entry in state.mutes.entries.values() {
            let remaining = match entry.expires_at_ms {
                Some(exp) if exp > now => format_duration_ms(exp - now),
                _ => "permanent".to_owned(),
            };
            lines.push(format!(
                "&7- &f{} &8({remaining}) &7- &f{} &8[by {}]",
                entry.name, entry.reason, entry.by
            ));
        }
        Response::reply(lines.join("\n"))
    })
}

fn cmd_staff_chat(player: Option<&Player>, args: &[String]) -> Option<Response> {
    if args.is_empty() {
        return Some(Response::reply("&eUsage: &f/sc <message>"));
    }
    let message = args.join(" ");
    let line = with_state(|state| {
        ensure_config(state);
        match player {
            Some(p) => format_player_line(&state.config.staff.format, p, &message),
            None => format_console_staff_line(&state.config.staff.format, &message),
        }
    });

    if let Err(err) = sweep_pdk::message_permission(STAFF_PERMISSION, &line) {
        sweep_pdk::warn!("failed to send staff chat message: {err}");
        return Some(Response::reply(format!(
            "&cFailed to send staff chat: {err}"
        )));
    }

    if player.is_none() {
        Some(Response::reply(line))
    } else {
        None
    }
}

fn cmd_chat(args: &[String]) -> Response {
    if args.len() == 1 && args[0].eq_ignore_ascii_case("reload") {
        return with_state(reload_config);
    }
    Response::reply("&eUsage: &f/chat reload")
}

fn reload_config(state: &mut PluginState) -> Response {
    match sweep_pdk::config::<Config>(DEFAULT_CONFIG_TOML) {
        Ok(cfg) => {
            state.config = cfg;
            state.initialized = true;
            let scope = match state.config.scope {
                ChatScope::Global => "global",
                ChatScope::Server => "server",
            };
            Response::reply(format!(
                "&aReloaded chat config &7(scope: {scope}, filter words: {}, cooldown: {}ms).",
                state.config.filter.words.len(),
                state.config.spam.cooldown_ms
            ))
        }
        Err(err) => {
            sweep_pdk::warn!("failed to reload chat.toml, keeping previous config: {err}");
            Response::reply(format!(
                "&cFailed to reload chat.toml: {err}. Keeping previous config."
            ))
        }
    }
}

fn on_tab_complete(command: &str, args: &[String]) -> Option<Response> {
    match command {
        "mute" if args.len() <= 1 => {
            let prefix = args
                .first()
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            let players = sweep_pdk::players().unwrap_or_default();
            let suggestions: Vec<String> = players
                .into_iter()
                .map(|p| p.name)
                .filter(|name| name.to_ascii_lowercase().starts_with(&prefix))
                .collect();
            Some(Response::suggestions(suggestions))
        }
        "unmute" if args.len() <= 1 => {
            let prefix = args
                .first()
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            let now = now_ms();
            let suggestions = with_state(|state| {
                ensure_mutes(state);
                state.mutes.prune_expired(now);
                state
                    .mutes
                    .entries
                    .values()
                    .map(|e| e.name.clone())
                    .filter(|name| name.to_ascii_lowercase().starts_with(&prefix))
                    .collect::<Vec<_>>()
            });
            Some(Response::suggestions(suggestions))
        }
        "chat" => {
            let suggestions = match args {
                [] => vec!["reload".to_owned()],
                [partial] if "reload".starts_with(&partial.to_ascii_lowercase()) => {
                    vec!["reload".to_owned()]
                }
                _ => Vec::new(),
            };
            Some(Response::suggestions(suggestions))
        }
        _ => None,
    }
}

#[cfg(test)]
mod escape_tests {
    use super::escape_codes;

    #[test]
    fn escapes_every_ampersand() {
        assert_eq!(escape_codes("&c[Admin] a & b"), "&&c[Admin] a && b");
    }
}
