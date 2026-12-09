import { ABI_VERSION } from "./abi";
import { JsonKind, JsonValue } from "./json";

/** Floodgate metadata for a Bedrock Edition player (added in 1.7). */
export class BedrockInfo {
  xuid: string = "";
  gamertag: string = "";
  version: string = "";
  deviceOs: i32 = 0;
  language: string = "";
  uiProfile: i32 = 0;
  inputMode: i32 = 0;
  linked: bool = false;

  static fromJson(val: JsonValue): BedrockInfo | null {
    if (!val.isObject()) return null;
    const b = new BedrockInfo();
    b.xuid = val.getStringOr("xuid", "");
    b.gamertag = val.getStringOr("gamertag", "");
    b.version = val.getStringOr("version", "");
    b.deviceOs = val.getI32("device_os", 0);
    b.language = val.getStringOr("language", "");
    b.uiProfile = val.getI32("ui_profile", 0);
    b.inputMode = val.getI32("input_mode", 0);
    b.linked = val.getBool("linked", false);
    return b;
  }
}

/** A Minecraft player connected to (or joining) Sweep. */
export class Player {
  uuid: string = "";
  name: string = "";
  ip: string = "";
  /** `null` while the player is still joining (e.g. during `login`). */
  server: string | null = null;
  protocol: i32 = 0;
  /** Keep-alive RTT in ms, or `-1` before the first measurement. */
  ping: i32 = -1;
  /** Primary permission group (`"default"` if unset). */
  group: string = "";
  /** Highest-priority prefix meta with `&` codes, or `null`. */
  prefix: string | null = null;
  /** Highest-priority suffix meta with `&` codes, or `null`. */
  suffix: string | null = null;
  /** `weight.<n>` of the primary group, `0` if none. */
  weight: i32 = 0;
  /** Bedrock metadata from Floodgate, or `null` for Java players (added in 1.7). */
  bedrock: BedrockInfo | null = null;
  /** Whether the player is currently vanished via Sweep's `/vanish` (added in 1.10). */
  vanished: bool = false;

  get hasPing(): bool {
    return this.ping >= 0;
  }

  static fromJson(val: JsonValue): Player | null {
    if (!val.isObject()) return null;
    const p = new Player();
    p.uuid = val.getStringOr("uuid", "");
    p.name = val.getStringOr("name", "");
    p.ip = val.getStringOr("ip", "");
    p.server = val.getString("server");
    p.protocol = val.getI32("protocol", 0);
    const pingVal = val.get("ping");
    p.ping = pingVal !== null && pingVal.isNumber() ? pingVal.asI32(-1) : -1;
    p.group = val.getStringOr("group", "");
    p.prefix = val.getString("prefix");
    p.suffix = val.getString("suffix");
    p.weight = val.getI32("weight", 0);
    const bedrockVal = val.get("bedrock");
    if (bedrockVal !== null && bedrockVal.isObject()) {
      p.bedrock = BedrockInfo.fromJson(bedrockVal);
    }
    p.vanished = val.getBool("vanished", false);
    return p;
  }
}

/** Status of a backend server configured in Sweep. */
export class ServerInfo {
  name: string = "";
  address: string = "";
  /** Whether the last status ping succeeded (`false` when `onlineKnown` is `false`). */
  online: bool = false;
  /** `false` before Sweep completes its first status ping (`"online": null`). */
  onlineKnown: bool = false;
  players: i32 = 0;
  /** `true` for Sweep's integrated virtual limbo (added in 1.7). */
  limbo: bool = false;

  static fromJson(val: JsonValue): ServerInfo | null {
    if (!val.isObject()) return null;
    const s = new ServerInfo();
    s.name = val.getStringOr("name", "");
    s.address = val.getStringOr("address", "");
    const on = val.get("online");
    if (on !== null && on.isBool()) {
      s.onlineKnown = true;
      s.online = on.asBool(false);
    }
    s.players = val.getI32("players", 0);
    s.limbo = val.getBool("limbo", false);
    return s;
  }
}

/** Origin or destination side for a plugin message (`"server"` or `"client"`). */
export enum MessageSide {
  Server = 0,
  Client = 1,
}

