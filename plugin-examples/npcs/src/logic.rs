//! Pure hologram rendering, action decision, cooldown, and command logic for `npcs`.

use std::collections::HashMap;

use sweep_pdk::{Npc, Position, ServerInfo};

use crate::config::{ActionKind, Config, MAX_HOLOGRAM_LINES, MAX_NPC_ID_LEN, NpcEntry};

/// Action to execute when a player clicks an NPC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClickAction {
    None,
    SendServer(String),
    Message(String),
    ConsoleCommand(String),
}

/// Parsed `/npc` subcommands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NpcCommand {
    Create { id: String, target: String },
    Remove { id: String },
    List,
    Skin { id: String, player: String },
    Reload,
}

/// Returns `true` if any hologram line contains `{players}` or `{status}`.
pub fn uses_dynamic_placeholders(lines: &[String]) -> bool {
    lines
        .iter()
        .any(|line| line.contains("{players}") || line.contains("{status}"))
}

/// Returns the server name whose player count and status are displayed by `entry`'s hologram.
pub fn hologram_target(entry: &NpcEntry) -> &str {
    entry.target.as_deref().unwrap_or(&entry.server)
}

fn resolve_server_stats<'a>(
    cfg: &'a Config,
    target_server: Option<&str>,
    servers: &[ServerInfo],
) -> (usize, &'a str) {
    let Some(name) = target_server.filter(|s| !s.is_empty()) else {
        return (0, cfg.status_unknown.as_str());
    };
    match servers
        .iter()
        .find(|info| info.name.eq_ignore_ascii_case(name))
    {
        Some(info) => {
            let status = match info.online {
                Some(true) => cfg.status_online.as_str(),
                Some(false) => cfg.status_offline.as_str(),
                None => cfg.status_unknown.as_str(),
            };
            (info.players, status)
        }
        None => (0, cfg.status_offline.as_str()),
    }
}

/// Renders hologram lines by replacing `{players}` and `{status}` for `target_server`.
///
/// Clamps to Sweep's maximum of 8 lines and strips embedded newlines within a line.
pub fn render_hologram(
    lines: &[String],
    target_server: Option<&str>,
    servers: &[ServerInfo],
    cfg: &Config,
) -> Vec<String> {
    let (players, status) = resolve_server_stats(cfg, target_server, servers);
    let players_str = players.to_string();
    lines
        .iter()
        .take(MAX_HOLOGRAM_LINES)
        .map(|line| {
            line.replace("{players}", &players_str)
                .replace("{status}", status)
                .replace(['\r', '\n'], "")
        })
        .collect()
}

/// Converts a configured or stored [`NpcEntry`] into a `sweep_pdk::Npc` creation request.
pub fn to_pdk_npc(id: &str, entry: &NpcEntry, rendered_hologram: Vec<String>) -> Npc {
    let mut npc = Npc::new(id, &entry.server)
        .position(entry.x, entry.y, entry.z)
        .rotation(entry.yaw, entry.pitch)
        .look_at_players(entry.look_at_players);
    if let Some(world) = entry.world.as_deref().filter(|w| !w.is_empty()) {
        npc = npc.world(world);
    }
    if let Some(skin) = &entry.skin
        && !skin.value.is_empty()
        && !skin.signature.is_empty()
    {
        npc = npc.skin(&skin.value, &skin.signature);
    } else if let Some(player) = entry.skin_player.as_deref().filter(|p| !p.is_empty()) {
        npc = npc.skin_player(player);
    }
    if !rendered_hologram.is_empty() {
        npc = npc.hologram(rendered_hologram);
    }
    npc
}

/// Resolves what clicking `entry` should do for `player_name`.
pub fn decide_click_action(entry: &NpcEntry, player_name: &str) -> ClickAction {
    match entry.action {
        Some(ActionKind::Server) => match entry.target.as_deref().filter(|s| !s.is_empty()) {
            Some(target) => ClickAction::SendServer(target.to_owned()),
            None => ClickAction::None,
        },
        Some(ActionKind::Message) => match entry.text.as_deref().filter(|s| !s.is_empty()) {
            Some(text) => ClickAction::Message(text.replace("{player}", player_name)),
            None => ClickAction::None,
        },
        Some(ActionKind::Command) => match entry.command.as_deref().filter(|s| !s.is_empty()) {
            Some(cmd) => ClickAction::ConsoleCommand(cmd.replace("{player}", player_name)),
            None => ClickAction::None,
        },
        None => ClickAction::None,
    }
}

/// Enforces a per-player click cooldown in milliseconds.
///
/// Returns `true` and records `now_ms` if the click is allowed; returns `false` if throttled.
pub fn check_and_record_cooldown(
    last_clicks: &mut HashMap<String, u64>,
    player_uuid: &str,
    now_ms: u64,
    cooldown_ms: u64,
) -> bool {
    if cooldown_ms > 0
        && let Some(&last_ms) = last_clicks.get(player_uuid)
        && now_ms.saturating_sub(last_ms) < cooldown_ms
    {
        return false;
    }
    last_clicks.insert(player_uuid.to_owned(), now_ms);
    true
}

