//! The `/perm` command (LuckPerms-like), shared by players and the console.
//! Syntax: docs/permissions.md. Output is plain text lines; callers decide colors.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::perms::{
    CheckExplanation, DEFAULT_GROUP, Group, MatchSource, Node, Permissions, Tristate, User, meta,
};
use crate::plugins::PluginInfo;
use crate::session::Proxy;

/// Runs `/perm <args...>` (args without the leading "perm") and returns the lines to
/// show. Errors (unknown player/group, bad syntax, storage failure) are lines too,
/// starting with "Error: ". With no args or "help", returns the usage lines.
pub async fn perm_command(perms: &Permissions, args: &[&str]) -> Vec<String> {
    if args.is_empty() || args[0].eq_ignore_ascii_case("help") {
        return usage_lines();
    }

    match args[0].to_ascii_lowercase().as_str() {
        "groups" => cmd_groups(perms, &args[1..]),
        "sync" => cmd_sync(perms, &args[1..]).await,
        "user" => cmd_user(perms, &args[1..]).await,
        "group" => cmd_group(perms, &args[1..]).await,
        other => vec![format!(
            "Error: unknown subcommand '{other}'. Run 'perm help' for usage."
        )],
    }
}

/// Tab completion for `/perm`: suggestions for the last element of `args` (which may
/// be ""), given the earlier ones. `online` are online player names (for `user <player>`).
pub fn perm_suggestions(perms: &Permissions, online: &[String], args: &[&str]) -> Vec<String> {
    suggest_with(
        || perms.groups().into_iter().map(|g| g.name).collect(),
        online,
        args,
    )
}

/// Runs `plugin <args...>` (args without the leading "plugin") and returns output lines.
pub async fn plugin_command(proxy: &Proxy, args: &[&str]) -> Vec<String> {
    if args.is_empty() || args[0].eq_ignore_ascii_case("help") {
        return plugin_usage_lines();
    }

    match args[0].to_ascii_lowercase().as_str() {
        "list" => cmd_plugin_list(proxy, &args[1..]),
        "load" => cmd_plugin_load(proxy, &args[1..]).await,
        "reload" => cmd_plugin_reload(proxy, &args[1..]).await,
        "unload" => cmd_plugin_unload(proxy, &args[1..]).await,
        other => vec![format!(
            "Error: unknown subcommand '{other}'. Run 'plugin help' for usage."
        )],
    }
}

/// Tab completion for `/plugin`.
pub fn plugin_suggestions(proxy: &Proxy, args: &[&str]) -> Vec<String> {
    let (prefix, prev) = match args.split_last() {
        Some((&last, rest)) => (last, rest),
        None => ("", &[][..]),
    };

    if prev.is_empty() {
        return filter_prefix(["list", "load", "reload", "unload", "help"], prefix);
    }
    if prev.len() != 1 {
        return Vec::new();
    }

    match prev[0].to_ascii_lowercase().as_str() {
        "reload" => {
            let mut names: Vec<String> =
                proxy.plugins().info().into_iter().map(|p| p.name).collect();
            names.push("all".to_string());
            filter_prefix(names, prefix)
        }
        "unload" => {
            let names: Vec<String> = proxy.plugins().info().into_iter().map(|p| p.name).collect();
            filter_prefix(names, prefix)
        }
        "load" => {
            let loaded_files: HashSet<String> =
                proxy.plugins().info().into_iter().map(|p| p.file).collect();
            let mut files = Vec::new();
            if let Ok(entries) = std::fs::read_dir(proxy.plugins_dir()) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|s| s.to_str()) == Some("wasm") && path.is_file() {
                        let file_name = entry.file_name().to_string_lossy().into_owned();
                        if !loaded_files.contains(&file_name) {
                            files.push(file_name);
                        }
                    }
                }
            }
            files.sort();
            filter_prefix(files, prefix)
        }
        _ => Vec::new(),
    }
}

fn plugin_usage_lines() -> Vec<String> {
    vec![
        "Usage:".into(),
        "  plugin list".into(),
        "  plugin load <file.wasm>".into(),
        "  plugin reload <name|all>".into(),
        "  plugin unload <name>".into(),
    ]
}

fn format_plugin_action(verb: &str, info: &PluginInfo) -> String {
    if info.version.is_empty() {
        format!("{verb} plugin {} ({}).", info.name, info.file)
    } else {
        format!(
            "{verb} plugin {} {} ({}).",
            info.name, info.version, info.file
        )
    }
}

fn cmd_plugin_list(proxy: &Proxy, rest: &[&str]) -> Vec<String> {
    if !rest.is_empty() {
        return err("usage: plugin list");
    }
    let list = proxy.plugins().info();
    if list.is_empty() {
        return vec!["No plugins loaded.".into()];
    }
    let mut lines = Vec::with_capacity(list.len() + 1);
    lines.push(format!("{} plugin(s) loaded:", list.len()));
    for p in list {
        let state = if p.enabled { "enabled" } else { "disabled" };
        let events = if p.events.is_empty() {
            "none".to_string()
        } else {
            p.events.join(", ")
        };
        let version = if p.version.is_empty() {
            "-".to_string()
        } else {
            p.version
        };
        let mut line = format!(
            "  {} {} ({}) [{}] events: {}",
            p.name, version, p.file, state, events
        );
        if !p.exports.is_empty() {
            line.push_str(&format!(" exports: {}", p.exports.join(", ")));
        }
        if !p.depends.is_empty() {
            line.push_str(&format!(" depends: {}", p.depends.join(", ")));
        }
        lines.push(line);
    }
    lines
}

async fn cmd_plugin_load(proxy: &Proxy, rest: &[&str]) -> Vec<String> {
    if rest.len() != 1 {
        return err("usage: plugin load <file.wasm>");
    }
    match proxy.load_plugin_file(rest[0]).await {
        Ok(info) => vec![format_plugin_action("Loaded", &info)],
        Err(e) => err(format!("{e:#}")),
    }
}

async fn cmd_plugin_reload(proxy: &Proxy, rest: &[&str]) -> Vec<String> {
    if rest.len() != 1 {
        return err("usage: plugin reload <name|all>");
    }
    if rest[0].eq_ignore_ascii_case("all") {
        let list = proxy.plugins().info();
        if list.is_empty() {
            return vec!["No plugins loaded.".into()];
        }
        let mut lines = Vec::with_capacity(list.len());
        for p in list {
            match proxy.reload_plugin_by_name(&p.name).await {
                Ok(info) => lines.push(format_plugin_action("Reloaded", &info)),
                Err(e) => lines.push(format!("Error: failed to reload {}: {e:#}", p.name)),
            }
        }
        return lines;
    }
    match proxy.reload_plugin_by_name(rest[0]).await {
        Ok(info) => vec![format_plugin_action("Reloaded", &info)],
        Err(e) => err(format!("{e:#}")),
    }
}

async fn cmd_plugin_unload(proxy: &Proxy, rest: &[&str]) -> Vec<String> {
    if rest.len() != 1 {
        return err("usage: plugin unload <name>");
    }
    match proxy.unload_plugin(rest[0]).await {
        Ok(dependents) => {
            let mut lines = vec![format!("Unloaded plugin {}.", rest[0])];
            if !dependents.is_empty() {
                lines.push(format!(
                    "Warning: loaded plugin(s) depend on {}: {} (inter-plugin calls to it will fail).",
                    rest[0],
                    dependents.join(", ")
                ));
            }
            lines
        }
        Err(e) => err(format!("{e:#}")),
    }
}

/// Parses durations like `30s`, `10m`, `2h`, `7d` and combinations like `1d12h` into
/// seconds. None if empty, malformed or zero.
pub fn parse_duration(text: &str) -> Option<i64> {
    if text.is_empty() {
        return None;
    }

    let bytes = text.as_bytes();
    let mut i = 0;
    let mut total: i64 = 0;

    while i < bytes.len() {
        let num_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == num_start || i >= bytes.len() {
            return None;
        }
        let amount: i64 = text[num_start..i].parse().ok()?;
        let multiplier: i64 = match bytes[i].to_ascii_lowercase() {
            b's' => 1,
            b'm' => 60,
            b'h' => 3600,
            b'd' => 86_400,
            _ => return None,
        };
        i += 1;

        let part = amount.checked_mul(multiplier)?;
        total = total.checked_add(part)?;
    }

    if total > 0 { Some(total) } else { None }
}

