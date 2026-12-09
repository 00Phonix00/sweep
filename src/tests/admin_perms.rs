#![allow(unused_imports)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use hmac::{Hmac, Mac};
use sha2::Sha256;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use crate::codec::Conn;
use crate::config::{Config, Forwarding};
use crate::console::{self, Outcome};
use crate::perms::{Permissions, PermissionsConfig};
use crate::ping::{self, Status};
use crate::plugins::{Host, Plugins};
use crate::protocol::{Packet, Writer};
use crate::session::{self, Proxy};

use super::helpers::*;

#[tokio::test]
async fn console_send_moves_player() {
    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let b = fake_backend("b", tx.clone()).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a), ("b", b)]).await;
    let mut c = join(addr).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Tester@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    let Outcome::Lines(lines) = console::execute(&proxy, "send tester b").await else {
        panic!("expected lines");
    };
    assert!(lines.iter().any(|l| l.contains("sent")), "{lines:?}");

    expect(&mut c, 0x6C).await;
    expect(&mut c, 0x0F).await;
    expect(&mut c, 0x69).await;
    c.send(&Packet::new(0x0C, vec![])).await.unwrap();
    assert_eq!(client_configure(&mut c).await, "b");

    let mut saw_b_forwarded = false;
    for _ in 0..3 {
        if next_event(&mut ev).await == "b:forwarded:Tester@127.0.0.1" {
            saw_b_forwarded = true;
            break;
        }
    }
    assert!(saw_b_forwarded);

    let Outcome::Lines(lines) = console::execute(&proxy, "send nobody b").await else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["nobody is not online"]);

    let Outcome::Lines(lines) = console::execute(&proxy, "send tester nope").await else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["unknown server nope"]);
}

#[tokio::test]
async fn console_kick_disconnects() {
    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;
    let mut c = join(addr).await;

    let Outcome::Lines(lines) = console::execute(&proxy, "kick Tester bye").await else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["kicked Tester"]);

    let disc = expect(&mut c, 0x1D).await;
    assert!(contains(&disc.data, "bye"));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let Outcome::Lines(lines) = console::execute(&proxy, "list").await else {
            panic!("expected lines");
        };
        if lines.first().map(String::as_str) == Some("0 player(s) online") {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "player still online: {lines:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn console_commands() {
    let cfg = Config {
        bind: String::new(),
        motd: "test".into(),
        max_players: 10,
        online_mode: false,
        prevent_proxy_connections: false,
        kick_existing_player: false,
        compression_threshold: 64,
        forwarding: Forwarding::Modern,
        forwarding_secret: SECRET.into(),
        favicon: None,
        ping_passthrough: Default::default(),
        seamless_switch: false,
        try_servers: vec!["a".into()],
        servers: BTreeMap::from([("a".into(), "127.0.0.1:25566".into())]),
        forced_hosts: BTreeMap::new(),
        proxy_protocol: false,
        proxy_protocol_trusted: Vec::new(),
        proxy_protocol_trusted_cidrs: Vec::new(),
        favicon_data: None,
        permissions: Default::default(),
        plugins_dir: "plugins".into(),
        plugins_auto_reload: false,
        plugins: Default::default(),
        control_socket: None,
        read_timeout_secs: 30,
        bungee_plugin_channel: true,
        accept_transfers: true,
        limits: crate::limits::LimitsConfig {
            exempt: vec!["127.0.0.0/8".into(), "::1".into()],
            ..Default::default()
        },
        timeouts: Default::default(),
        groups: Default::default(),
        metrics: Default::default(),
        limbo: Default::default(),
        floodgate: Default::default(),
        anticheat: Default::default(),
        vanish: Default::default(),
        diagnostics: Default::default(),
    };
    let dir = tempfile::tempdir().unwrap();
    let perms = test_perms(dir.path()).await;
    let proxy = Proxy::new(cfg, None, perms).unwrap();

    let Outcome::Lines(lines) = console::execute(&proxy, "help").await else {
        panic!("expected lines");
    };
    assert!(lines.iter().any(|l| l.contains("reload")), "{lines:?}");

    let Outcome::Lines(lines) = console::execute(&proxy, "frobnicate").await else {
        panic!("expected lines");
    };
    assert_eq!(lines, vec!["unknown command frobnicate, type help"]);

    let Outcome::Lines(lines) = console::execute(&proxy, "reload").await else {
        panic!("expected lines");
    };
    assert!(
        lines[0].starts_with("reload failed"),
        "unexpected reload output: {lines:?}"
    );
}

