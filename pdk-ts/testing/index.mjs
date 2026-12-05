import assert from "node:assert/strict";
import fs from "node:fs";

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder("utf-8", { fatal: true });

export function packPtr(ptr, len) {
  if (ptr === 0 && len === 0) return 0n;
  return (BigInt(ptr >>> 0) << 32n) | BigInt(len >>> 0);
}

export function unpackPtr(packed) {
  if (packed === 0n) return null;
  const ptr = Number((packed >> 32n) & 0xffff_ffffn);
  const len = Number(packed & 0xffff_ffffn);
  return { ptr, len };
}

/**
 * Builds a Player fixture with sensible defaults for unit tests.
 */
export function makePlayer(overrides = {}) {
  return {
    uuid: "069a79f4-44e9-4726-a5be-fca90e38aaf5",
    name: "Notch",
    ip: "203.0.113.7",
    server: "lobby",
    protocol: 774,
    ping: 23,
    group: "default",
    prefix: null,
    suffix: null,
    weight: 0,
    bedrock: null,
    ...overrides,
  };
}

/**
 * Builds a ServerInfo fixture with sensible defaults for unit tests.
 */
export function makeServer(overrides = {}) {
  return {
    name: "lobby",
    address: "127.0.0.1:25565",
    online: true,
    players: 0,
    limbo: false,
    ...overrides,
  };
}

/**
 * Creates a stateful in-memory mock host handler suitable for passing to
 * `instantiateSweepPlugin(wasmBytes, mock.handle)`.
 */
export function createMockHost(options = {}) {
  const players = (options.players ?? []).map((p) => ({ ...p }));
  const servers = (options.servers ?? []).map((s) => ({ ...s }));
  const permissions = new Set(
    (options.permissions ?? []).map(([player, perm]) => `${player.toLowerCase()}:${perm}`)
  );
  const userGroups = new Set();
  const data = new Map(Object.entries(options.data ?? {}));
  const config = options.config ?? {};
  const proxyInfo = options.proxyInfo ?? null;
  const timeMs = options.timeMs ?? 1700000000000;
  const onHostCall = options.onHostCall ?? null;
  let nextHttpId = 0;

  function findPlayer(nameOrUuid) {
    const lower = String(nameOrUuid).toLowerCase();
    return players.find(
      (p) => p.name.toLowerCase() === lower || p.uuid.toLowerCase() === lower
    );
  }

  function hasPermission(nameOrUuid, perm) {
    const lower = String(nameOrUuid).toLowerCase();
    if (permissions.has(`${lower}:${perm}`) || permissions.has(`${lower}:*`)) {
      return true;
    }
    const p = findPlayer(nameOrUuid);
    if (!p) return false;
    const n = p.name.toLowerCase();
    const u = p.uuid.toLowerCase();
    return (
      permissions.has(`${n}:${perm}`) ||
      permissions.has(`${n}:*`) ||
      permissions.has(`${u}:${perm}`) ||
      permissions.has(`${u}:*`)
    );
  }

  function playerOnlineOrUnseeded(nameOrUuid) {
    return players.length === 0 || Boolean(findPlayer(nameOrUuid));
  }

  function handle(req) {
    if (onHostCall) {
      const custom = onHostCall(req);
      if (custom !== undefined) {
        return custom;
      }
    }

    switch (req.op) {
      case "players":
        return players;
      case "player":
        return findPlayer(req.name) ?? null;
      case "servers":
        return servers;
      case "message":
        if (req.player === "*") {
          const sent = players.filter((p) => {
            if (req.server && p.server !== req.server) return false;
            if (req.permission && !hasPermission(p.name, req.permission)) return false;
            return true;
          }).length;
          return { ok: true, sent };
        }
        return { ok: playerOnlineOrUnseeded(req.player) };
      case "send": {
        const p = findPlayer(req.player);
        if (p) {
          p.server = req.server;
          return { ok: true };
        }
        return { ok: players.length === 0 };
      }
      case "kick":
      case "transfer":
      case "plugin_message":
        return { ok: playerOnlineOrUnseeded(req.player) };
      case "has_permission":
        return hasPermission(req.player, req.permission);
      case "data_get":
        return data.has(req.key) ? data.get(req.key) : null;
      case "data_set":
        if (req.value === null) data.delete(req.key);
        else data.set(req.key, req.value);
        return { ok: true };
      case "data_keys": {
        const prefix = typeof req.prefix === "string" ? req.prefix : null;
        return Array.from(data.keys())
          .filter((k) => prefix === null || k.startsWith(prefix))
          .sort();
      }
      case "perm_user_set": {
        const key = `${String(req.player).toLowerCase()}:${req.permission}`;
        if (req.value === false) permissions.delete(key);
        else permissions.add(key);
        return { ok: true };
      }
      case "perm_user_unset": {
        const key = `${String(req.player).toLowerCase()}:${req.permission}`;
        const removed = permissions.delete(key);
        return { ok: true, removed };
      }
      case "perm_user_group_add": {
        userGroups.add(`${String(req.player).toLowerCase()}:${req.group}`);
        return { ok: true };
      }
      case "perm_user_group_remove": {
        const removed = userGroups.delete(`${String(req.player).toLowerCase()}:${req.group}`);
        return { ok: true, removed };
      }
      case "proxy":
        return (
          proxyInfo ?? {
            online: players.length,
            max: 100,
            version: "0.0.0-mock",
          }
        );
      case "time":
        return { unix_ms: timeMs };
      case "config":
        return config;
      case "http":
        nextHttpId += 1;
        return { id: nextHttpId };
      case "console":
        return { queued: true };
      case "tab":
      case "bossbar":
      case "sidebar":
      case "nametag":
      case "title":
      case "actionbar":
      case "sound":
      case "stop_sound":
        return {
          ok: true,
          updated:
            req.player === "*"
              ? players.length
              : req.player
              ? playerOnlineOrUnseeded(req.player)
                ? 1
                : 0
              : Array.isArray(req.updates)
              ? req.updates.length
              : 1,
        };
      case "npc_list":
        return [];
      case "player_position":
        return null;
      default:
        return { ok: true };
    }
  }

  return {
    players,
    servers,
    permissions,
    data,
    handle,
  };
}

