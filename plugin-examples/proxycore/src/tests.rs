use sweep_pdk::serde_json::{Value, json};
use sweep_pdk::testing::{MockHost, test_player, test_server};
use sweep_pdk::{Cancel, ClickAction, Event, LogLevel, Player, Response, TextComponent};

use crate::config::{Config, LinksConfig};
use crate::format::{LinkSegment, Placeholders, normalize_color, render_template, split_links};
use crate::{ProxyCorePlugin, reset_state};

fn player_on(name: &str, server: &str) -> Player {
    let mut p = test_player(name);
    p.server = Some(server.to_owned());
    p
}

fn component_calls(host: &MockHost) -> Vec<(String, Value)> {
    host.calls_for("message")
        .into_iter()
        .filter_map(|req| {
            let player = req.get("player")?.as_str()?.to_owned();
            let comp = req.get("component")?.clone();
            Some((player, comp))
        })
        .collect()
}

fn flatten_text(comp: &TextComponent) -> String {
    let mut out = String::new();
    if let Some(ref t) = comp.text {
        out.push_str(t);
    }
    for child in &comp.extra {
        out.push_str(&flatten_text(child));
    }
    out
}

fn flatten_json_text(val: &Value) -> String {
    let mut out = String::new();
    if let Some(t) = val.get("text").and_then(Value::as_str) {
        out.push_str(t);
    }
    if let Some(arr) = val.get("extra").and_then(Value::as_array) {
        for child in arr {
            out.push_str(&flatten_json_text(child));
        }
    }
    out
}

fn collect_open_urls(val: &Value, out: &mut Vec<(String, String, Option<String>, Option<bool>)>) {
    if let Some(click) = val.get("click")
        && click.get("action").and_then(Value::as_str) == Some("open_url")
    {
        let text = val
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let url = click
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let color = val.get("color").and_then(Value::as_str).map(str::to_owned);
        let underlined = val.get("underlined").and_then(Value::as_bool);
        out.push((text, url, color, underlined));
    }
    if let Some(arr) = val.get("extra").and_then(Value::as_array) {
        for child in arr {
            collect_open_urls(child, out);
        }
    }
}

// ------------------------------------------------------------------ config tests

#[test]
fn config_parses_hyphenated_keys_and_defaults() {
    let cfg: Config = sweep_pdk::serde_json::from_value(json!({})).expect("default config");
    assert_eq!(cfg, Config::default());
    assert_eq!(cfg.lobby.command_name, "lobby");
    assert_eq!(cfg.lobby.command_aliases, vec!["hub"]);
    assert_eq!(cfg.lobby.target_server, "lobby");
    assert_eq!(cfg.lobby.permission, "");
    assert!(cfg.chat.enabled);
    assert_eq!(cfg.chat.delay_seconds, 3);
    assert!(!cfg.chat.debug_cancellations);
    assert_eq!(
        cfg.chat.delay_bypass_permissions,
        vec!["proxycore.chat.bypass", "group.vip"]
    );
    assert!(cfg.chat.links.enabled);
    assert_eq!(cfg.chat.links.color, "blue");
    assert!(!cfg.chat.links.underline);
    assert_eq!(cfg.msg.command_name, "msg");
    assert_eq!(cfg.msg.command_aliases, vec!["tell", "w"]);
    assert_eq!(cfg.msg.reply_command_name, "reply");
    assert_eq!(cfg.msg.reply_command_aliases, vec!["r"]);

    let custom: Config = sweep_pdk::serde_json::from_value(json!({
        "lobby": {
            "command-name": "hub",
            "command-aliases": ["spawn", "l"],
            "target-server": "main-lobby",
            "permission": "proxycore.lobby"
        },
        "chat": {
            "enabled": true,
            "delay-seconds": 5,
            "delay-message": "<red>Slow down <delay>s!",
            "debug-cancellations": true,
            "delay-bypass-permissions": ["vip.chat"],
            "links": {
                "enabled": true,
                "color": "<#1874CD>",
                "underline": true
            }
        },
        "msg": {
            "command-name": "pm",
            "command-aliases": ["m"],
            "reply-command-name": "respond",
            "reply-command-aliases": ["re"],
            "format-sender": "<gray>To <player>: <message>",
            "format-receiver": "<gray>From <player>: <message>"
        }
    }))
    .expect("custom hyphenated config");

    assert_eq!(custom.lobby.command_name, "hub");
    assert_eq!(custom.lobby.command_aliases, vec!["spawn", "l"]);
    assert_eq!(custom.lobby.target_server, "main-lobby");
    assert_eq!(custom.lobby.permission, "proxycore.lobby");
    assert_eq!(custom.chat.delay_seconds, 5);
    assert!(custom.chat.debug_cancellations);
    assert_eq!(custom.chat.links.color, "<#1874CD>");
    assert!(custom.chat.links.underline);
    assert_eq!(custom.msg.command_name, "pm");
    assert_eq!(custom.msg.reply_command_aliases, vec!["re"]);
}

