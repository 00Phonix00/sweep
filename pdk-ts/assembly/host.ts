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

// ---------------------------------------------------------------- added in 1.8

/** Lists sorted keys stored in this plugin's KV store, optionally filtered by `prefix` (added in 1.8). */
export function dataKeys(prefix: string | null = null): Array<string> {
  _lastError = null;
  const req = JsonValue.object().setString("op", "data_keys");
  if (prefix !== null) {
    req.setString("prefix", prefix);
  }
  const val = hostCall(req);
  if (checkHostError(val)) return [];
  if (!val.isArray()) {
    _lastError = "unexpected host response (expected string array)";
    return [];
  }
  return val.asStringArray();
}

/** Click action for a rich `TextComponent` (added in 1.8). */
export enum ClickAction {
  RunCommand = 0,
  SuggestCommand = 1,
  OpenUrl = 2,
  CopyToClipboard = 3,
}

function clickActionToString(action: ClickAction): string {
  switch (action) {
    case ClickAction.RunCommand:
      return "run_command";
    case ClickAction.SuggestCommand:
      return "suggest_command";
    case ClickAction.OpenUrl:
      return "open_url";
    case ClickAction.CopyToClipboard:
      return "copy_to_clipboard";
    default:
      return "run_command";
  }
}

/** Structured rich-text component for the extended `message` host op (added in 1.8). */
export class TextComponent {
  private _text: string | null = null;
  private _color: string | null = null;
  private _hasBold: bool = false;
  private _bold: bool = false;
  private _hasItalic: bool = false;
  private _italic: bool = false;
  private _hasUnderlined: bool = false;
  private _underlined: bool = false;
  private _hasStrikethrough: bool = false;
  private _strikethrough: bool = false;
  private _hasObfuscated: bool = false;
  private _obfuscated: bool = false;
  private _hasClick: bool = false;
  private _clickAction: ClickAction = ClickAction.RunCommand;
  private _clickValue: string = "";
  private _hoverText: string | null = null;
  private _hoverComponent: TextComponent | null = null;
  private _extra: Array<TextComponent> = [];

  constructor(text: string | null = null) {
    this._text = text;
  }

  static text(text: string): TextComponent {
    return new TextComponent(text);
  }

  color(color: string): TextComponent {
    this._color = color;
    return this;
  }

  bold(bold: bool = true): TextComponent {
    this._hasBold = true;
    this._bold = bold;
    return this;
  }

  italic(italic: bool = true): TextComponent {
    this._hasItalic = true;
    this._italic = italic;
    return this;
  }

  underlined(underlined: bool = true): TextComponent {
    this._hasUnderlined = true;
    this._underlined = underlined;
    return this;
  }

  strikethrough(strikethrough: bool = true): TextComponent {
    this._hasStrikethrough = true;
    this._strikethrough = strikethrough;
    return this;
  }

  obfuscated(obfuscated: bool = true): TextComponent {
    this._hasObfuscated = true;
    this._obfuscated = obfuscated;
    return this;
  }

  click(action: ClickAction, value: string): TextComponent {
    this._hasClick = true;
    this._clickAction = action;
    this._clickValue = value;
    return this;
  }

  runCommand(command: string): TextComponent {
    return this.click(ClickAction.RunCommand, command);
  }

  suggestCommand(command: string): TextComponent {
    return this.click(ClickAction.SuggestCommand, command);
  }

  openUrl(url: string): TextComponent {
    return this.click(ClickAction.OpenUrl, url);
  }

  copyToClipboard(text: string): TextComponent {
    return this.click(ClickAction.CopyToClipboard, text);
  }

  hoverText(text: string): TextComponent {
    this._hoverText = text;
    this._hoverComponent = null;
    return this;
  }

  hoverComponent(component: TextComponent): TextComponent {
    this._hoverComponent = component;
    this._hoverText = null;
    return this;
  }

  extra(child: TextComponent): TextComponent {
    this._extra.push(child);
    return this;
  }

  extras(children: Array<TextComponent>): TextComponent {
    for (let i = 0; i < children.length; i++) {
      this._extra.push(children[i]);
    }
    return this;
  }

