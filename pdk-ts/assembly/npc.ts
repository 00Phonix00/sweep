import { hostCall } from "./abi";
import { checkHostError, parseOk, setLastError } from "./host";
import { JsonValue } from "./json";

/** Signed Mojang skin texture property (`value` + `signature`). */
export class NpcSkin {
  readonly value: string;
  readonly signature: string;

  constructor(value: string, signature: string) {
    this.value = value;
    this.signature = signature;
  }

  toJson(): JsonValue {
    return JsonValue.object()
      .setString("value", this.value)
      .setString("signature", this.signature);
  }

  static fromJson(val: JsonValue): NpcSkin | null {
    if (!val.isObject()) return null;
    const v = val.getString("value");
    const s = val.getString("signature");
    if (v === null || s === null) return null;
    return new NpcSkin(v, s);
  }
}

/** Definition of a proxy-side NPC passed to `npcCreate` and returned by `npcList` (added in 1.6). */
export class Npc {
  readonly id: string;
  readonly server: string;
  private _world: string | null = null;
  private _x: f64 = 0.0;
  private _y: f64 = 0.0;
  private _z: f64 = 0.0;
  private _yaw: f64 = 0.0;
  private _pitch: f64 = 0.0;
  private _skin: NpcSkin | null = null;
  private _skinPlayer: string | null = null;
  private _hologram: Array<string> = [];
  private _hasLookAtPlayers: bool = false;
  private _lookAtPlayers: bool = true;

  constructor(id: string, server: string) {
    this.id = id;
    this.server = server;
  }

  get worldName(): string | null {
    return this._world;
  }

  get x(): f64 {
    return this._x;
  }

  get y(): f64 {
    return this._y;
  }

  get z(): f64 {
    return this._z;
  }

  get yaw(): f64 {
    return this._yaw;
  }

  get pitch(): f64 {
    return this._pitch;
  }

  get skinValue(): NpcSkin | null {
    return this._skin;
  }

  get skinPlayerName(): string | null {
    return this._skinPlayer;
  }

  get hologramLines(): Array<string> {
    return this._hologram;
  }

  get lookAtPlayersEnabled(): bool {
    return this._lookAtPlayers;
  }

  position(x: f64, y: f64, z: f64): Npc {
    this._x = x;
    this._y = y;
    this._z = z;
    return this;
  }

  rotation(yaw: f64, pitch: f64): Npc {
    this._yaw = yaw;
    this._pitch = pitch;
    return this;
  }

  world(world: string): Npc {
    this._world = world;
    return this;
  }

  skin(value: string, signature: string): Npc {
    this._skin = new NpcSkin(value, signature);
    this._skinPlayer = null;
    return this;
  }

  skinPlayer(name: string): Npc {
    this._skinPlayer = name;
    this._skin = null;
    return this;
  }

  hologram(lines: Array<string>): Npc {
    this._hologram = lines;
    return this;
  }

  lookAtPlayers(enabled: bool): Npc {
    this._hasLookAtPlayers = true;
    this._lookAtPlayers = enabled;
    return this;
  }

  toCreateRequest(): JsonValue {
    const obj = JsonValue.object()
      .setString("op", "npc_create")
      .setString("id", this.id)
      .setString("server", this.server);
    const w = this._world;
    if (w !== null) obj.setString("world", w);
    obj
      .setF64("x", this._x)
      .setF64("y", this._y)
      .setF64("z", this._z)
      .setF64("yaw", this._yaw)
      .setF64("pitch", this._pitch);
    const sk = this._skin;
    if (sk !== null) obj.set("skin", sk.toJson());
    const sp = this._skinPlayer;
    if (sp !== null) obj.setString("skin_player", sp);
    if (this._hologram.length > 0) obj.set("hologram", JsonValue.stringArray(this._hologram));
    if (this._hasLookAtPlayers) obj.setBool("look_at_players", this._lookAtPlayers);
    return obj;
  }

  static fromJson(val: JsonValue): Npc | null {
    if (!val.isObject()) return null;
    const npc = new Npc(val.getStringOr("id", ""), val.getStringOr("server", ""));
    const w = val.getString("world");
    if (w !== null) npc._world = w;
    npc._x = val.getF64("x", 0.0);
    npc._y = val.getF64("y", 0.0);
    npc._z = val.getF64("z", 0.0);
    npc._yaw = val.getF64("yaw", 0.0);
    npc._pitch = val.getF64("pitch", 0.0);
    const sk = val.getObject("skin");
    if (sk !== null) npc._skin = NpcSkin.fromJson(sk);
    const sp = val.getString("skin_player");
    if (sp !== null) npc._skinPlayer = sp;
    const holo = val.get("hologram");
    if (holo !== null && holo.isArray()) npc._hologram = holo.asStringArray();
    const look = val.get("look_at_players");
    if (look !== null && look.isBool()) {
      npc._hasLookAtPlayers = true;
      npc._lookAtPlayers = look.asBool(true);
    }
    return npc;
  }
}

