//! High-level typed wrappers over Sweep's `host_call` operations and logging.

use std::collections::BTreeMap;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::abi::{Error, LogLevel, host_call, log};
use crate::base64;
use crate::types::{MessageSide, Player, ServerInfo};

pub(crate) fn check_host_error(val: &Value) -> Result<(), Error> {
    if let Some(msg) = val.get("error").and_then(Value::as_str) {
        return Err(Error::Host(msg.to_owned()));
    }
    Ok(())
}

pub(crate) fn parse_ok(val: Value) -> Result<bool, Error> {
    check_host_error(&val)?;
    val.get("ok")
        .and_then(Value::as_bool)
        .ok_or(Error::UnexpectedResponse("object with boolean `ok` field"))
}

fn players_request() -> Value {
    json!({ "op": "players" })
}

fn player_request(name: &str) -> Value {
    json!({ "op": "player", "name": name })
}

fn servers_request() -> Value {
    json!({ "op": "servers" })
}

fn message_request(player: &str, text: &str) -> Value {
    json!({ "op": "message", "player": player, "text": text })
}

fn send_request(player: &str, server: &str) -> Value {
    json!({ "op": "send", "player": player, "server": server })
}

fn kick_request(player: &str, reason: &str) -> Value {
    json!({ "op": "kick", "player": player, "reason": reason })
}

fn has_permission_request(player: &str, permission: &str) -> Value {
    json!({
        "op": "has_permission",
        "player": player,
        "permission": permission,
    })
}

fn data_get_request(key: &str) -> Value {
    json!({ "op": "data_get", "key": key })
}

fn data_set_request<T: Serialize>(key: &str, value: T) -> Value {
    json!({ "op": "data_set", "key": key, "value": value })
}

fn schedule_every_request(id: &str, every_secs: u64) -> Value {
    json!({
        "op": "schedule",
        "id": id,
        "every_secs": every_secs,
    })
}

fn schedule_after_request(id: &str, after_secs: u64) -> Value {
    json!({
        "op": "schedule",
        "id": id,
        "after_secs": after_secs,
    })
}

fn cancel_request(id: &str) -> Value {
    json!({ "op": "cancel", "id": id })
}

fn plugin_message_request(player: &str, channel: &str, data: &[u8], to: MessageSide) -> Value {
    let encoded = base64::encode(data);
    json!({
        "op": "plugin_message",
        "player": player,
        "channel": channel,
        "data": encoded,
        "to": to,
    })
}

fn console_request(command: &str) -> Value {
    json!({ "op": "console", "command": command })
}

/// Lists all players currently connected to Sweep.
pub fn players() -> Result<Vec<Player>, Error> {
    let val = host_call(&players_request())?;
    check_host_error(&val)?;
    Ok(serde_json::from_value(val)?)
}

/// Looks up a connected player by name or UUID.
pub fn player(name: &str) -> Result<Option<Player>, Error> {
    let val = host_call(&player_request(name))?;
    if val.is_null() {
        return Ok(None);
    }
    check_host_error(&val)?;
    Ok(Some(serde_json::from_value(val)?))
}

/// Lists all backend servers configured in Sweep along with their ping status.
pub fn servers() -> Result<Vec<ServerInfo>, Error> {
    let val = host_call(&servers_request())?;
    check_host_error(&val)?;
    Ok(serde_json::from_value(val)?)
}

/// Sends a chat message (supporting `&` color codes) to `player`.
///
/// Returns `false` if the player is not currently online.
pub fn message(player: &str, text: &str) -> Result<bool, Error> {
    let val = host_call(&message_request(player, text))?;
    parse_ok(val)
}

/// Broadcasts a chat message (supporting `&` color codes) to every online player.
pub fn broadcast(text: &str) -> Result<bool, Error> {
    message("*", text)
}

/// Transfers `player` to the named backend `server`.
pub fn send(player: &str, server: &str) -> Result<bool, Error> {
    let val = host_call(&send_request(player, server))?;
    parse_ok(val)
}

/// Disconnects `player` from Sweep with `reason` (supporting `&` color codes).
pub fn kick(player: &str, reason: &str) -> Result<bool, Error> {
    let val = host_call(&kick_request(player, reason))?;
    parse_ok(val)
}

