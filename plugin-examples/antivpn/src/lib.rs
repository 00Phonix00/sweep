//! Anti-VPN and anti-proxy plugin for Sweep using plugin API 1.3 (see README.md).

mod cache;
mod config;
mod ip;
mod provider;

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sweep_pdk::{Command, Event, EventKind, HttpRequest, Manifest, Player, Plugin, Response};

use crate::cache::{CacheIndex, CachedEntry};
use crate::config::{Config, DEFAULT_CONFIG_TOML};
use crate::ip::{is_ignored_ip, matches_ip_list, matches_player_list, parse_cidr, parse_ip};
use crate::provider::{
    Decision, LookupResult, ProviderErrorKind, build_lookup_url, evaluate_decision,
    parse_lookup_response,
};

const PLUGIN_NAME: &str = "antivpn";
const PLUGIN_VERSION: &str = "0.1.0";

const ADMIN_PERMISSION: &str = "antivpn.admin";
const BYPASS_PERMISSION: &str = "antivpn.bypass";
const ALERTS_PERMISSION: &str = "antivpn.alerts";

const DATA_CACHE_INDEX: &str = "cache_index";
const DATA_WHITELIST: &str = "whitelist";
const COMMAND_HTTP_TIMEOUT_MS: u64 = 5000;

static STATE: Mutex<Option<PluginState>> = Mutex::new(None);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct DynamicWhitelist {
    players: Vec<String>,
    ips: Vec<String>,
}

