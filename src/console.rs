//! Interactive operator console on stdin, plus graceful shutdown.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};

use crate::admin;
use crate::messages;
use crate::ping;
use crate::plugins::Event;
use crate::session::{Control, Feature, Proxy};

pub enum Outcome {
    Lines(Vec<String>),
    Stop,
    Restart,
}

/// Runs one console command line. Pure enough to unit test (no stdin).
pub async fn execute(proxy: &Proxy, line: &str) -> Outcome {
    let line = line.trim();
    if line.is_empty() {
        return Outcome::Lines(Vec::new());
    }
    let (cmd_raw, rest) = match line.split_once(char::is_whitespace) {
        Some((c, r)) => (c, r.trim_start()),
        None => (line, ""),
    };
    match cmd_raw.to_ascii_lowercase().as_str() {
        "help" => Outcome::Lines(vec![
            "help                        show this message".into(),
            "list                        list online players".into(),
            "servers                     show backend servers and their status".into(),
            "send <player|all> <server>  move a player (or everyone) to a server".into(),
            "kick <player> [reason]      disconnect a player".into(),
            "alert <message>             broadcast a message to all players".into(),
            "perm <...>                  manage permissions and groups".into(),
            "ac <...>                    manage anti-cheat (info, top, reset, exempt, checks)"
                .into(),
            "vanish <player|list>        toggle player vanish or list vanished players".into(),
            "feature <enable|disable|status> [anticheat|vanish|plugins|limbo]  toggle subsystems at runtime"
                .into(),
            "plugin <...>                list, load, reload, or unload plugins".into(),
            "plugins                     list loaded plugins".into(),
            "report                      write a sanitized diagnostic report bundle".into(),
            "reload                      reload sweep.toml".into(),
            "restart                     restart the proxy without dropping clients (Unix)".into(),
            "stop                        shut down the proxy".into(),
        ]),
        "list" => Outcome::Lines(cmd_list(proxy)),
        "servers" => Outcome::Lines(cmd_servers(proxy)),
        "send" => Outcome::Lines(cmd_send(proxy, rest)),
        "kick" => Outcome::Lines(cmd_kick(proxy, rest)),
        "alert" => Outcome::Lines(cmd_alert(proxy, rest)),
        "perm" => {
            let args: Vec<&str> = rest.split_whitespace().collect();
            let lines = admin::perm_command(&proxy.perms, &args).await;
            proxy.bump_perm_epoch();
            proxy.mark_hud_dirty();
            Outcome::Lines(lines)
        }
        "ac" | "anticheat" => {
            let args: Vec<&str> = rest.split_whitespace().collect();
            Outcome::Lines(crate::anticheat::staff::ac_command(proxy, &args, None))
        }
        "vanish" | "v" => Outcome::Lines(cmd_vanish(proxy, rest)),
        "feature" => Outcome::Lines(cmd_feature(proxy, rest)),
        "plugin" => {
            let args: Vec<&str> = rest.split_whitespace().collect();
            Outcome::Lines(admin::plugin_command(proxy, &args).await)
        }
        "plugins" => Outcome::Lines(cmd_plugins(proxy)),
        "report" => Outcome::Lines(cmd_report(proxy, rest)),
        "reload" => Outcome::Lines(cmd_reload(proxy)),
        "restart" => {
            #[cfg(unix)]
            {
                Outcome::Restart
            }
            #[cfg(not(unix))]
            {
                Outcome::Lines(vec!["restart is only supported on Linux and macOS".into()])
            }
        }
        "stop" | "end" | "shutdown" => Outcome::Stop,
        _ => {
            if let Some(cmd) = proxy
                .plugins()
                .commands()
                .into_iter()
                .find(|c| c.matches(cmd_raw))
            {
                let args: Vec<String> = rest.split_whitespace().map(str::to_string).collect();
                let resp = proxy.plugins().dispatch(
                    &Event::Command {
                        player: None,
                        command: cmd.name,
                        args,
                    },
                    proxy,
                );
                let lines = match resp.reply {
                    Some(reply) => messages::strip_legacy(&reply)
                        .lines()
                        .map(str::to_string)
                        .collect(),
                    None => Vec::new(),
                };
                return Outcome::Lines(lines);
            }
            Outcome::Lines(vec![format!("unknown command {cmd_raw}, type help")])
        }
    }
}

