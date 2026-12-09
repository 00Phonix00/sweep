use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use sweep::{config, console, control, crash, metrics, perms, ping, plugins, session, versions};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogFormat {
    Text,
    Json,
}

impl LogFormat {
    fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "text" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            other => bail!("invalid log format '{other}' (expected 'text' or 'json')"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CliAction {
    Help,
    Version,
    Check {
        config: PathBuf,
    },
    Ctl {
        socket: Option<PathBuf>,
        config: Option<PathBuf>,
        command: String,
    },
    Run {
        config: PathBuf,
        log_format: LogFormat,
    },
}

const USAGE: &str = "\
Usage:
  sweep [OPTIONS] [CONFIG_PATH]
  sweep --check [CONFIG_PATH]
  sweep ctl [--socket <PATH> | --config <PATH>] <COMMAND...>

Options:
  -h, --help                   Show this help message and exit
  -V, --version                Show version and exit
      --check [CONFIG_PATH]    Validate config file and exit without starting
      --log-format <text|json> Log output format (env: SWEEP_LOG_FORMAT)
";

fn parse_args(args: &[OsString], env_log_format: Option<&str>) -> Result<CliAction> {
    if let Some(first) = args.first()
        && first == "ctl"
    {
        return parse_ctl_args(&args[1..]);
    }

    let mut log_format = match env_log_format {
        Some(val) if !val.trim().is_empty() => LogFormat::parse(val)?,
        _ => LogFormat::Text,
    };
    let mut check = false;
    let mut config: Option<PathBuf> = None;
    let mut positional_only = false;

    let mut i = 0;
    while i < args.len() {
        let raw = &args[i];
        if !positional_only && let Some(s) = raw.to_str() {
            match s {
                "-h" | "--help" => return Ok(CliAction::Help),
                "-V" | "--version" => return Ok(CliAction::Version),
                "--check" => {
                    check = true;
                    i += 1;
                    continue;
                }
                "--log-format" => {
                    i += 1;
                    let val = args
                        .get(i)
                        .and_then(|v| v.to_str())
                        .context("--log-format requires a value ('text' or 'json')")?;
                    log_format = LogFormat::parse(val)?;
                    i += 1;
                    continue;
                }
                "--" => {
                    positional_only = true;
                    i += 1;
                    continue;
                }
                _ if s.starts_with("--log-format=") => {
                    let val = &s["--log-format=".len()..];
                    log_format = LogFormat::parse(val)?;
                    i += 1;
                    continue;
                }
                _ if s.starts_with('-') => {
                    bail!("unknown option '{s}' (try --help)");
                }
                _ => {}
            }
        }
        if config.is_some() {
            bail!(
                "unexpected extra argument '{}' (try --help)",
                raw.to_string_lossy()
            );
        }
        config = Some(PathBuf::from(raw));
        i += 1;
    }

    let config = config.unwrap_or_else(|| PathBuf::from("sweep.toml"));
    if check {
        Ok(CliAction::Check { config })
    } else {
        Ok(CliAction::Run { config, log_format })
    }
}

fn parse_ctl_args(args: &[OsString]) -> Result<CliAction> {
    let mut socket: Option<PathBuf> = None;
    let mut config: Option<PathBuf> = None;
    let mut cmd_parts: Vec<String> = Vec::new();
    let mut i = 0;
    let mut parsing_flags = true;

    while i < args.len() {
        let raw = &args[i];
        if parsing_flags && let Some(s) = raw.to_str() {
            match s {
                "-h" | "--help" => return Ok(CliAction::Help),
                "--" => {
                    parsing_flags = false;
                    i += 1;
                    continue;
                }
                "-s" | "--socket" => {
                    i += 1;
                    let val = args.get(i).context("--socket requires a path")?;
                    socket = Some(PathBuf::from(val));
                    i += 1;
                    continue;
                }
                "-c" | "--config" => {
                    i += 1;
                    let val = args.get(i).context("--config requires a path")?;
                    config = Some(PathBuf::from(val));
                    i += 1;
                    continue;
                }
                _ if s.starts_with("--socket=") => {
                    socket = Some(PathBuf::from(&s["--socket=".len()..]));
                    i += 1;
                    continue;
                }
                _ if s.starts_with("--config=") => {
                    config = Some(PathBuf::from(&s["--config=".len()..]));
                    i += 1;
                    continue;
                }
                _ if s.starts_with('-') => {
                    bail!("unknown ctl option '{s}' (try --help)");
                }
                _ => {
                    parsing_flags = false;
                }
            }
        }
        cmd_parts.push(raw.to_string_lossy().into_owned());
        i += 1;
    }

    if socket.is_some() && config.is_some() {
        bail!("cannot specify both --socket and --config");
    }
    if cmd_parts.is_empty() {
        bail!(
            "missing command for ctl (usage: sweep ctl [--socket <path> | --config <path>] <command...>)"
        );
    }
    Ok(CliAction::Ctl {
        socket,
        config,
        command: cmd_parts.join(" "),
    })
}

fn format_hms() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    #[cfg(unix)]
    {
        let t = secs as libc::time_t;
        let mut tm = std::mem::MaybeUninit::<libc::tm>::zeroed();
        // SAFETY: `localtime_r` writes into our valid `tm` pointer and is thread-safe.
        let ok = unsafe { !libc::localtime_r(&t, tm.as_mut_ptr()).is_null() };
        if ok {
            // SAFETY: initialized by `localtime_r` on non-null return.
            let tm = unsafe { tm.assume_init() };
            return format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec);
        }
    }
    let day = secs % 86_400;
    format!("{:02}:{:02}:{:02}", day / 3600, (day % 3600) / 60, day % 60)
}