#[derive(Clone, Debug)]
enum PendingRequest {
    Login {
        uuid: String,
        name: String,
        ip: String,
    },
    CommandCheck {
        issuer_uuid: Option<String>,
        target_label: String,
        ip: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum WarnKind {
    ConfigLoad,
    DataRead,
    DataWrite,
    InvalidIp,
    HttpStart,
    LoginDecision,
    Provider(ProviderErrorKind),
}

struct PluginState {
    initialized: bool,
    config: Config,
    whitelist: DynamicWhitelist,
    cache_index: CacheIndex,
    pending: HashMap<u64, PendingRequest>,
    warned: HashSet<WarnKind>,
    checked: u64,
    blocked: u64,
}

impl PluginState {
    fn new() -> Self {
        Self {
            initialized: false,
            config: Config::default(),
            whitelist: DynamicWhitelist::default(),
            cache_index: CacheIndex::default(),
            pending: HashMap::new(),
            warned: HashSet::new(),
            checked: 0,
            blocked: 0,
        }
    }
}

struct AntiVpnPlugin;

impl Plugin for AntiVpnPlugin {
    fn manifest() -> Manifest {
        Manifest::new(PLUGIN_NAME, PLUGIN_VERSION)
            .events([
                EventKind::Login,
                EventKind::HttpResponse,
                EventKind::Command,
                EventKind::TabComplete,
            ])
            .command(
                Command::new("antivpn")
                    .description("Check IPs, manage whitelist, and inspect anti-VPN stats")
                    .permission(ADMIN_PERMISSION),
            )
            .http(["proxycheck.io", "ip-api.com"])
    }

    fn on_event(event: Event) -> Option<Response> {
        match event {
            Event::Login { player } => on_login(player),
            Event::HttpResponse {
                id,
                status,
                body,
                error,
            } => {
                on_http_response(id, status, &body, error.as_deref());
                None
            }
            Event::Command {
                player,
                command,
                args,
            } if command == "antivpn" => Some(on_command(player.as_ref(), &args)),
            Event::TabComplete { command, args, .. } if command == "antivpn" => {
                Some(on_tab_complete(&args))
            }
            _ => None,
        }
    }
}

sweep_pdk::plugin!(AntiVpnPlugin);

fn with_state<R>(f: impl FnOnce(&mut PluginState) -> R) -> R {
    let mut guard = match STATE.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    let state = guard.get_or_insert_with(PluginState::new);
    f(state)
}

fn warn_once(state: &mut PluginState, kind: WarnKind, msg: &str) {
    if state.warned.insert(kind) {
        sweep_pdk::warn!("{msg}");
    }
}

fn ensure_initialized(state: &mut PluginState) {
    if state.initialized {
        return;
    }
    state.initialized = true;

    match sweep_pdk::config::<Config>(DEFAULT_CONFIG_TOML) {
        Ok(cfg) => state.config = cfg,
        Err(err) => {
            warn_once(
                state,
                WarnKind::ConfigLoad,
                &format!("failed to load antivpn.toml, using default config: {err}"),
            );
            state.config = Config::default();
        }
    }

    match sweep_pdk::data_get::<DynamicWhitelist>(DATA_WHITELIST) {
        Ok(Some(wl)) => state.whitelist = wl,
        Ok(None) => {}
        Err(err) => {
            warn_once(
                state,
                WarnKind::DataRead,
                &format!("failed to read persisted whitelist: {err}"),
            );
        }
    }

    match sweep_pdk::data_get::<CacheIndex>(DATA_CACHE_INDEX) {
        Ok(Some(idx)) => state.cache_index = idx,
        Ok(None) => {}
        Err(err) => {
            warn_once(
                state,
                WarnKind::DataRead,
                &format!("failed to read cache index: {err}"),
            );
        }
    }
}

fn cache_key(ip: &str) -> String {
    format!("cache:{ip}")
}

fn load_cached_lookup(state: &mut PluginState, ip: &str) -> Option<LookupResult> {
    if state.config.cache_hours == 0 || state.config.cache_max == 0 {
        return None;
    }
    if !state.cache_index.contains(ip) {
        return None;
    }
    let entry = match sweep_pdk::data_get::<CachedEntry>(&cache_key(ip)) {
        Ok(Some(entry)) => entry,
        Ok(None) => {
            state.cache_index.remove(ip);
            return None;
        }
        Err(err) => {
            warn_once(
                state,
                WarnKind::DataRead,
                &format!("failed to read cache entry: {err}"),
            );
            return None;
        }
    };

    let now_ms = sweep_pdk::time_ms().unwrap_or(entry.checked_at_ms);
    if entry.is_fresh(now_ms, state.config.cache_hours) {
        Some(entry.to_lookup())
    } else {
        None
    }
}

fn store_cached_lookup(state: &mut PluginState, ip: &str, result: &LookupResult) {
    if state.config.cache_hours == 0 || state.config.cache_max == 0 {
        return;
    }

    let now_ms = sweep_pdk::time_ms().unwrap_or(0);
    let entry = CachedEntry::from_lookup(result, now_ms);
    if let Err(err) = sweep_pdk::data_set(&cache_key(ip), &entry) {
        warn_once(
            state,
            WarnKind::DataWrite,
            &format!("failed to write cache entry: {err}"),
        );
        return;
    }

    let evicted = state.cache_index.record_insert(ip, state.config.cache_max);
    for old_ip in evicted {
        if let Err(err) = sweep_pdk::data_delete(&cache_key(&old_ip)) {
            warn_once(
                state,
                WarnKind::DataWrite,
                &format!("failed to delete evicted cache entry: {err}"),
            );
            break;
        }
    }

    if let Err(err) = sweep_pdk::data_set(DATA_CACHE_INDEX, &state.cache_index) {
        warn_once(
            state,
            WarnKind::DataWrite,
            &format!("failed to write cache index: {err}"),
        );
    }
}

fn is_whitelisted(state: &PluginState, name: &str, uuid: &str, ip: IpAddr) -> bool {
    if matches_player_list(name, uuid, &state.config.whitelist.players)
        || matches_player_list(name, uuid, &state.whitelist.players)
        || matches_ip_list(ip, &state.config.whitelist.ips)
        || matches_ip_list(ip, &state.whitelist.ips)
    {
        return true;
    }
    sweep_pdk::has_permission(uuid, BYPASS_PERMISSION).unwrap_or(false)
}

fn send_block_alerts(enabled: bool, player_name: &str, ip: &str, reason: &str) {
    if !enabled {
        return;
    }
    let Ok(online) = sweep_pdk::players() else {
        return;
    };
    let text = format!("&8[&cAntiVPN&8] &e{player_name} &7({ip}) was blocked: &c{reason}");
    for recipient in online {
        if sweep_pdk::has_permission(&recipient.uuid, ALERTS_PERMISSION).unwrap_or(false) {
            let _ = sweep_pdk::message(&recipient.uuid, &text);
        }
    }
}

fn on_login(player: Player) -> Option<Response> {
    with_state(|state| {
        ensure_initialized(state);

        let Some(ip) = parse_ip(&player.ip) else {
            warn_once(
                state,
                WarnKind::InvalidIp,
                &format!("could not parse player IP '{}' (failing open)", player.ip),
            );
            return None;
        };

        if is_ignored_ip(ip) || is_whitelisted(state, &player.name, &player.uuid, ip) {
            return None;
        }

        let ip_str = ip.to_string();
        if let Some(cached) = load_cached_lookup(state, &ip_str) {
            state.checked += 1;
            return match evaluate_decision(&state.config, &cached) {
                Decision::Allow => None,
                Decision::Block {
                    kick_message,
                    reason,
                } => {
                    state.blocked += 1;
                    send_block_alerts(state.config.alerts, &player.name, &ip_str, &reason);
                    Some(Response::deny(kick_message))
                }
            };
        }

        let url = build_lookup_url(state.config.provider, &ip_str, &state.config.api_key);
        let req = HttpRequest::get(url).timeout_ms(state.config.login_http_timeout_ms());
        match sweep_pdk::http(&req) {
            Ok(id) => {
                state.pending.insert(
                    id,
                    PendingRequest::Login {
                        uuid: player.uuid,
                        name: player.name,
                        ip: ip_str,
                    },
                );
                Some(Response::hold(state.config.clamped_hold_ms()))
            }
            Err(err) => {
                warn_once(
                    state,
                    WarnKind::HttpStart,
                    &format!(
                        "failed to start {} lookup (failing open): {err}",
                        state.config.provider.as_str()
                    ),
                );
                None
            }
        }
    })
}

fn on_http_response(id: u64, status: u16, body: &str, error: Option<&str>) {
    with_state(|state| {
        let Some(pending) = state.pending.remove(&id) else {
            return;
        };

        match pending {
            PendingRequest::Login { uuid, name, ip } => {
                match parse_lookup_response(state.config.provider, &ip, status, body, error) {
                    Ok(lookup) => {
                        store_cached_lookup(state, &ip, &lookup);
                        state.checked += 1;
                        match evaluate_decision(&state.config, &lookup) {
                            Decision::Allow => {
                                finish_login_decision(state, &uuid, None);
                            }
                            Decision::Block {
                                kick_message,
                                reason,
                            } => {
                                state.blocked += 1;
                                send_block_alerts(state.config.alerts, &name, &ip, &reason);
                                finish_login_decision(state, &uuid, Some(&kick_message));
                            }
                        }
                    }
                    Err(err) => {
                        warn_once(
                            state,
                            WarnKind::Provider(err.kind),
                            &format!("{} (failing open)", err.message),
                        );
                        finish_login_decision(state, &uuid, None);
                    }
                }
            }
            PendingRequest::CommandCheck {
                issuer_uuid,
                target_label,
                ip,
            } => match parse_lookup_response(state.config.provider, &ip, status, body, error) {
                Ok(lookup) => {
                    store_cached_lookup(state, &ip, &lookup);
                    let decision = evaluate_decision(&state.config, &lookup);
                    let summary =
                        format_check_summary(&target_label, &ip, &lookup, &decision, false);
                    deliver_async_reply(issuer_uuid.as_deref(), &summary);
                }
                Err(err) => {
                    warn_once(state, WarnKind::Provider(err.kind), &err.message);
                    deliver_async_reply(
                        issuer_uuid.as_deref(),
                        &format!(
                            "&cLookup failed for &f{target_label} &7({ip}): &c{}",
                            err.message
                        ),
                    );
                }
            },
        }
    });
}

fn finish_login_decision(state: &mut PluginState, uuid: &str, deny: Option<&str>) {
    if let Err(err) = sweep_pdk::login_decision(uuid, deny) {
        warn_once(
            state,
            WarnKind::LoginDecision,
            &format!("login_decision failed: {err}"),
        );
    }
}

fn deliver_async_reply(issuer_uuid: Option<&str>, text: &str) {
    match issuer_uuid {
        Some(uuid) => {
            let _ = sweep_pdk::message(uuid, text);
        }
        None => sweep_pdk::log_info(&strip_mc_colors(text)),
    }
}

fn strip_mc_colors(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '&'
            && let Some(&next) = chars.peek()
            && matches!(
                next,
                '0'..='9' | 'a'..='f' | 'A'..='F' | 'k'..='o' | 'K'..='O' | 'r' | 'R'
            )
        {
            chars.next();
            continue;
        }
        out.push(ch);
    }
    out
}

fn format_check_summary(
    label: &str,
    ip: &str,
    result: &LookupResult,
    decision: &Decision,
    cached: bool,
) -> String {
    let country = result.country.as_deref().unwrap_or("?");
    let kind = result.kind_label.as_deref().unwrap_or("Clean");
    let source = if cached { " &7(cached)" } else { "" };
    let verdict = match decision {
        Decision::Allow => "&aALLOWED".to_owned(),
        Decision::Block { reason, .. } => format!("&cBLOCKED ({reason})"),
    };
    format!(
        "&8[&bAntiVPN&8] &f{label} &7({ip}){source}: {verdict} &8| &7vpn=&f{} &7hosting=&f{} &7country=&f{country} &7type=&f{kind}",
        result.is_vpn, result.is_hosting
    )
}

fn on_command(issuer: Option<&Player>, args: &[String]) -> Response {
    with_state(|state| {
        ensure_initialized(state);

        let Some(sub) = args.first().map(|s| s.to_ascii_lowercase()) else {
            return usage_response();
        };

        match sub.as_str() {
            "check" if args.len() == 2 => handle_check_command(state, issuer, &args[1]),
            "whitelist" if args.len() == 3 => handle_whitelist_command(state, &args[1], &args[2]),
            "reload" if args.len() == 1 => handle_reload_command(state),
            "stats" if args.len() == 1 => handle_stats_command(state),
            _ => usage_response(),
        }
    })
}

fn usage_response() -> Response {
    Response::reply(
        "&eUsage: &f/antivpn check <ip|player> &7| &f/antivpn whitelist add|remove <player|ip> &7| &f/antivpn reload &7| &f/antivpn stats",
    )
}

fn handle_check_command(
    state: &mut PluginState,
    issuer: Option<&Player>,
    target: &str,
) -> Response {
    let (ip, label) = if let Some(ip) = parse_ip(target) {
        (ip, ip.to_string())
    } else {
        match sweep_pdk::player(target) {
            Ok(Some(player)) => {
                let Some(ip) = parse_ip(&player.ip) else {
                    return Response::reply(format!(
                        "&cPlayer &f{} &chas an invalid IP address: {}",
                        player.name, player.ip
                    ));
                };
                (ip, player.name)
            }
            Ok(None) => {
                return Response::reply(format!(
                    "&cNo online player or valid IP matches '{target}'."
                ));
            }
            Err(err) => {
                return Response::reply(format!("&cFailed to look up player '{target}': {err}"));
            }
        }
    };

    let ip_str = ip.to_string();
    if is_ignored_ip(ip) {
        return Response::reply(format!(
            "&8[&bAntiVPN&8] &f{label} &7({ip_str}): &aALLOWED &7(local/private range)"
        ));
    }

    if let Some(cached) = load_cached_lookup(state, &ip_str) {
        let decision = evaluate_decision(&state.config, &cached);
        return Response::reply(format_check_summary(
            &label, &ip_str, &cached, &decision, true,
        ));
    }

    let url = build_lookup_url(state.config.provider, &ip_str, &state.config.api_key);
    let req = HttpRequest::get(url).timeout_ms(COMMAND_HTTP_TIMEOUT_MS);
    match sweep_pdk::http(&req) {
        Ok(id) => {
            state.pending.insert(
                id,
                PendingRequest::CommandCheck {
                    issuer_uuid: issuer.map(|p| p.uuid.clone()),
                    target_label: label.clone(),
                    ip: ip_str,
                },
            );
            Response::reply(format!(
                "&7Checking &f{label}&7 via {}...",
                state.config.provider.as_str()
            ))
        }
        Err(err) => Response::reply(format!("&cFailed to start lookup: {err}")),
    }
}

fn handle_whitelist_command(state: &mut PluginState, action: &str, raw_entry: &str) -> Response {
    let entry = raw_entry.trim();
    if entry.is_empty() {
        return usage_response();
    }

    let looks_like_ip = entry.contains('.') || entry.contains(':') || entry.contains('/');
    if looks_like_ip && parse_cidr(entry).is_none() {
        return Response::reply(format!("&cInvalid IP or CIDR entry: '{entry}'."));
    }

    if action.eq_ignore_ascii_case("add") {
        let list = if looks_like_ip {
            &mut state.whitelist.ips
        } else {
            &mut state.whitelist.players
        };
        if list
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(entry))
        {
            return Response::reply(format!("&e'{entry}' is already in the dynamic whitelist."));
        }
        list.push(entry.to_owned());
        if let Err(err) = sweep_pdk::data_set(DATA_WHITELIST, &state.whitelist) {
            return Response::reply(format!("&cFailed to save whitelist: {err}"));
        }
        let kind = if looks_like_ip { "IP/CIDR" } else { "player" };
        return Response::reply(format!("&aAdded {kind} &f{entry} &ato the whitelist."));
    }