#[tokio::test]
async fn permissions_gate() {
    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let b = fake_backend("b", tx.clone()).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a), ("b", b)]).await;
    let mut c = join(addr).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Tester@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    // Without sweep.command.send, /send is denied and swallowed.
    command(&mut c, "send Tester b").await;
    let msg = expect(&mut c, 0x6C).await;
    assert!(contains(
        &msg.data,
        "You don't have permission to use this command."
    ));

    // Grant sweep.command.send via console.
    let Outcome::Lines(lines) = console::execute(
        &proxy,
        "perm user tester permission set sweep.command.send true",
    )
    .await
    else {
        panic!("expected lines");
    };
    assert!(
        lines
            .iter()
            .any(|l| l.contains("Set sweep.command.send = true"))
    );

    // Now /send works in game.
    command(&mut c, "send Tester b").await;
    let reply = expect(&mut c, 0x6C).await;
    assert!(contains(&reply.data, "sent Tester to b"));
    let connecting = expect(&mut c, 0x6C).await;
    assert!(contains(&connecting.data, "Connecting to "));
    expect(&mut c, 0x0F).await;
    expect(&mut c, 0x69).await;
    c.send(&Packet::new(0x0C, vec![])).await.unwrap();
    assert_eq!(client_configure(&mut c).await, "b");
}

#[tokio::test]
async fn server_permission_blocks_switch_and_hides_b() {
    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let b = fake_backend("b", tx.clone()).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a), ("b", b)]).await;

    let Outcome::Lines(lines) = console::execute(
        &proxy,
        "perm group default permission set sweep.server.b false",
    )
    .await
    else {
        panic!("expected lines");
    };
    assert!(
        lines
            .iter()
            .any(|l| l.contains("Set sweep.server.b = false"))
    );

    let mut c = join(addr).await;

    // /server list hides b.
    command(&mut c, "server").await;
    let list = expect(&mut c, 0x6C).await;
    assert!(contains(&list.data, "Servers") && contains(&list.data, "(1)"));
    assert!(!contains(&list.data, "/server b"));

    // Tab completion hides b.
    let mut w = Writer::new();
    w.varint(99).string("/server ");
    c.send(&w.packet(0x0B)).await.unwrap();
    let sugg = expect(&mut c, 0x10).await;
    let mut r = sugg.reader();
    assert_eq!(r.varint().unwrap(), 99);
    assert_eq!(r.varint().unwrap(), 8);
    assert_eq!(r.varint().unwrap(), 0);
    assert_eq!(r.varint().unwrap(), 1);
    assert_eq!(r.string(16).unwrap(), "a");

    // /server b is blocked with a message.
    command(&mut c, "server b").await;
    let denied = expect(&mut c, 0x6C).await;
    assert!(contains(&denied.data, "You don't have permission to join "));
    assert!(contains(&denied.data, "b"));
}

#[tokio::test]
async fn metrics_endpoint_reports_players_and_logins() {
    use tokio::io::AsyncReadExt;
    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let metrics_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let metrics_addr = metrics_listener.local_addr().unwrap();
    let metrics_task = tokio::spawn(crate::metrics::serve_listener(
        metrics_listener,
        proxy.metrics.clone(),
        proxy.clone(),
    ));

    let _c = join(addr).await;

    let mut http = TcpStream::connect(metrics_addr).await.unwrap();
    http.write_all(b"GET /metrics HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .await
        .unwrap();
    let mut body = String::new();
    http.read_to_string(&mut body).await.unwrap();

    assert!(body.contains("sweep_players_total 1\n"), "{body}");
    assert!(
        body.contains("sweep_logins_total{result=\"ok\"} 1\n"),
        "{body}"
    );
    assert!(body.contains("sweep_players{server=\"a\"} 1\n"), "{body}");

    metrics_task.abort();
}

#[test]
fn bench_config_loads_and_validates() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("bench/sweep.toml");
    let cfg = Config::load(&path).unwrap();
    assert_eq!(cfg.try_servers, vec!["lobbies"]);
    assert!(crate::balance::is_group(&cfg.groups, "lobbies"));
}