  toJson(): JsonValue {
    const obj = JsonValue.object();
    const t = this._text;
    if (t !== null) obj.setString("text", t);
    const c = this._color;
    if (c !== null) obj.setString("color", c);
    if (this._hasBold) obj.setBool("bold", this._bold);
    if (this._hasItalic) obj.setBool("italic", this._italic);
    if (this._hasUnderlined) obj.setBool("underlined", this._underlined);
    if (this._hasStrikethrough) obj.setBool("strikethrough", this._strikethrough);
    if (this._hasObfuscated) obj.setBool("obfuscated", this._obfuscated);
    if (this._hasClick) {
      obj.set(
        "click",
        JsonValue.object()
          .setString("action", clickActionToString(this._clickAction))
          .setString("value", this._clickValue)
      );
    }
    const ht = this._hoverText;
    const hc = this._hoverComponent;
    if (ht !== null) {
      obj.setString("hover", ht);
    } else if (hc !== null) {
      obj.set("hover", hc.toJson());
    }
    if (this._extra.length > 0) {
      const arr = JsonValue.array();
      for (let i = 0; i < this._extra.length; i++) {
        arr.push(this._extra[i].toJson());
      }
      obj.set("extra", arr);
    }
    return obj;
  }
}

/** Sends a rich `TextComponent` message to `playerName` (added in 1.8). */
export function messageComponent(playerName: string, component: TextComponent): bool {
  _lastError = null;
  const val = hostCall(
    JsonValue.object()
      .setString("op", "message")
      .setString("player", playerName)
      .set("component", component.toJson())
  );
  return parseOk(val);
}

/** Broadcasts a rich `TextComponent` message to every online player (added in 1.8). */
export function broadcastComponent(component: TextComponent): bool {
  return messageComponent("*", component);
}

/**
 * Broadcasts a rich `TextComponent` message to all players matching `filter` (added in 1.8).
 * Returns the number of players who received the message (`sent`), or `-1` on error.
 */
export function messageComponentWith(component: TextComponent, filter: MessageFilter): i32 {
  _lastError = null;
  const req = JsonValue.object()
    .setString("op", "message")
    .setString("player", "*")
    .set("component", component.toJson());
  filter.applyTo(req);
  return parseCountField(hostCall(req), "sent");
}

function parseRemoved(val: JsonValue): bool {
  if (checkHostError(val)) return false;
  const okVal = val.get("ok");
  if (okVal === null || !okVal.isBool() || !okVal.asBool(false)) {
    _lastError = "unexpected host response (expected `ok: true` with boolean `removed` field)";
    return false;
  }
  const rem = val.get("removed");
  if (rem === null || !rem.isBool()) {
    _lastError = "unexpected host response (expected boolean `removed` field)";
    return false;
  }
  return rem.asBool(false);
}

/**
 * Grants or negates a direct permission node on `playerName` (added in 1.8).
 * Requires `.permissions(true)` in the plugin's `Manifest`.
 */
export function permUserSet(
  playerName: string,
  permission: string,
  value: bool = true,
  server: string | null = null,
  expirySecs: u64 = 0
): bool {
  _lastError = null;
  const req = JsonValue.object()
    .setString("op", "perm_user_set")
    .setString("player", playerName)
    .setString("permission", permission)
    .setBool("value", value);
  if (server !== null) req.setString("server", server);
  if (expirySecs > 0) req.setI64("expiry_secs", <i64>expirySecs);
  return parseOk(hostCall(req));
}

/**
 * Removes a direct permission node from `playerName`, returning whether an entry was removed (added in 1.8).
 * Requires `.permissions(true)` in the plugin's `Manifest`.
 */
export function permUserUnset(
  playerName: string,
  permission: string,
  server: string | null = null
): bool {
  _lastError = null;
  const req = JsonValue.object()
    .setString("op", "perm_user_unset")
    .setString("player", playerName)
    .setString("permission", permission);
  if (server !== null) req.setString("server", server);
  return parseRemoved(hostCall(req));
}

/**
 * Adds `playerName` to permission `group` (added in 1.8).
 * Requires `.permissions(true)` in the plugin's `Manifest`.
 */
export function permUserGroupAdd(
  playerName: string,
  group: string,
  server: string | null = null,
  expirySecs: u64 = 0
): bool {
  _lastError = null;
  const req = JsonValue.object()
    .setString("op", "perm_user_group_add")
    .setString("player", playerName)
    .setString("group", group);
  if (server !== null) req.setString("server", server);
  if (expirySecs > 0) req.setI64("expiry_secs", <i64>expirySecs);
  return parseOk(hostCall(req));
}

/**
 * Removes `playerName` from permission `group`, returning whether a membership was removed (added in 1.8).
 * Requires `.permissions(true)` in the plugin's `Manifest`.
 */
export function permUserGroupRemove(
  playerName: string,
  group: string,
  server: string | null = null
): bool {
  _lastError = null;
  const req = JsonValue.object()
    .setString("op", "perm_user_group_remove")
    .setString("player", playerName)
    .setString("group", group);
  if (server !== null) req.setString("server", server);
  return parseRemoved(hostCall(req));
}

// ---------------------------------------------------------------- added in 1.9

/** Anti-cheat status snapshot returned by `anticheatInfo` (added in 1.9). */
export class AnticheatInfo {
  total: i32 = 0;
  checks: Map<string, i32> = new Map<string, i32>();
  exempt: bool = false;

