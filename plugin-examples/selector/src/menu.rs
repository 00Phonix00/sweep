//! Pure menu-building, text formatting, and click-decision logic for `selector`.

use sweep_pdk::{Menu, MenuItem, ServerInfo, Title};

use crate::config::{Config, ServerEntry, WelcomeConfig};

pub const MENU_ID: &str = "servers";

/// Outcome of a player clicking a slot in the server selector menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClickDecision {
    /// Slot is empty or out of bounds; do nothing.
    Ignore,
    /// Player clicked the server they are already connected to.
    AlreadyHere,
    /// Player clicked another server and should be transferred there.
    Connect { server: String },
}

/// Formats welcome title/actionbar strings (`{server}`, `{player}`).
pub fn format_welcome_text(template: &str, player_name: &str, server: &str) -> String {
    template
        .replace("{server}", server)
        .replace("{player}", player_name)
}

/// Builds the welcome [`Title`] from `welcome` config if enabled and non-empty.
pub fn build_welcome_title(
    welcome: &WelcomeConfig,
    player_name: &str,
    server: &str,
) -> Option<Title> {
    if !welcome.title_enabled {
        return None;
    }
    let main = format_welcome_text(&welcome.title, player_name, server);
    let sub = format_welcome_text(&welcome.subtitle, player_name, server);
    if main.is_empty() && sub.is_empty() {
        return None;
    }
    let mut title = Title::new().times(welcome.fade_in, welcome.stay, welcome.fade_out);
    if !main.is_empty() {
        title = title.title(main);
    }
    if !sub.is_empty() {
        title = title.subtitle(sub);
    }
    Some(title)
}

fn format_server_text(template: &str, server_name: &str, players: usize, status: &str) -> String {
    template
        .replace("{server}", server_name)
        .replace("{players}", &players.to_string())
        .replace("{status}", status)
}

