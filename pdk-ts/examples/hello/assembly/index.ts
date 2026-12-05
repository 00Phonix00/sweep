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
} from "../../../assembly";

export * from "../../../assembly/exports";

const BANNED_WORD: string = "badword";
const COUNTER_KEY: string = "count";
const TIMER_ID: string = "hello_tick";

let timerStarted: bool = false;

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

export function onEvent(e: Event): Response | null {
  switch (e.kind) {
    case EventKind.Connected: {
      const p = e.player;
      if (p !== null && e.previous === null) {
        if (!message(p.name, "&aWelcome to the network, " + p.name + "!")) {
          warn("failed to greet " + p.name);
        }
      }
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