// ------------------------------------------------------------------ formatter tests

#[test]
fn minimessage_colors_hex_decorations_and_closing_tags() {
    let comp = render_template(
        "<red>A <bold>B</bold> <#112233>C</color> <color:#aabbcc><i>D</i></color><reset>E",
        &Placeholders::default(),
        None,
    );
    assert_eq!(flatten_text(&comp), "A B C DE");

    let children = &comp.extra;
    assert_eq!(children[0].text.as_deref(), Some("A "));
    assert_eq!(children[0].color.as_deref(), Some("red"));
    assert_eq!(children[0].bold, None);

    assert_eq!(children[1].text.as_deref(), Some("B"));
    assert_eq!(children[1].color.as_deref(), Some("red"));
    assert_eq!(children[1].bold, Some(true));

    assert_eq!(children[2].text.as_deref(), Some(" "));
    assert_eq!(children[2].color.as_deref(), Some("red"));
    assert_eq!(children[2].bold, None);

    assert_eq!(children[3].text.as_deref(), Some("C"));
    assert_eq!(children[3].color.as_deref(), Some("#112233"));

    assert_eq!(children[4].text.as_deref(), Some(" "));
    assert_eq!(children[4].color.as_deref(), Some("red"));

    assert_eq!(children[5].text.as_deref(), Some("D"));
    assert_eq!(children[5].color.as_deref(), Some("#aabbcc"));
    assert_eq!(children[5].italic, Some(true));

    assert_eq!(children[6].text.as_deref(), Some("E"));
    assert_eq!(children[6].color, None);
    assert_eq!(children[6].italic, None);
}

#[test]
fn minimessage_gradient_interpolates_hex_stops() {
    let comp = render_template(
        "<gradient:#ff0000:#0000ff><bold>ABC</bold></gradient>",
        &Placeholders::default(),
        None,
    );
    assert_eq!(flatten_text(&comp), "ABC");
    assert_eq!(comp.extra.len(), 3);
    assert_eq!(comp.extra[0].text.as_deref(), Some("A"));
    assert_eq!(comp.extra[0].color.as_deref(), Some("#ff0000"));
    assert_eq!(comp.extra[0].bold, Some(true));

    assert_eq!(comp.extra[1].text.as_deref(), Some("B"));
    assert_eq!(comp.extra[1].color.as_deref(), Some("#800080"));
    assert_eq!(comp.extra[1].bold, Some(true));

    assert_eq!(comp.extra[2].text.as_deref(), Some("C"));
    assert_eq!(comp.extra[2].color.as_deref(), Some("#0000ff"));
    assert_eq!(comp.extra[2].bold, Some(true));
}

