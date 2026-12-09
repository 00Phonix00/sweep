# Writing a Plugin in TypeScript

Sweep plugins can be written in TypeScript syntax using [AssemblyScript](https://www.assemblyscript.org/) via the `@sweep/pdk` package in `pdk-ts/`. It compiles directly to WebAssembly with zero runtime dependencies and implements Sweep's plugin ABI (v1, API 1.11), including inter-plugin `call` / `emit`, `Manifest.exportFn` / `depend` / `softDepend` / `customEvent`, `EventKind.Call`, `EventKind.Custom`, and `Response.result`.

## Installation

Create a plugin directory with `package.json` and install `@sweep/pdk` along with an exact `assemblyscript` devDependency:

```sh
npm init -y
npm install @sweep/pdk
npm install --save-dev --save-exact assemblyscript
```

(When working directly inside the Sweep repository, `pdk-ts/examples/hello` imports from `../../../assembly`.)

## Project Layout

```text
my-plugin/
├── assembly/
│   └── index.ts      # Plugin entry file
├── build/
│   └── my-plugin.wasm
├── asconfig.json     # AssemblyScript compiler targets
├── tsconfig.json     # Editor TypeScript config
└── package.json
```

### `tsconfig.json`

```json
{
  "extends": "assemblyscript/std/assembly.json",
  "include": ["./assembly/**/*.ts"]
}
```

### `asconfig.json`

Sweep rejects any `.wasm` module that imports anything other than `sweep.host_call` and `sweep.log`. Use the `minimal` runtime and override `abort` with `@sweep/pdk`'s custom handler so assertion/trap diagnostics go to `sweep.log` instead of importing `env.abort`:

```json
{
  "targets": {
    "release": {
      "optimizeLevel": 3,
      "shrinkLevel": 1,
      "converge": true,
      "runtime": "minimal",
      "use": [
        "abort=~lib/@sweep/pdk/assembly/abort/sweepAbort"
      ]
    }
  }
}
```

> **Note:** Inside `pdk-ts/` itself, `asconfig.json` uses `"abort=assembly/abort/sweepAbort"`.

## Entry-File Pattern

Every plugin entry file needs two things from `@sweep/pdk`:

1. Re-export the ABI entrypoints (`memory`, `sweep_alloc`, `sweep_free`, `sweep_init`, `sweep_event`):
   ```ts
   export * from "@sweep/pdk/assembly/exports";
   ```
2. Register your `manifest` and `onEvent` callbacks at top level:
   ```ts
   Plugin.register(manifest, onEvent);
   ```

When Sweep instantiates the module, AssemblyScript's start function runs `Plugin.register`, storing the handlers before `sweep_init` is called.

## Annotated Example (`pdk-ts/examples/hello`)

```ts
import {
  Command,
  Event,
  EventKind,
  JsonValue,
  Manifest,
  Plugin,
  Response,
  dataGet,
  dataSet,
  hasPermission,
  info,
  message,
  scheduleEvery,
  warn,
} from "@sweep/pdk/assembly";

// Re-export sweep_alloc, sweep_free, sweep_init, and sweep_event.
export * from "@sweep/pdk/assembly/exports";

const BANNED_WORD: string = "badword";
const COUNTER_KEY: string = "count";
const TIMER_ID: string = "hello_tick";

let timerStarted: bool = false;

// Called once during sweep_init to tell Sweep which events and commands we want.
export function manifest(): Manifest {
  return new Manifest("hello", "0.1.0")
    .events([
      EventKind.Connected,
      EventKind.Command,
      EventKind.Chat,
      EventKind.Timer,
    ])
    .command(
      new Command("hello")
        .description("Greet the player and increment the visit counter")
        .permission("hello.use")
    );
}

// Called for every matching event; return null when no response field is needed.
export function onEvent(e: Event): Response | null {
  switch (e.kind) {
    case EventKind.Connected: {
      const p = e.player;
      // Only greet on initial network join (previous === null), not server switches.
      if (p !== null && e.previous === null) {
        if (!message(p.name, "&aWelcome to the network, " + p.name + "!")) {
          warn("failed to greet " + p.name);
        }
      }
      // Timers must be scheduled after sweep_init (e.g. on first connect).
      if (!timerStarted) {
        timerStarted = true;
        scheduleEvery(TIMER_ID, 60);
      }
      return null;
    }

    case EventKind.Command: {
      if (e.command != "hello") {
        return null;
      }
      const p = e.player;
      if (p === null) {
        return Response.reply("Only players can use /hello.");
      }
      if (!hasPermission(p.name, "hello.use")) {
        return Response.reply("&cYou do not have permission to use /hello.");
      }
      // Persistent per-plugin JSON storage (plugins/hello.data.json).
      const prev = dataGet(COUNTER_KEY);
      const nextCount: i64 = (prev.isNumber() ? prev.asI64(0) : 0) + 1;
      dataSet(COUNTER_KEY, JsonValue.int(nextCount));
      const server = p.server !== null ? p.server! : "unknown";
      return Response.reply(
        "&aHello, " +
          p.name +
          "! You are on " +
          server +
          " (count: " +
          nextCount.toString() +
          ")."
      );
    }

    case EventKind.Chat: {
      if (e.message.toLowerCase().includes(BANNED_WORD)) {
        return Response.cancel("&cThat word is not allowed here.");
      }
      return null;
    }

    case EventKind.Timer: {
      if (e.id == TIMER_ID) {
        info("hello timer ticked");
      }
      return null;
    }

    default:
      return null;
  }
}

Plugin.register(manifest, onEvent);
```

## Available Helpers

`@sweep/pdk/assembly` exports typed wrappers over all API 1.0–1.8 host operations:

- **Players and servers:** `players()`, `player(nameOrUuid)`, `servers()`
- **Messaging, rich text, and moderation:** `message(player, text)`, `broadcast(text)`, `messageWith(text, filter)`, `messageServer(server, text)`, `messagePermission(permission, text)`, `messageComponent(player, component)`, `broadcastComponent(component)`, `messageComponentWith(component, filter)`, `send(player, server)`, `kick(player, reason)`, `transfer(player, host, port)`
- **Permissions and storage:** `hasPermission(player, permission)`, `permUserSet(...)`, `permUserUnset(...)`, `permUserGroupAdd(...)`, `permUserGroupRemove(...)` (require `Manifest.permissions(true)`), `dataGet(key)`, `dataSet(key, value)`, `dataDelete(key)`, `dataKeys(prefix)`
- **Config, proxy, time, timers, HTTP, console:** `config(defaultToml)`, `proxyInfo()`, `timeMs()`, `scheduleEvery`, `scheduleAfter`, `scheduleEveryMs`, `scheduleAfterMs`, `cancel`, `http(request)`, `loginDecision(player, deny)`, `console(command)`
- **Lifecycle and events:** `EventKind.Enable` (`EnableReason`), `EventKind.Disable` (`DisableReason`), `EventKind.ServerStatus`, `EventKind.PlayerCommand`, plus `Command.alias()` / `Command.aliases()`
- **Tab list and HUD:** `hudSettings(settings)`, `tab(updates)`, `tabGlobal(groups)`, `bossbar(updates)`, `sidebar(updates)`, `nametag(updates)`
- **Titles, sounds, and menus:** `title(player, t)`, `clearTitle(player)`, `actionbar(player, text)`, `sound(player, s)`, `stopSound(player, sound, category)`, `guiOpen(player, menu)`, `guiSet(player, id, items)`, `guiClose(player, id)`
- **NPCs and positions:** `npcCreate(npc)`, `npcUpdate(update)`, `npcRemove(id)`, `npcList()`, `playerPosition(player)`
- **JSON & raw escape hatch:** `JsonValue`, `Json.parse`, `Json.stringify`, `hostCall(json)`
- **Logging:** `debug(msg)`, `info(msg)`, `warn(msg)`, `error(msg)`, `lastError()`

## Unit Testing (`@sweep/pdk/testing`)

`@sweep/pdk/testing` provides a Node.js WebAssembly test harness (using Node's built-in `node:test` runner) that loads compiled `.wasm` plugins against an in-memory mock host:

```js
import test from "node:test";
import assert from "node:assert/strict";
import { createMockHost, loadSweepPlugin, makePlayer } from "@sweep/pdk/testing";

test("greets new player", async () => {
  const host = createMockHost({ players: [makePlayer({ name: "Notch" })] });
  const plugin = await loadSweepPlugin("./build/my-plugin.wasm", host.handle);
  plugin.sweepInit();
  plugin.sweepEvent({
    event: "connected",
    player: makePlayer({ name: "Notch" }),
    server: "lobby",
    previous: null,
  });
  assert.ok(plugin.hostCalls.some((c) => c.op === "message" && c.player === "Notch"));
});
```

## Building and Loading in Sweep

Add a build script to `package.json` and compile to `.wasm`:

```sh
npx asc assembly/index.ts --config asconfig.json --outFile build/my-plugin.wasm
```

`pdk-ts/examples/` includes three working examples (`hello`, `hub`, and `motd`). To build and test all of them inside `pdk-ts/`:

```sh
cd pdk-ts
npm install
npm test              # builds hello, hub, and motd examples and runs node --test
```

Copy the resulting `.wasm` file (for example `pdk-ts/examples/hello/build/hello.wasm`) into Sweep's `plugins/` folder next to `sweep.toml` and load it live with `plugin load <file.wasm>` (or `plugin reload <name>`, or enable `plugins_auto_reload = true` during development).

## AssemblyScript Limitations

AssemblyScript looks like TypeScript, but compiles ahead-of-time to WebAssembly and is **not** full TypeScript/JavaScript:

- **Strict static types:** Explicit WebAssembly numeric types (`i32`, `i64`, `f64`, `bool`) are used everywhere; `any`, `unknown`, `object` literals (`{ a: 1 }`), and structural duck-typing are not supported. Use `JsonValue.object().setString(...)` for dynamic JSON.
- **No union types (except `T | null` on references):** Primitives like `i32 | null` or `bool | string` are invalid. Nullable numbers use sentinels (`ping < 0` or `onlineKnown: bool`), and `Response.cancel()` accepts `string | null = null`.
- **No capturing closures:** Callbacks passed to `Plugin.register` (or `Array.map`/`filter`) cannot capture local variables from an outer scope; use top-level functions and module-level variables instead.
- **No `try` / `catch`:** Runtime `throw` calls `abort` and traps the Wasm instance. Host helpers return `bool`, `-1`, or `null` on failure and record details in `lastError()`.
- **No `env.*` browser/Node globals:** Do not call `console.log()`, `trace()`, or `Math.random()`, as they emit `env.*` imports that Sweep's sandbox rejects. Use `info`/`warn`/`error`/`debug` for logging and `timeMs()` if you need a seed.
