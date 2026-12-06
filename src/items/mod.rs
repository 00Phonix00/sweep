//! Item registry tables (1.20.2–26.1) and slot encoding for proxy GUI menus.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::component::{Tag, Text, encode_nbt_compound};
use crate::protocol::Writer;
use crate::versions::p;

/// Player head skin/profile metadata attached to a [`GuiItem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub name: Option<String>,
    pub uuid: Option<uuid::Uuid>,
    pub textures: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GuiItem {
    pub item: String,
    pub count: u8,
    pub name: Option<Text>,
    pub lore: Vec<Text>,
    pub glow: bool,
    pub head: Option<Head>,
}

fn parse_table(raw: &'static str) -> HashMap<&'static str, i32> {
    let mut map = HashMap::new();
    let mut id = 0i32;
    for line in raw.lines() {
        let name = line.trim();
        if name.is_empty() || name.starts_with('#') {
            continue;
        }
        map.insert(name, id);
        id += 1;
    }
    map
}

macro_rules! item_table {
    ($raw:expr) => {{
        static LOCK: OnceLock<HashMap<&'static str, i32>> = OnceLock::new();
        LOCK.get_or_init(|| parse_table($raw))
    }};
}

fn table_for(protocol: i32) -> Option<&'static HashMap<&'static str, i32>> {
    Some(match protocol {
        764 => item_table!(include_str!("764.txt")),
        765 => item_table!(include_str!("765.txt")),
        766 => item_table!(include_str!("766.txt")),
        767 => item_table!(include_str!("767.txt")),
        768 => item_table!(include_str!("768.txt")),
        769 => item_table!(include_str!("769.txt")),
        770 => item_table!(include_str!("770.txt")),
        771 => item_table!(include_str!("771.txt")),
        772 => item_table!(include_str!("772.txt")),
        773 => item_table!(include_str!("773.txt")),
        774 => item_table!(include_str!("774.txt")),
        775 => item_table!(include_str!("775.txt")),
        _ => return None,
    })
}

/// Returns whether GUI item encoding is supported for `protocol`.
pub fn supported(protocol: i32) -> bool {
    matches!(protocol, 764..=775)
}

/// Resolves an item name (with or without `minecraft:`) to its protocol-specific numeric id.
pub fn item_id(protocol: i32, name: &str) -> Option<i32> {
    let table = table_for(protocol)?;
    let key = name.strip_prefix("minecraft:").unwrap_or(name);
    table.get(key).copied()
}

struct ComponentIds {
    item_name: i32,
    lore: i32,
    glint_override: i32,
    hide_additional_tooltip: Option<i32>,
    profile: i32,
}

fn component_ids(protocol: i32) -> ComponentIds {
    match protocol {
        766 => ComponentIds {
            item_name: 6,
            lore: 7,
            glint_override: 18,
            hide_additional_tooltip: Some(14),
            profile: 46,
        },
        767 => ComponentIds {
            item_name: 6,
            lore: 7,
            glint_override: 18,
            hide_additional_tooltip: Some(14),
            profile: 47,
        },
        768 | 769 => ComponentIds {
            item_name: 6,
            lore: 8,
            glint_override: 19,
            hide_additional_tooltip: Some(15),
            profile: 57,
        },
        770..=773 => ComponentIds {
            item_name: 6,
            lore: 8,
            glint_override: 18,
            hide_additional_tooltip: None,
            profile: 61,
        },
        774 => ComponentIds {
            item_name: 9,
            lore: 11,
            glint_override: 21,
            hide_additional_tooltip: None,
            profile: 68,
        },
        775 | 776 => ComponentIds {
            item_name: 9,
            lore: 11,
            glint_override: 21,
            hide_additional_tooltip: None,
            profile: 70,
        },
        _ => unreachable!(),
    }
}

fn encode_skull_owner_nbt(head: &Head) -> Vec<u8> {
    fn nbt_str(b: &mut Vec<u8>, s: &str) {
        b.extend_from_slice(&(s.len() as u16).to_be_bytes());
        b.extend_from_slice(s.as_bytes());
    }

    let mut b = Vec::new();
    // Id: TAG_Int_Array (11), 4 big-endian ints of uuid or nil uuid.
    let uuid = head.uuid.unwrap_or_else(uuid::Uuid::nil);
    b.push(0x0B);
    nbt_str(&mut b, "Id");
    b.extend_from_slice(&4i32.to_be_bytes());
    b.extend_from_slice(uuid.as_bytes());

    let name = head.name.as_deref().unwrap_or("");
    b.push(0x08);
    nbt_str(&mut b, "Name");
    nbt_str(&mut b, name);

    if let Some(textures) = &head.textures {
        b.push(0x0A); // TAG_Compound
        nbt_str(&mut b, "Properties");
        b.push(0x09); // TAG_List
        nbt_str(&mut b, "textures");
        b.push(0x0A); // element type: TAG_Compound
        b.extend_from_slice(&1i32.to_be_bytes());
        b.push(0x08); // TAG_String
        nbt_str(&mut b, "Value");
        nbt_str(&mut b, textures);
        b.push(0x00); // end of texture compound
        b.push(0x00); // end of Properties compound
    }

    b.push(0x00); // end of SkullOwner compound
    b
}

fn encode_profile(w: &mut Writer, protocol: i32, head: &Head) {
    if protocol >= p::V1_21_9 {
        // Partial ResolvableProfile tag
        w.varint(0);
    }
    match &head.name {
        Some(name) => {
            w.bool(true);
            w.string(name);
        }
        None => {
            w.bool(false);
        }
    }
    match &head.uuid {
        Some(uuid) => {
            w.bool(true);
            w.uuid(uuid);
        }
        None => {
            w.bool(false);
        }
    }
    if let Some(textures) = &head.textures {
        w.varint(1);
        w.string("textures");
        w.string(textures);
        w.bool(false); // signature absent
    } else {
        w.varint(0);
    }
    if protocol >= p::V1_21_9 {
        // PlayerSkinPatch: four absent options (body, cape, elytra, model).
        w.bytes(&[0x00; 4]);
    }
}

/// Encodes a slot (empty if `item` is `None`) for `protocol`.
pub fn encode_slot(protocol: i32, item: Option<&GuiItem>) -> Result<Vec<u8>, String> {
    if !supported(protocol) {
        return Err("GUI menus are not supported for this client version".into());
    }
    let Some(it) = item else {
        return Ok(vec![0x00]);
    };
    if let Some(head) = &it.head
        && let Some(name) = &head.name
        && name.chars().count() > 16
    {
        return Err("head player name must be at most 16 characters".into());
    }
    let id = item_id(protocol, &it.item).ok_or_else(|| format!("unknown item '{}'", it.item))?;
    if it.count == 0 {
        return Ok(vec![0x00]);
    }

    let mut w = Writer::new();
    let customized = it.name.is_some() || !it.lore.is_empty() || it.glow;

    if protocol < p::V1_20_5 {
        w.bool(true);
        w.varint(id);
        w.bytes(&[it.count as i8 as u8]);
        if !customized && it.head.is_none() {
            w.bytes(&[0x00]);
        } else {
            let mut root = Vec::new();
            if it.name.is_some() || !it.lore.is_empty() {
                let mut display = Vec::new();
                if let Some(name) = &it.name {
                    display.push(("Name", Tag::Str(name.to_json_non_italic(protocol))));
                }
                if !it.lore.is_empty() {
                    let lines = it
                        .lore
                        .iter()
                        .map(|l| l.to_json_non_italic(protocol))
                        .collect();
                    display.push(("Lore", Tag::StrList(lines)));
                }
                root.push(("display", Tag::Compound(display)));
            }
            if customized {
                root.push(("HideFlags", Tag::Int(127)));
            }
            if it.glow {
                root.push(("Enchantments", Tag::List(vec![Tag::Compound(vec![])])));
            }
            if let Some(head) = &it.head {
                root.push(("SkullOwner", Tag::RawCompound(encode_skull_owner_nbt(head))));
            }
            w.bytes(&encode_nbt_compound(&Tag::Compound(root)));
        }
    } else {
        let ids = component_ids(protocol);
        let mut added = 0i32;
        if it.name.is_some() {
            added += 1;
        }
        if !it.lore.is_empty() {
            added += 1;
        }
        if it.glow {
            added += 1;
        }
        if customized && ids.hide_additional_tooltip.is_some() {
            added += 1;
        }
        if it.head.is_some() {
            added += 1;
        }

        w.varint(it.count as i32);
        w.varint(id);
        w.varint(added);
        w.varint(0); // removed-component count

        if let Some(name) = &it.name {
            w.varint(ids.item_name);
            w.bytes(&name.encode_non_italic(protocol));
        }
        if !it.lore.is_empty() {
            w.varint(ids.lore);
            w.varint(it.lore.len() as i32);
            for line in &it.lore {
                w.bytes(&line.encode_non_italic(protocol));
            }
        }
        if it.glow {
            w.varint(ids.glint_override);
            w.bool(true);
        }
        if customized && let Some(hide_id) = ids.hide_additional_tooltip {
            w.varint(hide_id);
        }
        if let Some(head) = &it.head {
            w.varint(ids.profile);
            encode_profile(&mut w, protocol, head);
        }
    }

    Ok(w.0)
}

/// Carried item as it appears in a serverbound `window_click` packet when empty.
pub fn encode_empty_carried_hashed(protocol: i32) -> Vec<u8> {
    let mut w = Writer::new();
    if protocol < p::V1_20_5 {
        // Bool false
        w.bool(false);
    } else if protocol < p::V1_21_5 {
        // VarInt 0 (empty Slot)
        w.varint(0);
    } else {
        // Option<HashedSlot> = None
        w.bool(false);
    }
    w.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::color;
    use crate::protocol::Reader;
    use crate::world::skip_component;

    fn plain(item: &str, count: u8) -> GuiItem {
        GuiItem {
            item: item.into(),
            count,
            name: None,
            lore: vec![],
            glow: false,
            head: None,
        }
    }

    #[test]
    fn item_ids_and_supported_versions() {
        for pr in 764..=775 {
            assert!(supported(pr), "protocol {pr} should be supported");
            assert_eq!(item_id(pr, "air"), Some(0));
            assert_eq!(item_id(pr, "stone"), Some(1));
            let d = item_id(pr, "diamond").expect("diamond missing");
            assert_eq!(item_id(pr, "minecraft:diamond"), Some(d));
        }
        assert!(!supported(776));
        assert!(!supported(777));
        assert!(!supported(763));
        assert_eq!(item_id(776, "stone"), None);
        assert_eq!(item_id(777, "stone"), None);
        assert_eq!(item_id(774, "not_a_real_item"), None);
    }

    #[test]
    fn slot_errors_for_unknown_item_and_unsupported_version() {
        assert_eq!(
            encode_slot(774, Some(&plain("not_real", 1))).unwrap_err(),
            "unknown item 'not_real'"
        );
        for proto in [776, 777] {
            assert_eq!(
                encode_slot(proto, Some(&plain("stone", 1))).unwrap_err(),
                "GUI menus are not supported for this client version"
            );
            assert_eq!(
                encode_slot(proto, None).unwrap_err(),
                "GUI menus are not supported for this client version"
            );
        }
    }

    #[test]
    fn empty_slot_and_plain_stone_byte_exact() {
        for pr in [764, 766, 770, 774] {
            assert_eq!(encode_slot(pr, None).unwrap(), vec![0x00]);
            assert_eq!(encode_empty_carried_hashed(pr), vec![0x00]);
        }

        // 764 (< 766): Bool true, VarInt id=1, i8 count=1, TAG_End 0x00.
        assert_eq!(
            encode_slot(764, Some(&plain("stone", 1))).unwrap(),
            vec![0x01, 0x01, 0x01, 0x00]
        );
        // >= 766: VarInt count=1, VarInt id=1, VarInt added=0, VarInt removed=0.
        for pr in [766, 770, 774] {
            assert_eq!(
                encode_slot(pr, Some(&plain("stone", 1))).unwrap(),
                vec![0x01, 0x01, 0x00, 0x00]
            );
        }
    }

    #[test]
    fn component_ids_for_774_and_768() {
        let it = GuiItem {
            item: "minecraft:diamond".into(),
            count: 2,
            name: Some(Text::new().push("Shop", color::ACCENT)),
            lore: vec![Text::new().push("Click", color::TEXT)],
            glow: true,
            head: None,
        };

        // 774: item_name=9, lore=11, glint=21 (no hide_additional_tooltip)
        let bytes = encode_slot(774, Some(&it)).unwrap();
        let mut r = Reader::new(&bytes);
        assert_eq!(r.varint().unwrap(), 2); // count
        assert_eq!(r.varint().unwrap(), item_id(774, "diamond").unwrap());
        assert_eq!(r.varint().unwrap(), 3); // added
        assert_eq!(r.varint().unwrap(), 0); // removed
        assert_eq!(r.varint().unwrap(), 9); // item_name
        skip_component(&mut r, 774).unwrap();
        assert_eq!(r.varint().unwrap(), 11); // lore
        assert_eq!(r.varint().unwrap(), 1); // lore line count
        skip_component(&mut r, 774).unwrap();
        assert_eq!(r.varint().unwrap(), 21); // enchantment_glint_override
        assert!(r.bool().unwrap());
        assert_eq!(r.remaining().len(), 0);

        // 768: item_name=6, lore=8, glint=19, hide_additional_tooltip=15
        let bytes = encode_slot(768, Some(&it)).unwrap();
        let mut r = Reader::new(&bytes);
        assert_eq!(r.varint().unwrap(), 2); // count
        assert_eq!(r.varint().unwrap(), item_id(768, "diamond").unwrap());
        assert_eq!(r.varint().unwrap(), 4); // added
        assert_eq!(r.varint().unwrap(), 0); // removed
        assert_eq!(r.varint().unwrap(), 6); // item_name
        skip_component(&mut r, 768).unwrap();
        assert_eq!(r.varint().unwrap(), 8); // lore
        assert_eq!(r.varint().unwrap(), 1); // lore line count
        skip_component(&mut r, 768).unwrap();
        assert_eq!(r.varint().unwrap(), 19); // enchantment_glint_override
        assert!(r.bool().unwrap());
        assert_eq!(r.varint().unwrap(), 15); // hide_additional_tooltip (no data)
        assert_eq!(r.remaining().len(), 0);
    }

    #[test]
    fn nbt_764_display_and_enchantments_only_when_glow() {
        let base = GuiItem {
            item: "stone".into(),
            count: 1,
            name: Some(Text::new().push("Menu", color::WHITE)),
            lore: vec![Text::new().push("Line 1", color::TEXT)],
            glow: false,
            head: None,
        };
        let no_glow = encode_slot(764, Some(&base)).unwrap();
        // Header: 0x01 (present), 0x01 (stone), 0x01 (count), 0x0A (root compound).
        assert_eq!(&no_glow[..4], &[0x01, 0x01, 0x01, 0x0A]);
        // Valid NBT compound spanning the rest of the buffer.
        let mut r = Reader::new(&no_glow[3..]);
        skip_component(&mut r, p::V1_20_3).unwrap();
        assert_eq!(r.remaining().len(), 0);

        let has_bytes =
            |haystack: &[u8], needle: &[u8]| haystack.windows(needle.len()).any(|w| w == needle);
        assert!(has_bytes(&no_glow, b"display"));
        assert!(has_bytes(&no_glow, b"Name"));
        assert!(has_bytes(&no_glow, b"Lore"));
        assert!(has_bytes(&no_glow, b"HideFlags"));
        assert!(has_bytes(&no_glow, br#""italic":false"#));
        assert!(!has_bytes(&no_glow, b"Enchantments"));

        let mut with_glow = base;
        with_glow.glow = true;
        let glow_bytes = encode_slot(764, Some(&with_glow)).unwrap();
        let mut r = Reader::new(&glow_bytes[3..]);
        skip_component(&mut r, p::V1_20_3).unwrap();
        assert_eq!(r.remaining().len(), 0);
        assert!(has_bytes(&glow_bytes, b"Enchantments"));
    }

    #[test]
    fn profile_component_byte_exact_766_770_774() {
        let uuid = uuid::Uuid::from_bytes([
            0x06, 0x9a, 0x79, 0xf4, 0x44, 0xe9, 0x47, 0x26, 0xa5, 0xbe, 0xfc, 0xa9, 0x0e, 0x38,
            0xaa, 0xf5,
        ]);

        // With textures + name + uuid
        let with_tex = GuiItem {
            head: Some(Head {
                name: Some("Notch".into()),
                uuid: Some(uuid),
                textures: Some("e30=".into()),
            }),
            ..plain("player_head", 1)
        };

        // 766: profile component id = 46 (0x2E)
        let mut expected_766 = Writer::new();
        expected_766
            .varint(1)
            .varint(item_id(766, "player_head").unwrap())
            .varint(1)
            .varint(0)
            .varint(46)
            .bool(true)
            .string("Notch")
            .bool(true)
            .uuid(&uuid)
            .varint(1)
            .string("textures")
            .string("e30=")
            .bool(false);
        assert_eq!(encode_slot(766, Some(&with_tex)).unwrap(), expected_766.0);

        // 770: profile component id = 61 (0x3D)
        let mut expected_770 = Writer::new();
        expected_770
            .varint(1)
            .varint(item_id(770, "player_head").unwrap())
            .varint(1)
            .varint(0)
            .varint(61)
            .bool(true)
            .string("Notch")
            .bool(true)
            .uuid(&uuid)
            .varint(1)
            .string("textures")
            .string("e30=")
            .bool(false);
        assert_eq!(encode_slot(770, Some(&with_tex)).unwrap(), expected_770.0);

        // 774: profile component id = 68 (0x44), partial tag (0) + 4 absent PlayerSkinPatch bytes
        let mut expected_774 = Writer::new();
        expected_774
            .varint(1)
            .varint(item_id(774, "player_head").unwrap())
            .varint(1)
            .varint(0)
            .varint(68)
            .varint(0)
            .bool(true)
            .string("Notch")
            .bool(true)
            .uuid(&uuid)
            .varint(1)
            .string("textures")
            .string("e30=")
            .bool(false)
            .bytes(&[0x00, 0x00, 0x00, 0x00]);
        assert_eq!(encode_slot(774, Some(&with_tex)).unwrap(), expected_774.0);

        // Without textures (name only)
        let without_tex = GuiItem {
            head: Some(Head {
                name: Some("Notch".into()),
                uuid: None,
                textures: None,
            }),
            ..plain("player_head", 1)
        };

        for (proto, comp_id) in [(766, 46), (770, 61)] {
            let mut exp = Writer::new();
            exp.varint(1)
                .varint(item_id(proto, "player_head").unwrap())
                .varint(1)
                .varint(0)
                .varint(comp_id)
                .bool(true)
                .string("Notch")
                .bool(false)
                .varint(0);
            assert_eq!(encode_slot(proto, Some(&without_tex)).unwrap(), exp.0);
        }

        let mut exp_774_no_tex = Writer::new();
        exp_774_no_tex
            .varint(1)
            .varint(item_id(774, "player_head").unwrap())
            .varint(1)
            .varint(0)
            .varint(68)
            .varint(0)
            .bool(true)
            .string("Notch")
            .bool(false)
            .varint(0)
            .bytes(&[0x00, 0x00, 0x00, 0x00]);
        assert_eq!(
            encode_slot(774, Some(&without_tex)).unwrap(),
            exp_774_no_tex.0
        );
    }

    #[test]
    fn nbt_skull_owner_764_contains_name_id_and_properties() {
        let has_bytes =
            |haystack: &[u8], needle: &[u8]| haystack.windows(needle.len()).any(|w| w == needle);
        let uuid = uuid::Uuid::from_bytes([
            0x06, 0x9a, 0x79, 0xf4, 0x44, 0xe9, 0x47, 0x26, 0xa5, 0xbe, 0xfc, 0xa9, 0x0e, 0x38,
            0xaa, 0xf5,
        ]);

        let with_tex = GuiItem {
            head: Some(Head {
                name: Some("Notch".into()),
                uuid: Some(uuid),
                textures: Some("e30=".into()),
            }),
            ..plain("player_head", 1)
        };
        let bytes = encode_slot(764, Some(&with_tex)).unwrap();
        // Valid NBT compound after present(1) + varint(item_id) + count(1).
        let mut r = Reader::new(&bytes);
        assert!(r.bool().unwrap());
        assert_eq!(r.varint().unwrap(), item_id(764, "player_head").unwrap());
        assert_eq!(r.bytes(1).unwrap()[0], 1);
        skip_component(&mut r, p::V1_20_3).unwrap();
        assert_eq!(r.remaining().len(), 0);

        assert!(has_bytes(&bytes, b"SkullOwner"));
        assert!(has_bytes(&bytes, b"Id"));
        assert!(has_bytes(&bytes, uuid.as_bytes()));
        assert!(has_bytes(&bytes, b"Name"));
        assert!(has_bytes(&bytes, b"Notch"));
        assert!(has_bytes(&bytes, b"Properties"));
        assert!(has_bytes(&bytes, b"textures"));
        assert!(has_bytes(&bytes, b"Value"));
        assert!(has_bytes(&bytes, b"e30="));

        // Without textures: Properties must be omitted, Id defaults to nil UUID.
        let no_tex = GuiItem {
            head: Some(Head {
                name: Some("Steve".into()),
                uuid: None,
                textures: None,
            }),
            ..plain("player_head", 1)
        };
        let bytes_no_tex = encode_slot(764, Some(&no_tex)).unwrap();
        let mut r = Reader::new(&bytes_no_tex);
        assert!(r.bool().unwrap());
        let _ = r.varint().unwrap();
        let _ = r.bytes(1).unwrap();
        skip_component(&mut r, p::V1_20_3).unwrap();
        assert_eq!(r.remaining().len(), 0);

        assert!(has_bytes(&bytes_no_tex, b"SkullOwner"));
        assert!(has_bytes(&bytes_no_tex, b"Id"));
        assert!(has_bytes(&bytes_no_tex, &[0u8; 16]));
        assert!(has_bytes(&bytes_no_tex, b"Name"));
        assert!(has_bytes(&bytes_no_tex, b"Steve"));
        assert!(!has_bytes(&bytes_no_tex, b"Properties"));
    }
}
