//! Integrated proxy-level `/vanish` support.
//!
//! A vanished player is hidden from every other player who lacks `sweep.vanish.see`,
//! across all backend servers, while backend servers continue to see them normally.
//!
//! Architecture:
//! - [`VanishConfig`]: `[vanish]` section of `sweep.toml`.
//! - [`VanishStore`]: proxy-wide state (persisted vanished UUIDs in `vanish.json` +
//!   lock-free atomic count of currently online vanished players so packet filtering has
//!   zero cost when nobody is vanished).
//! - [`VanishView`]: per-viewer-session state (cached `sweep.vanish.see` permission check,
//!   hidden tab entries, hidden entity IDs with tracked position/rotation/metadata/equipment
//!   for seamless replay on unvanish).

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use serde::Deserialize;
use uuid::Uuid;

use crate::auth::Property;
use crate::npc::angle_byte;
use crate::packets::Layout;
use crate::protocol::{Packet, Reader, Writer};
use crate::tab;
use crate::versions::{Ids, p};
use crate::world::skip_component;

/// Permission required to toggle your own vanish state (`/vanish`, `/v`).
pub const PERM_COMMAND: &str = "sweep.command.vanish";
/// Permission required to toggle another player's vanish state (`/vanish <player>`).
pub const PERM_COMMAND_OTHERS: &str = "sweep.command.vanish.others";
/// Permission that lets a viewer see vanished players normally.
pub const PERM_SEE: &str = "sweep.vanish.see";
/// Default permission that automatically vanishes a player upon joining.
pub const DEFAULT_AUTO_PERM: &str = "sweep.vanish.auto";
/// Default action bar reminder shown every 2 seconds while vanished.
pub const DEFAULT_ACTIONBAR: &str = "&7You are vanished";
/// Default JSON persistence file relative to `sweep.toml`.
pub const DEFAULT_STORAGE_FILE: &str = "vanish.json";

/// How long a viewer's `sweep.vanish.see` permission check is cached.
pub const SEE_CACHE_TTL: Duration = Duration::from_secs(5);
/// Interval between action bar reminders for vanished players.
pub const ACTIONBAR_INTERVAL: Duration = Duration::from_secs(2);

/// Returns the `minecraft:player` entity type registry ID for `protocol` (`764..=777`).
pub fn player_entity_type(protocol: i32) -> Option<i32> {
    if let Some(d) = crate::npc::entity_data(protocol) {
        return Some(d.player_type);
    }
    match protocol {
        p::V26_2 => Some(156),
        p::V26_3 => Some(159),
        _ => None,
    }
}

const MAX_26_3_STEPS: usize = 64;

const MAX_HIDDEN_ENTITIES: usize = 256;
const MAX_KNOWN_PLAYERS: usize = 256;
const MAX_HIDDEN_TAB: usize = 256;
const MAX_CACHED_PKT_BYTES: usize = 16 * 1024;
const MAX_ARRAY_LEN: i32 = 65_536;

const ACT_ADD_PLAYER: u8 = 0x01;
const ACT_INIT_CHAT: u8 = 0x02;
const ACT_GAME_MODE: u8 = 0x04;
const ACT_LISTED: u8 = 0x08;
const ACT_LATENCY: u8 = 0x10;
const ACT_DISPLAY_NAME: u8 = 0x20;
const ACT_LIST_ORDER: u8 = 0x40;
const ACT_SHOW_HAT: u8 = 0x80;

/// `[vanish]` configuration section in `sweep.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VanishConfig {
    /// Master switch for `/vanish`. When `false`, the command is disabled and no filtering runs.
    pub enabled: bool,
    /// Optional permission that automatically vanishes players on join (empty disables).
    pub auto_vanish_permission: String,
    /// Action bar reminder sent every 2 seconds while vanished (empty disables).
    pub actionbar: String,
    /// Path (relative to `sweep.toml`) of the JSON file storing vanished UUIDs (empty disables disk persistence).
    pub storage_file: String,
}

impl Default for VanishConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_vanish_permission: DEFAULT_AUTO_PERM.to_string(),
            actionbar: DEFAULT_ACTIONBAR.to_string(),
            storage_file: DEFAULT_STORAGE_FILE.to_string(),
        }
    }
}

/// Snapshot of a player's profile/state carried in vanish toggle notifications.
#[derive(Debug, Clone)]
pub struct VanishPlayerProfile {
    pub name: String,
    pub properties: Arc<Vec<Property>>,
    pub latency: i32,
    pub server: String,
    pub pos: Option<(f64, f64, f64, f32, f32)>,
}

/// Proxy-wide vanished player registry with atomic persistence and lock-free zero-cost fast path.
pub struct VanishStore {
    /// Persisted vanished UUIDs (online + offline).
    persisted: RwLock<HashSet<Uuid>>,
    /// Currently online vanished players: UUID -> username.
    online: RwLock<HashMap<Uuid, String>>,
    /// Global atomic count of currently online vanished players.
    /// Checked first on every hot path so filtering costs a single atomic load when 0.
    online_count: AtomicUsize,
    /// Path to `vanish.json` (None disables disk persistence).
    storage_path: Option<PathBuf>,
    tmp_seq: AtomicU64,
}

impl VanishStore {
    /// Opens the vanish store, loading any previously persisted UUIDs from `storage_path`.
    pub fn open(storage_path: Option<PathBuf>) -> Self {
        let persisted = storage_path
            .as_deref()
            .map(load_persisted)
            .unwrap_or_default();
        Self {
            persisted: RwLock::new(persisted),
            online: RwLock::new(HashMap::new()),
            online_count: AtomicUsize::new(0),
            storage_path,
            tmp_seq: AtomicU64::new(0),
        }
    }

    /// Lock-free check: `true` if at least one currently online player is vanished.
    #[inline]
    pub fn has_online_vanished(&self) -> bool {
        self.online_count.load(Ordering::Relaxed) > 0
    }

    /// Number of currently online vanished players.
    #[inline]
    pub fn online_count(&self) -> usize {
        self.online_count.load(Ordering::Relaxed)
    }

    /// Whether `uuid` is currently vanished (online or persisted offline).
    pub fn is_vanished(&self, uuid: Uuid) -> bool {
        if self.online_count.load(Ordering::Relaxed) > 0
            && self
                .online
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&uuid)
        {
            return true;
        }
        self.persisted
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&uuid)
    }

    /// Fast hot-path check: `true` iff `uuid` is currently online and vanished.
    #[inline]
    pub fn is_online_vanished(&self, uuid: Uuid) -> bool {
        if self.online_count.load(Ordering::Relaxed) == 0 {
            return false;
        }
        self.online
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&uuid)
    }

    /// Fast check: `true` iff any online vanished player has `name` (case-insensitive).
    #[inline]
    pub fn is_online_vanished_name(&self, name: &str) -> bool {
        if self.online_count.load(Ordering::Relaxed) == 0 {
            return false;
        }
        self.online
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|n| n.eq_ignore_ascii_case(name))
    }

    /// Called when a player finishes login. Marks them online-vanished if they were persisted
    /// as vanished or matched `auto_vanish`. Returns `true` if they join vanished.
    pub fn on_player_join(&self, uuid: Uuid, name: &str, auto_vanish: bool) -> bool {
        let should_vanish = auto_vanish
            || self
                .persisted
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&uuid);
        if should_vanish {
            let mut online = self.online.write().unwrap_or_else(|e| e.into_inner());
            online.insert(uuid, name.to_string());
            self.online_count.store(online.len(), Ordering::Release);
            true
        } else {
            false
        }
    }

    /// Called when a player disconnects. Returns `true` if they were online-vanished.
    pub fn on_player_leave(&self, uuid: Uuid) -> bool {
        if self.online_count.load(Ordering::Relaxed) == 0 {
            return false;
        }
        let mut online = self.online.write().unwrap_or_else(|e| e.into_inner());
        let removed = online.remove(&uuid).is_some();
        self.online_count.store(online.len(), Ordering::Release);
        removed
    }

    /// Sets vanish state for `uuid`, updating disk persistence atomically and online state
    /// when `online_name` is `Some`. Returns `true` if the player's effective vanish state changed.
    pub fn set_vanished(&self, uuid: Uuid, online_name: Option<&str>, vanished: bool) -> bool {
        let was_vanished = self.is_vanished(uuid);
        let persisted_changed = {
            let mut persisted = self.persisted.write().unwrap_or_else(|e| e.into_inner());
            let changed = if vanished {
                persisted.insert(uuid)
            } else {
                persisted.remove(&uuid)
            };
            if changed {
                self.save_persisted_locked(&persisted);
            }
            changed
        };
        let online_changed = if let Some(name) = online_name {
            let mut online = self.online.write().unwrap_or_else(|e| e.into_inner());
            let changed = if vanished {
                online.insert(uuid, name.to_string()).is_none()
            } else {
                online.remove(&uuid).is_some()
            };
            self.online_count.store(online.len(), Ordering::Release);
            changed
        } else {
            false
        };
        was_vanished != vanished || persisted_changed || online_changed
    }

    /// Returns all currently online vanished `(uuid, name)` pairs, sorted by name.
    pub fn online_list(&self) -> Vec<(Uuid, String)> {
        if self.online_count.load(Ordering::Relaxed) == 0 {
            return Vec::new();
        }
        let mut list: Vec<(Uuid, String)> = self
            .online
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(&u, n)| (u, n.clone()))
            .collect();
        list.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        list
    }

    /// Returns all persisted vanished UUIDs (sorted).
    pub fn persisted_uuids(&self) -> Vec<Uuid> {
        let mut list: Vec<Uuid> = self
            .persisted
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .copied()
            .collect();
        list.sort();
        list
    }

    fn save_persisted_locked(&self, set: &HashSet<Uuid>) {
        let Some(path) = &self.storage_path else {
            return;
        };
        let mut uuids: Vec<String> = set.iter().map(Uuid::to_string).collect();
        uuids.sort();
        let Ok(bytes) = serde_json::to_vec_pretty(&uuids) else {
            return;
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            tracing::warn!(
                "failed to create vanish storage dir {}: {e:#}",
                parent.display()
            );
            return;
        }
        let seq = self.tmp_seq.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("vanish.json");
        let tmp_path =
            path.with_file_name(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
        if let Err(e) =
            std::fs::write(&tmp_path, &bytes).and_then(|()| std::fs::rename(&tmp_path, path))
        {
            let _ = std::fs::remove_file(&tmp_path);
            tracing::warn!("failed to write vanish store {}: {e:#}", path.display());
        }
    }
}