export function messageSideToString(side: MessageSide): string {
  return side == MessageSide.Client ? "client" : "server";
}

/** Event names a plugin can subscribe to in its `Manifest`. */
export enum EventKind {
  Login = 0,
  ChooseServer = 1,
  Switch = 2,
  Kicked = 3,
  Connected = 4,
  Disconnect = 5,
  Command = 6,
  TabComplete = 7,
  Chat = 8,
  PluginMessage = 9,
  Timer = 10,
  HttpResponse = 11,
  GuiClick = 12,
  GuiClose = 13,
  ServerList = 14,
  NpcClick = 15,
  Enable = 16,
  Disable = 17,
  ServerStatus = 18,
  PlayerCommand = 19,
  AnticheatFlag = 20,
  Vanish = 21,
  Call = 22,
  Custom = 23,
  Unknown = 255,
}

export function eventKindToString(kind: EventKind): string {
  switch (kind) {
    case EventKind.Login:
      return "login";
    case EventKind.ChooseServer:
      return "choose_server";
    case EventKind.Switch:
      return "switch";
    case EventKind.Kicked:
      return "kicked";
    case EventKind.Connected:
      return "connected";
    case EventKind.Disconnect:
      return "disconnect";
    case EventKind.Command:
      return "command";
    case EventKind.TabComplete:
      return "tab_complete";
    case EventKind.Chat:
      return "chat";
    case EventKind.PluginMessage:
      return "plugin_message";
    case EventKind.Timer:
      return "timer";
    case EventKind.HttpResponse:
      return "http_response";
    case EventKind.GuiClick:
      return "gui_click";
    case EventKind.GuiClose:
      return "gui_close";
    case EventKind.ServerList:
      return "server_list";
    case EventKind.NpcClick:
      return "npc_click";
    case EventKind.Enable:
      return "enable";
    case EventKind.Disable:
      return "disable";
    case EventKind.ServerStatus:
      return "server_status";
    case EventKind.PlayerCommand:
      return "player_command";
    case EventKind.AnticheatFlag:
      return "anticheat_flag";
    case EventKind.Vanish:
      return "vanish";
    case EventKind.Call:
      return "call";
    case EventKind.Custom:
      return "custom:*";
    default:
      return "unknown";
  }
}

export function parseEventKind(name: string): EventKind {
  if (name == "login") return EventKind.Login;
  if (name == "choose_server") return EventKind.ChooseServer;
  if (name == "switch") return EventKind.Switch;
  if (name == "kicked") return EventKind.Kicked;
  if (name == "connected") return EventKind.Connected;
  if (name == "disconnect") return EventKind.Disconnect;
  if (name == "command") return EventKind.Command;
  if (name == "tab_complete") return EventKind.TabComplete;
  if (name == "chat") return EventKind.Chat;
  if (name == "plugin_message") return EventKind.PluginMessage;
  if (name == "timer") return EventKind.Timer;
  if (name == "http_response") return EventKind.HttpResponse;
  if (name == "gui_click") return EventKind.GuiClick;
  if (name == "gui_close") return EventKind.GuiClose;
  if (name == "server_list") return EventKind.ServerList;
  if (name == "npc_click") return EventKind.NpcClick;
  if (name == "enable") return EventKind.Enable;
  if (name == "disable") return EventKind.Disable;
  if (name == "server_status") return EventKind.ServerStatus;
  if (name == "player_command") return EventKind.PlayerCommand;
  if (name == "anticheat_flag") return EventKind.AnticheatFlag;
  if (name == "vanish") return EventKind.Vanish;
  if (name == "call") return EventKind.Call;
  if (name == "custom") return EventKind.Custom;
  return EventKind.Unknown;
}

/** Command registration entry in a plugin `Manifest`. */
export class Command {
  readonly name: string;
  private _description: string = "";
  private _permission: string | null = null;
  private _aliases: Array<string> = [];

  constructor(name: string) {
    this.name = name;
  }

  description(description: string): Command {
    this._description = description;
    return this;
  }

  permission(permission: string): Command {
    this._permission = permission;
    return this;
  }

