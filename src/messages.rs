//! Every message the proxy shows to players, in one place so they share a style:
//! gray text, server names in aqua, problems in red.

use crate::component::Text;
use crate::component::color::*;
use crate::protocol::Reader;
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

pub fn no_server(errors: &[String]) -> Text {
    screen("Couldn't connect you to a server", errors)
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

/// Converts `&0`-`&f` colors, `&l` bold, and `&r` reset into [`Text`] spans.
/// Other Minecraft formatting codes (`&k`, `&m`, `&n`, `&o`) are ignored.
pub fn legacy(text: &str) -> Text {
    let mut out = Text::new();
    let mut color = WHITE;
    let mut bold = false;
    let mut buf = String::new();
    let mut chars = text.chars().peekable();

    let flush = |out: Text, buf: &mut String, color: &'static str, bold: bool| -> Text {
        if buf.is_empty() {
            return out;
        }
        let s = std::mem::take(buf);
        if bold {
            out.bold(s, color)
        } else {
            out.push(s, color)
        }
    };

    while let Some(ch) = chars.next() {
        if ch == '&'
            && let Some(&next) = chars.peek()
        {
            if let Some(next_color) = legacy_color(next) {
                chars.next();
                out = flush(out, &mut buf, color, bold);
                color = next_color;
                bold = false;
                continue;
            }
            match next.to_ascii_lowercase() {
                'l' => {
                    chars.next();
                    out = flush(out, &mut buf, color, bold);
                    bold = true;
                    continue;
                }
                'r' => {
                    chars.next();
                    out = flush(out, &mut buf, color, bold);
                    color = WHITE;
                    bold = false;
                    continue;
                }
                'k' | 'm' | 'n' | 'o' => {
                    chars.next();
                    continue;
                }
                _ => {}
            }
        }
        buf.push(ch);
    }
    flush(out, &mut buf, color, bold)
}

/// Strips `&` formatting codes for plain console output.
pub fn strip_legacy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '&'
            && let Some(&next) = chars.peek()
            && (legacy_color(next).is_some()
                || matches!(next.to_ascii_lowercase(), 'k' | 'l' | 'm' | 'n' | 'o' | 'r'))
        {
            chars.next();
            continue;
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
    fn legacy_parses_colors_bold_reset_and_ignores_others() {
        let json: serde_json::Value =
            serde_json::from_str(&legacy("&a&lHi &kX&r&cBye & B&").to_json(p::V1_21)).unwrap();
        let extra = json["extra"].as_array().unwrap();
        assert_eq!(extra.len(), 2);
        assert_eq!(extra[0]["text"], "Hi X");
        assert_eq!(extra[0]["color"], "green");
        assert_eq!(extra[0]["bold"], true);
        assert_eq!(extra[1]["text"], "Bye & B&");
        assert_eq!(extra[1]["color"], "red");
        assert!(extra[1].get("bold").is_none());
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
}
