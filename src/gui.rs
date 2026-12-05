//! Proxy-hosted chest GUI menus (plugin API 1.4): request validation,
//! per-session menu state, packet codecs, and click mapping.

use anyhow::Result;
use serde_json::Value;

use crate::component::Text;
use crate::items::{self, GuiItem};
use crate::messages;
use crate::protocol::{Packet, Reader, Writer};
use crate::versions::{Ids, p};

/// Window id reserved for proxy-hosted GUI menus (never collides with backend 1..=100).
pub const PROXY_WINDOW_ID: i32 = 127;

/// Lightweight open-menu metadata stored in `Proxy::players` so `gui_set` / `gui_close`
/// ops can validate ownership and slot bounds without blocking on the session task.
#[derive(Clone, Debug)]
pub struct OpenGuiMeta {
    pub seq: u64,
    pub plugin: String,
    pub id: String,
    pub rows: u8,
}

/// Active proxy-hosted GUI menu owned by a single session.
#[derive(Debug)]
pub struct OpenMenu {
    pub seq: u64,
    pub plugin: String,
    pub id: String,
    pub rows: u8,
    pub items: Vec<Option<GuiItem>>,
    pub state_id: i32,
}

impl OpenMenu {
    pub fn new(
        seq: u64,
        plugin: String,
        id: String,
        rows: u8,
        items: Vec<Option<GuiItem>>,
    ) -> Self {
        Self {
            seq,
            plugin,
            id,
            rows,
            items,
            state_id: 0,
        }
    }

    pub fn apply_updates(&mut self, updates: Vec<(usize, Option<GuiItem>)>) {
        for (slot, item) in updates {
            if let Some(dst) = self.items.get_mut(slot) {
                *dst = item;
            }
        }
    }

    pub fn next_content_packet(&mut self, ids: &Ids, protocol: i32) -> Result<Packet, String> {
        self.state_id = self.state_id.wrapping_add(1);
        encode_container_content(ids, protocol, self.state_id, &self.items)
    }
}

pub struct ParsedGuiOpen {
    pub player: String,
    pub id: String,
    pub title: String,
    pub rows: u8,
    pub items: Vec<(usize, Option<GuiItem>)>,
}

pub struct ParsedGuiSet {
    pub player: String,
    pub id: String,
    pub items: Vec<(usize, Option<GuiItem>)>,
}

pub struct ParsedGuiClose {
    pub player: String,
    pub id: String,
}

fn parse_specific_player(obj: &serde_json::Map<String, Value>) -> Result<String, String> {
    let raw = obj
        .get("player")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing or empty 'player'".to_string())?;
    if raw == "*" {
        return Err("'*' is not allowed for GUI ops".to_string());
    }
    Ok(raw.to_string())
}

fn parse_menu_id(obj: &serde_json::Map<String, Value>) -> Result<String, String> {
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing or empty 'id'".to_string())?;
    if id.chars().count() > 64 {
        return Err("'id' must be at most 64 characters".to_string());
    }
    Ok(id.to_string())
}

fn parse_item_entry(
    val: &Value,
    allow_null_item: bool,
) -> Result<(usize, Option<GuiItem>), String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "GUI item must be an object".to_string())?;
    let slot_i64 = obj
        .get("slot")
        .and_then(Value::as_i64)
        .ok_or_else(|| "missing or invalid 'slot'".to_string())?;
    let slot = usize::try_from(slot_i64).map_err(|_| format!("invalid 'slot' {slot_i64}"))?;

    let item_val = obj
        .get("item")
        .ok_or_else(|| "missing 'item'".to_string())?;
    if allow_null_item && item_val.is_null() {
        return Ok((slot, None));
    }
    let item_name = item_val
        .as_str()
        .ok_or_else(|| "invalid 'item'".to_string())?
        .to_string();

    let count = match obj.get("count") {
        None | Some(Value::Null) => 1u8,
        Some(v) => {
            let c = v
                .as_u64()
                .filter(|&c| (1..=99).contains(&c))
                .ok_or_else(|| "'count' must be an integer between 1 and 99".to_string())?;
            c as u8
        }
    };

    let name = match obj.get("name") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = v.as_str().ok_or_else(|| "invalid 'name'".to_string())?;
            Some(messages::legacy(s))
        }
    };

    let lore = match obj.get("lore") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => {
            let mut lines = Vec::with_capacity(arr.len());
            for entry in arr {
                let s = entry
                    .as_str()
                    .ok_or_else(|| "'lore' must contain strings".to_string())?;
                lines.push(messages::legacy(s));
            }
            lines
        }
        Some(_) => return Err("invalid 'lore'".to_string()),
    };

    let glow = match obj.get("glow") {
        None | Some(Value::Null) => false,
        Some(v) => v.as_bool().ok_or_else(|| "invalid 'glow'".to_string())?,
    };

    Ok((
        slot,
        Some(GuiItem {
            item: item_name,
            count,
            name,
            lore,
            glow,
        }),
    ))
}