/// Checks whether `player` holds `permission`.
pub fn has_permission(player: &str, permission: &str) -> Result<bool, Error> {
    let val = host_call(&has_permission_request(player, permission))?;
    check_host_error(&val)?;
    val.as_bool()
        .ok_or(Error::UnexpectedResponse("boolean permission result"))
}

/// Reads a per-plugin JSON value stored under `key` (`plugins/<name>.data.json`).
///
/// Returns `Ok(None)` when `key` is absent or `null`.
pub fn data_get<T: DeserializeOwned>(key: &str) -> Result<Option<T>, Error> {
    let val = host_call(&data_get_request(key))?;
    if val.is_null() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_value(val)?))
}

/// Persists `value` under `key` in `plugins/<name>.data.json`.
///
/// Passing `Value::Null` (or `Option::<T>::None`) deletes the key.
pub fn data_set<T: Serialize>(key: &str, value: T) -> Result<(), Error> {
    let val = host_call(&data_set_request(key, value))?;
    let _ = parse_ok(val)?;
    Ok(())
}

/// Deletes `key` from `plugins/<name>.data.json`.
pub fn data_delete(key: &str) -> Result<(), Error> {
    data_set(key, Value::Null)
}

/// Schedules a repeating timer with `id` every `every_secs` seconds (minimum 1, added in 1.1).
///
/// Replaces any existing timer with the same `id` owned by this plugin.
/// Do not call this from `Manifest` / `sweep_init` (call it from an event handler).
pub fn schedule_every(id: &str, every_secs: u64) -> Result<(), Error> {
    let val = host_call(&schedule_every_request(id, every_secs))?;
    let _ = parse_ok(val)?;
    Ok(())
}

/// Schedules a one-shot timer with `id` firing after `after_secs` seconds (minimum 1, added in 1.1).
///
/// Replaces any existing timer with the same `id` owned by this plugin.
/// Do not call this from `Manifest` / `sweep_init` (call it from an event handler).
pub fn schedule_after(id: &str, after_secs: u64) -> Result<(), Error> {
    let val = host_call(&schedule_after_request(id, after_secs))?;
    let _ = parse_ok(val)?;
    Ok(())
}

/// Cancels an active timer owned by this plugin (added in 1.1).
///
/// Returns `true` if a timer with `id` was active and cancelled.
pub fn cancel(id: &str) -> Result<bool, Error> {
    let val = host_call(&cancel_request(id))?;
    parse_ok(val)
}

/// Sends a custom-payload plugin message on `channel` for `player` (added in 1.1).
///
/// `data` is encoded as Base64 on the wire. Returns `false` if the player is not online
/// (or has no active backend connection when `to` is [`MessageSide::Server`]).
pub fn plugin_message(
    player: &str,
    channel: &str,
    data: &[u8],
    to: MessageSide,
) -> Result<bool, Error> {
    let val = host_call(&plugin_message_request(player, channel, data, to))?;
    parse_ok(val)
}

/// Executes a Sweep console command and returns its output lines (added in 1.1).
///
/// Requires `.console(true)` in the plugin's [`Manifest`](crate::Manifest).
pub fn console(command: &str) -> Result<Vec<String>, Error> {
    let val = host_call(&console_request(command))?;
    check_host_error(&val)?;
    let lines = val
        .get("lines")
        .ok_or(Error::UnexpectedResponse("object with `lines` array"))?;
    Ok(serde_json::from_value(lines.clone())?)
}

/// Logs a debug message to Sweep.
pub fn log_debug(msg: &str) {
    log(LogLevel::Debug, msg);
}

/// Logs an info message to Sweep.
pub fn log_info(msg: &str) {
    log(LogLevel::Info, msg);
}

/// Logs a warning message to Sweep.
pub fn log_warn(msg: &str) {
    log(LogLevel::Warn, msg);
}

/// Logs an error message to Sweep.
pub fn log_error(msg: &str) {
    log(LogLevel::Error, msg);
}

/// Logs a formatted debug message to Sweep.
#[macro_export]
macro_rules! debug {
    ($($arg:tt)*) => {
        $crate::log_debug(&format!($($arg)*))
    };
}

/// Logs a formatted info message to Sweep.
#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => {
        $crate::log_info(&format!($($arg)*))
    };
}

/// Logs a formatted warning message to Sweep.
#[macro_export]
macro_rules! warn {
    ($($arg:tt)*) => {
        $crate::log_warn(&format!($($arg)*))
    };
}

