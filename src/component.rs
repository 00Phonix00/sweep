//! Chat components: colored spans with optional bold, click-to-run and hover text,
//! plus "raw" components received from a backend (e.g. kick reasons).
//!
//! Encoded as JSON before 1.20.3 and as network NBT from 1.20.3 on. 1.21.5 renamed the
//! click/hover fields (`clickEvent` -> `click_event`, ...), which is handled here.

use std::borrow::Cow;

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

/// Supported click actions on a chat component span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClickAction {
    RunCommand(String),
    SuggestCommand(String),
    OpenUrl(String),
    CopyToClipboard(String),
}

const VALID_NAMED_COLORS: &[&str] = &[
    "black",
    "dark_blue",
    "dark_green",
    "dark_aqua",
    "dark_red",
    "dark_purple",
    "gold",
    "gray",
    "dark_gray",
    "blue",
    "green",
    "aqua",
    "red",
    "light_purple",
    "yellow",
    "white",
];

const MAX_COMPONENT_DEPTH: usize = 16;

/// Returns `true` if `s` is a valid Minecraft named color or `#RRGGBB` hex color.
pub fn is_valid_color(s: &str) -> bool {
    if let Some(hex) = s.strip_prefix('#') {
        hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())
    } else {
        VALID_NAMED_COLORS.contains(&s)
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Span {
    text: String,
    color: Option<Cow<'static, str>>,
    bold: Option<bool>,
    italic: Option<bool>,
    underlined: Option<bool>,
    strikethrough: Option<bool>,
    obfuscated: Option<bool>,
    click: Option<ClickAction>,
    hover: Option<Text>,
    children: Vec<Part>,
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
        self.span(s, Some(Cow::Borrowed(color)), |_| {})
    }

    pub fn bold(self, s: impl Into<String>, color: &'static str) -> Self {
        self.span(s, Some(Cow::Borrowed(color)), |sp| sp.bold = Some(true))
    }

    /// A span with bold and any [`style`] flags.
    pub fn styled(self, s: impl Into<String>, color: &'static str, bold: bool, extra: u8) -> Self {
        self.styled_color(s, Cow::Borrowed(color), bold, extra)
    }

    /// A span with a named or `#RRGGBB` color, bold, and any [`style`] flags.
    pub fn styled_color(
        self,
        s: impl Into<String>,
        color: impl Into<Cow<'static, str>>,
        bold: bool,
        extra: u8,
    ) -> Self {
        self.span(s, Some(color.into()), |sp| {
            sp.bold = bold.then_some(true);
            sp.italic = (extra & style::ITALIC != 0).then_some(true);
            sp.underlined = (extra & style::UNDERLINED != 0).then_some(true);
            sp.strikethrough = (extra & style::STRIKETHROUGH != 0).then_some(true);
            sp.obfuscated = (extra & style::OBFUSCATED != 0).then_some(true);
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
        self.span(s, Some(Cow::Borrowed(color)), |sp| {
            sp.click = Some(ClickAction::RunCommand(command));
            sp.hover = Some(hover);
        })
    }

    pub fn hover(self, s: impl Into<String>, color: &'static str, hover: Text) -> Self {
        self.span(s, Some(Cow::Borrowed(color)), |sp| sp.hover = Some(hover))
    }

    /// Parses a structured plugin component JSON value into [`Text`].
    ///
    /// Accepts a string (parsed as legacy `&` / `&#RRGGBB` text), an array of components,
    /// or an object with optional `text`, `color` (named or `#RRGGBB`), `bold`, `italic`,
    /// `underlined`, `strikethrough`, `obfuscated`, `click` (`{action, value}`), `hover`
    /// (string or nested component), and `extra` / `children` (array of child components).
    pub fn from_component_json(val: &serde_json::Value) -> Result<Self, String> {
        let parts = parse_component_parts(val, 0)?;
        Ok(Self(parts))
    }

    fn span(
        mut self,
        s: impl Into<String>,
        color: Option<Cow<'static, str>>,
        f: impl FnOnce(&mut Span),
    ) -> Self {
        let mut span = Span {
            text: s.into(),
            color,
            bold: None,
            italic: None,
            underlined: None,
            strikethrough: None,
            obfuscated: None,
            click: None,
            hover: None,
            children: Vec::new(),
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
            let mut c = vec![("text", Tag::Str(s.text.clone()))];
            if let Some(color) = &s.color {
                c.push(("color", Tag::Str(color.as_ref().to_owned())));
            }
            for (val, key) in [
                (s.bold, "bold"),
                (s.italic, "italic"),
                (s.underlined, "underlined"),
                (s.strikethrough, "strikethrough"),
                (s.obfuscated, "obfuscated"),
            ] {
                if let Some(b) = val {
                    c.push((key, Tag::Bool(b)));
                }
            }
            if let Some(click) = &s.click {
                let key = if modern { "click_event" } else { "clickEvent" };
                let (action, field, val) = match click {
                    ClickAction::RunCommand(v) => {
                        ("run_command", if modern { "command" } else { "value" }, v)
                    }
                    ClickAction::SuggestCommand(v) => (
                        "suggest_command",
                        if modern { "command" } else { "value" },
                        v,
                    ),
                    ClickAction::OpenUrl(v) => {
                        ("open_url", if modern { "url" } else { "value" }, v)
                    }
                    ClickAction::CopyToClipboard(v) => ("copy_to_clipboard", "value", v),
                };
                c.push((
                    key,
                    Tag::Compound(vec![
                        ("action", Tag::Str(action.into())),
                        (field, Tag::Str(val.clone())),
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
            if !s.children.is_empty() {
                let extra = s.children.iter().map(|p| part_tag(p, protocol)).collect();
                c.push(("extra", Tag::List(extra)));
            }
            Tag::Compound(c)
        }
    }
}

fn parse_component_parts(val: &serde_json::Value, depth: usize) -> Result<Vec<Part>, String> {
    if depth > MAX_COMPONENT_DEPTH {
        return Err("component nesting depth exceeded".into());
    }
    match val {
        serde_json::Value::String(s) => Ok(crate::messages::legacy(s).0),
        serde_json::Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.extend(parse_component_parts(item, depth + 1)?);
            }
            Ok(out)
        }
        serde_json::Value::Object(obj) => {
            let text = match obj.get("text") {
                None | Some(serde_json::Value::Null) => String::new(),
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(_) => return Err("invalid component 'text'".into()),
            };
            let color = match obj.get("color") {
                None | Some(serde_json::Value::Null) => None,
                Some(serde_json::Value::String(c)) => {
                    let normalized = c.to_ascii_lowercase();
                    if !is_valid_color(&normalized) {
                        return Err(format!("invalid component color '{c}'"));
                    }
                    Some(Cow::Owned(normalized))
                }
                Some(_) => return Err("invalid component 'color'".into()),
            };
            let opt_bool = |field: &str| -> Result<Option<bool>, String> {
                match obj.get(field) {
                    None | Some(serde_json::Value::Null) => Ok(None),
                    Some(serde_json::Value::Bool(b)) => Ok(Some(*b)),
                    Some(_) => Err(format!("invalid component '{field}'")),
                }
            };
            let bold = opt_bool("bold")?;
            let italic = opt_bool("italic")?;
            let underlined = opt_bool("underlined")?;
            let strikethrough = opt_bool("strikethrough")?;
            let obfuscated = opt_bool("obfuscated")?;

            let click = match obj.get("click") {
                None | Some(serde_json::Value::Null) => None,
                Some(serde_json::Value::Object(cobj)) => {
                    let Some(action) = cobj.get("action").and_then(serde_json::Value::as_str)
                    else {
                        return Err("missing click 'action'".into());
                    };
                    let Some(value) = cobj.get("value").and_then(serde_json::Value::as_str) else {
                        return Err("missing click 'value'".into());
                    };
                    let parsed = match action {
                        "run_command" => ClickAction::RunCommand(value.to_string()),
                        "suggest_command" => ClickAction::SuggestCommand(value.to_string()),
                        "open_url" => ClickAction::OpenUrl(value.to_string()),
                        "copy_to_clipboard" => ClickAction::CopyToClipboard(value.to_string()),
                        other => return Err(format!("unknown click action '{other}'")),
                    };
                    Some(parsed)
                }
                Some(_) => return Err("invalid component 'click'".into()),
            };

            let hover = match obj.get("hover") {
                None | Some(serde_json::Value::Null) => None,
                Some(h) => Some(Text(parse_component_parts(h, depth + 1)?)),
            };

            let children_val = obj.get("extra").or_else(|| obj.get("children"));
            let children = match children_val {
                None | Some(serde_json::Value::Null) => Vec::new(),
                Some(serde_json::Value::Array(arr)) => {
                    let mut out = Vec::with_capacity(arr.len());
                    for child in arr {
                        out.extend(parse_component_parts(child, depth + 1)?);
                    }
                    out
                }
                Some(_) => return Err("invalid component 'extra'".into()),
            };

            Ok(vec![Part::Span(Span {
                text,
                color,
                bold,
                italic,
                underlined,
                strikethrough,
                obfuscated,
                click,
                hover,
                children,
            })])
        }
        _ => Err("component must be an object, array, or string".into()),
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

    #[test]
    fn from_component_json_supports_hex_styles_clicks_hover_and_children() {
        let input = serde_json::json!({
            "text": "Visit ",
            "color": "#FF55AA",
            "bold": true,
            "italic": false,
            "click": { "action": "open_url", "value": "https://example.com" },
            "hover": "&eClick to open",
            "extra": [
                {
                    "text": "Docs",
                    "color": "aqua",
                    "underlined": true,
                    "click": { "action": "suggest_command", "value": "/help " }
                },
                {
                    "text": " [copy]",
                    "click": { "action": "copy_to_clipboard", "value": "play.example.com" }
                }
            ]
        });

        let t = Text::from_component_json(&input).unwrap();

        // Pre-1.21.5 JSON
        let old: serde_json::Value = serde_json::from_str(&t.to_json(p::V1_21)).unwrap();
        let root_span = &old["extra"][0];
        assert_eq!(root_span["text"], "Visit ");
        assert_eq!(root_span["color"], "#ff55aa");
        assert_eq!(root_span["bold"], true);
        assert_eq!(root_span["italic"], false);
        assert_eq!(root_span["clickEvent"]["action"], "open_url");
        assert_eq!(root_span["clickEvent"]["value"], "https://example.com");
        assert_eq!(
            root_span["hoverEvent"]["contents"]["extra"][0]["text"],
            "Click to open"
        );
        assert_eq!(
            root_span["hoverEvent"]["contents"]["extra"][0]["color"],
            "yellow"
        );
        assert_eq!(root_span["extra"][0]["text"], "Docs");
        assert_eq!(root_span["extra"][0]["underlined"], true);
        assert_eq!(
            root_span["extra"][0]["clickEvent"]["action"],
            "suggest_command"
        );
        assert_eq!(root_span["extra"][0]["clickEvent"]["value"], "/help ");
        assert_eq!(
            root_span["extra"][1]["clickEvent"]["action"],
            "copy_to_clipboard"
        );
        assert_eq!(
            root_span["extra"][1]["clickEvent"]["value"],
            "play.example.com"
        );

        // 1.21.5+ JSON (click_event / hover_event renamed fields)
        let modern: serde_json::Value = serde_json::from_str(&t.to_json(p::V1_21_5)).unwrap();
        let m_span = &modern["extra"][0];
        assert_eq!(m_span["click_event"]["action"], "open_url");
        assert_eq!(m_span["click_event"]["url"], "https://example.com");
        assert_eq!(
            m_span["hover_event"]["value"]["extra"][0]["text"],
            "Click to open"
        );
        assert_eq!(
            m_span["extra"][0]["click_event"]["action"],
            "suggest_command"
        );
        assert_eq!(m_span["extra"][0]["click_event"]["command"], "/help ");
        assert_eq!(
            m_span["extra"][1]["click_event"]["action"],
            "copy_to_clipboard"
        );
        assert_eq!(
            m_span["extra"][1]["click_event"]["value"],
            "play.example.com"
        );

        // Balanced NBT encoding for 1.21.5+
        let nbt = t.encode(p::V1_21_5);
        assert_eq!(nbt[0], 0x0A);
        assert_eq!(skip_compound(&nbt[1..]), nbt.len() - 1);
    }

    #[test]
    fn from_component_json_validates_errors() {
        assert!(Text::from_component_json(&serde_json::json!({"color": "notacolor"})).is_err());
        assert!(Text::from_component_json(&serde_json::json!({"color": "#12345"})).is_err());
        assert!(
            Text::from_component_json(&serde_json::json!({
                "click": {"action": "bad", "value": "x"}
            }))
            .is_err()
        );
        assert!(
            Text::from_component_json(&serde_json::json!({
                "click": {"action": "run_command"}
            }))
            .is_err()
        );
        assert!(Text::from_component_json(&serde_json::json!(42)).is_err());
    }
}
