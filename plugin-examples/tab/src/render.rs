//! Pure HUD update builders converting config and player snapshots into PDK template updates.

use std::collections::HashSet;

use sweep_pdk::{
    Animation, BossBarUpdate, HudSettings, NameTagUpdate, Player, SidebarUpdate, TabUpdate,
};

use crate::config::{BossBarConfig, Config, MAX_SIDEBAR_LINES, MIN_REFRESH_MS};

/// Global `"*"` defaults and settings applied on startup and `/tab reload`.
#[derive(Clone, Debug, PartialEq)]
pub struct GlobalHud {
    pub settings: HudSettings,
    pub tab: TabUpdate,
    pub nametag: NameTagUpdate,
    pub bossbars: Vec<BossBarUpdate>,
    pub sidebar: SidebarUpdate,
}

/// Batched per-player HUD overrides (used for both `connected` and reload chunks).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BatchedUpdates {
    pub tab: Vec<TabUpdate>,
    pub bossbars: Vec<BossBarUpdate>,
    pub sidebar: Vec<SidebarUpdate>,
}

/// Builds `hud_settings` from `config` so Sweep renders time, date, and animations natively.
pub fn build_hud_settings(config: &Config) -> HudSettings {
    let animations = config
        .animations
        .iter()
        .map(|(name, anim)| {
            (
                name.clone(),
                Animation::new(anim.interval_ms.max(MIN_REFRESH_MS), anim.frames.clone()),
            )
        })
        .collect();

    HudSettings::new()
        .refresh_ms(config.refresh_ms.max(MIN_REFRESH_MS))
        .utc_offset_minutes(config.utc_offset_minutes)
        .time_format(config.time_format.clone())
        .date_format(config.date_format.clone())
        .animations(animations)
}

/// Builds `hud_settings` and `"*"` default updates for `tab`, `bossbar`, and `sidebar`.
///
/// When `prev` is provided (on `/tab reload`), any boss bar that was previously an active
/// `"*"` default and is no longer one gets a `remove("*")` entry.
pub fn build_global_hud(config: &Config, prev: Option<&Config>) -> GlobalHud {
    let settings = build_hud_settings(config);

    let mut tab = TabUpdate::new("*");
    if config.header_footer.enabled {
        tab = apply_lines(tab, &config.header_footer.header, true);
        tab = apply_lines(tab, &config.header_footer.footer, false);
    } else {
        tab = tab.clear_header().clear_footer();
    }

    if config.tablist.enabled {
        tab = tab.display(&config.tablist.format);
        tab = if config.tablist.sort_by_weight {
            tab.order_template("%weight%")
        } else {
            tab.clear_order()
        };
    } else {
        tab = tab.clear_display().clear_order();
    }

    let mut active_global_ids = HashSet::new();
    let mut bossbars = Vec::new();
    for bar in &config.bossbars {
        if is_active_global_bar(bar) {
            active_global_ids.insert(bar.id.as_str());
        }
    }

    if let Some(old_cfg) = prev {
        let mut removed_ids = HashSet::new();
        for old_bar in &old_cfg.bossbars {
            if is_active_global_bar(old_bar)
                && !active_global_ids.contains(old_bar.id.as_str())
                && removed_ids.insert(old_bar.id.as_str())
            {
                bossbars.push(BossBarUpdate::remove("*", &old_bar.id));
            }
        }
    }

    for bar in &config.bossbars {
        if is_active_global_bar(bar) {
            bossbars.push(build_bossbar_show("*", bar));
        }
    }

    let sidebar = if config.sidebar.enabled {
        let lines = config
            .sidebar
            .lines
            .iter()
            .take(MAX_SIDEBAR_LINES)
            .cloned()
            .collect();
        SidebarUpdate::show("*", &config.sidebar.title, lines)
    } else {
        SidebarUpdate::remove("*")
    };

    let nametag = if config.nametags.enabled {
        let mut update = NameTagUpdate::new("*");
        if config.nametags.prefix.is_empty() {
            update = update.clear_prefix();
        } else {
            update = update.prefix(&config.nametags.prefix);
        }
        if config.nametags.suffix.is_empty() {
            update = update.clear_suffix();
        } else {
            update = update.suffix(&config.nametags.suffix);
        }
        let color = config.nametags.color.trim();
        if color.is_empty() {
            update = update.clear_color();
        } else {
            update = update.color(color.to_ascii_lowercase());
        }
        update
    } else {
        NameTagUpdate::new("*")
            .clear_prefix()
            .clear_suffix()
            .clear_color()
            .clear_visible()
    };

    GlobalHud {
        settings,
        tab,
        nametag,
        bossbars,
        sidebar,
    }
}

