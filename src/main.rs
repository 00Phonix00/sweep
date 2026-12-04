use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use sweep::{config, console, ping, session, versions};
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
    let proxy = Arc::new(session::Proxy::new(cfg, Some(path))?);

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
