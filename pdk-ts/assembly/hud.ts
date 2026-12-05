import { hostCall } from "./abi";
import { parseCountField, parseOk, setLastError } from "./host";
import { JsonValue } from "./json";

/** Stateless frame animation definition for `HudSettings` (added in 1.2). */
export class Animation {
  readonly intervalMs: i64;
  readonly frames: Array<string>;

  constructor(intervalMs: i64, frames: Array<string>) {
    this.intervalMs = intervalMs;
    this.frames = frames;
  }

  toJson(): JsonValue {
    return JsonValue.object()
      .setI64("interval_ms", this.intervalMs)
      .set("frames", JsonValue.stringArray(this.frames));
  }
}

/** Global HUD rendering settings (`hud_settings` op, added in 1.2). */
export class HudSettings {
  private _hasRefreshMs: bool = false;
  private _refreshMs: i64 = 0;
  private _hasUtcOffset: bool = false;
  private _utcOffsetMinutes: i32 = 0;
  private _timeFormat: string | null = null;
  private _dateFormat: string | null = null;
  private _animations: Map<string, Animation> = new Map<string, Animation>();

  refreshMs(refreshMs: i64): HudSettings {
    this._hasRefreshMs = true;
    this._refreshMs = refreshMs;
    return this;
  }

  utcOffsetMinutes(minutes: i32): HudSettings {
    this._hasUtcOffset = true;
    this._utcOffsetMinutes = minutes;
    return this;
  }

  timeFormat(format: string): HudSettings {
    this._timeFormat = format;
    return this;
  }

  dateFormat(format: string): HudSettings {
    this._dateFormat = format;
    return this;
  }

  animation(name: string, anim: Animation): HudSettings {
    this._animations.set(name, anim);
    return this;
  }

  toJson(): JsonValue {
    const obj = JsonValue.object().setString("op", "hud_settings");
    if (this._hasRefreshMs) obj.setI64("refresh_ms", this._refreshMs);
    if (this._hasUtcOffset) obj.setI32("utc_offset_minutes", this._utcOffsetMinutes);
    const tf = this._timeFormat;
    if (tf !== null) obj.setString("time_format", tf);
    const df = this._dateFormat;
    if (df !== null) obj.setString("date_format", df);
    if (this._animations.size > 0) {
      const anims = JsonValue.object();
      const keys = this._animations.keys();
      for (let i = 0; i < keys.length; i++) {
        const k = keys[i];
        anims.set(k, this._animations.get(k).toJson());
      }
      obj.set("animations", anims);
    }
    return obj;
  }
}

/** Configures Sweep's native template renderer (added in 1.2). */
export function hudSettings(settings: HudSettings): bool {
  setLastError(null);
  return parseOk(hostCall(settings.toJson()));
}

/** One entry of the `tab` operation (added in 1.2). */
export class TabUpdate {
  readonly player: string;
  private _hasHeader: bool = false;
  private _header: string | null = null;
  private _hasFooter: bool = false;
  private _footer: string | null = null;
  private _hasDisplay: bool = false;
  private _display: string | null = null;
  private _hasOrder: bool = false;
  private _orderClear: bool = false;
  private _orderNum: i32 = 0;
  private _orderTemplate: string | null = null;
  private _reset: bool = false;

  constructor(player: string) {
    this.player = player;
  }

  header(text: string): TabUpdate {
    this._hasHeader = true;
    this._header = text;
    return this;
  }

  clearHeader(): TabUpdate {
    this._hasHeader = true;
    this._header = null;
    return this;
  }

  footer(text: string): TabUpdate {
    this._hasFooter = true;
    this._footer = text;
    return this;
  }

  clearFooter(): TabUpdate {
    this._hasFooter = true;
    this._footer = null;
    return this;
  }

  display(text: string): TabUpdate {
    this._hasDisplay = true;
    this._display = text;
    return this;
  }

  clearDisplay(): TabUpdate {
    this._hasDisplay = true;
    this._display = null;
    return this;
  }

  order(order: i32): TabUpdate {
    this._hasOrder = true;
    this._orderClear = false;
    this._orderNum = order;
    this._orderTemplate = null;
    return this;
  }

