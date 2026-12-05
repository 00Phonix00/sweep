import { hostCall } from "./abi";
import { parseCountField, parseOk, setLastError } from "./host";
import { JsonValue } from "./json";

/** Title, subtitle, and fade/stay timings (in ticks) for `title` (added in 1.4). */
export class Title {
  private _title: string | null = null;
  private _subtitle: string | null = null;
  private _hasFadeIn: bool = false;
  private _fadeIn: i32 = 10;
  private _hasStay: bool = false;
  private _stay: i32 = 70;
  private _hasFadeOut: bool = false;
  private _fadeOut: i32 = 20;

  title(text: string): Title {
    this._title = text;
    return this;
  }

  subtitle(text: string): Title {
    this._subtitle = text;
    return this;
  }

  fadeIn(ticks: i32): Title {
    this._hasFadeIn = true;
    this._fadeIn = ticks;
    return this;
  }

  stay(ticks: i32): Title {
    this._hasStay = true;
    this._stay = ticks;
    return this;
  }

  fadeOut(ticks: i32): Title {
    this._hasFadeOut = true;
    this._fadeOut = ticks;
    return this;
  }

  times(fadeIn: i32, stay: i32, fadeOut: i32): Title {
    return this.fadeIn(fadeIn).stay(stay).fadeOut(fadeOut);
  }

  applyTo(obj: JsonValue): void {
    const t = this._title;
    if (t !== null) obj.setString("title", t);
    const st = this._subtitle;
    if (st !== null) obj.setString("subtitle", st);
    if (this._hasFadeIn) obj.setI32("fade_in", this._fadeIn);
    if (this._hasStay) obj.setI32("stay", this._stay);
    if (this._hasFadeOut) obj.setI32("fade_out", this._fadeOut);
  }
}

/** Sends a title/subtitle to `player` (name, UUID, or `"*"`). Returns players reached, or `-1` on error. */
export function title(playerName: string, t: Title): i32 {
  setLastError(null);
  const req = JsonValue.object().setString("op", "title").setString("player", playerName);
  t.applyTo(req);
  return parseCountField(hostCall(req), "updated");
}

/** Clears and resets any active title for `player` (name, UUID, or `"*"`). Returns players reached, or `-1` on error. */
export function clearTitle(playerName: string): i32 {
  setLastError(null);
  const req = JsonValue.object()
    .setString("op", "title")
    .setString("player", playerName)
    .setBool("clear", true);
  return parseCountField(hostCall(req), "updated");
}

/** Shows an action bar message above the hotbar for `player` (name, UUID, or `"*"`). */
export function actionbar(playerName: string, text: string): i32 {
  setLastError(null);
  const req = JsonValue.object()
    .setString("op", "actionbar")
    .setString("player", playerName)
    .setString("text", text);
  return parseCountField(hostCall(req), "updated");
}

/** Minecraft sound source categories accepted by `Sound` and `stopSound`. */
export enum SoundCategory {
  Master = 0,
  Music = 1,
  Record = 2,
  Weather = 3,
  Block = 4,
  Hostile = 5,
  Neutral = 6,
  Player = 7,
  Ambient = 8,
  Voice = 9,
  Ui = 10,
}

export function soundCategoryToString(category: SoundCategory): string {
  switch (category) {
    case SoundCategory.Master:
      return "master";
    case SoundCategory.Music:
      return "music";
    case SoundCategory.Record:
      return "record";
    case SoundCategory.Weather:
      return "weather";
    case SoundCategory.Block:
      return "block";
    case SoundCategory.Hostile:
      return "hostile";
    case SoundCategory.Neutral:
      return "neutral";
    case SoundCategory.Player:
      return "player";
    case SoundCategory.Ambient:
      return "ambient";
    case SoundCategory.Voice:
      return "voice";
    case SoundCategory.Ui:
    default:
      return "ui";
  }
}

/** Sound effect parameters for `sound` (added in 1.4). */
export class Sound {
  readonly sound: string;
  private _category: string | null = null;
  private _hasVolume: bool = false;
  private _volume: f64 = 1.0;
  private _hasPitch: bool = false;
  private _pitch: f64 = 1.0;

  constructor(sound: string) {
    this.sound = sound;
  }

  category(category: SoundCategory): Sound {
    this._category = soundCategoryToString(category);
    return this;
  }

  categoryName(category: string): Sound {
    this._category = category;
    return this;
  }

  volume(volume: f64): Sound {
    this._hasVolume = true;
    this._volume = volume;
    return this;
  }

  pitch(pitch: f64): Sound {
    this._hasPitch = true;
    this._pitch = pitch;
    return this;
  }

  applyTo(obj: JsonValue): void {
    obj.setString("sound", this.sound);
    const cat = this._category;
    if (cat !== null) obj.setString("category", cat);
    if (this._hasVolume) obj.setF64("volume", this._volume);
    if (this._hasPitch) obj.setF64("pitch", this._pitch);
  }
}

/** Plays a sound at `player`'s position (name, UUID, or `"*"`). Returns players reached, or `-1` on error. */
export function sound(playerName: string, s: Sound): i32 {
  setLastError(null);
  const req = JsonValue.object().setString("op", "sound").setString("player", playerName);
  s.applyTo(req);
  return parseCountField(hostCall(req), "updated");
}

