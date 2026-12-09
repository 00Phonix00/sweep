//! Unit and end-to-end tests for crash reports, diagnostic bundles, sanitization,
//! log ring buffer bounds, rotation, rate limiting, and panic containment.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tracing_subscriber::layer::SubscriberExt;

use crate::config::{Config, Forwarding};
use crate::console::{self, Outcome};
use crate::crash::{
    CRASH_RATE_WINDOW, CrashRateLimiter, DiagnosticsConfig, LOG_BUFFER_CAPACITY, LogRingBuffer,
    LogRingLayer, MAX_CRASHES_PER_HOUR, MAX_LOG_LINE_BYTES, MAX_REPORT_FILES, PanicDetails,
    PlayerDiag, ProxyDiagnostics, REDACTED, ScopedPanicHook, config_to_sanitized_toml, hash_ip,
    hash_ip_with_salt, render_report, sanitize_toml_str, scrub_log_line, unix_secs_to_utc,
    write_report_file,
};
use crate::plugins::Plugins;
use crate::protocol::Writer;

use super::helpers::{
    PROTO, ProxyOpts, SECRET, command, contains, expect, fake_backend, join_as, next_event,
    start_proxy_with,
};

#[test]
fn redacts_every_secret_field_and_url_credentials_in_config() {
    // Includes every secret-bearing field in src/config.rs plus additional token/key/password/url
    // keys that may appear in proxy or plugin sections.
    let raw_toml = r#"
bind = "0.0.0.0:25565"
motd = "&3A Sweep proxy"
max_players = 500
online_mode = true
compression_threshold = 256
forwarding = "modern"
forwarding_secret = "super-secret-velocity-hmac-key"
ping_passthrough = "disabled"
seamless_switch = true
try = ["lobby"]

[servers]
lobby = "127.0.0.1:30066"

[permissions]
storage = "mysql://lp_admin:MyP@ssW0rd!99@db.internal:3306/luckperms?sslmode=require&password=extra_pwd"
table_prefix = "luckperms_"
sync_interval_secs = 30

[floodgate]
enabled = true
key_file = "/etc/sweep/floodgate-key.pem"
username_prefix = "."

[metrics]
enabled = true
bind = "127.0.0.1:9225"
metrics_token = "metrics-bearer-secret-42"

[control]
control_token = "ctl-secret-token-99"
api_key = "ak_live_987654321"
webhook_url = "https://bot:hookpass@hooks.example.com/notify?token=tok_abc123&channel=ops"
public_status_url = "https://status.example.com/health"

[plugin_http]
authorization = "Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig"
http_token = "plugin-http-secret-token"
custom_password = "hunter2"
nested_credentials = { client_secret = "cs_123", passphrase = "open sesame" }
token_list = ["tok_one", "tok_two"]

[anticheat]
enabled = true
bypass_permission = "sweep.anticheat.bypass"
punish_commands = ["ban <player> Bearer should_not_leak_tok"]

[diagnostics]
crash_dir = "crash-reports"
include_player_names = false
"#;

    let sanitized = sanitize_toml_str(raw_toml).unwrap();

    // No secret values may survive anywhere in the sanitized TOML.
    for secret in [
        "super-secret-velocity-hmac-key",
        "lp_admin",
        "MyP@ssW0rd!99",
        "extra_pwd",
        "/etc/sweep/floodgate-key.pem",
        "metrics-bearer-secret-42",
        "ctl-secret-token-99",
        "ak_live_987654321",
        "bot:hookpass",
        "hookpass",
        "tok_abc123",
        "eyJhbGciOiJIUzI1NiJ9",
        "plugin-http-secret-token",
        "hunter2",
        "cs_123",
        "open sesame",
        "tok_one",
        "tok_two",
        "should_not_leak_tok",
    ] {
        assert!(
            !sanitized.contains(secret),
            "secret `{secret}` leaked into sanitized config:\n{sanitized}"
        );
    }

    // Reparse sanitized TOML and verify specific redacted values + preserved benign fields.
    let parsed: toml::Value = toml::from_str(&sanitized).unwrap();
    assert_eq!(parsed["forwarding_secret"].as_str(), Some(REDACTED));
    assert_eq!(
        parsed["permissions"]["storage"].as_str(),
        Some("mysql://<redacted>@db.internal:3306/luckperms?sslmode=require&password=<redacted>")
    );
    assert_eq!(parsed["floodgate"]["key_file"].as_str(), Some(REDACTED));
    assert_eq!(parsed["metrics"]["metrics_token"].as_str(), Some(REDACTED));
    assert_eq!(parsed["control"]["control_token"].as_str(), Some(REDACTED));
    assert_eq!(parsed["control"]["api_key"].as_str(), Some(REDACTED));
    assert_eq!(
        parsed["control"]["webhook_url"].as_str(),
        Some("https://<redacted>@hooks.example.com/notify?token=<redacted>&channel=ops")
    );
    // Benign URL without credentials and benign fields containing "pass" ("bypass_permission",
    // "ping_passthrough") must NOT be mangled.
    assert_eq!(
        parsed["control"]["public_status_url"].as_str(),
        Some("https://status.example.com/health")
    );
    assert_eq!(parsed["ping_passthrough"].as_str(), Some("disabled"));
    assert_eq!(
        parsed["anticheat"]["bypass_permission"].as_str(),
        Some("sweep.anticheat.bypass")
    );
    assert_eq!(
        parsed["plugin_http"]["nested_credentials"]["client_secret"].as_str(),
        Some(REDACTED)
    );
    assert_eq!(
        parsed["plugin_http"]["token_list"][0].as_str(),
        Some(REDACTED)
    );

    // Also test in-memory Config -> sanitized TOML conversion with real Config struct fields.
    let valid_toml = r#"
bind = "0.0.0.0:25565"
motd = "test"
max_players = 100
online_mode = false
compression_threshold = 256
forwarding = "modern"
forwarding_secret = "in-memory-forwarding-secret"
try = ["lobby"]

[servers]
lobby = "127.0.0.1:30066"

[permissions]
storage = "mysql://dbuser:dbpass99@10.0.0.2:3306/perms"

[floodgate]
enabled = false
key_file = "secret-floodgate.pem"
"#;
    let cfg: Config = toml::from_str(valid_toml).unwrap();
    let mem_sanitized = config_to_sanitized_toml(&cfg);
    assert!(!mem_sanitized.contains("in-memory-forwarding-secret"));
    assert!(!mem_sanitized.contains("dbuser"));
    assert!(!mem_sanitized.contains("dbpass99"));
    assert!(!mem_sanitized.contains("secret-floodgate.pem"));
    assert!(mem_sanitized.contains("forwarding_secret = \"<redacted>\""));
    assert!(mem_sanitized.contains("mysql://<redacted>@10.0.0.2:3306/perms"));
    assert!(mem_sanitized.contains("key_file = \"<redacted>\""));
}