  /** Adds a single alias routed to this command's canonical name (added in 1.8). */
  alias(alias: string): Command {
    this._aliases.push(alias);
    return this;
  }

  /** Adds multiple aliases routed to this command's canonical name (added in 1.8). */
  aliases(aliases: Array<string>): Command {
    for (let i = 0; i < aliases.length; i++) {
      this._aliases.push(aliases[i]);
    }
    return this;
  }

  toJson(): JsonValue {
    const obj = JsonValue.object().setString("name", this.name);
    if (this._description.length > 0) {
      obj.setString("description", this._description);
    }
    const perm = this._permission;
    if (perm !== null) {
      obj.setString("permission", perm);
    }
    if (this._aliases.length > 0) {
      obj.set("aliases", JsonValue.stringArray(this._aliases));
    }
    return obj;
  }
}

/** Plugin metadata returned by `sweep_init`. */
export class Manifest {
  readonly abi: u32 = ABI_VERSION;
  readonly name: string;
  readonly version: string;
  private _events: Array<string> = [];
  private _commands: Array<Command> = [];
  private _channels: Array<string> = [];
  private _console: bool = false;
  private _http: Array<string> = [];
  private _limbo: bool = false;
  private _permissions: bool = false;
  private _exports: Array<string> = [];
  private _depends: Array<string> = [];
  private _softDepends: Array<string> = [];

  constructor(name: string, version: string) {
    this.name = name;
    this.version = version;
  }

  event(kind: EventKind): Manifest {
    this._events.push(eventKindToString(kind));
    return this;
  }

  events(kinds: Array<EventKind>): Manifest {
    for (let i = 0; i < kinds.length; i++) {
      this._events.push(eventKindToString(kinds[i]));
    }
    return this;
  }

  eventName(name: string): Manifest {
    this._events.push(name);
    return this;
  }

  command(cmd: Command): Manifest {
    this._commands.push(cmd);
    return this;
  }

  commands(cmds: Array<Command>): Manifest {
    for (let i = 0; i < cmds.length; i++) {
      this._commands.push(cmds[i]);
    }
    return this;
  }

  channel(channel: string): Manifest {
    this._channels.push(channel);
    return this;
  }

  channels(channels: Array<string>): Manifest {
    for (let i = 0; i < channels.length; i++) {
      this._channels.push(channels[i]);
    }
    return this;
  }

  console(allowed: bool = true): Manifest {
    this._console = allowed;
    return this;
  }

  httpHost(host: string): Manifest {
    this._http.push(host);
    return this;
  }

  http(hosts: Array<string>): Manifest {
    for (let i = 0; i < hosts.length; i++) {
      this._http.push(hosts[i]);
    }
    return this;
  }

  /** Activates Sweep's integrated limbo while this plugin is enabled (added in 1.7). */
  limbo(enabled: bool = true): Manifest {
    this._limbo = enabled;
    return this;
  }

  /** Grants permission to invoke `perm_user_*` mutation host ops (added in 1.8). */
  permissions(allowed: bool = true): Manifest {
    this._permissions = allowed;
    return this;
  }

  /** Declares a single exported RPC function callable by other plugins (added in 1.11). */
  exportFn(name: string): Manifest {
    this._exports.push(name);
    return this;
  }

  /** Declares multiple exported RPC functions callable by other plugins (added in 1.11). */
  exports(names: Array<string>): Manifest {
    for (let i = 0; i < names.length; i++) {
      this._exports.push(names[i]);
    }
    return this;
  }

  /** Adds a hard dependency that must be loaded before this plugin (added in 1.11). */
  depend(plugin: string): Manifest {
    this._depends.push(plugin);
    return this;
  }

  /** Adds multiple hard dependencies (added in 1.11). */
  depends(plugins: Array<string>): Manifest {
    for (let i = 0; i < plugins.length; i++) {
      this._depends.push(plugins[i]);
    }
    return this;
  }

  /** Adds an optional soft dependency loaded before this plugin when present (added in 1.11). */
  softDepend(plugin: string): Manifest {
    this._softDepends.push(plugin);
    return this;
  }

