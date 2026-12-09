//! Plugin-controlled tab list, boss bars and sidebar (plugin API 1.2, see "Tab list and HUD"
//! in docs/plugins.md).
//!
//! Two parts:
//! - [`Looks`]: proxy-wide, the `display` / `order` a plugin set for each player (shown in
//!   everyone's tab list). One per proxy.
//! - [`View`]: per client connection, what Sweep itself has put on that client's screen
//!   (header/footer override, shared-tab-list entries, boss bars, sidebar) plus the tab list
//!   entries the backend added. It turns desired state into packets, sending only changes,
//!   and filters backend packets that would fight with it.
//!
//! Nothing here does I/O or takes locks other than its own: callers send the returned
//! packets. Packets built here must NOT be fed to `world::Leftovers::observe` (they are the
//! proxy's, not the backend's).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use anyhow::{Result, ensure};
use uuid::Uuid;

use crate::auth::Property;
use crate::component::Text;
use crate::protocol::{Packet, Reader, Writer};
use crate::teams;
pub use crate::teams::NameTag;
use crate::versions::{Ids, p};
use crate::world::skip_component;

const ACT_ADD_PLAYER: u8 = 0x01;
const ACT_GAME_MODE: u8 = 0x04;
const ACT_LISTED: u8 = 0x08;
const ACT_LATENCY: u8 = 0x10;
const ACT_DISPLAY_NAME: u8 = 0x20;
const ACT_LIST_ORDER: u8 = 0x40;

const SIDEBAR_OBJECTIVE: &str = "sweep_sidebar";
const SIDEBAR_SLOT: i32 = 1;
const MAX_SIDEBAR_LINES: usize = 15;
const SIDEBAR_HOLDERS: [&str; MAX_SIDEBAR_LINES] = [
    "l0", "l1", "l2", "l3", "l4", "l5", "l6", "l7", "l8", "l9", "l10", "l11", "l12", "l13", "l14",
];

/// What a plugin set for one player's tab list entry and name tag.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Look {
    /// Name shown in the tab list instead of the plain name.
    pub display: Option<Text>,
    /// List order (1.21.2+): higher is listed first.
    pub order: Option<i32>,
    /// Above-head name tag (prefix, suffix, color, visibility).
    pub tag: Option<NameTag>,
    /// Player name (filled by the HUD renderer whenever a look is set; needed for team membership).
    pub name: Option<String>,
}

/// Proxy-wide looks, keyed by player UUID.
#[derive(Default)]
pub struct Looks {
    map: RwLock<HashMap<Uuid, Look>>,
}

impl Looks {
    /// Stores `look` for `uuid` (an all-`None` / no-effect look removes the entry). Returns
    /// `true` if it changed, so the caller knows to tell every session (`View::look_changed`).
    pub fn set(&self, uuid: Uuid, look: Look) -> bool {
        let mut map = self.map.write().unwrap_or_else(|e| e.into_inner());
        if look.display.is_none() && look.order.is_none() && look.tag.is_none() {
            return map.remove(&uuid).is_some();
        }
        if map.get(&uuid) == Some(&look) {
            return false;
        }
        map.insert(uuid, look);
        true
    }

    pub fn get(&self, uuid: Uuid) -> Option<Look> {
        self.map
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&uuid)
            .cloned()
    }

    /// Snapshot of all active looks (used to initialize proxy teams for a newly joined client).
    pub fn all(&self) -> Vec<(Uuid, Look)> {
        self.map
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(&uuid, look)| (uuid, look.clone()))
            .collect()
    }

    /// Forget a player who left.
    pub fn remove(&self, uuid: Uuid) {
        self.map
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&uuid);
    }
}

/// A player Sweep adds to a client's tab list for the shared (global) tab list.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub uuid: Uuid,
    pub name: String,
    /// Skin etc. from the player's profile.
    /// Shared with the player's session: never cloned per viewer.
    pub properties: Arc<Vec<Property>>,
    /// Ping in ms shown as the signal bars.
    pub latency: i32,
    pub look: Look,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarColor {
    Pink,
    Blue,
    Red,
    Green,
    Yellow,
    Purple,
    White,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarStyle {
    Progress,
    Notched6,
    Notched10,
    Notched12,
    Notched20,
}

impl BarColor {
    /// Parses the names used in docs/plugins.md (`"pink"` ...).
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "pink" => Some(Self::Pink),
            "blue" => Some(Self::Blue),
            "red" => Some(Self::Red),
            "green" => Some(Self::Green),
            "yellow" => Some(Self::Yellow),
            "purple" => Some(Self::Purple),
            "white" => Some(Self::White),
            _ => None,
        }
    }

    fn wire(self) -> i32 {
        match self {
            Self::Pink => 0,
            Self::Blue => 1,
            Self::Red => 2,
            Self::Green => 3,
            Self::Yellow => 4,
            Self::Purple => 5,
            Self::White => 6,
        }
    }
}

