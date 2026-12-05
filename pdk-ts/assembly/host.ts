import { LogLevel, hostCall, log } from "./abi";
import { base64Encode } from "./base64";
import { JsonKind, JsonValue } from "./json";
import { MessageSide, Player, ServerInfo, messageSideToString } from "./types";

let _lastError: string | null = null;

/** Returns the error message from the most recent host helper call, or `null` if it succeeded. */
export function lastError(): string | null {
  return _lastError;
}

/** Clears the stored error from previous host helper calls. */
export function clearLastError(): void {
  _lastError = null;
}

export function setLastError(msg: string | null): void {
  _lastError = msg;
}

export function checkHostError(val: JsonValue): bool {
  if (val.isObject()) {
    const err = val.getString("error");
    if (err !== null) {
      _lastError = err;
      return true;
    }
  }
  return false;
}

export function parseOk(val: JsonValue): bool {
  if (checkHostError(val)) return false;
  const okVal = val.get("ok");
  if (okVal === null || !okVal.isBool()) {
    _lastError = "unexpected host response (expected object with boolean `ok` field)";
    return false;
  }
  return okVal.asBool(false);
}

export function parseCountField(val: JsonValue, field: string): i32 {
  if (checkHostError(val)) return -1;
  const okVal = val.get("ok");
  if (okVal === null || !okVal.isBool() || !okVal.asBool(false)) {
    _lastError = "unexpected host response (expected `ok: true` with `" + field + "` count)";
    return -1;
  }
  const num = val.get(field);
  if (num === null || !num.isNumber()) {
    _lastError = "unexpected host response (expected integer `" + field + "` field)";
    return -1;
  }
  return num.asI32(-1);
}

/** Lists all players currently connected to Sweep. */
export function players(): Array<Player> {
  _lastError = null;
  const val = hostCall(JsonValue.object().setString("op", "players"));
  if (checkHostError(val)) return [];
  if (!val.isArray()) {
    _lastError = "unexpected host response (expected player array)";
    return [];
  }
  const arr = val.asArray();
  const out = new Array<Player>();
  for (let i = 0; i < arr.length; i++) {
    const p = Player.fromJson(arr[i]);
    if (p !== null) out.push(p);
  }
  return out;
}

/** Looks up a connected player by name or UUID. */
export function player(nameOrUuid: string): Player | null {
  _lastError = null;
  const val = hostCall(
    JsonValue.object().setString("op", "player").setString("name", nameOrUuid)
  );
  if (val.isNull()) return null;
  if (checkHostError(val)) return null;
  return Player.fromJson(val);
}

/** Lists all backend servers configured in Sweep along with their ping status. */
export function servers(): Array<ServerInfo> {
  _lastError = null;
  const val = hostCall(JsonValue.object().setString("op", "servers"));
  if (checkHostError(val)) return [];
  if (!val.isArray()) {
    _lastError = "unexpected host response (expected server array)";
    return [];
  }
  const arr = val.asArray();
  const out = new Array<ServerInfo>();
  for (let i = 0; i < arr.length; i++) {
    const s = ServerInfo.fromJson(arr[i]);
    if (s !== null) out.push(s);
  }
  return out;
}

/**
 * Sends a chat message (supporting `&` color codes) to `player` (name, UUID, or `"*"`).
 * Returns `false` if the player is not currently online.
 */
export function message(playerName: string, text: string): bool {
  _lastError = null;
  const val = hostCall(
    JsonValue.object()
      .setString("op", "message")
      .setString("player", playerName)
      .setString("text", text)
  );
  return parseOk(val);
}

/** Broadcasts a chat message (supporting `&` color codes) to every online player. */
export function broadcast(text: string): bool {
  return message("*", text);
}

/** Target filters for `messageWith` (`"player": "*"`, added in 1.5). */
export class MessageFilter {
  private _server: string | null = null;
  private _permission: string | null = null;

  server(server: string): MessageFilter {
    this._server = server;
    return this;
  }

  permission(permission: string): MessageFilter {
    this._permission = permission;
    return this;
  }