  orderTemplate(template: string): TabUpdate {
    this._hasOrder = true;
    this._orderClear = false;
    this._orderTemplate = template;
    return this;
  }

  clearOrder(): TabUpdate {
    this._hasOrder = true;
    this._orderClear = true;
    this._orderTemplate = null;
    return this;
  }

  reset(enabled: bool = true): TabUpdate {
    this._reset = enabled;
    return this;
  }

  toJson(): JsonValue {
    const obj = JsonValue.object().setString("player", this.player);
    if (this._hasHeader) {
      const h = this._header;
      if (h !== null) obj.setString("header", h);
      else obj.setNull("header");
    }
    if (this._hasFooter) {
      const f = this._footer;
      if (f !== null) obj.setString("footer", f);
      else obj.setNull("footer");
    }
    if (this._hasDisplay) {
      const d = this._display;
      if (d !== null) obj.setString("display", d);
      else obj.setNull("display");
    }
    if (this._hasOrder) {
      if (this._orderClear) {
        obj.setNull("order");
      } else {
        const ot = this._orderTemplate;
        if (ot !== null) obj.setString("order", ot);
        else obj.setI32("order", this._orderNum);
      }
    }
    if (this._reset) {
      obj.setBool("reset", true);
    }
    return obj;
  }
}

/** Sends `tab` updates. Returns how many applied to an online player, or `-1` on error. */
export function tab(updates: Array<TabUpdate>): i32 {
  setLastError(null);
  const arr = JsonValue.array();
  for (let i = 0; i < updates.length; i++) {
    arr.push(updates[i].toJson());
  }
  const req = JsonValue.object().setString("op", "tab").set("updates", arr);
  return parseCountField(hostCall(req), "updated");
}

/** Sets the shared tab list groups (`null` turns it off). `[["*"]]` = every server. */
export function tabGlobal(groups: Array<Array<string>> | null): bool {
  setLastError(null);
  const req = JsonValue.object().setString("op", "tab_global");
  if (groups === null) {
    req.setNull("groups");
  } else {
    const outer = JsonValue.array();
    for (let i = 0; i < groups.length; i++) {
      outer.push(JsonValue.stringArray(groups[i]));
    }
    req.set("groups", outer);
  }
  return parseOk(hostCall(req));
}

export enum BarColor {
  Pink = 0,
  Blue = 1,
  Red = 2,
  Green = 3,
  Yellow = 4,
  Purple = 5,
  White = 6,
}

export function barColorToString(color: BarColor): string {
  switch (color) {
    case BarColor.Pink:
      return "pink";
    case BarColor.Blue:
      return "blue";
    case BarColor.Red:
      return "red";
    case BarColor.Green:
      return "green";
    case BarColor.Yellow:
      return "yellow";
    case BarColor.Purple:
      return "purple";
    case BarColor.White:
    default:
      return "white";
  }
}

export enum BarStyle {
  Progress = 0,
  Notched6 = 1,
  Notched10 = 2,
  Notched12 = 3,
  Notched20 = 4,
}

export function barStyleToString(style: BarStyle): string {
  switch (style) {
    case BarStyle.Progress:
      return "progress";
    case BarStyle.Notched6:
      return "notched_6";
    case BarStyle.Notched10:
      return "notched_10";
    case BarStyle.Notched12:
      return "notched_12";
    case BarStyle.Notched20:
    default:
      return "notched_20";
  }
}

/** One entry of the `bossbar` operation (added in 1.2). */
export class BossBarUpdate {
  readonly player: string;
  readonly id: string;
  private _text: string | null = null;
  private _hasProgress: bool = false;
  private _progress: f64 = 1.0;
  private _hasColor: bool = false;
  private _color: BarColor = BarColor.Purple;
  private _hasStyle: bool = false;
  private _style: BarStyle = BarStyle.Progress;
  private _remove: bool = false;
  private _reset: bool = false;

  constructor(player: string, id: string) {
    this.player = player;
    this.id = id;
  }

  static show(player: string, id: string, text: string): BossBarUpdate {
    return new BossBarUpdate(player, id).text(text);
  }