/// Builds the per-player updates sent on `Event::Connected` (one `tab`, one `sidebar`,
/// and one `bossbar` call when any server-filtered boss bars exist), all with `reset: true`.
pub fn build_connected_hud(config: &Config, player: &Player) -> BatchedUpdates {
    let server = player.server.as_deref().unwrap_or("");
    let tab = vec![build_player_tab_override(config, player)];

    let mut bossbars = Vec::new();
    for bar in &config.bossbars {
        if is_active_filtered_bar(bar) {
            if bar.matches_server(server) {
                bossbars.push(build_bossbar_show(&player.name, bar).reset());
            } else {
                bossbars.push(BossBarUpdate::update(&player.name, &bar.id).reset());
            }
        }
    }

    let sidebar = vec![if has_sidebar_override(config, server) {
        SidebarUpdate::remove(&player.name).reset()
    } else {
        SidebarUpdate::new(&player.name).reset()
    }];

    BatchedUpdates {
        tab,
        bossbars,
        sidebar,
    }
}

/// Returns `true` if `player` needs per-player override updates on `/tab reload`
/// (either because `new_cfg` defines overrides for their `(server, group)` or
/// because `old_cfg` did and those stale overrides must be reset).
pub fn needs_reload_override(new_cfg: &Config, old_cfg: &Config, player: &Player) -> bool {
    let server = player.server.as_deref().unwrap_or("");
    has_tab_override(new_cfg, server, &player.group)
        || has_tab_override(old_cfg, server, &player.group)
        || has_sidebar_override(new_cfg, server)
        || has_sidebar_override(old_cfg, server)
        || has_bossbar_override(new_cfg, server)
        || has_bossbar_override(old_cfg, server)
}

/// Builds batched per-player override updates for a chunk of online players during `/tab reload`.
pub fn build_reload_batch(
    new_cfg: &Config,
    old_cfg: &Config,
    players: &[Player],
) -> BatchedUpdates {
    let mut out = BatchedUpdates::default();

    for player in players {
        let server = player.server.as_deref().unwrap_or("");

        if has_tab_override(new_cfg, server, &player.group)
            || has_tab_override(old_cfg, server, &player.group)
        {
            out.tab.push(build_player_tab_override(new_cfg, player));
        }

        if has_sidebar_override(new_cfg, server) {
            out.sidebar
                .push(SidebarUpdate::remove(&player.name).reset());
        } else if has_sidebar_override(old_cfg, server) {
            out.sidebar.push(SidebarUpdate::new(&player.name).reset());
        }

        let mut handled_bar_ids: Vec<&str> = Vec::new();
        for bar in &new_cfg.bossbars {
            if !is_active_filtered_bar(bar) {
                continue;
            }
            if bar.matches_server(server) {
                handled_bar_ids.push(bar.id.as_str());
                out.bossbars
                    .push(build_bossbar_show(&player.name, bar).reset());
            } else if old_cfg_matched_filtered_bar(old_cfg, &bar.id, server) {
                handled_bar_ids.push(bar.id.as_str());
                out.bossbars
                    .push(BossBarUpdate::update(&player.name, &bar.id).reset());
            }
        }
        for old_bar in &old_cfg.bossbars {
            if is_active_filtered_bar(old_bar)
                && old_bar.matches_server(server)
                && !handled_bar_ids.contains(&old_bar.id.as_str())
            {
                handled_bar_ids.push(old_bar.id.as_str());
                out.bossbars
                    .push(BossBarUpdate::update(&player.name, &old_bar.id).reset());
            }
        }
    }

    out
}

fn build_player_tab_override(config: &Config, player: &Player) -> TabUpdate {
    let server = player.server.as_deref().unwrap_or("");
    let mut tab = TabUpdate::new(&player.name).reset();

    if config.header_footer.enabled
        && let Some(ov) = config.header_footer.servers.get(server)
    {
        if ov.enabled == Some(false) {
            tab = tab.clear_header().clear_footer();
        } else {
            if let Some(lines) = &ov.header {
                tab = apply_lines(tab, lines, true);
            }
            if let Some(lines) = &ov.footer {
                tab = apply_lines(tab, lines, false);
            }
        }
    }

    if config.tablist.enabled
        && let Some(fmt) = tablist_format_override(config, server, &player.group)
    {
        tab = tab.display(fmt);
    }

    tab
}

