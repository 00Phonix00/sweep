use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use rand::{Rng, distributions::Alphanumeric};
use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Forwarding {
    /// Backends see the proxy's address and offline-mode UUIDs.
    None,
    /// BungeeCord-style forwarding through the handshake (spigot.yml `bungeecord: true`).
    Legacy,
    /// Velocity "modern" forwarding, HMAC-signed (Paper `proxies.velocity`).
    Modern,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub bind: String,
    pub motd: String,
    pub max_players: i32,
    pub online_mode: bool,
    pub compression_threshold: i32,
    pub forwarding: Forwarding,
    #[serde(default)]
    pub forwarding_secret: String,
    #[serde(default)]
    pub favicon: Option<String>,
    /// Switch servers without the "Reconfiguring"/loading screens when possible.
    #[serde(default)]
    pub seamless_switch: bool,
    /// Servers tried in order on join and when a player is kicked.
    #[serde(rename = "try")]
    pub try_servers: Vec<String>,
    /// name -> "host:port"
    pub servers: BTreeMap<String, String>,
}

fn template() -> String {
    let secret: String = rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(24)
        .map(char::from)
        .collect();
    format!(
        r#"# Sweep proxy configuration

# Address and port players connect to.
bind = "0.0.0.0:25565"

# Server list message. "&" color codes are supported.
motd = "&3A Sweep proxy"
max_players = 500

# Authenticate players with Mojang. Keep this on unless you know what you are doing.
online_mode = true

# Packets at least this many bytes are compressed. -1 disables compression.
compression_threshold = 256

# How player info (UUID, skin, IP) reaches backend servers:
#   "modern" - Paper: config/paper-global.yml -> proxies.velocity.enabled: true, same secret
#   "legacy" - Spigot/Paper: spigot.yml -> settings.bungeecord: true
#   "none"   - backends just see offline-mode players
# Backends must run with online-mode=false in all cases.
forwarding = "modern"
forwarding_secret = "{secret}"

# Switch servers without a loading screen, like a teleport.
# Only works between servers with the same Minecraft version and datapacks; otherwise
# Sweep falls back to the normal switch (with the loading screen) automatically.
seamless_switch = true

# Optional 64x64 PNG shown in the server list.
# favicon = "server-icon.png"

# Servers tried in order when a player joins or is kicked.
try = ["lobby"]

[servers]
lobby = "127.0.0.1:30066"
survival = "127.0.0.1:30067"
"#
    )
}

impl Config {
    /// Loads the config, writing the default one first if the file does not exist.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        if !path.exists() {
            std::fs::write(path, template())
                .with_context(|| format!("writing {}", path.display()))?;
            tracing::info!("created default config at {}", path.display());
        }
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let cfg: Config =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<()> {
        if self.servers.is_empty() {
            bail!("no servers configured");
        }
        if self.try_servers.is_empty() {
            bail!("`try` must list at least one server");
        }
        for name in &self.try_servers {
            if !self.servers.contains_key(name) {
                bail!("`try` lists unknown server '{name}'");
            }
        }
        for (name, addr) in &self.servers {
            if addr
                .rsplit_once(':')
                .and_then(|(_, p)| p.parse::<u16>().ok())
                .is_none()
            {
                bail!("server '{name}' address '{addr}' must be host:port");
            }
        }
        if self.forwarding == Forwarding::Modern && self.forwarding_secret.is_empty() {
            bail!("modern forwarding needs a forwarding_secret");
        }
        Ok(())
    }

    pub fn motd_text(&self) -> String {
        self.motd.replace('&', "§")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_parses() {
        let cfg: Config = toml::from_str(&template()).unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.forwarding, Forwarding::Modern);
        assert_eq!(cfg.servers.len(), 2);
    }
}