  static update(player: string, id: string): BossBarUpdate {
    return new BossBarUpdate(player, id);
  }

  static remove(player: string, id: string): BossBarUpdate {
    const b = new BossBarUpdate(player, id);
    b._remove = true;
    return b;
  }

  text(text: string): BossBarUpdate {
    this._text = text;
    return this;
  }

  progress(progress: f64): BossBarUpdate {
    this._hasProgress = true;
    this._progress = progress;
    return this;
  }

  color(color: BarColor): BossBarUpdate {
    this._hasColor = true;
    this._color = color;
    return this;
  }

  style(style: BarStyle): BossBarUpdate {
    this._hasStyle = true;
    this._style = style;
    return this;
  }

  reset(enabled: bool = true): BossBarUpdate {
    this._reset = enabled;
    return this;
  }

  toJson(): JsonValue {
    const obj = JsonValue.object()
      .setString("player", this.player)
      .setString("id", this.id);
    const t = this._text;
    if (t !== null) obj.setString("text", t);
    if (this._hasProgress) obj.setF64("progress", this._progress);
    if (this._hasColor) obj.setString("color", barColorToString(this._color));
    if (this._hasStyle) obj.setString("style", barStyleToString(this._style));
    if (this._remove) obj.setBool("remove", true);
    if (this._reset) obj.setBool("reset", true);
    return obj;
  }
}

/** Sends `bossbar` updates. Returns how many applied to an online player, or `-1` on error. */
export function bossbar(updates: Array<BossBarUpdate>): i32 {
  setLastError(null);
  const arr = JsonValue.array();
  for (let i = 0; i < updates.length; i++) {
    arr.push(updates[i].toJson());
  }
  const req = JsonValue.object().setString("op", "bossbar").set("updates", arr);
  return parseCountField(hostCall(req), "updated");
}

/** One entry of the `sidebar` operation (added in 1.2). */
export class SidebarUpdate {
  readonly player: string;
  private _hasTitle: bool = false;
  private _title: string | null = null;
  private _lines: Array<string> = [];
  private _reset: bool = false;

  constructor(player: string) {
    this.player = player;
  }

  static show(player: string, title: string, lines: Array<string>): SidebarUpdate {
    return new SidebarUpdate(player).title(title).lines(lines);
  }

  static remove(player: string): SidebarUpdate {
    return new SidebarUpdate(player).clearTitle();
  }

  title(title: string): SidebarUpdate {
    this._hasTitle = true;
    this._title = title;
    return this;
  }

  clearTitle(): SidebarUpdate {
    this._hasTitle = true;
    this._title = null;
    return this;
  }

  lines(lines: Array<string>): SidebarUpdate {
    this._lines = lines;
    return this;
  }

  reset(enabled: bool = true): SidebarUpdate {
    this._reset = enabled;
    return this;
  }

  toJson(): JsonValue {
    const obj = JsonValue.object().setString("player", this.player);
    if (this._hasTitle) {
      const t = this._title;
      if (t !== null) obj.setString("title", t);
      else obj.setNull("title");
    }
    if (this._lines.length > 0) {
      obj.set("lines", JsonValue.stringArray(this._lines));
    }
    if (this._reset) {
      obj.setBool("reset", true);
    }
    return obj;
  }
}

/** Sends `sidebar` updates. Returns how many applied to an online player, or `-1` on error. */
export function sidebar(updates: Array<SidebarUpdate>): i32 {
  setLastError(null);
  const arr = JsonValue.array();
  for (let i = 0; i < updates.length; i++) {
    arr.push(updates[i].toJson());
  }
  const req = JsonValue.object().setString("op", "sidebar").set("updates", arr);
  return parseCountField(hostCall(req), "updated");
}

/** Minecraft team colors accepted by `NameTagUpdate.color` (added in 1.5). */
export enum NameTagColor {
  Black = 0,
  DarkBlue = 1,
  DarkGreen = 2,
  DarkAqua = 3,
  DarkRed = 4,
  DarkPurple = 5,
  Gold = 6,
  Gray = 7,
  DarkGray = 8,
  Blue = 9,
  Green = 10,
  Aqua = 11,
  Red = 12,
  LightPurple = 13,
  Yellow = 14,
  White = 15,
}

