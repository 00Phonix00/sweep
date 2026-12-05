//! Every message the proxy shows to players, in one place so they share a style:
//! gray text, server names in aqua, problems in red.

use crate::component::Text;
use crate::component::color::*;
use crate::protocol::{Reader, Writer};
use crate::versions::{VERSION_RANGE, p};

/// A disconnect screen: bold red title, then gray details below.
fn screen(title: impl Into<String>, details: &[String]) -> Text {
    let mut t = Text::new().bold(title, ERROR);
    if !details.is_empty() {
        t = t.push("\n", TEXT);
        for d in details {
            t = t.push(format!("\n{d}"), TEXT);
        }
    }
    t
}

pub fn unsupported_version() -> Text {
    screen(
        "Unsupported Minecraft version",
        &[format!("This network supports Minecraft {VERSION_RANGE}.")],
    )
}

pub fn invalid_username() -> Text {
    screen("Invalid username", &[])
}

pub fn invalid_floodgate_data() -> Text {
    screen("Invalid Floodgate data", &[])
}

pub fn invalid_floodgate_data_length() -> Text {
    screen("Invalid Floodgate data length", &[])
}

pub fn auth_failed() -> Text {
    screen(
        "Couldn't verify your account",
        &["Make sure you're signed in to Minecraft, then try again.".into()],
    )
}

pub fn already_connected() -> Text {
    screen(
        "You're already connected",
        &["This account is already playing on the network.".into()],
    )
}

pub fn logged_in_elsewhere() -> Text {
    screen(
        "Logged in from another location",
        &["This account logged in from another session.".into()],
    )
}

pub fn server_full() -> Text {
    screen(
        "Server is full",
        &["The network has reached its maximum player capacity.".into()],
    )
}

pub fn no_server(errors: &[String]) -> Text {
    screen("Couldn't connect you to a server", errors)
}

pub fn no_server_available() -> Text {
    legacy("&cNo server is available right now. Please try again later.")
}

pub fn unknown_command() -> Text {
    legacy("&cUnknown command.")
}

pub fn timed_out() -> Text {
    screen("Timed out", &[])
}

pub fn lost_connection(server: &str) -> Text {
    screen(
        format!("Lost connection to {server}"),
        &["No other server is available right now.".into()],
    )
}

pub fn connecting(server: &str) -> Text {
    Text::new()
        .push("Connecting to ", TEXT)
        .push(server, ACCENT)
        .push("...", TEXT)
}

pub fn already_on(server: &str) -> Text {
    Text::new()
        .push("You're already on ", ERROR)
        .push(server, ACCENT)
        .push(".", TEXT)
}

pub fn unknown_server(name: &str) -> Text {
    Text::new()
        .push("There's no server called ", ERROR)
        .push(name, WHITE)
        .push(". ", TEXT)
        .link(
            "[Show servers]",
            ACCENT_DARK,
            "/server".into(),
            Text::new().push("List all servers", TEXT),
        )
}

pub fn connect_failed(server: &str, error: &str) -> Text {
    Text::new()
        .push("Couldn't connect to ", ERROR)
        .push(server, ACCENT)
        .push(": ", TEXT)
        .push(error, DIM)
}

fn moved_to(t: Text, to: &str) -> Text {
    t.push("\nYou were moved to ", TEXT)
        .push(to, ACCENT)
        .push(".", TEXT)
}

/// `reason` is the backend's Disconnect payload, embedded as-is (keeps translations).
pub fn kicked(from: &str, reason: &[u8], protocol: i32, to: &str) -> Text {
    let t = Text::new()
        .push("Kicked from ", ERROR)
        .push(from, ACCENT)
        .push(": ", TEXT)
        .raw(reason, protocol);
    moved_to(t, to)
}

pub fn went_down(from: &str, to: &str) -> Text {
    moved_to(
        Text::new().push(from, ACCENT).push(" went down.", ERROR),
        to,
    )
}

pub struct ServerEntry<'a> {
    pub name: &'a str,
    pub players: usize,
    pub offline: bool,
}

