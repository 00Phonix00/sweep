//! Server groups and load balancing: a group name (e.g. "lobbies") stands for
//! several backend servers, and Sweep picks or orders them for each player.
//!
//! Integration points:
//! - Call [`validate`] from `Config::validate` (`src/config.rs`) and accept
//!   [`is_group`] names alongside concrete servers in `try` and `forced_hosts`.
//! - Call [`expand`] when resolving a player's `try` / `forced_hosts` candidate
//!   list before connecting to backends.
//! - Call [`pick`] for `/server <name>` and `send <player> <name>`.
//! - Use [`is_group`] and [`members`] for tab-completion or status listing.

use std::collections::{BTreeMap, HashSet};

use anyhow::{Result, bail};
use serde::Deserialize;

/// How a server is picked from a group.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Strategy {
    /// The online server with the fewest players through Sweep (ties: config order).
    #[default]
    LeastPlayers,
    /// A random online server.
    Random,
    /// The first online server in the list (fill in order).
    First,
}

/// `[groups]` in sweep.toml: `name = ["server1", "server2"]`, plus `strategy`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct GroupsConfig {
    pub strategy: Strategy,
    #[serde(flatten)]
    pub groups: BTreeMap<String, Vec<String>>,
}

/// Live backend state queried when ordering servers in a group.
///
/// The proxy implements this over its session counts and backend health status
/// so load balancing stays decoupled from proxy internals.
pub trait Load {
    /// Number of players currently connected to `server` through Sweep.
    fn players(&self, server: &str) -> usize;

    /// Whether `server` is reachable. `None` means it has not been pinged yet,
    /// which is treated as online so unprobed backends stay eligible.
    fn is_online(&self, server: &str) -> Option<bool>;
}

/// Validates `[groups]` against the configured `[servers]` map.
///
/// Call from `Config::validate`. Rejects group names that collide with a
/// server name, empty groups, and group members that do not exist in `servers`.
pub fn validate(groups: &GroupsConfig, servers: &BTreeMap<String, String>) -> Result<()> {
    for (group, group_members) in &groups.groups {
        if servers.contains_key(group) {
            bail!("group '{group}' clashes with a server of the same name");
        }
        if group_members.is_empty() {
            bail!("group '{group}' must list at least one server");
        }
        for member in group_members {
            if !servers.contains_key(member) {
                bail!("group '{group}' lists unknown server '{member}'");
            }
        }
    }
    Ok(())
}

/// Returns `true` if `name` is a configured server group.
pub fn is_group(groups: &GroupsConfig, name: &str) -> bool {
    groups.groups.contains_key(name)
}

/// Returns the configured member servers for `name` if it is a group.
pub fn members<'a>(groups: &'a GroupsConfig, name: &str) -> Option<&'a [String]> {
    groups.groups.get(name).map(Vec::as_slice)
}

/// Expands a candidate list of mixed server and group names into an ordered
/// list of concrete server names to try, removing duplicates while keeping
/// the first occurrence.
///
/// Call when resolving `try` and `forced_hosts` lists. Each group is replaced
/// by its members ordered by `groups.strategy`:
/// - `LeastPlayers`: online (or unknown) first, then fewest players, ties in config order.
/// - `Random`: online (or unknown) shuffled via `rng(n) -> 0..n` first, offline after.
/// - `First`: config order with online (or unknown) first.
pub fn expand(
    groups: &GroupsConfig,
    names: &[String],
    ctx: &dyn Load,
    rng: &mut impl FnMut(usize) -> usize,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for name in names {
        if let Some(group_members) = members(groups, name) {
            for server in order_group(group_members, groups.strategy, ctx, rng) {
                if seen.insert(server.clone()) {
                    out.push(server);
                }
            }
        } else if seen.insert(name.clone()) {
            out.push(name.clone());
        }
    }
    out
}

/// Picks the first concrete server for `name` (used by `/server <name>` and `send`).
///
/// Equivalent to the first element of `expand(groups, &[name.to_string()], ctx, rng)`.
/// Returns `Some(name)` when `name` is a concrete server, or `None` only for an
/// empty group.
pub fn pick(
    groups: &GroupsConfig,
    name: &str,
    ctx: &dyn Load,
    rng: &mut impl FnMut(usize) -> usize,
) -> Option<String> {
    expand(groups, &[name.to_string()], ctx, rng)
        .into_iter()
        .next()
}