/** Partial update for an existing NPC passed to `npcUpdate` (added in 1.6). */
export class NpcUpdate {
  readonly id: string;
  private _hasPos: bool = false;
  private _x: f64 = 0.0;
  private _y: f64 = 0.0;
  private _z: f64 = 0.0;
  private _hasRot: bool = false;
  private _yaw: f64 = 0.0;
  private _pitch: f64 = 0.0;
  private _skin: NpcSkin | null = null;
  private _skinPlayer: string | null = null;
  private _hasHologram: bool = false;
  private _hologram: Array<string> = [];
  private _hasLookAtPlayers: bool = false;
  private _lookAtPlayers: bool = true;

  constructor(id: string) {
    this.id = id;
  }

  position(x: f64, y: f64, z: f64): NpcUpdate {
    this._hasPos = true;
    this._x = x;
    this._y = y;
    this._z = z;
    return this;
  }

  rotation(yaw: f64, pitch: f64): NpcUpdate {
    this._hasRot = true;
    this._yaw = yaw;
    this._pitch = pitch;
    return this;
  }

  skin(value: string, signature: string): NpcUpdate {
    this._skin = new NpcSkin(value, signature);
    this._skinPlayer = null;
    return this;
  }

  skinPlayer(name: string): NpcUpdate {
    this._skinPlayer = name;
    this._skin = null;
    return this;
  }

  hologram(lines: Array<string>): NpcUpdate {
    this._hasHologram = true;
    this._hologram = lines;
    return this;
  }

  lookAtPlayers(enabled: bool): NpcUpdate {
    this._hasLookAtPlayers = true;
    this._lookAtPlayers = enabled;
    return this;
  }

  toUpdateRequest(): JsonValue {
    const obj = JsonValue.object().setString("op", "npc_update").setString("id", this.id);
    if (this._hasPos) {
      obj.setF64("x", this._x).setF64("y", this._y).setF64("z", this._z);
    }
    if (this._hasRot) {
      obj.setF64("yaw", this._yaw).setF64("pitch", this._pitch);
    }
    const sk = this._skin;
    if (sk !== null) obj.set("skin", sk.toJson());
    const sp = this._skinPlayer;
    if (sp !== null) obj.setString("skin_player", sp);
    if (this._hasHologram) obj.set("hologram", JsonValue.stringArray(this._hologram));
    if (this._hasLookAtPlayers) obj.setBool("look_at_players", this._lookAtPlayers);
    return obj;
  }
}

/** A player's last known server, world, coordinates, and look angles from `playerPosition`. */
export class Position {
  server: string = "";
  world: string | null = null;
  x: f64 = 0.0;
  y: f64 = 0.0;
  z: f64 = 0.0;
  yaw: f64 = 0.0;
  pitch: f64 = 0.0;

  static fromJson(val: JsonValue): Position | null {
    if (!val.isObject()) return null;
    const pos = new Position();
    pos.server = val.getStringOr("server", "");
    pos.world = val.getString("world");
    pos.x = val.getF64("x", 0.0);
    pos.y = val.getF64("y", 0.0);
    pos.z = val.getF64("z", 0.0);
    pos.yaw = val.getF64("yaw", 0.0);
    pos.pitch = val.getF64("pitch", 0.0);
    return pos;
  }
}

/** Creates (or replaces) a proxy-side NPC owned by this plugin (added in 1.6). */
export function npcCreate(npc: Npc): bool {
  setLastError(null);
  return parseOk(hostCall(npc.toCreateRequest()));
}

/** Updates fields of an existing NPC owned by this plugin (added in 1.6). */
export function npcUpdate(update: NpcUpdate): bool {
  setLastError(null);
  return parseOk(hostCall(update.toUpdateRequest()));
}

/** Removes an NPC owned by this plugin (added in 1.6). */
export function npcRemove(id: string): bool {
  setLastError(null);
  const req = JsonValue.object().setString("op", "npc_remove").setString("id", id);
  return parseOk(hostCall(req));
}

/** Lists all NPCs currently owned by this plugin (added in 1.6). */
export function npcList(): Array<Npc> {
  setLastError(null);
  const val = hostCall(JsonValue.object().setString("op", "npc_list"));
  if (checkHostError(val)) return [];
  if (!val.isArray()) {
    setLastError("unexpected host response (expected NPC array)");
    return [];
  }
  const arr = val.asArray();
  const out = new Array<Npc>();
  for (let i = 0; i < arr.length; i++) {
    const npc = Npc.fromJson(arr[i]);
    if (npc !== null) out.push(npc);
  }
  return out;
}

/** Queries the last known position of `player` (name or UUID, added in 1.6). */
export function playerPosition(playerName: string): Position | null {
  setLastError(null);
  const val = hostCall(
    JsonValue.object().setString("op", "player_position").setString("player", playerName)
  );
  if (val.isNull()) return null;
  if (checkHostError(val)) return null;
  return Position.fromJson(val);
}