fn load_persisted(path: &Path) -> HashSet<Uuid> {
    let text = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return HashSet::new(),
        Err(e) => {
            tracing::warn!("failed to read vanish store {}: {e:#}", path.display());
            return HashSet::new();
        }
    };
    let parsed: Vec<String> = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("invalid vanish store {}: {e:#}", path.display());
            return HashSet::new();
        }
    };
    let mut out = HashSet::with_capacity(parsed.len());
    for raw in parsed {
        match Uuid::parse_str(raw.trim()) {
            Ok(u) => {
                out.insert(u);
            }
            Err(_) => {
                tracing::warn!("ignoring invalid UUID '{raw}' in {}", path.display());
            }
        }
    }
    out
}

/// What to do with a clientbound play packet after vanish filtering.
#[derive(Debug)]
pub enum VanishFilter {
    Pass,
    Drop,
    Replace(Packet),
}

/// Packets to replay when a vanished player becomes visible again.
#[derive(Debug, Default)]
pub struct UnvanishReplay {
    /// `player_info_update` packet re-adding the player to tab (must be sent before `entity_packets`).
    pub tab_packet: Option<Packet>,
    /// `spawn_entity` + `head_rotation` + cached metadata + cached equipment.
    pub entity_packets: Vec<Packet>,
}

#[derive(Debug, Clone, Copy)]
struct SeeCache {
    can_see: bool,
    checked_at: Instant,
    perm_epoch: u64,
    server_hash: u64,
}