pub fn server_list(current: &str, servers: &[ServerEntry<'_>]) -> Text {
    let mut t = Text::new()
        .bold("Servers", ACCENT)
        .push(format!(" ({})", servers.len()), DIM);
    for s in servers {
        if s.name == current {
            t = t
                .push("\n  ", OK)
                .hover(
                    s.name,
                    OK,
                    Text::new().push("You are connected to this server", TEXT),
                )
                .push(format!("  {} online  you are here", s.players), DIM);
        } else if s.offline {
            t = t
                .push("\n  ", DIM)
                .push(s.name, DIM)
                .push("  offline", ERROR);
        } else {
            let hover = Text::new()
                .push("Click to connect to ", TEXT)
                .push(s.name, ACCENT);
            t = t
                .push("\n  ", DIM)
                .link(s.name, ACCENT, format!("/server {}", s.name), hover)
                .push(format!("  {} online", s.players), DIM);
        }
    }
    t
}

/// Tooltip shown next to a server name in tab completion.
pub fn suggestion_tooltip(is_current: bool, offline: bool) -> Text {
    if is_current {
        Text::new().push("You are here", OK)
    } else if offline {
        Text::new().push("Offline", ERROR)
    } else {
        Text::new().push("Connect to this server", TEXT)
    }
}

pub fn kicked_by_operator(reason: Option<&str>) -> Text {
    let mut t = Text::new().bold("You were kicked from the network", ERROR);
    if let Some(r) = reason {
        t = t.push(format!(": {r}"), TEXT);
    }
    t
}

pub fn shutdown() -> Text {
    screen("The proxy is shutting down", &[])
}

pub fn restarting() -> Text {
    legacy("&eThe proxy is restarting. Please reconnect in a few seconds.")
}

pub fn transfers_disabled() -> Text {
    screen("Transfers are not accepted on this proxy", &[])
}

pub fn alert(msg: &str) -> Text {
    Text::new()
        .bold("Alert", ACCENT)
        .push(": ", TEXT)
        .push(msg, TEXT)
}

pub fn no_permission() -> Text {
    Text::new().push("You don't have permission to use this command.", ERROR)
}

pub fn no_server_permission(server: &str) -> Text {
    Text::new()
        .push("You don't have permission to join ", ERROR)
        .push(server, ACCENT)
        .push(".", TEXT)
}

pub fn permissions_load_failed() -> Text {
    screen("Couldn't load your permissions, try again later.", &[])
}

pub fn login_rejected(reason: &str) -> Text {
    screen(reason, &[])
}

/// Encodes a raw Minecraft JSON chat component through [`Text::raw`] for `protocol`.
pub fn raw_json(json: &str, protocol: i32) -> Text {
    if protocol < p::V1_20_3 {
        let mut w = Writer::new();
        w.string(json);
        return Text::new().raw(&w.0, protocol);
    }
    match serde_json::from_str::<serde_json::Value>(json) {
        Ok(serde_json::Value::String(s)) => {
            let mut buf = vec![0x08];
            write_nbt_str(&mut buf, &s);
            Text::new().raw(&buf, protocol)
        }
        Ok(serde_json::Value::Object(map)) => {
            let mut buf = vec![0x0A];
            write_json_compound(&mut buf, &map);
            Text::new().raw(&buf, protocol)
        }
        Ok(serde_json::Value::Array(arr)) => {
            let mut map = serde_json::Map::new();
            map.insert("text".into(), serde_json::Value::String(String::new()));
            map.insert("extra".into(), serde_json::Value::Array(arr));
            let mut buf = vec![0x0A];
            write_json_compound(&mut buf, &map);
            Text::new().raw(&buf, protocol)
        }
        Ok(other) => Text::new().push(other.to_string(), WHITE),
        Err(_) => Text::new().push(json, WHITE),
    }
}

fn write_nbt_str(buf: &mut Vec<u8>, s: &str) {
    let mut len = s.len().min(u16::MAX as usize);
    while len > 0 && !s.is_char_boundary(len) {
        len -= 1;
    }
    buf.extend_from_slice(&(len as u16).to_be_bytes());
    buf.extend_from_slice(&s.as_bytes()[..len]);
}

fn json_nbt_tag(v: &serde_json::Value) -> Option<u8> {
    match v {
        serde_json::Value::Null => None,
        serde_json::Value::Bool(_) => Some(0x01),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                if i32::try_from(i).is_ok() {
                    Some(0x03)
                } else {
                    Some(0x04)
                }
            } else if let Some(u) = n.as_u64() {
                if i32::try_from(u).is_ok() {
                    Some(0x03)
                } else if i64::try_from(u).is_ok() {
                    Some(0x04)
                } else {
                    Some(0x06)
                }
            } else {
                Some(0x06)
            }
        }
        serde_json::Value::String(_) => Some(0x08),
        serde_json::Value::Array(_) => Some(0x09),
        serde_json::Value::Object(_) => Some(0x0A),
    }
}

