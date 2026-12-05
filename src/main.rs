use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use sweep::{config, console, metrics, perms, ping, plugins, session, versions};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let mut raw_args = std::env::args_os();
    let arg0 = raw_args.next().unwrap_or_default();
    let restart_args: Vec<OsString> = raw_args.collect();
    #[cfg(unix)]
    let restart_exe = resolve_startup_exe(&arg0)?;
    let resume_key = take_resume_key_from_env();

    let path = restart_args
        .first()
        .map(PathBuf::from)
        .unwrap_or_else(|| "sweep.toml".into());
    let cfg = config::Config::load_or_create(&path)?;
    let config_dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let permissions = Arc::new(perms::Permissions::open(&cfg.permissions, &config_dir).await?);
    let sync_secs = cfg.permissions.sync_interval_secs;
    let plugins_dir = config_dir.join(&cfg.plugins_dir);

    let mut proxy_inner = session::Proxy::new(cfg, Some(path), permissions.clone())?;
    if let Some(key) = resume_key {
        proxy_inner.set_resume_key(key);
    }
    let (restart_tx, mut restart_rx) = tokio::sync::mpsc::channel::<()>(1);
    proxy_inner.set_restart_tx(restart_tx);
    let proxy = Arc::new(proxy_inner);
    proxy.bind_self();
    let loaded_plugins = plugins::Plugins::load_dir(&plugins_dir, proxy.as_ref())?;
    let plugin_count = loaded_plugins.list().len();
    proxy.set_plugins(loaded_plugins);
    tracing::info!("loaded {plugin_count} plugin(s)");
    proxy.spawn_background();

    if sync_secs > 0 {
        let perms_sync = permissions;
        let hud_proxy = proxy.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(sync_secs));
            interval.tick().await;
            loop {
                interval.tick().await;
                match perms_sync.refresh().await {
                    Ok(()) => hud_proxy.mark_hud_dirty(),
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

    loop {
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