fn hash_str(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// Tracked player entity spawn details (in client entity-ID space).
#[derive(Debug, Clone)]
pub struct TrackedEntity {
    pub entity_id: i32,
    pub uuid: Uuid,
    pub entity_type: i32,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub pitch_b: u8,
    pub yaw_b: u8,
    pub head_yaw_b: u8,
    pub data: i32,
}

#[derive(Debug, Clone)]
struct HiddenEntity {
    entity: TrackedEntity,
    first_metadata: Option<Vec<u8>>,
    last_metadata: Option<Vec<u8>>,
    first_equipment: Option<Vec<u8>>,
    last_equipment: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
struct HiddenTabEntry {
    uuid: Uuid,
    name: String,
    properties: Arc<Vec<Property>>,
    gamemode: i32,
    listed: bool,
    latency: i32,
    display_name: Option<Vec<u8>>,
    list_order: Option<i32>,
    show_hat: Option<bool>,
}

/// Per-viewer-session vanish filtering and replay state.
pub struct VanishView {
    self_uuid: Uuid,
    protocol: i32,
    ids: Ids,
    see_cache: Option<SeeCache>,
    known_players: HashMap<Uuid, TrackedEntity>,
    known_entity_to_uuid: HashMap<i32, Uuid>,
    hidden_entities: HashMap<i32, HiddenEntity>,
    hidden_uuid_to_entity: HashMap<Uuid, i32>,
    hidden_tab: HashMap<Uuid, HiddenTabEntry>,
}

impl VanishView {
    pub fn new(self_uuid: Uuid, protocol: i32, ids: Ids) -> Self {
        Self {
            self_uuid,
            protocol,
            ids,
            see_cache: None,
            known_players: HashMap::new(),
            known_entity_to_uuid: HashMap::new(),
            hidden_entities: HashMap::new(),
            hidden_uuid_to_entity: HashMap::new(),
            hidden_tab: HashMap::new(),
        }
    }

    /// Returns `true` if this viewer currently has any hidden entity or hidden tab entry.
    #[inline]
    pub fn has_hidden(&self) -> bool {
        !self.hidden_entities.is_empty() || !self.hidden_tab.is_empty()
    }

    /// Evaluates whether this viewer has `sweep.vanish.see`, caching the result for
    /// [`SEE_CACHE_TTL`] and invalidating immediately on `perm_epoch` or `server` change.
    pub fn can_see_cached(
        &mut self,
        now: Instant,
        perm_epoch: u64,
        server: &str,
        check: impl FnOnce() -> bool,
    ) -> bool {
        let server_hash = hash_str(server);
        if let Some(c) = self.see_cache
            && c.perm_epoch == perm_epoch
            && c.server_hash == server_hash
            && now.saturating_duration_since(c.checked_at) < SEE_CACHE_TTL
        {
            return c.can_see;
        }
        let can_see = check();
        self.see_cache = Some(SeeCache {
            can_see,
            checked_at: now,
            perm_epoch,
            server_hash,
        });
        can_see
    }

    /// Clears world-scoped entity tracking on login/respawn/switch.
    /// Pass `clear_tab = true` on server switch (new backend tab list) and `false` on respawn.
    pub fn on_world_reset(&mut self, clear_tab: bool) {
        self.known_players.clear();
        self.known_entity_to_uuid.clear();
        self.hidden_entities.clear();
        self.hidden_uuid_to_entity.clear();
        if clear_tab {
            self.hidden_tab.clear();
        }
    }

    /// Lightweight observation of visible player `spawn_entity` packets (called on packets
    /// already decoded by seamless world tracking, even when nobody is currently vanished).
    pub fn observe_visible_spawn(
        &mut self,
        pk: &Packet,
        is_known_player_uuid: impl Fn(Uuid) -> bool,
    ) {
        if pk.id != self.ids.play_cb_spawn_entity {
            return;
        }
        if let Some(ent) = parse_spawn_entity(&pk.data, self.protocol)
            && ent.uuid != self.self_uuid
            && (is_known_player_uuid(ent.uuid)
                || player_entity_type(self.protocol) == Some(ent.entity_type))
        {
            self.insert_known_player(ent);
        }
    }

    /// Lightweight observation of `remove_entities` to drop despawned visible players.
    pub fn observe_visible_destroy(&mut self, pk: &Packet) {
        if pk.id != self.ids.play_cb_remove_entities || self.known_entity_to_uuid.is_empty() {
            return;
        }
        if let Some(eids) = parse_remove_entities(&pk.data) {
            for eid in eids {
                if let Some(uuid) = self.known_entity_to_uuid.remove(&eid) {
                    self.known_players.remove(&uuid);
                }
            }
        }
    }

    /// Filters a clientbound Play packet (already entity-ID-rewritten into client space)
    /// for a viewer who lacks `sweep.vanish.see`.
    pub fn filter_backend(
        &mut self,
        pk: &Packet,
        layout: Option<Layout>,
        is_vanished: &dyn Fn(Uuid) -> bool,
        is_vanished_name: &dyn Fn(&str) -> bool,
        is_known_player_uuid: &dyn Fn(Uuid) -> bool,
    ) -> VanishFilter {
        if pk.id == self.ids.play_cb_player_info_update {
            return self.filter_player_info_update(pk, is_vanished);
        }
        if pk.id == self.ids.play_cb_player_info_remove {
            return self.filter_player_info_remove(pk, is_vanished);
        }
        if pk.id == self.ids.play_cb_suggestions {
            return self.filter_suggestions(pk, is_vanished_name);
        }
        if pk.id == self.ids.play_cb_spawn_entity {
            return self.filter_spawn_entity(pk, is_vanished, is_known_player_uuid);
        }
        if pk.id == self.ids.play_cb_remove_entities {
            return self.filter_remove_entities(pk);
        }
        if self.hidden_entities.is_empty() {
            return VanishFilter::Pass;
        }
        if pk.id == self.ids.play_cb_rel_entity_move {
            if let Some((eid, dx, dy, dz)) = parse_rel_move(&pk.data, self.protocol) {
                if let Some(h) = self.hidden_entities.get_mut(&eid) {
                    h.entity.x += dx;
                    h.entity.y += dy;
                    h.entity.z += dz;
                    return VanishFilter::Drop;
                }
                return VanishFilter::Pass;
            }
            if pk
                .reader()
                .varint()
                .is_ok_and(|eid| self.hidden_entities.contains_key(&eid))
            {
                return VanishFilter::Drop;
            }
            return VanishFilter::Pass;
        }
        if pk.id == self.ids.play_cb_entity_move_look {
            if let Some((eid, dx, dy, dz, yaw_b, pitch_b)) =
                parse_move_look(&pk.data, self.protocol)
            {
                if let Some(h) = self.hidden_entities.get_mut(&eid) {
                    h.entity.x += dx;
                    h.entity.y += dy;
                    h.entity.z += dz;
                    h.entity.yaw_b = yaw_b;
                    h.entity.pitch_b = pitch_b;
                    return VanishFilter::Drop;
                }
                return VanishFilter::Pass;
            }
            if pk
                .reader()
                .varint()
                .is_ok_and(|eid| self.hidden_entities.contains_key(&eid))
            {
                return VanishFilter::Drop;
            }
            return VanishFilter::Pass;
        }
        if pk.id == self.ids.play_cb_entity_rotation {
            if let Some((eid, yaw_b, pitch_b)) = parse_entity_look(&pk.data, self.protocol) {
                if let Some(h) = self.hidden_entities.get_mut(&eid) {
                    h.entity.yaw_b = yaw_b;
                    h.entity.pitch_b = pitch_b;
                    return VanishFilter::Drop;
                }
                return VanishFilter::Pass;
            }
            if pk
                .reader()
                .varint()
                .is_ok_and(|eid| self.hidden_entities.contains_key(&eid))
            {
                return VanishFilter::Drop;
            }
            return VanishFilter::Pass;
        }
        if pk.id == self.ids.play_cb_head_rotation {
            if let Some((eid, head_yaw_b)) = parse_head_rotation(&pk.data) {
                if let Some(h) = self.hidden_entities.get_mut(&eid) {
                    h.entity.head_yaw_b = head_yaw_b;
                    return VanishFilter::Drop;
                }
                return VanishFilter::Pass;
            }
            if pk
                .reader()
                .varint()
                .is_ok_and(|eid| self.hidden_entities.contains_key(&eid))
            {
                return VanishFilter::Drop;
            }
            return VanishFilter::Pass;
        }
        if pk.id == self.ids.play_cb_entity_teleport {
            if let Some(tp) = parse_entity_teleport(&pk.data, self.protocol) {
                if let Some(h) = self.hidden_entities.get_mut(&tp.entity_id) {
                    h.entity.x = if tp.rel_x { h.entity.x + tp.x } else { tp.x };
                    h.entity.y = if tp.rel_y { h.entity.y + tp.y } else { tp.y };
                    h.entity.z = if tp.rel_z { h.entity.z + tp.z } else { tp.z };
                    if let Some(yaw_b) = tp.yaw_b {
                        h.entity.yaw_b = if tp.rel_yaw {
                            h.entity.yaw_b.wrapping_add(yaw_b)
                        } else {
                            yaw_b
                        };
                    }
                    if let Some(pitch_b) = tp.pitch_b {
                        h.entity.pitch_b = if tp.rel_pitch {
                            h.entity.pitch_b.wrapping_add(pitch_b)
                        } else {
                            pitch_b
                        };
                    }
                    return VanishFilter::Drop;
                }
                return VanishFilter::Pass;
            }
            if pk
                .reader()
                .varint()
                .is_ok_and(|eid| self.hidden_entities.contains_key(&eid))
            {
                return VanishFilter::Drop;
            }
            return VanishFilter::Pass;
        }
        if Some(pk.id) == self.ids.play_cb_entity_position_sync {
            if let Some((eid, x, y, z, yaw_b, pitch_b)) =
                parse_entity_position_sync(&pk.data, self.protocol)
            {
                if let Some(h) = self.hidden_entities.get_mut(&eid) {
                    h.entity.x = x;
                    h.entity.y = y;
                    h.entity.z = z;
                    h.entity.yaw_b = yaw_b;
                    h.entity.pitch_b = pitch_b;
                    return VanishFilter::Drop;
                }
                return VanishFilter::Pass;
            }
            if pk
                .reader()
                .varint()
                .is_ok_and(|eid| self.hidden_entities.contains_key(&eid))
            {
                return VanishFilter::Drop;
            }
            return VanishFilter::Pass;
        }
        if pk.id == self.ids.play_cb_entity_metadata {
            if let Ok(eid) = pk.reader().varint()
                && let Some(h) = self.hidden_entities.get_mut(&eid)
            {
                if pk.data.len() <= MAX_CACHED_PKT_BYTES {
                    if h.first_metadata.is_none() {
                        h.first_metadata = Some(pk.data.clone());
                    } else {
                        h.last_metadata = Some(pk.data.clone());
                    }
                }
                return VanishFilter::Drop;
            }
            return VanishFilter::Pass;
        }
        if pk.id == self.ids.play_cb_entity_equipment {
            if let Ok(eid) = pk.reader().varint()
                && let Some(h) = self.hidden_entities.get_mut(&eid)
            {
                if pk.data.len() <= MAX_CACHED_PKT_BYTES {
                    if h.first_equipment.is_none() {
                        h.first_equipment = Some(pk.data.clone());
                    } else {
                        h.last_equipment = Some(pk.data.clone());
                    }
                }
                return VanishFilter::Drop;
            }
            return VanishFilter::Pass;
        }
        if pk.id == self.ids.play_cb_set_passengers {
            return self.filter_set_passengers(pk);
        }
        if let Some(layout) = layout
            && packet_references_hidden(&pk.data, layout, &self.hidden_entities)
        {
            return VanishFilter::Drop;
        }
        VanishFilter::Pass
    }

    /// Called on a viewer (who lacks `sweep.vanish.see`) when `uuid` vanishes while online.
    /// Moves any spawned entity into the hidden set and returns entity removal packet(s) to send.
    pub fn on_player_vanished(
        &mut self,
        uuid: Uuid,
        profile: &VanishPlayerProfile,
        was_in_backend_tab: bool,
    ) -> Vec<Packet> {
        if uuid == self.self_uuid {
            return Vec::new();
        }
        if was_in_backend_tab
            && !self.hidden_tab.contains_key(&uuid)
            && self.hidden_tab.len() < MAX_HIDDEN_TAB
        {
            self.hidden_tab.insert(
                uuid,
                HiddenTabEntry {
                    uuid,
                    name: profile.name.clone(),
                    properties: Arc::clone(&profile.properties),
                    gamemode: 0,
                    listed: true,
                    latency: profile.latency,
                    display_name: None,
                    list_order: None,
                    show_hat: None,
                },
            );
        }
        if let Some(mut tracked) = self.known_players.remove(&uuid) {
            self.known_entity_to_uuid.remove(&tracked.entity_id);
            if let Some((x, y, z, yaw, pitch)) = profile.pos
                && x.is_finite()
                && y.is_finite()
                && z.is_finite()
            {
                tracked.x = x;
                tracked.y = y;
                tracked.z = z;
                let yaw_b = angle_byte(yaw) as u8;
                let pitch_b = angle_byte(pitch) as u8;
                tracked.yaw_b = yaw_b;
                tracked.pitch_b = pitch_b;
                tracked.head_yaw_b = yaw_b;
            }
            let eid = tracked.entity_id;
            self.insert_hidden_entity(HiddenEntity {
                entity: tracked,
                first_metadata: None,
                last_metadata: None,
                first_equipment: None,
                last_equipment: None,
            });
            return vec![remove_entities_packet(&self.ids, &[eid])];
        }
        Vec::new()
    }

    /// Called on a viewer (who lacks `sweep.vanish.see`) when `uuid` unvanishes while online.
    /// Builds the `player_info_update` re-add packet and replays `spawn_entity` + `head_rotation`
    /// + cached metadata/equipment at the entity's latest tracked position.
    pub fn on_player_unvanished(
        &mut self,
        uuid: Uuid,
        profile: &VanishPlayerProfile,
        same_server: bool,
        look: Option<&tab::Look>,
    ) -> UnvanishReplay {
        if uuid == self.self_uuid {
            return UnvanishReplay::default();
        }
        let mut replay = UnvanishReplay::default();

        if let Some(mut entry) = self.hidden_tab.remove(&uuid) {
            if entry.name.is_empty() {
                entry.name = profile.name.clone();
            }
            if entry.properties.is_empty() && !profile.properties.is_empty() {
                entry.properties = Arc::clone(&profile.properties);
            }
            if entry.latency == 0 && profile.latency > 0 {
                entry.latency = profile.latency;
            }
            replay.tab_packet = Some(build_hidden_tab_add_packet(
                self.protocol,
                &self.ids,
                &entry,
                look,
            ));
        } else if same_server {
            let entry = tab::Entry {
                uuid,
                name: profile.name.clone(),
                properties: Arc::clone(&profile.properties),
                latency: profile.latency,
                look: look.cloned().unwrap_or_default(),
            };
            replay.tab_packet = Some(tab::player_info_add_packet(
                self.protocol,
                &self.ids,
                &[&entry],
            ));
        }

        if let Some(eid) = self.hidden_uuid_to_entity.remove(&uuid)
            && let Some(hidden) = self.hidden_entities.remove(&eid)
        {
            replay.entity_packets.push(encode_spawn_entity(
                &hidden.entity,
                self.protocol,
                &self.ids,
            ));
            replay.entity_packets.push(head_rotation_packet(
                hidden.entity.entity_id,
                hidden.entity.head_yaw_b,
                &self.ids,
            ));
            if let Some(meta) = hidden.first_metadata {
                replay
                    .entity_packets
                    .push(Packet::new(self.ids.play_cb_entity_metadata, meta));
            }
            if let Some(meta) = hidden.last_metadata {
                replay
                    .entity_packets
                    .push(Packet::new(self.ids.play_cb_entity_metadata, meta));
            }
            if let Some(eq) = hidden.first_equipment {
                replay
                    .entity_packets
                    .push(Packet::new(self.ids.play_cb_entity_equipment, eq));
            }
            if let Some(eq) = hidden.last_equipment {
                replay
                    .entity_packets
                    .push(Packet::new(self.ids.play_cb_entity_equipment, eq));
            }
            self.insert_known_player(hidden.entity);
        }

        replay
    }

    /// Cleans up cached hidden/known state when a vanished player disconnects.
    pub fn on_vanished_player_left(&mut self, uuid: Uuid) {
        self.hidden_tab.remove(&uuid);
        if let Some(eid) = self.hidden_uuid_to_entity.remove(&uuid) {
            self.hidden_entities.remove(&eid);
        }
        if let Some(ent) = self.known_players.remove(&uuid) {
            self.known_entity_to_uuid.remove(&ent.entity_id);
        }
    }

    fn insert_known_player(&mut self, ent: TrackedEntity) {
        if let Some(old) = self.known_players.remove(&ent.uuid) {
            self.known_entity_to_uuid.remove(&old.entity_id);
        }
        if self.known_players.len() >= MAX_KNOWN_PLAYERS {
            return;
        }
        self.known_entity_to_uuid.insert(ent.entity_id, ent.uuid);
        self.known_players.insert(ent.uuid, ent);
    }

    fn insert_hidden_entity(&mut self, hidden: HiddenEntity) {
        let uuid = hidden.entity.uuid;
        let eid = hidden.entity.entity_id;
        if let Some(old_eid) = self.hidden_uuid_to_entity.remove(&uuid) {
            self.hidden_entities.remove(&old_eid);
        }
        if self.hidden_entities.len() >= MAX_HIDDEN_ENTITIES {
            return;
        }
        self.hidden_uuid_to_entity.insert(uuid, eid);
        self.hidden_entities.insert(eid, hidden);
    }

    fn filter_player_info_update(
        &mut self,
        pk: &Packet,
        is_vanished: &dyn Fn(Uuid) -> bool,
    ) -> VanishFilter {
        let Ok((actions, entries)) = parse_player_info_slices(&pk.data, self.protocol) else {
            return VanishFilter::Pass;
        };
        let mut stripped_any = false;
        let mut kept: Vec<&[u8]> = Vec::with_capacity(entries.len());

        for (uuid, raw_slice, parsed) in entries {
            if uuid != self.self_uuid && is_vanished(uuid) {
                stripped_any = true;
                self.record_hidden_tab(uuid, actions, parsed);
            } else {
                kept.push(raw_slice);
            }
        }

        if !stripped_any {
            return VanishFilter::Pass;
        }
        if kept.is_empty() {
            return VanishFilter::Drop;
        }
        let mut w = Writer::new();
        w.0.push(actions);
        w.varint(kept.len() as i32);
        for slice in kept {
            w.bytes(slice);
        }
        VanishFilter::Replace(w.packet(self.ids.play_cb_player_info_update))
    }

    fn record_hidden_tab(&mut self, uuid: Uuid, actions: u8, parsed: ParsedTabFields) {
        if !self.hidden_tab.contains_key(&uuid) && self.hidden_tab.len() >= MAX_HIDDEN_TAB {
            return;
        }
        let entry = self
            .hidden_tab
            .entry(uuid)
            .or_insert_with(|| HiddenTabEntry {
                uuid,
                name: String::new(),
                properties: Arc::new(Vec::new()),
                gamemode: 0,
                listed: true,
                latency: 0,
                display_name: None,
                list_order: None,
                show_hat: None,
            });
        if actions & ACT_ADD_PLAYER != 0 {
            if let Some(name) = parsed.name {
                entry.name = name;
            }
            if let Some(props) = parsed.properties {
                entry.properties = Arc::new(props);
            }
        }
        if actions & ACT_GAME_MODE != 0
            && let Some(gm) = parsed.gamemode
        {
            entry.gamemode = gm;
        }
        if actions & ACT_LISTED != 0
            && let Some(listed) = parsed.listed
        {
            entry.listed = listed;
        }
        if actions & ACT_LATENCY != 0
            && let Some(latency) = parsed.latency
        {
            entry.latency = latency;
        }
        if actions & ACT_DISPLAY_NAME != 0 {
            entry.display_name = parsed.display_name;
        }
        if actions & ACT_LIST_ORDER != 0 {
            entry.list_order = parsed.list_order;
        }
        if actions & ACT_SHOW_HAT != 0 {
            entry.show_hat = parsed.show_hat;
        }
    }

    fn filter_player_info_remove(
        &mut self,
        pk: &Packet,
        is_vanished: &dyn Fn(Uuid) -> bool,
    ) -> VanishFilter {
        let mut r = pk.reader();
        let Ok(count) = r.varint() else {
            return VanishFilter::Pass;
        };
        if !(0..=MAX_ARRAY_LEN).contains(&count) {
            return VanishFilter::Pass;
        }
        let mut kept = Vec::with_capacity((count as usize).min(r.remaining().len() / 16));
        let mut stripped = false;
        for _ in 0..count {
            let Ok(u) = r.uuid() else {
                return VanishFilter::Pass;
            };
            let was_hidden = self.hidden_tab.remove(&u).is_some();
            if was_hidden || (u != self.self_uuid && is_vanished(u)) {
                stripped = true;
            } else {
                kept.push(u);
            }
        }
        if !stripped {
            return VanishFilter::Pass;
        }
        if kept.is_empty() {
            VanishFilter::Drop
        } else {
            VanishFilter::Replace(tab::player_info_remove_packet(&self.ids, &kept))
        }
    }

    fn filter_suggestions(
        &self,
        pk: &Packet,
        is_vanished_name: &dyn Fn(&str) -> bool,
    ) -> VanishFilter {
        let mut r = pk.reader();
        let (Ok(transaction), Ok(start), Ok(length), Ok(count)) =
            (r.varint(), r.varint(), r.varint(), r.varint())
        else {
            return VanishFilter::Pass;
        };
        if !(0..=MAX_ARRAY_LEN).contains(&count) {
            return VanishFilter::Pass;
        }
        let mut kept: Vec<&[u8]> = Vec::with_capacity((count as usize).min(256));
        let mut stripped = false;
        for _ in 0..count {
            let entry_start = r.remaining();
            let Ok(text) = r.string(32767) else {
                return VanishFilter::Pass;
            };
            let Ok(has_tooltip) = r.bool() else {
                return VanishFilter::Pass;
            };
            if has_tooltip && skip_component(&mut r, self.protocol).is_err() {
                return VanishFilter::Pass;
            }
            let used = entry_start.len() - r.remaining().len();
            if is_vanished_name(&text) {
                stripped = true;
            } else {
                kept.push(&entry_start[..used]);
            }
        }
        if !stripped {
            return VanishFilter::Pass;
        }
        let mut w = Writer::new();
        w.varint(transaction)
            .varint(start)
            .varint(length)
            .varint(kept.len() as i32);
        for slice in kept {
            w.bytes(slice);
        }
        VanishFilter::Replace(w.packet(self.ids.play_cb_suggestions))
    }

    fn filter_spawn_entity(
        &mut self,
        pk: &Packet,
        is_vanished: &dyn Fn(Uuid) -> bool,
        is_known_player_uuid: &dyn Fn(Uuid) -> bool,
    ) -> VanishFilter {
        let Some(ent) = parse_spawn_entity(&pk.data, self.protocol) else {
            return VanishFilter::Pass;
        };
        if ent.uuid != self.self_uuid && is_vanished(ent.uuid) {
            if let Some(old) = self.known_players.remove(&ent.uuid) {
                self.known_entity_to_uuid.remove(&old.entity_id);
            }
            self.insert_hidden_entity(HiddenEntity {
                entity: ent,
                first_metadata: None,
                last_metadata: None,
                first_equipment: None,
                last_equipment: None,
            });
            return VanishFilter::Drop;
        }
        // If a backend reused a previously-hidden entity ID for a visible entity without an
        // intermediate remove_entities packet, clear the stale hidden entry so packets aren't dropped.
        if let Some(stale) = self.hidden_entities.remove(&ent.entity_id) {
            self.hidden_uuid_to_entity.remove(&stale.entity.uuid);
        }
        if ent.uuid != self.self_uuid
            && (is_known_player_uuid(ent.uuid)
                || player_entity_type(self.protocol) == Some(ent.entity_type))
        {
            self.insert_known_player(ent);
        }
        VanishFilter::Pass
    }

    fn filter_remove_entities(&mut self, pk: &Packet) -> VanishFilter {
        let Some(eids) = parse_remove_entities(&pk.data) else {
            return VanishFilter::Pass;
        };
        let mut stripped = false;
        let mut kept = Vec::with_capacity(eids.len());
        for eid in eids {
            if let Some(uuid) = self.known_entity_to_uuid.remove(&eid) {
                self.known_players.remove(&uuid);
            }
            if let Some(hidden) = self.hidden_entities.remove(&eid) {
                self.hidden_uuid_to_entity.remove(&hidden.entity.uuid);
                stripped = true;
            } else {
                kept.push(eid);
            }
        }
        if !stripped {
            return VanishFilter::Pass;
        }
        if kept.is_empty() {
            VanishFilter::Drop
        } else {
            VanishFilter::Replace(remove_entities_packet(&self.ids, &kept))
        }
    }

    fn filter_set_passengers(&self, pk: &Packet) -> VanishFilter {
        let mut r = pk.reader();
        let (Ok(vehicle_id), Ok(count)) = (r.varint(), r.varint()) else {
            return VanishFilter::Pass;
        };
        if self.hidden_entities.contains_key(&vehicle_id) {
            return VanishFilter::Drop;
        }
        if !(0..=MAX_ARRAY_LEN).contains(&count) {
            return VanishFilter::Pass;
        }
        let mut kept = Vec::with_capacity((count as usize).min(r.remaining().len()));
        let mut stripped = false;
        for _ in 0..count {
            let Ok(pid) = r.varint() else {
                return VanishFilter::Pass;
            };
            if self.hidden_entities.contains_key(&pid) {
                stripped = true;
            } else {
                kept.push(pid);
            }
        }
        if !stripped {
            return VanishFilter::Pass;
        }
        let mut w = Writer::new();
        w.varint(vehicle_id).varint(kept.len() as i32);
        for pid in kept {
            w.varint(pid);
        }
        VanishFilter::Replace(w.packet(self.ids.play_cb_set_passengers))
    }
}

// ---------------------------------------------------------------- packet parsing & encoding

#[derive(Default)]
struct ParsedTabFields {
    name: Option<String>,
    properties: Option<Vec<Property>>,
    gamemode: Option<i32>,
    listed: Option<bool>,
    latency: Option<i32>,
    display_name: Option<Vec<u8>>,
    list_order: Option<i32>,
    show_hat: Option<bool>,
}

type ParsedTabSlice<'a> = (Uuid, &'a [u8], ParsedTabFields);

fn parse_player_info_slices(data: &[u8], protocol: i32) -> Result<(u8, Vec<ParsedTabSlice<'_>>)> {
    let mut r = Reader::new(data);
    let actions = r.bytes(1)?[0];
    let count = r.varint()?;
    ensure!((0..=MAX_ARRAY_LEN).contains(&count), "invalid count");
    let mut entries = Vec::with_capacity((count as usize).min(256));
    for _ in 0..count {
        let entry_start = r.remaining();
        let uuid = r.uuid()?;
        let mut fields = ParsedTabFields::default();
        if actions & ACT_ADD_PLAYER != 0 {
            let name = r.string(16)?;
            let prop_count = r.varint()?;
            ensure!((0..=256).contains(&prop_count), "invalid property count");
            let mut props = Vec::with_capacity(prop_count as usize);
            for _ in 0..prop_count {
                let pname = r.string(64)?;
                let value = r.string(32767)?;
                let signature = if r.bool()? {
                    Some(r.string(1024)?)
                } else {
                    None
                };
                props.push(Property {
                    name: pname,
                    value,
                    signature,
                });
            }
            fields.name = Some(name);
            fields.properties = Some(props);
        }
        if actions & ACT_INIT_CHAT != 0 && r.bool()? {
            r.uuid()?;
            r.i64()?;
            r.byte_array(512)?;
            r.byte_array(4096)?;
        }
        if actions & ACT_GAME_MODE != 0 {
            fields.gamemode = Some(r.varint()?);
        }
        if actions & ACT_LISTED != 0 {
            fields.listed = Some(r.bool()?);
        }
        if actions & ACT_LATENCY != 0 {
            fields.latency = Some(r.varint()?);
        }
        if actions & ACT_DISPLAY_NAME != 0 && r.bool()? {
            let comp_start = r.remaining();
            skip_component(&mut r, protocol)?;
            let used = comp_start.len() - r.remaining().len();
            if used <= MAX_CACHED_PKT_BYTES {
                fields.display_name = Some(comp_start[..used].to_vec());
            }
        }
        if protocol >= p::V1_21_2 && actions & ACT_LIST_ORDER != 0 {
            fields.list_order = Some(r.varint()?);
        }
        if protocol >= p::V1_21_4 && actions & ACT_SHOW_HAT != 0 {
            fields.show_hat = Some(r.bool()?);
        }
        let used = entry_start.len() - r.remaining().len();
        entries.push((uuid, &entry_start[..used], fields));
    }
    Ok((actions, entries))
}

fn build_hidden_tab_add_packet(
    protocol: i32,
    ids: &Ids,
    entry: &HiddenTabEntry,
    look: Option<&tab::Look>,
) -> Packet {
    let has_order = protocol >= p::V1_21_2;
    let has_hat = protocol >= p::V1_21_4;
    let display_bytes: Option<Vec<u8>> = look
        .and_then(|l| l.display.as_ref())
        .map(|t| t.encode(protocol))
        .or_else(|| entry.display_name.clone());
    let list_order = look.and_then(|l| l.order).or(entry.list_order);

    let mut actions = ACT_ADD_PLAYER | ACT_GAME_MODE | ACT_LISTED | ACT_LATENCY;
    if display_bytes.is_some() {
        actions |= ACT_DISPLAY_NAME;
    }
    if has_order && list_order.is_some() {
        actions |= ACT_LIST_ORDER;
    }
    if has_hat && entry.show_hat.is_some() {
        actions |= ACT_SHOW_HAT;
    }

    let mut w = Writer::new();
    w.0.push(actions);
    w.varint(1);
    w.uuid(&entry.uuid);
    w.string(&entry.name);
    w.varint(entry.properties.len() as i32);
    for prop in entry.properties.iter() {
        w.string(&prop.name).string(&prop.value);
        match &prop.signature {
            Some(sig) => {
                w.bool(true).string(sig);
            }
            None => {
                w.bool(false);
            }
        }
    }
    w.varint(entry.gamemode);
    w.bool(entry.listed);
    w.varint(entry.latency);
    if let Some(disp) = display_bytes {
        w.bool(true).bytes(&disp);
    }
    if has_order && let Some(ord) = list_order {
        w.varint(ord);
    }
    if has_hat && let Some(hat) = entry.show_hat {
        w.bool(hat);
    }
    w.packet(ids.play_cb_player_info_update)
}

fn skip_lp_vec3(r: &mut Reader<'_>) -> Option<()> {
    let lowest = r.bytes(1).ok()?[0];
    if lowest == 0 {
        return Some(());
    }
    let _middle = r.bytes(1).ok()?;
    let _highest = r.bytes(4).ok()?;
    if (lowest & 0x04) != 0 {
        let _ext = r.varint().ok()?;
    }
    Some(())
}

pub(crate) fn parse_spawn_entity(data: &[u8], protocol: i32) -> Option<TrackedEntity> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let uuid = r.uuid().ok()?;
    let entity_type = r.varint().ok()?;
    let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    if protocol >= p::V1_21_9 {
        skip_lp_vec3(&mut r)?;
    }
    let pitch_b = r.bytes(1).ok()?[0];
    let yaw_b = r.bytes(1).ok()?[0];
    let head_yaw_b = r.bytes(1).ok()?[0];
    let data_val = r.varint().ok()?;
    Some(TrackedEntity {
        entity_id,
        uuid,
        entity_type,
        x,
        y,
        z,
        pitch_b,
        yaw_b,
        head_yaw_b,
        data: data_val,
    })
}