/// Formats a positive duration in seconds into compact units like `1d 2h` or `30s`.
pub fn format_duration(secs: i64) -> String {
    if secs <= 0 {
        return "0s".into();
    }
    let units = [(86_400, 'd'), (3600, 'h'), (60, 'm'), (1, 's')];
    let mut rem = secs;
    let mut parts = Vec::new();
    for (unit_secs, suffix) in units {
        let count = rem / unit_secs;
        if count > 0 {
            parts.push(format!("{count}{suffix}"));
            rem %= unit_secs;
        }
    }
    parts.join(" ")
}

fn usage_lines() -> Vec<String> {
    vec![
        "Usage:".into(),
        "  perm user <player> info".into(),
        "  perm user <player> permission set <node> [true|false] [server=<name>] [expiry=<duration>]".into(),
        "  perm user <player> permission unset <node> [server=<name>]".into(),
        "  perm user <player> permission check <node> [server=<name>]".into(),
        "  perm user <player> parent add <group>".into(),
        "  perm user <player> parent remove <group>".into(),
        "  perm user <player> parent set <group>".into(),
        "  perm user <player> meta info".into(),
        "  perm user <player> meta setprefix <priority> <text...>".into(),
        "  perm user <player> meta setsuffix <priority> <text...>".into(),
        "  perm user <player> meta removeprefix <priority>".into(),
        "  perm user <player> meta removesuffix <priority>".into(),
        "  perm group <group> create | delete | info".into(),
        "  perm group <group> permission set <node> [true|false] [server=<name>] [expiry=<duration>]".into(),
        "  perm group <group> permission unset <node> [server=<name>]".into(),
        "  perm group <group> parent add <group>".into(),
        "  perm group <group> parent remove <group>".into(),
        "  perm group <group> setweight <n>".into(),
        "  perm group <group> meta info".into(),
        "  perm group <group> meta setprefix <priority> <text...>".into(),
        "  perm group <group> meta setsuffix <priority> <text...>".into(),
        "  perm group <group> meta removeprefix <priority>".into(),
        "  perm group <group> meta removesuffix <priority>".into(),
        "  perm groups".into(),
        "  perm sync".into(),
    ]
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn err(msg: impl std::fmt::Display) -> Vec<String> {
    vec![format!("Error: {msg}")]
}

#[derive(Debug, PartialEq, Eq)]
struct SetOptions {
    value: bool,
    server: Option<String>,
    expiry_secs: Option<i64>,
}

fn parse_set_options(args: &[&str]) -> Result<SetOptions, String> {
    let mut value: Option<bool> = None;
    let mut server: Option<String> = None;
    let mut expiry_secs: Option<i64> = None;

    for &arg in args {
        let lower = arg.to_ascii_lowercase();
        if lower == "true" || lower == "false" {
            if value.is_some() {
                return Err("duplicate boolean value".into());
            }
            value = Some(lower == "true");
        } else if lower.starts_with("server=") {
            if server.is_some() {
                return Err("duplicate server= option".into());
            }
            let name = &arg["server=".len()..];
            if name.is_empty() {
                return Err("server name cannot be empty".into());
            }
            server = Some(name.to_string());
        } else if lower.starts_with("expiry=") {
            if expiry_secs.is_some() {
                return Err("duplicate expiry= option".into());
            }
            let raw = &arg["expiry=".len()..];
            let secs =
                parse_duration(raw).ok_or_else(|| format!("invalid expiry duration '{raw}'"))?;
            expiry_secs = Some(secs);
        } else {
            return Err(format!("unknown option '{arg}'"));
        }
    }

    Ok(SetOptions {
        value: value.unwrap_or(true),
        server,
        expiry_secs,
    })
}

fn parse_unset_options(args: &[&str]) -> Result<Option<String>, String> {
    let mut server: Option<String> = None;
    for &arg in args {
        let lower = arg.to_ascii_lowercase();
        if lower.starts_with("server=") {
            if server.is_some() {
                return Err("duplicate server= option".into());
            }
            let name = &arg["server=".len()..];
            if name.is_empty() {
                return Err("server name cannot be empty".into());
            }
            server = Some(name.to_string());
        } else {
            return Err(format!("unknown option '{arg}'"));
        }
    }
    Ok(server)
}

async fn cmd_sync(perms: &Permissions, rest: &[&str]) -> Vec<String> {
    if !rest.is_empty() {
        return err("usage: perm sync");
    }
    match perms.refresh().await {
        Ok(()) => vec!["Synced permissions from storage.".into()],
        Err(e) => err(format!("failed to sync permissions: {e:#}")),
    }
}

fn cmd_groups(perms: &Permissions, rest: &[&str]) -> Vec<String> {
    if !rest.is_empty() {
        return err("usage: perm groups");
    }
    let groups = perms.groups();
    if groups.is_empty() {
        return vec!["No groups.".into()];
    }
    groups
        .into_iter()
        .map(|g| {
            let n = g.nodes.len();
            let noun = if n == 1 { "node" } else { "nodes" };
            format!("{} ({n} {noun})", g.name)
        })
        .collect()
}

async fn cmd_user(perms: &Permissions, rest: &[&str]) -> Vec<String> {
    if rest.len() < 2 {
        return err("usage: perm user <player> <info|permission|parent|meta> ...");
    }
    let player_arg = rest[0];
    let action = rest[1].to_ascii_lowercase();
    let tail = &rest[2..];

    // Validate subcommand shape before hitting storage.
    match action.as_str() {
        "info" => {
            if !tail.is_empty() {
                return err("usage: perm user <player> info");
            }
        }
        "permission" => {
            if let Err(msg) = validate_permission_args(tail, "user <player>", true) {
                return err(msg);
            }
        }
        "parent" => {
            if tail.len() != 2
                || !matches!(
                    tail[0].to_ascii_lowercase().as_str(),
                    "add" | "remove" | "set"
                )
            {
                return err("usage: perm user <player> parent <add|remove|set> <group>");
            }
        }
        "meta" => {
            if let Err(msg) = validate_meta_args(tail, "user <player>") {
                return err(msg);
            }
        }
        other => {
            return err(format!(
                "unknown user subcommand '{other}'. Expected info, permission, parent, or meta."
            ));
        }
    }

    let user = match perms.find_user(player_arg).await {
        Ok(Some(u)) => u,
        Ok(None) => return err(format!("unknown player {player_arg}.")),
        Err(e) => return err(format!("{e:#}")),
    };

    match action.as_str() {
        "info" => format_user_info(&user, unix_now()),
        "permission" => run_permission_cmd(perms, Target::User(&user), tail, unix_now()).await,
        "parent" => cmd_user_parent(perms, &user, tail[0], tail[1]).await,
        "meta" => run_meta_cmd(perms, MetaTarget::User(&user), tail, unix_now()).await,
        _ => unreachable!(),
    }
}

async fn cmd_user_parent(
    perms: &Permissions,
    user: &User,
    op: &str,
    raw_group: &str,
) -> Vec<String> {
    let group = raw_group.to_ascii_lowercase();
    match op.to_ascii_lowercase().as_str() {
        "add" => {
            if perms.group(&group).is_none() {
                return err(format!("unknown group {group}."));
            }
            let node = Node {
                key: format!("group.{group}"),
                value: true,
                server: None,
                world: None,
                expiry: None,
            };
            match perms.set_user_node(user.uuid, node).await {
                Ok(()) => vec![format!("Added {} to group {group}.", user.username)],
                Err(e) => err(format!("{e:#}")),
            }
        }
        "remove" => {
            if user.primary_group.eq_ignore_ascii_case(&group) {
                return err(format!(
                    "cannot remove primary group {group}; use parent set instead."
                ));
            }
            let key = format!("group.{group}");
            match perms.unset_user_node(user.uuid, &key, None).await {
                Ok(true) => vec![format!("Removed {} from group {group}.", user.username)],
                Ok(false) => err(format!("{} is not in group {group}.", user.username)),
                Err(e) => err(format!("{e:#}")),
            }
        }
        "set" => {
            if let Err(e) = perms.set_primary_group(user.uuid, &group).await {
                return err(format!("{e:#}"));
            }
            // Remove every other group.<x> node after set_primary_group succeeds so a
            // missing target group never strips existing parents.
            for node in &user.nodes {
                if let Some(other) = node.key.strip_prefix("group.")
                    && other != group
                    && let Err(e) = perms
                        .unset_user_node(user.uuid, &node.key, node.server.as_deref())
                        .await
                {
                    return err(format!("{e:#}"));
                }
            }
            vec![format!(
                "Set primary group of {} to {group}.",
                user.username
            )]
        }
        _ => unreachable!(),
    }
}

async fn cmd_group(perms: &Permissions, rest: &[&str]) -> Vec<String> {
    if rest.len() < 2 {
        return err(
            "usage: perm group <group> <create|delete|info|permission|parent|meta|setweight> ...",
        );
    }
    let group = rest[0].to_ascii_lowercase();
    let action = rest[1].to_ascii_lowercase();
    let tail = &rest[2..];

    match action.as_str() {
        "create" => {
            if !tail.is_empty() {
                return err("usage: perm group <group> create");
            }
            match perms.create_group(&group).await {
                Ok(()) => vec![format!("Created group {group}.")],
                Err(e) => err(format!("{e:#}")),
            }
        }
        "delete" => {
            if !tail.is_empty() {
                return err("usage: perm group <group> delete");
            }
            match perms.delete_group(&group).await {
                Ok(()) => vec![format!("Deleted group {group}.")],
                Err(e) => err(format!("{e:#}")),
            }
        }
        "info" => {
            if !tail.is_empty() {
                return err("usage: perm group <group> info");
            }
            match perms.group(&group) {
                Some(g) => format_group_info(&g, unix_now()),
                None => err(format!("unknown group {group}.")),
            }
        }
        "permission" => {
            if let Err(msg) = validate_permission_args(tail, "group <group>", false) {
                return err(msg);
            }
            if perms.group(&group).is_none() {
                return err(format!("unknown group {group}."));
            }
            run_permission_cmd(perms, Target::Group(&group), tail, unix_now()).await
        }
        "parent" => {
            if tail.len() != 2 || !matches!(tail[0].to_ascii_lowercase().as_str(), "add" | "remove")
            {
                return err("usage: perm group <group> parent <add|remove> <group>");
            }
            cmd_group_parent(perms, &group, tail[0], tail[1]).await
        }
        "meta" => {
            if let Err(msg) = validate_meta_args(tail, "group <group>") {
                return err(msg);
            }
            let Some(grp) = perms.group(&group) else {
                return err(format!("unknown group {group}."));
            };
            run_meta_cmd(perms, MetaTarget::Group(&grp), tail, unix_now()).await
        }
        "setweight" => {
            if tail.len() != 1 {
                return err("usage: perm group <group> setweight <n>");
            }
            let Ok(weight) = tail[0].parse::<i32>() else {
                return err(format!("invalid weight '{}'.", tail[0]));
            };
            cmd_group_setweight(perms, &group, weight).await
        }
        other => err(format!(
            "unknown group subcommand '{other}'. Expected create, delete, info, permission, parent, meta, or setweight."
        )),
    }
}

async fn cmd_group_setweight(perms: &Permissions, group: &str, weight: i32) -> Vec<String> {
    let Some(grp) = perms.group(group) else {
        return err(format!("unknown group {group}."));
    };
    for node in &grp.nodes {
        if node.world.is_none()
            && meta::parse_weight(&node.key).is_some()
            && let Err(e) = perms
                .unset_group_node(group, &node.key, node.server.as_deref())
                .await
        {
            return err(format!("{e:#}"));
        }
    }
    match perms
        .set_group_node(group, Node::new(&format!("weight.{weight}")))
        .await
    {
        Ok(()) => vec![format!("Set weight of group {group} to {weight}.")],
        Err(e) => err(format!("{e:#}")),
    }
}

async fn cmd_group_parent(
    perms: &Permissions,
    group: &str,
    op: &str,
    raw_parent: &str,
) -> Vec<String> {
    if perms.group(group).is_none() {
        return err(format!("unknown group {group}."));
    }
    let parent = raw_parent.to_ascii_lowercase();
    match op.to_ascii_lowercase().as_str() {
        "add" => {
            if perms.group(&parent).is_none() {
                return err(format!("unknown group {parent}."));
            }
            if group == parent {
                return err(format!("group {group} cannot inherit from itself."));
            }
            let node = Node {
                key: format!("group.{parent}"),
                value: true,
                server: None,
                world: None,
                expiry: None,
            };
            match perms.set_group_node(group, node).await {
                Ok(()) => vec![format!("Added parent {parent} to group {group}.")],
                Err(e) => err(format!("{e:#}")),
            }
        }
        "remove" => {
            let key = format!("group.{parent}");
            match perms.unset_group_node(group, &key, None).await {
                Ok(true) => vec![format!("Removed parent {parent} from group {group}.")],
                Ok(false) => err(format!("group {group} does not have parent {parent}.")),
                Err(e) => err(format!("{e:#}")),
            }
        }
        _ => unreachable!(),
    }
}

fn validate_permission_args(
    tail: &[&str],
    subject_usage: &str,
    allow_check: bool,
) -> Result<(), String> {
    if tail.is_empty() {
        let ops = if allow_check {
            "set|unset|check"
        } else {
            "set|unset"
        };
        return Err(format!(
            "usage: perm {subject_usage} permission <{ops}> <node> ..."
        ));
    }
    match tail[0].to_ascii_lowercase().as_str() {
        "set" => {
            if tail.len() < 2 || tail[1].is_empty() {
                return Err(format!(
                    "usage: perm {subject_usage} permission set <node> [true|false] [server=<name>] [expiry=<duration>]"
                ));
            }
            parse_set_options(&tail[2..])?;
            Ok(())
        }
        "unset" => {
            if tail.len() < 2 || tail[1].is_empty() {
                return Err(format!(
                    "usage: perm {subject_usage} permission unset <node> [server=<name>]"
                ));
            }
            parse_unset_options(&tail[2..])?;
            Ok(())
        }
        "check" if allow_check => {
            if tail.len() < 2 || tail[1].is_empty() {
                return Err(format!(
                    "usage: perm {subject_usage} permission check <node> [server=<name>]"
                ));
            }
            parse_unset_options(&tail[2..])?;
            Ok(())
        }
        other => {
            let expected = if allow_check {
                "set, unset, or check"
            } else {
                "set or unset"
            };
            Err(format!(
                "unknown permission subcommand '{other}'. Expected {expected}."
            ))
        }
    }
}

fn validate_meta_args(tail: &[&str], subject_usage: &str) -> Result<(), String> {
    if tail.is_empty() {
        return Err(format!(
            "usage: perm {subject_usage} meta <info|setprefix|setsuffix|removeprefix|removesuffix> ..."
        ));
    }
    let op = tail[0].to_ascii_lowercase();
    match op.as_str() {
        "info" => {
            if !tail[1..].is_empty() {
                return Err(format!("usage: perm {subject_usage} meta info"));
            }
            Ok(())
        }
        "setprefix" | "setsuffix" => {
            if tail.len() < 3 {
                return Err(format!(
                    "usage: perm {subject_usage} meta {op} <priority> <text...>"
                ));
            }
            tail[1]
                .parse::<i32>()
                .map(|_| ())
                .map_err(|_| format!("invalid priority '{}'.", tail[1]))
        }
        "removeprefix" | "removesuffix" => {
            if tail.len() != 2 {
                return Err(format!("usage: perm {subject_usage} meta {op} <priority>"));
            }
            tail[1]
                .parse::<i32>()
                .map(|_| ())
                .map_err(|_| format!("invalid priority '{}'.", tail[1]))
        }
        other => Err(format!(
            "unknown meta subcommand '{other}'. Expected info, setprefix, setsuffix, removeprefix, or removesuffix."
        )),
    }
}

enum MetaTarget<'a> {
    User(&'a User),
    Group(&'a Group),
}

impl MetaTarget<'_> {
    fn nodes(&self) -> &[Node] {
        match self {
            Self::User(u) => &u.nodes,
            Self::Group(g) => &g.nodes,
        }
    }

    fn label(&self) -> String {
        match self {
            Self::User(u) => u.username.clone(),
            Self::Group(g) => format!("group {}", g.name),
        }
    }
}

async fn run_meta_cmd(
    perms: &Permissions,
    target: MetaTarget<'_>,
    tail: &[&str],
    now: i64,
) -> Vec<String> {
    let op = tail[0].to_ascii_lowercase();
    let label = target.label();

    match op.as_str() {
        "info" => match target {
            MetaTarget::User(u) => {
                let groups: HashMap<String, Group> = perms
                    .groups()
                    .into_iter()
                    .map(|g| (g.name.clone(), g))
                    .collect();
                format_user_meta_info(u, &groups, now)
            }
            MetaTarget::Group(g) => format_group_meta_info(g, now),
        },
        "setprefix" | "setsuffix" => {
            let kind = if op == "setprefix" {
                "prefix"
            } else {
                "suffix"
            };
            let priority: i32 = tail[1].parse().expect("validated priority");
            let text = parse_meta_text(&tail[2..]);

            if let Err(e) = remove_global_chat_meta(perms, &target, kind, priority).await {
                return err(format!("{e:#}"));
            }

            let key = meta::chat_meta_key(kind, priority, &text);
            let node = Node {
                key,
                value: true,
                server: None,
                world: None,
                expiry: None,
            };
            let res = match target {
                MetaTarget::User(u) => perms.set_user_node(u.uuid, node).await,
                MetaTarget::Group(g) => perms.set_group_node(&g.name, node).await,
            };
            match res {
                Ok(()) => vec![format!(
                    "Set {kind} (priority {priority}) for {label} to \"{text}\"."
                )],
                Err(e) => err(format!("{e:#}")),
            }
        }
        "removeprefix" | "removesuffix" => {
            let kind = if op == "removeprefix" {
                "prefix"
            } else {
                "suffix"
            };
            let priority: i32 = tail[1].parse().expect("validated priority");
            match remove_global_chat_meta(perms, &target, kind, priority).await {
                Ok(true) => vec![format!(
                    "Removed {kind} (priority {priority}) from {label}."
                )],
                Ok(false) => err(format!(
                    "{label} does not have a {kind} with priority {priority}."
                )),
                Err(e) => err(format!("{e:#}")),
            }
        }
        _ => unreachable!(),
    }
}

async fn remove_global_chat_meta(
    perms: &Permissions,
    target: &MetaTarget<'_>,
    kind: &str,
    priority: i32,
) -> anyhow::Result<bool> {
    let matching_keys: Vec<String> = target
        .nodes()
        .iter()
        .filter(|n| n.server.is_none() && n.world.is_none())
        .filter(|n| meta::parse_chat_meta(kind, &n.key).is_some_and(|(p, _)| p == priority))
        .map(|n| n.key.clone())
        .collect();

    let mut removed = false;
    for key in matching_keys {
        let did = match target {
            MetaTarget::User(u) => perms.unset_user_node(u.uuid, &key, None).await?,
            MetaTarget::Group(g) => perms.unset_group_node(&g.name, &key, None).await?,
        };
        removed |= did;
    }
    Ok(removed)
}

fn parse_meta_text(args: &[&str]) -> String {
    let joined = args.join(" ");
    joined
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map(str::to_string)
        .unwrap_or(joined)
}

enum Target<'a> {
    User(&'a User),
    Group(&'a str),
}

async fn run_permission_cmd(
    perms: &Permissions,
    target: Target<'_>,
    tail: &[&str],
    now: i64,
) -> Vec<String> {
    let op = tail[0].to_ascii_lowercase();
    let key = tail[1].to_ascii_lowercase();
    let label = match target {
        Target::User(u) => u.username.clone(),
        Target::Group(g) => format!("group {g}"),
    };

    match op.as_str() {
        "set" => {
            let opts = match parse_set_options(&tail[2..]) {
                Ok(o) => o,
                Err(e) => return err(e),
            };
            let expiry = match opts.expiry_secs {
                Some(secs) => match now.checked_add(secs) {
                    Some(ts) => Some(ts),
                    None => return err("expiry duration is too large."),
                },
                None => None,
            };
            let node = Node {
                key: key.clone(),
                value: opts.value,
                server: opts.server,
                world: None,
                expiry,
            };
            let res = match target {
                Target::User(u) => perms.set_user_node(u.uuid, node).await,
                Target::Group(g) => perms.set_group_node(g, node).await,
            };
            match res {
                Ok(()) => vec![format!("Set {key} = {} for {label}.", opts.value)],
                Err(e) => err(format!("{e:#}")),
            }
        }
        "unset" => {
            let server = match parse_unset_options(&tail[2..]) {
                Ok(s) => s,
                Err(e) => return err(e),
            };
            let res = match target {
                Target::User(u) => perms.unset_user_node(u.uuid, &key, server.as_deref()).await,
                Target::Group(g) => perms.unset_group_node(g, &key, server.as_deref()).await,
            };
            match res {
                Ok(true) => vec![format!("Unset {key} for {label}.")],
                Ok(false) => err(format!("{label} does not have permission {key}.")),
                Err(e) => err(format!("{e:#}")),
            }
        }
        "check" => {
            let Target::User(user) = target else {
                unreachable!();
            };
            let server = match parse_unset_options(&tail[2..]) {
                Ok(s) => s,
                Err(e) => return err(e),
            };
            let explanation = perms.explain_user_at(user, &key, server.as_deref(), now);
            format_permission_check(user, &key, server.as_deref(), &explanation, now)
        }
        _ => unreachable!(),
    }
}

fn format_permission_check(
    user: &User,
    key: &str,
    server: Option<&str>,
    explanation: &CheckExplanation,
    now: i64,
) -> Vec<String> {
    let result_str = match explanation.result {
        Tristate::True => "true",
        Tristate::False => "false",
        Tristate::Undefined => "unset",
    };
    let header = match server {
        Some(s) => format!(
            "Check {key} for {} (server={s}): {result_str}",
            user.username
        ),
        None => format!("Check {key} for {}: {result_str}", user.username),
    };

    let detail = match &explanation.matched {
        None => "  No matching node found.".to_string(),
        Some(m) => {
            let kind = if m.is_wildcard {
                "wildcard node"
            } else {
                "node"
            };
            let mut parts = Vec::new();
            if !m.node.value {
                parts.push("negated".to_string());
            }
            match &m.source {
                MatchSource::User => parts.push("direct user node".to_string()),
                MatchSource::Group(group) => {
                    parts.push(format!("inherited from group {group}"));
                }
            }
            match &m.node.server {
                Some(s) => parts.push(format!("server={s}")),
                None => parts.push("global".to_string()),
            }
            if let Some(expiry) = m.node.expiry {
                let remaining = expiry - now;
                if remaining > 0 {
                    parts.push(format!("expires in {}", format_duration(remaining)));
                } else {
                    parts.push("expired".into());
                }
            }
            format!(
                "  Matched {kind} '{}' = {} ({})",
                m.node.key,
                m.node.value,
                parts.join(", ")
            )
        }
    };

    vec![header, detail]
}

fn format_user_info(user: &User, now: i64) -> Vec<String> {
    let mut lines = vec![
        format!("User: {} ({})", user.username, user.uuid),
        format!("Primary group: {}", user.primary_group),
    ];
    append_nodes_info(&mut lines, &user.nodes, now);
    lines
}

fn format_group_info(group: &Group, now: i64) -> Vec<String> {
    let mut lines = vec![format!("Group: {}", group.name)];
    append_nodes_info(&mut lines, &group.nodes, now);
    lines
}

fn append_nodes_info(lines: &mut Vec<String>, nodes: &[Node], now: i64) {
    let mut parents = Vec::new();
    let mut perms: Vec<&Node> = Vec::new();

    for node in nodes {
        if let Some(parent) = node.key.strip_prefix("group.") {
            let ctx = node_context_parts(node, now);
            if node.value && ctx.is_empty() {
                parents.push(parent.to_string());
            } else {
                let mut extra = Vec::new();
                if !node.value {
                    extra.push("false".to_string());
                }
                extra.extend(ctx);
                parents.push(format!("{parent} ({})", extra.join(", ")));
            }
        } else {
            perms.push(node);
        }
    }

    if parents.is_empty() {
        lines.push("Parents: none".into());
    } else {
        lines.push(format!("Parents: {}", parents.join(", ")));
    }

    if perms.is_empty() {
        lines.push("Permissions: none".into());
    } else {
        perms.sort_by(|a, b| (&a.key, &a.server, &a.world).cmp(&(&b.key, &b.server, &b.world)));
        lines.push("Permissions:".into());
        for node in perms {
            lines.push(format_node_line(node, now));
        }
    }
}

fn format_user_meta_info(user: &User, groups: &HashMap<String, Group>, now: i64) -> Vec<String> {
    let primary = if user.primary_group.is_empty() {
        DEFAULT_GROUP
    } else {
        user.primary_group.as_str()
    };
    let weight = groups
        .get(&primary.to_ascii_lowercase())
        .map(|g| meta::group_weight(g, None, now))
        .unwrap_or(0);

    let mut lines = vec![
        format!("User: {} ({})", user.username, user.uuid),
        format!("Primary group: {primary}"),
        format!("Weight: {weight}"),
    ];

    let mut holders: Vec<(Option<&str>, &[Node])> = Vec::new();
    holders.push((None, &user.nodes));

    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    enqueue_inherited(&user.nodes, now, &mut visited, &mut queue);

    while let Some(group_name) = queue.pop_front() {
        if let Some(group) = groups.get(&group_name) {
            holders.push((Some(group.name.as_str()), &group.nodes));
            enqueue_inherited(&group.nodes, now, &mut visited, &mut queue);
        }
    }

    append_meta_entries(&mut lines, &holders, now);
    lines
}

fn format_group_meta_info(group: &Group, now: i64) -> Vec<String> {
    let weight = meta::group_weight(group, None, now);
    let mut lines = vec![
        format!("Group: {}", group.name),
        format!("Weight: {weight}"),
    ];
    append_meta_entries(&mut lines, &[(None, &group.nodes)], now);
    lines
}

fn enqueue_inherited(
    nodes: &[Node],
    now: i64,
    visited: &mut HashSet<String>,
    queue: &mut VecDeque<String>,
) {
    for node in nodes {
        if node.value
            && !node.is_expired(now)
            && node.world.is_none()
            && let Some(group) = node.group()
        {
            let lower = group.to_lowercase();
            if visited.insert(lower.clone()) {
                queue.push_back(lower);
            }
        }
    }
}

struct MetaEntry<'a> {
    prio: i32,
    text: String,
    node: &'a Node,
    source: Option<&'a str>,
    holder_order: usize,
}

fn append_meta_entries(lines: &mut Vec<String>, holders: &[(Option<&str>, &[Node])], now: i64) {
    let mut prefixes = Vec::new();
    let mut suffixes = Vec::new();

    for (holder_order, (source, nodes)) in holders.iter().enumerate() {
        for node in *nodes {
            if let Some((prio, text)) = meta::parse_chat_meta("prefix", &node.key) {
                prefixes.push(MetaEntry {
                    prio,
                    text,
                    node,
                    source: *source,
                    holder_order,
                });
            } else if let Some((prio, text)) = meta::parse_chat_meta("suffix", &node.key) {
                suffixes.push(MetaEntry {
                    prio,
                    text,
                    node,
                    source: *source,
                    holder_order,
                });
            }
        }
    }

    append_meta_section(lines, "Prefixes", prefixes, now);
    append_meta_section(lines, "Suffixes", suffixes, now);
}

fn append_meta_section(
    lines: &mut Vec<String>,
    heading: &str,
    mut entries: Vec<MetaEntry<'_>>,
    now: i64,
) {
    if entries.is_empty() {
        lines.push(format!("{heading}: none"));
        return;
    }
    entries.sort_by(|a, b| {
        (Reverse(a.prio), a.holder_order, a.text.as_str()).cmp(&(
            Reverse(b.prio),
            b.holder_order,
            b.text.as_str(),
        ))
    });
    lines.push(format!("{heading}:"));
    for entry in &entries {
        lines.push(format_meta_entry_line(entry, now));
    }
}

fn format_meta_entry_line(entry: &MetaEntry<'_>, now: i64) -> String {
    let mut extra = Vec::new();
    if !entry.node.value {
        extra.push("false".to_string());
    }
    extra.extend(node_context_parts(entry.node, now));
    if let Some(source) = entry.source {
        extra.push(format!("inherited from {source}"));
    }
    if extra.is_empty() {
        format!("  {}: \"{}\"", entry.prio, entry.text)
    } else {
        format!(
            "  {}: \"{}\" ({})",
            entry.prio,
            entry.text,
            extra.join(", ")
        )
    }
}

fn node_context_parts(node: &Node, now: i64) -> Vec<String> {
    let mut parts = Vec::new();
    if let Some(server) = &node.server {
        parts.push(format!("server={server}"));
    }
    if let Some(world) = &node.world {
        parts.push(format!("world={world}"));
    }
    if let Some(expiry) = node.expiry {
        let remaining = expiry - now;
        if remaining > 0 {
            parts.push(format!("expires in {}", format_duration(remaining)));
        } else {
            parts.push("expired".into());
        }
    }
    parts
}

fn format_node_line(node: &Node, now: i64) -> String {
    let ctx = node_context_parts(node, now);
    if ctx.is_empty() {
        format!("  {} = {}", node.key, node.value)
    } else {
        format!("  {} = {} ({})", node.key, node.value, ctx.join(", "))
    }
}

/// Pure core of [`perm_suggestions`] so suggestions can be tested without storage.
fn suggest_with(
    group_names: impl FnOnce() -> Vec<String>,
    online: &[String],
    args: &[&str],
) -> Vec<String> {
    let (prefix, prev) = match args.split_last() {
        Some((&last, rest)) => (last, rest),
        None => ("", &[][..]),
    };

    if prev.is_empty() {
        return filter_prefix(["user", "group", "groups", "sync", "help"], prefix);
    }

    match prev[0].to_ascii_lowercase().as_str() {
        "user" => suggest_user(group_names, online, &prev[1..], prefix),
        "group" => suggest_group(group_names, &prev[1..], prefix),
        _ => Vec::new(),
    }
}

fn suggest_user(
    group_names: impl FnOnce() -> Vec<String>,
    online: &[String],
    prev: &[&str],
    prefix: &str,
) -> Vec<String> {
    match prev.len() {
        0 => filter_prefix(online.iter().map(String::as_str), prefix),
        1 => filter_prefix(["info", "permission", "parent", "meta"], prefix),
        _ => match prev[1].to_ascii_lowercase().as_str() {
            "permission" => suggest_permission(&prev[2..], prefix, true),
            "meta" => suggest_meta(&prev[2..], prefix),
            "parent" if prev.len() == 2 => filter_prefix(["add", "remove", "set"], prefix),
            "parent"
                if prev.len() == 3
                    && matches!(
                        prev[2].to_ascii_lowercase().as_str(),
                        "add" | "remove" | "set"
                    ) =>
            {
                filter_prefix(group_names(), prefix)
            }
            _ => Vec::new(),
        },
    }
}

fn suggest_group(
    group_names: impl FnOnce() -> Vec<String>,
    prev: &[&str],
    prefix: &str,
) -> Vec<String> {
    match prev.len() {
        0 => filter_prefix(group_names(), prefix),
        1 => filter_prefix(
            [
                "create",
                "delete",
                "info",
                "permission",
                "parent",
                "meta",
                "setweight",
            ],
            prefix,
        ),
        _ => match prev[1].to_ascii_lowercase().as_str() {
            "permission" => suggest_permission(&prev[2..], prefix, false),
            "meta" => suggest_meta(&prev[2..], prefix),
            "parent" if prev.len() == 2 => filter_prefix(["add", "remove"], prefix),
            "parent"
                if prev.len() == 3
                    && matches!(prev[2].to_ascii_lowercase().as_str(), "add" | "remove") =>
            {
                filter_prefix(group_names(), prefix)
            }
            _ => Vec::new(),
        },
    }
}

fn suggest_meta(prev: &[&str], prefix: &str) -> Vec<String> {
    if prev.is_empty() {
        filter_prefix(
            [
                "info",
                "setprefix",
                "setsuffix",
                "removeprefix",
                "removesuffix",
            ],
            prefix,
        )
    } else {
        Vec::new()
    }
}

fn suggest_permission(prev: &[&str], prefix: &str, allow_check: bool) -> Vec<String> {
    match prev.len() {
        0 => {
            if allow_check {
                filter_prefix(["set", "unset", "check"], prefix)
            } else {
                filter_prefix(["set", "unset"], prefix)
            }
        }
        1 => Vec::new(), // typing <node>
        _ => match prev[0].to_ascii_lowercase().as_str() {
            "set" => {
                let rest = &prev[2..];
                let has_bool = rest
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case("true") || a.eq_ignore_ascii_case("false"));
                let has_server = rest
                    .iter()
                    .any(|a| a.to_ascii_lowercase().starts_with("server="));
                let has_expiry = rest
                    .iter()
                    .any(|a| a.to_ascii_lowercase().starts_with("expiry="));

                let mut candidates = Vec::new();
                if !has_bool {
                    candidates.push("true");
                    candidates.push("false");
                }
                if !has_server {
                    candidates.push("server=");
                }
                if !has_expiry {
                    candidates.push("expiry=");
                }
                filter_prefix(candidates, prefix)
            }
            "unset" => {
                let rest = &prev[2..];
                let has_server = rest
                    .iter()
                    .any(|a| a.to_ascii_lowercase().starts_with("server="));
                if has_server {
                    Vec::new()
                } else {
                    filter_prefix(["server="], prefix)
                }
            }
            "check" if allow_check => {
                let rest = &prev[2..];
                let has_server = rest
                    .iter()
                    .any(|a| a.to_ascii_lowercase().starts_with("server="));
                if has_server {
                    Vec::new()
                } else {
                    filter_prefix(["server="], prefix)
                }
            }
            _ => Vec::new(),
        },
    }
}

