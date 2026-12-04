//! Bounded cache entry types, TTL checks, and FIFO/LRU eviction policy.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::provider::LookupResult;

const MS_PER_HOUR: u64 = 3_600_000;

/// Cached provider result persisted per IP under `cache:<ip>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedEntry {
    pub is_vpn: bool,
    pub is_hosting: bool,
    pub country: Option<String>,
    pub kind_label: Option<String>,
    pub checked_at_ms: u64,
}

impl CachedEntry {
    /// Converts a [`LookupResult`] into a timestamped cache entry.
    pub fn from_lookup(result: &LookupResult, checked_at_ms: u64) -> Self {
        Self {
            is_vpn: result.is_vpn,
            is_hosting: result.is_hosting,
            country: result.country.clone(),
            kind_label: result.kind_label.clone(),
            checked_at_ms,
        }
    }

    /// Converts this cached entry back to a [`LookupResult`].
    pub fn to_lookup(&self) -> LookupResult {
        LookupResult {
            is_vpn: self.is_vpn,
            is_hosting: self.is_hosting,
            country: self.country.clone(),
            kind_label: self.kind_label.clone(),
        }
    }

    /// Returns `true` if the entry is still valid at `now_ms` given `cache_hours`.
    pub fn is_fresh(&self, now_ms: u64, cache_hours: u64) -> bool {
        if cache_hours == 0 {
            return false;
        }
        let ttl_ms = cache_hours.saturating_mul(MS_PER_HOUR);
        now_ms.saturating_sub(self.checked_at_ms) < ttl_ms
    }
}

/// Ordered index of cached IPs (oldest at front, newest at back).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheIndex {
    pub order: VecDeque<String>,
}

impl CacheIndex {
    /// Number of IPs tracked in the cache index.
    pub fn len(&self) -> usize {
        self.order.len()
    }

    /// Returns `true` if `ip` is currently tracked in the index.
    pub fn contains(&self, ip: &str) -> bool {
        self.order.iter().any(|entry| entry == ip)
    }

    /// Records `ip` as freshly cached and returns any evicted oldest IPs.
    pub fn record_insert(&mut self, ip: &str, max_entries: usize) -> Vec<String> {
        let mut evicted = Vec::new();
        if max_entries == 0 {
            while let Some(old) = self.order.pop_front() {
                evicted.push(old);
            }
            return evicted;
        }

        if self.contains(ip) {
            self.order.retain(|entry| entry != ip);
        }

        while self.order.len() >= max_entries {
            if let Some(oldest) = self.order.pop_front() {
                evicted.push(oldest);
            }
        }

        self.order.push_back(ip.to_owned());
        evicted
    }

    /// Removes `ip` from the index, returning `true` if it was present.
    pub fn remove(&mut self, ip: &str) -> bool {
        let before = self.order.len();
        self.order.retain(|entry| entry != ip);
        self.order.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttl_checks_respect_cache_hours() {
        let entry = CachedEntry::from_lookup(
            &LookupResult {
                is_vpn: true,
                is_hosting: false,
                country: Some("US".to_owned()),
                kind_label: Some("VPN".to_owned()),
            },
            1_000_000,
        );

        assert!(!entry.is_fresh(1_000_000, 0));
        assert!(entry.is_fresh(1_000_000, 24));
        assert!(entry.is_fresh(1_000_000 + 24 * MS_PER_HOUR - 1, 24));
        assert!(!entry.is_fresh(1_000_000 + 24 * MS_PER_HOUR, 24));
    }

    #[test]
    fn eviction_policy_evicts_oldest_and_moves_updates_to_back() {
        let mut index = CacheIndex::default();

        assert!(index.record_insert("1.1.1.1", 3).is_empty());
        assert!(index.record_insert("2.2.2.2", 3).is_empty());
        assert!(index.record_insert("3.3.3.3", 3).is_empty());
        assert_eq!(index.len(), 3);

        // Refreshing an existing IP moves it to the back without evicting.
        assert!(index.record_insert("1.1.1.1", 3).is_empty());
        assert_eq!(
            index.order.iter().cloned().collect::<Vec<_>>(),
            vec!["2.2.2.2", "3.3.3.3", "1.1.1.1"]
        );

        // Inserting a 4th IP evicts the oldest ("2.2.2.2").
        assert_eq!(index.record_insert("4.4.4.4", 3), vec!["2.2.2.2"]);
        assert_eq!(
            index.order.iter().cloned().collect::<Vec<_>>(),
            vec!["3.3.3.3", "1.1.1.1", "4.4.4.4"]
        );

        // Shrinking max_entries evicts excess oldest entries.
        assert_eq!(
            index.record_insert("5.5.5.5", 2),
            vec!["3.3.3.3", "1.1.1.1"]
        );
        assert_eq!(
            index.order.iter().cloned().collect::<Vec<_>>(),
            vec!["4.4.4.4", "5.5.5.5"]
        );

        // max_entries == 0 clears everything.
        assert_eq!(
            index.record_insert("6.6.6.6", 0),
            vec!["4.4.4.4", "5.5.5.5"]
        );
        assert_eq!(index.len(), 0);
    }
}