#[test]
fn legacy_codes_and_hex_work_and_color_resets_decorations() {
    let comp = render_template(
        " &a&l<player> &2>> &#1874CD<message>",
        &Placeholders {
            player: "Steve",
            message: Some("Hello &c<red>raw"),
            server: "survival",
            delay: None,
        },
        None,
    );
    assert_eq!(flatten_text(&comp), " Steve >> Hello &c<red>raw");

    // `Steve` is green + bold
    let steve = comp
        .extra
        .iter()
        .find(|c| c.text.as_deref() == Some("Steve"))
        .expect("Steve span");
    assert_eq!(steve.color.as_deref(), Some("green"));
    assert_eq!(steve.bold, Some(true));

    // `>> ` is dark_green and NOT bold (legacy color code resets decorations)
    let arrow = comp
        .extra
        .iter()
        .find(|c| c.text.as_deref() == Some(">> "))
        .expect("arrow span");
    assert_eq!(arrow.color.as_deref(), Some("dark_green"));
    assert_eq!(arrow.bold, None);

    // User `<message>` is literal (no `&c` or `<red>` injection) and inherits `#1874cd`
    let msg = comp
        .extra
        .iter()
        .find(|c| c.text.as_deref() == Some("Hello &c<red>raw"))
        .expect("message span");
    assert_eq!(msg.color.as_deref(), Some("#1874cd"));
    assert_eq!(msg.bold, None);
}

#[test]
fn link_detection_and_url_normalization() {
    let segs = split_links(
        "Visit https://sweep.dev, http://example.org/a?b=1! Also www.rust-lang.org and google.com or (example.co.uk/path). Not 1.21.4 or a@b.com.",
    );
    let links: Vec<(&str, &str)> = segs
        .iter()
        .filter_map(|s| match s {
            LinkSegment::Link { display, url } => Some((*display, url.as_str())),
            LinkSegment::Plain(_) => None,
        })
        .collect();
    assert_eq!(
        links,
        vec![
            ("https://sweep.dev", "https://sweep.dev"),
            ("http://example.org/a?b=1", "http://example.org/a?b=1"),
            ("www.rust-lang.org", "https://www.rust-lang.org"),
            ("google.com", "https://google.com"),
            ("example.co.uk/path", "https://example.co.uk/path"),
        ]
    );

    // Rejoining preserves the exact original string losslessly
    let rejoined: String = segs
        .iter()
        .map(|s| match s {
            LinkSegment::Plain(t) => *t,
            LinkSegment::Link { display, .. } => *display,
        })
        .collect();
    assert_eq!(
        rejoined,
        "Visit https://sweep.dev, http://example.org/a?b=1! Also www.rust-lang.org and google.com or (example.co.uk/path). Not 1.21.4 or a@b.com."
    );
}

#[test]
fn link_color_normalization_and_rendering() {
    assert_eq!(normalize_color("<#1874CD>").as_deref(), Some("#1874cd"));
    assert_eq!(normalize_color("blue").as_deref(), Some("blue"));
    assert_eq!(normalize_color("<grey>").as_deref(), Some("gray"));

    let links_cfg = LinksConfig {
        enabled: true,
        color: "<#1874CD>".to_owned(),
        underline: true,
    };
    let comp = render_template(
        "&7<message>",
        &Placeholders {
            player: "Alex",
            message: Some("Check google.com!"),
            server: "lobby",
            delay: None,
        },
        Some(&links_cfg),
    );
    assert_eq!(flatten_text(&comp), "Check google.com!");
    let link_span = comp
        .extra
        .iter()
        .find(|c| c.click.is_some())
        .expect("clickable link component");
    assert_eq!(link_span.text.as_deref(), Some("google.com"));
    assert_eq!(link_span.color.as_deref(), Some("#1874cd"));
    assert_eq!(link_span.underlined, Some(true));
    let click = link_span.click.as_ref().unwrap();
    assert_eq!(click.action, ClickAction::OpenUrl);
    assert_eq!(click.value, "https://google.com");
}

// ------------------------------------------------------------------ manifest tests