/// Validates an NPC id against Sweep's 1..=64 char requirement.
pub fn validate_npc_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > MAX_NPC_ID_LEN {
        return Err(format!(
            "&cNPC id must be between 1 and {MAX_NPC_ID_LEN} characters."
        ));
    }
    Ok(())
}

/// Parses `/npc <subcommand> ...` arguments into a typed [`NpcCommand`].
pub fn parse_npc_command(args: &[String]) -> Result<NpcCommand, String> {
    let usage = "&eUsage: &f/npc <create|remove|list|skin|reload>";
    let Some(sub) = args.first() else {
        return Err(usage.to_owned());
    };
    match sub.to_ascii_lowercase().as_str() {
        "create" => {
            if args.len() != 3 {
                return Err("&eUsage: &f/npc create <id> <server>".to_owned());
            }
            validate_npc_id(&args[1])?;
            Ok(NpcCommand::Create {
                id: args[1].clone(),
                target: args[2].clone(),
            })
        }
        "remove" => {
            if args.len() != 2 {
                return Err("&eUsage: &f/npc remove <id>".to_owned());
            }
            Ok(NpcCommand::Remove {
                id: args[1].clone(),
            })
        }
        "list" => {
            if args.len() != 1 {
                return Err("&eUsage: &f/npc list".to_owned());
            }
            Ok(NpcCommand::List)
        }
        "skin" => {
            if args.len() != 3 {
                return Err("&eUsage: &f/npc skin <id> <player>".to_owned());
            }
            Ok(NpcCommand::Skin {
                id: args[1].clone(),
                player: args[2].clone(),
            })
        }
        "reload" => {
            if args.len() != 1 {
                return Err("&eUsage: &f/npc reload".to_owned());
            }
            Ok(NpcCommand::Reload)
        }
        _ => Err(usage.to_owned()),
    }
}