pub fn parse_gui_open(request: &Value) -> Result<ParsedGuiOpen, String> {
    let obj = request
        .as_object()
        .ok_or_else(|| "gui_open request must be an object".to_string())?;
    let player = parse_specific_player(obj)?;
    let id = parse_menu_id(obj)?;
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing or invalid 'title'".to_string())?
        .to_string();
    let rows_u64 = obj
        .get("rows")
        .and_then(Value::as_u64)
        .filter(|&r| (1..=6).contains(&r))
        .ok_or_else(|| "'rows' must be an integer between 1 and 6".to_string())?;
    let rows = rows_u64 as u8;
    let max_slots = usize::from(rows) * 9;

    let items = match obj.get("items") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for entry in arr {
                let (slot, item) = parse_item_entry(entry, false)?;
                if slot >= max_slots {
                    return Err(format!("slot {slot} out of range for {rows} rows"));
                }
                out.push((slot, item));
            }
            out
        }
        Some(_) => return Err("'items' must be an array".to_string()),
    };

    Ok(ParsedGuiOpen {
        player,
        id,
        title,
        rows,
        items,
    })
}

pub fn parse_gui_set(request: &Value) -> Result<ParsedGuiSet, String> {
    let obj = request
        .as_object()
        .ok_or_else(|| "gui_set request must be an object".to_string())?;
    let player = parse_specific_player(obj)?;
    let id = parse_menu_id(obj)?;
    let arr = obj
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing or invalid 'items' array".to_string())?;
    let mut items = Vec::with_capacity(arr.len());
    for entry in arr {
        items.push(parse_item_entry(entry, true)?);
    }
    Ok(ParsedGuiSet { player, id, items })
}

pub fn parse_gui_close(request: &Value) -> Result<ParsedGuiClose, String> {
    let obj = request
        .as_object()
        .ok_or_else(|| "gui_close request must be an object".to_string())?;
    let player = parse_specific_player(obj)?;
    let id = parse_menu_id(obj)?;
    Ok(ParsedGuiClose { player, id })
}

/// Validates slot bounds and item names for `protocol`, returning a `rows * 9` slot vector.
pub fn build_menu_slots(
    protocol: i32,
    rows: u8,
    updates: Vec<(usize, Option<GuiItem>)>,
) -> Result<Vec<Option<GuiItem>>, String> {
    validate_slot_updates(protocol, rows, &updates)?;
    let mut slots = vec![None; usize::from(rows) * 9];
    for (slot, item) in updates {
        slots[slot] = item;
    }
    Ok(slots)
}

/// Validates slot bounds and item names against `protocol`'s item registry.
pub fn validate_slot_updates(
    protocol: i32,
    rows: u8,
    updates: &[(usize, Option<GuiItem>)],
) -> Result<(), String> {
    if !items::supported(protocol) {
        return Err("GUI menus are not supported for this client version".to_string());
    }
    let max_slots = usize::from(rows) * 9;
    for (slot, item) in updates {
        if *slot >= max_slots {
            return Err(format!("slot {slot} out of range for {rows} rows"));
        }
        items::encode_slot(protocol, item.as_ref())?;
    }
    Ok(())
}

pub fn read_window_id(r: &mut Reader<'_>, protocol: i32) -> Result<i32> {
    if protocol < p::V1_21_2 {
        Ok(i32::from(r.bytes(1)?[0]))
    } else {
        r.varint()
    }
}

pub fn write_window_id(w: &mut Writer, protocol: i32, id: i32) {
    if protocol < p::V1_21_2 {
        w.bytes(&[id as u8]);
    } else {
        w.varint(id);
    }
}

