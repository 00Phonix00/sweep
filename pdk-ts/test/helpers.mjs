import assert from "node:assert/strict";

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
