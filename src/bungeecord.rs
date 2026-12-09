//! The BungeeCord plugin messaging channel (`bungeecord:main`, legacy `BungeeCord`),
//! which backend plugins (server selectors, hubs, ...) use to talk to the proxy.
//! Protocol: https://www.spigotmc.org/wiki/bukkit-bungee-plugin-messaging-channel/
//!
//! # Integration
//!
//! When a backend server sends a `ClientboundPluginMessage` (Play phase) whose
//! channel satisfies [`is_channel`], and `config.bungee_plugin_channel` is enabled:
//! 1. Call [`parse`] on the packet payload to decode a [`Request`].
//! 2. Call [`handle`] with the sender's [`SenderInfo`] and a [`Network`] view.
//! 3. Execute each returned [`Action`]:
//!    - [`Action::Reply`] goes back to the sender's backend on the same channel.
//!    - [`Action::Forward`] / [`Action::ForwardToPlayer`] go to the target backend(s)
//!      on the BungeeCord channel (`bungeecord:main` for 1.13+ backends, `BungeeCord`
//!      for older ones).

use std::net::{IpAddr, SocketAddr};

use anyhow::{Context, Result, bail};
use uuid::Uuid;

/// Plugin channel identifier on Minecraft 1.13+.
pub const MODERN_CHANNEL: &str = "bungeecord:main";

/// Legacy plugin channel identifier on Minecraft 1.12.2 and older.
pub const LEGACY_CHANNEL: &str = "BungeeCord";

/// Returns `true` if `name` is the modern (`bungeecord:main`) or legacy
/// (`BungeeCord`) BungeeCord plugin messaging channel.
pub fn is_channel(name: &str) -> bool {
    name == MODERN_CHANNEL || name == LEGACY_CHANNEL
}

/// Information about a connected player on the proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerInfo {
    pub name: String,
    pub uuid: Uuid,
    pub addr: SocketAddr,
    /// Name of the backend server the player is currently connected to.
    pub server: String,
}

/// Information about a registered backend server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    pub name: String,
    /// Address string as configured (`"host:port"`, e.g. `"127.0.0.1:30066"`).
    pub address: String,
}

/// The player whose backend connection sent the plugin message.
pub type SenderInfo = PlayerInfo;

/// Read-only view of proxy state needed to answer BungeeCord queries and
/// resolve targets case-insensitively.
pub trait Network {
    /// All currently online players.
    fn players(&self) -> Vec<PlayerInfo>;

    /// Publicly visible online players (excludes vanished players).
    fn visible_players(&self) -> Vec<PlayerInfo> {
        self.players()
    }

    /// All registered backend servers.
    fn servers(&self) -> Vec<ServerInfo>;

    /// Total online player count across the proxy.
    fn total_player_count(&self) -> usize {
        self.players().len()
    }

    /// Publicly visible online player count across the proxy (excludes vanished players).
    fn visible_total_player_count(&self) -> usize {
        self.visible_players().len()
    }

    /// Number of online players on `server` (case-insensitive).
    fn server_player_count(&self, server: &str) -> usize {
        self.players()
            .into_iter()
            .filter(|p| p.server.eq_ignore_ascii_case(server))
            .count()
    }

    /// Publicly visible online player count on `server` (case-insensitive, excludes vanished).
    fn visible_server_player_count(&self, server: &str) -> usize {
        self.visible_players()
            .into_iter()
            .filter(|p| p.server.eq_ignore_ascii_case(server))
            .count()
    }

    /// Look up an online player by username (case-insensitive).
    fn player(&self, name: &str) -> Option<PlayerInfo> {
        self.players()
            .into_iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
    }

    /// Look up a registered server by name (case-insensitive).
    fn server(&self, name: &str) -> Option<ServerInfo> {
        self.servers()
            .into_iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    }
}

/// A decoded BungeeCord plugin message request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Connect {
        server: String,
    },
    ConnectOther {
        player: String,
        server: String,
    },
    Ip,
    IpOther {
        player: String,
    },
    PlayerCount {
        server: String,
    },
    PlayerList {
        server: String,
    },
    GetServers,
    GetServer,
    GetPlayerServer {
        player: String,
    },
    Uuid,
    UuidOther {
        player: String,
    },
    ServerIp {
        server: String,
    },
    Message {
        target: String,
        text: String,
    },
    MessageRaw {
        target: String,
        json: String,
    },
    KickPlayer {
        player: String,
        reason: String,
    },
    KickPlayerRaw {
        player: String,
        json: String,
    },
    Forward {
        target: String,
        channel: String,
        data: Vec<u8>,
    },
    ForwardToPlayer {
        player: String,
        channel: String,
        data: Vec<u8>,
    },
}

/// Text payload for [`Action::Message`] and [`Action::Kick`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageText {
    /// Legacy section-sign (`§`) formatted string.
    Legacy(String),
    /// Raw Minecraft JSON chat component.
    Json(String),
}

