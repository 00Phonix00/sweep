//! Persistent chat mutes, expiry pruning, and `/mute` argument parsing.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::config::MutesConfig;
use crate::format::replace_tokens;

/// One active mute entry persisted under `"mutes"` in `plugins/chat.data.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MuteEntry {
    pub name: String,
    #[serde(default)]
    pub uuid: Option<String>,
    #[serde(default)]
    pub expires_at_ms: Option<u64>,
    pub reason: String,
    pub by: String,
    pub created_at_ms: u64,
}

impl MuteEntry {
    /// Returns `true` if this mute has expired as of `now_ms`.
    pub fn is_expired(&self, now_ms: u64) -> bool {
        self.expires_at_ms.is_some_and(|exp| now_ms >= exp)
    }

    /// Returns `true` if this mute applies to a player with `(uuid, name)`.
    pub fn matches_player(&self, uuid: &str, name: &str) -> bool {
        self.uuid
            .as_deref()
            .is_some_and(|u| u.eq_ignore_ascii_case(uuid))
            || self.name.eq_ignore_ascii_case(name)
    }

    /// Formats the rejection message sent to the muted player on chat.
    pub fn format_chat_block(&self, cfg: &MutesConfig, now_ms: u64) -> String {
        let duration = match self.expires_at_ms {
            Some(exp) if exp > now_ms => format!(" for {}", format_duration_ms(exp - now_ms)),
            _ => String::new(),
        };
        replace_tokens(
            &cfg.muted_message,
            &[("{duration}", &duration), ("{reason}", &self.reason)],
        )
    }
}

/// Collection of active mutes keyed by canonical identifier (UUID when known, else lowercased name).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MuteStore {
    pub entries: BTreeMap<String, MuteEntry>,
}

impl MuteStore {
    /// Drops all expired mutes as of `now_ms`. Returns `true` if any were removed.
    pub fn prune_expired(&mut self, now_ms: u64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|_, entry| !entry.is_expired(now_ms));
        self.entries.len() != before
    }

    /// Finds an active (non-expired) mute for `(uuid, name)`.
    pub fn find_active(&self, uuid: &str, name: &str, now_ms: u64) -> Option<&MuteEntry> {
        self.entries
            .values()
            .find(|entry| !entry.is_expired(now_ms) && entry.matches_player(uuid, name))
    }

    /// Inserts or replaces a mute entry, removing any older entry targeting the same player.
    pub fn upsert(&mut self, key: String, entry: MuteEntry) {
        self.entries.retain(|_, existing| {
            let same_name = existing.name.eq_ignore_ascii_case(&entry.name);
            let same_uuid = existing
                .uuid
                .as_deref()
                .zip(entry.uuid.as_deref())
                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
            !(same_name || same_uuid)
        });
        self.entries.insert(key, entry);
    }

    /// Removes any mute matching `target` (player name or UUID, case-insensitive).
    pub fn remove_target(&mut self, target: &str) -> Option<MuteEntry> {
        let found_key = self
            .entries
            .iter()
            .find(|(k, entry)| {
                k.eq_ignore_ascii_case(target)
                    || entry.name.eq_ignore_ascii_case(target)
                    || entry
                        .uuid
                        .as_deref()
                        .is_some_and(|u| u.eq_ignore_ascii_case(target))
            })
            .map(|(k, _)| k.clone())?;
        self.entries.remove(&found_key)
    }
}

/// Parsed `/mute <player> [minutes] [reason]` arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedMuteArgs {
    pub target: String,
    pub minutes: Option<u64>,
    pub reason: Option<String>,
}

/// Parses `/mute <player> [minutes] [reason]`.
///
/// If the second argument parses as an integer, it is treated as `minutes` (must be >= 1);
/// otherwise all remaining arguments form a permanent mute `reason`.
pub fn parse_mute_args(args: &[String]) -> Result<ParsedMuteArgs, &'static str> {
    if args.is_empty() {
        return Err("&eUsage: &f/mute <player> [minutes] [reason]");
    }
    let target = args[0].clone();
    if args.len() == 1 {
        return Ok(ParsedMuteArgs {
            target,
            minutes: None,
            reason: None,
        });
    }

    if let Ok(mins) = args[1].parse::<u64>() {
        if mins == 0 {
            return Err("&cMute duration must be at least 1 minute.");
        }
        let reason_str = args[2..].join(" ");
        let reason = (!reason_str.trim().is_empty()).then_some(reason_str);
        Ok(ParsedMuteArgs {
            target,
            minutes: Some(mins),
            reason,
        })
    } else {
        let reason_str = args[1..].join(" ");
        let reason = (!reason_str.trim().is_empty()).then_some(reason_str);
        Ok(ParsedMuteArgs {
            target,
            minutes: None,
            reason,
        })
    }
}

