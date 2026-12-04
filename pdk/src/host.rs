//! High-level typed wrappers over Sweep's `host_call` operations and logging.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::abi::{Error, LogLevel, host_call, log};
use crate::types::{Player, ServerInfo};

fn check_host_error(val: &Value) -> Result<(), Error> {
    if let Some(msg) = val.get("error").and_then(Value::as_str) {
        return Err(Error::Host(msg.to_owned()));
    }
    Ok(())
}

fn parse_ok(val: Value) -> Result<bool, Error> {
    check_host_error(&val)?;
    val.get("ok")
        .and_then(Value::as_bool)
        .ok_or(Error::UnexpectedResponse("object with boolean `ok` field"))
}

/// Lists all players currently connected to Sweep.
pub fn players() -> Result<Vec<Player>, Error> {
    let val = host_call(&json!({ "op": "players" }))?;
    check_host_error(&val)?;
    Ok(serde_json::from_value(val)?)
}

/// Looks up a connected player by name or UUID.
pub fn player(name: &str) -> Result<Option<Player>, Error> {
    let val = host_call(&json!({ "op": "player", "name": name }))?;
    if val.is_null() {
        return Ok(None);
    }
    check_host_error(&val)?;
    Ok(Some(serde_json::from_value(val)?))
}

/// Lists all backend servers configured in Sweep along with their ping status.
pub fn servers() -> Result<Vec<ServerInfo>, Error> {
    let val = host_call(&json!({ "op": "servers" }))?;
    check_host_error(&val)?;
    Ok(serde_json::from_value(val)?)
}

/// Sends a chat message (supporting `&` color codes) to `player`.
///
/// Returns `false` if the player is not currently online.
pub fn message(player: &str, text: &str) -> Result<bool, Error> {
    let val = host_call(&json!({ "op": "message", "player": player, "text": text }))?;
    parse_ok(val)
}

/// Broadcasts a chat message (supporting `&` color codes) to every online player.
pub fn broadcast(text: &str) -> Result<bool, Error> {
    message("*", text)
}

/// Transfers `player` to the named backend `server`.
pub fn send(player: &str, server: &str) -> Result<bool, Error> {
    let val = host_call(&json!({ "op": "send", "player": player, "server": server }))?;
    parse_ok(val)
}

/// Disconnects `player` from Sweep with `reason` (supporting `&` color codes).
pub fn kick(player: &str, reason: &str) -> Result<bool, Error> {
    let val = host_call(&json!({ "op": "kick", "player": player, "reason": reason }))?;
    parse_ok(val)
}

/// Checks whether `player` holds `permission`.
pub fn has_permission(player: &str, permission: &str) -> Result<bool, Error> {
    let val = host_call(&json!({
        "op": "has_permission",
        "player": player,
        "permission": permission,
    }))?;
    check_host_error(&val)?;
    val.as_bool()
        .ok_or(Error::UnexpectedResponse("boolean permission result"))
}

/// Reads a per-plugin JSON value stored under `key` (`plugins/<name>.data.json`).
///
/// Returns `Ok(None)` when `key` is absent or `null`.
pub fn data_get<T: DeserializeOwned>(key: &str) -> Result<Option<T>, Error> {
    let val = host_call(&json!({ "op": "data_get", "key": key }))?;
    if val.is_null() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_value(val)?))
}

/// Persists `value` under `key` in `plugins/<name>.data.json`.
///
/// Passing `Value::Null` (or `Option::<T>::None`) deletes the key.
pub fn data_set<T: Serialize>(key: &str, value: T) -> Result<(), Error> {
    let val = host_call(&json!({ "op": "data_set", "key": key, "value": value }))?;
    let _ = parse_ok(val)?;
    Ok(())
}

/// Deletes `key` from `plugins/<name>.data.json`.
pub fn data_delete(key: &str) -> Result<(), Error> {
    data_set(key, Value::Null)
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