pub fn encode_open_screen(ids: &Ids, protocol: i32, rows: u8, title: &Text) -> Packet {
    let mut w = Writer::new();
    w.varint(PROXY_WINDOW_ID)
        .varint(i32::from(rows) - 1)
        .bytes(&title.encode(protocol));
    w.packet(ids.play_cb_open_screen)
}

pub fn encode_container_content(
    ids: &Ids,
    protocol: i32,
    state_id: i32,
    items: &[Option<GuiItem>],
) -> Result<Packet, String> {
    let mut w = Writer::new();
    write_window_id(&mut w, protocol, PROXY_WINDOW_ID);
    w.varint(state_id);
    w.varint(items.len() as i32);
    for slot in items {
        w.bytes(&items::encode_slot(protocol, slot.as_ref())?);
    }
    w.bytes(&items::encode_slot(protocol, None)?);
    Ok(w.packet(ids.play_cb_container_content))
}

pub fn encode_cb_container_close(ids: &Ids, protocol: i32, window_id: i32) -> Packet {
    let mut w = Writer::new();
    write_window_id(&mut w, protocol, window_id);
    w.packet(ids.play_cb_container_close)
}

pub fn encode_sb_container_close(ids: &Ids, protocol: i32, window_id: i32) -> Packet {
    let mut w = Writer::new();
    write_window_id(&mut w, protocol, window_id);
    w.packet(ids.play_sb_container_close)
}