/// Side effect produced by handling a BungeeCord [`Request`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Send this already-encoded reply back to the sender's backend server on the same channel.
    Reply(Vec<u8>),
    /// Connect `player` to `server`.
    Connect { player: String, server: String },
    /// Deliver `text` to `player_or_all` (`"ALL"` broadcasts to every online player;
    /// otherwise it is the resolved canonical username).
    Message {
        player_or_all: String,
        text: MessageText,
    },
    /// Disconnect `player` with `reason`.
    Kick { player: String, reason: MessageText },
    /// Forward a custom plugin message to every server in `servers` on the BungeeCord channel.
    ///
    /// `payload` is already wire-encoded as backends expect:
    /// `writeUTF(channel)` + `writeShort(data.len() as i16)` + `data`.
    Forward {
        servers: Vec<String>,
        channel: String,
        payload: Vec<u8>,
    },
    /// Forward a custom plugin message to the backend server hosting `player`.
    ///
    /// `payload` is already wire-encoded as `writeUTF(channel)` + `writeShort(data.len() as i16)` + `data`.
    ForwardToPlayer { player: String, payload: Vec<u8> },
}

/// Parses a BungeeCord plugin message payload encoded in Java `DataOutput` format.
pub fn parse(data: &[u8]) -> Result<Request> {
    let mut cursor = data;
    let subchannel = read_utf(&mut cursor).context("reading BungeeCord subchannel")?;
    match subchannel.as_str() {
        "Connect" => Ok(Request::Connect {
            server: read_utf(&mut cursor).context("Connect server")?,
        }),
        "ConnectOther" => Ok(Request::ConnectOther {
            player: read_utf(&mut cursor).context("ConnectOther player")?,
            server: read_utf(&mut cursor).context("ConnectOther server")?,
        }),
        "IP" => Ok(Request::Ip),
        "IPOther" => Ok(Request::IpOther {
            player: read_utf(&mut cursor).context("IPOther player")?,
        }),
        "PlayerCount" => Ok(Request::PlayerCount {
            server: read_utf(&mut cursor).context("PlayerCount server")?,
        }),
        "PlayerList" => Ok(Request::PlayerList {
            server: read_utf(&mut cursor).context("PlayerList server")?,
        }),
        "GetServers" => Ok(Request::GetServers),
        "GetServer" => Ok(Request::GetServer),
        "GetPlayerServer" => Ok(Request::GetPlayerServer {
            player: read_utf(&mut cursor).context("GetPlayerServer player")?,
        }),
        "UUID" => Ok(Request::Uuid),
        "UUIDOther" => Ok(Request::UuidOther {
            player: read_utf(&mut cursor).context("UUIDOther player")?,
        }),
        "ServerIP" => Ok(Request::ServerIp {
            server: read_utf(&mut cursor).context("ServerIP server")?,
        }),
        "Message" => Ok(Request::Message {
            target: read_utf(&mut cursor).context("Message target")?,
            text: read_utf(&mut cursor).context("Message text")?,
        }),
        "MessageRaw" => Ok(Request::MessageRaw {
            target: read_utf(&mut cursor).context("MessageRaw target")?,
            json: read_utf(&mut cursor).context("MessageRaw json")?,
        }),
        "KickPlayer" => Ok(Request::KickPlayer {
            player: read_utf(&mut cursor).context("KickPlayer player")?,
            reason: read_utf(&mut cursor).context("KickPlayer reason")?,
        }),
        "KickPlayerRaw" => Ok(Request::KickPlayerRaw {
            player: read_utf(&mut cursor).context("KickPlayerRaw player")?,
            json: read_utf(&mut cursor).context("KickPlayerRaw json")?,
        }),
        "Forward" => {
            let target = read_utf(&mut cursor).context("Forward target")?;
            let channel = read_utf(&mut cursor).context("Forward channel")?;
            let data = read_short_bytes(&mut cursor).context("Forward data")?;
            Ok(Request::Forward {
                target,
                channel,
                data,
            })
        }
        "ForwardToPlayer" => {
            let player = read_utf(&mut cursor).context("ForwardToPlayer player")?;
            let channel = read_utf(&mut cursor).context("ForwardToPlayer channel")?;
            let data = read_short_bytes(&mut cursor).context("ForwardToPlayer data")?;
            Ok(Request::ForwardToPlayer {
                player,
                channel,
                data,
            })
        }
        other => bail!("unknown BungeeCord subchannel: {other}"),
    }
}