#[test]
fn player_ip_hashing_and_log_scrubbing() {
    let h1 = hash_ip_with_salt("203.0.113.42", b"fixed-test-salt!");
    let h2 = hash_ip_with_salt("203.0.113.42:51234", b"fixed-test-salt!");
    let h3 = hash_ip_with_salt("198.51.100.7", b"fixed-test-salt!");
    assert!(h1.starts_with("ip:"));
    assert_eq!(h1.len(), 3 + 12);
    assert_eq!(h1, h2, "same IP with or without port must hash identically");
    assert_ne!(h1, h3, "distinct IPs must hash differently");
    assert!(!h1.contains("203.0.113.42"));

    let ip6 = hash_ip("2001:db8::1");
    assert!(ip6.starts_with("ip:"));
    assert!(!ip6.contains("2001:db8"));

    let line = "12:34:56 INFO  sweep::session: 203.0.113.5:54321: connected on 1.21.11 addr=198.51.100.7:25565 [2001:db8::9]:443 url=mysql://u:p@db/app Authorization: Bearer secret_jwt_123";
    let scrubbed = scrub_log_line(line);
    assert!(
        scrubbed.contains("12:34:56"),
        "timestamp preserved: {scrubbed}"
    );
    assert!(
        scrubbed.contains("1.21.11"),
        "MC version preserved: {scrubbed}"
    );
    assert!(
        !scrubbed.contains("203.0.113.5"),
        "IPv4 scrubbed: {scrubbed}"
    );
    assert!(
        !scrubbed.contains("198.51.100.7"),
        "addr=IPv4 scrubbed: {scrubbed}"
    );
    assert!(
        !scrubbed.contains("2001:db8::9"),
        "IPv6 scrubbed: {scrubbed}"
    );
    assert!(!scrubbed.contains("u:p@"), "URL creds scrubbed: {scrubbed}");
    assert!(
        !scrubbed.contains("secret_jwt_123"),
        "Bearer token scrubbed: {scrubbed}"
    );
    assert!(
        scrubbed.contains(":54321:"),
        "port and punctuation preserved: {scrubbed}"
    );
    assert!(
        scrubbed.contains("ip:"),
        "hashed IP prefix present: {scrubbed}"
    );
}