#[test]
fn manifest_registers_commands_and_aliases_from_config() {
    reset_state();
    let mut host = MockHost::new().with_config(json!({
        "lobby": {
            "command-name": "lobby",
            "command-aliases": ["hub", "l"],
            "permission": "proxycore.lobby"
        },
        "msg": {
            "command-name": "msg",
            "command-aliases": ["tell", "w"],
            "reply-command-name": "reply",
            "reply-command-aliases": ["r"]
        }
    }));

    let manifest = host.manifest::<ProxyCorePlugin>();
    assert_eq!(manifest.name, "proxycore");
    assert_eq!(manifest.commands.len(), 3);

    let lobby_cmd = &manifest.commands[0];
    assert_eq!(lobby_cmd.name, "lobby");
    assert_eq!(lobby_cmd.aliases, vec!["hub", "l"]);
    // Must omit manifest permission so Sweep never prints a "No permission" message
    assert_eq!(lobby_cmd.permission, None);

    assert_eq!(manifest.commands[1].name, "msg");
    assert_eq!(manifest.commands[1].aliases, vec!["tell", "w"]);

    assert_eq!(manifest.commands[2].name, "reply");
    assert_eq!(manifest.commands[2].aliases, vec!["r"]);
}

// ------------------------------------------------------------------ /lobby tests

#[test]
fn lobby_sends_silently_and_handles_all_silent_edge_cases() {
    reset_state();
    let alice = player_on("Alice", "survival");
    let bob = player_on("Bob", "lobby");
    let mut lobby_srv = test_server("lobby");
    lobby_srv.online = Some(true);

    let mut host = MockHost::new()
        .with_players([alice.clone(), bob.clone()])
        .with_server(lobby_srv)
        .with_config(json!({
            "lobby": {
                "command-name": "lobby",
                "command-aliases": ["hub"],
                "target-server": "lobby",
                "permission": "proxycore.lobby"
            }
        }));

    // 1. Missing permission -> strictly silent, no send
    let resp = host.dispatch::<ProxyCorePlugin>(Event::Command {
        player: Some(alice.clone()),
        command: "lobby".into(),
        args: vec![],
    });
    assert!(resp.is_none());
    assert!(host.sent_servers().is_empty());
    assert!(host.messages().is_empty());
    assert!(component_calls(&host).is_empty());

    // 2. With permission via alias `/hub` -> sends silently
    let mut host = host.with_permission("Alice", "proxycore.lobby");
    let resp = host.dispatch::<ProxyCorePlugin>(Event::Command {
        player: Some(alice.clone()),
        command: "hub".into(),
        args: vec![],
    });
    assert!(resp.is_none());
    assert_eq!(
        host.sent_servers(),
        vec![(alice.uuid.clone(), "lobby".into())]
    );
    assert!(host.messages().is_empty());
    assert!(component_calls(&host).is_empty());

    // 3. Already on target server -> strictly silent, no send
    host.clear_recorded();
    let mut host = host.with_permission("Bob", "proxycore.lobby");
    let resp = host.dispatch::<ProxyCorePlugin>(Event::Command {
        player: Some(bob),
        command: "lobby".into(),
        args: vec![],
    });
    assert!(resp.is_none());
    assert!(host.sent_servers().is_empty());
    assert!(host.messages().is_empty());
    assert!(component_calls(&host).is_empty());

    // 4. Target server offline -> strictly silent, no send
    reset_state();
    let mut offline_lobby = test_server("lobby");
    offline_lobby.online = Some(false);
    let mut host = MockHost::new()
        .with_player(alice.clone())
        .with_server(offline_lobby);
    let resp = host.dispatch::<ProxyCorePlugin>(Event::Command {
        player: Some(alice),
        command: "lobby".into(),
        args: vec![],
    });
    assert!(resp.is_none());
    assert!(host.sent_servers().is_empty());
    assert!(host.messages().is_empty());
    assert!(component_calls(&host).is_empty());
}

// ------------------------------------------------------------------ global chat tests