fn write_json_nbt_payload(buf: &mut Vec<u8>, tag: u8, v: &serde_json::Value) {
    match (tag, v) {
        (0x01, serde_json::Value::Bool(b)) => buf.push(*b as u8),
        (0x03, serde_json::Value::Number(n)) => {
            let val = n
                .as_i64()
                .and_then(|i| i32::try_from(i).ok())
                .or_else(|| n.as_u64().and_then(|u| i32::try_from(u).ok()))
                .unwrap_or(0);
            buf.extend_from_slice(&val.to_be_bytes());
        }
        (0x04, serde_json::Value::Number(n)) => {
            let val = n
                .as_i64()
                .or_else(|| n.as_u64().and_then(|u| i64::try_from(u).ok()))
                .unwrap_or(0);
            buf.extend_from_slice(&val.to_be_bytes());
        }
        (0x06, serde_json::Value::Number(n)) => {
            let val = n.as_f64().unwrap_or(0.0);
            buf.extend_from_slice(&val.to_be_bytes());
        }
        (0x08, serde_json::Value::String(s)) => write_nbt_str(buf, s),
        (0x09, serde_json::Value::Array(arr)) => write_json_list(buf, arr),
        (0x0A, serde_json::Value::Object(map)) => write_json_compound(buf, map),
        _ => {}
    }
}

fn write_json_compound(buf: &mut Vec<u8>, map: &serde_json::Map<String, serde_json::Value>) {
    for (k, v) in map {
        let Some(tag) = json_nbt_tag(v) else {
            continue;
        };
        buf.push(tag);
        write_nbt_str(buf, k);
        write_json_nbt_payload(buf, tag, v);
    }
    buf.push(0x00);
}

fn write_json_list(buf: &mut Vec<u8>, arr: &[serde_json::Value]) {
    let items: Vec<(u8, &serde_json::Value)> = arr
        .iter()
        .filter_map(|v| json_nbt_tag(v).map(|t| (t, v)))
        .collect();
    let Some(&(first_tag, _)) = items.first() else {
        buf.push(0x00);
        buf.extend_from_slice(&0i32.to_be_bytes());
        return;
    };
    if items.iter().all(|(t, _)| *t == first_tag) {
        buf.push(first_tag);
        buf.extend_from_slice(&(items.len() as i32).to_be_bytes());
        for (tag, v) in items {
            write_json_nbt_payload(buf, tag, v);
        }
    } else {
        buf.push(0x0A);
        buf.extend_from_slice(&(items.len() as i32).to_be_bytes());
        for (_, v) in items {
            match v {
                serde_json::Value::Object(map) => write_json_compound(buf, map),
                serde_json::Value::String(s) => {
                    let mut map = serde_json::Map::new();
                    map.insert("text".into(), serde_json::Value::String(s.clone()));
                    write_json_compound(buf, &map);
                }
                other => {
                    let mut map = serde_json::Map::new();
                    map.insert("text".into(), serde_json::Value::String(other.to_string()));
                    write_json_compound(buf, &map);
                }
            }
        }
    }
}