struct ConsoleFormat {
    ansi: bool,
}

impl<S, N> tracing_subscriber::fmt::FormatEvent<S, N> for ConsoleFormat
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
    N: for<'a> tracing_subscriber::fmt::FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &tracing_subscriber::fmt::FmtContext<'_, S, N>,
        mut writer: tracing_subscriber::fmt::format::Writer<'_>,
        event: &tracing::Event<'_>,
    ) -> std::fmt::Result {
        let hms = format_hms();
        let level = *event.metadata().level();
        let (label, color) = match level {
            tracing::Level::ERROR => ("ERROR", "\x1b[1;31m"),
            tracing::Level::WARN => ("WARN ", "\x1b[1;33m"),
            tracing::Level::INFO => ("INFO ", "\x1b[1;32m"),
            tracing::Level::DEBUG => ("DEBUG", "\x1b[34m"),
            tracing::Level::TRACE => ("TRACE", "\x1b[35m"),
        };

        if self.ansi {
            write!(writer, "\x1b[90m{hms}\x1b[0m {color}{label}\x1b[0m ")?;
        } else {
            write!(writer, "{hms} {label} ")?;
        }

        ctx.field_format().format_fields(writer.by_ref(), event)?;
        writeln!(writer)
    }
}

fn init_logging(format: LogFormat) {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let ring = crash::log_ring_layer();
    match format {
        LogFormat::Text => {
            use std::io::IsTerminal;
            let ansi = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
            tracing_subscriber::registry()
                .with(filter)
                .with(tracing_subscriber::fmt::layer().event_format(ConsoleFormat { ansi }))
                .with(ring)
                .init();
        }
        LogFormat::Json => {
            tracing_subscriber::registry()
                .with(filter)
                .with(tracing_subscriber::fmt::layer().json())
                .with(ring)
                .init();
        }
    }
}