impl BarStyle {
    /// Parses the names used in docs/plugins.md (`"progress"`, `"notched_6"` ...).
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "progress" => Some(Self::Progress),
            "notched_6" => Some(Self::Notched6),
            "notched_10" => Some(Self::Notched10),
            "notched_12" => Some(Self::Notched12),
            "notched_20" => Some(Self::Notched20),
            _ => None,
        }
    }

    fn wire(self) -> i32 {
        match self {
            Self::Progress => 0,
            Self::Notched6 => 1,
            Self::Notched10 => 2,
            Self::Notched12 => 3,
            Self::Notched20 => 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bar {
    pub text: Text,
    /// 0.0 ..= 1.0 (clamp).
    pub progress: f32,
    pub color: BarColor,
    pub style: BarStyle,
}

/// What to do with a clientbound packet from the backend.
#[derive(Debug)]
pub enum Filter {
    /// Forward it unchanged.
    Pass,
    /// Don't forward it.
    Drop,
    /// Forward it, then send these.
    Then(Vec<Packet>),
    /// Send these instead of it.
    Replace(Vec<Packet>),
}

struct GlobalEntry {
    entry: Arc<Entry>,
    seen_gen: u64,
}

struct SidebarState {
    title: Text,
    lines: Vec<Text>,
    /// On protocol 764 (1.20.2), the rendered unique <= 40-char legacy holder strings.
    legacy_holders: Vec<String>,
}

/// Per-client state. `protocol` and `ids` are fixed for the connection.
pub struct View {
    protocol: i32,
    ids: Ids,
    header_footer: Option<(Text, Text)>,
    backend_tab: HashSet<Uuid>,
    global_tab: HashMap<Uuid, GlobalEntry>,
    global_gen: u64,
    bar_uuids: HashMap<String, Uuid>,
    bars: HashMap<String, Bar>,
    sidebar: Option<SidebarState>,
    backend_sidebar_obj: Option<String>,
    teams: HashMap<Uuid, teams::TeamEntry>,
}

impl View {
    pub fn new(protocol: i32, ids: Ids) -> Self {
        Self {
            protocol,
            ids,
            header_footer: None,
            backend_tab: HashSet::new(),
            global_tab: HashMap::new(),
            global_gen: 0,
            bar_uuids: HashMap::new(),
            bars: HashMap::new(),
            sidebar: None,
            backend_sidebar_obj: None,
            teams: HashMap::new(),
        }
    }

    /// Header/footer override. `None, None` turns the override off (sends an empty
    /// header/footer if one was shown). Returns the packets to send now; empty when nothing
    /// changed.
    pub fn set_header_footer(&mut self, header: Option<Text>, footer: Option<Text>) -> Vec<Packet> {
        let desired = match (header, footer) {
            (None, None) => None,
            (h, f) => Some((h.unwrap_or_default(), f.unwrap_or_default())),
        };
        if desired == self.header_footer {
            return Vec::new();
        }
        let pkt = match &desired {
            Some((h, f)) => header_footer_packet(self.protocol, &self.ids, h, f),
            None => {
                let empty = Text::new();
                header_footer_packet(self.protocol, &self.ids, &empty, &empty)
            }
        };
        self.header_footer = desired;
        vec![pkt]
    }

    /// Whether a header/footer override is active.
    pub fn header_override(&self) -> bool {
        self.header_footer.is_some()
    }

    /// The full set of shared-tab-list entries this client should see (never includes the
    /// client's own player; the caller filters). Diffs against the last call: adds new ones
    /// (ADD_PLAYER + LISTED + LATENCY + DISPLAY_NAME [+ LIST_ORDER on 1.21.2+]), updates
    /// latency/look of changed ones, removes ones that are gone unless the backend also has
    /// them (then it just stops owning them).
    pub fn set_global(&mut self, wanted: &[Arc<Entry>]) -> Vec<Packet> {
        self.global_gen += 1;
        let cur_gen = self.global_gen;
        let has_order = self.protocol >= p::V1_21_2;

        let mut added: Vec<&Entry> = Vec::new();
        let mut updated: Vec<(u8, &Entry)> = Vec::new();
        let mut removed: Vec<Uuid> = Vec::new();

        for e in wanted {
            if let Some(prev) = self.global_tab.get_mut(&e.uuid) {
                if Arc::ptr_eq(&prev.entry, e) {
                    prev.seen_gen = cur_gen;
                    continue;
                }
                if prev.seen_gen == cur_gen {
                    continue;
                }
                prev.seen_gen = cur_gen;
                let same_props = Arc::ptr_eq(&prev.entry.properties, &e.properties)
                    || prev.entry.properties == e.properties;
                if prev.entry.name != e.name || !same_props {
                    if !self.backend_tab.contains(&e.uuid) {
                        removed.push(e.uuid);
                        added.push(e);
                    } else {
                        let mask = diff_entry_mask(&prev.entry, e, has_order);
                        if mask != 0 {
                            updated.push((mask, e));
                        }
                    }
                    prev.entry = Arc::clone(e);
                } else {
                    let mask = diff_entry_mask(&prev.entry, e, has_order);
                    if mask != 0 {
                        updated.push((mask, e));
                    }
                    // Keep the stored entry in sync (order is ignored before 1.21.2).
                    prev.entry = Arc::clone(e);
                }
            } else {
                if !self.backend_tab.contains(&e.uuid) {
                    added.push(e);
                } else {
                    let mut mask = 0u8;
                    if e.look.display.is_some() {
                        mask |= ACT_DISPLAY_NAME;
                    }
                    if has_order && e.look.order.is_some() {
                        mask |= ACT_LIST_ORDER;
                    }
                    if mask != 0 {
                        updated.push((mask, e));
                    }
                }
                self.global_tab.insert(
                    e.uuid,
                    GlobalEntry {
                        entry: Arc::clone(e),
                        seen_gen: cur_gen,
                    },
                );
            }
        }

        self.global_tab.retain(|uuid, g| {
            if g.seen_gen != cur_gen {
                if !self.backend_tab.contains(uuid) {
                    removed.push(*uuid);
                }
                false
            } else {
                true
            }
        });

        let mut out = Vec::new();
        if !removed.is_empty() {
            out.push(player_info_remove_packet(&self.ids, &removed));
        }
        if !added.is_empty() {
            out.push(player_info_add_packet(self.protocol, &self.ids, &added));
        }
        if !updated.is_empty() {
            push_grouped_updates(self.protocol, &self.ids, &updated, &mut out);
        }
        out
    }

    /// The look of `uuid` changed proxy-wide. Emits any proxy team packets (add, update,
    /// rename, remove) and, if this client has `uuid` in its tab list, an update packet
    /// (`DISPLAY_NAME` [+ `LIST_ORDER` on 1.21.2+]).
    pub fn look_changed(&mut self, uuid: Uuid, look: &Look) -> Vec<Packet> {
        let mut out = Vec::new();
        self.reconcile_team(uuid, look, &mut out);

        if !self.knows(uuid) {
            return out;
        }
        let has_order = self.protocol >= p::V1_21_2;
        let need_tab_pkt = if let Some(g) = self.global_tab.get_mut(&uuid) {
            let disp_changed = g.entry.look.display != look.display;
            let ord_changed = has_order && g.entry.look.order != look.order;
            if g.entry.look != *look {
                Arc::make_mut(&mut g.entry).look = look.clone();
            }
            disp_changed || ord_changed
        } else {
            true
        };
        if need_tab_pkt {
            let mask = ACT_DISPLAY_NAME | if has_order { ACT_LIST_ORDER } else { 0 };
            out.push(player_info_look_packet(
                self.protocol,
                &self.ids,
                mask,
                &[(uuid, look)],
            ));
        }
        out
    }

    /// Reconciles all proxy teams against a full snapshot of `(Uuid, Look)` (e.g. from
    /// [`Looks::all`] for a newly joined client).
    pub fn set_all_looks(&mut self, looks: &[(Uuid, Look)]) -> Vec<Packet> {
        let mut out = Vec::new();
        let mut wanted = HashSet::with_capacity(looks.len());
        for (uuid, look) in looks {
            wanted.insert(*uuid);
            self.reconcile_team(*uuid, look, &mut out);
        }
        let stale: Vec<Uuid> = self
            .teams
            .keys()
            .filter(|u| !wanted.contains(u))
            .copied()
            .collect();
        for uuid in stale {
            if let Some(old) = self.teams.remove(&uuid) {
                out.push(teams::remove_packet(&self.ids, &old.team_name));
            }
        }
        out
    }

    fn reconcile_team(&mut self, uuid: Uuid, look: &Look, out: &mut Vec<Packet>) {
        let desired = desired_team(uuid, look);
        match (self.teams.get(&uuid), desired) {
            (None, None) => {}
            (None, Some(next)) => {
                out.push(teams::add_packet(self.protocol, &self.ids, &next));
                self.teams.insert(uuid, next);
            }
            (Some(old), None) => {
                out.push(teams::remove_packet(&self.ids, &old.team_name));
                self.teams.remove(&uuid);
            }
            (Some(old), Some(next)) => {
                if *old == next {
                    return;
                }
                if old.team_name != next.team_name || old.member != next.member {
                    out.push(teams::remove_packet(&self.ids, &old.team_name));
                    out.push(teams::add_packet(self.protocol, &self.ids, &next));
                } else {
                    out.push(teams::update_packet(self.protocol, &self.ids, &next));
                }
                self.teams.insert(uuid, next);
            }
        }
    }

    /// Whether this client has `uuid` in its tab list.
    pub fn knows(&self, uuid: Uuid) -> bool {
        self.backend_tab.contains(&uuid) || self.global_tab.contains_key(&uuid)
    }

    /// Whether this client has `uuid` in its backend-owned tab list.
    pub fn has_backend_tab(&self, uuid: Uuid) -> bool {
        self.backend_tab.contains(&uuid)
    }

    /// Records that `uuid` was re-added to the backend-owned tab list (e.g. on unvanish).
    pub fn note_backend_tab_added(&mut self, uuid: Uuid) {
        self.backend_tab.insert(uuid);
    }

    /// Hides `uuid` from this client's tab list and proxy nametag teams (e.g. when the player
    /// vanishes). Emits `player_info_remove` if the client knew `uuid`, plus a team removal
    /// packet if a proxy nametag team was active for `uuid`.
    pub fn hide_player_tab(&mut self, uuid: Uuid) -> Vec<Packet> {
        let mut out = Vec::new();
        let was_backend = self.backend_tab.remove(&uuid);
        let was_global = self.global_tab.remove(&uuid).is_some();
        if was_backend || was_global {
            out.push(player_info_remove_packet(&self.ids, &[uuid]));
        }
        if let Some(old) = self.teams.remove(&uuid) {
            out.push(teams::remove_packet(&self.ids, &old.team_name));
        }
        out
    }

    /// Shows, updates (`Some`) or removes (`None`) boss bar `key` (unique per plugin+id; the
    /// implementation picks a stable random UUID per key). Sends only what changed (text,
    /// progress, style/color use the boss bar update actions).
    pub fn set_bar(&mut self, key: &str, bar: Option<Bar>) -> Vec<Packet> {
        let Some(mut bar) = bar else {
            if self.bars.remove(key).is_some() {
                let uuid = self.bar_uuids[key];
                let mut w = Writer::new();
                w.uuid(&uuid).varint(1);
                return vec![w.packet(self.ids.play_cb_boss_bar)];
            }
            return Vec::new();
        };

        bar.progress = clamp_progress(bar.progress);

        let uuid = *self
            .bar_uuids
            .entry(key.to_owned())
            .or_insert_with(Uuid::new_v4);

        let Some(prev) = self.bars.get_mut(key) else {
            let pkt = boss_bar_add_packet(self.protocol, &self.ids, uuid, &bar);
            self.bars.insert(key.to_owned(), bar);
            return vec![pkt];
        };

        let mut out = Vec::new();
        if prev.text != bar.text {
            let mut w = Writer::new();
            w.uuid(&uuid)
                .varint(3)
                .bytes(&bar.text.encode(self.protocol));
            out.push(w.packet(self.ids.play_cb_boss_bar));
        }
        if prev.progress != bar.progress {
            let mut w = Writer::new();
            w.uuid(&uuid).varint(2).bytes(&bar.progress.to_be_bytes());
            out.push(w.packet(self.ids.play_cb_boss_bar));
        }
        if prev.color != bar.color || prev.style != bar.style {
            let mut w = Writer::new();
            w.uuid(&uuid)
                .varint(4)
                .varint(bar.color.wire())
                .varint(bar.style.wire());
            out.push(w.packet(self.ids.play_cb_boss_bar));
        }
        if !out.is_empty() {
            *prev = bar;
        }
        out
    }

    /// Shows/updates (`Some((title, lines))`, at most 15 lines) or removes (`None`) the
    /// proxy sidebar. Uses its own objective name `sweep_sidebar`, display slot 1. Lines are
    /// score holders with display names and a blank number format on 1.20.3+; on 1.20.2
    /// (protocol 764) lines are holder names (legacy `§` text, made unique, max 40 chars) with
    /// visible scores. Scores count down from 15 so lines keep their order. Sends only
    /// changed lines. Removing re-displays the backend's last sidebar objective, if any.
    pub fn set_sidebar(&mut self, sidebar: Option<(Text, Vec<Text>)>) -> Vec<Packet> {
        let Some((title, mut lines)) = sidebar else {
            if self.sidebar.take().is_some() {
                let mut out = vec![objective_remove_packet(&self.ids, SIDEBAR_OBJECTIVE)];
                if let Some(obj) = &self.backend_sidebar_obj {
                    out.push(display_objective_packet(&self.ids, SIDEBAR_SLOT, obj));
                }
                return out;
            }
            return Vec::new();
        };

        lines.truncate(MAX_SIDEBAR_LINES);
        let legacy = self.protocol < p::V1_20_3;

        let Some(prev) = &mut self.sidebar else {
            let legacy_holders = if legacy {
                make_legacy_holders(&lines)
            } else {
                Vec::new()
            };
            let mut out = Vec::with_capacity(lines.len() + 2);
            out.push(objective_set_packet(
                self.protocol,
                &self.ids,
                SIDEBAR_OBJECTIVE,
                0,
                &title,
            ));
            for (i, line) in lines.iter().enumerate() {
                let score = (MAX_SIDEBAR_LINES - i) as i32;
                let pkt = if legacy {
                    score_update_764_packet(
                        &self.ids,
                        &legacy_holders[i],
                        SIDEBAR_OBJECTIVE,
                        Some(score),
                    )
                } else {
                    score_update_modern_packet(
                        self.protocol,
                        &self.ids,
                        SIDEBAR_HOLDERS[i],
                        SIDEBAR_OBJECTIVE,
                        score,
                        line,
                    )
                };
                out.push(pkt);
            }
            out.push(display_objective_packet(
                &self.ids,
                SIDEBAR_SLOT,
                SIDEBAR_OBJECTIVE,
            ));
            self.sidebar = Some(SidebarState {
                title,
                lines,
                legacy_holders,
            });
            return out;
        };

        if prev.title == title && prev.lines == lines {
            return Vec::new();
        }

        let mut out = Vec::new();
        if prev.title != title {
            out.push(objective_set_packet(
                self.protocol,
                &self.ids,
                SIDEBAR_OBJECTIVE,
                2,
                &title,
            ));
            prev.title = title;
        }

        if prev.lines != lines {
            if legacy {
                let new_holders = make_legacy_holders(&lines);
                // Remove replaced or removed holders first so moved strings never collide.
                for (i, old_holder) in prev.legacy_holders.iter().enumerate() {
                    if new_holders.get(i) != Some(old_holder) {
                        out.push(score_update_764_packet(
                            &self.ids,
                            old_holder,
                            SIDEBAR_OBJECTIVE,
                            None,
                        ));
                    }
                }
                for (i, new_holder) in new_holders.iter().enumerate() {
                    if prev.legacy_holders.get(i) != Some(new_holder) {
                        let score = (MAX_SIDEBAR_LINES - i) as i32;
                        out.push(score_update_764_packet(
                            &self.ids,
                            new_holder,
                            SIDEBAR_OBJECTIVE,
                            Some(score),
                        ));
                    }
                }
                prev.legacy_holders = new_holders;
            } else {
                for (i, line) in lines.iter().enumerate() {
                    if prev.lines.get(i) != Some(line) {
                        let score = (MAX_SIDEBAR_LINES - i) as i32;
                        out.push(score_update_modern_packet(
                            self.protocol,
                            &self.ids,
                            SIDEBAR_HOLDERS[i],
                            SIDEBAR_OBJECTIVE,
                            score,
                            line,
                        ));
                    }
                }
                for holder in &SIDEBAR_HOLDERS[lines.len()..prev.lines.len()] {
                    if let Some(reset_id) = self.ids.play_cb_reset_score {
                        out.push(score_reset_modern_packet(
                            reset_id,
                            holder,
                            SIDEBAR_OBJECTIVE,
                        ));
                    }
                }
            }
            prev.lines = lines;
        }

        out
    }

    /// Looks at a clientbound PLAY packet from the backend:
    /// - player info update: remember UUIDs the backend ADDs; for UUIDs with a look
    ///   (`look_of`), `Then` an update re-applying the look (only if the packet set the
    ///   display name/order or added the player).
    /// - player info remove: forget them as backend entries; UUIDs Sweep still shows via
    ///   `set_global` are taken out of the packet (`Replace`, or `Drop` if none left).
    /// - header/footer: `Drop` while a header override is active.
    /// - display objective for the sidebar slot: remember the backend's objective name;
    ///   `Drop` while the proxy sidebar is shown.
    /// - anything else: `Pass`.
    ///
    /// Parse errors: `Pass` (best effort).
    pub fn filter_backend(
        &mut self,
        pk: &Packet,
        look_of: &dyn Fn(Uuid) -> Option<Look>,
    ) -> Filter {
        if pk.id == self.ids.play_cb_player_info_update {
            return self.filter_player_info_update(pk, look_of);
        }
        if pk.id == self.ids.play_cb_player_info_remove {
            return self.filter_player_info_remove(pk);
        }
        if pk.id == self.ids.play_cb_header_footer {
            return if self.header_override() {
                Filter::Drop
            } else {
                Filter::Pass
            };
        }
        if pk.id == self.ids.play_cb_display_objective {
            return self.filter_display_objective(pk);
        }
        if pk.id == self.ids.play_cb_update_objectives {
            self.observe_update_objectives(pk);
            return Filter::Pass;
        }
        if pk.id == self.ids.play_cb_teams {
            return teams::filter_backend(pk, self.protocol, &|member| {
                self.teams.values().any(|t| t.member == member)
            });
        }
        Filter::Pass
    }

    /// Call after the player moved to another backend, once the client is in PLAY on the new
    /// server and after `Leftovers::cleanup` packets were sent. `reset` is true when the
    /// client went through the configuration phase (its tab list, boss bars and scoreboard
    /// are empty), false for a seamless switch (the client kept them, but the cleanup removed
    /// the old backend's tab entries and blanked the header). Forgets backend-owned state
    /// and returns the packets that put everything Sweep owns back on screen exactly once
    /// (never re-create an objective the client still has: that disconnects it).
    pub fn after_switch(&mut self, reset: bool) -> Vec<Packet> {
        // Shared entries the old backend also had were removed by the leftovers cleanup.
        let lost: Vec<Uuid> = if reset {
            Vec::new()
        } else {
            self.global_tab
                .keys()
                .filter(|u| self.backend_tab.contains(u))
                .copied()
                .collect()
        };
        self.backend_tab.clear();
        self.backend_sidebar_obj = None;

        let mut out = Vec::new();
        if let Some((h, f)) = &self.header_footer {
            out.push(header_footer_packet(self.protocol, &self.ids, h, f));
        }
        if !reset {
            if !lost.is_empty() {
                let entries: Vec<&Entry> = lost
                    .iter()
                    .filter_map(|u| self.global_tab.get(u))
                    .map(|g| &*g.entry)
                    .collect();
                out.push(player_info_add_packet(self.protocol, &self.ids, &entries));
            }
            return out;
        }

        if !self.global_tab.is_empty() {
            let entries: Vec<&Entry> = self.global_tab.values().map(|g| &*g.entry).collect();
            out.push(player_info_add_packet(self.protocol, &self.ids, &entries));
        }

        for (key, bar) in &self.bars {
            let uuid = self.bar_uuids[key];
            out.push(boss_bar_add_packet(self.protocol, &self.ids, uuid, bar));
        }

        if let Some(sb) = &self.sidebar {
            let legacy = self.protocol < p::V1_20_3;
            out.push(objective_set_packet(
                self.protocol,
                &self.ids,
                SIDEBAR_OBJECTIVE,
                0,
                &sb.title,
            ));
            for (i, line) in sb.lines.iter().enumerate() {
                let score = (MAX_SIDEBAR_LINES - i) as i32;
                let pkt = if legacy {
                    score_update_764_packet(
                        &self.ids,
                        &sb.legacy_holders[i],
                        SIDEBAR_OBJECTIVE,
                        Some(score),
                    )
                } else {
                    score_update_modern_packet(
                        self.protocol,
                        &self.ids,
                        SIDEBAR_HOLDERS[i],
                        SIDEBAR_OBJECTIVE,
                        score,
                        line,
                    )
                };
                out.push(pkt);
            }
            out.push(display_objective_packet(
                &self.ids,
                SIDEBAR_SLOT,
                SIDEBAR_OBJECTIVE,
            ));
        }

        for team in self.teams.values() {
            out.push(teams::add_packet(self.protocol, &self.ids, team));
        }

        out
    }

    fn filter_player_info_update(
        &mut self,
        pk: &Packet,
        look_of: &dyn Fn(Uuid) -> Option<Look>,
    ) -> Filter {
        let Ok((actions, uuids)) = parse_player_info_update(pk, self.protocol) else {
            return Filter::Pass;
        };
        if actions & ACT_ADD_PLAYER != 0 {
            for &u in &uuids {
                self.backend_tab.insert(u);
            }
        }
        let has_order = self.protocol >= p::V1_21_2;
        let relevant =
            ACT_ADD_PLAYER | ACT_DISPLAY_NAME | if has_order { ACT_LIST_ORDER } else { 0 };
        if actions & relevant == 0 {
            return Filter::Pass;
        }

        let mut packets = Vec::new();
        for u in uuids {
            let Some(look) = look_of(u) else {
                continue;
            };
            let mut mask = 0u8;
            if look.display.is_some() {
                mask |= ACT_DISPLAY_NAME;
            }
            if has_order && look.order.is_some() {
                mask |= ACT_LIST_ORDER;
            }
            if mask != 0 {
                packets.push(player_info_look_packet(
                    self.protocol,
                    &self.ids,
                    mask,
                    &[(u, &look)],
                ));
            }
        }
        if packets.is_empty() {
            Filter::Pass
        } else {
            Filter::Then(packets)
        }
    }

    fn filter_player_info_remove(&mut self, pk: &Packet) -> Filter {
        let Ok(uuids) = parse_player_info_remove(pk) else {
            return Filter::Pass;
        };
        for u in &uuids {
            self.backend_tab.remove(u);
        }
        if !uuids.iter().any(|u| self.global_tab.contains_key(u)) {
            return Filter::Pass;
        }
        let kept: Vec<Uuid> = uuids
            .into_iter()
            .filter(|u| !self.global_tab.contains_key(u))
            .collect();
        if kept.is_empty() {
            Filter::Drop
        } else {
            Filter::Replace(vec![player_info_remove_packet(&self.ids, &kept)])
        }
    }

    fn filter_display_objective(&mut self, pk: &Packet) -> Filter {
        let mut r = pk.reader();
        let Ok(slot) = r.varint() else {
            return Filter::Pass;
        };
        let Ok(name) = r.string(32767) else {
            return Filter::Pass;
        };
        if slot == SIDEBAR_SLOT {
            self.backend_sidebar_obj = if name.is_empty() { None } else { Some(name) };
            if self.sidebar.is_some() {
                return Filter::Drop;
            }
        }
        Filter::Pass
    }

    fn observe_update_objectives(&mut self, pk: &Packet) {
        let mut r = pk.reader();
        let Ok(name) = r.string(32767) else {
            return;
        };
        let Ok(mode) = r.bytes(1).map(|b| b[0] as i8) else {
            return;
        };
        if mode == 1 && self.backend_sidebar_obj.as_deref() == Some(name.as_str()) {
            self.backend_sidebar_obj = None;
        }
    }
}

fn desired_team(uuid: Uuid, look: &Look) -> Option<teams::TeamEntry> {
    if look.tag.is_none() && look.order.is_none() {
        return None;
    }
    let member = look.name.as_ref().filter(|n| !n.is_empty())?.clone();
    Some(teams::TeamEntry {
        team_name: teams::team_name(uuid, look.order),
        member,
        tag: look.tag.clone().unwrap_or_default(),
    })
}

fn clamp_progress(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) }
}