pub fn command_lines(lines: &[String]) -> Text {
    let mut t = Text::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            t = t.push("\n", TEXT);
        }
        let color = if line.starts_with("Error: ") {
            ERROR
        } else {
            TEXT
        };
        t = t.push(line, color);
    }
    t
}

/// Converts `&0`-`&f` colors, `&#RRGGBB` hex RGB colors, `&l`/`&o`/`&n`/`&m`/`&k`
/// formatting codes, and `&r` reset into [`Text`] spans.
pub fn legacy(text: &str) -> Text {
    use crate::component::style;
    use std::borrow::Cow;

    let mut out = Text::new();
    let mut color: Cow<'static, str> = Cow::Borrowed(WHITE);
    let mut bold = false;
    let mut extra = 0u8;
    let mut buf = String::new();
    let mut chars = text.chars().peekable();

    let flush = |out: Text, buf: &mut String, color: &Cow<'static, str>, bold: bool, extra: u8| {
        if buf.is_empty() {
            return out;
        }
        out.styled_color(std::mem::take(buf), color.clone(), bold, extra)
    };

    while let Some(ch) = chars.next() {
        // `&&` is a literal `&` (lets plugins show player text without its color codes).
        if ch == '&' && chars.peek() == Some(&'&') {
            chars.next();
            buf.push('&');
            continue;
        }
        if ch == '&'
            && let Some(&next) = chars.peek()
        {
            if next == '#' {
                let mut lookahead = chars.clone();
                lookahead.next(); // skip '#'
                let mut hex = String::with_capacity(7);
                hex.push('#');
                let mut valid = true;
                for _ in 0..6 {
                    match lookahead.next() {
                        Some(h) if h.is_ascii_hexdigit() => hex.push(h.to_ascii_lowercase()),
                        _ => {
                            valid = false;
                            break;
                        }
                    }
                }
                if valid {
                    chars = lookahead;
                    out = flush(out, &mut buf, &color, bold, extra);
                    color = Cow::Owned(hex);
                    bold = false;
                    extra = 0;
                    continue;
                }
            }
            // Like vanilla: a color code resets the decorations; &r resets everything.
            let change = if let Some(c) = legacy_color(next) {
                Some((Cow::Borrowed(c), false, 0))
            } else {
                match next.to_ascii_lowercase() {
                    'l' => Some((color.clone(), true, extra)),
                    'o' => Some((color.clone(), bold, extra | style::ITALIC)),
                    'n' => Some((color.clone(), bold, extra | style::UNDERLINED)),
                    'm' => Some((color.clone(), bold, extra | style::STRIKETHROUGH)),
                    'k' => Some((color.clone(), bold, extra | style::OBFUSCATED)),
                    'r' => Some((Cow::Borrowed(WHITE), false, 0)),
                    _ => None,
                }
            };
            if let Some((c, b, e)) = change {
                chars.next();
                out = flush(out, &mut buf, &color, bold, extra);
                (color, bold, extra) = (c, b, e);
                continue;
            }
        }
        buf.push(ch);
    }
    flush(out, &mut buf, &color, bold, extra)
}

/// Strips `&` and `&#RRGGBB` formatting codes for plain console output.
pub fn strip_legacy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '&'
            && let Some(&next) = chars.peek()
        {
            if next == '#' {
                let mut lookahead = chars.clone();
                lookahead.next(); // skip '#'
                let valid =
                    (0..6).all(|_| matches!(lookahead.next(), Some(h) if h.is_ascii_hexdigit()));
                if valid {
                    chars = lookahead;
                    continue;
                }
            }
            if legacy_color(next).is_some()
                || matches!(next.to_ascii_lowercase(), 'k' | 'l' | 'm' | 'n' | 'o' | 'r')
            {
                chars.next();
                continue;
            }
        }
        out.push(ch);
    }
    out
}

