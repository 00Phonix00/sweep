import {
  Command,
  Event,
  EventKind,
  JsonValue,
  Manifest,
  Plugin,
  Response,
  ServerListResponse,
  dataGet,
  dataSet,
  hasPermission,
  proxyInfo,
  servers,
} from "../../../assembly";

export * from "../../../assembly/exports";

const MAINTENANCE_KEY: string = "maintenance";

function isMaintenance(): bool {
  const val = dataGet(MAINTENANCE_KEY);
  return val.isBool() && val.asBool(false);
}

export function manifest(): Manifest {
  return new Manifest("motd", "0.1.0")
    .events([
      EventKind.ServerList,
      EventKind.Login,
      EventKind.Command,
      EventKind.TabComplete,
    ])
    .command(
      new Command("maintenance")
        .description("Toggle server maintenance mode")
        .permission("motd.admin")
    );
}

export function onEvent(e: Event): Response | null {
  switch (e.kind) {
    case EventKind.ServerList: {
      if (isMaintenance()) {
        return Response.serverList(
          new ServerListResponse()
            .motd("&c&lMaintenance Mode\n&7We will be back shortly!")
            .versionName("&cMaintenance")
            .versionProtocol(-1)
            .players(["&cServer is under maintenance"])
        );
      }

      const info = proxyInfo();
      const online = info !== null ? info.online : 0;
      const max = info !== null ? info.max : 100;
      const hover = new Array<string>();
      hover.push("&b&lSweep Network");
      const list = servers();
      for (let i = 0; i < list.length; i++) {
        const s = list[i];
        const dot = s.onlineKnown ? (s.online ? "&a●" : "&c●") : "&7●";
        hover.push(dot + " &f" + s.name + " &7(" + s.players.toString() + ")");
      }

      return Response.serverList(
        new ServerListResponse()
          .motd("&b&lSweep Network &7— &a" + online.toString() + "/" + max.toString() + " online\n&7Play today!")
          .online(online)
          .max(max)
          .players(hover)
      );
    }

    case EventKind.Login: {
      const p = e.player;
      if (p !== null && isMaintenance() && !hasPermission(p.name, "motd.bypass")) {
        return Response.deny("&cThe network is currently under maintenance.");
      }
      return null;
    }

    case EventKind.Command: {
      if (e.command != "maintenance") {
        return null;
      }
      if (e.args.length == 0 || e.args[0] == "status") {
        return Response.reply(
          isMaintenance()
            ? "&eMaintenance mode is currently &cON&e."
            : "&eMaintenance mode is currently &aOFF&e."
        );
      }
      const arg = e.args[0].toLowerCase();
      if (arg == "on") {
        dataSet(MAINTENANCE_KEY, JsonValue.bool(true));
        return Response.reply("&cMaintenance mode enabled.");
      }
      if (arg == "off") {
        dataSet(MAINTENANCE_KEY, JsonValue.bool(false));
        return Response.reply("&aMaintenance mode disabled.");
      }
      return Response.reply("&cUsage: /maintenance <on|off|status>");
    }

    case EventKind.TabComplete: {
      if (e.command != "maintenance" || e.args.length > 1) {
        return null;
      }
      const prefix = e.args.length == 1 ? e.args[0].toLowerCase() : "";
      const options: Array<string> = ["on", "off", "status"];
      const matches = new Array<string>();
      for (let i = 0; i < options.length; i++) {
        if (options[i].startsWith(prefix)) {
          matches.push(options[i]);
        }
      }
      return Response.suggestions(matches);
    }

    default:
      return null;
  }
}

Plugin.register(manifest, onEvent);