pub(crate) fn encode_spawn_entity(ent: &TrackedEntity, protocol: i32, ids: &Ids) -> Packet {
    let mut w = Writer::new();
    w.varint(ent.entity_id)
        .uuid(&ent.uuid)
        .varint(ent.entity_type);
    w.bytes(&ent.x.to_be_bytes())
        .bytes(&ent.y.to_be_bytes())
        .bytes(&ent.z.to_be_bytes());
    if protocol >= p::V1_21_9 {
        w.0.push(0x00); // zero LpVec3 velocity
        w.0.push(ent.pitch_b);
        w.0.push(ent.yaw_b);
        w.0.push(ent.head_yaw_b);
        w.varint(ent.data);
    } else {
        w.0.push(ent.pitch_b);
        w.0.push(ent.yaw_b);
        w.0.push(ent.head_yaw_b);
        w.varint(ent.data);
        w.bytes(&[0u8; 6]); // zero 3 x i16 velocity
    }
    w.packet(ids.play_cb_spawn_entity)
}

fn head_rotation_packet(entity_id: i32, head_yaw_b: u8, ids: &Ids) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_id);
    w.0.push(head_yaw_b);
    w.packet(ids.play_cb_head_rotation)
}

fn remove_entities_packet(ids: &Ids, entity_ids: &[i32]) -> Packet {
    let mut w = Writer::new();
    w.varint(entity_ids.len() as i32);
    for &eid in entity_ids {
        w.varint(eid);
    }
    w.packet(ids.play_cb_remove_entities)
}

