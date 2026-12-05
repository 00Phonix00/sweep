import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import { instantiateSweepPlugin } from "./helpers.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const HELLO_WASM_PATH = path.resolve(__dirname, "../examples/hello/build/hello.wasm");

function makePlayer(overrides = {}) {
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
    ...overrides,
  };
}

test("hello.wasm imports only from module 'sweep' and exports required ABI", () => {
  const wasmBytes = fs.readFileSync(HELLO_WASM_PATH);
  const mod = new WebAssembly.Module(wasmBytes);

  const imports = WebAssembly.Module.imports(mod);
  assert.ok(imports.length > 0, "expected sweep imports");
  for (const imp of imports) {
    assert.equal(imp.module, "sweep", `unexpected import module: ${imp.module}.${imp.name}`);
    assert.ok(
      imp.name === "host_call" || imp.name === "log",
      `unexpected sweep import name: ${imp.name}`
    );
  }

  const exportNames = new Set(WebAssembly.Module.exports(mod).map((e) => e.name));
  for (const required of ["memory", "sweep_alloc", "sweep_free", "sweep_init", "sweep_event"]) {
    assert.ok(exportNames.has(required), `missing required export: ${required}`);
  }
});

test("hello.wasm sweep_init returns expected manifest", async () => {
  const wasmBytes = fs.readFileSync(HELLO_WASM_PATH);
  const plugin = await instantiateSweepPlugin(wasmBytes);

  const manifest = plugin.sweepInit();
  assert.deepEqual(manifest, {
    abi: 1,
    name: "hello",
    version: "0.1.0",
    events: ["connected", "command", "chat", "timer"],
    commands: [
      {
        name: "hello",
        description: "Greet the player and increment the visit counter",
        permission: "hello.use",
      },
    ],
  });
});

test("hello.wasm handles connected, command, chat, and timer events", async () => {
  const wasmBytes = fs.readFileSync(HELLO_WASM_PATH);
  const store = new Map();
  let allowHelloPerm = true;
  let messageOk = true;

  const plugin = await instantiateSweepPlugin(wasmBytes, (req) => {
    switch (req.op) {
      case "message":
        return { ok: messageOk };
      case "schedule":
        return { ok: true };
      case "has_permission":
        return req.permission === "hello.use" ? allowHelloPerm : false;
      case "data_get":
        return store.has(req.key) ? store.get(req.key) : null;
      case "data_set":
        if (req.value === null) store.delete(req.key);
        else store.set(req.key, req.value);
        return { ok: true };
      default:
        return { error: `unexpected op: ${req.op}` };
    }
  });

  plugin.sweepInit();

  // 1. First join: greets player and starts timer
  const joinResp = plugin.sweepEvent({
    event: "connected",
    player: makePlayer(),
    server: "lobby",
    previous: null,
  });
  assert.equal(joinResp, null);
  assert.deepEqual(plugin.hostCalls, [
    { op: "message", player: "Notch", text: "&aWelcome to the network, Notch!" },
    { op: "schedule", id: "hello_tick", every_secs: 60 },
  ]);

  // 2. Server switch (previous !== null): no greeting and timer already started
  plugin.hostCalls.length = 0;
  const switchResp = plugin.sweepEvent({
    event: "connected",
    player: makePlayer({ server: "survival" }),
    server: "survival",
    previous: "lobby",
  });
  assert.equal(switchResp, null);
  assert.deepEqual(plugin.hostCalls, []);

  // 3. Failed welcome message logs warning
  messageOk = false;
  plugin.sweepEvent({
    event: "connected",
    player: makePlayer({ name: "Alex" }),
    server: "lobby",
    previous: null,
  });
  assert.equal(plugin.logs.length, 1);
  assert.equal(plugin.logs[0].level, 2); // Warn
  assert.match(plugin.logs[0].message, /failed to greet Alex/);
  messageOk = true;

  // 4. Console /hello
  const consoleReply = plugin.sweepEvent({
    event: "command",
    player: null,
    command: "hello",
    args: [],
  });
  assert.deepEqual(consoleReply, { reply: "Only players can use /hello." });

  // 5. Player /hello denied
  allowHelloPerm = false;
  const deniedReply = plugin.sweepEvent({
    event: "command",
    player: makePlayer(),
    command: "hello",
    args: [],
  });
  assert.deepEqual(deniedReply, { reply: "&cYou do not have permission to use /hello." });

  // 6. Player /hello allowed increments counter via data_get / data_set
  allowHelloPerm = true;
  const firstHello = plugin.sweepEvent({
    event: "command",
    player: makePlayer(),
    command: "hello",
    args: [],
  });
  assert.deepEqual(firstHello, {
    reply: "&aHello, Notch! You are on lobby (count: 1).",
  });
  assert.equal(store.get("count"), 1);

  const secondHello = plugin.sweepEvent({
    event: "command",
    player: makePlayer({ server: "survival" }),
    command: "hello",
    args: [],
  });
  assert.deepEqual(secondHello, {
    reply: "&aHello, Notch! You are on survival (count: 2).",
  });
  assert.equal(store.get("count"), 2);

  // 7. Chat filtering
  const cleanChat = plugin.sweepEvent({
    event: "chat",
    player: makePlayer(),
    message: "Hello everyone!",
  });
  assert.equal(cleanChat, null);

  const bannedChat = plugin.sweepEvent({
    event: "chat",
    player: makePlayer(),
    message: "Please don't say BaDwOrD!",
  });
  assert.deepEqual(bannedChat, { cancel: "&cThat word is not allowed here." });

  // 8. Timer tick logs info
  plugin.logs.length = 0;
  const timerResp = plugin.sweepEvent({
    event: "timer",
    id: "hello_tick",
  });
  assert.equal(timerResp, null);
  assert.deepEqual(plugin.logs, [{ level: 1, message: "hello timer ticked" }]);
});

test("hello.wasm GC keeps memory bounded across repeated sweep_event calls", async () => {
  const wasmBytes = fs.readFileSync(HELLO_WASM_PATH);
  const plugin = await instantiateSweepPlugin(wasmBytes, (req) => {
    if (req.op === "has_permission") return true;
    if (req.op === "data_get") return 5;
    return { ok: true };
  });

  plugin.sweepInit();
  const initialMem = plugin.exports.memory.buffer.byteLength;

  for (let i = 0; i < 1000; i++) {
    const resp = plugin.sweepEvent({
      event: "chat",
      player: makePlayer(),
      message: `message number ${i} with some extra text to allocate`,
    });
    assert.equal(resp, null);
  }

  const finalMem = plugin.exports.memory.buffer.byteLength;
  assert.equal(
    finalMem,
    initialMem,
    `memory grew from ${initialMem} to ${finalMem} bytes across 1000 events`
  );
});
