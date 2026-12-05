//! Pure MOTD selection, virtual-host resolution, and response rendering.

use sweep_pdk::{ProxyInfo, ServerListResponse};

use crate::config::{Config, HostOverride, SelectionMode};

const MAX_HOVER_LINES: usize = 20;

/// Stateful selector tracking rotation cursors and PRNG state across pings.
#[derive(Debug, Default)]
pub struct MotdSelector {
    rotate_index: usize,
    rng_state: u64,
}

impl MotdSelector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Selects an index in `0..len` according to `mode` using `seed_ms` for entropy.
    pub fn pick_index(&mut self, len: usize, mode: SelectionMode, seed_ms: u64) -> Option<usize> {
        if len == 0 {
            return None;
        }
        match mode {
            SelectionMode::Rotate => {
                let idx = self.rotate_index % len;
                self.rotate_index = self.rotate_index.wrapping_add(1);
                Some(idx)
            }
            SelectionMode::Random => {
                let mut x = self.rng_state ^ seed_ms ^ 0x9E37_79B9_7F4A_7C15;
                if x == 0 {
                    x = 0x517C_C1B7_2722_0A95;
                }
                // SplitMix64 step for well-distributed small-modulo picks without extra crates.
                x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut z = x;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                z ^= z >> 31;
                self.rng_state = x;
                Some((z as usize) % len)
            }
        }
    }
}

/// Finds a per-host override matching `host` case-insensitively.
pub fn find_host_override<'a>(cfg: &'a Config, host: &str) -> Option<&'a HostOverride> {
    if host.is_empty() {
        return None;
    }
    cfg.hosts.get(host).or_else(|| {
        cfg.hosts
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(host))
            .map(|(_, v)| v)
    })
}

/// Renders `{online}`, `{max}`, and `{host}` placeholders.
pub fn render_placeholders(template: &str, online: usize, max: usize, host: &str) -> String {
    let online_str = online.to_string();
    let max_str = max.to_string();
    template
        .replace("{online}", &online_str)
        .replace("{max}", &max_str)
        .replace("{host}", host)
}

/// Builds a [`ServerListResponse`] for an incoming `server_list` event.
pub fn build_server_list_response(
    cfg: &Config,
    selector: &mut MotdSelector,
    proxy: &ProxyInfo,
    host: &str,
    seed_ms: u64,
) -> ServerListResponse {
    let ov = find_host_override(cfg, host);
    let mode = ov.and_then(|o| o.mode).unwrap_or(cfg.mode);
    let motds = ov.and_then(|o| o.motds.as_deref()).unwrap_or(&cfg.motds);
    let hover = ov.and_then(|o| o.hover.as_deref()).unwrap_or(&cfg.hover);
    let fake_max_offset = ov.and_then(|o| o.fake_max_offset).or(cfg.fake_max_offset);

    let effective_max = fake_max_offset
        .map(|offset| proxy.online.saturating_add(offset))
        .unwrap_or(proxy.max);

    let mut response = ServerListResponse::new();

    if let Some(idx) = selector.pick_index(motds.len(), mode, seed_ms) {
        let joined = motds[idx]
            .iter()
            .take(2)
            .map(|line| render_placeholders(line, proxy.online, effective_max, host))
            .collect::<Vec<_>>()
            .join("\n");
        response = response.motd(joined);
    }

    if !hover.is_empty() {
        let lines: Vec<String> = hover
            .iter()
            .take(MAX_HOVER_LINES)
            .map(|line| render_placeholders(line, proxy.online, effective_max, host))
            .collect();
        response = response.players(lines);
    }

    if fake_max_offset.is_some() {
        response = response.max(effective_max);
    }

    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_proxy(online: usize, max: usize) -> ProxyInfo {
        ProxyInfo {
            online,
            max,
            version: "0.3.0".to_owned(),
        }
    }

    #[test]
    fn rotate_mode_cycles_sequentially_and_wraps() {
        let cfg = Config::default();
        let mut selector = MotdSelector::new();
        let proxy = sample_proxy(12, 100);

        let r0 = build_server_list_response(&cfg, &mut selector, &proxy, "play.example.com", 10);
        let r1 = build_server_list_response(&cfg, &mut selector, &proxy, "play.example.com", 20);
        let r2 = build_server_list_response(&cfg, &mut selector, &proxy, "play.example.com", 30);

        assert_eq!(
            r0.motd.as_deref(),
            Some("&b&lSWEEP NETWORK &8- &71.20.2 - 26.2\n&7Welcome! &f12&7/&f100 &7players online")
        );
        assert_eq!(
            r1.motd.as_deref(),
            Some("&b&lSWEEP NETWORK &8- &aSurvival &7& &eLobby\n&7Connect via &fplay.example.com")
        );
        assert_eq!(r2.motd, r0.motd);
        assert_eq!(r0.max, None);
        assert_eq!(
            r0.players.as_deref(),
            Some(
                [
                    "&b&lSweep Network".to_owned(),
                    "&7Online: &f12&7/&f100".to_owned(),
                    "&7Host: &fplay.example.com".to_owned(),
                ]
                .as_slice()
            )
        );
    }

    #[test]
    fn fake_max_offset_updates_max_and_placeholders() {
        let cfg = Config {
            fake_max_offset: Some(1),
            ..Config::default()
        };
        let mut selector = MotdSelector::new();
        let proxy = sample_proxy(41, 500);

        let resp = build_server_list_response(&cfg, &mut selector, &proxy, "mc.local", 100);
        assert_eq!(resp.max, Some(42));
        assert!(resp.motd.as_deref().unwrap().contains("41&7/&f42"));
        assert!(
            resp.players
                .as_ref()
                .unwrap()
                .contains(&"&7Online: &f41&7/&f42".to_owned())
        );
    }

    #[test]
    fn host_override_matches_case_insensitively_and_inherits_omitted_fields() {
        let mut cfg = Config::default();
        cfg.hosts.insert(
            "Events.Example.COM".to_owned(),
            HostOverride {
                mode: None,
                motds: Some(vec![vec![
                    "&e&lEVENT SERVER".to_owned(),
                    "&f{online}/{max} playing".to_owned(),
                ]]),
                hover: Some(vec![]),
                fake_max_offset: Some(3),
            },
        );

        let mut selector = MotdSelector::new();
        let proxy = sample_proxy(10, 200);
        let resp = build_server_list_response(&cfg, &mut selector, &proxy, "events.example.com", 5);

        assert_eq!(
            resp.motd.as_deref(),
            Some("&e&lEVENT SERVER\n&f10/13 playing")
        );
        assert_eq!(resp.max, Some(13));
        assert_eq!(resp.players, None);
    }

    #[test]
    fn random_mode_stays_within_bounds_and_handles_empty() {
        let mut selector = MotdSelector::new();
        assert_eq!(selector.pick_index(0, SelectionMode::Random, 123), None);
        for seed in 0..50 {
            let idx = selector
                .pick_index(3, SelectionMode::Random, seed * 997)
                .expect("non-empty motds");
            assert!(idx < 3);
        }
    }
}