  applyTo(obj: JsonValue): void {
    const s = this._server;
    if (s !== null) obj.setString("server", s);
    const p = this._permission;
    if (p !== null) obj.setString("permission", p);
  }
}

/**
 * Broadcasts `text` (`&` color codes) to all players matching `filter` (added in 1.5).
 * Returns the number of players who received the message (`sent`), or `-1` on error.
 */
export function messageWith(text: string, filter: MessageFilter): i32 {
  _lastError = null;
  const req = JsonValue.object()
    .setString("op", "message")
    .setString("player", "*")
    .setString("text", text);
  filter.applyTo(req);
  return parseCountField(hostCall(req), "sent");
}

/**
 * Broadcasts `text` (`&` color codes) to every player currently on `server` (added in 1.5).
 * Returns the number of players who received the message (`sent`), or `-1` on error.
 */
export function messageServer(server: string, text: string): i32 {
  return messageWith(text, new MessageFilter().server(server));
}

/**
 * Broadcasts `text` (`&` color codes) to every online player holding `permission` (added in 1.5).
 * Returns the number of players who received the message (`sent`), or `-1` on error.
 */
export function messagePermission(permission: string, text: string): i32 {
  return messageWith(text, new MessageFilter().permission(permission));
}

/** Transfers `player` to the named backend `server`. */
export function send(playerName: string, server: string): bool {
  _lastError = null;
  const val = hostCall(
    JsonValue.object()
      .setString("op", "send")
      .setString("player", playerName)
      .setString("server", server)
  );
  return parseOk(val);
}

/**
 * Transfers `player` (Minecraft 1.20.5+ only) to another server at `host:port` (added in 1.7).
 * Returns `false` if the player is offline or on an older client version.
 */
export function transfer(playerName: string, host: string, port: i32): bool {
  _lastError = null;
  const val = hostCall(
    JsonValue.object()
      .setString("op", "transfer")
      .setString("player", playerName)
      .setString("host", host)
      .setI32("port", port)
  );
  return parseOk(val);
}

/** Disconnects `player` from Sweep with `reason` (supporting `&` color codes). */
export function kick(playerName: string, reason: string): bool {
  _lastError = null;
  const val = hostCall(
    JsonValue.object()
      .setString("op", "kick")
      .setString("player", playerName)
      .setString("reason", reason)
  );
  return parseOk(val);
}

/** Checks whether `player` holds `permission`. Works during `login` too. */
export function hasPermission(playerName: string, permission: string): bool {
  _lastError = null;
  const val = hostCall(
    JsonValue.object()
      .setString("op", "has_permission")
      .setString("player", playerName)
      .setString("permission", permission)
  );
  if (checkHostError(val)) return false;
  if (!val.isBool()) {
    _lastError = "unexpected host response (expected boolean permission result)";
    return false;
  }
  return val.asBool(false);
}

/** Reads a per-plugin JSON value stored under `key` (`plugins/<name>.data.json`). */
export function dataGet(key: string): JsonValue {
  _lastError = null;
  const val = hostCall(
    JsonValue.object().setString("op", "data_get").setString("key", key)
  );
  if (checkHostError(val)) return JsonValue.nullValue();
  return val;
}

/** Persists `value` under `key` in `plugins/<name>.data.json`. Passing `JsonValue.nullValue()` deletes the key. */
export function dataSet(key: string, value: JsonValue): bool {
  _lastError = null;
  const val = hostCall(
    JsonValue.object()
      .setString("op", "data_set")
      .setString("key", key)
      .set("value", value)
  );
  return parseOk(val);
}

/** Deletes `key` from `plugins/<name>.data.json`. */
export function dataDelete(key: string): bool {
  return dataSet(key, JsonValue.nullValue());
}

/**
 * Schedules a repeating timer with `id` every `everySecs` seconds (minimum 1, added in 1.1).
 * Do not call inside `manifest()`.
 */
