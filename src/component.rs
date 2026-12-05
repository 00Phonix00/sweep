//! Chat components: colored spans with optional bold, click-to-run and hover text,
//! plus "raw" components received from a backend (e.g. kick reasons).
//!
//! Encoded as JSON before 1.20.3 and as network NBT from 1.20.3 on. 1.21.5 renamed the
//! click/hover fields (`clickEvent` -> `click_event`, ...), which is handled here.

use crate::protocol::{Reader, Writer};
use crate::versions::p;

/// Extra decorations for [`Text::styled`] (bit flags).
pub mod style {
    pub const ITALIC: u8 = 1;
    pub const UNDERLINED: u8 = 2;
    pub const STRIKETHROUGH: u8 = 4;
    pub const OBFUSCATED: u8 = 8;
}

pub mod color {
    pub const ACCENT: &str = "aqua";
    pub const ACCENT_DARK: &str = "dark_aqua";
    pub const TEXT: &str = "gray";
    pub const DIM: &str = "dark_gray";
    pub const WHITE: &str = "white";
    pub const ERROR: &str = "red";
    pub const OK: &str = "green";
}

#[derive(Debug, Clone, PartialEq)]
struct Span {
    text: String,
    color: &'static str,
    bold: bool,
    /// [`style`] flags.
    extra: u8,
    run_command: Option<String>,
    hover: Option<Text>,
}

#[derive(Debug, Clone, PartialEq)]
enum Part {
    Span(Span),
    /// A JSON component from a backend (pre-1.20.3 clients).
    Json(serde_json::Value),
    /// The payload of an NBT compound component from a backend (1.20.3+ clients).
    NbtCompound(Vec<u8>),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Text(Vec<Part>);

impl Text {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(self, s: impl Into<String>, color: &'static str) -> Self {
        self.span(s, color, |_| {})
    }

    pub fn bold(self, s: impl Into<String>, color: &'static str) -> Self {
        self.span(s, color, |sp| sp.bold = true)
    }

    /// A span with bold and any [`style`] flags.
    pub fn styled(self, s: impl Into<String>, color: &'static str, bold: bool, extra: u8) -> Self {
        self.span(s, color, |sp| {
            sp.bold = bold;
            sp.extra = extra;
        })
    }

    /// Text that runs `command` when clicked and shows `hover` when hovered.
    pub fn link(
        self,
        s: impl Into<String>,
        color: &'static str,
        command: String,
        hover: Text,
    ) -> Self {
        self.span(s, color, |sp| {
            sp.run_command = Some(command);
            sp.hover = Some(hover);
        })
    }

    pub fn hover(self, s: impl Into<String>, color: &'static str, hover: Text) -> Self {
        self.span(s, color, |sp| sp.hover = Some(hover))
    }

    fn span(
        mut self,
        s: impl Into<String>,
        color: &'static str,
        f: impl FnOnce(&mut Span),
    ) -> Self {
        let mut span = Span {
            text: s.into(),
            color,
            bold: false,
            extra: 0,
            run_command: None,
            hover: None,
        };
        f(&mut span);
        self.0.push(Part::Span(span));
        self
    }

    /// Appends a component exactly as a backend sent it in a Disconnect packet for `protocol`.
    pub fn raw(mut self, data: &[u8], protocol: i32) -> Self {
        if protocol >= p::V1_20_3 {
            match data.first() {
                Some(0x0A) => self.0.push(Part::NbtCompound(data[1..].to_vec())),
                Some(0x08) if data.len() >= 3 => {
                    let len = u16::from_be_bytes([data[1], data[2]]) as usize;
                    if let Some(s) = data.get(3..3 + len) {
                        return self.push(String::from_utf8_lossy(s), color::WHITE);
                    }
                }
                _ => {}
            }
        } else if let Ok(json) = Reader::new(data).string(262144) {
            match serde_json::from_str::<serde_json::Value>(&json) {
                Ok(serde_json::Value::String(s)) => return self.push(s, color::WHITE),
                Ok(v) => self.0.push(Part::Json(v)),
                Err(_) => return self.push(json, color::WHITE),
            }
        }
        self
    }