/// Evaluates a parsed [`Request`] against `net` on behalf of `sender`.
///
/// Mirrors Velocity's `BungeeCordMessageResponder`: unknown players or servers
/// silently produce no actions instead of errors.
pub fn handle(request: Request, sender: &SenderInfo, net: &dyn Network) -> Vec<Action> {
    match request {
        Request::Connect { server } => net
            .server(&server)
            .map(|s| Action::Connect {
                player: sender.name.clone(),
                server: s.name,
            })
            .into_iter()
            .collect(),

        Request::ConnectOther { player, server } => {
            match (net.player(&player), net.server(&server)) {
                (Some(p), Some(s)) => vec![Action::Connect {
                    player: p.name,
                    server: s.name,
                }],
                _ => Vec::new(),
            }
        }

        Request::Ip => reply(|buf| {
            write_utf(buf, "IP")?;
            write_utf(buf, &sender.addr.ip().to_string())?;
            write_i32(buf, i32::from(sender.addr.port()));
            Ok(())
        }),

        Request::IpOther { player } => {
            let Some(target) = net.player(&player) else {
                return Vec::new();
            };
            reply(|buf| {
                write_utf(buf, "IPOther")?;
                write_utf(buf, &target.addr.ip().to_string())?;
                write_i32(buf, i32::from(target.addr.port()));
                Ok(())
            })
        }

        Request::PlayerCount { server } => handle_player_count(&server, net),
        Request::PlayerList { server } => handle_player_list(&server, net),

        Request::GetServers => {
            let names: Vec<String> = net.servers().into_iter().map(|s| s.name).collect();
            reply(|buf| {
                write_utf(buf, "GetServers")?;
                write_utf(buf, &names.join(", "))?;
                Ok(())
            })
        }

        Request::GetServer => {
            let current = net
                .server(&sender.server)
                .map(|s| s.name)
                .unwrap_or_else(|| sender.server.clone());
            reply(|buf| {
                write_utf(buf, "GetServer")?;
                write_utf(buf, &current)?;
                Ok(())
            })
        }

        Request::GetPlayerServer { player } => {
            let Some(target) = net.player(&player) else {
                return Vec::new();
            };
            if target.server.is_empty() {
                return Vec::new();
            }
            let current = net
                .server(&target.server)
                .map(|s| s.name)
                .unwrap_or(target.server);
            reply(|buf| {
                write_utf(buf, "GetPlayerServer")?;
                write_utf(buf, &current)?;
                Ok(())
            })
        }

        // BungeeCord's `ProxiedPlayer.getUUID()` and Velocity's `UuidUtils.toUndashed()`
        // both return the 32-character lowercase hex UUID without dashes.
        Request::Uuid => reply(|buf| {
            write_utf(buf, "UUID")?;
            write_utf(buf, &sender.uuid.simple().to_string())?;
            Ok(())
        }),

        Request::UuidOther { player } => {
            let Some(target) = net.player(&player) else {
                return Vec::new();
            };
            reply(|buf| {
                write_utf(buf, "UUIDOther")?;
                write_utf(buf, &target.uuid.simple().to_string())?;
                Ok(())
            })
        }

        Request::ServerIp { server } => {
            let Some(info) = net.server(&server) else {
                return Vec::new();
            };
            let (host, port) = parse_host_port(&info.address);
            reply(|buf| {
                write_utf(buf, "ServerIP")?;
                write_utf(buf, &info.name)?;
                write_utf(buf, &host)?;
                write_u16(buf, port);
                Ok(())
            })
        }

        Request::Message { target, text } => resolve_message_target(&target, net)
            .map(|player_or_all| Action::Message {
                player_or_all,
                text: MessageText::Legacy(text),
            })
            .into_iter()
            .collect(),

        Request::MessageRaw { target, json } => resolve_message_target(&target, net)
            .map(|player_or_all| Action::Message {
                player_or_all,
                text: MessageText::Json(json),
            })
            .into_iter()
            .collect(),

        Request::KickPlayer { player, reason } => net
            .player(&player)
            .map(|p| Action::Kick {
                player: p.name,
                reason: MessageText::Legacy(reason),
            })
            .into_iter()
            .collect(),

        Request::KickPlayerRaw { player, json } => net
            .player(&player)
            .map(|p| Action::Kick {
                player: p.name,
                reason: MessageText::Json(json),
            })
            .into_iter()
            .collect(),

        Request::Forward {
            target,
            channel,
            data,
        } => handle_forward(&target, channel, &data, sender, net),

        Request::ForwardToPlayer {
            player,
            channel,
            data,
        } => {
            let Some(target) = net.player(&player) else {
                return Vec::new();
            };
            let Ok(payload) = encode_forward_payload(&channel, &data) else {
                return Vec::new();
            };
            vec![Action::ForwardToPlayer {
                player: target.name,
                payload,
            }]
        }
    }
}

fn handle_player_count(server: &str, net: &dyn Network) -> Vec<Action> {
    if server == "ALL" {
        let count = i32::try_from(net.visible_total_player_count()).unwrap_or(i32::MAX);
        return reply(|buf| {
            write_utf(buf, "PlayerCount")?;
            write_utf(buf, "ALL")?;
            write_i32(buf, count);
            Ok(())
        });
    }
    let Some(info) = net.server(server) else {
        return Vec::new();
    };
    let count = i32::try_from(net.visible_server_player_count(&info.name)).unwrap_or(i32::MAX);
    reply(|buf| {
        write_utf(buf, "PlayerCount")?;
        write_utf(buf, &info.name)?;
        write_i32(buf, count);
        Ok(())
    })
}

fn handle_player_list(server: &str, net: &dyn Network) -> Vec<Action> {
    if server == "ALL" {
        let names: Vec<String> = net.visible_players().into_iter().map(|p| p.name).collect();
        return reply(|buf| {
            write_utf(buf, "PlayerList")?;
            write_utf(buf, "ALL")?;
            write_utf(buf, &names.join(", "))?;
            Ok(())
        });
    }
    let Some(info) = net.server(server) else {
        return Vec::new();
    };
    let names: Vec<String> = net
        .visible_players()
        .into_iter()
        .filter(|p| p.server.eq_ignore_ascii_case(&info.name))
        .map(|p| p.name)
        .collect();
    reply(|buf| {
        write_utf(buf, "PlayerList")?;
        write_utf(buf, &info.name)?;
        write_utf(buf, &names.join(", "))?;
        Ok(())
    })
}

