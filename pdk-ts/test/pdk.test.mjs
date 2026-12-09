import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import asc from "assemblyscript/asc";

import { instantiateSweepPlugin } from "@sweep/pdk/testing";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PDK_ROOT = path.resolve(__dirname, "..");

async function compileTestModule(sourceText) {
  const binaryOutputs = new Map();
  const stderrChunks = [];

  const { error } = await asc.main(
    [
      "test-entry.ts",
      "--outFile",
      "test.wasm",
      "--runtime",
      "minimal",
      "--optimizeLevel",
      "2",
      "--use",
      "abort=assembly/abort/sweepAbort",
    ],
    {
      readFile: async (name) => {
        if (name === "test-entry.ts") {
          return sourceText;
        }
        const diskPath = path.resolve(PDK_ROOT, name);
        try {
          return fs.readFileSync(diskPath, "utf8");
        } catch {
          return null;
        }
      },
      writeFile: async (name, data) => {
        binaryOutputs.set(name, data);
      },
      listFiles: async (dir) => {
        const diskDir = path.resolve(PDK_ROOT, dir);
        try {
          return fs.readdirSync(diskDir);
        } catch {
          return [];
        }
      },
      stderr: {
        write(chunk) {
          stderrChunks.push(chunk.toString());
        },
      },
    }
  );

  if (error) {
    throw new Error(`AssemblyScript compilation failed: ${error}\n${stderrChunks.join("")}`);
  }
  const wasm = binaryOutputs.get("test.wasm");
  assert.ok(wasm, "expected test.wasm output");
  return wasm;
}