fn diff_entry_mask(prev: &Entry, next: &Entry, has_order: bool) -> u8 {
    let mut mask = 0u8;
    if prev.latency != next.latency {
        mask |= ACT_LATENCY;
    }
    if prev.look.display != next.look.display {
        mask |= ACT_DISPLAY_NAME;
    }
    if has_order && prev.look.order != next.look.order {
        mask |= ACT_LIST_ORDER;
    }
    mask
}

fn header_footer_packet(protocol: i32, ids: &Ids, header: &Text, footer: &Text) -> Packet {
    let mut w = Writer::new();
    w.bytes(&header.encode(protocol))
        .bytes(&footer.encode(protocol));
    w.packet(ids.play_cb_header_footer)
}

pub(crate) fn player_info_remove_packet(ids: &Ids, uuids: &[Uuid]) -> Packet {
    let mut w = Writer::new();
    w.varint(uuids.len() as i32);
    for u in uuids {
        w.uuid(u);
    }
    w.packet(ids.play_cb_player_info_remove)
}

pub(crate) fn player_info_add_packet(protocol: i32, ids: &Ids, entries: &[&Entry]) -> Packet {
    let has_order = protocol >= p::V1_21_2;
    let actions = ACT_ADD_PLAYER
        | ACT_GAME_MODE
        | ACT_LISTED
        | ACT_LATENCY
        | ACT_DISPLAY_NAME
        | if has_order { ACT_LIST_ORDER } else { 0 };
    let mut w = Writer::new();
    w.0.push(actions);
    w.varint(entries.len() as i32);
    for e in entries {
        w.uuid(&e.uuid);
        w.string(&e.name);
        w.varint(e.properties.len() as i32);
        for prop in e.properties.iter() {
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
        w.varint(0); // survival
        w.bool(true); // listed
        w.varint(e.latency);
        write_opt_display(&mut w, protocol, e.look.display.as_ref());
        if has_order {
            w.varint(e.look.order.unwrap_or(0));
        }
    }
    w.packet(ids.play_cb_player_info_update)
}

fn push_grouped_updates(protocol: i32, ids: &Ids, updates: &[(u8, &Entry)], out: &mut Vec<Packet>) {
    // Group by action bitmask in deterministic order of first appearance.
    let mut seen_masks: Vec<u8> = Vec::new();
    for &(mask, _) in updates {
        if !seen_masks.contains(&mask) {
            seen_masks.push(mask);
        }
    }
    for mask in seen_masks {
        let count = updates.iter().filter(|&&(m, _)| m == mask).count();
        let mut w = Writer::new();
        w.0.push(mask);
        w.varint(count as i32);
        for &(m, e) in updates {
            if m != mask {
                continue;
            }
            w.uuid(&e.uuid);
            if mask & ACT_LATENCY != 0 {
                w.varint(e.latency);
            }
            if mask & ACT_DISPLAY_NAME != 0 {
                write_opt_display(&mut w, protocol, e.look.display.as_ref());
            }
            if mask & ACT_LIST_ORDER != 0 {
                w.varint(e.look.order.unwrap_or(0));
            }
        }
        out.push(w.packet(ids.play_cb_player_info_update));
    }
}

fn player_info_look_packet(
    protocol: i32,
    ids: &Ids,
    mask: u8,
    entries: &[(Uuid, &Look)],
) -> Packet {
    let mut w = Writer::new();
    w.0.push(mask);
    w.varint(entries.len() as i32);
    for &(uuid, look) in entries {
        w.uuid(&uuid);
        if mask & ACT_DISPLAY_NAME != 0 {
            write_opt_display(&mut w, protocol, look.display.as_ref());
        }
        if mask & ACT_LIST_ORDER != 0 {
            w.varint(look.order.unwrap_or(0));
        }
    }
    w.packet(ids.play_cb_player_info_update)
}

fn write_opt_display(w: &mut Writer, protocol: i32, display: Option<&Text>) {
    match display {
        Some(t) => {
            w.bool(true).bytes(&t.encode(protocol));
        }
        None => {
            w.bool(false);
        }
    }
}

fn boss_bar_add_packet(protocol: i32, ids: &Ids, uuid: Uuid, bar: &Bar) -> Packet {
    let mut w = Writer::new();
    w.uuid(&uuid)
        .varint(0)
        .bytes(&bar.text.encode(protocol))
        .bytes(&bar.progress.to_be_bytes())
        .varint(bar.color.wire())
        .varint(bar.style.wire());
    w.0.push(0); // flags
    w.packet(ids.play_cb_boss_bar)
}

fn objective_set_packet(protocol: i32, ids: &Ids, name: &str, mode: i8, title: &Text) -> Packet {
    let mut w = Writer::new();
    w.string(name);
    w.0.push(mode as u8);
    w.bytes(&title.encode(protocol)).varint(0); // render type: integer
    if protocol >= p::V1_20_3 {
        w.bool(true).varint(0); // blank number format
    }
    w.packet(ids.play_cb_update_objectives)
}

fn objective_remove_packet(ids: &Ids, name: &str) -> Packet {
    let mut w = Writer::new();
    w.string(name);
    w.0.push(1);
    w.packet(ids.play_cb_update_objectives)
}

fn display_objective_packet(ids: &Ids, slot: i32, name: &str) -> Packet {
    let mut w = Writer::new();
    w.varint(slot).string(name);
    w.packet(ids.play_cb_display_objective)
}

fn score_update_modern_packet(
    protocol: i32,
    ids: &Ids,
    holder: &str,
    objective: &str,
    value: i32,
    display: &Text,
) -> Packet {
    let mut w = Writer::new();
    w.string(holder)
        .string(objective)
        .varint(value)
        .bool(true)
        .bytes(&display.encode(protocol))
        .bool(true)
        .varint(0); // blank number format
    w.packet(ids.play_cb_update_score)
}

fn score_reset_modern_packet(reset_id: i32, holder: &str, objective: &str) -> Packet {
    let mut w = Writer::new();
    w.string(holder).bool(true).string(objective);
    w.packet(reset_id)
}

fn score_update_764_packet(ids: &Ids, holder: &str, objective: &str, value: Option<i32>) -> Packet {
    let mut w = Writer::new();
    w.string(holder);
    match value {
        Some(v) => {
            w.varint(0).string(objective).varint(v);
        }
        None => {
            w.varint(1).string(objective);
        }
    }
    w.packet(ids.play_cb_update_score)
}

fn parse_player_info_update(pk: &Packet, protocol: i32) -> Result<(u8, Vec<Uuid>)> {
    let mut r = pk.reader();
    let actions = r.bytes(1)?[0];
    let count = r.varint()?;
    ensure!(count >= 0, "negative player info count");
    let mut uuids = Vec::new();
    for _ in 0..count {
        uuids.push(r.uuid()?);
        skip_player_actions(&mut r, actions, protocol)?;
    }
    Ok((actions, uuids))
}

fn parse_player_info_remove(pk: &Packet) -> Result<Vec<Uuid>> {
    let mut r = pk.reader();
    let count = r.varint()?;
    ensure!(count >= 0, "negative player info remove count");
    let mut uuids = Vec::new();
    for _ in 0..count {
        uuids.push(r.uuid()?);
    }
    Ok(uuids)
}

fn skip_player_actions(r: &mut Reader<'_>, actions: u8, protocol: i32) -> Result<()> {
    let has = |bit: u8| actions & (1 << bit) != 0;
    if has(0) {
        r.string(16)?;
        let props = r.varint()?;
        ensure!(props >= 0, "negative property count");
        for _ in 0..props {
            r.string(64)?;
            r.string(32767)?;
            if r.bool()? {
                r.string(1024)?;
            }
        }
    }
    if has(1) && r.bool()? {
        r.uuid()?;
        r.i64()?;
        r.byte_array(512)?;
        r.byte_array(4096)?;
    }
    if has(2) {
        r.varint()?;
    }
    if has(3) {
        r.bool()?;
    }
    if has(4) {
        r.varint()?;
    }
    if has(5) && r.bool()? {
        skip_component(r, protocol)?;
    }
    if has(6) {
        r.varint()?;
    }
    if has(7) {
        r.bool()?;
    }
    Ok(())
}

fn make_legacy_holders(lines: &[Text]) -> Vec<String> {
    let mut used = HashSet::with_capacity(lines.len());
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        let legacy = text_to_legacy(line);
        let mut candidate = truncate_legacy(&legacy, 40);
        if !used.insert(candidate.clone()) {
            let base = truncate_legacy(&legacy, 38);
            for code in b"0123456789abcdef" {
                let mut alt = base.clone();
                alt.push('§');
                alt.push(*code as char);
                if used.insert(alt.clone()) {
                    candidate = alt;
                    break;
                }
            }
        }
        out.push(candidate);
    }
    out
}