/// Logs a formatted error message to Sweep.
#[macro_export]
macro_rules! error {
    ($($arg:tt)*) => {
        $crate::log_error(&format!($($arg)*))
    };
}

// ---------------------------------------------------------------- added in 1.2

/// Proxy-wide numbers (`proxy` op, added in 1.2).
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct ProxyInfo {
    pub online: usize,
    pub max: usize,
    pub version: String,
}

fn proxy_request() -> Value {
    json!({ "op": "proxy" })
}

fn parse_proxy_info(val: Value) -> Result<ProxyInfo, Error> {
    check_host_error(&val)?;
    Ok(serde_json::from_value(val)?)
}

/// Returns online/max player counts and Sweep's version (added in 1.2).
pub fn proxy_info() -> Result<ProxyInfo, Error> {
    parse_proxy_info(host_call(&proxy_request())?)
}

fn time_request() -> Value {
    json!({ "op": "time" })
}

fn parse_time_ms(val: Value) -> Result<u64, Error> {
    check_host_error(&val)?;
    val.get("unix_ms")
        .and_then(Value::as_u64)
        .ok_or(Error::UnexpectedResponse(
            "object with integer `unix_ms` field",
        ))
}

/// Wall-clock time in milliseconds since the Unix epoch, UTC (added in 1.2).
pub fn time_ms() -> Result<u64, Error> {
    parse_time_ms(host_call(&time_request())?)
}

fn config_request(default_toml: &str) -> Value {
    json!({ "op": "config", "default": default_toml })
}

fn parse_config<T: DeserializeOwned>(val: Value) -> Result<T, Error> {
    check_host_error(&val)?;
    Ok(serde_json::from_value(val)?)
}

/// Reads `plugins/<name>.toml` as `T`, writing `default_toml` there first if the file does
/// not exist (added in 1.2).
pub fn config<T: DeserializeOwned>(default_toml: &str) -> Result<T, Error> {
    parse_config(host_call(&config_request(default_toml))?)
}

fn schedule_every_ms_request(id: &str, every_ms: u64) -> Value {
    json!({
        "op": "schedule",
        "id": id,
        "every_ms": every_ms,
    })
}

/// Like [`schedule_every`] with a period in milliseconds (minimum 50, added in 1.2).
pub fn schedule_every_ms(id: &str, every_ms: u64) -> Result<(), Error> {
    let val = host_call(&schedule_every_ms_request(id, every_ms))?;
    let _ = parse_ok(val)?;
    Ok(())
}

fn schedule_after_ms_request(id: &str, after_ms: u64) -> Value {
    json!({
        "op": "schedule",
        "id": id,
        "after_ms": after_ms,
    })
}

/// Like [`schedule_after`] with a delay in milliseconds (minimum 50, added in 1.2).
pub fn schedule_after_ms(id: &str, after_ms: u64) -> Result<(), Error> {
    let val = host_call(&schedule_after_ms_request(id, after_ms))?;
    let _ = parse_ok(val)?;
    Ok(())
}

// ---------------------------------------------------------------- added in 1.3

/// Request builder for the asynchronous `http` host operation (added in 1.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HttpRequest {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

impl HttpRequest {
    /// Creates an HTTP request to `url` using the host's default method (`GET`).
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            method: None,
            headers: BTreeMap::new(),
            body: None,
            timeout_ms: None,
        }
    }

    /// Creates an HTTP `GET` request to `url`.
    pub fn get(url: impl Into<String>) -> Self {
        Self::new(url).method("GET")
    }

    /// Creates an HTTP `POST` request to `url`.
    pub fn post(url: impl Into<String>) -> Self {
        Self::new(url).method("POST")
    }

    /// Sets the HTTP method (`GET`, `POST`, `PUT`, `PATCH`, `DELETE`, or `HEAD`).
    pub fn method(mut self, method: impl Into<String>) -> Self {
        self.method = Some(method.into());
        self
    }

    /// Adds or replaces a request header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }

    /// Sets a UTF-8 request body.
    pub fn body(mut self, body: impl Into<String>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// Sets the request timeout in milliseconds (host default 5000, maximum 30000).
    pub fn timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }
}

#[derive(Serialize)]
struct HttpOpRequest<'a> {
    op: &'static str,
    #[serde(flatten)]
    request: &'a HttpRequest,
}