    if action.eq_ignore_ascii_case("remove") {
        let removed = if looks_like_ip {
            remove_case_insensitive(&mut state.whitelist.ips, entry)
        } else {
            remove_case_insensitive(&mut state.whitelist.players, entry)
        };
        if !removed {
            let in_static = if looks_like_ip {
                state
                    .config
                    .whitelist
                    .ips
                    .iter()
                    .any(|e| e.eq_ignore_ascii_case(entry))
            } else {
                state
                    .config
                    .whitelist
                    .players
                    .iter()
                    .any(|e| e.eq_ignore_ascii_case(entry))
            };
            if in_static {
                return Response::reply(format!(
                    "&e'{entry}' is configured statically in plugins/antivpn.toml; edit that file and run /antivpn reload."
                ));
            }
            return Response::reply(format!("&e'{entry}' was not found in the whitelist."));
        }
        if let Err(err) = sweep_pdk::data_set(DATA_WHITELIST, &state.whitelist) {
            return Response::reply(format!("&cFailed to save whitelist: {err}"));
        }
        return Response::reply(format!("&aRemoved &f{entry} &afrom the whitelist."));
    }

    usage_response()
}

fn remove_case_insensitive(list: &mut Vec<String>, target: &str) -> bool {
    let before = list.len();
    list.retain(|item| !item.eq_ignore_ascii_case(target));
    list.len() != before
}