  /** Adds multiple optional soft dependencies (added in 1.11). */
  softDepends(plugins: Array<string>): Manifest {
    for (let i = 0; i < plugins.length; i++) {
      this._softDepends.push(plugins[i]);
    }
    return this;
  }

  /** Subscribes to custom event-bus broadcasts on `channel` (`"custom:<channel>"`; added in 1.11). */
  customEvent(channel: string): Manifest {
    this._events.push("custom:" + channel);
    return this;
  }

  /** Subscribes to all custom event-bus broadcasts (`"custom:*"`; added in 1.11). */
  allCustomEvents(): Manifest {
    this._events.push("custom:*");
    return this;
  }

  toJson(): JsonValue {
    const cmdArr = JsonValue.array();
    for (let i = 0; i < this._commands.length; i++) {
      cmdArr.push(this._commands[i].toJson());
    }
    const obj = JsonValue.object()
      .setI64("abi", <i64>this.abi)
      .setString("name", this.name)
      .setString("version", this.version)
      .set("events", JsonValue.stringArray(this._events))
      .set("commands", cmdArr);
    if (this._channels.length > 0) {
      obj.set("channels", JsonValue.stringArray(this._channels));
    }
    if (this._console) {
      obj.setBool("console", true);
    }
    if (this._http.length > 0) {
      obj.set("http", JsonValue.stringArray(this._http));
    }
    if (this._limbo) {
      obj.setBool("limbo", true);
    }
    if (this._permissions) {
      obj.setBool("permissions", true);
    }
    if (this._exports.length > 0) {
      obj.set("exports", JsonValue.stringArray(this._exports));
    }
    if (this._depends.length > 0) {
      obj.set("depends", JsonValue.stringArray(this._depends));
    }
    if (this._softDepends.length > 0) {
      obj.set("soft_depends", JsonValue.stringArray(this._softDepends));
    }
    return obj;
  }
}

/** Click type reported in `gui_click` events (added in 1.4). */
export enum ClickType {
  Left = 0,
  Right = 1,
  ShiftLeft = 2,
  ShiftRight = 3,
  Middle = 4,
  NumberKey = 5,
  OffhandSwap = 6,
  Double = 7,
  Drop = 8,
  DropAll = 9,
  Unknown = 255,
}

export function parseClickType(wire: string): ClickType {
  if (wire == "left") return ClickType.Left;
  if (wire == "right") return ClickType.Right;
  if (wire == "shift_left") return ClickType.ShiftLeft;
  if (wire == "shift_right") return ClickType.ShiftRight;
  if (wire == "middle") return ClickType.Middle;
  if (wire == "number_key") return ClickType.NumberKey;
  if (wire == "offhand_swap") return ClickType.OffhandSwap;
  if (wire == "double") return ClickType.Double;
  if (wire == "drop") return ClickType.Drop;
  if (wire == "drop_all") return ClickType.DropAll;
  return ClickType.Unknown;
}

/** Mouse button reported in `npc_click` events (added in 1.6). */
export enum NpcClick {
  Left = 0,
  Right = 1,
  Unknown = 255,
}

export function parseNpcClick(wire: string): NpcClick {
  if (wire == "left") return NpcClick.Left;
  if (wire == "right") return NpcClick.Right;
  return NpcClick.Unknown;
}

/** Reason an `enable` event fired (added in 1.7). */
export enum EnableReason {
  Startup = 0,
  Load = 1,
  Reload = 2,
  Unknown = 255,
}

export function parseEnableReason(wire: string): EnableReason {
  if (wire == "startup") return EnableReason.Startup;
  if (wire == "load") return EnableReason.Load;
  if (wire == "reload") return EnableReason.Reload;
  return EnableReason.Unknown;
}

/** Reason a `disable` event fired (added in 1.8). */
export enum DisableReason {
  Unload = 0,
  Reload = 1,
  Shutdown = 2,
  Unknown = 255,
}

export function parseDisableReason(wire: string): DisableReason {
  if (wire == "unload") return DisableReason.Unload;
  if (wire == "reload") return DisableReason.Reload;
  if (wire == "shutdown") return DisableReason.Shutdown;
  return DisableReason.Unknown;
}