fn truncate_legacy(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if out.ends_with('§') {
        out.pop();
    }
    out
}

fn text_to_legacy(text: &Text) -> String {
    let json_str = text.to_json(p::V1_20_2);
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&json_str) else {
        return json_str;
    };
    let mut out = String::new();
    let mut state = LegacyStyle::default();
    walk_legacy_json(&val, None, false, &mut state, &mut out);
    out
}

#[derive(Default)]
struct LegacyStyle {
    color: Option<char>,
    bold: bool,
}

fn walk_legacy_json(
    v: &serde_json::Value,
    inherited_color: Option<char>,
    inherited_bold: bool,
    active: &mut LegacyStyle,
    out: &mut String,
) {
    match v {
        serde_json::Value::String(s) => {
            if !s.is_empty() {
                apply_legacy_style(inherited_color, inherited_bold, active, out);
                out.push_str(s);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                walk_legacy_json(item, inherited_color, inherited_bold, active, out);
            }
        }
        serde_json::Value::Object(obj) => {
            let color = obj
                .get("color")
                .and_then(|c| c.as_str())
                .and_then(color_name_to_code)
                .or(inherited_color);
            let bold = obj
                .get("bold")
                .and_then(|b| b.as_bool())
                .unwrap_or(inherited_bold);
            if let Some(t) = obj.get("text").and_then(|t| t.as_str())
                && !t.is_empty()
            {
                apply_legacy_style(color, bold, active, out);
                out.push_str(t);
            }
            if let Some(extra) = obj.get("extra") {
                walk_legacy_json(extra, color, bold, active, out);
            }
        }
        _ => {}
    }
}