/** Stops playing sounds for `player` (name, UUID, or `"*"`). Pass `null` to omit `sound` or `category`. */
export function stopSound(
  playerName: string,
  soundName: string | null = null,
  categoryName: string | null = null
): i32 {
  setLastError(null);
  const req = JsonValue.object().setString("op", "stop_sound").setString("player", playerName);
  if (soundName !== null) req.setString("sound", soundName);
  if (categoryName !== null) req.setString("category", categoryName);
  return parseCountField(hostCall(req), "updated");
}

/** Item stack displayed inside a `Menu` slot or updated via `guiSet` (added in 1.4). */
export class MenuItem {
  readonly item: string;
  private _hasCount: bool = false;
  private _count: i32 = 1;
  private _name: string | null = null;
  private _lore: Array<string> = [];
  private _glow: bool = false;
  private _head: string | null = null;
  private _headPlayer: string | null = null;

  constructor(item: string) {
    this.item = item;
  }

  static head(textures: string): MenuItem {
    return new MenuItem("player_head").withHead(textures);
  }

  static headPlayer(playerName: string): MenuItem {
    return new MenuItem("player_head").withHeadPlayer(playerName);
  }

  withHead(textures: string): MenuItem {
    this._head = textures;
    return this;
  }

  withHeadPlayer(playerName: string): MenuItem {
    this._headPlayer = playerName;
    return this;
  }

  count(count: i32): MenuItem {
    this._hasCount = true;
    this._count = count;
    return this;
  }

  name(name: string): MenuItem {
    this._name = name;
    return this;
  }

  lore(lines: Array<string>): MenuItem {
    this._lore = lines;
    return this;
  }

  loreLine(line: string): MenuItem {
    this._lore.push(line);
    return this;
  }

  glow(enabled: bool = true): MenuItem {
    this._glow = enabled;
    return this;
  }

  applyToSlot(slot: i32): JsonValue {
    const obj = JsonValue.object().setI32("slot", slot).setString("item", this.item);
    if (this._hasCount) obj.setI32("count", this._count);
    const n = this._name;
    if (n !== null) obj.setString("name", n);
    if (this._lore.length > 0) obj.set("lore", JsonValue.stringArray(this._lore));
    if (this._glow) obj.setBool("glow", true);
    const h = this._head;
    if (h !== null) obj.setString("head", h);
    const hp = this._headPlayer;
    if (hp !== null) obj.setString("head_player", hp);
    return obj;
  }
}

/** A slot change entry for `Menu` and `guiSet`. */
export class GuiSlotUpdate {
  readonly slot: i32;
  readonly item: MenuItem | null;

  private constructor(slot: i32, item: MenuItem | null) {
    this.slot = slot;
    this.item = item;
  }

  static set(slot: i32, item: MenuItem): GuiSlotUpdate {
    return new GuiSlotUpdate(slot, item);
  }

  static clear(slot: i32): GuiSlotUpdate {
    return new GuiSlotUpdate(slot, null);
  }

  toJson(): JsonValue {
    const it = this.item;
    if (it !== null) {
      return it.applyToSlot(this.slot);
    }
    return JsonValue.object().setI32("slot", this.slot).setNull("item");
  }
}

/** Chest-style GUI menu definition opened via `guiOpen` (added in 1.4). */
export class Menu {
  readonly id: string;
  readonly title: string;
  readonly rows: i32;
  private _items: Array<GuiSlotUpdate> = [];

  constructor(id: string, title: string, rows: i32) {
    this.id = id;
    this.title = title;
    this.rows = rows;
  }

  item(slot: i32, item: MenuItem): Menu {
    this._items.push(GuiSlotUpdate.set(slot, item));
    return this;
  }

  items(entries: Array<GuiSlotUpdate>): Menu {
    for (let i = 0; i < entries.length; i++) {
      this._items.push(entries[i]);
    }
    return this;
  }

  toOpenRequest(playerName: string): JsonValue {
    const arr = JsonValue.array();
    for (let i = 0; i < this._items.length; i++) {
      arr.push(this._items[i].toJson());
    }
    return JsonValue.object()
      .setString("op", "gui_open")
      .setString("player", playerName)
      .setString("id", this.id)
      .setString("title", this.title)
      .setI32("rows", this.rows)
      .set("items", arr);
  }
}

/** Opens `menu` for a single online `player` (does not accept `"*"`). */
export function guiOpen(playerName: string, menu: Menu): bool {
  setLastError(null);
  return parseOk(hostCall(menu.toOpenRequest(playerName)));
}

/** Updates slots of an already-open menu `id` for `player` in place. */
export function guiSet(playerName: string, id: string, items: Array<GuiSlotUpdate>): bool {
  setLastError(null);
  const arr = JsonValue.array();
  for (let i = 0; i < items.length; i++) {
    arr.push(items[i].toJson());
  }
  const req = JsonValue.object()
    .setString("op", "gui_set")
    .setString("player", playerName)
    .setString("id", id)
    .set("items", arr);
  return parseOk(hostCall(req));
}

/** Closes an open menu `id` owned by this plugin for `player` (emits no `gui_close` event). */
export function guiClose(playerName: string, id: string): bool {
  setLastError(null);
  const req = JsonValue.object()
    .setString("op", "gui_close")
    .setString("player", playerName)
    .setString("id", id);
  return parseOk(hostCall(req));
}