#[test]
fn report_omits_player_names_by_default_and_includes_when_configured() {
    let mut cfg: Config = toml::from_str(
        r#"
bind = "127.0.0.1:25565"
motd = "test"
max_players = 20
online_mode = false
compression_threshold = 256
forwarding = "modern"
forwarding_secret = "very-secret-value"
try = ["lobby"]
[servers]
lobby = "127.0.0.1:30066"
"#,
    )
    .unwrap();

    let players = vec![
        PlayerDiag {
            name: "AliceSecretName".into(),
            ip: "203.0.113.10".into(),
            protocol: 767,
            server: "lobby".into(),
        },
        PlayerDiag {
            name: "BobSecretName".into(),
            ip: "198.51.100.20".into(),
            protocol: 770,
            server: "lobby".into(),
        },
    ];

    // Default: include_player_names = false
    assert!(!cfg.diagnostics.include_player_names);
    let diag_default = ProxyDiagnostics {
        config_path: None,
        data_dir: PathBuf::from("."),
        cfg: Some(Arc::new(cfg.clone())),
        players: Some(players.clone()),
        plugins: Some(vec![("demo".into(), "1.2.3".into())]),
        limbo_active: Some(false),
    };
    let report_default = render_report(
        "deadbeef",
        1_700_000_000,
        Duration::from_secs(95),
        None,
        Some(&diag_default),
        Some(&["12:00:00 INFO  sweep: started".into()]),
    );
    assert!(report_default.contains("=== Sweep Diagnostic Report ==="));
    assert!(!report_default.contains("--- Panic ---"));
    assert!(report_default.contains("Online players: 2"));
    assert!(report_default.contains("767 ("));
    assert!(report_default.contains("770 ("));
    assert!(report_default.contains("- demo 1.2.3"));
    assert!(!report_default.contains("AliceSecretName"));
    assert!(!report_default.contains("BobSecretName"));
    assert!(!report_default.contains("203.0.113.10"));
    assert!(!report_default.contains("198.51.100.20"));
    assert!(!report_default.contains("very-secret-value"));
    assert!(report_default.contains("ip:"));

    // Opt-in: include_player_names = true (names shown, raw IPs STILL hashed)
    cfg.diagnostics.include_player_names = true;
    let diag_names = ProxyDiagnostics {
        config_path: None,
        data_dir: PathBuf::from("."),
        cfg: Some(Arc::new(cfg)),
        players: Some(players),
        plugins: Some(Vec::new()),
        limbo_active: Some(false),
    };
    let report_names = render_report(
        "cafebabe",
        1_700_000_000,
        Duration::from_secs(95),
        Some(&PanicDetails {
            message: "boom".into(),
            location: "src/foo.rs:10:5".into(),
            thread: "worker-1".into(),
            backtrace: "0: frame\n".into(),
        }),
        Some(&diag_names),
        Some(&[]),
    );
    assert!(report_names.contains("=== Sweep Crash Report ==="));
    assert!(report_names.contains("--- Panic ---"));
    assert!(report_names.contains("Message: boom"));
    assert!(report_names.contains("AliceSecretName"));
    assert!(report_names.contains("BobSecretName"));
    assert!(!report_names.contains("203.0.113.10"));
    assert!(!report_names.contains("198.51.100.20"));
}

