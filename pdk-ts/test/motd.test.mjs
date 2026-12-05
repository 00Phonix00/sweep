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
const MOTD_WASM_PATH = path.resolve(__dirname, "../examples/motd/build/motd.wasm");

test("motd.wasm renders dynamic MOTD, toggles maintenance mode, and guards login", async () => {
  const mock = createMockHost({
    servers: [
      makeServer({ name: "lobby", online: true, players: 4 }),
      makeServer({ name: "survival", online: false, players: 0 }),
    ],
    permissions: [["Admin", "motd.bypass"]],
    proxyInfo: { online: 4, max: 200, version: "0.4.0" },
  });

  const plugin = await loadSweepPlugin(MOTD_WASM_PATH, mock.handle);
  const manifest = plugin.sweepInit();
  assert.equal(manifest.name, "motd");
  assert.deepEqual(manifest.events, ["server_list", "login", "command", "tab_complete"]);

  // Normal server list response includes proxy counts and per-server hover lines.
  const normalPing = plugin.sweepEvent({
    event: "server_list",
    address: "1.2.3.4",
    protocol: 774,
    host: "play.example.com",
  });
  assert.equal(normalPing.online, 4);
  assert.equal(normalPing.max, 200);
  assert.match(normalPing.motd, /4\/200 online/);
  assert.deepEqual(normalPing.players, [
    "&b&lSweep Network",
    "&a● &flobby &7(4)",
    "&c● &fsurvival &7(0)",
  ]);

  // Normal login is allowed.
  assert.equal(
    plugin.sweepEvent({
      event: "login",
      player: makePlayer({ name: "Guest", server: null }),
    }),
    null
  );

  // Tab completion for /maintenance.
  assert.deepEqual(
    plugin.sweepEvent({
      event: "tab_complete",
      player: makePlayer({ name: "Admin" }),
      command: "maintenance",
      args: ["o"],
    }),
    { suggestions: ["on", "off"] }
  );

  // Enable maintenance mode via command.
  assert.deepEqual(
    plugin.sweepEvent({
      event: "command",
      player: null,
      command: "maintenance",
      args: ["on"],
    }),
    { reply: "&cMaintenance mode enabled." }
  );
  assert.equal(mock.data.get("maintenance"), true);

  // Server list now shows maintenance mode.
  const maintPing = plugin.sweepEvent({
    event: "server_list",
    address: "1.2.3.4",
    protocol: 774,
    host: "play.example.com",
  });
  assert.equal(maintPing.version_name, "&cMaintenance");
  assert.equal(maintPing.version_protocol, -1);
  assert.match(maintPing.motd, /Maintenance Mode/);

  // Regular player is denied login; admin with motd.bypass is allowed.
  assert.deepEqual(
    plugin.sweepEvent({
      event: "login",
      player: makePlayer({ name: "Guest", server: null }),
    }),
    { deny: "&cThe network is currently under maintenance." }
  );
  assert.equal(
    plugin.sweepEvent({
      event: "login",
      player: makePlayer({ name: "Admin", server: null }),
    }),
    null
  );

  // Disable maintenance mode.
  assert.deepEqual(
    plugin.sweepEvent({
      event: "command",
      player: null,
      command: "maintenance",
      args: ["off"],
    }),
    { reply: "&aMaintenance mode disabled." }
  );
  assert.equal(mock.data.get("maintenance"), false);
});
