import assert from "node:assert/strict";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  createMockHost,
  loadSweepPlugin,
  makePlayer,
  makeServer,
} from "@sweep/pdk/testing";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const HUB_WASM_PATH = path.resolve(__dirname, "../examples/hub/build/hub.wasm");

test("hub.wasm loads config on enable, transfers players on /hub, and routes kicks", async () => {
  const mock = createMockHost({
    players: [makePlayer({ name: "Notch", server: "survival" })],
    servers: [
      makeServer({ name: "hub", online: true }),
      makeServer({ name: "survival", online: true }),
    ],
    config: {
      lobby: "hub",
      sending: "&aWarping to %server%!",
    },
  });

  const plugin = await loadSweepPlugin(HUB_WASM_PATH, mock.handle);
  const manifest = plugin.sweepInit();
  assert.equal(manifest.name, "hub");
  assert.deepEqual(manifest.events, ["enable", "command", "kicked"]);

  // Enable loads config and logs startup message.
  plugin.sweepEvent({ event: "enable", reason: "startup" });
  assert.equal(plugin.logs.length, 1);
  assert.match(plugin.logs[0].message, /hub enabled \(lobby=hub\)/);

  // Reload logs reload message.
  plugin.sweepEvent({ event: "enable", reason: "reload" });
  assert.match(plugin.logs[1].message, /hub config reloaded \(lobby=hub\)/);

  // Console cannot use /hub.
  assert.deepEqual(
    plugin.sweepEvent({ event: "command", player: null, command: "hub", args: [] }),
    { reply: "Only players can use /hub." }
  );

  // Player on survival is sent to hub.
  assert.deepEqual(
    plugin.sweepEvent({
      event: "command",
      player: makePlayer({ name: "Notch", server: "survival" }),
      command: "hub",
      args: [],
    }),
    { reply: "&aWarping to hub!" }
  );
  assert.equal(mock.players[0].server, "hub");

  // Player already on hub gets already_there message.
  assert.deepEqual(
    plugin.sweepEvent({
      event: "command",
      player: makePlayer({ name: "Notch", server: "hub" }),
      command: "hub",
      args: [],
    }),
    { reply: "&eYou are already on the lobby server." }
  );

  // Offline lobby refuses transfer cleanly.
  mock.servers[0].online = false;
  assert.deepEqual(
    plugin.sweepEvent({
      event: "command",
      player: makePlayer({ name: "Notch", server: "survival" }),
      command: "hub",
      args: [],
    }),
    { reply: "&cThe lobby server is currently offline." }
  );

  // Kicked from survival with no fallback routes to hub.
  assert.deepEqual(
    plugin.sweepEvent({
      event: "kicked",
      player: makePlayer({ name: "Notch", server: "survival" }),
      server: "survival",
      reason: "Restarting",
      fallback: null,
    }),
    { fallback: "hub" }
  );

  // Kicked from hub itself does not loop.
  assert.equal(
    plugin.sweepEvent({
      event: "kicked",
      player: makePlayer({ name: "Notch", server: "hub" }),
      server: "hub",
      reason: "Restarting",
      fallback: null,
    }),
    null
  );
});