/** Event dispatched from Sweep into `onEvent`. */
export class Event {
  readonly kind: EventKind;
  readonly eventName: string;
  /** Full parsed JSON object, available as a fallback for any event or custom fields. */
  readonly raw: JsonValue;

  player: Player | null = null;
  server: string = "";
  previous: string | null = null;
  from: string = "";
  to: string = "";
  reason: string = "";
  fallback: string | null = null;
  command: string = "";
  args: Array<string> = [];
  message: string = "";
  channel: string = "";
  data: string = "";
  id: string = "";
  httpId: i64 = 0;
  status: i32 = 0;
  body: string = "";
  error: string | null = null;
  slot: i32 = 0;
  click: string = "";
  clickType: ClickType = ClickType.Unknown;
  npcClick: NpcClick = NpcClick.Unknown;
  enableReason: EnableReason = EnableReason.Unknown;
  disableReason: DisableReason = DisableReason.Unknown;
  /** Hotbar slot (`0..8`) for `number_key` clicks, or `-1` when absent. */
  key: i32 = -1;
  address: string = "";
  protocol: i32 = 0;
  host: string = "";
  sneaking: bool = false;
  /** Backend online status for `server_status` events (added in 1.8). */
  online: bool = false;
  /** Backend player count for `server_status` events (added in 1.8). */
  players: i32 = 0;
  /** Anti-cheat check name for `anticheat_flag` events (added in 1.9). */
  check: string = "";
  /** Per-check violation level for `anticheat_flag` events (added in 1.9). */
  vl: i32 = 0;
  /** Flag detail string for `anticheat_flag` events (added in 1.9). */
  detail: string = "";
  /** New vanish state for `vanish` events (added in 1.10). */
  vanished: bool = false;
  /** Exported function name for `call` events (added in 1.11). */
  callFn: string = "";
  /** JSON arguments payload for `call` events (added in 1.11). */
  callArgs: JsonValue = JsonValue.nullValue();
  /** JSON data payload for `custom` event-bus broadcasts (added in 1.11). */
  customData: JsonValue = JsonValue.nullValue();

  private constructor(kind: EventKind, eventName: string, raw: JsonValue) {
    this.kind = kind;
    this.eventName = eventName;
    this.raw = raw;
  }