#[tokio::test]
async fn restart_command_outcomes() {
    let dir = tempfile::tempdir().unwrap();
    let perms = test_perms(dir.path()).await;
    let cfg: Config = toml::from_str(
        "bind = \"127.0.0.1:0\"\nmotd = \"x\"\nmax_players = 1\nonline_mode = false\ncompression_threshold = -1\nforwarding = \"none\"\ntry = [\"a\"]\n[servers]\na = \"127.0.0.1:1\"\n",
    )
    .unwrap();
    let proxy = Proxy::new(cfg, None, perms).unwrap();
    let outcome = console::execute(&proxy, "restart").await;
    #[cfg(unix)]
    assert!(matches!(outcome, Outcome::Restart));
    #[cfg(not(unix))]
    {
        let Outcome::Lines(lines) = outcome else {
            panic!("expected lines on non-unix");
        };
        assert_eq!(lines, vec!["restart is only supported on Linux and macOS"]);
    }
}

#[tokio::test]
async fn ingame_restart_requires_permission_and_triggers_handler() {
    let (ev_tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend_proto("a", 767, ev_tx).await;
    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            try_servers: Some(vec!["a".into()]),
            ..Default::default()
        },
        &[("a", a)],
    )
    .await;

    let (tx, mut rx) = mpsc::channel(1);
    proxy.set_restart_tx(tx);

    let (mut c, _srv) = login_and_configure_proto(addr, "AdminUser", 767, "localhost", 25565).await;
    let ids = crate::versions::ids(767).unwrap();

    // Without sweep.command.restart, `/restart` is denied.
    let mut w = Writer::new();
    w.string("restart");
    c.send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
        .await
        .unwrap();
    let denied = expect(&mut c, ids.play_cb_system_chat).await;
    assert!(contains(
        &denied.data,
        "You don't have permission to use this command."
    ));
    assert!(rx.try_recv().is_err());

    // Grant sweep.command.restart and run `/restart`.
    let out = crate::admin::perm_command(
        &proxy.perms,
        &[
            "user",
            "AdminUser",
            "permission",
            "set",
            "sweep.command.restart",
        ],
    )
    .await;
    assert_eq!(out, vec!["Set sweep.command.restart = true for adminuser."]);

    let mut w = Writer::new();
    w.string("restart");
    c.send(&w.packet(ids.play_sb_unsigned_command.unwrap()))
        .await
        .unwrap();
    #[cfg(unix)]
    tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("restart signal timed out")
        .expect("restart channel closed");
    #[cfg(not(unix))]
    {
        let msg = expect(&mut c, ids.play_cb_system_chat).await;
        assert!(contains(
            &msg.data,
            "restart is only supported on Linux and macOS"
        ));
    }
}

#[tokio::test]
async fn reload_warns_on_non_hot_reloadable_settings() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("sweep.toml");
    let base = r#"
bind = "127.0.0.1:25565"
motd = "hello"
max_players = 10
online_mode = false
compression_threshold = 256
forwarding = "none"
plugins_dir = "plugins"
try = ["lobby"]

[servers]
lobby = "127.0.0.1:30066"

[metrics]
enabled = false
bind = "127.0.0.1:9225"

[permissions]
storage = "sqlite:luckperms-sqlite.db"
table_prefix = "luckperms_"
sync_interval_secs = 30
"#;
    std::fs::write(&cfg_path, base).unwrap();
    let cfg = Config::load(&cfg_path).unwrap();
    let perms = test_perms(dir.path()).await;
    let proxy = Proxy::new(cfg, Some(cfg_path.clone()), perms).unwrap();

    // Reloading identical config yields no warnings.
    assert!(proxy.reload().unwrap().is_empty());

    // Changing all non-hot-reloadable settings yields a warning for each.
    let updated = r#"
bind = "127.0.0.1:25566"
motd = "hello"
max_players = 10
online_mode = false
compression_threshold = 256
forwarding = "none"
plugins_dir = "other_plugins"
control_socket = "sweep.sock"
try = ["lobby"]