fn handle_reload_command(state: &mut PluginState) -> Response {
    match sweep_pdk::config::<Config>(DEFAULT_CONFIG_TOML) {
        Ok(cfg) => {
            state.config = cfg;
            state.warned.clear();
            Response::reply(format!(
                "&aReloaded antivpn config &7(provider: {}, hold: {}ms, cache: {}h / max {}).",
                state.config.provider.as_str(),
                state.config.clamped_hold_ms(),
                state.config.cache_hours,
                state.config.cache_max
            ))
        }
        Err(err) => {
            sweep_pdk::warn!("failed to reload antivpn.toml, keeping previous config: {err}");
            Response::reply(format!(
                "&cFailed to reload antivpn.toml: {err}. Keeping previous config."
            ))
        }
    }
}

fn handle_stats_command(state: &PluginState) -> Response {
    Response::reply(format!(
        "&8[&bAntiVPN&8] &7Checked: &f{} &8| &7Blocked: &c{} &8| &7Cache: &f{}/{} &8| &7Whitelist: &f{} &8| &7Provider: &f{}",
        state.checked,
        state.blocked,
        state.cache_index.len(),
        state.config.cache_max,
        state.whitelist.players.len() + state.whitelist.ips.len(),
        state.config.provider.as_str()
    ))
}

