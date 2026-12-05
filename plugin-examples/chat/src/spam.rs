//! Anti-spam tracking (cooldown between messages and repeat-message blocking).

use std::collections::HashMap;

use crate::config::SpamConfig;
use crate::format::replace_tokens;

#[derive(Clone, Debug)]
struct LastMessage {
    sent_at_ms: u64,
    normalized: String,
}

/// Tracks each online player's most recent chat timestamp and normalized message.
#[derive(Debug, Default)]
pub struct SpamTracker {
    by_uuid: HashMap<String, LastMessage>,
}

/// Outcome of an anti-spam check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpamCheck {
    Allow,
    Block(String),
}

impl SpamTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Removes state for a disconnected player.
    pub fn remove(&mut self, uuid: &str) {
        self.by_uuid.remove(uuid);
    }

    /// Checks whether `uuid` may send `message` at `now_ms`.
    pub fn check(&self, cfg: &SpamConfig, uuid: &str, message: &str, now_ms: u64) -> SpamCheck {
        if !cfg.enabled {
            return SpamCheck::Allow;
        }
        let Some(prev) = self.by_uuid.get(uuid) else {
            return SpamCheck::Allow;
        };

        if cfg.cooldown_ms > 0 && now_ms >= prev.sent_at_ms {
            let elapsed = now_ms - prev.sent_at_ms;
            if elapsed < cfg.cooldown_ms {
                let remaining_ms = cfg.cooldown_ms - elapsed;
                let seconds = format_seconds(remaining_ms);
                let msg = replace_tokens(&cfg.cooldown_message, &[("{seconds}", &seconds)]);
                return SpamCheck::Block(msg);
            }
        }

        if cfg.block_repeat && normalize_message(message) == prev.normalized {
            return SpamCheck::Block(cfg.repeat_message.clone());
        }

        SpamCheck::Allow
    }

    /// Records a message that was accepted and broadcast.
    pub fn record(&mut self, uuid: &str, message: &str, now_ms: u64) {
        self.by_uuid.insert(
            uuid.to_owned(),
            LastMessage {
                sent_at_ms: now_ms,
                normalized: normalize_message(message),
            },
        );
    }
}

fn normalize_message(message: &str) -> String {
    message.trim().to_lowercase()
}

fn format_seconds(remaining_ms: u64) -> String {
    let tenths = remaining_ms.div_ceil(100);
    if tenths.is_multiple_of(10) {
        (tenths / 10).to_string()
    } else {
        format!("{}.{}", tenths / 10, tenths % 10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cooldown_blocks_until_interval_elapses() {
        let mut tracker = SpamTracker::new();
        let cfg = SpamConfig {
            enabled: true,
            cooldown_ms: 1500,
            block_repeat: false,
            cooldown_message: "Wait {seconds}s".to_owned(),
            repeat_message: "Repeat".to_owned(),
        };

        assert_eq!(tracker.check(&cfg, "u1", "hi", 10_000), SpamCheck::Allow);
        tracker.record("u1", "hi", 10_000);

        assert_eq!(
            tracker.check(&cfg, "u1", "hey", 10_500),
            SpamCheck::Block("Wait 1s".to_owned())
        );
        assert_eq!(tracker.check(&cfg, "u1", "hey", 11_500), SpamCheck::Allow);
    }

    #[test]
    fn repeat_message_is_blocked_case_insensitively() {
        let mut tracker = SpamTracker::new();
        let cfg = SpamConfig {
            enabled: true,
            cooldown_ms: 500,
            block_repeat: true,
            cooldown_message: "Slow down".to_owned(),
            repeat_message: "No repeats!".to_owned(),
        };

        tracker.record("u1", "Hello World!", 1_000);
        assert_eq!(
            tracker.check(&cfg, "u1", "  hello world! ", 2_000),
            SpamCheck::Block("No repeats!".to_owned())
        );
        assert_eq!(
            tracker.check(&cfg, "u1", "Different message", 2_000),
            SpamCheck::Allow
        );
    }

    #[test]
    fn remove_clears_player_history() {
        let mut tracker = SpamTracker::new();
        let cfg = SpamConfig::default();
        tracker.record("u1", "hi", 1_000);
        tracker.remove("u1");
        assert_eq!(tracker.check(&cfg, "u1", "hi", 1_100), SpamCheck::Allow);
    }
}