export function scheduleEvery(id: string, everySecs: u64): bool {
  _lastError = null;
  const val = hostCall(
    JsonValue.object()
      .setString("op", "schedule")
      .setString("id", id)
      .setI64("every_secs", <i64>everySecs)
  );
  return parseOk(val);
}

/**
 * Schedules a one-shot timer with `id` firing after `afterSecs` seconds (minimum 1, added in 1.1).
 * Do not call inside `manifest()`.
 */
export function scheduleAfter(id: string, afterSecs: u64): bool {
  _lastError = null;
  const val = hostCall(
    JsonValue.object()
      .setString("op", "schedule")
      .setString("id", id)
      .setI64("after_secs", <i64>afterSecs)
  );
  return parseOk(val);
}

/** Like `scheduleEvery` with a period in milliseconds (minimum 50, added in 1.2). */
export function scheduleEveryMs(id: string, everyMs: u64): bool {
  _lastError = null;
  const val = hostCall(
    JsonValue.object()
      .setString("op", "schedule")
      .setString("id", id)
      .setI64("every_ms", <i64>everyMs)
  );
  return parseOk(val);
}

/** Like `scheduleAfter` with a delay in milliseconds (minimum 50, added in 1.2). */
export function scheduleAfterMs(id: string, afterMs: u64): bool {
  _lastError = null;
  const val = hostCall(
    JsonValue.object()
      .setString("op", "schedule")
      .setString("id", id)
      .setI64("after_ms", <i64>afterMs)
  );
  return parseOk(val);
}

/** Cancels an active timer owned by this plugin (added in 1.1). */
export function cancel(id: string): bool {
  _lastError = null;
  const val = hostCall(
    JsonValue.object().setString("op", "cancel").setString("id", id)
  );
  return parseOk(val);
}

/** Sends a custom-payload plugin message with a Base64-encoded string (added in 1.1). */
export function pluginMessage(
  playerName: string,
  channel: string,
  dataBase64: string,
  to: MessageSide
): bool {
  _lastError = null;
  const val = hostCall(
    JsonValue.object()
      .setString("op", "plugin_message")
      .setString("player", playerName)
      .setString("channel", channel)
      .setString("data", dataBase64)
      .setString("to", messageSideToString(to))
  );
  return parseOk(val);
}

/** Sends a custom-payload plugin message from raw bytes, encoding as Base64 automatically (added in 1.1). */
export function pluginMessageBytes(
  playerName: string,
  channel: string,
  data: Uint8Array,
  to: MessageSide
): bool {
  return pluginMessage(playerName, channel, base64Encode(data), to);
}

/** Proxy-wide numbers (`proxy` op, added in 1.2). */
export class ProxyInfo {
  online: i32 = 0;
  max: i32 = 0;
  version: string = "";

  static fromJson(val: JsonValue): ProxyInfo | null {
    if (!val.isObject()) return null;
    const info = new ProxyInfo();
    info.online = val.getI32("online", 0);
    info.max = val.getI32("max", 0);
    info.version = val.getStringOr("version", "");
    return info;
  }
}

/** Returns online/max player counts and Sweep's version (added in 1.2). */
export function proxyInfo(): ProxyInfo | null {
  _lastError = null;
  const val = hostCall(JsonValue.object().setString("op", "proxy"));
  if (checkHostError(val)) return null;
  return ProxyInfo.fromJson(val);
}

/** Wall-clock time in milliseconds since the Unix epoch, UTC, or `-1` on error (added in 1.2). */
export function timeMs(): i64 {
  _lastError = null;
  const val = hostCall(JsonValue.object().setString("op", "time"));
  if (checkHostError(val)) return -1;
  const ms = val.get("unix_ms");
  if (ms === null || !ms.isNumber()) {
    _lastError = "unexpected host response (expected integer `unix_ms` field)";
    return -1;
  }
  return ms.asI64(-1);
}

/**
 * Reads `plugins/<name>.toml` as a `JsonValue`, writing `defaultToml` there first if the file
 * does not exist (added in 1.2). Returns `JsonValue.nullValue()` on parse/host error (`lastError()` set).
 */