fn on_tab_complete(args: &[String]) -> Response {
    let suggestions = with_state(|state| {
        ensure_initialized(state);

        match args {
            [] => vec![
                "check".to_owned(),
                "whitelist".to_owned(),
                "reload".to_owned(),
                "stats".to_owned(),
            ],
            [partial] => filter_prefix(
                ["check", "whitelist", "reload", "stats"]
                    .into_iter()
                    .map(str::to_owned),
                partial,
            ),
            [sub, partial] if sub.eq_ignore_ascii_case("whitelist") => {
                filter_prefix(["add", "remove"].into_iter().map(str::to_owned), partial)
            }
            [sub, partial] if sub.eq_ignore_ascii_case("check") => {
                filter_prefix(online_player_names().into_iter(), partial)
            }
            [sub, action, partial]
                if sub.eq_ignore_ascii_case("whitelist") && action.eq_ignore_ascii_case("add") =>
            {
                filter_prefix(online_player_names().into_iter(), partial)
            }
            [sub, action, partial]
                if sub.eq_ignore_ascii_case("whitelist")
                    && action.eq_ignore_ascii_case("remove") =>
            {
                let entries = state
                    .whitelist
                    .players
                    .iter()
                    .chain(state.whitelist.ips.iter())
                    .cloned();
                filter_prefix(entries, partial)
            }
            _ => Vec::new(),
        }
    });
    Response::suggestions(suggestions)
}