/// Formats a positive millisecond duration concisely (`5m 10s`, `45s`, `1h 2m`).
pub fn format_duration_ms(ms: u64) -> String {
    let total_secs = ms.div_ceil(1000);
    let days = total_secs / 86_400;
    let hours = (total_secs % 86_400) / 3_600;
    let mins = (total_secs % 3_600) / 60;
    let secs = total_secs % 60;

    let mut parts = Vec::new();
    if days > 0 {
        parts.push(format!("{days}d"));
    }
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if mins > 0 {
        parts.push(format!("{mins}m"));
    }
    if secs > 0 || parts.is_empty() {
        parts.push(format!("{secs}s"));
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_mute(name: &str, uuid: Option<&str>, expires_at_ms: Option<u64>) -> MuteEntry {
        MuteEntry {
            name: name.to_owned(),
            uuid: uuid.map(str::to_owned),
            expires_at_ms,
            reason: "Spamming".to_owned(),
            by: "Admin".to_owned(),
            created_at_ms: 1_000,
        }
    }

    #[test]
    fn mute_expiry_and_pruning() {
        let mut store = MuteStore::default();
        store.upsert(
            "u1".to_owned(),
            sample_mute("Steve", Some("u1"), Some(61_000)),
        );
        store.upsert("alex".to_owned(), sample_mute("Alex", None, None));

        assert!(store.find_active("u1", "Steve", 30_000).is_some());
        assert!(store.find_active("u1", "Steve", 61_000).is_none());
        assert!(store.find_active("other-uuid", "alex", 999_999).is_some());

        assert!(store.prune_expired(61_000));
        assert!(!store.prune_expired(61_000));
        assert_eq!(store.entries.len(), 1);
        assert!(store.entries.contains_key("alex"));
    }

    #[test]
    fn upsert_replaces_existing_mute_by_name_or_uuid() {
        let mut store = MuteStore::default();
        store.upsert("steve".to_owned(), sample_mute("Steve", None, Some(10_000)));
        store.upsert(
            "uuid-steve".to_owned(),
            sample_mute("Steve", Some("uuid-steve"), Some(90_000)),
        );
        assert_eq!(store.entries.len(), 1);
        assert_eq!(store.entries["uuid-steve"].expires_at_ms, Some(90_000));
    }

    #[test]
    fn mute_message_formats_duration_and_permanent() {
        let cfg = MutesConfig::default();
        let timed = sample_mute("Steve", Some("u1"), Some(125_000));
        assert_eq!(
            timed.format_chat_block(&cfg, 5_000),
            "&cYou are muted for 2m&c: &fSpamming"
        );

        let perm = sample_mute("Alex", None, None);
        assert_eq!(
            perm.format_chat_block(&cfg, 5_000),
            "&cYou are muted&c: &fSpamming"
        );
    }

    #[test]
    fn parse_mute_args_handles_timed_and_permanent_mutes() {
        assert_eq!(
            parse_mute_args(&["Steve".into()]).unwrap(),
            ParsedMuteArgs {
                target: "Steve".into(),
                minutes: None,
                reason: None,
            }
        );
        assert_eq!(
            parse_mute_args(&[
                "Steve".into(),
                "15".into(),
                "spamming".into(),
                "chat".into()
            ])
            .unwrap(),
            ParsedMuteArgs {
                target: "Steve".into(),
                minutes: Some(15),
                reason: Some("spamming chat".into()),
            }
        );
        assert_eq!(
            parse_mute_args(&["Steve".into(), "toxic".into(), "behavior".into()]).unwrap(),
            ParsedMuteArgs {
                target: "Steve".into(),
                minutes: None,
                reason: Some("toxic behavior".into()),
            }
        );
        assert!(parse_mute_args(&["Steve".into(), "0".into()]).is_err());
        assert!(parse_mute_args(&[]).is_err());
    }
}