fn apply_legacy_style(color: Option<char>, bold: bool, active: &mut LegacyStyle, out: &mut String) {
    let target_color = color.unwrap_or('f');
    let need_reset = active.bold && !bold;
    let color_changed =
        active.color != Some(target_color) && !(active.color.is_none() && target_color == 'f');
    if need_reset || color_changed {
        out.push('§');
        out.push(target_color);
        active.color = Some(target_color);
        active.bold = false;
    } else if active.color.is_none() {
        active.color = Some('f');
    }
    if bold && !active.bold {
        out.push_str("§l");
        active.bold = true;
    }
}

fn color_name_to_code(name: &str) -> Option<char> {
    match name {
        "black" => Some('0'),
        "dark_blue" => Some('1'),
        "dark_green" => Some('2'),
        "dark_aqua" => Some('3'),
        "dark_red" => Some('4'),
        "dark_purple" => Some('5'),
        "gold" => Some('6'),
        "gray" => Some('7'),
        "dark_gray" => Some('8'),
        "blue" => Some('9'),
        "green" => Some('a'),
        "aqua" => Some('b'),
        "red" => Some('c'),
        "light_purple" => Some('d'),
        "yellow" => Some('e'),
        "white" => Some('f'),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages;
    use crate::versions::ids;

    fn read_component(r: &mut Reader<'_>, protocol: i32) {
        skip_component(r, protocol).unwrap();
    }

    fn read_f32(r: &mut Reader<'_>) -> f32 {
        f32::from_be_bytes(r.bytes(4).unwrap().try_into().unwrap())
    }

    fn entry(id: u128, name: &str, latency: i32, look: Look) -> Arc<Entry> {
        Arc::new(Entry {
            uuid: Uuid::from_u128(id),
            name: name.to_owned(),
            properties: Arc::new(vec![Property {
                name: "textures".into(),
                value: "val".into(),
                signature: Some("sig".into()),
            }]),
            latency,
            look,
        })
    }

    #[test]
    fn looks_and_parsers_work() {
        let looks = Looks::default();
        let u = Uuid::from_u128(1);
        assert!(!looks.set(u, Look::default()));
        assert!(looks.get(u).is_none());

        let look = Look {
            display: Some(Text::new().push("Admin", "red")),
            order: Some(10),
            ..Default::default()
        };
        assert!(looks.set(u, look.clone()));
        assert!(!looks.set(u, look.clone())); // unchanged
        assert_eq!(looks.get(u), Some(look));

        assert!(looks.set(u, Look::default())); // removes
        assert!(looks.get(u).is_none());
        assert!(!looks.set(u, Look::default()));

        assert!(looks.set(
            u,
            Look {
                display: None,
                order: Some(1),
                ..Default::default()
            }
        ));
        looks.remove(u);
        assert!(looks.get(u).is_none());

        assert_eq!(BarColor::parse("pink"), Some(BarColor::Pink));
        assert_eq!(BarColor::parse("white"), Some(BarColor::White));
        assert_eq!(BarColor::parse("unknown"), None);
        assert_eq!(BarStyle::parse("progress"), Some(BarStyle::Progress));
        assert_eq!(BarStyle::parse("notched_20"), Some(BarStyle::Notched20));
        assert_eq!(BarStyle::parse("invalid"), None);
    }

    #[test]
    fn player_info_roundtrip_and_diff_across_versions() {
        for pr in [764, 768, 769, 774] {
            let ids = ids(pr).unwrap();
            let mut v = View::new(pr, ids);

            let e1 = entry(
                10,
                "Alice",
                25,
                Look {
                    display: Some(Text::new().push("Alice", "aqua")),
                    order: Some(42),
                    ..Default::default()
                },
            );
            let e2 = entry(20, "Bob", 50, Look::default());

            let pkts = v.set_global(&[e1.clone(), e2.clone()]);
            assert_eq!(pkts.len(), 1);
            assert_eq!(pkts[0].id, ids.play_cb_player_info_update);

            let mut r = pkts[0].reader();
            let actions = r.bytes(1).unwrap()[0];
            let expected_actions = if pr >= 768 {
                0x01 | 0x04 | 0x08 | 0x10 | 0x20 | 0x40
            } else {
                0x01 | 0x04 | 0x08 | 0x10 | 0x20
            };
            assert_eq!(actions, expected_actions);
            assert_eq!(actions & 0x80, 0); // SHOW_HAT never set
            assert_eq!(r.varint().unwrap(), 2);

            // Entry 1
            assert_eq!(r.uuid().unwrap(), e1.uuid);
            assert_eq!(r.string(16).unwrap(), "Alice");
            assert_eq!(r.varint().unwrap(), 1);
            assert_eq!(r.string(64).unwrap(), "textures");
            assert_eq!(r.string(32767).unwrap(), "val");
            assert!(r.bool().unwrap());
            assert_eq!(r.string(1024).unwrap(), "sig");
            assert_eq!(r.varint().unwrap(), 0); // survival
            assert!(r.bool().unwrap()); // listed
            assert_eq!(r.varint().unwrap(), 25); // latency
            assert!(r.bool().unwrap()); // has display name
            read_component(&mut r, pr);
            if pr >= 768 {
                assert_eq!(r.varint().unwrap(), 42);
            }

            // Entry 2 (display None -> bool false)
            assert_eq!(r.uuid().unwrap(), e2.uuid);
            assert_eq!(r.string(16).unwrap(), "Bob");
            assert_eq!(r.varint().unwrap(), 1);
            assert_eq!(r.string(64).unwrap(), "textures");
            assert_eq!(r.string(32767).unwrap(), "val");
            assert!(r.bool().unwrap());
            assert_eq!(r.string(1024).unwrap(), "sig");
            assert_eq!(r.varint().unwrap(), 0);
            assert!(r.bool().unwrap());
            assert_eq!(r.varint().unwrap(), 50);
            assert!(!r.bool().unwrap()); // DISPLAY_NAME false
            if pr >= 768 {
                assert_eq!(r.varint().unwrap(), 0);
            }
            assert!(r.remaining().is_empty());

            // Second identical call returns no packets.
            assert!(v.set_global(&[e1.clone(), e2.clone()]).is_empty());

            // Order-only change on 764 produces no packets; on >= 768 sends LIST_ORDER only.
            let mut e2_ordered = e2.clone();
            Arc::make_mut(&mut e2_ordered).look.order = Some(99);
            let pkts = v.set_global(&[e1.clone(), e2_ordered.clone()]);
            if pr < 768 {
                assert!(pkts.is_empty());
            } else {
                assert_eq!(pkts.len(), 1);
                let mut r = pkts[0].reader();
                assert_eq!(r.bytes(1).unwrap()[0], 0x40);
                assert_eq!(r.varint().unwrap(), 1);
                assert_eq!(r.uuid().unwrap(), e2.uuid);
                assert_eq!(r.varint().unwrap(), 99);
                assert!(r.remaining().is_empty());
            }

            // Remove e2 -> Player Info Remove.
            let pkts = v.set_global(std::slice::from_ref(&e1));
            assert_eq!(pkts.len(), 1);
            assert_eq!(pkts[0].id, ids.play_cb_player_info_remove);
            let mut r = pkts[0].reader();
            assert_eq!(r.varint().unwrap(), 1);
            assert_eq!(r.uuid().unwrap(), e2.uuid);
            assert!(r.remaining().is_empty());
        }
    }

    #[test]
    fn header_footer_and_boss_bar_roundtrip_and_diff() {
        for pr in [764, 768, 769, 774] {
            let ids = ids(pr).unwrap();
            let mut v = View::new(pr, ids);

            assert!(!v.header_override());
            assert!(v.set_header_footer(None, None).is_empty());

            let h = Text::new().push("Header", "aqua");
            let f = Text::new().push("Footer", "gray");
            let pkts = v.set_header_footer(Some(h.clone()), Some(f.clone()));
            assert_eq!(pkts.len(), 1);
            assert_eq!(pkts[0].id, ids.play_cb_header_footer);
            assert!(v.header_override());
            let mut r = pkts[0].reader();
            read_component(&mut r, pr);
            read_component(&mut r, pr);
            assert!(r.remaining().is_empty());

            assert!(v.set_header_footer(Some(h), Some(f)).is_empty());

            let pkts = v.set_header_footer(None, None);
            assert_eq!(pkts.len(), 1);
            assert!(!v.header_override());

            // Boss bar add, diff, clamp, remove
            let bar = Bar {
                text: Text::new().push("Welcome", "yellow"),
                progress: 1.5, // clamps to 1.0
                color: BarColor::Yellow,
                style: BarStyle::Notched10,
            };
            let pkts = v.set_bar("p:news", Some(bar.clone()));
            assert_eq!(pkts.len(), 1);
            assert_eq!(pkts[0].id, ids.play_cb_boss_bar);
            let mut r = pkts[0].reader();
            let bar_uuid = r.uuid().unwrap();
            assert_eq!(r.varint().unwrap(), 0); // add
            read_component(&mut r, pr);
            assert_eq!(read_f32(&mut r), 1.0);
            assert_eq!(r.varint().unwrap(), 4); // yellow
            assert_eq!(r.varint().unwrap(), 2); // notched_10
            assert_eq!(r.bytes(1).unwrap()[0], 0);
            assert!(r.remaining().is_empty());

            assert!(v.set_bar("p:news", Some(bar.clone())).is_empty());

            // Update only progress
            let mut bar2 = bar.clone();
            bar2.progress = -0.2; // clamps to 0.0
            let pkts = v.set_bar("p:news", Some(bar2.clone()));
            assert_eq!(pkts.len(), 1);
            let mut r = pkts[0].reader();
            assert_eq!(r.uuid().unwrap(), bar_uuid);
            assert_eq!(r.varint().unwrap(), 2); // health
            assert_eq!(read_f32(&mut r), 0.0);
            assert!(r.remaining().is_empty());

            // Update text and style
            let mut bar3 = bar2.clone();
            bar3.text = Text::new().push("Updated", "green");
            bar3.color = BarColor::Purple;
            let pkts = v.set_bar("p:news", Some(bar3));
            assert_eq!(pkts.len(), 2);
            let mut r0 = pkts[0].reader();
            assert_eq!(r0.uuid().unwrap(), bar_uuid);
            assert_eq!(r0.varint().unwrap(), 3); // title
            read_component(&mut r0, pr);
            assert!(r0.remaining().is_empty());
            let mut r1 = pkts[1].reader();
            assert_eq!(r1.uuid().unwrap(), bar_uuid);
            assert_eq!(r1.varint().unwrap(), 4); // style
            assert_eq!(r1.varint().unwrap(), 5); // purple
            assert_eq!(r1.varint().unwrap(), 2); // notched_10
            assert!(r1.remaining().is_empty());

            // Remove
            let pkts = v.set_bar("p:news", None);
            assert_eq!(pkts.len(), 1);
            let mut r = pkts[0].reader();
            assert_eq!(r.uuid().unwrap(), bar_uuid);
            assert_eq!(r.varint().unwrap(), 1);
            assert!(r.remaining().is_empty());
            assert!(v.set_bar("p:news", None).is_empty());
        }
    }

    #[test]
    fn sidebar_764_and_modern_roundtrip_and_diff() {
        // 764 (1.20.2): legacy holder names, max 40 chars, unique, visible scores
        let ids764 = ids(764).unwrap();
        let mut v764 = View::new(764, ids764);
        let long_line = messages::legacy(&format!("&a{}", "x".repeat(50)));
        let lines = vec![
            messages::legacy("&eLine 1"),
            Text::new(), // blank
            Text::new(), // duplicate blank -> must be made unique
            long_line,
        ];
        let pkts = v764.set_sidebar(Some((messages::legacy("&b&lTITLE"), lines.clone())));
        // 1 create objective + 4 scores + 1 display objective
        assert_eq!(pkts.len(), 6);
        assert_eq!(pkts[0].id, ids764.play_cb_update_objectives);
        let mut r = pkts[0].reader();
        assert_eq!(r.string(32767).unwrap(), "sweep_sidebar");
        assert_eq!(r.bytes(1).unwrap()[0], 0); // create
        read_component(&mut r, 764);
        assert_eq!(r.varint().unwrap(), 0); // integer
        assert!(r.remaining().is_empty()); // no number format on 764

        let mut seen_holders = HashSet::new();
        for (idx, p) in pkts[1..5].iter().enumerate() {
            assert_eq!(p.id, ids764.play_cb_update_score);
            let mut r = p.reader();
            let holder = r.string(40).unwrap();
            assert!(holder.chars().count() <= 40);
            assert!(seen_holders.insert(holder));
            assert_eq!(r.varint().unwrap(), 0); // update
            assert_eq!(r.string(32767).unwrap(), "sweep_sidebar");
            assert_eq!(r.varint().unwrap(), (15 - idx) as i32);
            assert!(r.remaining().is_empty());
        }

        let mut r = pkts[5].reader();
        assert_eq!(pkts[5].id, ids764.play_cb_display_objective);
        assert_eq!(r.varint().unwrap(), 1);
        assert_eq!(r.string(32767).unwrap(), "sweep_sidebar");
        assert!(r.remaining().is_empty());

        // Second identical call emits nothing.
        assert!(
            v764.set_sidebar(Some((messages::legacy("&b&lTITLE"), lines.clone())))
                .is_empty()
        );

        // Changing only line 2 removes old line 2 holder and adds new line 2 holder.
        let mut lines2 = lines;
        lines2[2] = messages::legacy("&cChanged");
        let pkts = v764.set_sidebar(Some((messages::legacy("&b&lTITLE"), lines2)));
        assert_eq!(pkts.len(), 2);
        let mut r0 = pkts[0].reader();
        let _old_h = r0.string(40).unwrap();
        assert_eq!(r0.varint().unwrap(), 1); // remove
        assert_eq!(r0.string(32767).unwrap(), "sweep_sidebar");
        assert!(r0.remaining().is_empty());
        let mut r1 = pkts[1].reader();
        assert_eq!(r1.string(40).unwrap(), "§cChanged");
        assert_eq!(r1.varint().unwrap(), 0); // update
        assert_eq!(r1.string(32767).unwrap(), "sweep_sidebar");
        assert_eq!(r1.varint().unwrap(), 13);
        assert!(r1.remaining().is_empty());

        // Modern protocols (768, 769, 774)
        for pr in [768, 769, 774] {
            let ids = ids(pr).unwrap();
            let mut v = View::new(pr, ids);
            let lines = vec![
                Text::new().push("Top", "gold"),
                Text::new().push("Mid", "gray"),
                Text::new().push("Bot", "white"),
            ];
            let pkts = v.set_sidebar(Some((Text::new().bold("NET", "aqua"), lines.clone())));
            assert_eq!(pkts.len(), 5);

            // Check objective create
            let mut r = pkts[0].reader();
            assert_eq!(pkts[0].id, ids.play_cb_update_objectives);
            assert_eq!(r.string(32767).unwrap(), "sweep_sidebar");
            assert_eq!(r.bytes(1).unwrap()[0], 0);
            read_component(&mut r, pr);
            assert_eq!(r.varint().unwrap(), 0);
            assert!(r.bool().unwrap()); // has number format
            assert_eq!(r.varint().unwrap(), 0); // blank
            assert!(r.remaining().is_empty());

            // Check score packet
            let mut r = pkts[1].reader();
            assert_eq!(pkts[1].id, ids.play_cb_update_score);
            assert_eq!(r.string(32767).unwrap(), "l0");
            assert_eq!(r.string(32767).unwrap(), "sweep_sidebar");
            assert_eq!(r.varint().unwrap(), 15);
            assert!(r.bool().unwrap()); // has display_name
            read_component(&mut r, pr);
            assert!(r.bool().unwrap()); // has number_format
            assert_eq!(r.varint().unwrap(), 0); // blank
            assert!(r.remaining().is_empty());

            // Identical call -> empty
            assert!(
                v.set_sidebar(Some((Text::new().bold("NET", "aqua"), lines)))
                    .is_empty()
            );

            // Shrink to 1 line + change title -> update objective (mode 2) + 2 reset scores
            let pkts = v.set_sidebar(Some((
                Text::new().bold("NEW", "green"),
                vec![Text::new().push("Top", "gold")],
            )));
            assert_eq!(pkts.len(), 3);
            assert_eq!(pkts[0].id, ids.play_cb_update_objectives);
            let mut r = pkts[0].reader();
            assert_eq!(r.string(32767).unwrap(), "sweep_sidebar");
            assert_eq!(r.bytes(1).unwrap()[0], 2); // update

            let reset_id = ids.play_cb_reset_score.unwrap();
            assert_eq!(pkts[1].id, reset_id);
            let mut r = pkts[1].reader();
            assert_eq!(r.string(32767).unwrap(), "l1");
            assert!(r.bool().unwrap());
            assert_eq!(r.string(32767).unwrap(), "sweep_sidebar");
            assert!(r.remaining().is_empty());

            assert_eq!(pkts[2].id, reset_id);
        }
    }

    #[test]
    fn filter_backend_handles_remove_header_sidebar_and_looks() {
        let pr = 774;
        let ids = ids(pr).unwrap();
        let mut v = View::new(pr, ids);

        let global_u = Uuid::from_u128(1);
        let backend_u = Uuid::from_u128(2);
        v.set_global(&[entry(global_u.as_u128(), "Global", 10, Look::default())]);
        assert!(v.knows(global_u));
        assert!(!v.knows(backend_u));

        // Backend removes both global_u and backend_u -> Replace keeping only backend_u
        let mut w = Writer::new();
        w.varint(2).uuid(&global_u).uuid(&backend_u);
        let remove_both = w.packet(ids.play_cb_player_info_remove);
        match v.filter_backend(&remove_both, &|_| None) {
            Filter::Replace(pkts) => {
                assert_eq!(pkts.len(), 1);
                let mut r = pkts[0].reader();
                assert_eq!(r.varint().unwrap(), 1);
                assert_eq!(r.uuid().unwrap(), backend_u);
                assert!(r.remaining().is_empty());
            }
            other => panic!("expected Replace, got {other:?}"),
        }

        // Backend removes only global_u -> Drop
        let mut w = Writer::new();
        w.varint(1).uuid(&global_u);
        let remove_global = w.packet(ids.play_cb_player_info_remove);
        assert!(matches!(
            v.filter_backend(&remove_global, &|_| None),
            Filter::Drop
        ));

        // Backend adds backend_u with look -> remembers backend_u and returns Then
        let mut w = Writer::new();
        w.0.push(ACT_ADD_PLAYER | ACT_LISTED);
        w.varint(1).uuid(&backend_u).string("Backend").varint(0);
        w.bool(true);
        let add_backend = w.packet(ids.play_cb_player_info_update);
        let look = Look {
            display: Some(Text::new().push("[VIP] Backend", "green")),
            order: Some(50),
            ..Default::default()
        };
        match v.filter_backend(&add_backend, &|u| (u == backend_u).then(|| look.clone())) {
            Filter::Then(pkts) => {
                assert_eq!(pkts.len(), 1);
                let mut r = pkts[0].reader();
                assert_eq!(r.bytes(1).unwrap()[0], ACT_DISPLAY_NAME | ACT_LIST_ORDER);
                assert_eq!(r.varint().unwrap(), 1);
                assert_eq!(r.uuid().unwrap(), backend_u);
                assert!(r.bool().unwrap());
                read_component(&mut r, pr);
                assert_eq!(r.varint().unwrap(), 50);
            }
            other => panic!("expected Then, got {other:?}"),
        }
        assert!(v.knows(backend_u));

        // Latency-only update does NOT re-apply look
        let mut w = Writer::new();
        w.0.push(ACT_LATENCY);
        w.varint(1).uuid(&backend_u).varint(30);
        let lat_pkt = w.packet(ids.play_cb_player_info_update);
        assert!(matches!(
            v.filter_backend(&lat_pkt, &|_| Some(look.clone())),
            Filter::Pass
        ));

        // If backend also adds global_u and set_global later drops global_u, don't remove it!
        let mut w = Writer::new();
        w.0.push(ACT_ADD_PLAYER);
        w.varint(1).uuid(&global_u).string("Global").varint(0);
        v.filter_backend(&w.packet(ids.play_cb_player_info_update), &|_| None);
        assert!(v.set_global(&[]).is_empty());
        assert!(v.knows(global_u));

        // Header/footer dropped while override active
        let hf_pkt = header_footer_packet(pr, &ids, &Text::new(), &Text::new());
        assert!(matches!(v.filter_backend(&hf_pkt, &|_| None), Filter::Pass));
        v.set_header_footer(Some(Text::new().push("H", "aqua")), None);
        assert!(matches!(v.filter_backend(&hf_pkt, &|_| None), Filter::Drop));

        // Display objective for sidebar slot dropped while proxy sidebar shown and re-displayed after removal
        v.set_sidebar(Some((Text::new().push("Proxy", "aqua"), vec![])));
        let backend_disp = display_objective_packet(&ids, 1, "backend_sb");
        assert!(matches!(
            v.filter_backend(&backend_disp, &|_| None),
            Filter::Drop
        ));

        let pkts = v.set_sidebar(None);
        assert_eq!(pkts.len(), 2);
        assert_eq!(pkts[0].id, ids.play_cb_update_objectives);
        let mut r = pkts[0].reader();
        assert_eq!(r.string(32767).unwrap(), "sweep_sidebar");
        assert_eq!(r.bytes(1).unwrap()[0], 1); // remove

        assert_eq!(pkts[1].id, ids.play_cb_display_objective);
        let mut r = pkts[1].reader();
        assert_eq!(r.varint().unwrap(), 1);
        assert_eq!(r.string(32767).unwrap(), "backend_sb");
    }

    #[test]
    fn seamless_switch_re_adds_shared_entries_the_old_backend_also_had() {
        let protocol = 774;
        let ids = ids(protocol).unwrap();
        let mut v = View::new(protocol, ids);
        let both = Uuid::from_u128(7);

        // The backend lists `both`, and Sweep also shares it.
        let mut w = Writer::new();
        w.0.push(ACT_ADD_PLAYER | ACT_LISTED);
        w.varint(1).uuid(&both).string("Both").varint(0);
        w.bool(true);
        let add = w.packet(ids.play_cb_player_info_update);
        let _ = v.filter_backend(&add, &|_| None);
        assert!(
            v.set_global(&[entry(7, "Both", 5, Look::default())])
                .is_empty()
        );

        // Seamless switch: the leftovers cleanup removed it, so it must come back.
        let pkts = v.after_switch(false);
        let adds: Vec<&Packet> = pkts
            .iter()
            .filter(|p| p.id == ids.play_cb_player_info_update)
            .collect();
        assert_eq!(adds.len(), 1);
        let mut r = adds[0].reader();
        assert_ne!(r.bytes(1).unwrap()[0] & ACT_ADD_PLAYER, 0);
        assert_eq!(r.varint().unwrap(), 1);
        assert_eq!(r.uuid().unwrap(), both);

        // Unchanged next tick: nothing more to send.
        assert!(
            v.set_global(&[entry(7, "Both", 5, Look::default())])
                .is_empty()
        );
    }

    #[test]
    fn after_switch_reset_vs_seamless() {
        let pr = 774;
        let ids = ids(pr).unwrap();
        let mut v = View::new(pr, ids);

        let backend_u = Uuid::from_u128(99);
        let mut w = Writer::new();
        w.0.push(ACT_ADD_PLAYER);
        w.varint(1).uuid(&backend_u).string("B").varint(0);
        v.filter_backend(&w.packet(ids.play_cb_player_info_update), &|_| None);
        assert!(v.knows(backend_u));

        v.set_header_footer(Some(Text::new().push("H", "aqua")), None);
        v.set_global(&[entry(1, "G", 10, Look::default())]);
        v.set_bar(
            "b",
            Some(Bar {
                text: Text::new().push("Bar", "green"),
                progress: 0.5,
                color: BarColor::Green,
                style: BarStyle::Progress,
            }),
        );
        v.set_sidebar(Some((
            Text::new().push("SB", "aqua"),
            vec![Text::new().push("Line", "white")],
        )));

        // Seamless switch (reset = false): forgets backend state, re-sends ONLY header/footer,
        // NEVER recreates objective/bars/entries.
        let seamless = v.after_switch(false);
        assert!(!v.knows(backend_u));
        assert_eq!(seamless.len(), 1);
        assert_eq!(seamless[0].id, ids.play_cb_header_footer);
        assert!(
            !seamless
                .iter()
                .any(|p| p.id == ids.play_cb_update_objectives)
        );

        // Full reset (reset = true): recreates header/footer, global entry, boss bar, objective + score + display.
        let reset = v.after_switch(true);
        let mut counts: HashMap<i32, usize> = HashMap::new();
        for p in &reset {
            *counts.entry(p.id).or_default() += 1;
        }
        assert_eq!(counts.get(&ids.play_cb_header_footer), Some(&1));
        assert_eq!(counts.get(&ids.play_cb_player_info_update), Some(&1));
        assert_eq!(counts.get(&ids.play_cb_boss_bar), Some(&1));
        assert_eq!(counts.get(&ids.play_cb_update_objectives), Some(&1));
        assert_eq!(counts.get(&ids.play_cb_update_score), Some(&1));
        assert_eq!(counts.get(&ids.play_cb_display_objective), Some(&1));
    }

    #[test]
    fn look_changed_and_sidebar_15_line_cap() {
        for pr in [764, 768] {
            let ids = ids(pr).unwrap();
            let mut v = View::new(pr, ids);
            let unknown = Uuid::from_u128(500);
            assert!(v.look_changed(unknown, &Look::default()).is_empty());

            let g = Uuid::from_u128(10);
            v.set_global(&[entry(g.as_u128(), "G", 5, Look::default())]);
            // Setting identical look emits nothing
            assert!(v.look_changed(g, &Look::default()).is_empty());

            let look = Look {
                display: Some(Text::new().push("G*", "gold")),
                order: Some(7),
                ..Default::default()
            };
            let pkts = v.look_changed(g, &look);
            assert_eq!(pkts.len(), 1);
            let mut r = pkts[0].reader();
            let mask = r.bytes(1).unwrap()[0];
            assert_eq!(
                mask,
                if pr >= 768 {
                    ACT_DISPLAY_NAME | ACT_LIST_ORDER
                } else {
                    ACT_DISPLAY_NAME
                }
            );
            assert_eq!(r.varint().unwrap(), 1);
            assert_eq!(r.uuid().unwrap(), g);
            assert!(r.bool().unwrap());
            read_component(&mut r, pr);
            if pr >= 768 {
                assert_eq!(r.varint().unwrap(), 7);
            }
            assert!(r.remaining().is_empty());

            // Reset display to None -> sends bool false
            let pkts = v.look_changed(g, &Look::default());
            assert_eq!(pkts.len(), 1);
            let mut r = pkts[0].reader();
            let _ = r.bytes(1).unwrap()[0];
            assert_eq!(r.varint().unwrap(), 1);
            assert_eq!(r.uuid().unwrap(), g);
            assert!(!r.bool().unwrap());
            if pr >= 768 {
                assert_eq!(r.varint().unwrap(), 0);
            }
            assert!(r.remaining().is_empty());

            // Sidebar caps at 15 lines; passing 20 then 15 diffs as unchanged.
            let twenty: Vec<Text> = (0..20)
                .map(|i| Text::new().push(format!("line {i}"), "white"))
                .collect();
            let pkts = v.set_sidebar(Some((Text::new().push("T", "aqua"), twenty.clone())));
            assert_eq!(pkts.len(), 17); // 1 create + 15 scores + 1 display
            assert!(
                v.set_sidebar(Some((Text::new().push("T", "aqua"), twenty[..15].to_vec())))
                    .is_empty()
            );
        }
    }

    fn team_mode(pk: &Packet) -> (String, u8) {
        let mut r = pk.reader();
        let name = r.string(40).unwrap();
        let mode = r.bytes(1).unwrap()[0];
        (name, mode)
    }

    #[test]
    fn looks_all_and_name_only_removes() {
        let looks = Looks::default();
        let u1 = Uuid::from_u128(1);
        let u2 = Uuid::from_u128(2);

        // Name alone (no display, order, or tag) does not store an entry, and removes any existing one.
        assert!(!looks.set(
            u1,
            Look {
                name: Some("Alice".into()),
                ..Default::default()
            }
        ));
        assert!(looks.all().is_empty());

        let tag_look = Look {
            tag: Some(NameTag {
                prefix: Text::new().push("[Mod] ", "green"),
                ..Default::default()
            }),
            name: Some("Alice".into()),
            ..Default::default()
        };
        assert!(looks.set(u1, tag_look.clone()));
        assert!(looks.set(
            u2,
            Look {
                order: Some(5),
                name: Some("Bob".into()),
                ..Default::default()
            }
        ));
        assert_eq!(looks.all().len(), 2);

        // Clearing display/order/tag while keeping `name: Some(...)` still removes the look.
        assert!(looks.set(
            u1,
            Look {
                name: Some("Alice".into()),
                ..Default::default()
            }
        ));
        assert!(looks.get(u1).is_none());
        assert_eq!(looks.all().len(), 1);
    }

    #[test]
    fn view_teams_add_update_rename_remove_and_set_all_looks() {
        let pr = 774;
        let ids = ids(pr).unwrap();
        let mut v = View::new(pr, ids);

        let u = Uuid::from_u128(0x11223344_5566_7788_99AA_BBCCDDEEFF00);
        // Player not in tab list yet: still gets team packets!
        let look1 = Look {
            order: Some(10),
            tag: Some(NameTag {
                prefix: Text::new().push("[Admin] ", "red"),
                color: Some(12),
                ..Default::default()
            }),
            name: Some("Alice".into()),
            ..Default::default()
        };
        let pkts = v.look_changed(u, &look1);
        assert_eq!(pkts.len(), 1);
        assert_eq!(pkts[0].id, ids.play_cb_teams);
        let t1 = teams::team_name(u, Some(10));
        assert_eq!(team_mode(&pkts[0]), (t1.clone(), 0));

        // Same look -> no packets
        assert!(v.look_changed(u, &look1).is_empty());

        // Only prefix/visible changed (same order) -> mode 2 (update-only)
        let mut look2 = look1.clone();
        look2.tag.as_mut().unwrap().visible = false;
        let pkts = v.look_changed(u, &look2);
        assert_eq!(pkts.len(), 1);
        assert_eq!(team_mode(&pkts[0]), (t1.clone(), 2));

        // Order changed -> rename: mode 1 (remove old) + mode 0 (add new)
        let mut look3 = look2.clone();
        look3.order = Some(200);
        let pkts = v.look_changed(u, &look3);
        assert_eq!(pkts.len(), 2);
        let t2 = teams::team_name(u, Some(200));
        assert_ne!(t1, t2);
        assert_eq!(team_mode(&pkts[0]), (t1, 1));
        assert_eq!(team_mode(&pkts[1]), (t2.clone(), 0));

        // Clear look -> mode 1 remove
        let pkts = v.look_changed(u, &Look::default());
        assert_eq!(pkts.len(), 1);
        assert_eq!(team_mode(&pkts[0]), (t2, 1));

        // set_all_looks for a newly joined client + diffing
        let u_other = Uuid::from_u128(0x99);
        let look_other = Look {
            order: Some(5),
            name: Some("Bob".into()),
            ..Default::default()
        };
        let mut v_new = View::new(pr, ids);
        let pkts = v_new.set_all_looks(&[(u, look3.clone()), (u_other, look_other.clone())]);
        assert_eq!(pkts.len(), 2);
        assert!(
            pkts.iter()
                .all(|p| p.id == ids.play_cb_teams && team_mode(p).1 == 0)
        );

        // Calling set_all_looks again with identical snapshot emits nothing.
        assert!(
            v_new
                .set_all_looks(&[(u, look3.clone()), (u_other, look_other)])
                .is_empty()
        );

        // Removing u_other from snapshot removes its team.
        let pkts = v_new.set_all_looks(&[(u, look3)]);
        assert_eq!(pkts.len(), 1);
        assert_eq!(team_mode(&pkts[0]), (teams::team_name(u_other, Some(5)), 1));
    }

    #[test]
    fn view_teams_after_switch_and_filter_backend() {
        let pr = 774;
        let ids = ids(pr).unwrap();
        let mut v = View::new(pr, ids);

        let u = Uuid::from_u128(42);
        let look = Look {
            tag: Some(NameTag {
                prefix: Text::new().push("[VIP] ", "gold"),
                color: Some(6),
                ..Default::default()
            }),
            name: Some("Alice".into()),
            ..Default::default()
        };
        assert_eq!(v.set_all_looks(&[(u, look)]).len(), 1);

        // Seamless switch (reset = false) keeps teams and sends nothing.
        assert!(v.after_switch(false).is_empty());

        // Reconfigure switch (reset = true) re-sends all known proxy teams.
        let resent = v.after_switch(true);
        assert_eq!(resent.len(), 1);
        assert_eq!(resent[0].id, ids.play_cb_teams);
        assert_eq!(team_mode(&resent[0]), (teams::team_name(u, None), 0));

        // Anti-override via View::filter_backend strips Alice from backend join packet.
        let mut w = Writer::new();
        w.string("backend_team")
            .bytes(&[3])
            .varint(1)
            .string("Alice");
        let join_pkt = w.packet(ids.play_cb_teams);
        assert!(matches!(
            v.filter_backend(&join_pkt, &|_| None),
            Filter::Drop
        ));
    }
}