fn handle_forward(
    target: &str,
    channel: String,
    data: &[u8],
    sender: &SenderInfo,
    net: &dyn Network,
) -> Vec<Action> {
    let servers: Vec<String> = match target {
        "ALL" => net
            .servers()
            .into_iter()
            .filter(|s| !s.name.eq_ignore_ascii_case(&sender.server))
            .map(|s| s.name)
            .collect(),
        "ONLINE" => net
            .servers()
            .into_iter()
            .filter(|s| net.server_player_count(&s.name) > 0)
            .map(|s| s.name)
            .collect(),
        specific => net
            .server(specific)
            .map(|s| vec![s.name])
            .unwrap_or_default(),
    };
    if servers.is_empty() {
        return Vec::new();
    }
    let Ok(payload) = encode_forward_payload(&channel, data) else {
        return Vec::new();
    };
    vec![Action::Forward {
        servers,
        channel,
        payload,
    }]
}

fn resolve_message_target(target: &str, net: &dyn Network) -> Option<String> {
    if target == "ALL" {
        Some("ALL".to_owned())
    } else {
        net.player(target).map(|p| p.name)
    }
}

fn reply(build: impl FnOnce(&mut Vec<u8>) -> Result<()>) -> Vec<Action> {
    let mut buf = Vec::new();
    if build(&mut buf).is_ok() {
        vec![Action::Reply(buf)]
    } else {
        Vec::new()
    }
}

fn parse_host_port(address: &str) -> (String, u16) {
    if let Ok(sock) = address.parse::<SocketAddr>() {
        return (sock.ip().to_string(), sock.port());
    }
    if address.parse::<IpAddr>().is_ok() {
        return (address.to_owned(), 25565);
    }
    if let Some((host, port_str)) = address.rsplit_once(':')
        && let Ok(port) = port_str.parse::<u16>()
    {
        let host = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host);
        return (host.to_owned(), port);
    }
    (address.to_owned(), 25565)
}

/// Encodes the wire payload backends expect for `Forward` and `ForwardToPlayer`:
/// `writeUTF(channel)` + `writeShort(data.len() as i16)` + `data`.
pub fn encode_forward_payload(channel: &str, data: &[u8]) -> Result<Vec<u8>> {
    let len = i16::try_from(data.len()).context("forward payload exceeds i16::MAX bytes")?;
    let mut buf = Vec::with_capacity(channel.len() + data.len() + 4);
    write_utf(&mut buf, channel)?;
    write_i16(&mut buf, len);
    buf.extend_from_slice(data);
    Ok(buf)
}

/// Encodes `s` as raw Java Modified UTF-8 bytes without a length prefix.
///
/// NUL (`U+0000`) is encoded as `0xC0, 0x80`, and supplementary plane code points
/// (`U+10000..=U+10FFFF`) are split into a UTF-16 surrogate pair with each
/// surrogate encoded as a 3-byte sequence (CESU-8).
pub fn encode_mutf8(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    for ch in s.chars() {
        let cp = ch as u32;
        match cp {
            0x0001..=0x007F => out.push(cp as u8),
            0x0000 | 0x0080..=0x07FF => {
                out.push(0xC0 | ((cp >> 6) as u8 & 0x1F));
                out.push(0x80 | (cp as u8 & 0x3F));
            }
            0x0800..=0xFFFF => push_mutf8_3byte(&mut out, cp as u16),
            _ => {
                let adj = cp - 0x10000;
                let high = 0xD800 + ((adj >> 10) as u16 & 0x3FF);
                let low = 0xDC00 + (adj as u16 & 0x3FF);
                push_mutf8_3byte(&mut out, high);
                push_mutf8_3byte(&mut out, low);
            }
        }
    }
    out
}

fn push_mutf8_3byte(out: &mut Vec<u8>, unit: u16) {
    out.push(0xE0 | ((unit >> 12) as u8 & 0x0F));
    out.push(0x80 | ((unit >> 6) as u8 & 0x3F));
    out.push(0x80 | (unit as u8 & 0x3F));
}