fn config_parent_dir(path: &Path) -> PathBuf {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

fn run_check(path: &Path) -> Result<()> {
    config::Config::load(path)?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut raw_args = std::env::args_os();
    let arg0 = raw_args.next().unwrap_or_default();
    let restart_args: Vec<OsString> = raw_args.collect();
    let env_log_format = std::env::var("SWEEP_LOG_FORMAT").ok();

    let action = match parse_args(&restart_args, env_log_format.as_deref()) {
        Ok(action) => action,
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::exit(2);
        }
    };

    let (path, log_format) = match action {
        CliAction::Help => {
            print!("{USAGE}");
            return Ok(());
        }
        CliAction::Version => {
            println!("sweep {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        CliAction::Check { config } => match run_check(&config) {
            Ok(()) => {
                println!("config ok: {}", config.display());
                return Ok(());
            }
            Err(e) => {
                eprintln!("config error: {e:#}");
                std::process::exit(1);
            }
        },
        CliAction::Ctl {
            socket,
            config,
            command,
        } => {
            let sock_path = match socket {
                Some(p) => p,
                None => {
                    let cfg_path = config.unwrap_or_else(|| PathBuf::from("sweep.toml"));
                    let cfg = config::Config::load(&cfg_path)?;
                    let raw = cfg.control_socket.as_deref().with_context(|| {
                        format!("control_socket is not configured in {}", cfg_path.display())
                    })?;
                    control::resolve_socket_path(&config_parent_dir(&cfg_path), raw)
                }
            };
            let output = control::send_command(&sock_path, &command).await?;
            print!("{output}");
            return Ok(());
        }
        CliAction::Run { config, log_format } => (config, log_format),
    };

    init_logging(log_format);
    let config_dir = config_parent_dir(&path);
    crash::install_panic_hook(config_dir.join("crash-reports"), Some(path.clone()));

    #[cfg(unix)]
    let restart_exe = resolve_startup_exe(&arg0)?;
    let resume_key = take_resume_key_from_env();

    let cfg = config::Config::load_or_create(&path)?;
    let permissions = Arc::new(perms::Permissions::open(&cfg.permissions, &config_dir).await?);
    let sync_secs = cfg.permissions.sync_interval_secs;
    let plugins_dir = config_dir.join(&cfg.plugins_dir);
    let control_socket_cfg = cfg.control_socket.clone();

    let mut proxy_inner = session::Proxy::new(cfg, Some(path), permissions.clone())?;
    if let Some(key) = resume_key {
        proxy_inner.set_resume_key(key);
    }
    let (restart_tx, mut restart_rx) = tokio::sync::mpsc::channel::<()>(1);
    proxy_inner.set_restart_tx(restart_tx);
    let proxy = Arc::new(proxy_inner);
    proxy.bind_self();
    crash::register_proxy(&proxy);
    let loaded_plugins = plugins::Plugins::load_dir_with_config(
        &plugins_dir,
        proxy.cfg().plugins.clone(),
        Arc::clone(&proxy) as Arc<dyn plugins::Host>,
    )?;
    let plugin_count = loaded_plugins.list().len();
    proxy.set_plugins(loaded_plugins);
    tracing::info!("loaded {plugin_count} plugin(s)");
    proxy.spawn_background();

    if let Some(ref raw_sock) = control_socket_cfg {
        #[cfg(unix)]
        {
            let sock_path = control::resolve_socket_path(&config_dir, raw_sock);
            let ctrl_listener = control::bind(&sock_path)?;
            proxy.set_control_socket_path(sock_path.clone());
            tracing::info!("control socket listening on {}", sock_path.display());
            tokio::spawn(control::serve(ctrl_listener, proxy.clone()));
        }
        #[cfg(not(unix))]
        {
            let _ = raw_sock;
            tracing::warn!("control_socket is only supported on Unix; ignoring");
        }
    }

    if sync_secs > 0 {
        let perms_sync = permissions;
        let hud_proxy = proxy.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(sync_secs));
            interval.tick().await;
            loop {
                interval.tick().await;
                match perms_sync.refresh().await {
                    Ok(()) => {
                        // Permissions may have changed: refresh cached anticheat bypass checks.
                        hud_proxy.bump_perm_epoch();
                        hud_proxy.mark_hud_dirty();
                    }
                    Err(e) => tracing::warn!("permissions refresh failed: {e:#}"),
                }
            }
        });
    }

    let limiter_cleanup = proxy.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        interval.tick().await;
        loop {
            interval.tick().await;
            limiter_cleanup.limiter.cleanup(Instant::now());
        }
    });

    let cfg = proxy.cfg();
    let metrics_cfg = cfg.metrics.clone();
    let (listener, adopted) = {
        #[cfg(unix)]
        {
            match adopt_listener_from_env()? {
                Some(l) => (l, true),
                None => (bind_with_backlog(&cfg.bind, 1024).await?, false),
            }
        }
        #[cfg(not(unix))]
        {
            (bind_with_backlog(&cfg.bind, 1024).await?, false)
        }
    };
    let pp = if cfg.proxy_protocol {
        ", proxy protocol"
    } else {
        ""
    };
    let resumed = if adopted { ", resumed" } else { "" };
    tracing::info!(
        "Sweep listening on {} (Minecraft {}, online mode: {}, forwarding: {:?}{pp}{resumed})",
        cfg.bind,
        versions::VERSION_RANGE,
        cfg.online_mode,
        cfg.forwarding
    );
    tracing::info!("type help for console commands");
    drop(cfg);

    if metrics_cfg.enabled {
        let metrics_ref = proxy.metrics.clone();
        let snap: Arc<dyn metrics::Snapshot + Send + Sync> = proxy.clone();
        tokio::spawn(async move {
            if let Err(e) = metrics::serve(metrics_cfg, metrics_ref, snap).await {
                tracing::error!("metrics server failed: {e:#}");
            }
        });
    }

    tokio::spawn(ping::run(proxy.clone()));
    tokio::spawn(console::run(proxy.clone()));

    proxy.dispatch_startup_enable();

    #[cfg(unix)]
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("installing SIGTERM handler")?;
    #[cfg(unix)]
    let mut sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        .context("installing SIGHUP handler")?;

    loop {
        #[cfg(unix)]
        let sigterm_fut = sigterm.recv();
        #[cfg(not(unix))]
        let sigterm_fut = std::future::pending::<Option<()>>();

        #[cfg(unix)]
        let sighup_fut = sighup.recv();
        #[cfg(not(unix))]
        let sighup_fut = std::future::pending::<Option<()>>();

        tokio::select! {
            res = listener.accept() => {
                let (stream, addr) = res?;
                let proxy = proxy.clone();
                tokio::spawn(async move {
                    if let Err(e) = session::handle(proxy, stream, addr).await {
                        tracing::debug!("{addr}: {e:#}");
                    }
                });
            }
            _ = restart_rx.recv() => {
                #[cfg(unix)]
                {
                    if let Err(e) = perform_restart(&proxy, &listener, &restart_exe, &restart_args).await {
                        tracing::error!("restart failed: {e:#}");
                        proxy.cancel_restart();
                    }
                }
                #[cfg(not(unix))]
                {
                    let _ = &restart_args;
                    proxy.cancel_restart();
                }
            }
            _ = tokio::signal::ctrl_c() => {
                console::shutdown(&proxy).await;
            }
            _ = sigterm_fut => {
                tracing::info!("received SIGTERM");
                console::shutdown(&proxy).await;
            }
            _ = sighup_fut => {
                tracing::info!("received SIGHUP, reloading config");
                match proxy.reload() {
                    Ok(warnings) => {
                        for w in warnings {
                            tracing::warn!("reload: {w}");
                        }
                    }
                    Err(e) => tracing::error!("SIGHUP reload failed: {e:#}"),
                }
            }
        }
    }
}