const HARNESS_SOURCE = `
import {
  API_VERSION,
  Animation,
  AnticheatInfo,
  BarColor,
  BarStyle,
  BedrockInfo,
  BossBarUpdate,
  ClickAction,
  ClickType,
  Command,
  DisableReason,
  EnableReason,
  Event,
  EventKind,
  GuiSlotUpdate,
  HttpRequest,
  HudSettings,
  Json,
  JsonKind,
  JsonValue,
  Manifest,
  Menu,
  MenuItem,
  MessageFilter,
  MessageSide,
  NameTagColor,
  NameTagUpdate,
  Npc,
  NpcClick,
  NpcUpdate,
  Plugin,
  Response,
  ServerListResponse,
  SidebarUpdate,
  Sound,
  SoundCategory,
  TabUpdate,
  TextComponent,
  Title,
  actionbar,
  anticheatExempt,
  anticheatInfo,
  anticheatReset,
  base64Decode,
  base64Encode,
  bossbar,
  broadcast,
  broadcastComponent,
  call,
  cancel,
  clearTitle,
  config,
  console as sweepConsole,
  dataDelete,
  dataGet,
  dataKeys,
  dataSet,
  debug,
  emit,
  error,
  guiClose,
  guiOpen,
  guiSet,
  hasPermission,
  hostCall,
  http,
  hudSettings,
  info,
  isVanished,
  kick,
  lastError,
  loginDecision,
  message,
  messageComponent,
  messageComponentWith,
  messagePermission,
  messageServer,
  messageWith,
  nametag,
  npcCreate,
  npcList,
  npcRemove,
  npcUpdate,
  permUserGroupAdd,
  permUserGroupRemove,
  permUserSet,
  permUserUnset,
  player,
  playerPosition,
  players,
  pluginMessage,
  pluginMessageBytes,
  proxyInfo,
  scheduleAfter,
  scheduleAfterMs,
  scheduleEvery,
  scheduleEveryMs,
  send,
  servers,
  sidebar,
  sound,
  stopSound,
  tab,
  tabGlobal,
  timeMs,
  title,
  transfer,
  vanish,
  warn,
} from "./assembly";

export * from "./assembly/exports";

export function manifest(): Manifest {
  return new Manifest("harness", "1.6.0")
    .events([
      EventKind.Login,
      EventKind.ChooseServer,
      EventKind.Switch,
      EventKind.Kicked,
      EventKind.Connected,
      EventKind.Disconnect,
      EventKind.Command,
      EventKind.TabComplete,
      EventKind.Chat,
      EventKind.PluginMessage,
      EventKind.Timer,
      EventKind.HttpResponse,
      EventKind.GuiClick,
      EventKind.GuiClose,
      EventKind.ServerList,
      EventKind.NpcClick,
      EventKind.Enable,
      EventKind.Disable,
      EventKind.ServerStatus,
      EventKind.PlayerCommand,
      EventKind.AnticheatFlag,
      EventKind.Vanish,
    ])
    .command(new Command("cmd").alias("c").aliases(["cc"]))
    .channel("test:chan")
    .console(true)
    .http(["example.com"])
    .limbo(true)
    .permissions(true)
    .exportFn("balance")
    .exports(["deposit"])
    .depend("core")
    .softDepend("logger")
    .customEvent("shop:purchase");
}

export function onEvent(e: Event): Response | null {
  switch (e.kind) {
    case EventKind.Login:
      return e.player !== null && e.player!.name == "Blocked"
        ? Response.deny("&cBanned")
        : Response.hold(3000);
    case EventKind.ChooseServer:
      return Response.server(e.server == "lobby" ? "hub" : "lobby");
    case EventKind.Switch:
      return e.to == "restricted"
        ? Response.cancel("&cNo access")
        : null;
    case EventKind.Kicked:
      return e.fallback === null
        ? Response.fallback("lobby")
        : Response.disconnect("&cDisconnected: " + e.reason);
    case EventKind.Command:
      return Response.reply("cmd=" + e.command + " args=" + e.args.join(","));
    case EventKind.TabComplete:
      return Response.suggestions(["alpha", "beta"]);
    case EventKind.Chat:
      return e.message == "mute"
        ? Response.cancel()
        : e.message == "warn"
        ? Response.cancelChatWith("&cWarned")
        : null;
    case EventKind.ServerList:
      return Response.serverList(
        new ServerListResponse()
          .motd("&bLine1\\n&7Line2")
          .online(10)
          .max(100)
          .players(["&aNotch"])
          .versionName("&c1.21")
          .versionProtocol(-1)
          .favicon("data:image/png;base64,AAAA")
      );
    case EventKind.GuiClick: {
      const k = e.clickType == ClickType.NumberKey ? e.key.toString() : "none";
      return Response.reply(e.id + ":" + e.slot.toString() + ":" + e.click + ":" + k);
    }
    case EventKind.GuiClose:
      return Response.reply(e.id + ":" + e.reason);
    case EventKind.NpcClick: {
      const side = e.npcClick == NpcClick.Right ? "R" : "L";
      return Response.reply(e.id + ":" + side + ":" + (e.sneaking ? "1" : "0"));
    }
    case EventKind.Enable: {
      const code =
        e.enableReason == EnableReason.Startup
          ? "S"
          : e.enableReason == EnableReason.Load
          ? "L"
          : e.enableReason == EnableReason.Reload
          ? "R"
          : "U";
      return Response.reply("enable:" + e.reason + ":" + code + ":" + API_VERSION);
    }
    case EventKind.Disable: {
      const code =
        e.disableReason == DisableReason.Unload
          ? "U"
          : e.disableReason == DisableReason.Reload
          ? "R"
          : e.disableReason == DisableReason.Shutdown
          ? "S"
          : "?";
      return Response.reply("disable:" + e.reason + ":" + code);
    }
    case EventKind.ServerStatus:
      return Response.reply(
        "status:" + e.server + ":" + (e.online ? "1" : "0") + ":" + e.players.toString()
      );
    case EventKind.PlayerCommand:
      return e.command == "blocked"
        ? Response.cancel("&cBlocked")
        : Response.reply("pcmd=" + e.command + ":" + e.args.join(","));
    case EventKind.AnticheatFlag:
      return e.check == "cancelme"
        ? Response.cancel()
        : Response.reply("ac=" + e.check + ":" + e.vl.toString() + ":" + e.server + ":" + e.detail);
    case EventKind.Vanish:
      return Response.reply(
        "vanish=" +
          (e.player !== null ? e.player!.name : "?") +
          ":" +
          (e.vanished ? "1" : "0") +
          ":" +
          (e.player !== null && e.player!.vanished ? "1" : "0")
      );
    case EventKind.Call:
      return Response.result(
        JsonValue.object()
          .setString("from", e.from)
          .setString("fn", e.callFn)
          .set("args", e.callArgs)
      );
    case EventKind.Custom:
      return Response.reply(
        "custom=" + e.from + ":" + e.channel + ":" + e.customData.getStringOr("item", "")
      );
    case EventKind.HttpResponse:
      return Response.reply(
        e.httpId.toString() + ":" + e.status.toString() + ":" + e.body + ":" + (e.error !== null ? e.error! : "ok")
      );
    case EventKind.PluginMessage:
      return Response.reply(e.channel + ":" + e.data + ":" + e.from);
    case EventKind.Unknown:
      return Response.reply("raw=" + e.eventName + ":" + e.raw.getStringOr("extra", ""));
    default:
      return null;
  }
}

Plugin.register(manifest, onEvent);

// Additional exports to drive JSON, Base64, host calls, and abort in unit tests.
export function testJsonRoundtrip(ptr: i32, len: i32): i64 {
  const input = String.UTF8.decodeUnsafe(changetype<usize>(<u32>ptr), <usize>len, false);
  const parsed = Json.parse(input);
  if (parsed === null) {
    const err = Json.lastError();
    const out = "ERR:" + (err !== null ? err : "");
    const buf = String.UTF8.encode(out, false);
    const outPtr = heap.alloc(<usize>buf.byteLength);
    memory.copy(outPtr, changetype<usize>(buf), <usize>buf.byteLength);
    return ((<i64>(<u32>outPtr)) << 32) | (<i64>(<u32>buf.byteLength));
  }
  const out = parsed.stringify();
  const buf = String.UTF8.encode(out, false);
  const outPtr = heap.alloc(<usize>buf.byteLength);
  memory.copy(outPtr, changetype<usize>(buf), <usize>buf.byteLength);
  return ((<i64>(<u32>outPtr)) << 32) | (<i64>(<u32>buf.byteLength));
}

export function testJsonInt64(): bool {
  const maxParsed = Json.parse("9223372036854775807");
  if (maxParsed === null || maxParsed.kind != JsonKind.Int || maxParsed.asI64() != i64.MAX_VALUE) {
    return false;
  }
  const minParsed = Json.parse("-9223372036854775808");
  if (minParsed === null || minParsed.kind != JsonKind.Int || minParsed.asI64() != i64.MIN_VALUE) {
    return false;
  }
  const overflow = Json.parse("9223372036854775808");
  if (overflow === null || overflow.kind != JsonKind.Float) {
    return false;
  }
  return maxParsed.stringify() == "9223372036854775807" && minParsed.stringify() == "-9223372036854775808";
}

export function testBase64(): bool {
  const raw = new Uint8Array(256);
  for (let i = 0; i < 256; i++) raw[i] = <u8>i;
  const enc = base64Encode(raw);
  const dec = base64Decode(enc);
  if (dec === null || dec.length != 256) return false;
  for (let i = 0; i < 256; i++) {
    if (dec[i] != <u8>i) return false;
  }
  if (base64Encode(new Uint8Array(0)) != "") return false;
  if (base64Decode("ab=d") !== null || base64Decode("abc") !== null) return false;
  return true;
}

export function testAllHostCalls(): bool {
  debug("d");
  info("i");
  warn("w");
  error("e");

  const ps = players();
  if (ps.length != 2 || ps[0].name != "Notch" || ps[0].hasPing || ps[0].weight != 100 || ps[0].bedrock !== null) return false;
  const bed = ps[1].bedrock;
  if (
    bed === null ||
    bed.xuid != "2535412345678901" ||
    bed.gamertag != "Steve Bed" ||
    bed.version != "1.21.50" ||
    bed.deviceOs != 7 ||
    bed.language != "en_US" ||
    bed.uiProfile != 0 ||
    bed.inputMode != 1 ||
    bed.linked
  ) return false;
  const p = player("Notch");
  if (p === null || p.ping != 23 || p.group != "admin" || p.bedrock !== null) return false;
  const svs = servers();
  if (
    svs.length != 3 ||
    svs[0].onlineKnown ||
    svs[0].limbo ||
    !svs[1].onlineKnown ||
    !svs[1].online ||
    svs[1].limbo ||
    !svs[2].online ||
    !svs[2].limbo ||
    svs[2].name != "limbo"
  ) return false;

  if (!message("Notch", "&aHi")) return false;
  if (!broadcast("&aAll")) return false;
  if (messageWith("&bStaff", new MessageFilter().server("lobby").permission("chat.staff")) != 3) return false;
  if (messageServer("lobby", "&aLobby") != 2) return false;
  if (messagePermission("perm.a", "&aPerm") != 1) return false;
  if (!send("Notch", "survival")) return false;
  if (!transfer("Notch", "play.other.net", 25565)) return false;
  if (!kick("Notch", "&cBye")) return false;
  if (!hasPermission("Notch", "x.y")) return false;

  if (!dataGet("missing").isNull()) return false;
  if (!dataSet("k", JsonValue.object().setI32("n", 7))) return false;
  if (!dataDelete("k")) return false;
  const allKeys = dataKeys();
  if (allKeys.length != 2 || allKeys[0] != "a" || allKeys[1] != "user:1") return false;
  const userKeys = dataKeys("user:");
  if (userKeys.length != 1 || userKeys[0] != "user:1") return false;

  const comp = TextComponent.text("[Click]")
    .color("#55FF55")
    .bold(true)
    .click(ClickAction.RunCommand, "/hub")
    .hoverText("&7Go home")
    .extra(TextComponent.text(" now").italic(true));
  if (!messageComponent("Notch", comp)) return false;
  if (!broadcastComponent(comp)) return false;
  if (messageComponentWith(comp, new MessageFilter().server("lobby")) != 2) return false;

  if (!permUserSet("Notch", "vip.fly", true, "lobby", 3600)) return false;
  if (!permUserUnset("Notch", "vip.fly", "lobby")) return false;
  if (!permUserGroupAdd("Notch", "vip", null, 86400)) return false;
  if (!permUserGroupRemove("Notch", "vip")) return false;

  if (!scheduleEvery("t1", 5)) return false;
  if (!scheduleAfter("t2", 10)) return false;
  if (!scheduleEveryMs("t3", 250)) return false;
  if (!scheduleAfterMs("t4", 500)) return false;
  if (!cancel("t1")) return false;

  if (!pluginMessage("Notch", "test:chan", "AQID", MessageSide.Server)) return false;
  const bytes = new Uint8Array(3);
  bytes[0] = 1; bytes[1] = 2; bytes[2] = 3;
  if (!pluginMessageBytes("Notch", "test:chan", bytes, MessageSide.Client)) return false;

  const pi = proxyInfo();
  if (pi === null || pi.online != 12 || pi.max != 500 || pi.version != "0.3.0") return false;
  if (timeMs() != 1764851234567) return false;
  const cfg = config("enabled = true\\n");
  if (cfg.isNull() || !cfg.getBool("enabled")) return false;

  const reqId = http(
    HttpRequest.post("https://example.com/api")
      .header("X-Key", "val")
      .body("hello")
      .timeoutMs(3000)
  );
  if (reqId != 7) return false;
  if (!loginDecision("Notch", null)) return false;
  if (!loginDecision("Notch", "&cDenied")) return false;
  if (!sweepConsole("glist")) return false;

  if (
    !hudSettings(
      new HudSettings()
        .refreshMs(1000)
        .utcOffsetMinutes(60)
        .timeFormat("%H:%M:%S")
        .dateFormat("%d/%m/%Y")
        .animation("title", new Animation(250, ["A", "B"]))
    )
  ) return false;
  if (
    tab([
      new TabUpdate("*").header("&bHi").footer("&7Foot").display("%prefix%%player%").orderTemplate("%weight%"),
      new TabUpdate("Notch").reset().clearHeader().order(100),
    ]) != 1
  ) return false;
  if (!tabGlobal([["lobby", "survival"], ["*"]])) return false;
  if (!tabGlobal(null)) return false;
  if (
    bossbar([
      BossBarUpdate.show("*", "news", "&eNews").progress(0.5).color(BarColor.Yellow).style(BarStyle.Notched10),
      BossBarUpdate.remove("Notch", "news"),
    ]) != 1
  ) return false;
  if (
    sidebar([
      SidebarUpdate.show("*", "&bTitle", ["Line 1"]),
      SidebarUpdate.remove("Notch").reset(),
    ]) != 1
  ) return false;
  if (
    nametag([
      new NameTagUpdate("Notch").prefix("&c[A] ").suffix(" &7*").color(NameTagColor.Red).visible(true).reset(),
    ]) != 1
  ) return false;

  if (title("Notch", new Title().title("&aHi").subtitle("&7Sub").times(10, 70, 20)) != 1) return false;
  if (clearTitle("*") != 2) return false;
  if (actionbar("*", "&eBar") != 2) return false;
  if (sound("Notch", new Sound("ui.button.click").category(SoundCategory.Ui).volume(0.8).pitch(1.5)) != 1) return false;
  if (stopSound("Notch", "ui.button.click", "ui") != 1) return false;

  const menu = new Menu("main", "&8Menu", 3)
    .item(13, new MenuItem("diamond").name("&bShop").lore(["&7Click"]).glow(true).count(2))
    .item(0, MenuItem.headPlayer("Notch"));
  if (!guiOpen("Notch", menu)) return false;
  if (!guiSet("Notch", "main", [GuiSlotUpdate.set(13, new MenuItem("emerald")), GuiSlotUpdate.clear(0)])) return false;
  if (!guiClose("Notch", "main")) return false;

  if (
    !npcCreate(
      new Npc("guide", "lobby")
        .world("minecraft:overworld")
        .position(0.5, 65.0, 3.5)
        .rotation(180.0, 0.0)
        .skinPlayer("Notch")
        .hologram(["&bGuide"])
        .lookAtPlayers(true)
    )
  ) return false;
  if (!npcUpdate(new NpcUpdate("guide").hologram(["&aUpdated"]).lookAtPlayers(false))) return false;
  const npcs = npcList();
  if (npcs.length != 1 || npcs[0].id != "guide") return false;
  const pos = playerPosition("Notch");
  if (pos === null || pos.server != "lobby" || pos.x != 1.5) return false;
  if (!npcRemove("guide")) return false;

  const ac = anticheatInfo("Notch");
  if (ac === null || ac.total != 7 || ac.exempt || !ac.checks.has("speed") || ac.checks.get("speed") != 4) return false;
  if (!anticheatExempt("Notch", 30, "fly")) return false;
  if (!anticheatReset("Notch")) return false;

  if (!vanish("Notch", true)) return false;
  if (!isVanished("Notch")) return false;

  const bal = call("economy", "balance", JsonValue.object().setString("player", "Notch"));
  if (bal === null || bal.asI32(0) != 100) return false;
  if (emit("shop:purchase", JsonValue.object().setString("item", "diamond")) != 2) return false;

  const custom = hostCall(JsonValue.object().setString("op", "custom_ping"));
  if (!custom.getBool("pong")) return false;

  return lastError() === null;
}

export function testAbort(): void {
  assert(false, "intentional test abort");
}
`;