#[test]
fn log_ring_buffer_bounds_and_tracing_layer() {
    let buf = Arc::new(LogRingBuffer::new(LOG_BUFFER_CAPACITY));
    assert!(buf.is_empty());
    assert_eq!(buf.capacity(), 200);

    // Emit 275 events through LogRingLayer with an isolated subscriber.
    let subscriber = tracing_subscriber::registry().with(LogRingLayer::with_buffer(buf.clone()));
    tracing::subscriber::with_default(subscriber, || {
        for i in 0..275 {
            tracing::info!(seq = i, "ring-buffer-event-{i}");
        }
    });

    assert_eq!(buf.len(), LOG_BUFFER_CAPACITY);
    let snap = buf.snapshot();
    assert_eq!(snap.len(), 200);
    assert!(
        snap[0].contains("ring-buffer-event-75"),
        "oldest kept should be 75, got: {}",
        snap[0]
    );
    assert!(
        snap[199].contains("ring-buffer-event-274"),
        "newest kept should be 274, got: {}",
        snap[199]
    );

    // Oversized multi-line UTF-8 entry is flattened and strictly bounded.
    let huge = format!("line1\nline2\r{}", "é".repeat(2000));
    buf.push(huge);
    let last = buf.snapshot().pop().unwrap();
    assert!(last.len() <= MAX_LOG_LINE_BYTES);
    assert!(last.ends_with("..."));
    assert!(!last.contains('\n'));
    assert!(!last.contains('\r'));
    assert_eq!(buf.len(), LOG_BUFFER_CAPACITY);
}

#[test]
fn writes_report_file_to_temp_dir_and_rotates_at_50() {
    assert_eq!(unix_secs_to_utc(0), (1970, 1, 1, 0, 0, 0));
    assert_eq!(unix_secs_to_utc(1_700_000_000), (2023, 11, 14, 22, 13, 20));
    assert_eq!(unix_secs_to_utc(1_709_164_800), (2024, 2, 29, 0, 0, 0));

    let dir = tempfile::tempdir().unwrap();
    let crash_dir = dir.path().join("crash-reports");
    // Unrelated file must not be deleted by rotation.
    std::fs::create_dir_all(&crash_dir).unwrap();
    let unrelated = crash_dir.join("README.txt");
    std::fs::write(&unrelated, "keep me").unwrap();

    let base_ts = 1_700_000_000u64;
    let mut written = Vec::new();
    for i in 0..65u64 {
        let prefix = if i % 2 == 0 { "crash" } else { "report" };
        let path = write_report_file(
            &crash_dir,
            prefix,
            base_ts + i,
            &format!("{i:08x}"),
            &format!("report #{i}\n"),
            MAX_REPORT_FILES,
        )
        .unwrap();
        written.push(path);
    }

    assert!(unrelated.exists(), "non-report files must remain untouched");
    for (idx, path) in written.iter().enumerate() {
        if idx < 15 {
            assert!(
                !path.exists(),
                "oldest report #{idx} ({}) should have been rotated out",
                path.display()
            );
        } else {
            assert!(
                path.exists(),
                "newer report #{idx} ({}) should still exist",
                path.display()
            );
        }
    }

    let remaining_reports = std::fs::read_dir(&crash_dir)
        .unwrap()
        .flatten()
        .filter(|e| {
            let n = e.file_name();
            let s = n.to_string_lossy();
            s.starts_with("crash-") || s.starts_with("report-")
        })
        .count();
    assert_eq!(remaining_reports, MAX_REPORT_FILES);
}