fn tablist_format_override<'a>(config: &'a Config, server: &str, group: &str) -> Option<&'a str> {
    config
        .tablist
        .groups
        .get(group)
        .and_then(|o| o.format.as_deref())
        .or_else(|| {
            config
                .tablist
                .servers
                .get(server)
                .and_then(|o| o.format.as_deref())
        })
}

fn apply_lines(tab: TabUpdate, lines: &[String], is_header: bool) -> TabUpdate {
    if lines.is_empty() {
        if is_header {
            tab.clear_header()
        } else {
            tab.clear_footer()
        }
    } else {
        let joined = lines.join("\n");
        if is_header {
            tab.header(joined)
        } else {
            tab.footer(joined)
        }
    }
}

fn build_bossbar_show(target: &str, bar: &BossBarConfig) -> BossBarUpdate {
    let progress = if bar.progress.is_nan() {
        1.0
    } else {
        bar.progress.clamp(0.0, 1.0)
    };
    BossBarUpdate::show(target, &bar.id, &bar.text)
        .progress(progress)
        .color(bar.color.into())
        .style(bar.style.into())
}

fn is_active_global_bar(bar: &BossBarConfig) -> bool {
    !bar.id.is_empty() && bar.enabled && bar.servers.is_empty()
}

fn is_active_filtered_bar(bar: &BossBarConfig) -> bool {
    !bar.id.is_empty() && bar.enabled && !bar.servers.is_empty()
}

fn has_tab_override(config: &Config, server: &str, group: &str) -> bool {
    (config.header_footer.enabled && config.header_footer.servers.contains_key(server))
        || (config.tablist.enabled && tablist_format_override(config, server, group).is_some())
}

fn has_sidebar_override(config: &Config, server: &str) -> bool {
    config.sidebar.enabled && config.sidebar.disabled_servers.iter().any(|s| s == server)
}

fn has_bossbar_override(config: &Config, server: &str) -> bool {
    config
        .bossbars
        .iter()
        .any(|b| is_active_filtered_bar(b) && b.matches_server(server))
}

fn old_cfg_matched_filtered_bar(old_cfg: &Config, id: &str, server: &str) -> bool {
    old_cfg
        .bossbars
        .iter()
        .any(|b| b.id == id && is_active_filtered_bar(b) && b.matches_server(server))
}

#[cfg(test)]
mod tests {
    use sweep_pdk::{BarColor, BarStyle, Order, Patch};

    use super::*;
    use crate::config::{
        AnimationConfig, BossBarConfig, ConfigBarColor, ConfigBarStyle, HeaderFooterOverride,
        TablistOverride,
    };

    fn make_player(name: &str, server: &str, group: &str) -> Player {
        Player {
            uuid: format!("uuid-{name}"),
            name: name.to_owned(),
            ip: "127.0.0.1".to_owned(),
            server: Some(server.to_owned()),
            protocol: 774,
            ping: Some(25),
            group: group.to_owned(),
            prefix: Some(format!("[{group}] ")),
            suffix: None,
            weight: 100,
        }
    }