/// Builds an [`NpcEntry`] at `pos` facing the sender's yaw that sends clickers to `target_server`.
pub fn build_in_game_npc(id: &str, target_server: &str, pos: &Position) -> NpcEntry {
    NpcEntry {
        server: pos.server.clone(),
        world: pos.world.clone(),
        x: pos.x,
        y: pos.y,
        z: pos.z,
        yaw: pos.yaw,
        pitch: 0.0,
        skin: None,
        skin_player: None,
        hologram: vec![
            format!("&b&l{id}"),
            "&7Players: &f{players}".to_owned(),
            "&7Status: {status}".to_owned(),
            "&eClick to play!".to_owned(),
        ],
        look_at_players: true,
        action: Some(ActionKind::Server),
        target: Some(target_server.to_owned()),
        text: None,
        command: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_servers() -> Vec<ServerInfo> {
        vec![
            ServerInfo {
                name: "lobby".to_owned(),
                address: "127.0.0.1:25566".to_owned(),
                online: Some(true),
                players: 4,
            },
            ServerInfo {
                name: "survival".to_owned(),
                address: "127.0.0.1:25567".to_owned(),
                online: Some(true),
                players: 18,
            },
            ServerInfo {
                name: "creative".to_owned(),
                address: "127.0.0.1:25568".to_owned(),
                online: Some(false),
                players: 0,
            },
            ServerInfo {
                name: "pending".to_owned(),
                address: "127.0.0.1:25569".to_owned(),
                online: None,
                players: 0,
            },
        ]
    }

    #[test]
    fn placeholder_detection_and_hologram_rendering() {
        let cfg = Config::default();
        let servers = sample_servers();

        assert!(uses_dynamic_placeholders(&[
            "&aSurvival".into(),
            "&7{players} online".into()
        ]));
        assert!(uses_dynamic_placeholders(&["{status}".into()]));
        assert!(!uses_dynamic_placeholders(&[
            "&bGuide".into(),
            "&7Click me".into()
        ]));

        let lines = vec![
            "&a&lSurvival".to_owned(),
            "&7Players: &f{players}".to_owned(),
            "&7Status: {status}".to_owned(),
        ];

        assert_eq!(
            render_hologram(&lines, Some("Survival"), &servers, &cfg),
            vec!["&a&lSurvival", "&7Players: &f18", "&7Status: &aOnline"]
        );
        assert_eq!(
            render_hologram(&lines, Some("creative"), &servers, &cfg),
            vec!["&a&lSurvival", "&7Players: &f0", "&7Status: &cOffline"]
        );
        assert_eq!(
            render_hologram(&lines, Some("pending"), &servers, &cfg),
            vec!["&a&lSurvival", "&7Players: &f0", "&7Status: &7Checking..."]
        );
        assert_eq!(
            render_hologram(&lines, Some("missing"), &servers, &cfg),
            vec!["&a&lSurvival", "&7Players: &f0", "&7Status: &cOffline"]
        );

        let too_many: Vec<String> = (1..=10).map(|i| format!("line\n{i}")).collect();
        let rendered = render_hologram(&too_many, Some("survival"), &servers, &cfg);
        assert_eq!(rendered.len(), MAX_HOLOGRAM_LINES);
        assert_eq!(rendered[0], "line1");
        assert_eq!(rendered[7], "line8");
    }

    #[test]
    fn action_decisions_cover_all_variants() {
        let server_npc = NpcEntry {
            action: Some(ActionKind::Server),
            target: Some("survival".to_owned()),
            ..NpcEntry::default()
        };
        assert_eq!(
            decide_click_action(&server_npc, "Notch"),
            ClickAction::SendServer("survival".to_owned())
        );

        let message_npc = NpcEntry {
            action: Some(ActionKind::Message),
            text: Some("&eHello, &f{player}&e!".to_owned()),
            ..NpcEntry::default()
        };
        assert_eq!(
            decide_click_action(&message_npc, "Notch"),
            ClickAction::Message("&eHello, &fNotch&e!".to_owned())
        );

        let command_npc = NpcEntry {
            action: Some(ActionKind::Command),
            command: Some("send {player} survival".to_owned()),
            ..NpcEntry::default()
        };
        assert_eq!(
            decide_click_action(&command_npc, "Notch"),
            ClickAction::ConsoleCommand("send Notch survival".to_owned())
        );

        let empty_npc = NpcEntry::default();
        assert_eq!(decide_click_action(&empty_npc, "Notch"), ClickAction::None);

        let missing_target = NpcEntry {
            action: Some(ActionKind::Server),
            target: Some(String::new()),
            ..NpcEntry::default()
        };
        assert_eq!(
            decide_click_action(&missing_target, "Notch"),
            ClickAction::None
        );
    }

    #[test]
    fn cooldown_enforces_interval_per_player() {
        let mut clicks = HashMap::new();
        assert!(check_and_record_cooldown(&mut clicks, "p1", 10_000, 1000));
        assert!(!check_and_record_cooldown(&mut clicks, "p1", 10_500, 1000));
        assert!(!check_and_record_cooldown(&mut clicks, "p1", 10_999, 1000));
        assert!(check_and_record_cooldown(&mut clicks, "p2", 10_500, 1000));
        assert!(check_and_record_cooldown(&mut clicks, "p1", 11_000, 1000));
    }

    #[test]
    fn command_parsing_and_in_game_npc_builder() {
        let s = |vals: &[&str]| vals.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();

        assert_eq!(
            parse_npc_command(&s(&["create", "skyblock", "skyblock"])),
            Ok(NpcCommand::Create {
                id: "skyblock".into(),
                target: "skyblock".into()
            })
        );
        assert_eq!(
            parse_npc_command(&s(&["remove", "skyblock"])),
            Ok(NpcCommand::Remove {
                id: "skyblock".into()
            })
        );
        assert_eq!(parse_npc_command(&s(&["list"])), Ok(NpcCommand::List));
        assert_eq!(
            parse_npc_command(&s(&["skin", "skyblock", "Notch"])),
            Ok(NpcCommand::Skin {
                id: "skyblock".into(),
                player: "Notch".into()
            })
        );
        assert_eq!(parse_npc_command(&s(&["reload"])), Ok(NpcCommand::Reload));

        assert!(parse_npc_command(&[]).is_err());
        assert!(parse_npc_command(&s(&["tp", "skyblock"])).is_err());
        assert!(parse_npc_command(&s(&["create", "only_id"])).is_err());

        let long_id = "a".repeat(MAX_NPC_ID_LEN + 1);
        assert!(parse_npc_command(&s(&["create", &long_id, "survival"])).is_err());

        let pos = Position {
            server: "lobby".to_owned(),
            world: Some("minecraft:overworld".to_owned()),
            x: 10.5,
            y: 65.0,
            z: -3.25,
            yaw: 135.0,
            pitch: -12.0,
        };
        let entry = build_in_game_npc("skyblock", "skyblock", &pos);
        assert_eq!(entry.server, "lobby");
        assert_eq!(entry.world.as_deref(), Some("minecraft:overworld"));
        assert_eq!((entry.x, entry.y, entry.z), (10.5, 65.0, -3.25));
        assert_eq!(entry.yaw, 135.0);
        assert_eq!(entry.pitch, 0.0);
        assert_eq!(entry.action, Some(ActionKind::Server));
        assert_eq!(entry.target.as_deref(), Some("skyblock"));
        assert!(uses_dynamic_placeholders(&entry.hologram));
    }
}