#[test]
fn crash_rate_limiter_enforces_10_per_hour() {
    let mut limiter = CrashRateLimiter::new(MAX_CRASHES_PER_HOUR, CRASH_RATE_WINDOW);
    let t0 = Instant::now();

    for i in 0..10u64 {
        assert!(
            limiter.try_acquire(t0 + Duration::from_secs(i * 60)),
            "crash #{i} within limit should be allowed"
        );
    }
    // 11th and 12th within the same hour are suppressed.
    assert!(!limiter.try_acquire(t0 + Duration::from_secs(600)));
    assert!(!limiter.try_acquire(t0 + Duration::from_secs(3599)));

    // Once the oldest entry (t0) falls outside the 1-hour window, one slot opens.
    assert!(limiter.try_acquire(t0 + Duration::from_secs(3600)));
    // Second slot (t0 + 60s) has not expired yet.
    assert!(!limiter.try_acquire(t0 + Duration::from_secs(3600)));
    assert!(limiter.try_acquire(t0 + Duration::from_secs(3660)));
}

#[tokio::test]
async fn console_control_and_ingame_report_commands_write_sanitized_bundles() {
    let (tx, mut ev) = mpsc::unbounded_channel();
    let backend = fake_backend("a", tx.clone()).await;

    let report_dir = tempfile::tempdir().unwrap();
    let crash_dir = report_dir.path().join("my-reports");

    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            diagnostics: DiagnosticsConfig {
                crash_dir: crash_dir.to_string_lossy().into_owned(),
                include_player_names: false,
            },
            ..Default::default()
        },
        &[("a", backend)],
    )
    .await;

    // Load a tiny WAT plugin so the report lists plugin name + version.
    let manifest = r#"{"abi":1,"name":"diag-demo","version":"2.3.4","events":[]}"#;
    let m_len = manifest.len();
    let m_esc = manifest.replace('\\', "\\\\").replace('"', "\\\"");
    let wat_src = format!(
        r#"(module
            (memory (export "memory") 1)
            (data (i32.const 16) "{m_esc}")
            (func (export "sweep_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "sweep_free") (param i32) (param i32))
            (func (export "sweep_init") (result i64)
                (i64.or (i64.shl (i64.const 16) (i64.const 32)) (i64.const {m_len}))
            )
            (func (export "sweep_event") (param i32 i32) (result i64) i64.const 0)
        )"#
    );
    let wasm = wat::parse_str(&wat_src).unwrap();
    let plugins_dir = proxy.plugins_dir();
    std::fs::create_dir_all(&plugins_dir).unwrap();
    std::fs::write(plugins_dir.join("diag_demo.wasm"), &wasm).unwrap();
    let loaded = Plugins::load_dir(&plugins_dir, proxy.clone()).unwrap();
    assert_eq!(loaded.list(), vec![("diag-demo".into(), "2.3.4".into())]);
    proxy.set_plugins(loaded);

    let (mut client, srv) = join_as(addr, "AlicePlayer", "localhost", None).await;
    assert_eq!(srv, "a");
    assert_eq!(
        next_event(&mut ev).await,
        "a:forwarded:AlicePlayer@127.0.0.1"
    );
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    // 1. Console `help` mentions `report`, and `report` writes a diagnostic bundle.
    let Outcome::Lines(help_lines) = console::execute(&proxy, "help").await else {
        panic!("expected lines");
    };
    assert!(help_lines.iter().any(|l| l.starts_with("report ")));

    let Outcome::Lines(out) = console::execute(&proxy, "report").await else {
        panic!("expected lines");
    };
    assert_eq!(out.len(), 1);
    let path_str = out[0]
        .strip_prefix("diagnostic report written to ")
        .unwrap_or_else(|| panic!("unexpected output: {out:?}"));
    let report_path = PathBuf::from(path_str);
    assert!(report_path.starts_with(&crash_dir));
    assert!(report_path.exists());

    let text = std::fs::read_to_string(&report_path).unwrap();
    assert!(text.contains("=== Sweep Diagnostic Report ==="));
    assert!(!text.contains("--- Panic ---"));
    assert!(text.contains("Online players: 1"));
    assert!(text.contains(&format!("{PROTO} (")));
    assert!(text.contains("- diag-demo 2.3.4"));
    assert!(text.contains("forwarding_secret = \"<redacted>\""));
    assert!(!text.contains(SECRET));
    assert!(!text.contains("AlicePlayer"));

    // 2. Control socket (`sweep ctl report`) works on Unix.
    #[cfg(unix)]
    {
        let sock_path = report_dir.path().join("sweep.sock");
        let listener = crate::control::bind(&sock_path).unwrap();
        let ctrl_task = tokio::spawn(crate::control::serve(listener, proxy.clone()));
        let ctl_out = crate::control::send_command(&sock_path, "report")
            .await
            .unwrap();
        let ctl_path_str = ctl_out
            .trim()
            .strip_prefix("diagnostic report written to ")
            .unwrap_or_else(|| panic!("unexpected ctl output: {ctl_out:?}"));
        assert!(PathBuf::from(ctl_path_str).exists());
        ctrl_task.abort();
    }

    // 3. In-game `/sweep report` is denied without `sweep.command.report`.
    command(&mut client, "sweep report").await;
    let denied = expect(&mut client, 0x6C).await;
    assert!(contains(
        &denied.data,
        "You don't have permission to use this command."
    ));

    // Grant `sweep.command.report` and verify tab-completion + execution.
    let Outcome::Lines(grant_out) = console::execute(
        &proxy,
        "perm user aliceplayer permission set sweep.command.report true",
    )
    .await
    else {
        panic!("expected lines");
    };
    assert!(grant_out.iter().any(|l| l.contains("sweep.command.report")));

    // Tab completion for `/sweep r` suggests `report`.
    let mut w = Writer::new();
    w.varint(42).string("/sweep r");
    client.send(&w.packet(0x0B)).await.unwrap();
    let sug = expect(&mut client, 0x10).await;
    assert!(contains(&sug.data, "report"));

    // Execute `/sweep report` in game.
    command(&mut client, "sweep report").await;
    let reply = expect(&mut client, 0x6C).await;
    assert!(contains(&reply.data, "diagnostic report written to "));
    assert!(contains(&reply.data, "report-"));
}

