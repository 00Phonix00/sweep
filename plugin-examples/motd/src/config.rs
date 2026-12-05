//! Configuration types and embedded default TOML for the `motd` plugin.

use std::collections::HashMap;

use serde::Deserialize;

/// Default `plugins/motd.toml` written by Sweep on first run.
pub const DEFAULT_CONFIG_TOML: &str = r##"# Sweep MOTD plugin configuration (plugins/motd.toml).
# Reload changes in-game or from the console with `/motd reload` (requires `motd.admin`).
#
# Text uses `&` color codes (`&a`, `&b`, `&l`, `&r`, ...).
# Placeholders available in `motds` and `hover`:
#   {online}  Current online player count
#   {max}     Effective max player count (includes `fake_max_offset` when set)
#   {host}    Lowercased virtual host requested by the client

# Selection mode for `motds`: "rotate" (sequential) or "random".
mode = "rotate"

# List of 2-line MOTD entries (each entry's lines are joined with `\n`).
motds = [
  ["&b&lSWEEP NETWORK &8- &71.20.2 - 26.2", "&7Welcome! &f{online}&7/&f{max} &7players online"],
  ["&b&lSWEEP NETWORK &8- &aSurvival &7& &eLobby", "&7Connect via &f{host}"],
]

# Optional player hover sample lines (up to 20 lines; empty `[]` keeps Sweep's default).
hover = [
  "&b&lSweep Network",
  "&7Online: &f{online}&7/&f{max}",
  "&7Host: &f{host}",
]

# Optional fake max player count: when set, reports `max = online + N` (for example `1`
# shows 12/13 when 12 players are online). Comment out or omit to use Sweep's `max_players`.
# fake_max_offset = 1

# Optional per-virtual-host overrides (`[hosts."<virtual-host>"]`, matched case-insensitively).
# Any omitted field inherits from the top-level configuration.
#
# [hosts."play.example.com"]
# mode = "random"
# motds = [
#   ["&a&lPLAY.EXAMPLE.COM", "&7Main survival server &8| &f{online}/{max}"],
# ]
# hover = ["&aMain Realm", "&7Players: &f{online}/{max}"]
# fake_max_offset = 5
"##;

fn default_motds() -> Vec<Vec<String>> {
    vec![
        vec![
            "&b&lSWEEP NETWORK &8- &71.20.2 - 26.2".to_owned(),
            "&7Welcome! &f{online}&7/&f{max} &7players online".to_owned(),
        ],
        vec![
            "&b&lSWEEP NETWORK &8- &aSurvival &7& &eLobby".to_owned(),
            "&7Connect via &f{host}".to_owned(),
        ],
    ]
}

fn default_hover() -> Vec<String> {
    vec![
        "&b&lSweep Network".to_owned(),
        "&7Online: &f{online}&7/&f{max}".to_owned(),
        "&7Host: &f{host}".to_owned(),
    ]
}

/// How an entry is chosen from `motds` on each `server_list` ping.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SelectionMode {
    #[default]
    Rotate,
    Random,
}

/// Optional per-virtual-host overrides (`[hosts."play.example.com"]`).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct HostOverride {
    pub mode: Option<SelectionMode>,
    pub motds: Option<Vec<Vec<String>>>,
    pub hover: Option<Vec<String>>,
    pub fake_max_offset: Option<usize>,
}

/// Top-level `plugins/motd.toml` configuration.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Config {
    pub mode: SelectionMode,
    #[serde(default = "default_motds")]
    pub motds: Vec<Vec<String>>,
    #[serde(default = "default_hover")]
    pub hover: Vec<String>,
    pub fake_max_offset: Option<usize>,
    pub hosts: HashMap<String, HostOverride>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: SelectionMode::Rotate,
            motds: default_motds(),
            hover: default_hover(),
            fake_max_offset: None,
            hosts: HashMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use sweep_pdk::serde_json::json;

    use super::*;

    #[test]
    fn default_config_matches_expected_defaults() {
        let cfg = Config::default();
        assert_eq!(cfg.mode, SelectionMode::Rotate);
        assert_eq!(cfg.motds.len(), 2);
        assert_eq!(cfg.motds[0].len(), 2);
        assert_eq!(cfg.hover.len(), 3);
        assert_eq!(cfg.fake_max_offset, None);
        assert!(cfg.hosts.is_empty());
    }

    #[test]
    fn partial_config_supports_host_overrides_and_fake_max() {
        let cfg: Config = sweep_pdk::serde_json::from_value(json!({
            "mode": "random",
            "fake_max_offset": 1,
            "hosts": {
                "vip.example.com": {
                    "motds": [["&6VIP Realm", "&7Only VIPs"]],
                    "fake_max_offset": 10
                }
            }
        }))
        .expect("deserialize partial motd config");

        assert_eq!(cfg.mode, SelectionMode::Random);
        assert_eq!(cfg.fake_max_offset, Some(1));
        assert_eq!(cfg.motds.len(), 2);
        let vip = &cfg.hosts["vip.example.com"];
        assert_eq!(vip.fake_max_offset, Some(10));
        assert_eq!(vip.mode, None);
        assert_eq!(vip.hover, None);
    }
}