fn http_request(request: &HttpRequest) -> Result<Value, Error> {
    Ok(serde_json::to_value(HttpOpRequest {
        op: "http",
        request,
    })?)
}

fn parse_http_id(val: Value) -> Result<u64, Error> {
    check_host_error(&val)?;
    val.get("id")
        .and_then(Value::as_u64)
        .ok_or(Error::UnexpectedResponse("object with integer `id` field"))
}

/// Starts an asynchronous HTTP request and returns its request `id` (added in 1.3).
///
/// The URL's host must appear in `Manifest::http`. Results arrive via `Event::HttpResponse`.
pub fn http(request: &HttpRequest) -> Result<u64, Error> {
    let payload = http_request(request)?;
    parse_http_id(host_call(&payload)?)
}

fn login_decision_request(player: &str, deny: Option<&str>) -> Value {
    json!({
        "op": "login_decision",
        "player": player,
        "deny": deny,
    })
}

/// Resolves a held `login` event for `player` (added in 1.3).
///
/// Pass `None` to allow the login or `Some(reason)` to deny it with `&` color codes.
/// Returns `false` if `player` has no login currently held by this plugin.
pub fn login_decision(player: &str, deny: Option<&str>) -> Result<bool, Error> {
    let val = host_call(&login_decision_request(player, deny))?;
    parse_ok(val)
}

// ---------------------------------------------------------------- added in 1.5

/// Target filters for [`message_with`] (`"player": "*"`, added in 1.5).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MessageFilter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
}

impl MessageFilter {
    /// Creates an empty filter (targets every online player).
    pub fn new() -> Self {
        Self::default()
    }

    /// Restricts delivery to players currently on `server`.
    pub fn server(mut self, server: impl Into<String>) -> Self {
        self.server = Some(server.into());
        self
    }

    /// Restricts delivery to players holding `permission`.
    pub fn permission(mut self, permission: impl Into<String>) -> Self {
        self.permission = Some(permission.into());
        self
    }
}

#[derive(Serialize)]
struct FilteredMessageRequest<'a> {
    op: &'static str,
    player: &'static str,
    text: &'a str,
    #[serde(flatten)]
    filter: &'a MessageFilter,
}

fn message_with_request(text: &str, filter: &MessageFilter) -> Result<Value, Error> {
    Ok(serde_json::to_value(FilteredMessageRequest {
        op: "message",
        player: "*",
        text,
        filter,
    })?)
}

fn parse_sent(val: Value) -> Result<usize, Error> {
    check_host_error(&val)?;
    if !val.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        return Err(Error::UnexpectedResponse(
            "object with `ok: true` and `sent` count",
        ));
    }
    let sent = val
        .get("sent")
        .and_then(Value::as_u64)
        .ok_or(Error::UnexpectedResponse(
            "object with integer `sent` field",
        ))?;
    usize::try_from(sent).map_err(|_| Error::UnexpectedResponse("`sent` count fits in usize"))
}

/// Broadcasts `text` (`&` color codes) to all players matching `filter` (added in 1.5).
///
/// Returns the number of players who received the message (`sent`).
pub fn message_with(text: &str, filter: &MessageFilter) -> Result<usize, Error> {
    let payload = message_with_request(text, filter)?;
    parse_sent(host_call(&payload)?)
}

/// Broadcasts `text` (`&` color codes) to every player currently on `server` (added in 1.5).
///
/// Returns the number of players who received the message (`sent`).
pub fn message_server(server: &str, text: &str) -> Result<usize, Error> {
    message_with(text, &MessageFilter::new().server(server))
}

/// Broadcasts `text` (`&` color codes) to every online player holding `permission` (added in 1.5).
///
/// Returns the number of players who received the message (`sent`).
pub fn message_permission(permission: &str, text: &str) -> Result<usize, Error> {
    message_with(text, &MessageFilter::new().permission(permission))
}

// ---------------------------------------------------------------- added in 1.7

fn transfer_request(player: &str, host: &str, port: u16) -> Value {
    json!({
        "op": "transfer",
        "player": player,
        "host": host,
        "port": port,
    })
}