fn legacy_color(code: char) -> Option<&'static str> {
    match code.to_ascii_lowercase() {
        '0' => Some("black"),
        '1' => Some("dark_blue"),
        '2' => Some("dark_green"),
        '3' => Some("dark_aqua"),
        '4' => Some("dark_red"),
        '5' => Some("dark_purple"),
        '6' => Some("gold"),
        '7' => Some("gray"),
        '8' => Some("dark_gray"),
        '9' => Some("blue"),
        'a' => Some("green"),
        'b' => Some("aqua"),
        'c' => Some("red"),
        'd' => Some("light_purple"),
        'e' => Some("yellow"),
        'f' => Some("white"),
        _ => None,
    }
}

/// Best-effort plain text from a Disconnect component payload.
pub fn component_to_plain(data: &[u8], protocol: i32) -> String {
    if protocol < p::V1_20_3 {
        return Reader::new(data)
            .string(262144)
            .map(|s| crate::component::json_to_plain(&s))
            .unwrap_or_default();
    }
    let mut r = Reader::new(data);
    let Ok(tag) = r.bytes(1).map(|b| b[0]) else {
        return String::new();
    };
    let mut out = String::new();
    let _ = nbt_component_to_plain(&mut r, tag, &mut out, 0);
    out
}

fn nbt_component_to_plain(
    r: &mut Reader<'_>,
    tag: u8,
    out: &mut String,
    depth: usize,
) -> anyhow::Result<()> {
    if depth > 64 {
        anyhow::bail!("NBT too deep");
    }
    match tag {
        8 => {
            let n = r.u16()? as usize;
            let bytes = r.bytes(n)?;
            out.push_str(&String::from_utf8_lossy(bytes));
        }
        10 => {
            let mut text: Option<String> = None;
            let mut translate: Option<String> = None;
            let mut extra = String::new();
            loop {
                let t = r.bytes(1)?[0];
                if t == 0 {
                    break;
                }
                let klen = r.u16()? as usize;
                let key = std::str::from_utf8(r.bytes(klen)?)?.to_owned();
                match (key.as_str(), t) {
                    ("text", 8) => {
                        let n = r.u16()? as usize;
                        text = Some(String::from_utf8_lossy(r.bytes(n)?).into_owned());
                    }
                    ("translate", 8) => {
                        let n = r.u16()? as usize;
                        translate = Some(String::from_utf8_lossy(r.bytes(n)?).into_owned());
                    }
                    ("extra", 9) => {
                        let elem = r.bytes(1)?[0];
                        let len = r.i32()?.max(0);
                        for _ in 0..len {
                            nbt_component_to_plain(r, elem, &mut extra, depth + 1)?;
                        }
                    }
                    _ => skip_nbt_value(r, t, depth + 1)?,
                }
            }
            if let Some(t) = text.or(translate) {
                out.push_str(&t);
            }
            out.push_str(&extra);
        }
        _ => skip_nbt_value(r, tag, depth)?,
    }
    Ok(())
}