    #[test]
    fn global_hud_passes_templates_and_hud_settings() {
        let mut cfg = Config {
            refresh_ms: 20, // clamped to 50
            utc_offset_minutes: 60,
            ..Config::default()
        };
        cfg.header_footer.header = vec!["Line 1 %player%".to_owned(), "Line 2".to_owned()];
        cfg.header_footer.footer = vec!["%time% %ping_colored%".to_owned()];
        cfg.tablist.format = "%prefix%%player%%suffix%".to_owned();
        cfg.tablist.sort_by_weight = true;
        cfg.sidebar.enabled = true;
        cfg.sidebar.title = "Title %online%".to_owned();
        cfg.sidebar.lines = (1..=20).map(|i| format!("L{i}")).collect();
        cfg.animations.insert(
            "title".to_owned(),
            AnimationConfig {
                interval_ms: 250,
                frames: vec!["A".to_owned(), "B".to_owned()],
            },
        );
        cfg.bossbars.push(BossBarConfig {
            enabled: true,
            id: "global".to_owned(),
            text: "Global %online%".to_owned(),
            color: ConfigBarColor::Yellow,
            style: ConfigBarStyle::Progress,
            progress: 1.0,
            servers: vec![],
        });
        cfg.bossbars.push(BossBarConfig {
            enabled: true,
            id: "lobby_only".to_owned(),
            text: "Lobby".to_owned(),
            servers: vec!["lobby".to_owned()],
            ..BossBarConfig::default()
        });

        let global = build_global_hud(&cfg, None);
        assert_eq!(global.settings.refresh_ms, Some(50));
        assert_eq!(global.settings.utc_offset_minutes, Some(60));
        assert_eq!(
            global
                .settings
                .animations
                .as_ref()
                .unwrap()
                .get("title")
                .unwrap(),
            &Animation::new(250, vec!["A".to_owned(), "B".to_owned()])
        );

        assert_eq!(global.tab.player, "*");
        assert!(!global.tab.reset);
        assert_eq!(
            global.tab.header,
            Patch::Set("Line 1 %player%\nLine 2".to_owned())
        );
        assert_eq!(
            global.tab.footer,
            Patch::Set("%time% %ping_colored%".to_owned())
        );
        assert_eq!(
            global.tab.display,
            Patch::Set("%prefix%%player%%suffix%".to_owned())
        );
        assert_eq!(
            global.tab.order,
            Patch::Set(Order::Template("%weight%".to_owned()))
        );
        assert_eq!(
            global.nametag,
            NameTagUpdate::new("*")
                .prefix("%prefix%")
                .suffix("%suffix%")
                .clear_color()
        );

        assert_eq!(global.bossbars.len(), 1);
        assert_eq!(
            global.bossbars[0],
            BossBarUpdate::show("*", "global", "Global %online%")
                .progress(1.0)
                .color(BarColor::Yellow)
                .style(BarStyle::Progress)
        );

        assert_eq!(global.sidebar.player, "*");
        assert_eq!(
            global.sidebar.title,
            Patch::Set("Title %online%".to_owned())
        );
        assert_eq!(global.sidebar.lines.len(), 15);
        assert_eq!(global.sidebar.lines[14], "L15");
    }

    #[test]
    fn global_hud_clears_disabled_features_and_removed_bars_on_reload() {
        let mut old_cfg = Config::default();
        old_cfg.bossbars.push(BossBarConfig {
            enabled: true,
            id: "old_global".to_owned(),
            text: "Hi".to_owned(),
            servers: vec![],
            ..BossBarConfig::default()
        });
        old_cfg.bossbars.push(BossBarConfig {
            enabled: true,
            id: "kept".to_owned(),
            text: "Kept".to_owned(),
            servers: vec![],
            ..BossBarConfig::default()
        });

        let mut new_cfg = Config::default();
        new_cfg.header_footer.enabled = false;
        new_cfg.tablist.enabled = false;
        new_cfg.nametags.enabled = false;
        new_cfg.sidebar.enabled = false;
        new_cfg.bossbars.push(BossBarConfig {
            enabled: true,
            id: "kept".to_owned(),
            text: "Kept v2".to_owned(),
            servers: vec![],
            ..BossBarConfig::default()
        });

        let global = build_global_hud(&new_cfg, Some(&old_cfg));
        assert_eq!(global.tab.header, Patch::Clear);
        assert_eq!(global.tab.footer, Patch::Clear);
        assert_eq!(global.tab.display, Patch::Clear);
        assert_eq!(global.tab.order, Patch::Clear);
        assert_eq!(
            global.nametag,
            NameTagUpdate::new("*")
                .clear_prefix()
                .clear_suffix()
                .clear_color()
                .clear_visible()
        );
        assert_eq!(global.sidebar, SidebarUpdate::remove("*"));
        assert_eq!(
            global.bossbars,
            vec![
                BossBarUpdate::remove("*", "old_global"),
                BossBarUpdate::show("*", "kept", "Kept v2")
                    .progress(1.0)
                    .color(BarColor::Purple)
                    .style(BarStyle::Progress),
            ]
        );
    }

    #[test]
    fn server_header_footer_disabled_clears_only_that_server() {
        let mut cfg = Config::default();
        cfg.header_footer.servers.insert(
            "minigame".to_owned(),
            HeaderFooterOverride {
                enabled: Some(false),
                header: Some(vec!["Ignored".to_owned()]),
                footer: None,
            },
        );

        let player = make_player("Alice", "minigame", "default");
        let hud = build_connected_hud(&cfg, &player);
        assert_eq!(hud.tab.len(), 1);
        assert!(hud.tab[0].reset);
        assert_eq!(hud.tab[0].header, Patch::Clear);
        assert_eq!(hud.tab[0].footer, Patch::Clear);
    }