#[tokio::test]
async fn panic_in_spawned_session_task_writes_report_and_proxy_keeps_serving() {
    let (tx, mut ev) = mpsc::unbounded_channel();
    let backend = fake_backend("a", tx.clone()).await;

    let report_dir = tempfile::tempdir().unwrap();
    let crash_dir = report_dir.path().join("crash-reports");

    let (addr, proxy, _dir) = start_proxy_with(
        ProxyOpts {
            diagnostics: DiagnosticsConfig {
                crash_dir: crash_dir.to_string_lossy().into_owned(),
                include_player_names: false,
            },
            ..Default::default()
        },
        &[("a", backend)],
    )
    .await;

    let log_buf = Arc::new(LogRingBuffer::new(LOG_BUFFER_CAPACITY));
    log_buf.push("11:22:33 INFO  sweep: proxy ready for players".into());
    let _hook_guard = ScopedPanicHook::install(&proxy, crash_dir.clone(), log_buf);

    // Connect client #1 before the panic.
    let (mut bob, srv1) = join_as(addr, "BobPlayer", "localhost", None).await;
    assert_eq!(srv1, "a");
    assert_eq!(next_event(&mut ev).await, "a:forwarded:BobPlayer@127.0.0.1");
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");

    // Spawn a session task that panics, just like a panicking per-connection task spawned by
    // the proxy's accept loop.
    let panicking_proxy = proxy.clone();
    let panic_handle = tokio::spawn(async move {
        let _keep_alive = &panicking_proxy;
        panic!("simulated session task panic for crash report test");
    });
    let join_err = panic_handle.await.expect_err("spawned task must panic");
    assert!(join_err.is_panic());

    // Verify a crash report file was written with full details and sanitized config.
    let crash_files: Vec<PathBuf> = std::fs::read_dir(&crash_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("crash-") && n.ends_with(".txt"))
        })
        .collect();
    assert_eq!(
        crash_files.len(),
        1,
        "expected exactly 1 crash report file, found {crash_files:?}"
    );

    let report = std::fs::read_to_string(&crash_files[0]).unwrap();
    assert!(report.contains("=== Sweep Crash Report ==="));
    assert!(report.contains("--- Panic ---"));
    assert!(report.contains("simulated session task panic for crash report test"));
    assert!(report.contains("Location:"));
    assert!(report.contains("Thread:"));
    assert!(report.contains("Backtrace:"));
    assert!(report.contains(&format!("Sweep Version: {}", env!("CARGO_PKG_VERSION"))));
    assert!(report.contains("OS / Arch:"));
    assert!(report.contains("Uptime:"));
    assert!(report.contains("Online players: 1"));
    assert!(report.contains(&format!("{PROTO} (")));
    assert!(report.contains("proxy ready for players"));
    assert!(report.contains("forwarding_secret = \"<redacted>\""));
    assert!(!report.contains(SECRET));
    assert!(!report.contains("BobPlayer"));

    // Existing player Bob is still connected and served normally.
    command(&mut bob, "keepalive").await;
    assert_eq!(next_event(&mut ev).await, "a:command:keepalive");
    let ka = expect(&mut bob, 0x26).await;
    assert_eq!(ka.data, 987_654_321i64.to_be_bytes());

    // A brand-new player Carol can still connect and play through the proxy after the panic.
    let (mut carol, srv2) = join_as(addr, "CarolPlayer", "localhost", None).await;
    assert_eq!(srv2, "a");
    assert_eq!(
        next_event(&mut ev).await,
        "a:forwarded:CarolPlayer@127.0.0.1"
    );
    assert_eq!(next_event(&mut ev).await, "a:client_info:[1, 2, 3]");
    command(&mut carol, "keepalive").await;
    assert_eq!(next_event(&mut ev).await, "a:command:keepalive");
    let ka2 = expect(&mut carol, 0x26).await;
    assert_eq!(ka2.data, 987_654_321i64.to_be_bytes());
}