fn take_resume_key_from_env() -> Option<[u8; 32]> {
    let val = std::env::var("SWEEP_RESUME_KEY").ok()?;
    // Removed at startup so child processes don't inherit the key unintentionally.
    unsafe { std::env::remove_var("SWEEP_RESUME_KEY") };
    match session::decode_hex_key(&val) {
        Some(key) => Some(key),
        None => {
            tracing::warn!("ignoring invalid SWEEP_RESUME_KEY");
            None
        }
    }
}

async fn bind_with_backlog(bind: &str, backlog: i32) -> Result<TcpListener> {
    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host(bind)
        .await
        .with_context(|| format!("resolving {bind}"))?
        .collect();
    anyhow::ensure!(!addrs.is_empty(), "no addresses resolved for {bind}");
    let mut last_err = None;
    for addr in addrs {
        match try_bind_addr(addr, backlog) {
            Ok(l) => return Ok(l),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap())
}

fn try_bind_addr(addr: std::net::SocketAddr, backlog: i32) -> Result<TcpListener> {
    let domain = match addr {
        std::net::SocketAddr::V4(_) => socket2::Domain::IPV4,
        std::net::SocketAddr::V6(_) => socket2::Domain::IPV6,
    };
    let sock = socket2::Socket::new(domain, socket2::Type::STREAM, Some(socket2::Protocol::TCP))?;
    sock.set_reuse_address(true)?;
    sock.bind(&addr.into())?;
    sock.listen(backlog)?;
    sock.set_nonblocking(true)?;
    let std_listener: std::net::TcpListener = sock.into();
    Ok(TcpListener::from_std(std_listener)?)
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
}

#[cfg(unix)]
fn resolve_startup_exe(arg0: &OsStr) -> Result<PathBuf> {
    if !arg0.is_empty() {
        let p = Path::new(arg0);
        if p.components().count() > 1 {
            return Ok(std::path::absolute(p)?);
        }
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join(p);
                if is_executable_file(&candidate) {
                    return Ok(std::path::absolute(&candidate)?);
                }
            }
        }
    }
    Ok(std::env::current_exe()?)
}