  static fromJson(val: JsonValue): Event | null {
    if (!val.isObject()) return null;
    const eventName = val.getString("event");
    if (eventName === null) return null;
    const kind = parseEventKind(eventName);
    const ev = new Event(kind, eventName, val);

    const playerVal = val.get("player");
    if (playerVal !== null && playerVal.isObject()) {
      ev.player = Player.fromJson(playerVal);
    }

    switch (kind) {
      case EventKind.Login:
      case EventKind.Disconnect:
        break;
      case EventKind.ChooseServer:
        ev.server = val.getStringOr("server", "");
        break;
      case EventKind.Switch:
        ev.from = val.getStringOr("from", "");
        ev.to = val.getStringOr("to", "");
        break;
      case EventKind.Kicked:
        ev.server = val.getStringOr("server", "");
        ev.reason = val.getStringOr("reason", "");
        ev.fallback = val.getString("fallback");
        break;
      case EventKind.Connected:
        ev.server = val.getStringOr("server", "");
        ev.previous = val.getString("previous");
        break;
      case EventKind.Command:
      case EventKind.TabComplete:
      case EventKind.PlayerCommand: {
        ev.command = val.getStringOr("command", "");
        const argsVal = val.get("args");
        if (argsVal !== null && argsVal.isArray()) {
          ev.args = argsVal.asStringArray();
        }
        break;
      }
      case EventKind.Chat:
        ev.message = val.getStringOr("message", "");
        break;
      case EventKind.PluginMessage:
        ev.channel = val.getStringOr("channel", "");
        ev.data = val.getStringOr("data", "");
        ev.from = val.getStringOr("from", "");
        break;
      case EventKind.Timer:
        ev.id = val.getStringOr("id", "");
        break;
      case EventKind.HttpResponse:
        ev.httpId = val.getI64("id", 0);
        ev.status = val.getI32("status", 0);
        ev.body = val.getStringOr("body", "");
        ev.error = val.getString("error");
        break;
      case EventKind.GuiClick: {
        ev.id = val.getStringOr("id", "");
        ev.slot = val.getI32("slot", 0);
        ev.click = val.getStringOr("click", "");
        ev.clickType = parseClickType(ev.click);
        const keyVal = val.get("key");
        ev.key = keyVal !== null && keyVal.isNumber() ? keyVal.asI32(-1) : -1;
        break;
      }
      case EventKind.GuiClose:
        ev.id = val.getStringOr("id", "");
        ev.reason = val.getStringOr("reason", "");
        break;
      case EventKind.ServerList:
        ev.address = val.getStringOr("address", "");
        ev.protocol = val.getI32("protocol", 0);
        ev.host = val.getStringOr("host", "");
        break;
      case EventKind.NpcClick:
        ev.id = val.getStringOr("id", "");
        ev.click = val.getStringOr("click", "");
        ev.npcClick = parseNpcClick(ev.click);
        ev.sneaking = val.getBool("sneaking", false);
        break;
      case EventKind.Enable:
        ev.reason = val.getStringOr("reason", "");
        ev.enableReason = parseEnableReason(ev.reason);
        break;
      case EventKind.Disable:
        ev.reason = val.getStringOr("reason", "");
        ev.disableReason = parseDisableReason(ev.reason);
        break;
      case EventKind.ServerStatus:
        ev.server = val.getStringOr("server", "");
        ev.online = val.getBool("online", false);
        ev.players = val.getI32("players", 0);
        break;
      case EventKind.AnticheatFlag:
        ev.check = val.getStringOr("check", "");
        ev.vl = val.getI32("vl", 0);
        ev.detail = val.getStringOr("detail", "");
        ev.server = val.getStringOr("server", "");
        break;
      case EventKind.Vanish:
        ev.vanished = val.getBool("vanished", false);
        break;
      case EventKind.Call: {
        ev.from = val.getStringOr("from", "");
        ev.callFn = val.getStringOr("fn", "");
        const a = val.get("args");
        ev.callArgs = a !== null ? a : JsonValue.nullValue();
        break;
      }
      case EventKind.Custom: {
        ev.from = val.getStringOr("from", "");
        ev.channel = val.getStringOr("channel", "");
        const d = val.get("data");
        ev.customData = d !== null ? d : JsonValue.nullValue();
        break;
      }
      default:
        break;
    }

    return ev;
  }
}

/** Optional status fields returned for a `server_list` event (added in 1.5). */
export class ServerListResponse {
  private _motd: string | null = null;
  private _hasOnline: bool = false;
  private _online: i32 = 0;
  private _hasMax: bool = false;
  private _max: i32 = 0;
  private _players: Array<string> | null = null;
  private _versionName: string | null = null;
  private _hasVersionProtocol: bool = false;
  private _versionProtocol: i32 = 0;
  private _favicon: string | null = null;

  motd(motd: string): ServerListResponse {
    this._motd = motd;
    return this;
  }

  online(online: i32): ServerListResponse {
    this._hasOnline = true;
    this._online = online;
    return this;
  }

  max(max: i32): ServerListResponse {
    this._hasMax = true;
    this._max = max;
    return this;
  }

  players(lines: Array<string>): ServerListResponse {
    this._players = lines;
    return this;
  }

  versionName(name: string): ServerListResponse {
    this._versionName = name;
    return this;
  }

  versionProtocol(protocol: i32): ServerListResponse {
    this._hasVersionProtocol = true;
    this._versionProtocol = protocol;
    return this;
  }

  favicon(favicon: string): ServerListResponse {
    this._favicon = favicon;
    return this;
  }