fn filter_prefix<I>(candidates: I, prefix: &str) -> Vec<String>
where
    I: IntoIterator,
    I::Item: Into<String>,
{
    let lower = prefix.to_ascii_lowercase();
    candidates
        .into_iter()
        .map(Into::into)
        .filter(|c| c.to_ascii_lowercase().starts_with(&lower))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perms::PermissionsConfig;
    use tempfile::TempDir;
    use uuid::Uuid;

    #[test]
    fn parse_duration_cases() {
        assert_eq!(parse_duration("30s"), Some(30));
        assert_eq!(parse_duration("10m"), Some(600));
        assert_eq!(parse_duration("2h"), Some(7200));
        assert_eq!(parse_duration("7d"), Some(604_800));
        assert_eq!(parse_duration("1d12h"), Some(129_600));
        assert_eq!(parse_duration("1h30m15s"), Some(5415));
        assert_eq!(parse_duration("2D3H"), Some(2 * 86_400 + 3 * 3600));

        assert_eq!(parse_duration(""), None);
        assert_eq!(parse_duration("0s"), None);
        assert_eq!(parse_duration("0d0h"), None);
        assert_eq!(parse_duration("10"), None);
        assert_eq!(parse_duration("s"), None);
        assert_eq!(parse_duration("1d12"), None);
        assert_eq!(parse_duration("10w"), None);
        assert_eq!(parse_duration("-5m"), None);
        assert_eq!(parse_duration("1d 2h"), None);
        assert_eq!(parse_duration("999999999999999999d"), None);
    }

    #[test]
    fn format_duration_cases() {
        assert_eq!(format_duration(30), "30s");
        assert_eq!(format_duration(7200), "2h");
        assert_eq!(format_duration(86_400 + 7200), "1d 2h");
        assert_eq!(format_duration(86_400 + 3600 + 120 + 5), "1d 1h 2m 5s");
        assert_eq!(format_duration(0), "0s");
    }

    #[test]
    fn parse_set_and_unset_options_cases() {
        assert_eq!(
            parse_set_options(&[]),
            Ok(SetOptions {
                value: true,
                server: None,
                expiry_secs: None,
            })
        );
        assert_eq!(
            parse_set_options(&["false", "server=lobby", "expiry=2h"]),
            Ok(SetOptions {
                value: false,
                server: Some("lobby".into()),
                expiry_secs: Some(7200),
            })
        );
        assert_eq!(
            parse_set_options(&["EXPIRY=1d12h", "Server=Survival", "TRUE"]),
            Ok(SetOptions {
                value: true,
                server: Some("Survival".into()),
                expiry_secs: Some(129_600),
            })
        );

        assert!(parse_set_options(&["true", "false"]).is_err());
        assert!(parse_set_options(&["server=a", "server=b"]).is_err());
        assert!(parse_set_options(&["expiry=1m", "expiry=2m"]).is_err());
        assert!(parse_set_options(&["server="]).is_err());
        assert!(parse_set_options(&["expiry=0s"]).is_err());
        assert!(parse_set_options(&["expiry=bad"]).is_err());
        assert!(parse_set_options(&["bogus"]).is_err());

        assert_eq!(parse_unset_options(&[]), Ok(None));
        assert_eq!(
            parse_unset_options(&["server=lobby"]),
            Ok(Some("lobby".into()))
        );
        assert!(parse_unset_options(&["server="]).is_err());
        assert!(parse_unset_options(&["true"]).is_err());
        assert!(parse_unset_options(&["server=a", "server=b"]).is_err());
    }

    #[test]
    fn formatting_user_and_group_info() {
        let now = 1_000_000;
        let user = User {
            uuid: Uuid::nil(),
            username: "notch".into(),
            primary_group: "default".into(),
            nodes: vec![
                Node {
                    key: "group.default".into(),
                    value: true,
                    server: None,
                    world: None,
                    expiry: None,
                },
                Node {
                    key: "group.staff".into(),
                    value: true,
                    server: None,
                    world: None,
                    expiry: None,
                },
                Node {
                    key: "sweep.command.send".into(),
                    value: true,
                    server: Some("lobby".into()),
                    world: None,
                    expiry: Some(now + 7200),
                },
                Node {
                    key: "sweep.command.alert".into(),
                    value: false,
                    server: None,
                    world: None,
                    expiry: None,
                },
            ],
        };
        let lines = format_user_info(&user, now);
        assert_eq!(lines[0], format!("User: notch ({})", Uuid::nil()));
        assert_eq!(lines[1], "Primary group: default");
        assert_eq!(lines[2], "Parents: default, staff");
        assert_eq!(lines[3], "Permissions:");
        assert_eq!(lines[4], "  sweep.command.alert = false");
        assert_eq!(
            lines[5],
            "  sweep.command.send = true (server=lobby, expires in 2h)"
        );

        let group = Group {
            name: "staff".into(),
            nodes: vec![
                Node {
                    key: "group.default".into(),
                    value: true,
                    server: None,
                    world: None,
                    expiry: None,
                },
                Node {
                    key: "sweep.command.glist".into(),
                    value: true,
                    server: None,
                    world: None,
                    expiry: Some(now - 5),
                },
            ],
        };
        let glines = format_group_info(&group, now);
        assert_eq!(glines[0], "Group: staff");
        assert_eq!(glines[1], "Parents: default");
        assert_eq!(glines[2], "Permissions:");
        assert_eq!(glines[3], "  sweep.command.glist = true (expired)");
    }

    #[test]
    fn suggestions_cases() {
        let groups = || {
            vec![
                "default".to_string(),
                "staff".to_string(),
                "vip".to_string(),
            ]
        };
        let online = vec!["Notch".to_string(), "Alex".to_string(), "Steve".to_string()];

        assert_eq!(
            suggest_with(groups, &online, &[""]),
            vec!["user", "group", "groups", "sync", "help"]
        );
        assert_eq!(
            suggest_with(groups, &online, &["GR"]),
            vec!["group", "groups"]
        );
        assert_eq!(
            suggest_with(groups, &online, &["user", ""]),
            vec!["Notch", "Alex", "Steve"]
        );
        assert_eq!(
            suggest_with(groups, &online, &["USER", "no"]),
            vec!["Notch"]
        );
        assert_eq!(
            suggest_with(groups, &online, &["user", "Notch", "p"]),
            vec!["permission", "parent"]
        );
        assert_eq!(
            suggest_with(groups, &online, &["user", "Notch", "parent", ""]),
            vec!["add", "remove", "set"]
        );
        assert_eq!(
            suggest_with(groups, &online, &["user", "Notch", "parent", "add", "S"]),
            vec!["staff"]
        );
        assert_eq!(
            suggest_with(groups, &online, &["user", "Notch", "parent", "set", ""]),
            vec!["default", "staff", "vip"]
        );
        assert_eq!(
            suggest_with(groups, &online, &["group", ""]),
            vec!["default", "staff", "vip"]
        );
        assert_eq!(
            suggest_with(groups, &online, &["group", "staff", ""]),
            vec![
                "create",
                "delete",
                "info",
                "permission",
                "parent",
                "meta",
                "setweight"
            ]
        );
        assert_eq!(
            suggest_with(groups, &online, &["user", "Notch", "meta", ""]),
            vec![
                "info",
                "setprefix",
                "setsuffix",
                "removeprefix",
                "removesuffix"
            ]
        );
        assert_eq!(
            suggest_with(groups, &online, &["group", "staff", "meta", "set"]),
            vec!["setprefix", "setsuffix"]
        );
        assert!(suggest_with(groups, &online, &["group", "staff", "setweight", ""]).is_empty());
        assert_eq!(
            suggest_with(groups, &online, &["group", "staff", "parent", ""]),
            vec!["add", "remove"]
        );
        assert_eq!(
            suggest_with(
                groups,
                &online,
                &["group", "staff", "parent", "remove", "v"]
            ),
            vec!["vip"]
        );
        assert_eq!(
            suggest_with(
                groups,
                &online,
                &["user", "Notch", "permission", "set", "sweep.test", ""]
            ),
            vec!["true", "false", "server=", "expiry="]
        );
        assert_eq!(
            suggest_with(
                groups,
                &online,
                &["group", "staff", "permission", "set", "sweep.test", "S"]
            ),
            vec!["server="]
        );
        assert_eq!(
            suggest_with(
                groups,
                &online,
                &[
                    "user",
                    "Notch",
                    "permission",
                    "set",
                    "sweep.test",
                    "true",
                    "server=lobby",
                    ""
                ]
            ),
            vec!["expiry="]
        );
        assert_eq!(
            suggest_with(
                groups,
                &online,
                &["user", "Notch", "permission", "unset", "sweep.test", ""]
            ),
            vec!["server="]
        );
        assert!(
            suggest_with(groups, &online, &["user", "Notch", "permission", "set", ""]).is_empty()
        );
        assert!(suggest_with(groups, &online, &["groups", ""]).is_empty());
    }

    async fn open_temp_perms() -> (TempDir, Permissions) {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("perms.db");
        let cfg = PermissionsConfig {
            storage: format!("sqlite:{}", db_path.display()),
            ..Default::default()
        };
        let perms = Permissions::open(&cfg, dir.path()).await.unwrap();
        (dir, perms)
    }

    #[tokio::test]
    async fn e2e_user_permission_set_info_unset() {
        let (_dir, perms) = open_temp_perms().await;
        let uuid = Uuid::new_v4();
        perms.load_user(uuid, "Notch").await.unwrap();

        let out = perm_command(
            &perms,
            &[
                "user",
                "Notch",
                "permission",
                "set",
                "Sweep.Command.Send",
                "true",
                "server=lobby",
                "expiry=2h",
            ],
        )
        .await;
        assert_eq!(out, vec!["Set sweep.command.send = true for notch."]);

        let info = perm_command(&perms, &["user", "Notch", "info"]).await;
        assert!(info.iter().any(|l| l.contains("notch")));
        assert!(
            info.iter()
                .any(|l| l.contains("sweep.command.send = true (server=lobby, expires in "))
        );

        let unset = perm_command(
            &perms,
            &[
                "user",
                "Notch",
                "permission",
                "unset",
                "sweep.command.send",
                "server=lobby",
            ],
        )
        .await;
        assert_eq!(unset, vec!["Unset sweep.command.send for notch."]);

        let unset_again = perm_command(
            &perms,
            &[
                "user",
                "Notch",
                "permission",
                "unset",
                "sweep.command.send",
                "server=lobby",
            ],
        )
        .await;
        assert!(unset_again[0].starts_with("Error: "));
    }

    #[tokio::test]
    async fn e2e_group_lifecycle_and_parents() {
        let (_dir, perms) = open_temp_perms().await;
        let uuid = Uuid::new_v4();
        perms.load_user(uuid, "Alex").await.unwrap();

        assert_eq!(
            perm_command(&perms, &["group", "staff", "create"]).await,
            vec!["Created group staff."]
        );
        assert_eq!(
            perm_command(&perms, &["group", "vip", "create"]).await,
            vec!["Created group vip."]
        );
        assert_eq!(
            perm_command(&perms, &["user", "Alex", "parent", "add", "staff"]).await,
            vec!["Added alex to group staff."]
        );

        let remove_primary =
            perm_command(&perms, &["user", "Alex", "parent", "remove", "default"]).await;
        assert!(remove_primary[0].starts_with("Error: "));
        assert!(remove_primary[0].contains("parent set"));

        let set_primary = perm_command(&perms, &["user", "Alex", "parent", "set", "vip"]).await;
        assert_eq!(set_primary, vec!["Set primary group of alex to vip."]);

        let info = perm_command(&perms, &["user", "Alex", "info"]).await;
        assert!(info.iter().any(|l| l == "Primary group: vip"));
        assert!(info.iter().any(|l| l == "Parents: vip"));

        let groups = perm_command(&perms, &["groups"]).await;
        assert!(groups.iter().any(|l| l.starts_with("staff ")));

        assert_eq!(
            perm_command(&perms, &["group", "staff", "delete"]).await,
            vec!["Deleted group staff."]
        );
    }

    #[tokio::test]
    async fn e2e_meta_and_setweight() {
        let (dir, perms) = open_temp_perms().await;
        let uuid = Uuid::new_v4();
        perms.load_user(uuid, "Notch").await.unwrap();

        assert_eq!(
            perm_command(&perms, &["group", "admin", "create"]).await,
            vec!["Created group admin."]
        );
        assert_eq!(
            perm_command(&perms, &["group", "admin", "setweight", "100"]).await,
            vec!["Set weight of group admin to 100."]
        );
        // Setting a new weight replaces any previous weight.* node on the group.
        assert_eq!(
            perm_command(&perms, &["group", "admin", "setweight", "200"]).await,
            vec!["Set weight of group admin to 200."]
        );
        let admin_group = perms.group("admin").unwrap();
        let weight_nodes: Vec<&str> = admin_group
            .nodes
            .iter()
            .filter(|n| n.key.starts_with("weight."))
            .map(|n| n.key.as_str())
            .collect();
        assert_eq!(weight_nodes, vec!["weight.200"]);

        // Group meta setprefix with quotes and escaped dots, plus replacing same priority.
        assert_eq!(
            perm_command(
                &perms,
                &[
                    "group",
                    "admin",
                    "meta",
                    "setprefix",
                    "100",
                    "\"&c[Old]",
                    "\""
                ],
            )
            .await,
            vec!["Set prefix (priority 100) for group admin to \"&c[Old] \"."]
        );
        assert_eq!(
            perm_command(
                &perms,
                &[
                    "group",
                    "admin",
                    "meta",
                    "setprefix",
                    "100",
                    "\"&c[Admin.]",
                    "\""
                ],
            )
            .await,
            vec!["Set prefix (priority 100) for group admin to \"&c[Admin.] \"."]
        );

        let ginfo = perm_command(&perms, &["group", "admin", "meta", "info"]).await;
        assert_eq!(
            ginfo,
            vec![
                "Group: admin",
                "Weight: 200",
                "Prefixes:",
                "  100: \"&c[Admin.] \"",
                "Suffixes: none",
            ]
        );

        // User inherits admin prefix/weight, adds own suffix, and writes LuckPerms escaped key to DB.
        assert_eq!(
            perm_command(&perms, &["user", "Notch", "parent", "set", "admin"]).await,
            vec!["Set primary group of notch to admin."]
        );
        assert_eq!(
            perm_command(
                &perms,
                &["user", "Notch", "meta", "setsuffix", "50", "&7[VIP]"]
            )
            .await,
            vec!["Set suffix (priority 50) for notch to \"&7[VIP]\"."]
        );
        assert_eq!(
            perm_command(
                &perms,
                &[
                    "user",
                    "Notch",
                    "meta",
                    "setprefix",
                    "10",
                    "\"&a[helper.]",
                    "\""
                ]
            )
            .await,
            vec!["Set prefix (priority 10) for notch to \"&a[helper.] \"."]
        );

        let uinfo = perm_command(&perms, &["user", "Notch", "meta", "info"]).await;
        assert_eq!(
            uinfo,
            vec![
                format!("User: notch ({uuid})"),
                "Primary group: admin".to_string(),
                "Weight: 200".to_string(),
                "Prefixes:".to_string(),
                "  100: \"&c[Admin.] \" (inherited from admin)".to_string(),
                "  10: \"&a[helper.] \"".to_string(),
                "Suffixes:".to_string(),
                "  50: \"&7[VIP]\"".to_string(),
            ]
        );

        // Verify the SQLite row key uses LuckPerms' escaped form.
        let pool =
            sqlx::AnyPool::connect(&format!("sqlite:{}", dir.path().join("perms.db").display()))
                .await
                .unwrap();
        let row_key: String = sqlx::query_scalar(
            "SELECT permission FROM luckperms_user_permissions WHERE uuid = ? AND permission LIKE 'prefix.%'",
        )
        .bind(uuid.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row_key, r"prefix.10.&a[helper\.] ");

        // Remove prefix and suffix.
        assert_eq!(
            perm_command(&perms, &["user", "Notch", "meta", "removeprefix", "10"]).await,
            vec!["Removed prefix (priority 10) from notch."]
        );
        assert_eq!(
            perm_command(&perms, &["user", "Notch", "meta", "removesuffix", "50"]).await,
            vec!["Removed suffix (priority 50) from notch."]
        );
        let remove_missing =
            perm_command(&perms, &["user", "Notch", "meta", "removesuffix", "50"]).await;
        assert!(remove_missing[0].starts_with("Error: "));
    }

    #[test]
    fn suggestions_check_and_sync() {
        let groups = || vec!["default".to_string(), "staff".to_string()];
        let online = vec!["Notch".to_string()];

        assert_eq!(suggest_with(groups, &online, &["sy"]), vec!["sync"]);
        assert!(suggest_with(groups, &online, &["sync", ""]).is_empty());

        assert_eq!(
            suggest_with(groups, &online, &["user", "Notch", "permission", ""]),
            vec!["set", "unset", "check"]
        );
        assert_eq!(
            suggest_with(groups, &online, &["group", "staff", "permission", ""]),
            vec!["set", "unset"]
        );
        assert_eq!(
            suggest_with(
                groups,
                &online,
                &["user", "Notch", "permission", "check", "sweep.test", ""]
            ),
            vec!["server="]
        );
        assert!(
            suggest_with(
                groups,
                &online,
                &[
                    "user",
                    "Notch",
                    "permission",
                    "check",
                    "sweep.test",
                    "server=lobby",
                    ""
                ]
            )
            .is_empty()
        );
    }

    #[tokio::test]
    async fn e2e_permission_check_explanations() {
        let (_dir, perms) = open_temp_perms().await;
        let uuid = Uuid::new_v4();
        perms.load_user(uuid, "Notch").await.unwrap();

        // Unset permission.
        let out = perm_command(
            &perms,
            &["user", "Notch", "permission", "check", "sweep.command.kick"],
        )
        .await;
        assert_eq!(
            out,
            vec![
                "Check sweep.command.kick for notch: unset",
                "  No matching node found.",
            ]
        );

        // Inherited wildcard from group.
        perm_command(&perms, &["group", "staff", "create"]).await;
        perm_command(
            &perms,
            &[
                "group",
                "staff",
                "permission",
                "set",
                "sweep.command.*",
                "true",
            ],
        )
        .await;
        perm_command(&perms, &["user", "Notch", "parent", "add", "staff"]).await;

        let out = perm_command(
            &perms,
            &["user", "Notch", "permission", "check", "sweep.command.kick"],
        )
        .await;
        assert_eq!(
            out,
            vec![
                "Check sweep.command.kick for notch: true",
                "  Matched wildcard node 'sweep.command.*' = true (inherited from group staff, global)",
            ]
        );

        // Negated, server-scoped, temporary direct user node.
        perm_command(
            &perms,
            &[
                "user",
                "Notch",
                "permission",
                "set",
                "sweep.command.kick",
                "false",
                "server=lobby",
                "expiry=2h",
            ],
        )
        .await;

        let out_lobby = perm_command(
            &perms,
            &[
                "user",
                "Notch",
                "permission",
                "check",
                "sweep.command.kick",
                "server=lobby",
            ],
        )
        .await;
        assert_eq!(
            out_lobby[0],
            "Check sweep.command.kick for notch (server=lobby): false"
        );
        assert!(
            out_lobby[1].starts_with(
                "  Matched node 'sweep.command.kick' = false (negated, direct user node, server=lobby, expires in "
            ),
            "unexpected detail: {}",
            out_lobby[1]
        );

        // Checking on a different server falls back to the inherited wildcard.
        let out_survival = perm_command(
            &perms,
            &[
                "user",
                "Notch",
                "permission",
                "check",
                "sweep.command.kick",
                "server=survival",
            ],
        )
        .await;
        assert_eq!(
            out_survival,
            vec![
                "Check sweep.command.kick for notch (server=survival): true",
                "  Matched wildcard node 'sweep.command.*' = true (inherited from group staff, global)",
            ]
        );

        // Works for offline (unloaded) users too.
        perms.unload_user(uuid);
        let out_offline = perm_command(
            &perms,
            &["user", "Notch", "permission", "check", "sweep.command.kick"],
        )
        .await;
        assert_eq!(out_offline[0], "Check sweep.command.kick for notch: true");

        // Group permission check is rejected.
        let bad_group = perm_command(
            &perms,
            &[
                "group",
                "staff",
                "permission",
                "check",
                "sweep.command.kick",
            ],
        )
        .await;
        assert!(bad_group[0].starts_with("Error: "));

        // Missing node argument is rejected.
        let missing = perm_command(&perms, &["user", "Notch", "permission", "check"]).await;
        assert!(missing[0].starts_with("Error: "));
    }

    #[tokio::test]
    async fn e2e_perm_sync_reloads_external_changes() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("perms.db");
        let cfg = PermissionsConfig {
            storage: format!("sqlite:{}", db_path.display()),
            ..Default::default()
        };
        let perms = Permissions::open(&cfg, dir.path()).await.unwrap();
        let other = Permissions::open(&cfg, dir.path()).await.unwrap();

        let uuid = Uuid::new_v4();
        perms.load_user(uuid, "Notch").await.unwrap();

        // Another process/proxy writes a new group and user permission directly to SQLite.
        other.create_group("mods").await.unwrap();
        other
            .set_group_node("mods", Node::new("sweep.command.kick"))
            .await
            .unwrap();
        other.set_primary_group(uuid, "mods").await.unwrap();

        // Before sync, cached state doesn't see the change yet.
        assert_eq!(
            perms.check(uuid, "sweep.command.kick", None),
            Tristate::Undefined
        );

        // Extra arguments to `perm sync` are rejected.
        let bad = perm_command(&perms, &["sync", "extra"]).await;
        assert!(bad[0].starts_with("Error: "));

        // `perm sync` immediately reloads from SQL storage.
        let out = perm_command(&perms, &["sync"]).await;
        assert_eq!(out, vec!["Synced permissions from storage."]);
        assert_eq!(
            perms.check(uuid, "sweep.command.kick", None),
            Tristate::True
        );
    }
}