#[test]
fn global_chat_formats_links_enforces_delay_bypass_and_debug_log() {
    reset_state();
    let alice = player_on("Alice", "survival");
    let vip = player_on("VipUser", "survival");

    let mut host = MockHost::new()
        .with_players([alice.clone(), vip.clone()])
        .with_permission("VipUser", "group.vip")
        .with_time_ms(10_000)
        .with_config(json!({
            "chat": {
                "enabled": true,
                "delay-seconds": 3,
                "debug-cancellations": true
            }
        }));

    // 1. First chat message broadcasts component with clickable link and cancels backend chat
    let resp = host.dispatch::<ProxyCorePlugin>(Event::Chat {
        player: alice.clone(),
        message: "check google.com now".into(),
    });
    assert_eq!(resp, Some(Response::cancel_chat()));
    let comps = component_calls(&host);
    assert_eq!(comps.len(), 1);
    assert_eq!(comps[0].0, "*");
    assert_eq!(
        flatten_json_text(&comps[0].1),
        " Alice >> check google.com now"
    );
    let mut urls = Vec::new();
    collect_open_urls(&comps[0].1, &mut urls);
    assert_eq!(
        urls,
        vec![(
            "google.com".into(),
            "https://google.com".into(),
            Some("blue".into()),
            None
        )]
    );

    // 2. Chat 1.2s later is blocked with ceiling remaining = 2s, delay-message sent, and debug logged
    host.clear_recorded();
    let mut host = host.with_time_ms(11_200);
    let resp = host.dispatch::<ProxyCorePlugin>(Event::Chat {
        player: alice.clone(),
        message: "too fast".into(),
    });
    assert_eq!(
        resp.as_ref().and_then(|r| r.cancel.as_ref()),
        Some(&Cancel::Bool(true))
    );
    let comps = component_calls(&host);
    assert_eq!(comps.len(), 1);
    assert_eq!(comps[0].0, alice.uuid);
    assert_eq!(flatten_json_text(&comps[0].1), " > Wait 2 more seconds");
    assert!(host.logs().iter().any(|(lvl, msg)| {
        *lvl == LogLevel::Info && msg.contains("Alice") && msg.contains("too fast")
    }));

    // 3. Chat after 3s elapsed succeeds again
    host.clear_recorded();
    let mut host = host.with_time_ms(13_000);
    let resp = host.dispatch::<ProxyCorePlugin>(Event::Chat {
        player: alice.clone(),
        message: "allowed again".into(),
    });
    assert_eq!(resp, Some(Response::cancel_chat()));
    let comps = component_calls(&host);
    assert_eq!(comps.len(), 1);
    assert_eq!(comps[0].0, "*");

    // 4. VIP with `group.vip` bypasses delay on back-to-back messages
    host.clear_recorded();
    let _ = host.dispatch::<ProxyCorePlugin>(Event::Chat {
        player: vip.clone(),
        message: "first".into(),
    });
    let _ = host.dispatch::<ProxyCorePlugin>(Event::Chat {
        player: vip,
        message: "second".into(),
    });
    let comps = component_calls(&host);
    assert_eq!(comps.len(), 2);
    assert_eq!(comps[0].0, "*");
    assert_eq!(comps[1].0, "*");
}

#[test]
fn global_chat_silent_block_when_delay_message_empty_and_passthrough_when_disabled() {
    reset_state();
    let alice = player_on("Alice", "lobby");
    let mut host = MockHost::new()
        .with_player(alice.clone())
        .with_time_ms(1_000)
        .with_config(json!({
            "chat": {
                "enabled": true,
                "delay-seconds": 5,
                "delay-message": ""
            }
        }));

    let _ = host.dispatch::<ProxyCorePlugin>(Event::Chat {
        player: alice.clone(),
        message: "hi".into(),
    });
    host.clear_recorded();

    let resp = host.dispatch::<ProxyCorePlugin>(Event::Chat {
        player: alice.clone(),
        message: "spam".into(),
    });
    assert_eq!(resp, Some(Response::cancel_chat()));
    assert!(component_calls(&host).is_empty());

    // Disabled chat returns None without broadcasting
    reset_state();
    let mut host = MockHost::new()
        .with_player(alice.clone())
        .with_config(json!({ "chat": { "enabled": false } }));
    let resp = host.dispatch::<ProxyCorePlugin>(Event::Chat {
        player: alice,
        message: "hello".into(),
    });
    assert!(resp.is_none());
    assert!(component_calls(&host).is_empty());
}

// ------------------------------------------------------------------ /msg & /r tests