let compiledHarnessPromise = null;
function getHarnessWasm() {
  if (!compiledHarnessPromise) {
    compiledHarnessPromise = compileTestModule(HARNESS_SOURCE);
  }
  return compiledHarnessPromise;
}

test("PDK harness imports only from 'sweep'", async () => {
  const wasm = await getHarnessWasm();
  const mod = new WebAssembly.Module(wasm);
  const imports = WebAssembly.Module.imports(mod);
  for (const imp of imports) {
    assert.equal(imp.module, "sweep");
  }
});

test("JSON parser and serializer handle escapes, unicode, i64, floats, and errors", async () => {
  const wasm = await getHarnessWasm();
  const plugin = await instantiateSweepPlugin(wasm);
  const encoder = new TextEncoder();
  const decoder = new TextDecoder("utf-8", { fatal: true });

  function runRoundtrip(input) {
    const bytes = encoder.encode(input);
    const ptr = plugin.exports.sweep_alloc(bytes.length);
    new Uint8Array(plugin.exports.memory.buffer, ptr >>> 0, bytes.length).set(bytes);
    const packed = plugin.exports.testJsonRoundtrip(ptr, bytes.length);
    plugin.exports.sweep_free(ptr, bytes.length);
    const outPtr = Number((packed >> 32n) & 0xffff_ffffn);
    const outLen = Number(packed & 0xffff_ffffn);
    const out = decoder.decode(new Uint8Array(plugin.exports.memory.buffer, outPtr >>> 0, outLen));
    plugin.exports.sweep_free(outPtr, outLen);
    return out;
  }

  assert.equal(runRoundtrip("null"), "null");
  assert.equal(runRoundtrip("true"), "true");
  assert.equal(runRoundtrip("false"), "false");
  assert.equal(runRoundtrip("  0 "), "0");
  assert.equal(runRoundtrip("-42"), "-42");
  assert.equal(runRoundtrip("1764851234567"), "1764851234567");
  assert.equal(runRoundtrip("9223372036854775807"), "9223372036854775807");
  assert.equal(runRoundtrip("-9223372036854775808"), "-9223372036854775808");
  assert.equal(runRoundtrip("3.14"), "3.14");
  assert.equal(
    runRoundtrip('{"a":"hello\\n\\"world\\"\\\\\\/\\b\\f\\r\\t","u":"\\u0041\\uD83D\\uDE00","arr":[1,true,null,{}]}'),
    '{"a":"hello\\n\\"world\\"\\\\/\\b\\f\\r\\t","u":"A😀","arr":[1,true,null,{}]}'
  );
  assert.equal(runRoundtrip('"\\u0007"'), '"\\u0007"');
  assert.equal(runRoundtrip('"héllo 世界"'), '"héllo 世界"');

  for (const invalid of ["", "01", "-01", "{bad}", "[1,]", '"unterminated', '"\\u123"', "true extra", '"a\nb"']) {
    assert.ok(runRoundtrip(invalid).startsWith("ERR:"), `expected error for ${JSON.stringify(invalid)}`);
  }

  assert.equal(plugin.exports.testJsonInt64(), 1);
  assert.equal(plugin.exports.testBase64(), 1);
});

