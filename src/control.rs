//! Headless local control socket (Unix domain socket) for `sweep ctl`.

use std::path::{Path, PathBuf};

/// Resolves a configured `control_socket` path against `config_dir` if relative.
pub fn resolve_socket_path(config_dir: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        config_dir.join(p)
    }
}

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use anyhow::{Context, Result, bail};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};
    use tokio::time::timeout;

    use crate::console::{self, Outcome};
    use crate::session::Proxy;

    const MAX_LINE_BYTES: usize = 8 * 1024;
    const CLIENT_TIMEOUT: Duration = Duration::from_secs(10);

    /// Binds a Unix domain socket at `path` with `0600` permissions, cleaning up a stale socket first.
    pub fn bind(path: &Path) -> Result<UnixListener> {
        if let Ok(meta) = path.symlink_metadata() {
            if !meta.file_type().is_socket() {
                bail!(
                    "refusing to overwrite non-socket file at {}",
                    path.display()
                );
            }
            if std::os::unix::net::UnixStream::connect(path).is_ok() {
                bail!("control socket {} is already in use", path.display());
            }
            std::fs::remove_file(path)
                .with_context(|| format!("removing stale control socket {}", path.display()))?;
        }
        let listener = UnixListener::bind(path)
            .with_context(|| format!("binding control socket {}", path.display()))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("setting permissions on {}", path.display()))?;
        Ok(listener)
    }

    /// Serves newline-delimited console commands on `listener` until aborted.
    pub async fn serve(listener: UnixListener, proxy: Arc<Proxy>) {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let proxy = Arc::clone(&proxy);
                    tokio::spawn(async move {
                        let _ = timeout(CLIENT_TIMEOUT, handle_client(stream, proxy)).await;
                    });
                }
                Err(e) => {
                    tracing::error!("control socket accept failed: {e:#}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }

    async fn handle_client(stream: UnixStream, proxy: Arc<Proxy>) -> Result<()> {
        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);
        let mut buf = Vec::new();

        loop {
            buf.clear();
            let mut limited = (&mut reader).take(MAX_LINE_BYTES as u64 + 1);
            let n = limited.read_until(b'\n', &mut buf).await?;
            if n == 0 {
                break;
            }
            if buf.len() > MAX_LINE_BYTES {
                write_half.write_all(b"error: command too long\n").await?;
                write_half.flush().await?;
                break;
            }
            let line = String::from_utf8_lossy(&buf);
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            match console::execute(&proxy, trimmed).await {
                Outcome::Lines(lines) => {
                    for l in lines {
                        write_half.write_all(l.as_bytes()).await?;
                        write_half.write_all(b"\n").await?;
                    }
                    write_half.flush().await?;
                }
                Outcome::Stop => {
                    write_half.write_all(b"shutting down\n").await?;
                    write_half.flush().await?;
                    let _ = write_half.shutdown().await;
                    let proxy = Arc::clone(&proxy);
                    tokio::spawn(async move {
                        console::shutdown(&proxy).await;
                    });
                    return Ok(());
                }
                Outcome::Restart => {
                    let msg = if proxy.request_restart() {
                        "restarting...\n"
                    } else {
                        "restart is already in progress or unavailable\n"
                    };
                    write_half.write_all(msg.as_bytes()).await?;
                    write_half.flush().await?;
                }
            }
        }
        let _ = write_half.shutdown().await;
        Ok(())
    }

    /// Sends one console command to a running proxy's control socket and returns its output.
    pub async fn send_command(socket_path: &Path, command: &str) -> Result<String> {
        let mut stream = UnixStream::connect(socket_path)
            .await
            .with_context(|| format!("connecting to control socket {}", socket_path.display()))?;
        let mut payload = String::with_capacity(command.len() + 1);
        payload.push_str(command.trim());
        payload.push('\n');
        stream.write_all(payload.as_bytes()).await?;
        stream.shutdown().await?;

        let mut response = String::new();
        timeout(CLIENT_TIMEOUT, stream.read_to_string(&mut response))
            .await
            .context("timed out waiting for control socket response")??;
        Ok(response)
    }
}

#[cfg(unix)]
pub use unix::{bind, send_command, serve};

#[cfg(not(unix))]
pub async fn send_command(_socket_path: &Path, _command: &str) -> anyhow::Result<String> {
    anyhow::bail!("control socket is only supported on Unix")
}