#[test]
fn msg_and_reply_deliver_clickable_components_and_fail_silently() {
    reset_state();
    let alice = player_on("Alice", "lobby");
    let bob = player_on("Bob", "survival");
    let charlie = player_on("Charlie", "creative");

    let mut host = MockHost::new().with_players([alice.clone(), bob.clone(), charlie.clone()]);

    // 1. Silent failures: missing args, unknown target, messaging self, /r with no partner
    for ev in [
        Event::Command {
            player: Some(alice.clone()),
            command: "msg".into(),
            args: vec![],
        },
        Event::Command {
            player: Some(alice.clone()),
            command: "msg".into(),
            args: vec!["Bob".into()],
        },
        Event::Command {
            player: Some(alice.clone()),
            command: "msg".into(),
            args: vec!["Ghost".into(), "hi".into()],
        },
        Event::Command {
            player: Some(alice.clone()),
            command: "msg".into(),
            args: vec!["Alice".into(), "self".into()],
        },
        Event::Command {
            player: Some(alice.clone()),
            command: "r".into(),
            args: vec!["nobody".into()],
        },
    ] {
        let resp = host.dispatch::<ProxyCorePlugin>(ev);
        assert!(resp.is_none());
    }
    assert!(component_calls(&host).is_empty());
    assert!(host.messages().is_empty());

    // 2. /msg Alice -> Bob with link
    let resp = host.dispatch::<ProxyCorePlugin>(Event::Command {
        player: Some(alice.clone()),
        command: "msg".into(),
        args: vec!["Bob".into(), "see".into(), "www.example.com.".into()],
    });
    assert!(resp.is_none());
    let comps = component_calls(&host);
    assert_eq!(comps.len(), 2);
    assert_eq!(comps[0].0, alice.uuid);
    assert_eq!(
        flatten_json_text(&comps[0].1),
        " Me -> Bob: see www.example.com."
    );
    assert_eq!(comps[1].0, bob.uuid);
    assert_eq!(
        flatten_json_text(&comps[1].1),
        " Alice -> Me: see www.example.com."
    );

    let mut urls = Vec::new();
    collect_open_urls(&comps[1].1, &mut urls);
    assert_eq!(
        urls,
        vec![(
            "www.example.com".into(),
            "https://www.example.com".into(),
            Some("blue".into()),
            None
        )]
    );

    // 3. /r Bob -> Alice
    host.clear_recorded();
    let resp = host.dispatch::<ProxyCorePlugin>(Event::Command {
        player: Some(bob.clone()),
        command: "r".into(),
        args: vec!["got".into(), "it!".into()],
    });
    assert!(resp.is_none());
    let comps = component_calls(&host);
    assert_eq!(comps.len(), 2);
    assert_eq!(comps[0].0, bob.uuid);
    assert_eq!(flatten_json_text(&comps[0].1), " Me -> Alice: got it!");
    assert_eq!(comps[1].0, alice.uuid);
    assert_eq!(flatten_json_text(&comps[1].1), " Bob -> Me: got it!");

    // 4. Tab completion for /msg excludes self and filters by prefix
    let tab = host.dispatch::<ProxyCorePlugin>(Event::TabComplete {
        player: alice.clone(),
        command: "msg".into(),
        args: vec![],
    });
    assert_eq!(
        tab.and_then(|r| r.suggestions),
        Some(vec!["Bob".into(), "Charlie".into()])
    );

    let tab_filtered = host.dispatch::<ProxyCorePlugin>(Event::TabComplete {
        player: alice.clone(),
        command: "tell".into(),
        args: vec!["ch".into()],
    });
    assert_eq!(
        tab_filtered.and_then(|r| r.suggestions),
        Some(vec!["Charlie".into()])
    );

    // 5. After disconnect, /r fails silently
    let _ = host.dispatch::<ProxyCorePlugin>(Event::Disconnect {
        player: bob.clone(),
    });
    host.clear_recorded();
    let resp = host.dispatch::<ProxyCorePlugin>(Event::Command {
        player: Some(bob),
        command: "reply".into(),
        args: vec!["hello?".into()],
    });
    assert!(resp.is_none());
    assert!(component_calls(&host).is_empty());
}