fn parse_remove_entities(data: &[u8]) -> Option<Vec<i32>> {
    let mut r = Reader::new(data);
    let count = r.varint().ok()?;
    if !(0..=MAX_ARRAY_LEN).contains(&count) {
        return None;
    }
    let mut out = Vec::with_capacity((count as usize).min(r.remaining().len()));
    for _ in 0..count {
        out.push(r.varint().ok()?);
    }
    Some(out)
}

fn read_vec_delta_26_3(r: &mut Reader<'_>) -> Option<(f64, f64, f64)> {
    let packed_props = r.varint().ok()?;
    let step_count = (packed_props >> 1) as usize;
    if packed_props < 0 || step_count > MAX_26_3_STEPS {
        return None;
    }
    if step_count == 0 {
        let dx = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
        let dy = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
        let dz = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
        Some((dx, dy, dz))
    } else {
        let (mut dx, mut dy, mut dz) = (0.0, 0.0, 0.0);
        for _ in 0..step_count {
            let _ticks = r.varint().ok()?;
            dx += i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
            dy += i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
            dz += i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
        }
        Some((dx, dy, dz))
    }
}

fn parse_rel_move(data: &[u8], protocol: i32) -> Option<(i32, f64, f64, f64)> {
    let mut r = Reader::new(data);
    let eid = r.varint().ok()?;
    if protocol >= p::V26_3 {
        let (dx, dy, dz) = read_vec_delta_26_3(&mut r)?;
        Some((eid, dx, dy, dz))
    } else {
        let dx = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
        let dy = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
        let dz = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
        Some((eid, dx, dy, dz))
    }
}

fn parse_move_look(data: &[u8], protocol: i32) -> Option<(i32, f64, f64, f64, u8, u8)> {
    let mut r = Reader::new(data);
    let eid = r.varint().ok()?;
    let (dx, dy, dz) = if protocol >= p::V26_3 {
        read_vec_delta_26_3(&mut r)?
    } else {
        let dx = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
        let dy = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
        let dz = i16::from_be_bytes(r.bytes(2).ok()?.try_into().ok()?) as f64 / 4096.0;
        (dx, dy, dz)
    };
    let yaw_b = r.bytes(1).ok()?[0];
    let pitch_b = r.bytes(1).ok()?[0];
    Some((eid, dx, dy, dz, yaw_b, pitch_b))
}

fn parse_entity_look(data: &[u8], protocol: i32) -> Option<(i32, u8, u8)> {
    let mut r = Reader::new(data);
    let eid = r.varint().ok()?;
    if protocol >= p::V26_3 {
        // 26.3+ ClientboundMoveEntityPacket$Rot writes onGround before yRot and xRot.
        let _on_ground = r.bool().ok()?;
    }
    let yaw_b = r.bytes(1).ok()?[0];
    let pitch_b = r.bytes(1).ok()?[0];
    Some((eid, yaw_b, pitch_b))
}

fn parse_head_rotation(data: &[u8]) -> Option<(i32, u8)> {
    let mut r = Reader::new(data);
    let eid = r.varint().ok()?;
    let head_yaw_b = r.bytes(1).ok()?[0];
    Some((eid, head_yaw_b))
}

struct ParsedTeleport {
    entity_id: i32,
    x: f64,
    y: f64,
    z: f64,
    rel_x: bool,
    rel_y: bool,
    rel_z: bool,
    yaw_b: Option<u8>,
    pitch_b: Option<u8>,
    rel_yaw: bool,
    rel_pitch: bool,
}

fn parse_entity_teleport(data: &[u8], protocol: i32) -> Option<ParsedTeleport> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    if protocol < p::V1_21_2 {
        let yaw_b = r.bytes(1).ok()?[0];
        let pitch_b = r.bytes(1).ok()?[0];
        Some(ParsedTeleport {
            entity_id,
            x,
            y,
            z,
            rel_x: false,
            rel_y: false,
            rel_z: false,
            yaw_b: Some(yaw_b),
            pitch_b: Some(pitch_b),
            rel_yaw: false,
            rel_pitch: false,
        })
    } else {
        let _vx = r.bytes(8).ok()?;
        let _vy = r.bytes(8).ok()?;
        let _vz = r.bytes(8).ok()?;
        let yaw = f32::from_be_bytes(r.bytes(4).ok()?.try_into().ok()?);
        let pitch = f32::from_be_bytes(r.bytes(4).ok()?.try_into().ok()?);
        let flags = u32::from_be_bytes(r.bytes(4).ok()?.try_into().ok()?);
        Some(ParsedTeleport {
            entity_id,
            x,
            y,
            z,
            rel_x: (flags & 0x01) != 0,
            rel_y: (flags & 0x02) != 0,
            rel_z: (flags & 0x04) != 0,
            yaw_b: yaw.is_finite().then(|| angle_byte(yaw) as u8),
            pitch_b: pitch.is_finite().then(|| angle_byte(pitch) as u8),
            rel_yaw: (flags & 0x08) != 0,
            rel_pitch: (flags & 0x10) != 0,
        })
    }
}