#[cfg(unix)]
fn set_cloexec(fd: std::os::unix::io::RawFd, cloexec: bool) -> Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error()).context("fcntl(F_GETFD)");
    }
    let new_flags = if cloexec {
        flags | libc::FD_CLOEXEC
    } else {
        flags & !libc::FD_CLOEXEC
    };
    if unsafe { libc::fcntl(fd, libc::F_SETFD, new_flags) } < 0 {
        return Err(std::io::Error::last_os_error()).context("fcntl(F_SETFD)");
    }
    Ok(())
}

#[cfg(unix)]
fn adopt_listener_from_env() -> Result<Option<TcpListener>> {
    use std::os::unix::io::{FromRawFd, RawFd};
    let Ok(val) = std::env::var("SWEEP_LISTEN_FD") else {
        return Ok(None);
    };
    unsafe { std::env::remove_var("SWEEP_LISTEN_FD") };
    let fd: RawFd = val.trim().parse().context("invalid SWEEP_LISTEN_FD")?;
    anyhow::ensure!(fd >= 0, "negative SWEEP_LISTEN_FD");
    set_cloexec(fd, true).context("setting FD_CLOEXEC on inherited listener")?;
    let std_listener = unsafe { std::net::TcpListener::from_raw_fd(fd) };
    std_listener.set_nonblocking(true)?;
    Ok(Some(TcpListener::from_std(std_listener)?))
}