fn resolve_server_stats<'a>(
    cfg: &'a Config,
    server_name: &str,
    servers: &[ServerInfo],
) -> (usize, &'a str) {
    match servers
        .iter()
        .find(|info| info.name.eq_ignore_ascii_case(server_name))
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

/// Builds one [`MenuItem`] for `server_name` using live `servers` status and the player's current server.
pub fn build_server_item(
    cfg: &Config,
    server_name: &str,
    entry: &ServerEntry,
    servers: &[ServerInfo],
    current_server: Option<&str>,
) -> MenuItem {
    let (players, status) = resolve_server_stats(cfg, server_name, servers);
    let is_current = current_server.is_some_and(|s| s.eq_ignore_ascii_case(server_name));

    let mut lore: Vec<String> = entry
        .lore
        .iter()
        .map(|line| format_server_text(line, server_name, players, status))
        .collect();
    if is_current && !cfg.current_server_lore.is_empty() {
        lore.push(format_server_text(
            &cfg.current_server_lore,
            server_name,
            players,
            status,
        ));
    }

    let head = entry
        .head
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let mut item = if let Some(textures) = head {
        MenuItem::head(textures)
    } else {
        MenuItem::new(entry.item.as_str())
    };
    item = item
        .count(entry.count.clamp(1, 99))
        .lore(lore)
        .glow(if is_current {
            cfg.current_server_glow
        } else {
            entry.glow
        });
    if !entry.name.is_empty() {
        item = item.name(format_server_text(
            &entry.name,
            server_name,
            players,
            status,
        ));
    }
    item
}

/// Builds the full [`Menu`] for `gui_open`, skipping any entries whose slot exceeds `rows * 9 - 1`.
pub fn build_menu(cfg: &Config, servers: &[ServerInfo], current_server: Option<&str>) -> Menu {
    let mut menu = Menu::new(MENU_ID, cfg.title.as_str(), cfg.clamped_rows());
    let slot_count = cfg.slot_count();
    for (server_name, entry) in &cfg.servers {
        if entry.slot < slot_count {
            menu = menu.item(
                entry.slot,
                build_server_item(cfg, server_name, entry, servers, current_server),
            );
        }
    }
    menu
}

/// Builds `(slot, Some(item))` patches for refreshing an open menu with `gui_set`.
pub fn build_refresh_items(
    cfg: &Config,
    servers: &[ServerInfo],
    current_server: Option<&str>,
) -> Vec<(u8, Option<MenuItem>)> {
    let slot_count = cfg.slot_count();
    cfg.servers
        .iter()
        .filter(|(_, entry)| entry.slot < slot_count)
        .map(|(server_name, entry)| {
            (
                entry.slot,
                Some(build_server_item(
                    cfg,
                    server_name,
                    entry,
                    servers,
                    current_server,
                )),
            )
        })
        .collect()
}

/// Decides what action to take when a player clicks `slot` in the selector menu.
pub fn decide_click(cfg: &Config, current_server: Option<&str>, slot: u8) -> ClickDecision {
    let slot_count = cfg.slot_count();
    if slot >= slot_count {
        return ClickDecision::Ignore;
    }

    let Some((server_name, _)) = cfg.servers.iter().find(|(_, entry)| entry.slot == slot) else {
        return ClickDecision::Ignore;
    };

    if current_server.is_some_and(|cur| cur.eq_ignore_ascii_case(server_name)) {
        ClickDecision::AlreadyHere
    } else {
        ClickDecision::Connect {
            server: server_name.clone(),
        }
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
                players: 14,
            },
            ServerInfo {
                name: "survival".to_owned(),
                address: "127.0.0.1:25567".to_owned(),
                online: Some(false),
                players: 0,
            },
        ]
    }

    #[test]
    fn build_menu_populates_placeholders_and_marks_current_server() {
        let cfg = Config::default();
        let servers = sample_servers();
        let menu = build_menu(&cfg, &servers, Some("lobby"));

        assert_eq!(menu.id, "servers");
        assert_eq!(menu.title, "&8Servers");
        assert_eq!(menu.rows, 3);
        assert_eq!(menu.items.len(), 2);

        let (lobby_slot, lobby_item) = &menu.items[0];
        assert_eq!(*lobby_slot, 11);
        assert_eq!(lobby_item.item, "minecraft:compass");
        assert_eq!(lobby_item.name.as_deref(), Some("&b&lLobby"));
        assert!(lobby_item.glow);
        assert_eq!(
            lobby_item.lore,
            vec![
                "&7Main hub server",
                "",
                "&7Players: &f14",
                "&7Status: &aOnline",
                "&aYou are here",
            ]
        );

        let (surv_slot, surv_item) = &menu.items[1];
        assert_eq!(*surv_slot, 15);
        assert_eq!(surv_item.item, "minecraft:grass_block");
        assert!(!surv_item.glow);
        assert_eq!(
            surv_item.lore,
            vec![
                "&7Classic survival world",
                "",
                "&7Players: &f0",
                "&7Status: &cOffline",
            ]
        );
    }

    #[test]
    fn build_menu_handles_unknown_ping_and_refresh_items() {
        let cfg = Config::default();
        let servers = vec![ServerInfo {
            name: "lobby".to_owned(),
            address: "127.0.0.1:25566".to_owned(),
            online: None,
            players: 3,
        }];
        let refresh = build_refresh_items(&cfg, &servers, Some("survival"));
        assert_eq!(refresh.len(), 2);

        let lobby = refresh[0].1.as_ref().expect("lobby item");
        assert!(lobby.lore.contains(&"&7Players: &f3".to_owned()));
        assert!(lobby.lore.contains(&"&7Status: &7Checking...".to_owned()));
        assert!(!lobby.glow);

        let survival = refresh[1].1.as_ref().expect("survival item");
        assert!(survival.glow);
        assert_eq!(
            survival.lore.last().map(String::as_str),
            Some("&aYou are here")
        );
    }

    #[test]
    fn click_decisions_cover_connect_already_here_and_empty_slots() {
        let cfg = Config::default();

        assert_eq!(
            decide_click(&cfg, Some("lobby"), 11),
            ClickDecision::AlreadyHere
        );
        assert_eq!(
            decide_click(&cfg, Some("LOBBY"), 11),
            ClickDecision::AlreadyHere
        );
        assert_eq!(
            decide_click(&cfg, Some("lobby"), 15),
            ClickDecision::Connect {
                server: "survival".to_owned(),
            }
        );
        assert_eq!(decide_click(&cfg, Some("lobby"), 0), ClickDecision::Ignore);
        assert_eq!(decide_click(&cfg, Some("lobby"), 99), ClickDecision::Ignore);
    }

    #[test]
    fn welcome_title_formats_and_respects_disabled_flag() {
        let mut welcome = WelcomeConfig::default();
        let title = build_welcome_title(&welcome, "Notch", "lobby").expect("enabled title");
        assert_eq!(title.title.as_deref(), Some("&blobby"));
        assert_eq!(title.subtitle.as_deref(), Some("&7Welcome!"));
        assert_eq!(title.fade_in, Some(10));
        assert_eq!(title.stay, Some(70));
        assert_eq!(title.fade_out, Some(20));

        welcome.title_enabled = false;
        assert!(build_welcome_title(&welcome, "Notch", "lobby").is_none());
    }

    #[test]
    fn server_entry_with_head_builds_player_head_item() {
        let mut cfg = Config::default();
        cfg.servers.insert(
            "skyblock".to_owned(),
            ServerEntry {
                slot: 13,
                item: "minecraft:compass".to_owned(),
                count: 1,
                name: "&bSkyblock".to_owned(),
                lore: vec!["&7Players: {players}".to_owned()],
                glow: false,
                head: Some("  eyJ0ZXh0dXJlcyI6e319  ".to_owned()),
            },
        );
        let menu = build_menu(&cfg, &sample_servers(), None);
        let (_, skyblock) = menu
            .items
            .iter()
            .find(|(slot, _)| *slot == 13)
            .expect("skyblock slot");
        assert_eq!(skyblock.item, "player_head");
        assert_eq!(skyblock.head.as_deref(), Some("eyJ0ZXh0dXJlcyI6e319"));
        assert_eq!(skyblock.head_player, None);
    }
}