  applyTo(obj: JsonValue): void {
    const m = this._motd;
    if (m !== null) obj.setString("motd", m);
    if (this._hasOnline) obj.setI32("online", this._online);
    if (this._hasMax) obj.setI32("max", this._max);
    const p = this._players;
    if (p !== null) obj.set("players", JsonValue.stringArray(p));
    const vn = this._versionName;
    if (vn !== null) obj.setString("version_name", vn);
    if (this._hasVersionProtocol) obj.setI32("version_protocol", this._versionProtocol);
    const fav = this._favicon;
    if (fav !== null) obj.setString("favicon", fav);
  }
}

/** Optional response returned from `onEvent`. */
export class Response {
  private _json: JsonValue;

  constructor() {
    this._json = JsonValue.object();
  }

  /** Creates a `Response` backed by a raw `JsonValue` object. */
  static raw(json: JsonValue): Response {
    const r = new Response();
    if (json.kind == JsonKind.Object) {
      r._json = json;
    }
    return r;
  }

  static deny(message: string): Response {
    return new Response().withDeny(message);
  }

  static hold(ms: i64): Response {
    return new Response().withHold(ms);
  }

  static server(name: string): Response {
    return new Response().withServer(name);
  }

  /** Cancels a `switch` or `chat` event; omit `message` (or pass `null`) for `{"cancel": true}`. */
  static cancel(message: string | null = null): Response {
    return message === null
      ? new Response().withCancelBool(true)
      : new Response().withCancel(message);
  }

  static cancelBool(cancel: bool): Response {
    return new Response().withCancelBool(cancel);
  }

  static cancelChat(): Response {
    return new Response().withCancelBool(true);
  }

  static cancelChatWith(message: string): Response {
    return new Response().withCancel(message);
  }

  static fallback(name: string): Response {
    return new Response().withFallback(name);
  }

  static disconnect(message: string): Response {
    return new Response().withDisconnect(message);
  }

  static reply(text: string): Response {
    return new Response().withReply(text);
  }

  static suggestions(items: Array<string>): Response {
    return new Response().withSuggestions(items);
  }

  static serverList(sl: ServerListResponse): Response {
    return new Response().withServerList(sl);
  }

  /** Returns `val` as the `"result"` of an inter-plugin `call` event (added in 1.11). */
  static result(val: JsonValue): Response {
    return new Response().withResult(val);
  }

  withDeny(message: string): Response {
    this._json.setString("deny", message);
    return this;
  }

  withHold(ms: i64): Response {
    this._json.setI64("hold", ms);
    return this;
  }

  withServer(name: string): Response {
    this._json.setString("server", name);
    return this;
  }

  withCancel(message: string): Response {
    this._json.setString("cancel", message);
    return this;
  }

  withCancelBool(cancel: bool): Response {
    this._json.setBool("cancel", cancel);
    return this;
  }

  withFallback(name: string): Response {
    this._json.setString("fallback", name);
    return this;
  }

  withDisconnect(message: string): Response {
    this._json.setString("disconnect", message);
    return this;
  }

  withReply(text: string): Response {
    this._json.setString("reply", text);
    return this;
  }

  withSuggestions(items: Array<string>): Response {
    this._json.set("suggestions", JsonValue.stringArray(items));
    return this;
  }

  withServerList(sl: ServerListResponse): Response {
    sl.applyTo(this._json);
    return this;
  }

  withMotd(motd: string): Response {
    this._json.setString("motd", motd);
    return this;
  }

  withOnline(online: i32): Response {
    this._json.setI32("online", online);
    return this;
  }

  withMax(max: i32): Response {
    this._json.setI32("max", max);
    return this;
  }

  withPlayers(lines: Array<string>): Response {
    this._json.set("players", JsonValue.stringArray(lines));
    return this;
  }

  withVersionName(name: string): Response {
    this._json.setString("version_name", name);
    return this;
  }

  withVersionProtocol(protocol: i32): Response {
    this._json.setI32("version_protocol", protocol);
    return this;
  }

  withFavicon(favicon: string): Response {
    this._json.setString("favicon", favicon);
    return this;
  }

  /** Sets the `"result"` field for an inter-plugin `call` event (added in 1.11). */
  withResult(val: JsonValue): Response {
    this._json.set("result", val);
    return this;
  }

  toJson(): JsonValue {
    return this._json;
  }
}
