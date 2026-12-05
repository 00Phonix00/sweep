import {
  Command,
  EnableReason,
  Event,
  EventKind,
  Manifest,
  Plugin,
  Response,
  config,
  info,
  send,
  servers,
} from "../../../assembly";

export * from "../../../assembly/exports";

const DEFAULT_CONFIG: string =
  'lobby = "lobby"\nalready_there = "&eYou are already on the lobby server."\nsending = "&aSending you to %server%..."\n';

let lobbyServer: string = "lobby";
let alreadyThereMsg: string = "&eYou are already on the lobby server.";
let sendingMsg: string = "&aSending you to %server%...";

function loadConfig(): void {
  const cfg = config(DEFAULT_CONFIG);
  if (cfg.isObject()) {
    lobbyServer = cfg.getStringOr("lobby", lobbyServer);
    alreadyThereMsg = cfg.getStringOr("already_there", alreadyThereMsg);
    sendingMsg = cfg.getStringOr("sending", sendingMsg);
  }
}

export function manifest(): Manifest {
  return new Manifest("hub", "0.1.0")
    .events([EventKind.Enable, EventKind.Command, EventKind.Kicked])
    .command(
      new Command("hub")
        .description("Return to the lobby server")
        .permission("hub.use")
    );
}

export function onEvent(e: Event): Response | null {
  switch (e.kind) {
    case EventKind.Enable: {
      loadConfig();
      if (e.enableReason == EnableReason.Reload) {
        info("hub config reloaded (lobby=" + lobbyServer + ")");
      } else {
        info("hub enabled (lobby=" + lobbyServer + ")");
      }
      return null;
    }

    case EventKind.Command: {
      if (e.command != "hub") {
        return null;
      }
      const p = e.player;
      if (p === null) {
        return Response.reply("Only players can use /hub.");
      }
      if (p.server !== null && p.server! == lobbyServer) {
        return Response.reply(alreadyThereMsg);
      }

      // Check that the configured lobby is online if known.
      const list = servers();
      for (let i = 0; i < list.length; i++) {
        if (list[i].name == lobbyServer && list[i].onlineKnown && !list[i].online) {
          return Response.reply("&cThe lobby server is currently offline.");
        }
      }

      if (!send(p.name, lobbyServer)) {
        return Response.reply("&cCould not send you to " + lobbyServer + ".");
      }
      return Response.reply(sendingMsg.replaceAll("%server%", lobbyServer));
    }

    case EventKind.Kicked: {
      if (e.server != lobbyServer && e.fallback === null) {
        return Response.fallback(lobbyServer);
      }
      return null;
    }

    default:
      return null;
  }
}

Plugin.register(manifest, onEvent);