test("PDK parses all Event variants and builds all Response variants", async () => {
  const wasm = await getHarnessWasm();
  const plugin = await instantiateSweepPlugin(wasm);
  const manifest = plugin.sweepInit();
  assert.equal(manifest.console, true);
  assert.equal(manifest.limbo, true);
  assert.equal(manifest.permissions, true);
  assert.deepEqual(manifest.commands, [{ name: "cmd", aliases: ["c", "cc"] }]);
  assert.deepEqual(manifest.channels, ["test:chan"]);
  assert.deepEqual(manifest.http, ["example.com"]);

  const playerJson = {
    uuid: "069a79f4-44e9-4726-a5be-fca90e38aaf5",
    name: "Notch",
    ip: "203.0.113.7",
    server: "lobby",
    protocol: 774,
  };

  assert.deepEqual(
    plugin.sweepEvent({ event: "login", player: { ...playerJson, name: "Blocked", server: null } }),
    { deny: "&cBanned" }
  );
  assert.deepEqual(
    plugin.sweepEvent({ event: "login", player: { ...playerJson, server: null } }),
    { hold: 3000 }
  );
  assert.deepEqual(
    plugin.sweepEvent({ event: "choose_server", player: { ...playerJson, server: null }, server: "lobby" }),
    { server: "hub" }
  );
  assert.deepEqual(
    plugin.sweepEvent({ event: "switch", player: playerJson, from: "lobby", to: "restricted" }),
    { cancel: "&cNo access" }
  );
  assert.deepEqual(
    plugin.sweepEvent({ event: "kicked", player: playerJson, server: "survival", reason: "Restart", fallback: null }),
    { fallback: "lobby" }
  );
  assert.deepEqual(
    plugin.sweepEvent({ event: "kicked", player: playerJson, server: "survival", reason: "Restart", fallback: "lobby" }),
    { disconnect: "&cDisconnected: Restart" }
  );
  assert.deepEqual(
    plugin.sweepEvent({ event: "command", player: null, command: "cmd", args: ["a", "b"] }),
    { reply: "cmd=cmd args=a,b" }
  );
  assert.deepEqual(
    plugin.sweepEvent({ event: "tab_complete", player: playerJson, command: "cmd", args: [""] }),
    { suggestions: ["alpha", "beta"] }
  );
  assert.deepEqual(
    plugin.sweepEvent({ event: "chat", player: playerJson, message: "mute" }),
    { cancel: true }
  );
  assert.deepEqual(
    plugin.sweepEvent({ event: "chat", player: playerJson, message: "warn" }),
    { cancel: "&cWarned" }
  );
  assert.deepEqual(
    plugin.sweepEvent({ event: "server_list", address: "1.2.3.4", protocol: 774, host: "play.example.com" }),
    {
      motd: "&bLine1\n&7Line2",
      online: 10,
      max: 100,
      players: ["&aNotch"],
      version_name: "&c1.21",
      version_protocol: -1,
      favicon: "data:image/png;base64,AAAA",
    }
  );
  assert.deepEqual(
    plugin.sweepEvent({
      event: "gui_click",
      player: playerJson,
      id: "main",
      slot: 4,
      click: "number_key",
      key: 2,
    }),
    { reply: "main:4:number_key:2" }
  );
  assert.deepEqual(
    plugin.sweepEvent({ event: "gui_close", player: playerJson, id: "main", reason: "replaced" }),
    { reply: "main:replaced" }
  );
  assert.deepEqual(
    plugin.sweepEvent({ event: "npc_click", player: playerJson, id: "guide", click: "right", sneaking: true }),
    { reply: "guide:R:1" }
  );
  assert.ok(manifest.events.includes("enable"));
  for (const [reason, code] of [
    ["startup", "S"],
    ["load", "L"],
    ["reload", "R"],
    ["other", "U"],
  ]) {
    assert.deepEqual(
      plugin.sweepEvent({ event: "enable", reason }),
      { reply: `enable:${reason}:${code}:1.11` }
    );
  }
  assert.ok(manifest.events.includes("disable"));
  for (const [reason, code] of [
    ["unload", "U"],
    ["reload", "R"],
    ["shutdown", "S"],
    ["other", "?"],
  ]) {
    assert.deepEqual(
      plugin.sweepEvent({ event: "disable", reason }),
      { reply: `disable:${reason}:${code}` }
    );
  }
  assert.deepEqual(
    plugin.sweepEvent({ event: "server_status", server: "survival", online: true, players: 9 }),
    { reply: "status:survival:1:9" }
  );
  assert.deepEqual(
    plugin.sweepEvent({ event: "player_command", player: playerJson, command: "msg", args: ["Alex", "hi"] }),
    { reply: "pcmd=msg:Alex,hi" }
  );
  assert.deepEqual(
    plugin.sweepEvent({ event: "player_command", player: playerJson, command: "blocked", args: [] }),
    { cancel: "&cBlocked" }
  );
  assert.ok(manifest.events.includes("anticheat_flag"));
  assert.deepEqual(
    plugin.sweepEvent({
      event: "anticheat_flag",
      player: playerJson,
      check: "speed",
      vl: 4,
      detail: "horiz=1.5",
      server: "lobby",
    }),
    { reply: "ac=speed:4:lobby:horiz=1.5" }
  );
  assert.deepEqual(
    plugin.sweepEvent({
      event: "anticheat_flag",
      player: playerJson,
      check: "cancelme",
      vl: 2,
      detail: "custom",
      server: "lobby",
    }),
    { cancel: true }
  );
  assert.ok(manifest.events.includes("vanish"));
  assert.deepEqual(
    plugin.sweepEvent({
      event: "vanish",
      player: { ...playerJson, vanished: true },
      vanished: true,
    }),
    { reply: "vanish=Notch:1:1" }
  );
  assert.deepEqual(manifest.exports, ["balance", "deposit"]);
  assert.deepEqual(manifest.depends, ["core"]);
  assert.deepEqual(manifest.soft_depends, ["logger"]);
  assert.ok(manifest.events.includes("custom:shop:purchase"));
  assert.deepEqual(
    plugin.sweepEvent({
      event: "call",
      from: "shop",
      fn: "balance",
      args: { player: "Notch" },
    }),
    { result: { from: "shop", fn: "balance", args: { player: "Notch" } } }
  );
  assert.deepEqual(
    plugin.sweepEvent({
      event: "custom",
      from: "shop",
      channel: "shop:purchase",
      data: { item: "diamond" },
    }),
    { reply: "custom=shop:shop:purchase:diamond" }
  );
  assert.deepEqual(
    plugin.sweepEvent({ event: "http_response", id: 7, status: 200, body: "ok", error: null }),
    { reply: "7:200:ok:ok" }
  );
  assert.deepEqual(
    plugin.sweepEvent({ event: "plugin_message", player: playerJson, channel: "test:chan", data: "AQID", from: "client" }),
    { reply: "test:chan:AQID:client" }
  );
  assert.deepEqual(
    plugin.sweepEvent({ event: "future_event", extra: "hello" }),
    { reply: "raw=future_event:hello" }
  );
});