#[test]
fn diagnostics_config_parses_defaults_and_rejects_empty_crash_dir() {
    let mut cfg = Config {
        bind: "127.0.0.1:25565".into(),
        motd: "test".into(),
        max_players: 10,
        online_mode: false,
        prevent_proxy_connections: false,
        kick_existing_player: false,
        compression_threshold: 256,
        forwarding: Forwarding::None,
        forwarding_secret: String::new(),
        favicon: None,
        ping_passthrough: Default::default(),
        seamless_switch: false,
        try_servers: vec!["lobby".into()],
        servers: BTreeMap::from([("lobby".into(), "127.0.0.1:30066".into())]),
        forced_hosts: BTreeMap::new(),
        proxy_protocol: false,
        proxy_protocol_trusted: Vec::new(),
        proxy_protocol_trusted_cidrs: Vec::new(),
        permissions: Default::default(),
        plugins_dir: "plugins".into(),
        plugins_auto_reload: false,
        control_socket: None,
        read_timeout_secs: 30,
        timeouts: Default::default(),
        plugins: Default::default(),
        bungee_plugin_channel: true,
        accept_transfers: true,
        limits: Default::default(),
        groups: Default::default(),
        metrics: Default::default(),
        limbo: Default::default(),
        floodgate: Default::default(),
        anticheat: Default::default(),
        vanish: Default::default(),
        diagnostics: DiagnosticsConfig {
            crash_dir: "   ".into(),
            include_player_names: false,
        },
        favicon_data: None,
    };
    assert!(cfg.prepare(std::path::Path::new(".")).is_err());

    cfg.diagnostics = DiagnosticsConfig::default();
    assert_eq!(cfg.diagnostics.crash_dir, "crash-reports");
    assert!(!cfg.diagnostics.include_player_names);
    cfg.prepare(std::path::Path::new(".")).unwrap();
}