[servers]
lobby = "127.0.0.1:30066"

[metrics]
enabled = true
bind = "127.0.0.1:9226"

[permissions]
storage = "sqlite:other.db"
table_prefix = "luckperms_"
sync_interval_secs = 30
"#;
    std::fs::write(&cfg_path, updated).unwrap();
    let warnings = proxy.reload().unwrap();
    assert!(warnings.iter().any(|w| w.contains("bind")));
    assert!(warnings.iter().any(|w| w.contains("[metrics]")));
    assert!(warnings.iter().any(|w| w.contains("[permissions]")));
    assert!(warnings.iter().any(|w| w.contains("plugins_dir")));
    assert!(warnings.iter().any(|w| w.contains("control_socket")));
}

#[cfg(unix)]
#[tokio::test]
async fn control_socket_round_trip_and_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let sock_path = dir.path().join("sweep.sock");

    // Refuses to overwrite a regular file.
    let regular = dir.path().join("not-a-socket");
    std::fs::write(&regular, b"hello").unwrap();
    assert!(crate::control::bind(&regular).is_err());

    // Create a stale socket and verify bind() cleans it up.
    {
        let _stale = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
    }
    assert!(sock_path.exists());

    let listener = crate::control::bind(&sock_path).unwrap();
    let mode = std::fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    // Binding again while live must fail.
    assert!(crate::control::bind(&sock_path).is_err());

    let cfg = Config {
        bind: String::new(),
        motd: "test".into(),
        max_players: 10,
        online_mode: false,
        prevent_proxy_connections: false,
        kick_existing_player: false,
        compression_threshold: 64,
        forwarding: Forwarding::None,
        forwarding_secret: String::new(),
        favicon: None,
        ping_passthrough: Default::default(),
        seamless_switch: false,
        try_servers: vec!["lobby".into()],
        servers: BTreeMap::from([("lobby".into(), "127.0.0.1:25566".into())]),
        forced_hosts: BTreeMap::new(),
        proxy_protocol: false,
        proxy_protocol_trusted: Vec::new(),
        proxy_protocol_trusted_cidrs: Vec::new(),
        favicon_data: None,
        permissions: Default::default(),
        plugins_dir: "plugins".into(),
        plugins_auto_reload: false,
        plugins: Default::default(),
        control_socket: Some("sweep.sock".into()),
        read_timeout_secs: 30,
        bungee_plugin_channel: true,
        accept_transfers: true,
        limits: Default::default(),
        timeouts: Default::default(),
        groups: Default::default(),
        metrics: Default::default(),
        limbo: Default::default(),
        floodgate: Default::default(),
        anticheat: Default::default(),
        vanish: Default::default(),
        diagnostics: Default::default(),
    };
    let perms = test_perms(dir.path()).await;
    let proxy = Arc::new(Proxy::new(cfg, None, perms).unwrap());
    proxy.set_control_socket_path(sock_path.clone());

    let server_task = tokio::spawn(crate::control::serve(listener, proxy.clone()));

    let list_out = crate::control::send_command(&sock_path, "list")
        .await
        .unwrap();
    assert!(list_out.contains("0 player(s) online"));

    let help_out = crate::control::send_command(&sock_path, "help")
        .await
        .unwrap();
    assert!(help_out.contains("reload"));

    let unknown_out = crate::control::send_command(&sock_path, "nosuchcmd")
        .await
        .unwrap();
    assert!(unknown_out.contains("unknown command nosuchcmd"));

    server_task.abort();
    proxy.cleanup_control_socket();
    assert!(!sock_path.exists());
}