/// Transfers `player` (Minecraft 1.20.5+ only) to another server at `host:port` (added in 1.7).
///
/// Returns `false` if the player is offline or on an older client version.
pub fn transfer(player: &str, host: &str, port: u16) -> Result<bool, Error> {
    let val = host_call(&transfer_request(player, host, port))?;
    parse_ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_0_and_v1_1_requests_match_abi_shape() {
        assert_eq!(players_request(), json!({ "op": "players" }));
        assert_eq!(
            player_request("Notch"),
            json!({ "op": "player", "name": "Notch" })
        );
        assert_eq!(servers_request(), json!({ "op": "servers" }));
        assert_eq!(
            message_request("Notch", "&aHi"),
            json!({ "op": "message", "player": "Notch", "text": "&aHi" })
        );
        assert_eq!(
            send_request("Notch", "survival"),
            json!({ "op": "send", "player": "Notch", "server": "survival" })
        );
        assert_eq!(
            kick_request("Notch", "&cBye"),
            json!({ "op": "kick", "player": "Notch", "reason": "&cBye" })
        );
        assert_eq!(
            has_permission_request("Notch", "x.y"),
            json!({ "op": "has_permission", "player": "Notch", "permission": "x.y" })
        );
        assert_eq!(
            data_get_request("k"),
            json!({ "op": "data_get", "key": "k" })
        );
        assert_eq!(
            data_set_request("k", json!({ "count": 2 })),
            json!({ "op": "data_set", "key": "k", "value": { "count": 2 } })
        );
        assert_eq!(
            data_set_request("k", Value::Null),
            json!({ "op": "data_set", "key": "k", "value": null })
        );
        assert_eq!(
            schedule_every_request("tick", 5),
            json!({ "op": "schedule", "id": "tick", "every_secs": 5 })
        );
        assert_eq!(
            schedule_after_request("once", 10),
            json!({ "op": "schedule", "id": "once", "after_secs": 10 })
        );
        assert_eq!(
            cancel_request("tick"),
            json!({ "op": "cancel", "id": "tick" })
        );
        assert_eq!(
            plugin_message_request("Notch", "myplugin:main", &[1, 2, 3], MessageSide::Server),
            json!({
                "op": "plugin_message",
                "player": "Notch",
                "channel": "myplugin:main",
                "data": "AQID",
                "to": "server"
            })
        );
        assert_eq!(
            console_request("glist"),
            json!({ "op": "console", "command": "glist" })
        );
    }

    #[test]
    fn v1_2_requests_match_abi_shape() {
        assert_eq!(proxy_request(), json!({ "op": "proxy" }));
        assert_eq!(time_request(), json!({ "op": "time" }));
        assert_eq!(
            config_request("interval_ms = 1000\n"),
            json!({ "op": "config", "default": "interval_ms = 1000\n" })
        );
        assert_eq!(
            schedule_every_ms_request("hud", 250),
            json!({ "op": "schedule", "id": "hud", "every_ms": 250 })
        );
        assert_eq!(
            schedule_after_ms_request("fade", 500),
            json!({ "op": "schedule", "id": "fade", "after_ms": 500 })
        );
    }

    #[test]
    fn parse_v1_2_responses() {
        let info = parse_proxy_info(json!({
            "online": 12,
            "max": 500,
            "version": "0.3.0"
        }))
        .expect("parse proxy info");
        assert_eq!(
            info,
            ProxyInfo {
                online: 12,
                max: 500,
                version: "0.3.0".to_owned(),
            }
        );
        assert!(matches!(
            parse_proxy_info(json!({ "error": "unavailable" })),
            Err(Error::Host(msg)) if msg == "unavailable"
        ));

        let ts = parse_time_ms(json!({ "unix_ms": 1764851234567u64 })).expect("parse time_ms");
        assert_eq!(ts, 1764851234567);
        assert!(matches!(
            parse_time_ms(json!({ "error": "clock error" })),
            Err(Error::Host(msg)) if msg == "clock error"
        ));

        #[derive(Debug, PartialEq, serde::Deserialize)]
        struct MyCfg {
            interval_ms: u64,
            header: String,
        }
        let cfg: MyCfg = parse_config(json!({
            "interval_ms": 1000,
            "header": "&bMy Network"
        }))
        .expect("parse config");
        assert_eq!(
            cfg,
            MyCfg {
                interval_ms: 1000,
                header: "&bMy Network".to_owned(),
            }
        );
        assert!(matches!(
            parse_config::<MyCfg>(json!({ "error": "invalid toml" })),
            Err(Error::Host(msg)) if msg == "invalid toml"
        ));
    }

    #[test]
    fn v1_3_requests_match_abi_shape() {
        let get_req = HttpRequest::get("https://proxycheck.io/v2/1.2.3.4?vpn=1");
        assert_eq!(
            http_request(&get_req).expect("serialize get request"),
            json!({
                "op": "http",
                "url": "https://proxycheck.io/v2/1.2.3.4?vpn=1",
                "method": "GET"
            })
        );

        let post_req = HttpRequest::post("https://example.com/api")
            .header("Content-Type", "application/json")
            .header("X-Key", "secret")
            .body(r#"{"ok":true}"#)
            .timeout_ms(3000);
        assert_eq!(
            http_request(&post_req).expect("serialize post request"),
            json!({
                "op": "http",
                "url": "https://example.com/api",
                "method": "POST",
                "headers": {
                    "Content-Type": "application/json",
                    "X-Key": "secret"
                },
                "body": "{\"ok\":true}",
                "timeout_ms": 3000
            })
        );

        assert_eq!(
            login_decision_request("069a79f4-44e9-4726-a5be-fca90e38aaf5", None),
            json!({
                "op": "login_decision",
                "player": "069a79f4-44e9-4726-a5be-fca90e38aaf5",
                "deny": null
            })
        );
        assert_eq!(
            login_decision_request("Notch", Some("&cVPNs are blocked.")),
            json!({
                "op": "login_decision",
                "player": "Notch",
                "deny": "&cVPNs are blocked."
            })
        );
    }

    #[test]
    fn parse_v1_3_responses() {
        assert_eq!(parse_http_id(json!({ "id": 7 })).unwrap(), 7);
        assert!(matches!(
            parse_http_id(json!({ "error": "host not allowed" })),
            Err(Error::Host(msg)) if msg == "host not allowed"
        ));
        assert!(matches!(
            parse_http_id(json!({ "ok": true })),
            Err(Error::UnexpectedResponse(_))
        ));

        assert!(parse_ok(json!({ "ok": true })).unwrap());
        assert!(!parse_ok(json!({ "ok": false })).unwrap());
    }

    #[test]
    fn v1_5_filtered_message_requests_and_responses() {
        assert_eq!(
            message_with_request("&aHi", &MessageFilter::new()).unwrap(),
            json!({
                "op": "message",
                "player": "*",
                "text": "&aHi"
            })
        );
        assert_eq!(
            message_with_request("&aHi", &MessageFilter::new().server("lobby")).unwrap(),
            json!({
                "op": "message",
                "player": "*",
                "text": "&aHi",
                "server": "lobby"
            })
        );
        assert_eq!(
            message_with_request("&bStaff", &MessageFilter::new().permission("chat.staff"))
                .unwrap(),
            json!({
                "op": "message",
                "player": "*",
                "text": "&bStaff",
                "permission": "chat.staff"
            })
        );
        assert_eq!(
            message_with_request(
                "&eAlert",
                &MessageFilter::new()
                    .server("lobby")
                    .permission("chat.staff")
            )
            .unwrap(),
            json!({
                "op": "message",
                "player": "*",
                "text": "&eAlert",
                "server": "lobby",
                "permission": "chat.staff"
            })
        );

        assert_eq!(parse_sent(json!({ "ok": true, "sent": 4 })).unwrap(), 4);
        assert!(matches!(
            parse_sent(json!({ "error": "bad filter" })),
            Err(Error::Host(msg)) if msg == "bad filter"
        ));
        assert!(matches!(
            parse_sent(json!({ "ok": true })),
            Err(Error::UnexpectedResponse(_))
        ));
    }

    #[test]
    fn v1_7_transfer_request_and_response() {
        assert_eq!(
            transfer_request("Notch", "play.other.net", 25565),
            json!({
                "op": "transfer",
                "player": "Notch",
                "host": "play.other.net",
                "port": 25565
            })
        );
        assert!(parse_ok(json!({ "ok": true })).unwrap());
        assert!(!parse_ok(json!({ "ok": false })).unwrap());
        assert!(matches!(
            parse_ok(json!({ "error": "invalid 'port'" })),
            Err(Error::Host(msg)) if msg == "invalid 'port'"
        ));
    }
}