pub fn cmd_list(proxy: &Proxy) -> Vec<String> {
    cmd_list_for(proxy, true)
}

pub fn cmd_list_for(proxy: &Proxy, include_vanished: bool) -> Vec<String> {
    let players = if include_vanished {
        proxy.player_list()
    } else {
        proxy.visible_player_list()
    };
    let mut lines = vec![format!("{} player(s) online", players.len())];
    let mut by_server: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, server) in players {
        let key = if server.is_empty() {
            "(connecting)".to_string()
        } else {
            server
        };
        by_server.entry(key).or_default().push(name);
    }
    for (server, names) in by_server {
        lines.push(format!(
            "  {server} ({}): {}",
            names.len(),
            names.join(", ")
        ));
    }
    lines
}

pub fn cmd_vanish(proxy: &Proxy, rest: &str) -> Vec<String> {
    let args: Vec<&str> = rest.split_whitespace().collect();
    if args.is_empty() || args.len() > 2 {
        return vec!["usage: vanish <player> | vanish list".into()];
    }
    if args.len() == 1 && args[0].eq_ignore_ascii_case("list") {
        return proxy.vanish_list_lines();
    }
    let explicit = if args.len() == 2 {
        match args[1].to_ascii_lowercase().as_str() {
            "on" | "true" => Some(true),
            "off" | "false" => Some(false),
            _ => return vec!["usage: vanish <player> [on|off] | vanish list".into()],
        }
    } else {
        None
    };
    match proxy.toggle_vanish_target(args[0], explicit, true) {
        Ok((name, vanished, online)) => {
            let state = if vanished { "vanished" } else { "visible" };
            if online {
                vec![format!("{name} is now {state}")]
            } else {
                vec![format!("{name} is now {state} (offline)")]
            }
        }
        Err(msg) => vec![msg],
    }
}

fn cmd_servers(proxy: &Proxy) -> Vec<String> {
    let cfg = proxy.cfg();
    let mut lines = Vec::with_capacity(cfg.servers.len());
    for (name, addr) in &cfg.servers {
        let via = proxy.server_players(name);
        let status = match proxy.status(name) {
            Some(ping::Status::Online {
                players,
                max,
                ping_ms,
                ..
            }) => format!("online, {players}/{max} players, {ping_ms} ms"),
            Some(ping::Status::Offline(reason)) => format!("offline: {reason}"),
            None => "not checked yet".to_string(),
        };
        lines.push(format!("  {name} ({addr}): {status} ({via} via Sweep)"));
    }
    lines
}

pub fn cmd_send(proxy: &Proxy, rest: &str) -> Vec<String> {
    let args: Vec<&str> = rest.split_whitespace().collect();
    if args.len() != 2 {
        return vec!["usage: send <player|all> <server>".into()];
    }
    let (target, dest) = (args[0], args[1]);
    if !proxy.has_target(dest) {
        return vec![format!("unknown server {dest}")];
    }
    if target.eq_ignore_ascii_case("all") {
        let mut sent = 0;
        for (name, current) in proxy.player_list() {
            let Some(server) = proxy.pick_target(dest) else {
                continue;
            };
            if current != server && proxy.control(&name, Control::Send(server)) {
                sent += 1;
            }
        }
        return vec![format!("sent {sent} players to {dest}")];
    }
    let Some(server) = proxy.pick_target(dest) else {
        return vec![format!("unknown server {dest}")];
    };
    if proxy.control(target, Control::Send(server.clone())) {
        vec![format!("sent {target} to {server}")]
    } else {
        vec![format!("{target} is not online")]
    }
}

pub fn cmd_kick(proxy: &Proxy, rest: &str) -> Vec<String> {
    if rest.is_empty() {
        return vec!["usage: kick <player> [reason]".into()];
    }
    let (player, reason) = match rest.split_once(char::is_whitespace) {
        Some((p, r)) => {
            let r = r.trim();
            (p, (!r.is_empty()).then_some(r))
        }
        None => (rest, None),
    };
    if proxy.control(player, Control::Kick(messages::kicked_by_operator(reason))) {
        vec![format!("kicked {player}")]
    } else {
        vec![format!("{player} is not online")]
    }
}