fn is_online(ctx: &dyn Load, server: &str) -> bool {
    // Unknown status (`None`, not pinged yet) counts as online so fresh backends can take traffic.
    ctx.is_online(server).unwrap_or(true)
}

fn order_group(
    group_members: &[String],
    strategy: Strategy,
    ctx: &dyn Load,
    rng: &mut impl FnMut(usize) -> usize,
) -> Vec<String> {
    match strategy {
        Strategy::LeastPlayers => {
            let mut ordered = group_members.to_vec();
            ordered.sort_by_key(|s| (!is_online(ctx, s), ctx.players(s)));
            ordered
        }
        Strategy::First => {
            let mut ordered = group_members.to_vec();
            ordered.sort_by_key(|s| !is_online(ctx, s));
            ordered
        }
        Strategy::Random => {
            let (mut online, offline): (Vec<String>, Vec<String>) = group_members
                .iter()
                .cloned()
                .partition(|s| is_online(ctx, s));
            shuffle(&mut online, rng);
            online.extend(offline);
            online
        }
    }
}

fn shuffle<T>(items: &mut [T], rng: &mut impl FnMut(usize) -> usize) {
    for i in (1..items.len()).rev() {
        let j = rng(i + 1) % (i + 1);
        items.swap(i, j);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct MockLoad {
        players: HashMap<String, usize>,
        online: HashMap<String, bool>,
    }

    impl MockLoad {
        fn set(&mut self, server: &str, players: usize, online: Option<bool>) {
            self.players.insert(server.into(), players);
            if let Some(status) = online {
                self.online.insert(server.into(), status);
            } else {
                self.online.remove(server);
            }
        }
    }

    impl Load for MockLoad {
        fn players(&self, server: &str) -> usize {
            self.players.get(server).copied().unwrap_or(0)
        }

        fn is_online(&self, server: &str) -> Option<bool> {
            self.online.get(server).copied()
        }
    }

    fn servers(names: &[&str]) -> BTreeMap<String, String> {
        names
            .iter()
            .enumerate()
            .map(|(i, n)| ((*n).to_string(), format!("127.0.0.1:{}", 25566 + i)))
            .collect()
    }

    fn groups_with(strategy: Strategy, entries: &[(&str, &[&str])]) -> GroupsConfig {
        let groups = entries
            .iter()
            .map(|(k, v)| {
                (
                    (*k).to_string(),
                    v.iter().map(|s| (*s).to_string()).collect(),
                )
            })
            .collect();
        GroupsConfig { strategy, groups }
    }

    #[test]
    fn toml_parses_strategy_and_groups() {
        let cfg: GroupsConfig = toml::from_str(
            r#"
            strategy = "random"
            lobbies = ["lobby1", "lobby2"]
            "#,
        )
        .unwrap();
        assert_eq!(cfg.strategy, Strategy::Random);
        assert!(is_group(&cfg, "lobbies"));
        assert!(!is_group(&cfg, "strategy"));
        assert!(!is_group(&cfg, "lobby1"));
        assert_eq!(
            members(&cfg, "lobbies"),
            Some(&["lobby1".to_string(), "lobby2".to_string()][..])
        );
        assert_eq!(members(&cfg, "missing"), None);
        validate(&cfg, &servers(&["lobby1", "lobby2"])).unwrap();
    }

    #[test]
    fn least_players_orders_online_by_count_with_config_tiebreak_and_offline_last() {
        let cfg = groups_with(
            Strategy::LeastPlayers,
            &[("lobbies", &["l1", "l2", "l3", "l4", "l5"])],
        );
        let mut load = MockLoad::default();
        load.set("l1", 10, Some(true));
        load.set("l2", 0, Some(false)); // offline even with 0 players -> after online
        load.set("l3", 5, Some(true));
        load.set("l4", 5, None); // unknown status treated online, ties with l3 -> after l3
        load.set("l5", 2, Some(false));

        let mut rng = |_| 0;
        let out = expand(&cfg, &["lobbies".into()], &load, &mut rng);
        assert_eq!(out, ["l3", "l4", "l1", "l2", "l5"]);
        assert_eq!(pick(&cfg, "lobbies", &load, &mut rng), Some("l3".into()));
    }

    #[test]
    fn first_keeps_config_order_with_online_and_unknown_first() {
        let cfg = groups_with(Strategy::First, &[("lobbies", &["l1", "l2", "l3", "l4"])]);
        let mut load = MockLoad::default();
        load.set("l1", 0, Some(false));
        load.set("l2", 20, None); // unknown treated online
        load.set("l3", 5, Some(true));
        load.set("l4", 1, Some(false));

        let mut rng = |_| 0;
        let out = expand(&cfg, &["lobbies".into()], &load, &mut rng);
        assert_eq!(out, ["l2", "l3", "l1", "l4"]);
        assert_eq!(pick(&cfg, "lobbies", &load, &mut rng), Some("l2".into()));
    }

    #[test]
    fn random_shuffles_online_and_puts_offline_last() {
        let cfg = groups_with(Strategy::Random, &[("lobbies", &["l1", "l2", "l3", "l4"])]);
        let mut load = MockLoad::default();
        load.set("l1", 0, Some(true));
        load.set("l2", 0, Some(false));
        load.set("l3", 0, None); // unknown treated online
        load.set("l4", 0, Some(true));

        // Online list before shuffle: ["l1", "l3", "l4"].
        // Fisher-Yates i=2 -> j=0 swaps ("l4", "l3", "l1"), i=1 -> j=0 swaps ("l3", "l4", "l1").
        let mut seq = [0usize, 0].into_iter();
        let mut rng = |n| {
            let v = seq.next().unwrap();
            assert!(v < n);
            v
        };
        let out = expand(&cfg, &["lobbies".into()], &load, &mut rng);
        assert_eq!(out, ["l3", "l4", "l1", "l2"]);

        let mut pick_seq = [1usize, 1].into_iter();
        let mut pick_rng = |_| pick_seq.next().unwrap_or(0);
        // i=2 -> j=1 swaps l3 and l4 -> ["l1", "l4", "l3"]; i=1 -> j=1 no-op -> first is "l1".
        assert_eq!(
            pick(&cfg, "lobbies", &load, &mut pick_rng),
            Some("l1".into())
        );
    }

    #[test]
    fn expand_mixes_groups_and_servers_with_dedupe() {
        let cfg = groups_with(
            Strategy::First,
            &[("lobbies", &["l1", "l2"]), ("backup", &["l2", "l3"])],
        );
        let mut load = MockLoad::default();
        load.set("l1", 0, Some(true));
        load.set("l2", 0, Some(true));
        load.set("l3", 0, Some(true));
        load.set("limbo", 0, Some(true));

        let mut rng = |_| 0;
        let out = expand(
            &cfg,
            &[
                "l2".into(),
                "lobbies".into(),
                "backup".into(),
                "limbo".into(),
                "l1".into(),
            ],
            &load,
            &mut rng,
        );
        assert_eq!(out, ["l2", "l1", "l3", "limbo"]);
        assert_eq!(pick(&cfg, "limbo", &load, &mut rng), Some("limbo".into()));
    }

    #[test]
    fn validate_rejects_clash_unknown_member_and_empty() {
        let srv = servers(&["lobby1", "lobby2"]);

        let clash = groups_with(Strategy::LeastPlayers, &[("lobby1", &["lobby2"])]);
        assert!(validate(&clash, &srv).is_err());

        let unknown = groups_with(Strategy::LeastPlayers, &[("lobbies", &["lobby1", "nope"])]);
        assert!(validate(&unknown, &srv).is_err());

        let empty = groups_with(Strategy::LeastPlayers, &[("lobbies", &[])]);
        assert!(validate(&empty, &srv).is_err());

        let valid = groups_with(
            Strategy::LeastPlayers,
            &[("lobbies", &["lobby1", "lobby2"])],
        );
        assert!(validate(&valid, &srv).is_ok());
    }
}