/**
 * Instantiates a compiled Sweep plugin `.wasm` buffer with fake `sweep` imports
 * (`host_call` and `log`) matching `docs/plugins.md`.
 */
export async function instantiateSweepPlugin(wasmBytes, onHostCall) {
  const module = new WebAssembly.Module(wasmBytes);
  const logs = [];
  const hostCalls = [];
  let instance = null;

  function readGuestUtf8(ptr, len) {
    const memory = instance.exports.memory;
    const view = new Uint8Array(memory.buffer, ptr >>> 0, len >>> 0);
    return textDecoder.decode(view);
  }

  function writeGuestUtf8(str) {
    const bytes = textEncoder.encode(str);
    const ptr = instance.exports.sweep_alloc(bytes.length);
    if (bytes.length > 0) {
      const memory = instance.exports.memory;
      new Uint8Array(memory.buffer, ptr >>> 0, bytes.length).set(bytes);
    }
    return packPtr(ptr, bytes.length);
  }

  function freeGuestBuffer(ptr, len) {
    if (typeof instance.exports.sweep_free === "function") {
      instance.exports.sweep_free(ptr, len);
    }
  }

  const imports = {
    sweep: {
      log(level, ptr, len) {
        const message = len > 0 ? readGuestUtf8(ptr, len) : "";
        logs.push({ level, message });
      },
      host_call(ptr, len) {
        const reqStr = len > 0 ? readGuestUtf8(ptr, len) : "";
        const req = JSON.parse(reqStr);
        hostCalls.push(req);
        const res = onHostCall ? onHostCall(req) : null;
        if (res === null || res === undefined) {
          return 0n;
        }
        const json = typeof res === "string" ? res : JSON.stringify(res);
        return writeGuestUtf8(json);
      },
    },
  };

  instance = await WebAssembly.instantiate(module, imports);

  return {
    module,
    instance,
    exports: instance.exports,
    logs,
    hostCalls,
    readGuestUtf8,
    writeGuestUtf8,
    sweepInit() {
      const packed = instance.exports.sweep_init();
      const unpacked = unpackPtr(packed);
      assert.ok(unpacked !== null, "sweep_init must return non-zero packed pointer");
      const raw = readGuestUtf8(unpacked.ptr, unpacked.len);
      freeGuestBuffer(unpacked.ptr, unpacked.len);
      return JSON.parse(raw);
    },
    sweepEvent(eventObj) {
      const json = typeof eventObj === "string" ? eventObj : JSON.stringify(eventObj);
      const packedIn = writeGuestUtf8(json);
      const inPtrLen = unpackPtr(packedIn);
      let packedOut;
      try {
        packedOut = instance.exports.sweep_event(inPtrLen.ptr, inPtrLen.len);
      } finally {
        freeGuestBuffer(inPtrLen.ptr, inPtrLen.len);
      }
      const outPtrLen = unpackPtr(packedOut);
      if (outPtrLen === null) {
        return null;
      }
      const raw = readGuestUtf8(outPtrLen.ptr, outPtrLen.len);
      freeGuestBuffer(outPtrLen.ptr, outPtrLen.len);
      return JSON.parse(raw);
    },
  };
}

/**
 * Reads a compiled `.wasm` plugin from `wasmPath` and instantiates it with fake `sweep` imports.
 */
export async function loadSweepPlugin(wasmPath, onHostCall) {
  const wasmBytes = fs.readFileSync(wasmPath);
  return instantiateSweepPlugin(wasmBytes, onHostCall);
}