fn online_player_names() -> Vec<String> {
    sweep_pdk::players()
        .map(|players| players.into_iter().map(|p| p.name).collect())
        .unwrap_or_default()
}

fn filter_prefix(items: impl Iterator<Item = String>, prefix: &str) -> Vec<String> {
    let needle = prefix.to_ascii_lowercase();
    items
        .filter(|item| item.to_ascii_lowercase().starts_with(&needle))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_mc_colors_removes_valid_codes_only() {
        assert_eq!(
            strip_mc_colors("&8[&bAntiVPN&8] &aALLOWED &7(&zoo)"),
            "[AntiVPN] ALLOWED (&zoo)"
        );
        assert_eq!(strip_mc_colors("plain & text &"), "plain & text &");
    }

    #[test]
    fn format_check_summary_includes_fields() {
        let lookup = LookupResult {
            is_vpn: true,
            is_hosting: false,
            country: Some("NL".to_owned()),
            kind_label: Some("VPN".to_owned()),
        };
        let summary = format_check_summary(
            "Notch",
            "203.0.113.7",
            &lookup,
            &Decision::Block {
                kick_message: "&cBlocked".to_owned(),
                reason: "VPN".to_owned(),
            },
            true,
        );
        assert!(summary.contains("Notch"));
        assert!(summary.contains("203.0.113.7"));
        assert!(summary.contains("(cached)"));
        assert!(summary.contains("BLOCKED (VPN)"));
        assert!(summary.contains("country=&fNL"));
    }
}