    #[test]
    fn connected_hud_applies_overrides_and_resets() {
        let mut cfg = Config::default();
        cfg.header_footer.servers.insert(
            "lobby".to_owned(),
            HeaderFooterOverride {
                enabled: None,
                header: Some(vec!["LobbyH".to_owned()]),
                footer: None,
            },
        );
        cfg.tablist.groups.insert(
            "admin".to_owned(),
            TablistOverride {
                format: Some("&c%player%".to_owned()),
            },
        );
        cfg.tablist.servers.insert(
            "lobby".to_owned(),
            TablistOverride {
                format: Some("&7%player%".to_owned()),
            },
        );
        cfg.sidebar.enabled = true;
        cfg.sidebar.disabled_servers = vec!["minigame".to_owned()];
        cfg.bossbars.push(BossBarConfig {
            enabled: true,
            id: "hub_bar".to_owned(),
            text: "In Lobby".to_owned(),
            color: ConfigBarColor::Green,
            style: ConfigBarStyle::Notched10,
            progress: 1.5,
            servers: vec!["lobby".to_owned()],
        });

        let alice = make_player("Alice", "lobby", "admin");
        let alice_hud = build_connected_hud(&cfg, &alice);
        assert_eq!(alice_hud.tab.len(), 1);
        assert!(alice_hud.tab[0].reset);
        assert_eq!(alice_hud.tab[0].header, Patch::Set("LobbyH".to_owned()));
        assert_eq!(alice_hud.tab[0].footer, Patch::Keep);
        assert_eq!(
            alice_hud.tab[0].display,
            Patch::Set("&c%player%".to_owned())
        );
        assert_eq!(alice_hud.tab[0].order, Patch::Keep);
        assert_eq!(
            alice_hud.bossbars,
            vec![
                BossBarUpdate::show("Alice", "hub_bar", "In Lobby")
                    .progress(1.0)
                    .color(BarColor::Green)
                    .style(BarStyle::Notched10)
                    .reset()
            ]
        );
        assert_eq!(alice_hud.sidebar, vec![SidebarUpdate::new("Alice").reset()]);

        let bob = make_player("Bob", "minigame", "default");
        let bob_hud = build_connected_hud(&cfg, &bob);
        assert_eq!(bob_hud.tab, vec![TabUpdate::new("Bob").reset()]);
        assert_eq!(
            bob_hud.bossbars,
            vec![BossBarUpdate::update("Bob", "hub_bar").reset()]
        );
        assert_eq!(bob_hud.sidebar, vec![SidebarUpdate::remove("Bob").reset()]);
    }

    #[test]
    fn reload_batch_skips_unmodified_default_players_and_resets_removed_overrides() {
        let mut old_cfg = Config::default();
        old_cfg.sidebar.enabled = true;
        old_cfg.sidebar.disabled_servers = vec!["lobby".to_owned()];
        old_cfg.bossbars.push(BossBarConfig {
            enabled: true,
            id: "hub_bar".to_owned(),
            text: "Hub".to_owned(),
            servers: vec!["lobby".to_owned()],
            ..BossBarConfig::default()
        });

        let mut new_cfg = Config::default();
        new_cfg.sidebar.enabled = true;
        new_cfg.tablist.groups.insert(
            "admin".to_owned(),
            TablistOverride {
                format: Some("&c%player%".to_owned()),
            },
        );

        let plain = make_player("Plain", "survival", "default");
        let lobby_user = make_player("LobbyUser", "lobby", "default");
        let admin_user = make_player("AdminUser", "survival", "admin");

        assert!(!needs_reload_override(&new_cfg, &old_cfg, &plain));
        assert!(needs_reload_override(&new_cfg, &old_cfg, &lobby_user));
        assert!(needs_reload_override(&new_cfg, &old_cfg, &admin_user));

        let batch = build_reload_batch(&new_cfg, &old_cfg, &[lobby_user, admin_user]);
        assert_eq!(
            batch.tab,
            vec![TabUpdate::new("AdminUser").reset().display("&c%player%")]
        );
        assert_eq!(batch.sidebar, vec![SidebarUpdate::new("LobbyUser").reset()]);
        assert_eq!(
            batch.bossbars,
            vec![BossBarUpdate::update("LobbyUser", "hub_bar").reset()]
        );
    }

    #[test]
    fn global_nametag_applies_color_when_configured() {
        let mut cfg = Config::default();
        cfg.nametags.color = "Red".to_owned();
        cfg.nametags.suffix = String::new();
        let global = build_global_hud(&cfg, None);
        assert_eq!(
            global.nametag,
            NameTagUpdate::new("*")
                .prefix("%prefix%")
                .clear_suffix()
                .color("red")
        );
    }
}