test("PDK host helpers emit exact wire JSON for every API 1.0–1.6 operation", async () => {
  const wasm = await getHarnessWasm();
  const plugin = await instantiateSweepPlugin(wasm, (req) => {
    switch (req.op) {
      case "players":
        return [
          {
            uuid: "u1",
            name: "Notch",
            ip: "1.2.3.4",
            server: "lobby",
            protocol: 774,
            ping: null,
            group: "admin",
            prefix: "&c",
            suffix: null,
            weight: 100,
            bedrock: null,
          },
          {
            uuid: "00000000-0000-0000-0009-01f1b0392c35",
            name: ".Steve_Bed",
            ip: "198.51.100.42",
            server: "lobby",
            protocol: 774,
            ping: 40,
            group: "default",
            prefix: null,
            suffix: null,
            weight: 0,
            bedrock: {
              xuid: "2535412345678901",
              gamertag: "Steve Bed",
              version: "1.21.50",
              device_os: 7,
              language: "en_US",
              ui_profile: 0,
              input_mode: 1,
              linked: false,
            },
          },
        ];
      case "player":
        return {
          uuid: "u1",
          name: "Notch",
          ip: "1.2.3.4",
          server: "lobby",
          protocol: 774,
          ping: 23,
          group: "admin",
          prefix: "&c",
          suffix: null,
          weight: 100,
          bedrock: null,
        };
      case "servers":
        return [
          { name: "lobby", address: "127.0.0.1:25565", online: null, players: 0 },
          { name: "survival", address: "127.0.0.1:25566", online: true, players: 4 },
          { name: "limbo", address: "", online: true, players: 1, limbo: true },
        ];
      case "message":
        if (req.player === "*" && req.server && req.permission) return { ok: true, sent: 3 };
        if (req.player === "*" && req.server) return { ok: true, sent: 2 };
        if (req.player === "*" && req.permission) return { ok: true, sent: 1 };
        return { ok: true };
      case "has_permission":
        return true;
      case "data_get":
        return null;
      case "data_keys":
        return req.prefix === "user:" ? ["user:1"] : ["a", "user:1"];
      case "perm_user_unset":
      case "perm_user_group_remove":
        return { ok: true, removed: true };
      case "proxy":
        return { online: 12, max: 500, version: "0.3.0" };
      case "time":
        return { unix_ms: 1764851234567 };
      case "config":
        return { enabled: true };
      case "http":
        return { id: 7 };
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
        return { ok: true, updated: req.player === "*" ? 2 : 1 };
      case "npc_list":
        return [
          {
            id: "guide",
            server: "lobby",
            world: "minecraft:overworld",
            x: 0.5,
            y: 65.0,
            z: 3.5,
            yaw: 180.0,
            pitch: 0.0,
            skin_player: "Notch",
            hologram: ["&bGuide"],
            look_at_players: true,
          },
        ];
      case "player_position":
        return {
          server: "lobby",
          world: "minecraft:overworld",
          x: 1.5,
          y: 64.0,
          z: -2.0,
          yaw: 0.0,
          pitch: 0.0,
        };
      case "anticheat_info":
        return {
          total: 7,
          checks: { speed: 4, fly: 3 },
          exempt: false,
        };
      case "is_vanished":
        return true;
      case "call":
        return { ok: true, result: 100 };
      case "emit":
        return { ok: true, delivered: 2 };
      case "custom_ping":
        return { pong: true };
      default:
        return { ok: true };
    }
  });

  assert.equal(plugin.exports.testAllHostCalls(), 1);

  assert.deepEqual(plugin.logs.slice(0, 4), [
    { level: 0, message: "d" },
    { level: 1, message: "i" },
    { level: 2, message: "w" },
    { level: 3, message: "e" },
  ]);

  const byOp = new Map();
  for (const call of plugin.hostCalls) {
    if (!byOp.has(call.op)) byOp.set(call.op, []);
    byOp.get(call.op).push(call);
  }

  assert.deepEqual(byOp.get("http")[0], {
    op: "http",
    url: "https://example.com/api",
    method: "POST",
    headers: { "X-Key": "val" },
    body: "hello",
    timeout_ms: 3000,
  });
  assert.deepEqual(byOp.get("gui_open")[0], {
    op: "gui_open",
    player: "Notch",
    id: "main",
    title: "&8Menu",
    rows: 3,
    items: [
      { slot: 13, item: "diamond", count: 2, name: "&bShop", lore: ["&7Click"], glow: true },
      { slot: 0, item: "player_head", head_player: "Notch" },
    ],
  });
  assert.deepEqual(byOp.get("gui_set")[0], {
    op: "gui_set",
    player: "Notch",
    id: "main",
    items: [
      { slot: 13, item: "emerald" },
      { slot: 0, item: null },
    ],
  });
  assert.deepEqual(byOp.get("npc_create")[0], {
    op: "npc_create",
    id: "guide",
    server: "lobby",
    world: "minecraft:overworld",
    x: 0.5,
    y: 65,
    z: 3.5,
    yaw: 180,
    pitch: 0,
    skin_player: "Notch",
    hologram: ["&bGuide"],
    look_at_players: true,
  });
  assert.deepEqual(byOp.get("transfer")[0], {
    op: "transfer",
    player: "Notch",
    host: "play.other.net",
    port: 25565,
  });
  assert.deepEqual(byOp.get("data_keys"), [
    { op: "data_keys" },
    { op: "data_keys", prefix: "user:" },
  ]);
  const componentMsgs = byOp.get("message").filter((m) => m.component !== undefined);
  assert.deepEqual(componentMsgs[0], {
    op: "message",
    player: "Notch",
    component: {
      text: "[Click]",
      color: "#55FF55",
      bold: true,
      click: { action: "run_command", value: "/hub" },
      hover: "&7Go home",
      extra: [{ text: " now", italic: true }],
    },
  });
  assert.deepEqual(byOp.get("perm_user_set")[0], {
    op: "perm_user_set",
    player: "Notch",
    permission: "vip.fly",
    value: true,
    server: "lobby",
    expiry_secs: 3600,
  });
  assert.deepEqual(byOp.get("perm_user_unset")[0], {
    op: "perm_user_unset",
    player: "Notch",
    permission: "vip.fly",
    server: "lobby",
  });
  assert.deepEqual(byOp.get("perm_user_group_add")[0], {
    op: "perm_user_group_add",
    player: "Notch",
    group: "vip",
    expiry_secs: 86400,
  });
  assert.deepEqual(byOp.get("perm_user_group_remove")[0], {
    op: "perm_user_group_remove",
    player: "Notch",
    group: "vip",
  });
  assert.deepEqual(byOp.get("anticheat_info")[0], {
    op: "anticheat_info",
    player: "Notch",
  });
  assert.deepEqual(byOp.get("anticheat_exempt")[0], {
    op: "anticheat_exempt",
    player: "Notch",
    seconds: 30,
    check: "fly",
  });
  assert.deepEqual(byOp.get("anticheat_reset")[0], {
    op: "anticheat_reset",
    player: "Notch",
  });
  assert.deepEqual(byOp.get("vanish")[0], {
    op: "vanish",
    player: "Notch",
    vanished: true,
  });
  assert.deepEqual(byOp.get("is_vanished")[0], {
    op: "is_vanished",
    player: "Notch",
  });
  assert.deepEqual(byOp.get("call")[0], {
    op: "call",
    plugin: "economy",
    fn: "balance",
    args: { player: "Notch" },
  });
  assert.deepEqual(byOp.get("emit")[0], {
    op: "emit",
    channel: "shop:purchase",
    data: { item: "diamond" },
  });
  assert.deepEqual(byOp.get("custom_ping")[0], { op: "custom_ping" });
});

test("custom abort logs to sweep.log at Error level then traps", async () => {
  const wasm = await getHarnessWasm();
  const plugin = await instantiateSweepPlugin(wasm);

  assert.throws(
    () => plugin.exports.testAbort(),
    (err) => err instanceof WebAssembly.RuntimeError
  );
  assert.equal(plugin.logs.length, 1);
  assert.equal(plugin.logs[0].level, 3);
  assert.match(plugin.logs[0].message, /intentional test abort/);
});