fn parse_entity_position_sync(data: &[u8], protocol: i32) -> Option<(i32, f64, f64, f64, u8, u8)> {
    let mut r = Reader::new(data);
    let entity_id = r.varint().ok()?;
    let (x, y, z) = if protocol >= p::V26_3 {
        // 26.3+ ClientboundEntityPositionSyncPacket uses a tagged PositionPath (0=Linear, 1=Stepped)
        // with no velocity vector before yRot/xRot/onGround.
        match r.varint().ok()? {
            0 => {
                let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
                let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
                let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
                (x, y, z)
            }
            1 => {
                let count = r.varint().ok()?;
                if count <= 0 || (count as usize) > MAX_26_3_STEPS {
                    return None;
                }
                let mut last = (0.0, 0.0, 0.0);
                for _ in 0..count {
                    let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
                    let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
                    let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
                    let _tick_offset = r.varint().ok()?;
                    last = (x, y, z);
                }
                last
            }
            _ => return None,
        }
    } else {
        let x = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let y = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let z = f64::from_be_bytes(r.bytes(8).ok()?.try_into().ok()?);
        let _vx = r.bytes(8).ok()?;
        let _vy = r.bytes(8).ok()?;
        let _vz = r.bytes(8).ok()?;
        (x, y, z)
    };
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    let yaw = f32::from_be_bytes(r.bytes(4).ok()?.try_into().ok()?);
    let pitch = f32::from_be_bytes(r.bytes(4).ok()?.try_into().ok()?);
    let yaw_b = if yaw.is_finite() {
        angle_byte(yaw) as u8
    } else {
        0
    };
    let pitch_b = if pitch.is_finite() {
        angle_byte(pitch) as u8
    } else {
        0
    };
    Some((entity_id, x, y, z, yaw_b, pitch_b))
}

