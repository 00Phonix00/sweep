use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use sweep::{config, console, perms, ping, plugins, session, versions};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let path = std::env::args()
        .nth(1)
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

    let proxy = Arc::new(session::Proxy::new(cfg, Some(path), permissions.clone())?);
    let loaded_plugins = plugins::Plugins::load_dir(&plugins_dir, proxy.as_ref())?;
    let plugin_count = loaded_plugins.list().len();
    proxy.set_plugins(loaded_plugins);
    tracing::info!("loaded {plugin_count} plugin(s)");

    if sync_secs > 0 {
        let perms_sync = permissions;
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(sync_secs));
            interval.tick().await;
            loop {
                interval.tick().await;
                if let Err(e) = perms_sync.refresh().await {
                    tracing::warn!("permissions refresh failed: {e:#}");
                }
            }
        });
    }

    let cfg = proxy.cfg();
    let listener = TcpListener::bind(&cfg.bind).await?;
    let pp = if cfg.proxy_protocol {
        ", proxy protocol"
    } else {
        ""
    };
    tracing::info!(
        "Sweep listening on {} (Minecraft {}, online mode: {}, forwarding: {:?}{pp})",
        cfg.bind,
        versions::VERSION_RANGE,
        cfg.online_mode,
        cfg.forwarding
    );
    tracing::info!("type help for console commands");
    drop(cfg);

    tokio::spawn(ping::run(proxy.clone()));
    tokio::spawn(console::run(proxy.clone()));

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
            _ = tokio::signal::ctrl_c() => {
                console::shutdown(&proxy).await;
            }
        }
    }
}
