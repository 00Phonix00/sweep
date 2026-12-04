//! Every message the proxy shows to players, in one place so they share a style:
//! gray text, server names in aqua, problems in red.

use crate::component::Text;
use crate::component::color::*;
use crate::versions::VERSION_RANGE;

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
