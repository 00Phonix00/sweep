//! Name tags via scoreboard teams (plugin API 1.5).
//!
//! Encodes `Update Teams` packets (`play_cb_teams`) across protocols 764..=777 and filters
//! backend team packets so backend teams cannot override players managed by a proxy team.

use anyhow::{Result, ensure};
use uuid::Uuid;

use crate::component::{Text, color};
use crate::protocol::{Packet, Reader, Writer};
use crate::tab::Filter;
use crate::versions::{Ids, p};
use crate::world::skip_component;

const FLAG_FRIENDLY_FIRE: u8 = 0x01;
const COLOR_RESET: i32 = 21;

const MODE_ADD: u8 = 0;
const MODE_REMOVE: u8 = 1;
const MODE_UPDATE: u8 = 2;
const MODE_JOIN: i8 = 3;

/// Per-player name tag configuration (above-head prefix/suffix/color and visibility).
#[derive(Debug, Clone, PartialEq)]
pub struct NameTag {
    pub prefix: Text,
    pub suffix: Text,
    /// Minecraft `ChatFormatting` color id (`0..=15`), or `None` for reset (`21`).
    pub color: Option<u8>,
    pub visible: bool,
}

impl Default for NameTag {
    fn default() -> Self {
        Self {
            prefix: Text::default(),
            suffix: Text::default(),
            color: None,
            visible: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TeamEntry {
    pub team_name: String,
    pub member: String,
    pub tag: NameTag,
}

/// Computes the deterministic <=16-character proxy team name for `uuid` and `order`.
///
/// Format: `"~"` + 4-digit `9999 - clamp(order.unwrap_or(0), 0, 9999)` + first 11 hex chars
/// of `uuid` (simple lowercase). Higher `order` produces a smaller digit prefix so clients
/// sort higher-ordered players first in the tab list on versions older than 1.21.2 as well.
pub fn team_name(uuid: Uuid, order: Option<i32>) -> String {
    let rank = 9999 - order.unwrap_or(0).clamp(0, 9999);
    let mut hex = [0u8; 32];
    let s = uuid.simple().encode_lower(&mut hex);
    format!("~{rank:04}{}", &s[..11])
}

pub(crate) fn add_packet(protocol: i32, ids: &Ids, team: &TeamEntry) -> Packet {
    let mut w = Writer::new();
    w.string(&team.team_name);
    w.0.push(MODE_ADD);
    write_team_info(&mut w, protocol, &team.team_name, &team.tag);
    w.varint(1).string(&team.member);
    w.packet(ids.play_cb_teams)
}

pub(crate) fn update_packet(protocol: i32, ids: &Ids, team: &TeamEntry) -> Packet {
    let mut w = Writer::new();
    w.string(&team.team_name);
    w.0.push(MODE_UPDATE);
    write_team_info(&mut w, protocol, &team.team_name, &team.tag);
    w.packet(ids.play_cb_teams)
}

pub(crate) fn remove_packet(ids: &Ids, team_name: &str) -> Packet {
    let mut w = Writer::new();
    w.string(team_name);
    w.0.push(MODE_REMOVE);
    w.packet(ids.play_cb_teams)
}

fn write_text(w: &mut Writer, protocol: i32, text: &Text) {
    if protocol < p::V1_20_3 {
        w.string(&text.to_json(protocol));
    } else {
        w.bytes(&text.encode(protocol));
    }
}

fn write_team_info(w: &mut Writer, protocol: i32, team_name: &str, tag: &NameTag) {
    let display = Text::new().push(team_name, color::WHITE);
    if protocol >= p::V26_3 {
        write_text(w, protocol, &display);
        write_text(w, protocol, &tag.prefix);
        write_text(w, protocol, &tag.suffix);
        w.varint(if tag.visible { 0 } else { 1 }).varint(0);
        if let Some(c) = tag.color.filter(|&c| c <= 15) {
            w.0.push(1);
            w.varint(i32::from(c));
        } else {
            w.0.push(0);
        }
        w.0.push(FLAG_FRIENDLY_FIRE);
        return;
    }
    write_text(w, protocol, &display);
    w.0.push(FLAG_FRIENDLY_FIRE);
    if protocol < p::V1_21_5 {
        w.string(if tag.visible { "always" } else { "never" })
            .string("always");
    } else {
        w.varint(if tag.visible { 0 } else { 1 }).varint(0);
    }
    let color_id = tag
        .color
        .filter(|&c| c <= 21)
        .map(i32::from)
        .unwrap_or(COLOR_RESET);
    w.varint(color_id);
    write_text(w, protocol, &tag.prefix);
    write_text(w, protocol, &tag.suffix);
}

/// Filters a backend `play_cb_teams` packet: strips members owned by a proxy team from
/// `add` (mode 0) and `join` (mode 3) packets, dropping a `join` packet if no members
/// remain. Unparseable packets are forwarded unchanged (`Filter::Pass`).
pub(crate) fn filter_backend(
    pk: &Packet,
    protocol: i32,
    has_proxy_team: &dyn Fn(&str) -> bool,
) -> Filter {
    match try_filter_backend(pk, protocol, has_proxy_team) {
        Ok(f) => f,
        Err(_) => Filter::Pass,
    }
}

fn try_filter_backend(
    pk: &Packet,
    protocol: i32,
    has_proxy_team: &dyn Fn(&str) -> bool,
) -> Result<Filter> {
    let mut r = pk.reader();
    r.string(32767)?;
    let mode = r.bytes(1)?[0] as i8;
    if mode != MODE_ADD as i8 && mode != MODE_JOIN {
        return Ok(Filter::Pass);
    }
    if mode == MODE_ADD as i8 {
        skip_team_info(&mut r, protocol)?;
    }
    let list_offset = pk.data.len() - r.remaining().len();
    let count = r.varint()?;
    ensure!(count >= 0, "negative team member count");

    let mut members = Vec::with_capacity((count as usize).min(256));
    for _ in 0..count {
        members.push(r.string(32767)?);
    }
    if !members.iter().any(|m| has_proxy_team(m)) {
        return Ok(Filter::Pass);
    }

    let kept: Vec<String> = members.into_iter().filter(|m| !has_proxy_team(m)).collect();
    if mode == MODE_JOIN && kept.is_empty() {
        return Ok(Filter::Drop);
    }

    let mut w = Writer::new();
    w.bytes(&pk.data[..list_offset]);
    w.varint(kept.len() as i32);
    for m in &kept {
        w.string(m);
    }
    Ok(Filter::Replace(vec![w.packet(pk.id)]))
}

fn skip_team_info(r: &mut Reader<'_>, protocol: i32) -> Result<()> {
    if protocol >= p::V26_3 {
        skip_component(r, protocol)?; // display name
        skip_component(r, protocol)?; // prefix
        skip_component(r, protocol)?; // suffix
        r.varint()?; // nametag visibility
        r.varint()?; // collision rule
        if r.bytes(1)?[0] != 0 {
            r.varint()?; // Optional<TeamColor>
        }
        r.bytes(1)?; // options (friendly flags)
        return Ok(());
    }
    skip_component(r, protocol)?; // display name
    r.bytes(1)?; // friendly flags
    if protocol < p::V1_21_5 {
        r.string(32767)?; // nametag visibility
        r.string(32767)?; // collision rule
    } else {
        r.varint()?; // nametag visibility
        r.varint()?; // collision rule
    }
    r.varint()?; // team color
    skip_component(r, protocol)?; // prefix
    skip_component(r, protocol)?; // suffix
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::versions::ids;

    fn nbt_str(buf: &mut Vec<u8>, s: &str) {
        buf.extend_from_slice(&(s.len() as u16).to_be_bytes());
        buf.extend_from_slice(s.as_bytes());
    }

    #[test]
    fn team_name_ordering_length_and_clamping() {
        let u = Uuid::parse_str("12345678-9abc-def0-1234-56789abcdef0").unwrap();
        let n_none = team_name(u, None);
        let n_zero = team_name(u, Some(0));
        let n_neg = team_name(u, Some(-42));
        let n_mid = team_name(u, Some(100));
        let n_max = team_name(u, Some(9999));
        let n_over = team_name(u, Some(12345));

        assert_eq!(n_none, "~9999123456789ab");
        assert_eq!(n_none.len(), 16);
        assert_eq!(n_none, n_zero);
        assert_eq!(n_none, n_neg);
        assert_eq!(n_mid, "~9899123456789ab");
        assert_eq!(n_max, "~0000123456789ab");
        assert_eq!(n_over, n_max);

        // Higher order sorts earlier lexicographically.
        assert!(n_max < n_mid);
        assert!(n_mid < n_zero);
    }

    #[test]
    fn encode_add_update_remove_byte_layout_across_versions() {
        let u = Uuid::from_u128(0xAABBCCDD_1122_3344_5566_778899001122);
        let tname = team_name(u, Some(42));
        let tag_colored = NameTag {
            prefix: Text::new().push("[VIP] ", "gold"),
            suffix: Text::new().push(" *", "gray"),
            color: Some(6),
            visible: true,
        };
        let tag_hidden = NameTag {
            prefix: Text::new(),
            suffix: Text::new(),
            color: None,
            visible: false,
        };

        for pr in [764, 768, 770, 775] {
            let ids = ids(pr).unwrap();
            let entry = TeamEntry {
                team_name: tname.clone(),
                member: "Alice".into(),
                tag: tag_colored.clone(),
            };

            // Add (mode 0)
            let add = add_packet(pr, &ids, &entry);
            assert_eq!(add.id, ids.play_cb_teams);
            let mut r = add.reader();
            assert_eq!(r.string(16).unwrap(), tname);
            assert_eq!(r.bytes(1).unwrap()[0], 0);
            if pr == 764 {
                let disp_json = r.string(262144).unwrap();
                assert!(disp_json.contains(&tname));
            } else {
                assert_eq!(r.remaining()[0], 0x0A);
                skip_component(&mut r, pr).unwrap();
            }
            assert_eq!(r.bytes(1).unwrap()[0], 0x01); // flags
            if pr < 770 {
                assert_eq!(r.string(40).unwrap(), "always");
                assert_eq!(r.string(40).unwrap(), "always");
            } else {
                assert_eq!(r.varint().unwrap(), 0);
                assert_eq!(r.varint().unwrap(), 0);
            }
            assert_eq!(r.varint().unwrap(), 6); // gold
            if pr == 764 {
                assert!(r.string(262144).unwrap().contains("[VIP] "));
                assert!(r.string(262144).unwrap().contains(" *"));
            } else {
                assert_eq!(r.remaining()[0], 0x0A);
                skip_component(&mut r, pr).unwrap();
                assert_eq!(r.remaining()[0], 0x0A);
                skip_component(&mut r, pr).unwrap();
            }
            assert_eq!(r.varint().unwrap(), 1);
            assert_eq!(r.string(40).unwrap(), "Alice");
            assert!(r.remaining().is_empty());

            // Update (mode 2) with hidden nametag + reset color
            let entry_hidden = TeamEntry {
                team_name: tname.clone(),
                member: "Alice".into(),
                tag: tag_hidden.clone(),
            };
            let upd = update_packet(pr, &ids, &entry_hidden);
            assert_eq!(upd.id, ids.play_cb_teams);
            let mut r = upd.reader();
            assert_eq!(r.string(16).unwrap(), tname);
            assert_eq!(r.bytes(1).unwrap()[0], 2);
            skip_component(&mut r, pr).unwrap();
            assert_eq!(r.bytes(1).unwrap()[0], 0x01);
            if pr < 770 {
                assert_eq!(r.string(40).unwrap(), "never");
                assert_eq!(r.string(40).unwrap(), "always");
            } else {
                assert_eq!(r.varint().unwrap(), 1);
                assert_eq!(r.varint().unwrap(), 0);
            }
            assert_eq!(r.varint().unwrap(), 21); // reset
            skip_component(&mut r, pr).unwrap();
            skip_component(&mut r, pr).unwrap();
            assert!(r.remaining().is_empty());

            // Remove (mode 1)
            let rem = remove_packet(&ids, &tname);
            assert_eq!(rem.id, ids.play_cb_teams);
            let mut r = rem.reader();
            assert_eq!(r.string(16).unwrap(), tname);
            assert_eq!(r.bytes(1).unwrap()[0], 1);
            assert!(r.remaining().is_empty());
        }
    }

    fn build_backend_team_add(pr: i32, team: &str, members: &[&str]) -> Packet {
        let ids = ids(pr).unwrap();
        let mut w = Writer::new();
        w.string(team).bytes(&[0]);
        write_text(&mut w, pr, &Text::new().push("Team", "white"));
        w.bytes(&[0x03]);
        if pr < 770 {
            w.string("always").string("never");
        } else {
            w.varint(0).varint(1);
        }
        w.varint(12);
        write_text(&mut w, pr, &Text::new().push("[B] ", "red"));
        write_text(&mut w, pr, &Text::new().push(" !", "gray"));
        w.varint(members.len() as i32);
        for m in members {
            w.string(m);
        }
        w.packet(ids.play_cb_teams)
    }

    fn build_backend_team_join(pr: i32, team: &str, members: &[&str]) -> Packet {
        let ids = ids(pr).unwrap();
        let mut w = Writer::new();
        w.string(team).bytes(&[3]).varint(members.len() as i32);
        for m in members {
            w.string(m);
        }
        w.packet(ids.play_cb_teams)
    }

    #[test]
    fn anti_override_strips_add_and_join_on_764_and_774() {
        let has_proxy = |name: &str| name == "ProxyOne" || name == "ProxyTwo";

        for pr in [764, 774] {
            let ids = ids(pr).unwrap();

            // Add with mixed members -> strips ProxyOne, keeps BackendOne
            let add_mixed = build_backend_team_add(pr, "red", &["ProxyOne", "BackendOne"]);
            match filter_backend(&add_mixed, pr, &has_proxy) {
                Filter::Replace(pkts) => {
                    assert_eq!(pkts.len(), 1);
                    let mut r = pkts[0].reader();
                    assert_eq!(r.string(16).unwrap(), "red");
                    assert_eq!(r.bytes(1).unwrap()[0], 0);
                    skip_team_info(&mut r, pr).unwrap();
                    assert_eq!(r.varint().unwrap(), 1);
                    assert_eq!(r.string(40).unwrap(), "BackendOne");
                    assert!(r.remaining().is_empty());
                }
                other => panic!("expected Replace, got {other:?}"),
            }

            // Add with only proxy members -> Replace with empty member list (not dropped!)
            let add_only_proxy = build_backend_team_add(pr, "red", &["ProxyOne"]);
            match filter_backend(&add_only_proxy, pr, &has_proxy) {
                Filter::Replace(pkts) => {
                    assert_eq!(pkts.len(), 1);
                    let mut r = pkts[0].reader();
                    assert_eq!(r.string(16).unwrap(), "red");
                    assert_eq!(r.bytes(1).unwrap()[0], 0);
                    skip_team_info(&mut r, pr).unwrap();
                    assert_eq!(r.varint().unwrap(), 0);
                    assert!(r.remaining().is_empty());
                }
                other => panic!("expected Replace, got {other:?}"),
            }

            // Join with mixed members -> Replace keeping BackendOne
            let join_mixed = build_backend_team_join(pr, "red", &["ProxyOne", "BackendOne"]);
            match filter_backend(&join_mixed, pr, &has_proxy) {
                Filter::Replace(pkts) => {
                    assert_eq!(pkts.len(), 1);
                    let mut r = pkts[0].reader();
                    assert_eq!(r.string(16).unwrap(), "red");
                    assert_eq!(r.bytes(1).unwrap()[0], 3);
                    assert_eq!(r.varint().unwrap(), 1);
                    assert_eq!(r.string(40).unwrap(), "BackendOne");
                    assert!(r.remaining().is_empty());
                }
                other => panic!("expected Replace, got {other:?}"),
            }

            // Join with only proxy members -> Drop
            let join_empty = build_backend_team_join(pr, "red", &["ProxyOne", "ProxyTwo"]);
            assert!(matches!(
                filter_backend(&join_empty, pr, &has_proxy),
                Filter::Drop
            ));

            // Join with no proxy members -> Pass
            let join_clean = build_backend_team_join(pr, "red", &["BackendOne"]);
            assert!(matches!(
                filter_backend(&join_clean, pr, &has_proxy),
                Filter::Pass
            ));

            // Mode 1 (remove) / mode 2 (update) / mode 4 (leave) -> Pass
            let mut w = Writer::new();
            w.string("red").bytes(&[4]).varint(1).string("ProxyOne");
            assert!(matches!(
                filter_backend(&w.packet(ids.play_cb_teams), pr, &has_proxy),
                Filter::Pass
            ));

            // Truncated/unparseable packet -> Pass
            let corrupt = Packet::new(ids.play_cb_teams, vec![0x03, b'r', b'e', b'd', 0x00]);
            assert!(matches!(
                filter_backend(&corrupt, pr, &has_proxy),
                Filter::Pass
            ));
        }
    }

    #[test]
    fn nbt_skipper_handles_nested_compounds_and_lists() {
        let pr = 774;
        let ids = ids(pr).unwrap();

        // Construct a complex anonymous network NBT compound containing:
        // - nested compound ("nested": { "flag": Byte(1), "nums": IntArray([1, 2]) })
        // - list of compounds ("extra": [ { "text": "a", "sub": [ Long(9), Long(10) ] } ])
        // - empty list ("empty": List<End>(0))
        // - byte array, long array, short, float, double
        let mut nbt = Vec::new();
        nbt.push(0x0A); // root compound

        // "text": String("hi")
        nbt.push(0x08);
        nbt_str(&mut nbt, "text");
        nbt_str(&mut nbt, "hi");

        // "nested": Compound
        nbt.push(0x0A);
        nbt_str(&mut nbt, "nested");
        nbt.push(0x01); // Byte
        nbt_str(&mut nbt, "flag");
        nbt.push(1);
        nbt.push(0x02); // Short
        nbt_str(&mut nbt, "s");
        nbt.extend_from_slice(&42i16.to_be_bytes());
        nbt.push(0x05); // Float
        nbt_str(&mut nbt, "f");
        nbt.extend_from_slice(&1.5f32.to_be_bytes());
        nbt.push(0x06); // Double
        nbt_str(&mut nbt, "d");
        nbt.extend_from_slice(&2.5f64.to_be_bytes());
        nbt.push(0x07); // ByteArray
        nbt_str(&mut nbt, "ba");
        nbt.extend_from_slice(&3i32.to_be_bytes());
        nbt.extend_from_slice(&[10, 20, 30]);
        nbt.push(0x0B); // IntArray
        nbt_str(&mut nbt, "ia");
        nbt.extend_from_slice(&2i32.to_be_bytes());
        nbt.extend_from_slice(&1i32.to_be_bytes());
        nbt.extend_from_slice(&2i32.to_be_bytes());
        nbt.push(0x0C); // LongArray
        nbt_str(&mut nbt, "la");
        nbt.extend_from_slice(&1i32.to_be_bytes());
        nbt.extend_from_slice(&99i64.to_be_bytes());
        nbt.push(0x00); // end "nested"

        // "extra": List<Compound>(1)
        nbt.push(0x09);
        nbt_str(&mut nbt, "extra");
        nbt.push(0x0A); // element type: Compound
        nbt.extend_from_slice(&1i32.to_be_bytes());
        // item 0
        nbt.push(0x08);
        nbt_str(&mut nbt, "text");
        nbt_str(&mut nbt, "a");
        nbt.push(0x09); // List<Long>(2)
        nbt_str(&mut nbt, "sub");
        nbt.push(0x04);
        nbt.extend_from_slice(&2i32.to_be_bytes());
        nbt.extend_from_slice(&9i64.to_be_bytes());
        nbt.extend_from_slice(&10i64.to_be_bytes());
        nbt.push(0x00); // end item 0

        // "empty": List<End>(0)
        nbt.push(0x09);
        nbt_str(&mut nbt, "empty");
        nbt.push(0x00);
        nbt.extend_from_slice(&0i32.to_be_bytes());

        nbt.push(0x00); // end root

        let mut w = Writer::new();
        w.string("complex")
            .bytes(&[0])
            .bytes(&nbt) // display
            .bytes(&[0x01])
            .varint(0)
            .varint(0)
            .varint(21)
            .bytes(&nbt) // prefix
            .bytes(&[0x08, 0x00, 0x02, b'o', b'k']) // suffix as bare TAG_String
            .varint(2)
            .string("ProxyPlayer")
            .string("KeepMe");
        let pkt = w.packet(ids.play_cb_teams);

        match filter_backend(&pkt, pr, &|m| m == "ProxyPlayer") {
            Filter::Replace(pkts) => {
                let mut r = pkts[0].reader();
                assert_eq!(r.string(16).unwrap(), "complex");
                assert_eq!(r.bytes(1).unwrap()[0], 0);
                skip_team_info(&mut r, pr).unwrap();
                assert_eq!(r.varint().unwrap(), 1);
                assert_eq!(r.string(40).unwrap(), "KeepMe");
                assert!(r.remaining().is_empty());
            }
            other => panic!("expected Replace, got {other:?}"),
        }

        // Unknown NBT tag -> unparseable -> Pass
        let mut bad_w = Writer::new();
        bad_w
            .string("bad")
            .bytes(&[0])
            .bytes(&[0x7F]) // invalid tag
            .varint(1)
            .string("ProxyPlayer");
        assert!(matches!(
            filter_backend(&bad_w.packet(ids.play_cb_teams), pr, &|m| m
                == "ProxyPlayer"),
            Filter::Pass
        ));
    }
}