pub fn cmd_alert(proxy: &Proxy, rest: &str) -> Vec<String> {
    if rest.is_empty() {
        return vec!["usage: alert <message>".into()];
    }
    let n = proxy.broadcast(|| Control::Message(messages::alert(rest)));
    vec![format!("alert sent to {n} players")]
}

fn cmd_plugins(proxy: &Proxy) -> Vec<String> {
    let list = proxy.loaded_plugins().list();
    let suffix = if proxy.feature_enabled(Feature::Plugins) {
        ""
    } else {
        " (disabled at runtime)"
    };
    if list.is_empty() {
        return vec![format!("no plugins loaded{suffix}")];
    }
    let mut lines = vec![format!("{} plugin(s) loaded{suffix}", list.len())];
    for (name, version) in list {
        if version.is_empty() {
            lines.push(format!("  {name}"));
        } else {
            lines.push(format!("  {name} {version}"));
        }
    }
    lines
}

pub fn cmd_report(proxy: &Proxy, rest: &str) -> Vec<String> {
    if !rest.trim().is_empty() {
        return vec!["usage: report".into()];
    }
    match crate::crash::write_diagnostic_report(proxy) {
        Ok(path) => vec![format!("diagnostic report written to {}", path.display())],
        Err(e) => vec![format!("failed to write diagnostic report: {e:#}")],
    }
}

pub fn cmd_feature(proxy: &Proxy, rest: &str) -> Vec<String> {
    let usage = "usage: feature <enable|disable> <anticheat|vanish|plugins|limbo> | feature status";
    let args: Vec<&str> = rest.split_whitespace().collect();
    if args.is_empty() || (args.len() == 1 && args[0].eq_ignore_ascii_case("status")) {
        let mut lines = Vec::with_capacity(Feature::ALL.len());
        for f in Feature::ALL {
            let state = if proxy.feature_enabled(f) {
                "enabled"
            } else {
                "disabled"
            };
            lines.push(format!("  {}: {state}", f.as_str()));
        }
        return lines;
    }
    if args.len() != 2 {
        return vec![usage.into()];
    }
    let enable = match args[0].to_ascii_lowercase().as_str() {
        "enable" | "on" => true,
        "disable" | "off" => false,
        _ => return vec![usage.into()],
    };
    let Some(feature) = Feature::parse(args[1]) else {
        return vec![format!(
            "unknown feature '{}' (expected: anticheat, vanish, plugins, limbo)",
            args[1]
        )];
    };
    let prev = proxy.set_feature_enabled(feature, enable);
    let state = if enable { "enabled" } else { "disabled" };
    if prev != enable {
        if enable {
            tracing::info!("feature '{}' enabled at runtime", feature.as_str());
        } else {
            tracing::warn!("feature '{}' disabled at runtime", feature.as_str());
        }
    }
    vec![format!("feature {} {state}", feature.as_str())]
}

pub fn cmd_reload(proxy: &Proxy) -> Vec<String> {
    match proxy.reload() {
        Ok(warnings) => {
            let mut lines = vec!["config reloaded".to_string()];
            lines.extend(warnings);
            lines
        }
        Err(e) => vec![format!("reload failed: {e:#}")],
    }
}

/// Reads commands from stdin until EOF (then returns: Sweep keeps running without a console).
pub async fn run(proxy: Arc<Proxy>) {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        match execute(&proxy, &line).await {
            Outcome::Lines(out) => {
                for l in out {
                    println!("{l}");
                }
            }
            Outcome::Stop => shutdown(&proxy).await,
            Outcome::Restart => {
                if proxy.request_restart() {
                    println!("restarting...");
                } else {
                    println!("restart is already in progress or unavailable");
                }
            }
        }
    }
}

/// Kicks everyone and exits after a brief pause so disconnect packets flush.
pub async fn shutdown(proxy: &Proxy) {
    tracing::info!("shutting down");
    proxy.dispatch_shutdown_disable();
    proxy.cleanup_control_socket();
    proxy.broadcast(|| Control::Kick(messages::shutdown()));
    tokio::time::sleep(Duration::from_millis(500)).await;
    std::process::exit(0);
}