fn skip_nbt_value(r: &mut Reader<'_>, tag: u8, depth: usize) -> anyhow::Result<()> {
    if depth > 64 {
        anyhow::bail!("NBT too deep");
    }
    match tag {
        0 => {}
        1 => drop(r.bytes(1)?),
        2 => drop(r.bytes(2)?),
        3 | 5 => drop(r.bytes(4)?),
        4 | 6 => drop(r.bytes(8)?),
        7 => {
            let n = r.i32()?;
            anyhow::ensure!(n >= 0, "negative NBT length");
            r.bytes(n as usize)?;
        }
        8 => {
            let n = r.u16()? as usize;
            r.bytes(n)?;
        }
        9 => {
            let elem = r.bytes(1)?[0];
            let n = r.i32()?;
            anyhow::ensure!(n >= 0, "negative NBT length");
            for _ in 0..n {
                skip_nbt_value(r, elem, depth + 1)?;
            }
        }
        10 => loop {
            let t = r.bytes(1)?[0];
            if t == 0 {
                break;
            }
            let n = r.u16()? as usize;
            r.bytes(n)?;
            skip_nbt_value(r, t, depth + 1)?;
        },
        11 => {
            let n = r.i32()?;
            anyhow::ensure!(n >= 0, "negative NBT length");
            r.bytes(n as usize * 4)?;
        }
        12 => {
            let n = r.i32()?;
            anyhow::ensure!(n >= 0, "negative NBT length");
            r.bytes(n as usize * 8)?;
        }
        t => anyhow::bail!("unknown NBT tag {t}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_parses_colors_formats_and_reset() {
        let json: serde_json::Value =
            serde_json::from_str(&legacy("&a&lHi &kX&r&cBye & B&&&7&m---&o!").to_json(p::V1_21))
                .unwrap();
        let extra = json["extra"].as_array().unwrap();
        assert_eq!(extra.len(), 5);
        assert_eq!(extra[0]["text"], "Hi ");
        assert_eq!(extra[0]["color"], "green");
        assert_eq!(extra[0]["bold"], true);
        assert_eq!(extra[1]["text"], "X");
        assert_eq!(extra[1]["bold"], true);
        assert_eq!(extra[1]["obfuscated"], true);
        assert_eq!(extra[2]["text"], "Bye & B&");
        assert_eq!(extra[2]["color"], "red");
        assert!(extra[2].get("bold").is_none());
        assert!(extra[2].get("obfuscated").is_none());
        assert_eq!(extra[3]["text"], "---");
        assert_eq!(extra[3]["color"], "gray");
        assert_eq!(extra[3]["strikethrough"], true);
        assert_eq!(extra[4]["text"], "!");
        assert_eq!(extra[4]["strikethrough"], true);
        assert_eq!(extra[4]["italic"], true);
    }

    #[test]
    fn strip_legacy_removes_formatting_codes() {
        assert_eq!(strip_legacy("&a&lHello &rWorld & B"), "Hello World & B");
    }

    #[test]
    fn component_to_plain_handles_nbt_and_json() {
        let encoded = Text::new()
            .push("bye ", ERROR)
            .bold("world", WHITE)
            .encode(p::V1_21);
        assert_eq!(component_to_plain(&encoded, p::V1_21), "bye world");

        let json_encoded = Text::new()
            .push("bye ", ERROR)
            .bold("world", WHITE)
            .encode(p::V1_20_2);
        assert_eq!(component_to_plain(&json_encoded, p::V1_20_2), "bye world");
    }

    #[test]
    fn raw_json_works_for_nbt_and_legacy_json_protocols() {
        let json = r#"{"text":"Hello","color":"aqua"}"#;
        let nbt = raw_json(json, p::V1_21).encode(p::V1_21);
        assert_eq!(component_to_plain(&nbt, p::V1_21), "Hello");

        let old = raw_json(json, p::V1_20_2).encode(p::V1_20_2);
        assert_eq!(component_to_plain(&old, p::V1_20_2), "Hello");
    }

    #[test]
    fn legacy_double_ampersand_is_literal() {
        let plain = |t: &Text| crate::component::json_to_plain(&t.to_json(767));
        assert_eq!(plain(&legacy("&&cnot red")), "&cnot red");
        assert_eq!(plain(&legacy("a && b")), "a & b");
        assert_eq!(plain(&legacy("&cred")), "red");
    }

    #[test]
    fn legacy_parses_hex_rgb_colors_and_strip_removes_them() {
        let json: serde_json::Value = serde_json::from_str(
            &legacy("&#FF55AA&lHello &#00ff00World &#123 &&#abcdef").to_json(p::V1_21),
        )
        .unwrap();
        let extra = json["extra"].as_array().unwrap();
        assert_eq!(extra.len(), 2);
        assert_eq!(extra[0]["text"], "Hello ");
        assert_eq!(extra[0]["color"], "#ff55aa");
        assert_eq!(extra[0]["bold"], true);
        assert_eq!(extra[1]["text"], "World &#123 &#abcdef");
        assert_eq!(extra[1]["color"], "#00ff00");
        assert!(extra[1].get("bold").is_none());

        assert_eq!(
            strip_legacy("&#FF55AA&lHello &#00ff00World &#123"),
            "Hello World &#123"
        );
    }
}
