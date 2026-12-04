use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use sweep::{config, session, versions};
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
    let proxy = Arc::new(session::Proxy::new(cfg)?);

    let listener = TcpListener::bind(&proxy.cfg.bind).await?;
    tracing::info!(
        "Sweep listening on {} (Minecraft {}, online mode: {}, forwarding: {:?})",
        proxy.cfg.bind,
        versions::VERSION_RANGE,
        proxy.cfg.online_mode,
        proxy.cfg.forwarding
    );

    loop {
        let (stream, addr) = listener.accept().await?;
        let proxy = proxy.clone();
        tokio::spawn(async move {
            if let Err(e) = session::handle(proxy, stream, addr).await {
                tracing::debug!("{addr}: {e:#}");
            }
        });
    }
}