#[cfg(unix)]
async fn perform_restart(
    proxy: &session::Proxy,
    listener: &TcpListener,
    exe: &Path,
    args: &[OsString],
) -> Result<()> {
    use std::os::unix::io::AsRawFd;
    use std::os::unix::process::CommandExt;

    tracing::info!("restarting: draining clients...");
    proxy.drain_for_restart(Duration::from_secs(5)).await;
    tracing::info!("restarting: exec {}", exe.display());

    let fd = listener.as_raw_fd();
    set_cloexec(fd, false)?;
    let key_hex = session::encode_hex_key(&proxy.resume_key());
    let err = std::process::Command::new(exe)
        .args(args)
        .env("SWEEP_LISTEN_FD", fd.to_string())
        .env("SWEEP_RESUME_KEY", key_hex)
        .exec();
    let _ = set_cloexec(fd, true);
    Err(err).with_context(|| format!("exec {}", exe.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn parse_help_and_version_flags() {
        assert_eq!(parse_args(&os(&["-h"]), None).unwrap(), CliAction::Help);
        assert_eq!(parse_args(&os(&["--help"]), None).unwrap(), CliAction::Help);
        assert_eq!(parse_args(&os(&["-V"]), None).unwrap(), CliAction::Version);
        assert_eq!(
            parse_args(&os(&["--version"]), None).unwrap(),
            CliAction::Version
        );
        assert_eq!(
            parse_args(&os(&["ctl", "--help"]), None).unwrap(),
            CliAction::Help
        );
    }

    #[test]
    fn parse_check_flag_with_and_without_path() {
        assert_eq!(
            parse_args(&os(&["--check"]), None).unwrap(),
            CliAction::Check {
                config: PathBuf::from("sweep.toml"),
            }
        );
        assert_eq!(
            parse_args(&os(&["--check", "/etc/sweep.toml"]), None).unwrap(),
            CliAction::Check {
                config: PathBuf::from("/etc/sweep.toml"),
            }
        );
        assert_eq!(
            parse_args(&os(&["custom.toml", "--check"]), None).unwrap(),
            CliAction::Check {
                config: PathBuf::from("custom.toml"),
            }
        );
    }

    #[test]
    fn parse_log_format_flag_and_env() {
        assert_eq!(
            parse_args(&os(&[]), None).unwrap(),
            CliAction::Run {
                config: PathBuf::from("sweep.toml"),
                log_format: LogFormat::Text,
            }
        );
        assert_eq!(
            parse_args(&os(&[]), Some("json")).unwrap(),
            CliAction::Run {
                config: PathBuf::from("sweep.toml"),
                log_format: LogFormat::Json,
            }
        );
        assert_eq!(
            parse_args(&os(&["--log-format", "text"]), Some("json")).unwrap(),
            CliAction::Run {
                config: PathBuf::from("sweep.toml"),
                log_format: LogFormat::Text,
            }
        );
        assert_eq!(
            parse_args(&os(&["--log-format=json", "prod.toml"]), None).unwrap(),
            CliAction::Run {
                config: PathBuf::from("prod.toml"),
                log_format: LogFormat::Json,
            }
        );
        assert!(parse_args(&os(&["--log-format", "yaml"]), None).is_err());
        assert!(parse_args(&os(&[]), Some("yaml")).is_err());
    }

    #[test]
    fn parse_rejects_unknown_flags() {
        assert!(parse_args(&os(&["--unknown"]), None).is_err());
        assert!(parse_args(&os(&["-x"]), None).is_err());
        assert!(parse_args(&os(&["a.toml", "b.toml"]), None).is_err());
    }

    #[test]
    fn parse_ctl_subcommand() {
        assert_eq!(
            parse_args(&os(&["ctl", "list"]), None).unwrap(),
            CliAction::Ctl {
                socket: None,
                config: None,
                command: "list".into(),
            }
        );
        assert_eq!(
            parse_args(
                &os(&[
                    "ctl",
                    "--socket",
                    "/tmp/sweep.sock",
                    "send",
                    "alice",
                    "lobby"
                ]),
                None
            )
            .unwrap(),
            CliAction::Ctl {
                socket: Some(PathBuf::from("/tmp/sweep.sock")),
                config: None,
                command: "send alice lobby".into(),
            }
        );
        assert_eq!(
            parse_args(&os(&["ctl", "-c", "/etc/sweep.toml", "reload"]), None).unwrap(),
            CliAction::Ctl {
                socket: None,
                config: Some(PathBuf::from("/etc/sweep.toml")),
                command: "reload".into(),
            }
        );
        assert_eq!(
            parse_args(&os(&["ctl", "--socket=/tmp/s.sock", "servers"]), None).unwrap(),
            CliAction::Ctl {
                socket: Some(PathBuf::from("/tmp/s.sock")),
                config: None,
                command: "servers".into(),
            }
        );
        assert!(parse_args(&os(&["ctl"]), None).is_err());
        assert!(
            parse_args(
                &os(&["ctl", "--socket", "a.sock", "--config", "a.toml", "list"]),
                None
            )
            .is_err()
        );
    }

    #[test]
    fn check_does_not_create_missing_file_and_validates_existing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist.toml");
        assert!(run_check(&missing).is_err());
        assert!(
            !missing.exists(),
            "--check must never create a missing config file"
        );

        let valid = dir.path().join("valid.toml");
        std::fs::write(
            &valid,
            r#"
bind = "127.0.0.1:25565"
motd = "hi"
max_players = 10
online_mode = false
compression_threshold = 256
forwarding = "none"
try = ["lobby"]

[servers]
lobby = "127.0.0.1:30066"
"#,
        )
        .unwrap();
        assert!(run_check(&valid).is_ok());

        let invalid = dir.path().join("invalid.toml");
        std::fs::write(&invalid, "not valid toml = [").unwrap();
        assert!(run_check(&invalid).is_err());
    }

    #[test]
    fn console_format_outputs_time_level_message() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct Buf(Arc<Mutex<Vec<u8>>>);
        impl Write for Buf {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Buf {
            type Writer = Buf;
            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }

        let buf = Buf::default();
        let subscriber = tracing_subscriber::fmt()
            .event_format(ConsoleFormat { ansi: false })
            .with_writer(buf.clone())
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("loaded plugin proxycore 0.1.0");
            tracing::warn!("server survival is offline");
        });

        let out = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 2);
        // Format: HH:MM:SS LEVEL Message
        assert!(lines[0].len() >= 15);
        assert_eq!(&lines[0][2..3], ":");
        assert_eq!(&lines[0][5..6], ":");
        assert!(lines[0].ends_with(" INFO  loaded plugin proxycore 0.1.0"));
        assert!(lines[1].ends_with(" WARN  server survival is offline"));
        assert!(!lines[0].contains("sweep::"));
    }
}