/// Decodes Java Modified UTF-8 bytes (without a length prefix) into a `String`.
pub fn decode_mutf8(bytes: &[u8]) -> Result<String> {
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let unit = read_mutf8_unit(bytes, &mut i)?;
        if (0xD800..=0xDBFF).contains(&unit) {
            if i >= bytes.len() {
                bail!("trailing high surrogate in modified UTF-8");
            }
            let low = read_mutf8_unit(bytes, &mut i)?;
            if !(0xDC00..=0xDFFF).contains(&low) {
                bail!("expected low surrogate after high surrogate in modified UTF-8");
            }
            let cp = 0x10000 + (((u32::from(unit) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
            let ch = char::from_u32(cp).context("invalid supplementary code point")?;
            out.push(ch);
        } else if (0xDC00..=0xDFFF).contains(&unit) {
            bail!("unexpected low surrogate in modified UTF-8");
        } else {
            let ch = char::from_u32(u32::from(unit)).context("invalid BMP code point")?;
            out.push(ch);
        }
    }
    Ok(out)
}

fn read_mutf8_unit(bytes: &[u8], i: &mut usize) -> Result<u16> {
    let b0 = bytes[*i];
    match b0 {
        0x00 => bail!("unexpected unescaped NUL byte in modified UTF-8"),
        0x01..=0x7F => {
            *i += 1;
            Ok(u16::from(b0))
        }
        0xC0..=0xDF => {
            if *i + 1 >= bytes.len() {
                bail!("truncated 2-byte modified UTF-8 sequence");
            }
            let b1 = bytes[*i + 1];
            if (b1 & 0xC0) != 0x80 {
                bail!("invalid continuation byte in 2-byte modified UTF-8 sequence");
            }
            *i += 2;
            Ok((u16::from(b0 & 0x1F) << 6) | u16::from(b1 & 0x3F))
        }
        0xE0..=0xEF => {
            if *i + 2 >= bytes.len() {
                bail!("truncated 3-byte modified UTF-8 sequence");
            }
            let b1 = bytes[*i + 1];
            let b2 = bytes[*i + 2];
            if (b1 & 0xC0) != 0x80 || (b2 & 0xC0) != 0x80 {
                bail!("invalid continuation byte in 3-byte modified UTF-8 sequence");
            }
            *i += 3;
            Ok((u16::from(b0 & 0x0F) << 12) | (u16::from(b1 & 0x3F) << 6) | u16::from(b2 & 0x3F))
        }
        _ => bail!("invalid leading byte 0x{b0:02x} in modified UTF-8"),
    }
}

/// Writes a Java `DataOutput.writeUTF` string (`u16` big-endian byte length + modified UTF-8).
pub fn write_utf(buf: &mut Vec<u8>, s: &str) -> Result<()> {
    let encoded = encode_mutf8(s);
    let len = u16::try_from(encoded.len()).context("writeUTF string exceeds 65535 bytes")?;
    write_u16(buf, len);
    buf.extend_from_slice(&encoded);
    Ok(())
}

/// Reads a Java `DataInput.readUTF` string (`u16` big-endian byte length + modified UTF-8).
pub fn read_utf(cursor: &mut &[u8]) -> Result<String> {
    let len = usize::from(read_u16(cursor)?);
    if cursor.len() < len {
        bail!(
            "truncated readUTF payload: expected {len} bytes, got {}",
            cursor.len()
        );
    }
    let (slice, rest) = cursor.split_at(len);
    *cursor = rest;
    decode_mutf8(slice)
}

fn write_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn write_i16(buf: &mut Vec<u8>, v: i16) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn write_i32(buf: &mut Vec<u8>, v: i32) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn read_u16(cursor: &mut &[u8]) -> Result<u16> {
    if cursor.len() < 2 {
        bail!("unexpected EOF reading u16");
    }
    let (head, rest) = cursor.split_at(2);
    *cursor = rest;
    Ok(u16::from_be_bytes([head[0], head[1]]))
}

fn read_i16(cursor: &mut &[u8]) -> Result<i16> {
    if cursor.len() < 2 {
        bail!("unexpected EOF reading i16");
    }
    let (head, rest) = cursor.split_at(2);
    *cursor = rest;
    Ok(i16::from_be_bytes([head[0], head[1]]))
}

fn read_short_bytes(cursor: &mut &[u8]) -> Result<Vec<u8>> {
    let len = read_i16(cursor)?;
    if len < 0 {
        bail!("negative byte array length: {len}");
    }
    let len = len as usize;
    if cursor.len() < len {
        bail!(
            "truncated byte array: expected {len} bytes, got {}",
            cursor.len()
        );
    }
    let (slice, rest) = cursor.split_at(len);
    *cursor = rest;
    Ok(slice.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeNetwork {
        players: Vec<PlayerInfo>,
        servers: Vec<ServerInfo>,
    }

    impl Network for FakeNetwork {
        fn players(&self) -> Vec<PlayerInfo> {
            self.players.clone()
        }

        fn servers(&self) -> Vec<ServerInfo> {
            self.servers.clone()
        }
    }

    fn sample_net() -> (SenderInfo, FakeNetwork) {
        let alice = PlayerInfo {
            name: "Alice".into(),
            uuid: Uuid::parse_str("069a79f4-44e9-4726-a5be-fca90e38aaf5").unwrap(),
            addr: "192.0.2.10:54321".parse().unwrap(),
            server: "lobby".into(),
        };
        let bob = PlayerInfo {
            name: "Bob".into(),
            uuid: Uuid::parse_str("853c80ef-3c37-49fd-aa49-938b674adae6").unwrap(),
            addr: "198.51.100.7:40000".parse().unwrap(),
            server: "survival".into(),
        };
        let net = FakeNetwork {
            players: vec![alice.clone(), bob],
            servers: vec![
                ServerInfo {
                    name: "lobby".into(),
                    address: "127.0.0.1:30066".into(),
                },
                ServerInfo {
                    name: "survival".into(),
                    address: "127.0.0.1:30067".into(),
                },
                ServerInfo {
                    name: "creative".into(),
                    address: "[::1]:30068".into(),
                },
            ],
        };
        (alice, net)
    }

    fn encode_msg(build: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let mut buf = Vec::new();
        build(&mut buf);
        buf
    }

    fn read_i32_from(cursor: &mut &[u8]) -> i32 {
        let (head, rest) = cursor.split_at(4);
        *cursor = rest;
        i32::from_be_bytes([head[0], head[1], head[2], head[3]])
    }

    #[test]
    fn channel_names() {
        assert!(is_channel("bungeecord:main"));
        assert!(is_channel("BungeeCord"));
        assert!(!is_channel("bungeecord:other"));
        assert!(!is_channel("minecraft:brand"));
    }

    #[test]
    fn mutf8_round_trip_ascii_nul_bmp_and_supplementary() {
        // Includes ASCII, embedded NUL, 2-byte BMP, 3-byte BMP, and supplementary
        // plane U+10400 (Deseret Capital Letter Long I) encoded via UTF-16 surrogates.
        let sample = "a\0\u{00E9}\u{2603}\u{10400}z";
        let encoded = encode_mutf8(sample);

        // NUL -> C0 80; U+10400 -> high D801 (ED A0 81) + low DC00 (ED B0 80).
        assert_eq!(&encoded[1..3], &[0xC0, 0x80]);
        assert_eq!(
            &encoded[encoded.len() - 7..encoded.len() - 1],
            &[0xED, 0xA0, 0x81, 0xED, 0xB0, 0x80]
        );

        let decoded = decode_mutf8(&encoded).unwrap();
        assert_eq!(decoded, sample);

        let mut framed = Vec::new();
        write_utf(&mut framed, sample).unwrap();
        let mut cursor = framed.as_slice();
        assert_eq!(read_utf(&mut cursor).unwrap(), sample);
        assert!(cursor.is_empty());
    }

    #[test]
    fn mutf8_rejects_invalid_sequences() {
        assert!(decode_mutf8(&[0x00]).is_err());
        assert!(decode_mutf8(&[0xF0, 0x9F, 0x98, 0x80]).is_err());
        // Lone high surrogate (D800) without following low surrogate.
        assert!(decode_mutf8(&[0xED, 0xA0, 0x80]).is_err());
        // Lone low surrogate (DC00).
        assert!(decode_mutf8(&[0xED, 0xB0, 0x80]).is_err());
    }

    #[test]
    fn parse_all_subchannels() {
        let cases: Vec<(Vec<u8>, Request)> = vec![
            (
                encode_msg(|b| {
                    write_utf(b, "Connect").unwrap();
                    write_utf(b, "survival").unwrap();
                }),
                Request::Connect {
                    server: "survival".into(),
                },
            ),
            (
                encode_msg(|b| {
                    write_utf(b, "ConnectOther").unwrap();
                    write_utf(b, "Bob").unwrap();
                    write_utf(b, "lobby").unwrap();
                }),
                Request::ConnectOther {
                    player: "Bob".into(),
                    server: "lobby".into(),
                },
            ),
            (encode_msg(|b| write_utf(b, "IP").unwrap()), Request::Ip),
            (
                encode_msg(|b| {
                    write_utf(b, "IPOther").unwrap();
                    write_utf(b, "Bob").unwrap();
                }),
                Request::IpOther {
                    player: "Bob".into(),
                },
            ),
            (
                encode_msg(|b| {
                    write_utf(b, "PlayerCount").unwrap();
                    write_utf(b, "ALL").unwrap();
                }),
                Request::PlayerCount {
                    server: "ALL".into(),
                },
            ),
            (
                encode_msg(|b| {
                    write_utf(b, "PlayerList").unwrap();
                    write_utf(b, "lobby").unwrap();
                }),
                Request::PlayerList {
                    server: "lobby".into(),
                },
            ),
            (
                encode_msg(|b| write_utf(b, "GetServers").unwrap()),
                Request::GetServers,
            ),
            (
                encode_msg(|b| write_utf(b, "GetServer").unwrap()),
                Request::GetServer,
            ),
            (
                encode_msg(|b| {
                    write_utf(b, "GetPlayerServer").unwrap();
                    write_utf(b, "Bob").unwrap();
                }),
                Request::GetPlayerServer {
                    player: "Bob".into(),
                },
            ),
            (encode_msg(|b| write_utf(b, "UUID").unwrap()), Request::Uuid),
            (
                encode_msg(|b| {
                    write_utf(b, "UUIDOther").unwrap();
                    write_utf(b, "Bob").unwrap();
                }),
                Request::UuidOther {
                    player: "Bob".into(),
                },
            ),
            (
                encode_msg(|b| {
                    write_utf(b, "ServerIP").unwrap();
                    write_utf(b, "creative").unwrap();
                }),
                Request::ServerIp {
                    server: "creative".into(),
                },
            ),
            (
                encode_msg(|b| {
                    write_utf(b, "Message").unwrap();
                    write_utf(b, "ALL").unwrap();
                    write_utf(b, "\u{00A7}aHello").unwrap();
                }),
                Request::Message {
                    target: "ALL".into(),
                    text: "\u{00A7}aHello".into(),
                },
            ),
            (
                encode_msg(|b| {
                    write_utf(b, "MessageRaw").unwrap();
                    write_utf(b, "Alice").unwrap();
                    write_utf(b, r#"{"text":"Hi"}"#).unwrap();
                }),
                Request::MessageRaw {
                    target: "Alice".into(),
                    json: r#"{"text":"Hi"}"#.into(),
                },
            ),
            (
                encode_msg(|b| {
                    write_utf(b, "KickPlayer").unwrap();
                    write_utf(b, "Bob").unwrap();
                    write_utf(b, "\u{00A7}cBye").unwrap();
                }),
                Request::KickPlayer {
                    player: "Bob".into(),
                    reason: "\u{00A7}cBye".into(),
                },
            ),
            (
                encode_msg(|b| {
                    write_utf(b, "KickPlayerRaw").unwrap();
                    write_utf(b, "Bob").unwrap();
                    write_utf(b, r#"{"text":"Bye"}"#).unwrap();
                }),
                Request::KickPlayerRaw {
                    player: "Bob".into(),
                    json: r#"{"text":"Bye"}"#.into(),
                },
            ),
            (
                encode_msg(|b| {
                    write_utf(b, "Forward").unwrap();
                    write_utf(b, "ALL").unwrap();
                    write_utf(b, "MyPlugin").unwrap();
                    write_i16(b, 3);
                    b.extend_from_slice(&[1, 2, 3]);
                }),
                Request::Forward {
                    target: "ALL".into(),
                    channel: "MyPlugin".into(),
                    data: vec![1, 2, 3],
                },
            ),
            (
                encode_msg(|b| {
                    write_utf(b, "ForwardToPlayer").unwrap();
                    write_utf(b, "Bob").unwrap();
                    write_utf(b, "Direct").unwrap();
                    write_i16(b, 2);
                    b.extend_from_slice(&[9, 8]);
                }),
                Request::ForwardToPlayer {
                    player: "Bob".into(),
                    channel: "Direct".into(),
                    data: vec![9, 8],
                },
            ),
        ];

        for (raw, expected) in cases {
            assert_eq!(parse(&raw).unwrap(), expected);
        }

        let unknown = encode_msg(|b| write_utf(b, "NoSuchSubchannel").unwrap());
        assert!(parse(&unknown).is_err());
    }

    #[test]
    fn handle_player_count_all_and_specific() {
        let (sender, net) = sample_net();

        let actions = handle(
            Request::PlayerCount {
                server: "ALL".into(),
            },
            &sender,
            &net,
        );
        let [Action::Reply(payload)] = actions.as_slice() else {
            panic!("expected single Reply, got {actions:?}");
        };
        let mut cur = payload.as_slice();
        assert_eq!(read_utf(&mut cur).unwrap(), "PlayerCount");
        assert_eq!(read_utf(&mut cur).unwrap(), "ALL");
        assert_eq!(read_i32_from(&mut cur), 2);
        assert!(cur.is_empty());

        // Case-insensitive server lookup returns canonical server name.
        let actions = handle(
            Request::PlayerCount {
                server: "SURVIVAL".into(),
            },
            &sender,
            &net,
        );
        let [Action::Reply(payload)] = actions.as_slice() else {
            panic!("expected single Reply");
        };
        let mut cur = payload.as_slice();
        assert_eq!(read_utf(&mut cur).unwrap(), "PlayerCount");
        assert_eq!(read_utf(&mut cur).unwrap(), "survival");
        assert_eq!(read_i32_from(&mut cur), 1);
    }

    #[test]
    fn handle_player_list_and_get_servers() {
        let (sender, net) = sample_net();

        let actions = handle(
            Request::PlayerList {
                server: "ALL".into(),
            },
            &sender,
            &net,
        );
        let [Action::Reply(payload)] = actions.as_slice() else {
            panic!("expected single Reply");
        };
        let mut cur = payload.as_slice();
        assert_eq!(read_utf(&mut cur).unwrap(), "PlayerList");
        assert_eq!(read_utf(&mut cur).unwrap(), "ALL");
        assert_eq!(read_utf(&mut cur).unwrap(), "Alice, Bob");

        let actions = handle(Request::GetServers, &sender, &net);
        let [Action::Reply(payload)] = actions.as_slice() else {
            panic!("expected single Reply");
        };
        let mut cur = payload.as_slice();
        assert_eq!(read_utf(&mut cur).unwrap(), "GetServers");
        assert_eq!(read_utf(&mut cur).unwrap(), "lobby, survival, creative");
    }

    #[test]
    fn handle_connect_and_connect_other() {
        let (sender, net) = sample_net();

        assert_eq!(
            handle(
                Request::Connect {
                    server: "Survival".into(),
                },
                &sender,
                &net,
            ),
            vec![Action::Connect {
                player: "Alice".into(),
                server: "survival".into(),
            }]
        );

        assert_eq!(
            handle(
                Request::ConnectOther {
                    player: "Nobody".into(),
                    server: "lobby".into(),
                },
                &sender,
                &net,
            ),
            Vec::new()
        );

        assert_eq!(
            handle(
                Request::ConnectOther {
                    player: "bob".into(),
                    server: "LOBBY".into(),
                },
                &sender,
                &net,
            ),
            vec![Action::Connect {
                player: "Bob".into(),
                server: "lobby".into(),
            }]
        );
    }

    #[test]
    fn handle_forward_all_excludes_sender_and_online_filters_empty() {
        let (sender, net) = sample_net();

        let actions = handle(
            Request::Forward {
                target: "ALL".into(),
                channel: "Sync".into(),
                data: vec![0xAA, 0xBB],
            },
            &sender,
            &net,
        );
        let [
            Action::Forward {
                servers,
                channel,
                payload,
            },
        ] = actions.as_slice()
        else {
            panic!("expected Forward action, got {actions:?}");
        };
        assert_eq!(servers, &["survival", "creative"]);
        assert_eq!(channel, "Sync");
        let mut cur = payload.as_slice();
        assert_eq!(read_utf(&mut cur).unwrap(), "Sync");
        assert_eq!(read_short_bytes(&mut cur).unwrap(), vec![0xAA, 0xBB]);
        assert!(cur.is_empty());

        let online = handle(
            Request::Forward {
                target: "ONLINE".into(),
                channel: "Sync".into(),
                data: vec![1],
            },
            &sender,
            &net,
        );
        let [Action::Forward { servers, .. }] = online.as_slice() else {
            panic!("expected Forward action");
        };
        assert_eq!(servers, &["lobby", "survival"]);
    }

    #[test]
    fn handle_ip_uuid_server_ip_and_messages() {
        let (sender, net) = sample_net();

        let actions = handle(Request::Ip, &sender, &net);
        let [Action::Reply(ip_reply)] = actions.as_slice() else {
            panic!("expected IP reply");
        };
        let mut cur = ip_reply.as_slice();
        assert_eq!(read_utf(&mut cur).unwrap(), "IP");
        assert_eq!(read_utf(&mut cur).unwrap(), "192.0.2.10");
        assert_eq!(read_i32_from(&mut cur), 54321);
        assert!(cur.is_empty());

        let actions = handle(
            Request::IpOther {
                player: "bob".into(),
            },
            &sender,
            &net,
        );
        let [Action::Reply(ip_other)] = actions.as_slice() else {
            panic!("expected IPOther reply");
        };
        let mut cur = ip_other.as_slice();
        assert_eq!(read_utf(&mut cur).unwrap(), "IPOther");
        assert_eq!(read_utf(&mut cur).unwrap(), "198.51.100.7");
        assert_eq!(read_i32_from(&mut cur), 40000);

        let actions = handle(Request::Uuid, &sender, &net);
        let [Action::Reply(uuid_reply)] = actions.as_slice() else {
            panic!("expected UUID reply");
        };
        let mut cur = uuid_reply.as_slice();
        assert_eq!(read_utf(&mut cur).unwrap(), "UUID");
        assert_eq!(
            read_utf(&mut cur).unwrap(),
            "069a79f444e94726a5befca90e38aaf5"
        );

        let actions = handle(
            Request::UuidOther {
                player: "bob".into(),
            },
            &sender,
            &net,
        );
        let [Action::Reply(uuid_other)] = actions.as_slice() else {
            panic!("expected UUIDOther reply");
        };
        let mut cur = uuid_other.as_slice();
        assert_eq!(read_utf(&mut cur).unwrap(), "UUIDOther");
        assert_eq!(
            read_utf(&mut cur).unwrap(),
            "853c80ef3c3749fdaa49938b674adae6"
        );

        let actions = handle(
            Request::ServerIp {
                server: "CREATIVE".into(),
            },
            &sender,
            &net,
        );
        let [Action::Reply(srv_reply)] = actions.as_slice() else {
            panic!("expected ServerIP reply");
        };
        let mut cur = srv_reply.as_slice();
        assert_eq!(read_utf(&mut cur).unwrap(), "ServerIP");
        assert_eq!(read_utf(&mut cur).unwrap(), "creative");
        assert_eq!(read_utf(&mut cur).unwrap(), "::1");
        assert_eq!(read_u16(&mut cur).unwrap(), 30068);
        assert!(cur.is_empty());

        let actions = handle(Request::GetServer, &sender, &net);
        let [Action::Reply(gs_reply)] = actions.as_slice() else {
            panic!("expected GetServer reply");
        };
        let mut cur = gs_reply.as_slice();
        assert_eq!(read_utf(&mut cur).unwrap(), "GetServer");
        assert_eq!(read_utf(&mut cur).unwrap(), "lobby");

        let actions = handle(
            Request::GetPlayerServer {
                player: "BOB".into(),
            },
            &sender,
            &net,
        );
        let [Action::Reply(gps_reply)] = actions.as_slice() else {
            panic!("expected GetPlayerServer reply");
        };
        let mut cur = gps_reply.as_slice();
        assert_eq!(read_utf(&mut cur).unwrap(), "GetPlayerServer");
        assert_eq!(read_utf(&mut cur).unwrap(), "survival");

        assert_eq!(
            handle(
                Request::Message {
                    target: "bob".into(),
                    text: "\u{00A7}eHi".into(),
                },
                &sender,
                &net,
            ),
            vec![Action::Message {
                player_or_all: "Bob".into(),
                text: MessageText::Legacy("\u{00A7}eHi".into()),
            }]
        );

        assert_eq!(
            handle(
                Request::MessageRaw {
                    target: "ALL".into(),
                    json: r#"{"text":"Hey"}"#.into(),
                },
                &sender,
                &net,
            ),
            vec![Action::Message {
                player_or_all: "ALL".into(),
                text: MessageText::Json(r#"{"text":"Hey"}"#.into()),
            }]
        );

        assert_eq!(
            handle(
                Request::KickPlayer {
                    player: "bob".into(),
                    reason: "\u{00A7}cOut".into(),
                },
                &sender,
                &net,
            ),
            vec![Action::Kick {
                player: "Bob".into(),
                reason: MessageText::Legacy("\u{00A7}cOut".into()),
            }]
        );

        assert_eq!(
            handle(
                Request::KickPlayerRaw {
                    player: "bob".into(),
                    json: r#"{"text":"Out"}"#.into(),
                },
                &sender,
                &net,
            ),
            vec![Action::Kick {
                player: "Bob".into(),
                reason: MessageText::Json(r#"{"text":"Out"}"#.into()),
            }]
        );

        let actions = handle(
            Request::ForwardToPlayer {
                player: "bob".into(),
                channel: "Direct".into(),
                data: vec![4, 5],
            },
            &sender,
            &net,
        );
        let [Action::ForwardToPlayer { player, payload }] = actions.as_slice() else {
            panic!("expected ForwardToPlayer");
        };
        assert_eq!(player, "Bob");
        let mut cur = payload.as_slice();
        assert_eq!(read_utf(&mut cur).unwrap(), "Direct");
        assert_eq!(read_short_bytes(&mut cur).unwrap(), vec![4, 5]);
        assert!(cur.is_empty());
    }
}