    /// The component in the format the given protocol expects in play/config packets.
    pub fn encode(&self, protocol: i32) -> Vec<u8> {
        encode_tag(&self.to_tag(protocol), protocol)
    }

    /// Same as [`Self::encode`], but sets `"italic": false` on the root compound
    /// (used for GUI item names and lore so Minecraft does not italicize them).
    pub fn encode_non_italic(&self, protocol: i32) -> Vec<u8> {
        encode_tag(&self.to_tag_inner(protocol, true), protocol)
    }

    /// JSON text, as used by login-phase disconnects and the server list.
    pub fn to_json(&self, protocol: i32) -> String {
        to_json(&self.to_tag(protocol)).to_string()
    }

    /// JSON text with `"italic": false` on the root compound.
    pub fn to_json_non_italic(&self, protocol: i32) -> String {
        to_json(&self.to_tag_inner(protocol, true)).to_string()
    }

    fn to_tag(&self, protocol: i32) -> Tag {
        self.to_tag_inner(protocol, false)
    }

    fn to_tag_inner(&self, protocol: i32, non_italic: bool) -> Tag {
        let mut root = vec![("text", Tag::Str(String::new()))];
        if non_italic {
            root.push(("italic", Tag::Bool(false)));
        }
        if !self.0.is_empty() {
            let extra = self.0.iter().map(|part| part_tag(part, protocol)).collect();
            root.push(("extra", Tag::List(extra)));
        }
        Tag::Compound(root)
    }
}

fn encode_tag(tag: &Tag, protocol: i32) -> Vec<u8> {
    if protocol >= p::V1_20_3 {
        encode_nbt_compound(tag)
    } else {
        let mut w = Writer::new();
        w.string(&to_json(tag).to_string());
        w.0
    }
}

pub(crate) fn encode_nbt_compound(tag: &Tag) -> Vec<u8> {
    let mut b = vec![0x0A];
    write_compound_payload(&mut b, tag);
    b
}

fn part_tag(part: &Part, protocol: i32) -> Tag {
    let modern = protocol >= p::V1_21_5;
    match part {
        Part::Json(v) => Tag::Json(v.clone()),
        Part::NbtCompound(b) => Tag::RawCompound(b.clone()),
        Part::Span(s) => {
            let mut c = vec![
                ("text", Tag::Str(s.text.clone())),
                ("color", Tag::Str(s.color.into())),
            ];
            if s.bold {
                c.push(("bold", Tag::Bool(true)));
            }
            for (flag, key) in [
                (style::ITALIC, "italic"),
                (style::UNDERLINED, "underlined"),
                (style::STRIKETHROUGH, "strikethrough"),
                (style::OBFUSCATED, "obfuscated"),
            ] {
                if s.extra & flag != 0 {
                    c.push((key, Tag::Bool(true)));
                }
            }
            if let Some(cmd) = &s.run_command {
                let (key, field) = if modern {
                    ("click_event", "command")
                } else {
                    ("clickEvent", "value")
                };
                c.push((
                    key,
                    Tag::Compound(vec![
                        ("action", Tag::Str("run_command".into())),
                        (field, Tag::Str(cmd.clone())),
                    ]),
                ));
            }
            if let Some(h) = &s.hover {
                let (key, field) = if modern {
                    ("hover_event", "value")
                } else {
                    ("hoverEvent", "contents")
                };
                c.push((
                    key,
                    Tag::Compound(vec![
                        ("action", Tag::Str("show_text".into())),
                        (field, h.to_tag(protocol)),
                    ]),
                ));
            }
            Tag::Compound(c)
        }
    }
}

/// A tiny tree that encodes to both JSON and NBT.
pub(crate) enum Tag {
    Str(String),
    Bool(bool),
    Int(i32),
    Compound(Vec<(&'static str, Tag)>),
    /// A list of compounds.
    List(Vec<Tag>),
    /// A list of strings.
    StrList(Vec<String>),
    RawCompound(Vec<u8>),
    Json(serde_json::Value),
}

fn to_json(tag: &Tag) -> serde_json::Value {
    use serde_json::Value;
    match tag {
        Tag::Str(s) => Value::String(s.clone()),
        Tag::Bool(b) => Value::Bool(*b),
        Tag::Int(n) => Value::Number((*n).into()),
        Tag::Compound(entries) => Value::Object(
            entries
                .iter()
                .map(|(k, v)| (k.to_string(), to_json(v)))
                .collect(),
        ),
        Tag::List(items) => Value::Array(items.iter().map(to_json).collect()),
        Tag::StrList(items) => Value::Array(items.iter().cloned().map(Value::String).collect()),
        Tag::Json(v) => v.clone(),
        Tag::RawCompound(_) => Value::String(String::new()), // never mixed with JSON output
    }
}

fn nbt_str(b: &mut Vec<u8>, s: &str) {
    // Modified UTF-8 differs from UTF-8 only for NUL and astral characters; fine for our text.
    b.extend_from_slice(&(s.len() as u16).to_be_bytes());
    b.extend_from_slice(s.as_bytes());
}

fn write_compound_payload(b: &mut Vec<u8>, tag: &Tag) {
    match tag {
        Tag::RawCompound(raw) => b.extend_from_slice(raw),
        Tag::Compound(entries) => {
            for (k, v) in entries {
                match v {
                    Tag::Str(s) => {
                        b.push(0x08);
                        nbt_str(b, k);
                        nbt_str(b, s);
                    }
                    Tag::Bool(x) => {
                        b.push(0x01);
                        nbt_str(b, k);
                        b.push(*x as u8);
                    }
                    Tag::Int(x) => {
                        b.push(0x03);
                        nbt_str(b, k);
                        b.extend_from_slice(&x.to_be_bytes());
                    }
                    Tag::Compound(_) | Tag::RawCompound(_) => {
                        b.push(0x0A);
                        nbt_str(b, k);
                        write_compound_payload(b, v);
                    }
                    Tag::List(items) => {
                        b.push(0x09);
                        nbt_str(b, k);
                        b.push(0x0A);
                        b.extend_from_slice(&(items.len() as i32).to_be_bytes());
                        for item in items {
                            write_compound_payload(b, item);
                        }
                    }
                    Tag::StrList(items) => {
                        b.push(0x09);
                        nbt_str(b, k);
                        b.push(0x08);
                        b.extend_from_slice(&(items.len() as i32).to_be_bytes());
                        for item in items {
                            nbt_str(b, item);
                        }
                    }
                    Tag::Json(_) => {}
                }
            }
            b.push(0x00);
        }
        // A bare string/JSON where a compound is expected: wrap it as {text: ...}.
        Tag::Str(s) => {
            write_compound_payload(b, &Tag::Compound(vec![("text", Tag::Str(s.clone()))]))
        }
        _ => b.push(0x00),
    }
}

/// Best-effort plain text from a JSON component (used for backend login kick reasons).
pub fn json_to_plain(json: &str) -> String {
    fn walk(v: &serde_json::Value, out: &mut String) {
        match v {
            serde_json::Value::String(s) => out.push_str(s),
            serde_json::Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            serde_json::Value::Object(o) => {
                if let Some(t) = o.get("text").and_then(|t| t.as_str()) {
                    out.push_str(t);
                } else if let Some(t) = o.get("translate").and_then(|t| t.as_str()) {
                    out.push_str(t);
                }
                if let Some(e) = o.get("extra") {
                    walk(e, out);
                }
            }
            _ => {}
        }
    }
    match serde_json::from_str::<serde_json::Value>(json) {
        Ok(v) => {
            let mut s = String::new();
            walk(&v, &mut s);
            s
        }
        Err(_) => json.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Text {
        Text::new().push("x", color::TEXT).link(
            "lobby",
            color::ACCENT,
            "/server lobby".into(),
            Text::new().push("Click", color::TEXT),
        )
    }

    #[test]
    fn json_click_fields_follow_version() {
        let old: serde_json::Value = serde_json::from_str(&sample().to_json(p::V1_21)).unwrap();
        let link = &old["extra"][1];
        assert_eq!(link["clickEvent"]["value"], "/server lobby");
        assert_eq!(link["hoverEvent"]["contents"]["extra"][0]["text"], "Click");

        let new: serde_json::Value = serde_json::from_str(&sample().to_json(p::V1_21_5)).unwrap();
        let link = &new["extra"][1];
        assert_eq!(link["click_event"]["command"], "/server lobby");
        assert_eq!(link["hover_event"]["value"]["extra"][0]["text"], "Click");
    }

    #[test]
    fn empty_text_has_no_extra() {
        let v: serde_json::Value = serde_json::from_str(&Text::new().to_json(p::V1_21)).unwrap();
        assert!(v.get("extra").is_none());
    }

    #[test]
    fn raw_nbt_reason_is_embedded() {
        let reason = Text::new().push("bye", color::WHITE).encode(p::V1_21);
        let wrapped = Text::new()
            .push("Kicked: ", color::ERROR)
            .raw(&reason, p::V1_21)
            .encode(p::V1_21);
        // root compound, and the original payload appears verbatim inside the extra list
        assert_eq!(wrapped[0], 0x0A);
        assert!(wrapped.windows(reason.len() - 1).any(|w| w == &reason[1..]));
        // balanced: decoding with a tiny walker consumes the whole buffer
        assert_eq!(skip_compound(&wrapped[1..]), wrapped.len() - 1);
    }

    /// Returns the length of an NBT compound payload (test helper; handles our tag types).
    fn skip_compound(b: &[u8]) -> usize {
        let mut i = 0;
        loop {
            let t = b[i];
            i += 1;
            if t == 0 {
                return i;
            }
            let n = u16::from_be_bytes([b[i], b[i + 1]]) as usize;
            i += 2 + n;
            i += skip_payload(t, &b[i..]);
        }
    }

    fn skip_payload(t: u8, b: &[u8]) -> usize {
        match t {
            0x01 => 1,
            0x08 => 2 + u16::from_be_bytes([b[0], b[1]]) as usize,
            0x0A => skip_compound(b),
            0x09 => {
                let et = b[0];
                let len = i32::from_be_bytes(b[1..5].try_into().unwrap());
                let mut i = 5;
                for _ in 0..len {
                    i += skip_payload(et, &b[i..]);
                }
                i
            }
            _ => panic!("unexpected tag {t}"),
        }
    }

    #[test]
    fn non_italic_sets_root_flag_without_changing_normal() {
        let t = Text::new().push("Shop", color::ACCENT);

        let normal: serde_json::Value = serde_json::from_str(&t.to_json(p::V1_21)).unwrap();
        assert!(normal.get("italic").is_none());

        let non_it: serde_json::Value =
            serde_json::from_str(&t.to_json_non_italic(p::V1_21)).unwrap();
        assert_eq!(non_it["italic"], serde_json::Value::Bool(false));
        assert_eq!(non_it["extra"][0]["text"], "Shop");

        // Pre-1.20.3: VarInt-prefixed JSON string with italic:false.
        let legacy = t.encode_non_italic(p::V1_20_2);
        let legacy_json = Reader::new(&legacy).string(4096).unwrap();
        let v: serde_json::Value = serde_json::from_str(&legacy_json).unwrap();
        assert_eq!(v["italic"], serde_json::Value::Bool(false));

        // 1.20.3+: network NBT root compound containing TAG_Byte("italic") = 0.
        let nbt = t.encode_non_italic(p::V1_20_3);
        assert_eq!(nbt[0], 0x0A);
        assert_eq!(skip_compound(&nbt[1..]), nbt.len() - 1);
        let needle = [0x01u8, 0x00, 0x06, b'i', b't', b'a', b'l', b'i', b'c', 0x00];
        assert!(nbt.windows(needle.len()).any(|w| w == needle));
        assert!(
            !t.encode(p::V1_20_3)
                .windows(needle.len())
                .any(|w| w == needle)
        );
    }
}