/// Resync click sent to the backend when a proxy GUI click may have mutated the client's
/// local player inventory prediction while the backend has no container open.
pub fn encode_backend_resync_click(ids: &Ids, protocol: i32) -> Packet {
    let mut w = Writer::new();
    write_window_id(&mut w, protocol, 0);
    w.varint(-1)
        .bytes(&(-999i16).to_be_bytes())
        .bytes(&[0u8])
        .varint(0)
        .varint(0)
        .bytes(&items::encode_empty_carried_hashed(protocol));
    w.packet(ids.play_sb_container_click)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedClick {
    pub window_id: i32,
    pub state_id: i32,
    pub slot: i16,
    pub button: i8,
    pub mode: i32,
}

pub fn parse_sb_click(data: &[u8], protocol: i32) -> Result<ParsedClick> {
    let mut r = Reader::new(data);
    let window_id = read_window_id(&mut r, protocol)?;
    let state_id = r.varint()?;
    let slot = r.u16()? as i16;
    let button = r.bytes(1)?[0] as i8;
    let mode = r.varint()?;
    Ok(ParsedClick {
        window_id,
        state_id,
        slot,
        button,
        mode,
    })
}

pub fn map_click(mode: i32, button: i8) -> Option<(&'static str, Option<u8>)> {
    match (mode, button) {
        (0, 0) => Some(("left", None)),
        (0, 1) => Some(("right", None)),
        (1, 0) => Some(("shift_left", None)),
        (1, 1) => Some(("shift_right", None)),
        (2, 0..=8) => Some(("number_key", Some(button as u8))),
        (2, 40) => Some(("offhand_swap", None)),
        (3, _) => Some(("middle", None)),
        (4, 0) => Some(("drop", None)),
        (4, 1) => Some(("drop_all", None)),
        (6, _) => Some(("double", None)),
        _ => None,
    }
}

pub fn click_may_touch_player_inventory(rows: u8, slot: i16, mode: i32) -> bool {
    matches!(mode, 1 | 2 | 5 | 6) || slot >= i16::from(rows) * 9
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::versions;
    use serde_json::json;

    #[test]
    fn parse_gui_open_validates_fields() {
        assert!(
            parse_gui_open(&json!({"player": "*", "id": "m", "title": "t", "rows": 3})).is_err()
        );
        assert!(
            parse_gui_open(&json!({"player": "Steve", "id": "", "title": "t", "rows": 3})).is_err()
        );
        let long_id = "a".repeat(65);
        assert!(
            parse_gui_open(&json!({"player": "Steve", "id": long_id, "title": "t", "rows": 3}))
                .is_err()
        );
        assert!(
            parse_gui_open(&json!({"player": "Steve", "id": "m", "title": "t", "rows": 0}))
                .is_err()
        );
        assert!(
            parse_gui_open(&json!({"player": "Steve", "id": "m", "title": "t", "rows": 7}))
                .is_err()
        );
        assert!(
            parse_gui_open(&json!({
                "player": "Steve",
                "id": "m",
                "title": "t",
                "rows": 3,
                "items": [{"slot": 27, "item": "stone"}]
            }))
            .is_err()
        );
        assert!(
            parse_gui_open(&json!({
                "player": "Steve",
                "id": "m",
                "title": "t",
                "rows": 3,
                "items": [{"slot": 0, "item": "stone", "count": 100}]
            }))
            .is_err()
        );
        assert!(
            parse_gui_open(&json!({
                "player": "Steve",
                "id": "m",
                "title": "t",
                "rows": 3,
                "items": [{"slot": 0, "item": null}]
            }))
            .is_err()
        );

        let parsed = parse_gui_open(&json!({
            "player": "Steve",
            "id": "main",
            "title": "&8Menu",
            "rows": 3,
            "items": [{
                "slot": 13,
                "item": "minecraft:diamond",
                "count": 2,
                "name": "&bShop",
                "lore": ["&7Click me"],
                "glow": true
            }]
        }))
        .unwrap();
        assert_eq!(parsed.rows, 3);
        assert_eq!(parsed.items.len(), 1);
        assert_eq!(parsed.items[0].0, 13);
        let item = parsed.items[0].1.as_ref().unwrap();
        assert_eq!(item.item, "minecraft:diamond");
        assert_eq!(item.count, 2);
        assert!(item.glow);
        assert_eq!(item.lore.len(), 1);
    }

    #[test]
    fn parse_gui_set_allows_null_item_to_clear_slot() {
        let parsed = parse_gui_set(&json!({
            "player": "Steve",
            "id": "main",
            "items": [{"slot": 4, "item": null}, {"slot": 5, "item": "stone"}]
        }))
        .unwrap();
        assert_eq!(parsed.items.len(), 2);
        assert_eq!(parsed.items[0], (4, None));
        assert_eq!(parsed.items[1].0, 5);
        assert_eq!(parsed.items[1].1.as_ref().unwrap().item, "stone");
    }

    #[test]
    fn click_mapping_and_inventory_touch_checks() {
        assert_eq!(map_click(0, 0), Some(("left", None)));
        assert_eq!(map_click(0, 1), Some(("right", None)));
        assert_eq!(map_click(1, 0), Some(("shift_left", None)));
        assert_eq!(map_click(1, 1), Some(("shift_right", None)));
        assert_eq!(map_click(2, 0), Some(("number_key", Some(0))));
        assert_eq!(map_click(2, 8), Some(("number_key", Some(8))));
        assert_eq!(map_click(2, 40), Some(("offhand_swap", None)));
        assert_eq!(map_click(2, 9), None);
        assert_eq!(map_click(3, 2), Some(("middle", None)));
        assert_eq!(map_click(4, 0), Some(("drop", None)));
        assert_eq!(map_click(4, 1), Some(("drop_all", None)));
        assert_eq!(map_click(5, 1), None);
        assert_eq!(map_click(6, 0), Some(("double", None)));

        assert!(!click_may_touch_player_inventory(3, 13, 0));
        assert!(!click_may_touch_player_inventory(3, -999, 0));
        assert!(!click_may_touch_player_inventory(3, 13, 3));
        assert!(!click_may_touch_player_inventory(3, 13, 4));
        assert!(click_may_touch_player_inventory(3, 27, 0));
        assert!(click_may_touch_player_inventory(3, 13, 1));
        assert!(click_may_touch_player_inventory(3, 13, 2));
        assert!(click_may_touch_player_inventory(3, 13, 5));
        assert!(click_may_touch_player_inventory(3, 13, 6));
    }

    #[test]
    fn resync_and_click_roundtrip_across_protocols() {
        for proto in [764, 767, 768, 770, 774] {
            let ids = versions::ids(proto).unwrap();
            let pkt = encode_backend_resync_click(&ids, proto);
            assert_eq!(pkt.id, ids.play_sb_container_click);
            let parsed = parse_sb_click(&pkt.data, proto).unwrap();
            assert_eq!(parsed.window_id, 0);
            assert_eq!(parsed.state_id, -1);
            assert_eq!(parsed.slot, -999);
            assert_eq!(parsed.button, 0);
            assert_eq!(parsed.mode, 0);
        }
    }
}