#[tokio::test]
async fn ingame_kick_permission_execution_and_tab_complete() {
    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let (addr, proxy, _dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let (mut admin, _) = join_as(addr, "Admin", "localhost", None).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Admin@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    let (mut victim, _) = join_as(addr, "Victim", "localhost", None).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Victim@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    // Without sweep.command.kick, `/kick` is denied.
    command(&mut admin, "kick Victim spamming").await;
    let denied = expect(&mut admin, 0x6C).await;
    assert!(contains(
        &denied.data,
        "You don't have permission to use this command."
    ));

    // Grant sweep.command.kick via console.
    let Outcome::Lines(lines) = console::execute(
        &proxy,
        "perm user admin permission set sweep.command.kick true",
    )
    .await
    else {
        panic!("expected lines");
    };
    assert!(
        lines
            .iter()
            .any(|l| l.contains("Set sweep.command.kick = true"))
    );

    // Tab-completion for `/kick ` suggests online players sorted alphabetically.
    let mut w = Writer::new();
    w.varint(42).string("/kick ");
    admin.send(&w.packet(0x0B)).await.unwrap();
    let sugg = expect(&mut admin, 0x10).await;
    let mut r = sugg.reader();
    assert_eq!(r.varint().unwrap(), 42);
    assert_eq!(r.varint().unwrap(), 6);
    assert_eq!(r.varint().unwrap(), 0);
    assert_eq!(r.varint().unwrap(), 2);
    assert_eq!(r.string(16).unwrap(), "Admin");
    assert!(!r.bool().unwrap());
    assert_eq!(r.string(16).unwrap(), "Victim");
    assert!(!r.bool().unwrap());

    // Prefix filtering works (`Vi` -> `Victim`).
    let mut w = Writer::new();
    w.varint(43).string("/kick Vi");
    admin.send(&w.packet(0x0B)).await.unwrap();
    let sugg = expect(&mut admin, 0x10).await;
    let mut r = sugg.reader();
    assert_eq!(r.varint().unwrap(), 43);
    assert_eq!(r.varint().unwrap(), 6);
    assert_eq!(r.varint().unwrap(), 2);
    assert_eq!(r.varint().unwrap(), 1);
    assert_eq!(r.string(16).unwrap(), "Victim");

    // `/kick` with no args reports usage.
    command(&mut admin, "kick").await;
    let usage = expect(&mut admin, 0x6C).await;
    assert!(contains(&usage.data, "usage: kick <player> [reason]"));

    // `/kick` on unknown player reports not online.
    command(&mut admin, "kick Ghost").await;
    let offline = expect(&mut admin, 0x6C).await;
    assert!(contains(&offline.data, "Ghost is not online"));

    // `/kick Victim bad behavior` disconnects Victim with the reason and confirms to Admin.
    command(&mut admin, "kick Victim bad behavior").await;
    let reply = expect(&mut admin, 0x6C).await;
    assert!(contains(&reply.data, "kicked Victim"));

    let disconnect = expect(&mut victim, 0x1D).await;
    assert!(contains(&disconnect.data, "bad behavior"));
}

#[tokio::test]
async fn ingame_reload_permission_and_execution() {
    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;

    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("sweep.toml");
    let toml_v1 = format!(
        r#"
bind = "127.0.0.1:0"
motd = "before reload"
max_players = 10
online_mode = false
compression_threshold = 64
forwarding = "modern"
forwarding_secret = "{SECRET}"
try = ["a"]

[servers]
a = "{a}"
"#
    );
    std::fs::write(&cfg_path, &toml_v1).unwrap();
    let cfg = Config::load(&cfg_path).unwrap();
    let perms = test_perms(dir.path()).await;
    let proxy = Arc::new(Proxy::new(cfg, Some(cfg_path.clone()), perms).unwrap());
    proxy.spawn_background();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let p_accept = proxy.clone();
    tokio::spawn(async move {
        loop {
            let (s, a) = listener.accept().await.unwrap();
            let p = p_accept.clone();
            tokio::spawn(async move {
                let _ = session::handle(p, s, a).await;
            });
        }
    });

    let (mut admin, _) = join_as(addr, "Admin", "localhost", None).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Admin@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    // Without sweep.command.reload, `/reload` is denied.
    command(&mut admin, "reload").await;
    let denied = expect(&mut admin, 0x6C).await;
    assert!(contains(
        &denied.data,
        "You don't have permission to use this command."
    ));

    // Grant sweep.command.reload via console.
    console::execute(
        &proxy,
        "perm user admin permission set sweep.command.reload true",
    )
    .await;

    // Update sweep.toml on disk and run `/reload` in game.
    let toml_v2 = toml_v1.replace("before reload", "after reload");
    std::fs::write(&cfg_path, &toml_v2).unwrap();

    command(&mut admin, "reload").await;
    let reply = expect(&mut admin, 0x6C).await;
    assert!(contains(&reply.data, "config reloaded"));
    assert_eq!(proxy.cfg().motd, "after reload");
}

#[tokio::test]
async fn ingame_perm_check_and_perm_sync() {
    let (tx, mut ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx.clone()).await;
    let (addr, proxy, dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;

    let (mut admin, _) = join_as(addr, "Admin", "localhost", None).await;
    assert_eq!(next_event(&mut ev).await, "a:forwarded:Admin@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    // Grant sweep.command.perm via console.
    console::execute(
        &proxy,
        "perm user admin permission set sweep.command.perm true",
    )
    .await;

    // In-game `/perm user admin permission check sweep.command.perm`.
    command(
        &mut admin,
        "perm user admin permission check sweep.command.perm",
    )
    .await;
    let reply = expect(&mut admin, 0x6C).await;
    assert!(contains(
        &reply.data,
        "Check sweep.command.perm for admin: true"
    ));
    assert!(contains(&reply.data, "direct user node"));

    // Write a new permission through a separate Permissions instance pointing at the same SQLite DB.
    let external_cfg = crate::perms::PermissionsConfig {
        storage: format!("sqlite:{}", dir.path().join("perms.db").display()),
        ..Default::default()
    };
    let external = crate::perms::Permissions::open(&external_cfg, dir.path())
        .await
        .unwrap();
    let admin_user = external.find_user("admin").await.unwrap().unwrap();
    external
        .set_user_node(
            admin_user.uuid,
            crate::perms::Node::new("sweep.command.kick"),
        )
        .await
        .unwrap();

    // Before `/perm sync`, check still sees unset.
    command(
        &mut admin,
        "perm user admin permission check sweep.command.kick",
    )
    .await;
    let before = expect(&mut admin, 0x6C).await;
    assert!(contains(
        &before.data,
        "Check sweep.command.kick for admin: unset"
    ));

    // In-game `/perm sync` reloads immediately.
    command(&mut admin, "perm sync").await;
    let synced = expect(&mut admin, 0x6C).await;
    assert!(contains(&synced.data, "Synced permissions from storage."));

    // After `/perm sync`, check sees true!
    command(
        &mut admin,
        "perm user admin permission check sweep.command.kick",
    )
    .await;
    let after = expect(&mut admin, 0x6C).await;
    assert!(contains(
        &after.data,
        "Check sweep.command.kick for admin: true"
    ));
}

#[tokio::test]
async fn plugins_cannot_register_kick_or_reload() {
    let (tx, _ev) = mpsc::unbounded_channel();
    let a = fake_backend("a", tx).await;
    let (_addr, proxy, dir) = start_proxy_with(ProxyOpts::default(), &[("a", a)]).await;
    for reserved in ["kick", "reload"] {
        let plugin_dir = dir.path().join(reserved);
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let manifest =
            format!(r#"{{"abi":1,"name":"bad_{reserved}","commands":[{{"name":"{reserved}"}}]}}"#);
        let escaped = wat_escape(&manifest);
        let wat = format!(
            r#"(module
                (memory (export "memory") 1)
                (data (i32.const 0) "{escaped}")
                (func (export "sweep_alloc") (param i32) (result i32) (i32.const 4096))
                (func (export "sweep_init") (result i64)
                    (i64.or (i64.shl (i64.const 0) (i64.const 32)) (i64.const {})))
                (func (export "sweep_event") (param i32 i32) (result i64) (i64.const 0))
            )"#,
            manifest.len()
        );
        let wasm = wat::parse_str(&wat).unwrap();
        std::fs::write(plugin_dir.join("bad.wasm"), wasm).unwrap();

        let mgr = Plugins::load_dir(&plugin_dir, proxy.clone()).unwrap();
        assert!(
            mgr.commands().is_empty(),
            "plugin should not be allowed to register reserved command `{reserved}`"
        );
    }
}

// ---------------------------------------------------------------------------
// API 1.8 tests: Disable, ServerStatus, Atomic Cached KV + data_keys,
// Rich Text + Hex, PlayerCommand, Command Aliases, Scoped Permission Mutation
// ---------------------------------------------------------------------------