export function nameTagColorToString(color: NameTagColor): string {
  switch (color) {
    case NameTagColor.Black:
      return "black";
    case NameTagColor.DarkBlue:
      return "dark_blue";
    case NameTagColor.DarkGreen:
      return "dark_green";
    case NameTagColor.DarkAqua:
      return "dark_aqua";
    case NameTagColor.DarkRed:
      return "dark_red";
    case NameTagColor.DarkPurple:
      return "dark_purple";
    case NameTagColor.Gold:
      return "gold";
    case NameTagColor.Gray:
      return "gray";
    case NameTagColor.DarkGray:
      return "dark_gray";
    case NameTagColor.Blue:
      return "blue";
    case NameTagColor.Green:
      return "green";
    case NameTagColor.Aqua:
      return "aqua";
    case NameTagColor.Red:
      return "red";
    case NameTagColor.LightPurple:
      return "light_purple";
    case NameTagColor.Yellow:
      return "yellow";
    case NameTagColor.White:
    default:
      return "white";
  }
}

/** One entry of the `nametag` operation (added in 1.5). */
export class NameTagUpdate {
  readonly player: string;
  private _hasPrefix: bool = false;
  private _prefix: string | null = null;
  private _hasSuffix: bool = false;
  private _suffix: string | null = null;
  private _hasColor: bool = false;
  private _color: string | null = null;
  private _hasVisible: bool = false;
  private _visibleClear: bool = false;
  private _visible: bool = true;
  private _reset: bool = false;

  constructor(player: string) {
    this.player = player;
  }

  prefix(text: string): NameTagUpdate {
    this._hasPrefix = true;
    this._prefix = text;
    return this;
  }

  clearPrefix(): NameTagUpdate {
    this._hasPrefix = true;
    this._prefix = null;
    return this;
  }

  suffix(text: string): NameTagUpdate {
    this._hasSuffix = true;
    this._suffix = text;
    return this;
  }

  clearSuffix(): NameTagUpdate {
    this._hasSuffix = true;
    this._suffix = null;
    return this;
  }

  color(color: NameTagColor): NameTagUpdate {
    this._hasColor = true;
    this._color = nameTagColorToString(color);
    return this;
  }

  colorName(color: string): NameTagUpdate {
    this._hasColor = true;
    this._color = color;
    return this;
  }

  clearColor(): NameTagUpdate {
    this._hasColor = true;
    this._color = null;
    return this;
  }

  visible(visible: bool): NameTagUpdate {
    this._hasVisible = true;
    this._visibleClear = false;
    this._visible = visible;
    return this;
  }

  clearVisible(): NameTagUpdate {
    this._hasVisible = true;
    this._visibleClear = true;
    return this;
  }

  reset(enabled: bool = true): NameTagUpdate {
    this._reset = enabled;
    return this;
  }

  toJson(): JsonValue {
    const obj = JsonValue.object().setString("player", this.player);
    if (this._hasPrefix) {
      const p = this._prefix;
      if (p !== null) obj.setString("prefix", p);
      else obj.setNull("prefix");
    }
    if (this._hasSuffix) {
      const s = this._suffix;
      if (s !== null) obj.setString("suffix", s);
      else obj.setNull("suffix");
    }
    if (this._hasColor) {
      const c = this._color;
      if (c !== null) obj.setString("color", c);
      else obj.setNull("color");
    }
    if (this._hasVisible) {
      if (this._visibleClear) obj.setNull("visible");
      else obj.setBool("visible", this._visible);
    }
    if (this._reset) obj.setBool("reset", true);
    return obj;
  }
}

/** Sends `nametag` updates. Returns how many applied to an online player, or `-1` on error. */
export function nametag(updates: Array<NameTagUpdate>): i32 {
  setLastError(null);
  const arr = JsonValue.array();
  for (let i = 0; i < updates.length; i++) {
    arr.push(updates[i].toJson());
  }
  const req = JsonValue.object().setString("op", "nametag").set("updates", arr);
  return parseCountField(hostCall(req), "updated");
}