  static fromJson(val: JsonValue): AnticheatInfo | null {
    if (!val.isObject()) return null;
    const info = new AnticheatInfo();
    info.total = val.getI32("total", 0);
    info.exempt = val.getBool("exempt", false);
    const checksVal = val.getObject("checks");
    if (checksVal !== null) {
      const map = checksVal.asMap();
      const keys = map.keys();
      for (let i = 0; i < keys.length; i++) {
        const k = keys[i];
        info.checks.set(k, map.get(k).asI32(0));
      }
    }
    return info;
  }
}

/**
 * Queries a player's anti-cheat violation levels and exemption status (added in 1.9).
 * Returns `null` when the player is offline or on host error (inspect `lastError()`).
 */
export function anticheatInfo(playerName: string): AnticheatInfo | null {
  _lastError = null;
  const req = JsonValue.object()
    .setString("op", "anticheat_info")
    .setString("player", playerName);
  const res = hostCall(req);
  if (checkError(res) || res.isNull()) return null;
  return AnticheatInfo.fromJson(res);
}

/**
 * Temporarily exempts `playerName` from anti-cheat checks for `seconds` (or clears the
 * exemption when `seconds <= 0`), optionally scoped to a single `check` (added in 1.9).
 */
export function anticheatExempt(
  playerName: string,
  seconds: u64 = 0,
  check: string | null = null
): bool {
  _lastError = null;
  const req = JsonValue.object()
    .setString("op", "anticheat_exempt")
    .setString("player", playerName);
  if (seconds > 0) req.setI64("seconds", <i64>seconds);
  if (check !== null) req.setString("check", check);
  return parseOk(hostCall(req));
}

/**
 * Resets `playerName`'s anti-cheat violation levels (all checks when `check` is `null`,
 * or a single check) (added in 1.9).
 */
export function anticheatReset(
  playerName: string,
  check: string | null = null
): bool {
  _lastError = null;
  const req = JsonValue.object()
    .setString("op", "anticheat_reset")
    .setString("player", playerName);
  if (check !== null) req.setString("check", check);
  return parseOk(hostCall(req));
}

// ---------------------------------------------------------------- added in 1.10

/**
 * Sets whether `playerName` (name or UUID) is vanished (added in 1.10).
 * Returns `true` if the player is online and the state was applied, `false` if offline.
 */
export function vanish(playerName: string, vanished: bool): bool {
  _lastError = null;
  const req = JsonValue.object()
    .setString("op", "vanish")
    .setString("player", playerName)
    .setBool("vanished", vanished);
  return parseOk(hostCall(req));
}

/**
 * Queries whether `playerName` (name or UUID) is currently vanished (added in 1.10).
 */
export function isVanished(playerName: string): bool {
  _lastError = null;
  const req = JsonValue.object()
    .setString("op", "is_vanished")
    .setString("player", playerName);
  const res = hostCall(req);
  if (checkError(res)) return false;
  return res.asBool(false);
}

// ---------------------------------------------------------------- added in 1.11

/**
 * Calls an exported function `func` on another loaded plugin `plugin` (added in 1.11).
 *
 * Returns the JSON `result` on success, or `null` on error (check `lastError()` for
 * `"not_loaded"`, `"not_exported"`, `"timeout"`, or `"cycle"`).
 */
export function call(
  plugin: string,
  func: string,
  args: JsonValue = JsonValue.nullValue()
): JsonValue | null {
  _lastError = null;
  const req = JsonValue.object()
    .setString("op", "call")
    .setString("plugin", plugin)
    .setString("fn", func)
    .set("args", args);
  const res = hostCall(req);
  const okVal = res.get("ok");
  if (okVal === null || !okVal.isBool()) {
    if (!checkHostError(res)) {
      _lastError = "unexpected host response (expected object with boolean `ok` field)";
    }
    return null;
  }
  if (!okVal.asBool(false)) {
    const err = res.getString("error");
    _lastError = err !== null ? err : "call failed";
    return null;
  }
  const out = res.get("result");
  return out !== null ? out : JsonValue.nullValue();
}

/**
 * Broadcasts a fire-and-forget custom event on `channel` to all plugins subscribed to
 * `"custom:<channel>"` or `"custom:*"` (added in 1.11).
 *
 * Returns the number of subscribed plugins whose queues accepted the event, or `-1` on error.
 */
export function emit(
  channel: string,
  data: JsonValue = JsonValue.nullValue()
): i32 {
  _lastError = null;
  const req = JsonValue.object()
    .setString("op", "emit")
    .setString("channel", channel)
    .set("data", data);
  return parseCountField(hostCall(req), "delivered");
}