fn packet_references_hidden(
    data: &[u8],
    layout: Layout,
    hidden: &HashMap<i32, HiddenEntity>,
) -> bool {
    let mut r = Reader::new(data);
    match layout {
        Layout::VarInt0 => r.varint().is_ok_and(|id| hidden.contains_key(&id)),
        Layout::OptionalVarInt0 => r
            .varint()
            .is_ok_and(|v| v > 0 && hidden.contains_key(&(v - 1))),
        Layout::SecondVarInt => {
            r.varint().is_ok() && r.varint().is_ok_and(|id| hidden.contains_key(&id))
        }
        Layout::VarIntVarInt => {
            let Ok(a) = r.varint() else {
                return false;
            };
            if hidden.contains_key(&a) {
                return true;
            }
            r.varint().is_ok_and(|b| hidden.contains_key(&b))
        }
        Layout::Int0 => r.i32().is_ok_and(|id| hidden.contains_key(&id)),
        Layout::IntInt => {
            let Ok(a) = r.i32() else {
                return false;
            };
            if hidden.contains_key(&a) {
                return true;
            }
            r.i32().is_ok_and(|b| hidden.contains_key(&b))
        }
        Layout::Damage => {
            let (Ok(eid), Ok(_dtype), Ok(cause), Ok(direct)) =
                (r.varint(), r.varint(), r.varint(), r.varint())
            else {
                return false;
            };
            hidden.contains_key(&eid)
                || (cause > 0 && hidden.contains_key(&(cause - 1)))
                || (direct > 0 && hidden.contains_key(&(direct - 1)))
        }
        Layout::SoundEntity => {
            let Ok(sound) = r.varint() else {
                return false;
            };
            if sound == 0 {
                if r.string(32767).is_err() {
                    return false;
                }
                let Ok(has_range) = r.bool() else {
                    return false;
                };
                if has_range && r.bytes(4).is_err() {
                    return false;
                }
            }
            if r.varint().is_err() {
                return false;
            }
            r.varint().is_ok_and(|eid| hidden.contains_key(&eid))
        }
        Layout::FacePlayer => {
            if r.varint().is_err() || r.bytes(24).is_err() {
                return false;
            }
            let Ok(is_entity) = r.bool() else {
                return false;
            };
            is_entity && r.varint().is_ok_and(|eid| hidden.contains_key(&eid))
        }
        Layout::HorseU8 => {
            r.bytes(1).is_ok()
                && r.varint().is_ok()
                && r.i32().is_ok_and(|id| hidden.contains_key(&id))
        }
        Layout::HorseVarInt => {
            r.varint().is_ok()
                && r.varint().is_ok()
                && r.i32().is_ok_and(|id| hidden.contains_key(&id))
        }
        // Destroy and Passengers are handled with element stripping before this fallback.
        Layout::Destroy | Layout::Passengers => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packets::play_packets;
    use crate::seamless::LayoutTable;
    use crate::versions::ids;

    fn sample_profile(name: &str) -> VanishPlayerProfile {
        VanishPlayerProfile {
            name: name.to_string(),
            properties: Arc::new(vec![Property {
                name: "textures".into(),
                value: "skinval".into(),
                signature: Some("skinsig".into()),
            }]),
            latency: 42,
            server: "lobby".into(),
            pos: None,
        }
    }

    fn build_add_player_pkt(
        protocol: i32,
        ids: &Ids,
        players: &[(Uuid, &str, i32, i32)],
    ) -> Packet {
        let mut w = Writer::new();
        w.0.push(ACT_ADD_PLAYER | ACT_GAME_MODE | ACT_LISTED | ACT_LATENCY);
        w.varint(players.len() as i32);
        for (u, name, gm, ping) in players {
            w.uuid(u)
                .string(name)
                .varint(0)
                .varint(*gm)
                .bool(true)
                .varint(*ping);
        }
        let _ = protocol;
        w.packet(ids.play_cb_player_info_update)
    }

    #[test]
    fn vanish_store_persistence_and_atomic_counts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vanish.json");
        let u1 = Uuid::from_u128(1);
        let u2 = Uuid::from_u128(2);

        {
            let store = VanishStore::open(Some(path.clone()));
            assert!(!store.has_online_vanished());
            assert_eq!(store.online_count(), 0);
            assert!(!store.is_vanished(u1));

            assert!(store.set_vanished(u1, Some("Alice"), true));
            assert!(store.has_online_vanished());
            assert_eq!(store.online_count(), 1);
            assert!(store.is_vanished(u1));
            assert!(store.is_online_vanished(u1));
            assert!(store.is_online_vanished_name("alice"));

            // Auto-vanish without persisting
            assert!(store.on_player_join(u2, "Bob", true));
            assert_eq!(store.online_count(), 2);
            assert!(store.is_online_vanished(u2));

            // Leaving drops online count, keeps persisted u1
            assert!(store.on_player_leave(u1));
            assert_eq!(store.online_count(), 1);
            assert!(store.is_vanished(u1));
            assert!(!store.is_online_vanished(u1));
        }

        // Reload from disk: u1 persisted, u2 was only auto-vanished
        let reopened = VanishStore::open(Some(path));
        assert_eq!(reopened.online_count(), 0);
        assert!(reopened.is_vanished(u1));
        assert!(!reopened.is_vanished(u2));
        assert!(reopened.on_player_join(u1, "Alice", false));
        assert_eq!(reopened.online_count(), 1);

        // Unvanish removes from disk and online
        assert!(reopened.set_vanished(u1, Some("Alice"), false));
        assert_eq!(reopened.online_count(), 0);
        assert!(!reopened.is_vanished(u1));
    }

    #[test]
    fn see_cache_respects_ttl_epoch_and_server() {
        let ids = ids(767).unwrap();
        let mut view = VanishView::new(Uuid::from_u128(99), 767, ids);
        let t0 = Instant::now();
        let mut calls = 0;

        assert!(!view.can_see_cached(t0, 1, "lobby", || {
            calls += 1;
            false
        }));
        assert_eq!(calls, 1);

        // Cached within TTL
        assert!(
            !view.can_see_cached(t0 + Duration::from_secs(4), 1, "lobby", || {
                calls += 1;
                true
            })
        );
        assert_eq!(calls, 1);

        // Invalidated by perm epoch bump
        assert!(
            view.can_see_cached(t0 + Duration::from_secs(4), 2, "lobby", || {
                calls += 1;
                true
            })
        );
        assert_eq!(calls, 2);

        // Invalidated by server switch
        assert!(
            !view.can_see_cached(t0 + Duration::from_secs(4), 2, "survival", || {
                calls += 1;
                false
            })
        );
        assert_eq!(calls, 3);

        // Invalidated after TTL expires
        assert!(view.can_see_cached(
            t0 + Duration::from_secs(4) + SEE_CACHE_TTL,
            2,
            "survival",
            || {
                calls += 1;
                true
            }
        ));
        assert_eq!(calls, 4);
    }

    #[test]
    fn tab_list_strip_and_unvanish_readd() {
        let pr = 767;
        let ids = ids(pr).unwrap();
        let viewer = Uuid::from_u128(1);
        let vanished = Uuid::from_u128(2);
        let visible = Uuid::from_u128(3);
        let mut view = VanishView::new(viewer, pr, ids);

        // Batch containing vanished + visible -> strips vanished, keeps visible
        let pk = build_add_player_pkt(
            pr,
            &ids,
            &[(vanished, "Ghost", 1, 25), (visible, "Steve", 0, 10)],
        );
        let out = view.filter_backend(
            &pk,
            None,
            &|u| u == vanished,
            &|n| n.eq_ignore_ascii_case("Ghost"),
            &|_| true,
        );
        let VanishFilter::Replace(replaced) = out else {
            panic!("expected Replace, got {out:?}");
        };
        let (_, entries) = parse_player_info_slices(&replaced.data, pr).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, visible);

        // Single-entry update for vanished -> dropped completely
        let single = build_add_player_pkt(pr, &ids, &[(vanished, "Ghost", 3, 55)]);
        assert!(matches!(
            view.filter_backend(&single, None, &|u| u == vanished, &|_| false, &|_| true),
            VanishFilter::Drop
        ));

        // Unvanish replays tab add with latest gamemode (3) and latency (55)
        let replay = view.on_player_unvanished(vanished, &sample_profile("Ghost"), true, None);
        let tab_pkt = replay.tab_packet.expect("expected re-add tab packet");
        let (actions, entries) = parse_player_info_slices(&tab_pkt.data, pr).unwrap();
        assert_ne!(actions & ACT_ADD_PLAYER, 0);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, vanished);
        assert_eq!(entries[0].2.name.as_deref(), Some("Ghost"));
        assert_eq!(entries[0].2.gamemode, Some(3));
        assert_eq!(entries[0].2.latency, Some(55));
    }

    #[test]
    fn entity_hide_track_movement_strip_passengers_and_replay_across_versions() {
        for pr in [764, 767, 768, 773, 775, 777] {
            let ids = ids(pr).unwrap();
            let pp = play_packets(pr).unwrap();
            let table = LayoutTable::new(pp.cb_entity);

            let viewer = Uuid::from_u128(10);
            let ghost = Uuid::from_u128(20);
            let mut view = VanishView::new(viewer, pr, ids);

            let spawn = encode_spawn_entity(
                &TrackedEntity {
                    entity_id: 77,
                    uuid: ghost,
                    entity_type: 128,
                    x: 10.0,
                    y: 64.0,
                    z: -5.0,
                    pitch_b: 12,
                    yaw_b: 34,
                    head_yaw_b: 56,
                    data: 0,
                },
                pr,
                &ids,
            );

            // Spawn is dropped for vanished player
            assert!(matches!(
                view.filter_backend(
                    &spawn,
                    table.get(spawn.id),
                    &|u| u == ghost,
                    &|_| false,
                    &|_| true
                ),
                VanishFilter::Drop
            ));

            // Relative move updates position and is dropped (+2.0, +0.5, -1.0)
            let mut mw = Writer::new();
            mw.varint(77);
            if pr >= p::V26_3 {
                mw.varint(1); // packedProps: stepCount=0 (Linear), onGround=true
            }
            mw.bytes(&(8192i16).to_be_bytes())
                .bytes(&(2048i16).to_be_bytes())
                .bytes(&(-4096i16).to_be_bytes());
            if pr < p::V26_3 {
                mw.bool(true);
            }
            let rel_move = mw.packet(ids.play_cb_rel_entity_move);
            assert!(matches!(
                view.filter_backend(
                    &rel_move,
                    table.get(rel_move.id),
                    &|u| u == ghost,
                    &|_| false,
                    &|_| true
                ),
                VanishFilter::Drop
            ));

            // Head rotation updates head_yaw_b and is dropped
            let head = head_rotation_packet(77, 99, &ids);
            assert!(matches!(
                view.filter_backend(
                    &head,
                    table.get(head.id),
                    &|u| u == ghost,
                    &|_| false,
                    &|_| true
                ),
                VanishFilter::Drop
            ));

            // Metadata and equipment cached and dropped
            let mut meta_w = Writer::new();
            meta_w.varint(77).bytes(&[17, 0, 0x7F, 0xFF]);
            let meta_pkt = meta_w.packet(ids.play_cb_entity_metadata);
            assert!(matches!(
                view.filter_backend(
                    &meta_pkt,
                    table.get(meta_pkt.id),
                    &|u| u == ghost,
                    &|_| false,
                    &|_| true
                ),
                VanishFilter::Drop
            ));

            let mut eq_w = Writer::new();
            eq_w.varint(77).bytes(&[0, 0]);
            let eq_pkt = eq_w.packet(ids.play_cb_entity_equipment);
            assert!(matches!(
                view.filter_backend(
                    &eq_pkt,
                    table.get(eq_pkt.id),
                    &|u| u == ghost,
                    &|_| false,
                    &|_| true
                ),
                VanishFilter::Drop
            ));

            // Entity sound referencing hidden entity is dropped
            let mut snd_w = Writer::new();
            snd_w.varint(5).varint(7).varint(77);
            let snd_pkt = snd_w.packet(ids.play_cb_entity_sound);
            assert!(matches!(
                view.filter_backend(
                    &snd_pkt,
                    table.get(snd_pkt.id),
                    &|u| u == ghost,
                    &|_| false,
                    &|_| true
                ),
                VanishFilter::Drop
            ));

            // set_passengers strips hidden passenger 77, keeps visible passenger 88
            let mut pass_w = Writer::new();
            pass_w.varint(500).varint(2).varint(77).varint(88);
            let pass_pkt = pass_w.packet(ids.play_cb_set_passengers);
            let VanishFilter::Replace(rewritten_pass) = view.filter_backend(
                &pass_pkt,
                table.get(pass_pkt.id),
                &|u| u == ghost,
                &|_| false,
                &|_| true,
            ) else {
                panic!("expected Replace for set_passengers on protocol {pr}");
            };
            let mut pr_r = rewritten_pass.reader();
            assert_eq!(pr_r.varint().unwrap(), 500);
            assert_eq!(pr_r.varint().unwrap(), 1);
            assert_eq!(pr_r.varint().unwrap(), 88);

            // Unvanish replays spawn at updated position (12.0, 64.5, -6.0) + head + meta + eq
            let replay = view.on_player_unvanished(ghost, &sample_profile("Ghost"), true, None);
            assert_eq!(replay.entity_packets.len(), 4);
            assert_eq!(replay.entity_packets[0].id, ids.play_cb_spawn_entity);
            let parsed = parse_spawn_entity(&replay.entity_packets[0].data, pr).unwrap();
            assert_eq!(parsed.entity_id, 77);
            assert_eq!(parsed.uuid, ghost);
            assert!((parsed.x - 12.0).abs() < 1e-6);
            assert!((parsed.y - 64.5).abs() < 1e-6);
            assert!((parsed.z - (-6.0)).abs() < 1e-6);
            assert_eq!(parsed.head_yaw_b, 99);
            assert_eq!(replay.entity_packets[1].id, ids.play_cb_head_rotation);
            assert_eq!(replay.entity_packets[2].id, ids.play_cb_entity_metadata);
            assert_eq!(replay.entity_packets[3].id, ids.play_cb_entity_equipment);
        }
    }

    #[test]
    fn suggestions_strip_vanished_names_and_malformed_packets_never_panic() {
        let ids = ids(767).unwrap();
        let mut view = VanishView::new(Uuid::from_u128(1), 767, ids);

        let mut w = Writer::new();
        w.varint(5)
            .varint(5)
            .varint(0)
            .varint(2)
            .string("Ghost")
            .bool(false)
            .string("Steve")
            .bool(false);
        let pkt = w.packet(ids.play_cb_suggestions);
        let VanishFilter::Replace(out) = view.filter_backend(
            &pkt,
            None,
            &|_| false,
            &|n| n.eq_ignore_ascii_case("Ghost"),
            &|_| true,
        ) else {
            panic!("expected Replace");
        };
        let mut r = out.reader();
        assert_eq!(r.varint().unwrap(), 5);
        assert_eq!(r.varint().unwrap(), 5);
        assert_eq!(r.varint().unwrap(), 0);
        assert_eq!(r.varint().unwrap(), 1);
        assert_eq!(r.string(64).unwrap(), "Steve");

        // Malformed packets must return Pass without panicking
        for id in [
            ids.play_cb_player_info_update,
            ids.play_cb_player_info_remove,
            ids.play_cb_suggestions,
            ids.play_cb_spawn_entity,
            ids.play_cb_remove_entities,
            ids.play_cb_set_passengers,
        ] {
            let bad = Packet::new(id, vec![0xFF, 0xFF, 0x01]);
            let _ = view.filter_backend(&bad, None, &|_| true, &|_| true, &|_| true);
        }
    }

    #[test]
    fn vanish_26_3_movement_rotation_position_sync_and_all_protocols_filtering() {
        let ghost = Uuid::from_u128(0xABCD);
        let viewer = Uuid::from_u128(0x1234);

        // 1. player_entity_type covers every supported protocol 764..=777.
        for pr in 764..=777 {
            assert!(
                player_entity_type(pr).is_some(),
                "missing player_entity_type for protocol {pr}"
            );
        }
        assert_eq!(player_entity_type(p::V26_2), Some(156));
        assert_eq!(player_entity_type(p::V26_3), Some(159));

        // 2. 26.3 (777) Pos (linear + stepped), PosRot (stepped), Rot (on_ground first),
        //    PositionSync (linear + stepped), and swing_animation (0x7B).
        let ids777 = ids(p::V26_3).unwrap();
        let pp777 = play_packets(p::V26_3).unwrap();
        let table777 = LayoutTable::new(pp777.cb_entity);
        let mut view = VanishView::new(viewer, p::V26_3, ids777);

        let spawn = encode_spawn_entity(
            &TrackedEntity {
                entity_id: 77,
                uuid: ghost,
                entity_type: 159,
                x: 10.0,
                y: 64.0,
                z: -5.0,
                pitch_b: 0,
                yaw_b: 0,
                head_yaw_b: 0,
                data: 0,
            },
            p::V26_3,
            &ids777,
        );
        assert!(matches!(
            view.filter_backend(
                &spawn,
                table777.get(spawn.id),
                &|u| u == ghost,
                &|_| false,
                &|_| false
            ),
            VanishFilter::Drop
        ));

        // 26.3 Pos linear: packedProps = 1 (stepCount=0, onGround=true), delta (+0.5, 0, -1.0)
        let mut pos_lin = Writer::new();
        pos_lin
            .varint(77)
            .varint(1)
            .bytes(&2048_i16.to_be_bytes())
            .bytes(&0_i16.to_be_bytes())
            .bytes(&(-4096_i16).to_be_bytes());
        let pkt = pos_lin.packet(ids777.play_cb_rel_entity_move);
        assert!(matches!(
            view.filter_backend(
                &pkt,
                table777.get(pkt.id),
                &|u| u == ghost,
                &|_| false,
                &|_| false
            ),
            VanishFilter::Drop
        ));

        // 26.3 PosRot stepped: 2 steps summing (+1.0, +0.25, -0.25) + yaw=40, pitch=20
        let mut posrot_step = Writer::new();
        posrot_step
            .varint(77)
            .varint((2 << 1) | 1)
            .varint(1)
            .bytes(&1024_i16.to_be_bytes())
            .bytes(&2048_i16.to_be_bytes())
            .bytes(&(-512_i16).to_be_bytes())
            .varint(2)
            .bytes(&3072_i16.to_be_bytes())
            .bytes(&(-1024_i16).to_be_bytes())
            .bytes(&(-512_i16).to_be_bytes());
        posrot_step.0.push(40);
        posrot_step.0.push(20);
        let pkt = posrot_step.packet(ids777.play_cb_entity_move_look);
        assert!(matches!(
            view.filter_backend(
                &pkt,
                table777.get(pkt.id),
                &|u| u == ghost,
                &|_| false,
                &|_| false
            ),
            VanishFilter::Drop
        ));

        // 26.3 Rot: onGround FIRST, then yRot=88, xRot=33
        let mut rot_pkt = Writer::new();
        rot_pkt.varint(77).bool(true);
        rot_pkt.0.push(88);
        rot_pkt.0.push(33);
        let pkt = rot_pkt.packet(ids777.play_cb_entity_rotation);
        assert!(matches!(
            view.filter_backend(
                &pkt,
                table777.get(pkt.id),
                &|u| u == ghost,
                &|_| false,
                &|_| false
            ),
            VanishFilter::Drop
        ));

        // 26.3 swing_animation (0x7B) must be dropped via cb_entity layout.
        let mut swing = Writer::new();
        swing.varint(77).varint(0);
        let pkt = swing.packet(0x7B);
        assert!(matches!(
            view.filter_backend(
                &pkt,
                table777.get(pkt.id),
                &|u| u == ghost,
                &|_| false,
                &|_| false
            ),
            VanishFilter::Drop
        ));

        // Malformed/truncated 26.3 stepped Pos for hidden entity 77 MUST still drop (never leak!).
        let mut trunc = Writer::new();
        trunc.varint(77).varint(1000 << 1);
        let pkt = trunc.packet(ids777.play_cb_rel_entity_move);
        assert!(matches!(
            view.filter_backend(
                &pkt,
                table777.get(pkt.id),
                &|u| u == ghost,
                &|_| false,
                &|_| false
            ),
            VanishFilter::Drop
        ));

        // Check position + rotation before PositionSync: (10+0.5+1.0, 64+0.25, -5-1.0-0.25) = (11.5, 64.25, -6.25), rot=(88, 33)
        // Now apply 26.3 stepped PositionSync -> (20.5, 70.0, 3.25), yaw=90.0 (64), pitch=-45.0 (-32 = 224)
        let mut sync_step = Writer::new();
        sync_step
            .varint(77)
            .varint(1) // Stepped
            .varint(2)
            .bytes(&15.0_f64.to_be_bytes())
            .bytes(&68.0_f64.to_be_bytes())
            .bytes(&1.0_f64.to_be_bytes())
            .varint(1)
            .bytes(&20.5_f64.to_be_bytes())
            .bytes(&70.0_f64.to_be_bytes())
            .bytes(&3.25_f64.to_be_bytes())
            .varint(2)
            .bytes(&90.0_f32.to_be_bytes())
            .bytes(&(-45.0_f32).to_be_bytes())
            .bool(true);
        let pkt = sync_step.packet(ids777.play_cb_entity_position_sync.unwrap());
        assert!(matches!(
            view.filter_backend(
                &pkt,
                table777.get(pkt.id),
                &|u| u == ghost,
                &|_| false,
                &|_| false
            ),
            VanishFilter::Drop
        ));

        let replay = view.on_player_unvanished(ghost, &sample_profile("Ghost"), true, None);
        assert_eq!(replay.entity_packets[0].id, ids777.play_cb_spawn_entity);
        let parsed = parse_spawn_entity(&replay.entity_packets[0].data, p::V26_3).unwrap();
        assert!((parsed.x - 20.5).abs() < 1e-6);
        assert!((parsed.y - 70.0).abs() < 1e-6);
        assert!((parsed.z - 3.25).abs() < 1e-6);
        assert_eq!(parsed.yaw_b, angle_byte(90.0) as u8);
        assert_eq!(parsed.pitch_b, angle_byte(-45.0) as u8);

        // 3. Reusing a previously-hidden entity ID for a visible entity clears stale hidden state.
        assert!(matches!(
            view.filter_backend(
                &spawn,
                table777.get(spawn.id),
                &|u| u == ghost,
                &|_| false,
                &|_| false
            ),
            VanishFilter::Drop
        ));
        let visible_spawn = encode_spawn_entity(
            &TrackedEntity {
                entity_id: 77,
                uuid: Uuid::from_u128(0x9999),
                entity_type: 10,
                x: 0.0,
                y: 64.0,
                z: 0.0,
                pitch_b: 0,
                yaw_b: 0,
                head_yaw_b: 0,
                data: 0,
            },
            p::V26_3,
            &ids777,
        );
        assert!(matches!(
            view.filter_backend(
                &visible_spawn,
                table777.get(visible_spawn.id),
                &|u| u == ghost,
                &|_| false,
                &|_| false
            ),
            VanishFilter::Pass
        ));
        assert!(!view.has_hidden());

        // 4. Every protocol 764..=777 filters every entity packet layout (including damage, sound,
        //    attach, status, velocity, effects, hurt, animation) and replays valid spawn + tab.
        for pr in 764..=777 {
            let ids_p = ids(pr).unwrap();
            let pp = play_packets(pr).unwrap();
            let table = LayoutTable::new(pp.cb_entity);
            let mut v = VanishView::new(viewer, pr, ids_p);

            // Tab add hidden -> unvanish emits valid player_info_update for this protocol.
            let add = build_add_player_pkt(pr, &ids_p, &[(ghost, "Ghost", 0, 25)]);
            assert!(matches!(
                v.filter_backend(&add, None, &|u| u == ghost, &|_| false, &|_| false),
                VanishFilter::Drop
            ));

            // Spawn hidden
            let sp = encode_spawn_entity(
                &TrackedEntity {
                    entity_id: 42,
                    uuid: ghost,
                    entity_type: player_entity_type(pr).unwrap(),
                    x: 1.0,
                    y: 65.0,
                    z: 2.0,
                    pitch_b: 5,
                    yaw_b: 10,
                    head_yaw_b: 15,
                    data: 0,
                },
                pr,
                &ids_p,
            );
            assert!(matches!(
                v.filter_backend(&sp, table.get(sp.id), &|u| u == ghost, &|_| false, &|_| {
                    false
                }),
                VanishFilter::Drop
            ));

            // Every layout in cb_entity referencing eid 42 must drop.
            for &(pkt_id, layout) in pp.cb_entity {
                if pkt_id == ids_p.play_cb_spawn_entity
                    || pkt_id == ids_p.play_cb_remove_entities
                    || pkt_id == ids_p.play_cb_set_passengers
                {
                    continue;
                }
                let mut w = Writer::new();
                match layout {
                    Layout::VarInt0 => {
                        w.varint(42);
                    }
                    Layout::OptionalVarInt0 => {
                        w.varint(43);
                    }
                    Layout::SecondVarInt => {
                        w.varint(1).varint(42);
                    }
                    Layout::VarIntVarInt => {
                        w.varint(999).varint(42);
                    }
                    Layout::Int0 => {
                        w.bytes(&42_i32.to_be_bytes()).bytes(&[0]);
                    }
                    Layout::IntInt => {
                        w.bytes(&999_i32.to_be_bytes()).bytes(&42_i32.to_be_bytes());
                    }
                    Layout::Damage => {
                        w.varint(999).varint(1).varint(43).varint(0);
                    }
                    Layout::SoundEntity => {
                        w.varint(1).varint(0).varint(42);
                    }
                    Layout::FacePlayer => {
                        w.varint(0).bytes(&[0u8; 24]).bool(true).varint(42);
                    }
                    Layout::HorseU8 => {
                        w.bytes(&[1]).varint(9).bytes(&42_i32.to_be_bytes());
                    }
                    Layout::HorseVarInt => {
                        w.varint(1).varint(9).bytes(&42_i32.to_be_bytes());
                    }
                    Layout::Destroy | Layout::Passengers => continue,
                }
                let test_pkt = w.packet(pkt_id);
                assert!(
                    matches!(
                        v.filter_backend(
                            &test_pkt,
                            table.get(pkt_id),
                            &|u| u == ghost,
                            &|_| false,
                            &|_| false
                        ),
                        VanishFilter::Drop
                    ),
                    "protocol {pr} packet 0x{pkt_id:02X} ({layout:?}) leaked hidden entity!"
                );
            }

            // Unvanish replays valid spawn and tab packet for this protocol.
            let rep = v.on_player_unvanished(ghost, &sample_profile("Ghost"), true, None);
            let tab_pkt = rep.tab_packet.expect("expected tab re-add packet");
            assert_eq!(tab_pkt.id, ids_p.play_cb_player_info_update);
            let (actions, entries) = parse_player_info_slices(&tab_pkt.data, pr).unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].0, ghost);
            assert!(actions & ACT_ADD_PLAYER != 0);

            let parsed = parse_spawn_entity(&rep.entity_packets[0].data, pr).unwrap();
            assert_eq!(parsed.entity_id, 42);
            assert_eq!(parsed.uuid, ghost);
        }
    }
}