export function config(defaultToml: string): JsonValue {
  _lastError = null;
  const val = hostCall(
    JsonValue.object().setString("op", "config").setString("default", defaultToml)
  );
  if (checkHostError(val)) return JsonValue.nullValue();
  if (val.kind != JsonKind.Object) {
    _lastError = "unexpected host response (expected config JSON object)";
    return JsonValue.nullValue();
  }
  return val;
}

/** Request builder for the asynchronous `http` host operation (added in 1.3). */
export class HttpRequest {
  readonly url: string;
  private _method: string | null = null;
  private _headers: Map<string, string> = new Map<string, string>();
  private _body: string | null = null;
  private _hasTimeout: bool = false;
  private _timeoutMs: i64 = 0;

  constructor(url: string) {
    this.url = url;
  }

  static get(url: string): HttpRequest {
    return new HttpRequest(url).method("GET");
  }

  static post(url: string): HttpRequest {
    return new HttpRequest(url).method("POST");
  }

  method(method: string): HttpRequest {
    this._method = method;
    return this;
  }

  header(name: string, value: string): HttpRequest {
    this._headers.set(name, value);
    return this;
  }

  body(body: string): HttpRequest {
    this._body = body;
    return this;
  }

  timeoutMs(timeoutMs: i64): HttpRequest {
    this._hasTimeout = true;
    this._timeoutMs = timeoutMs;
    return this;
  }

  toJson(): JsonValue {
    const obj = JsonValue.object().setString("op", "http").setString("url", this.url);
    const m = this._method;
    if (m !== null) obj.setString("method", m);
    if (this._headers.size > 0) {
      const hObj = JsonValue.object();
      const keys = this._headers.keys();
      for (let i = 0; i < keys.length; i++) {
        const k = keys[i];
        hObj.setString(k, this._headers.get(k));
      }
      obj.set("headers", hObj);
    }
    const b = this._body;
    if (b !== null) obj.setString("body", b);
    if (this._hasTimeout) obj.setI64("timeout_ms", this._timeoutMs);
    return obj;
  }
}

/**
 * Starts an asynchronous HTTP request and returns its request `id` (or `-1` on error, added in 1.3).
 * Results arrive via an `http_response` event.
 */
export function http(request: HttpRequest): i64 {
  _lastError = null;
  const val = hostCall(request.toJson());
  if (checkHostError(val)) return -1;
  const idVal = val.get("id");
  if (idVal === null || !idVal.isNumber()) {
    _lastError = "unexpected host response (expected integer `id` field)";
    return -1;
  }
  return idVal.asI64(-1);
}

/**
 * Resolves a held `login` event for `player` (added in 1.3).
 * Pass `null` to allow or a reason string to deny.
 */
export function loginDecision(playerName: string, deny: string | null = null): bool {
  _lastError = null;
  const req = JsonValue.object()
    .setString("op", "login_decision")
    .setString("player", playerName);
  if (deny !== null) {
    req.setString("deny", deny);
  } else {
    req.setNull("deny");
  }
  return parseOk(hostCall(req));
}

/**
 * Queues a Sweep console command asynchronously (added in 1.1).
 * Requires `.console(true)` in the plugin's `Manifest`.
 */
export function console(command: string): bool {
  _lastError = null;
  const val = hostCall(
    JsonValue.object().setString("op", "console").setString("command", command)
  );
  if (checkHostError(val)) return false;
  const queued = val.get("queued");
  if (queued === null || !queued.isBool()) {
    _lastError = "unexpected host response (expected boolean `queued` field)";
    return false;
  }
  return queued.asBool(false);
}

/** Logs a debug message to Sweep. */
export function debug(message: string): void {
  log(LogLevel.Debug, message);
}

/** Logs an info message to Sweep. */
export function info(message: string): void {
  log(LogLevel.Info, message);
}

/** Logs a warning message to Sweep. */
export function warn(message: string): void {
  log(LogLevel.Warn, message);
}

/** Logs an error message to Sweep. */
export function error(message: string): void {
  log(LogLevel.Error, message);
}
