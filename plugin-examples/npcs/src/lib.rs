//! Proxy-side NPCs with dynamic holograms, click actions, and `/npc` management (API 1.7).

mod config;
mod logic;

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use sweep_pdk::{
    Command, Event, EventKind, Manifest, NpcUpdate, Player, Plugin, Response, ServerInfo,
};

use crate::config::{ActionKind, Config, DEFAULT_CONFIG_TOML, NpcEntry, NpcSource, merge_npcs};
use crate::logic::{
    ClickAction, NpcCommand, build_in_game_npc, check_and_record_cooldown, decide_click_action,
    hologram_target, parse_npc_command, render_hologram, to_pdk_npc, uses_dynamic_placeholders,
};

const PLUGIN_NAME: &str = "npcs";
const PLUGIN_VERSION: &str = "0.1.0";
const ADMIN_PERMISSION: &str = "npcs.admin";
const STORED_NPCS_KEY: &str = "npcs";
const REFRESH_TIMER_ID: &str = "npc_refresh";

static STATE: Mutex<Option<PluginState>> = Mutex::new(None);

struct PluginState {
    initialized: bool,
    config: Config,
    stored_npcs: BTreeMap<String, NpcEntry>,
    active_npcs: BTreeMap<String, (NpcEntry, NpcSource)>,
    last_holograms: HashMap<String, Vec<String>>,
    last_clicks: HashMap<String, u64>,
    refresh_timer_active: bool,
}

impl PluginState {
    fn new() -> Self {
        Self {
            initialized: false,
            config: Config::default(),
            stored_npcs: BTreeMap::new(),
            active_npcs: BTreeMap::new(),
            last_holograms: HashMap::new(),
            last_clicks: HashMap::new(),
            refresh_timer_active: false,
        }
    }
}

struct NpcsPlugin;

impl Plugin for NpcsPlugin {
    fn manifest() -> Manifest {
        Manifest::new(PLUGIN_NAME, PLUGIN_VERSION)
            .console(true)
            .events([
                EventKind::Enable,
                EventKind::Connected,
                EventKind::Disconnect,
                EventKind::NpcClick,
                EventKind::Timer,
                EventKind::Command,
                EventKind::TabComplete,
            ])
            .command(
                Command::new("npc")
                    .description("Manage proxy-side NPCs")
                    .permission(ADMIN_PERMISSION),
            )
    }

    fn on_event(event: Event) -> Option<Response> {
        match event {
            Event::Enable { .. } | Event::Connected { .. } => {
                with_state(ensure_initialized);
                None
            }
            Event::Disconnect { player } => {
                with_state(|state| {
                    state.last_clicks.remove(&player.uuid);
                });
                None
            }
            Event::NpcClick { player, id, .. } => {
                on_npc_click(&player, &id);
                None
            }
            Event::Timer { id } if id == REFRESH_TIMER_ID => {
                on_refresh_timer();
                None
            }
            Event::Command {
                player,
                command,
                args,
            } if command == "npc" => Some(on_command(player.as_ref(), &args)),
            Event::TabComplete { command, args, .. } if command == "npc" => {
                Some(on_tab_complete(&args))
            }
            _ => None,
        }
    }
}

sweep_pdk::plugin!(NpcsPlugin);

fn with_state<R>(f: impl FnOnce(&mut PluginState) -> R) -> R {
    let mut guard = match STATE.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    let state = guard.get_or_insert_with(PluginState::new);
    f(state)
}

fn fetch_servers() -> Vec<ServerInfo> {
    match sweep_pdk::servers() {
        Ok(list) => list,
        Err(err) => {
            sweep_pdk::warn!("failed to query servers: {err}");
            Vec::new()
        }
    }
}

fn load_stored_npcs() -> BTreeMap<String, NpcEntry> {
    match sweep_pdk::data_get::<BTreeMap<String, NpcEntry>>(STORED_NPCS_KEY) {
        Ok(Some(map)) => map,
        Ok(None) => BTreeMap::new(),
        Err(err) => {
            sweep_pdk::warn!("failed to read saved NPCs from data store: {err}");
            BTreeMap::new()
        }
    }
}

fn save_stored_npcs(stored: &BTreeMap<String, NpcEntry>) {
    if let Err(err) = sweep_pdk::data_set(STORED_NPCS_KEY, stored) {
        sweep_pdk::warn!("failed to save NPCs to data store: {err}");
    }
}

fn sync_refresh_timer(state: &mut PluginState) {
    let needs_timer = state
        .active_npcs
        .values()
        .any(|(entry, _)| uses_dynamic_placeholders(&entry.hologram));
    if needs_timer && !state.refresh_timer_active {
        let secs = state.config.clamped_refresh_secs();
        match sweep_pdk::schedule_every(REFRESH_TIMER_ID, secs) {
            Ok(()) => state.refresh_timer_active = true,
            Err(err) => sweep_pdk::warn!("failed to schedule NPC refresh timer ({secs}s): {err}"),
        }
    } else if !needs_timer && state.refresh_timer_active {
        if let Err(err) = sweep_pdk::cancel(REFRESH_TIMER_ID) {
            sweep_pdk::warn!("failed to cancel NPC refresh timer: {err}");
        }
        state.refresh_timer_active = false;
    }
}

fn spawn_all_npcs(state: &mut PluginState) {
    let servers = fetch_servers();
    state.last_holograms.clear();
    for (id, (entry, _)) in &state.active_npcs {
        let target = hologram_target(entry);
        let rendered = render_hologram(&entry.hologram, Some(target), &servers, &state.config);
        let npc = to_pdk_npc(id, entry, rendered.clone());
        match sweep_pdk::npc_create(&npc) {
            Ok(()) => {
                state.last_holograms.insert(id.clone(), rendered);
            }
            Err(err) => sweep_pdk::warn!("failed to create NPC `{id}`: {err}"),
        }
    }
    sync_refresh_timer(state);
}

fn ensure_initialized(state: &mut PluginState) {
    if state.initialized {
        return;
    }
    state.initialized = true;
    state.config = match sweep_pdk::config::<Config>(DEFAULT_CONFIG_TOML) {
        Ok(cfg) => cfg,
        Err(err) => {
            sweep_pdk::warn!("failed to load npcs.toml, using default config: {err}");
            Config::default()
        }
    };
    state.stored_npcs = load_stored_npcs();
    state.active_npcs = merge_npcs(&state.config.npc, &state.stored_npcs);
    spawn_all_npcs(state);
}

fn on_refresh_timer() {
    with_state(|state| {
        ensure_initialized(state);

        let dynamic_ids: Vec<String> = state
            .active_npcs
            .iter()
            .filter(|(_, (entry, _))| uses_dynamic_placeholders(&entry.hologram))
            .map(|(id, _)| id.clone())
            .collect();

        if dynamic_ids.is_empty() {
            // Also cleans up a timer left over across a plugin instance restart.
            state.refresh_timer_active = true;
            sync_refresh_timer(state);
            return;
        }

        let servers = fetch_servers();
        for id in dynamic_ids {
            let Some((entry, _)) = state.active_npcs.get(&id) else {
                continue;
            };
            let target = hologram_target(entry);
            let rendered = render_hologram(&entry.hologram, Some(target), &servers, &state.config);
            if state.last_holograms.get(&id) == Some(&rendered) {
                continue;
            }
            let update = NpcUpdate::new(&id).hologram(rendered.clone());
            match sweep_pdk::npc_update(&update) {
                Ok(true) => {
                    state.last_holograms.insert(id, rendered);
                }
                Ok(false) => {
                    sweep_pdk::warn!("NPC `{id}` missing on proxy during hologram refresh");
                }
                Err(err) => {
                    sweep_pdk::warn!("failed to update hologram for NPC `{id}`: {err}");
                }
            }
        }
    });
}

fn on_npc_click(player: &Player, id: &str) {
    let now_ms = sweep_pdk::time_ms().ok();
    let action = with_state(|state| {
        ensure_initialized(state);
        let Some((entry, _)) = state.active_npcs.get(id) else {
            return ClickAction::None;
        };
        if let Some(now) = now_ms
            && !check_and_record_cooldown(
                &mut state.last_clicks,
                &player.uuid,
                now,
                state.config.click_cooldown_ms,
            )
        {
            return ClickAction::None;
        }
        decide_click_action(entry, &player.name)
    });

    match action {
        ClickAction::None => {}
        ClickAction::SendServer(target) => {
            if let Err(err) = sweep_pdk::send(&player.uuid, &target) {
                sweep_pdk::warn!(
                    "failed to send {} to `{target}` from NPC `{id}`: {err}",
                    player.name
                );
            }
        }
        ClickAction::Message(text) => {
            if let Err(err) = sweep_pdk::message(&player.uuid, &text) {
                sweep_pdk::warn!("failed to message {} from NPC `{id}`: {err}", player.name);
            }
        }
        ClickAction::ConsoleCommand(cmd) => {
            if let Err(err) = sweep_pdk::console(&cmd) {
                sweep_pdk::warn!("failed to execute console command `{cmd}` for NPC `{id}`: {err}");
            }
        }
    }
}

fn on_command(player: Option<&Player>, args: &[String]) -> Response {
    let parsed = match parse_npc_command(args) {
        Ok(cmd) => cmd,
        Err(msg) => return Response::reply(msg),
    };

    with_state(|state| {
        ensure_initialized(state);
        match parsed {
            NpcCommand::Create { id, target } => cmd_create(state, player, &id, &target),
            NpcCommand::Remove { id } => cmd_remove(state, &id),
            NpcCommand::List => cmd_list(state),
            NpcCommand::Skin { id, player: skin } => cmd_skin(state, &id, &skin),
            NpcCommand::Reload => cmd_reload(state),
        }
    })
}

fn cmd_create(
    state: &mut PluginState,
    player: Option<&Player>,
    id: &str,
    target: &str,
) -> Response {
    let Some(sender) = player else {
        return Response::reply("Only players can use /npc create (needs your position).");
    };
    let pos = match sweep_pdk::player_position(&sender.uuid) {
        Ok(Some(pos)) => pos,
        Ok(None) => {
            return Response::reply(
                "&cYour position is not known yet. Move slightly and try again.",
            );
        }
        Err(err) => {
            return Response::reply(format!("&cFailed to read your position: {err}"));
        }
    };

    let entry = build_in_game_npc(id, target, &pos);
    let servers = fetch_servers();
    let rendered = render_hologram(&entry.hologram, Some(target), &servers, &state.config);
    let pdk_npc = to_pdk_npc(id, &entry, rendered.clone());

    if let Err(err) = sweep_pdk::npc_create(&pdk_npc) {
        return Response::reply(format!("&cFailed to create NPC `{id}`: {err}"));
    }

    state.stored_npcs.insert(id.to_owned(), entry.clone());
    save_stored_npcs(&state.stored_npcs);
    state
        .active_npcs
        .insert(id.to_owned(), (entry, NpcSource::Saved));
    state.last_holograms.insert(id.to_owned(), rendered);
    sync_refresh_timer(state);

    Response::reply(format!(
        "&aCreated NPC &f{id} &aon &f{} &a({:.1}, {:.1}, {:.1}) -> &f{target}&a.",
        pos.server, pos.x, pos.y, pos.z
    ))
}

fn cmd_remove(state: &mut PluginState, id: &str) -> Response {
    let removed_active = state.active_npcs.remove(id).is_some();
    state.last_holograms.remove(id);
    let removed_stored = state.stored_npcs.remove(id).is_some();
    if removed_stored {
        save_stored_npcs(&state.stored_npcs);
    }

    let removed_host = match sweep_pdk::npc_remove(id) {
        Ok(ok) => ok,
        Err(err) => return Response::reply(format!("&cFailed to remove NPC `{id}`: {err}")),
    };

    sync_refresh_timer(state);

    if !removed_active && !removed_stored && !removed_host {
        return Response::reply(format!("&cUnknown NPC '&f{id}&c'."));
    }

    if state.config.npc.contains_key(id) {
        Response::reply(format!(
            "&aRemoved NPC &f{id}&a. &7(Note: `{id}` is also in plugins/npcs.toml and will return on reload unless removed there.)"
        ))
    } else {
        Response::reply(format!("&aRemoved NPC &f{id}&a."))
    }
}

fn describe_action(entry: &NpcEntry) -> String {
    match entry.action {
        Some(ActionKind::Server) => {
            format!("server:{}", entry.target.as_deref().unwrap_or("?"))
        }
        Some(ActionKind::Message) => "message".to_owned(),
        Some(ActionKind::Command) => "command".to_owned(),
        None => "none".to_owned(),
    }
}

fn cmd_list(state: &PluginState) -> Response {
    if state.active_npcs.is_empty() {
        return Response::reply("&7No NPCs configured.");
    }
    let mut lines = vec![format!("&eNPCs ({}):", state.active_npcs.len())];
    for (id, (entry, source)) in &state.active_npcs {
        let src_tag = match source {
            NpcSource::Config => "config",
            NpcSource::Saved => "saved",
        };
        let world_suffix = entry
            .world
            .as_deref()
            .map(|w| format!(" ({w})"))
            .unwrap_or_default();
        lines.push(format!(
            "&7- &f{id} &8[{src_tag}] &7on &b{}{world_suffix} &7at &f{:.1}, {:.1}, {:.1} &8({})",
            entry.server,
            entry.x,
            entry.y,
            entry.z,
            describe_action(entry)
        ));
    }
    Response::reply(lines.join("\n"))
}

fn cmd_skin(state: &mut PluginState, id: &str, player_name: &str) -> Response {
    let Some((mut entry, _)) = state.active_npcs.get(id).cloned() else {
        return Response::reply(format!("&cUnknown NPC '&f{id}&c'."));
    };

    let update = NpcUpdate::new(id).skin_player(player_name);
    match sweep_pdk::npc_update(&update) {
        Ok(true) => {}
        Ok(false) => return Response::reply(format!("&cUnknown NPC '&f{id}&c'.")),
        Err(err) => {
            return Response::reply(format!("&cFailed to update skin for `{id}`: {err}"));
        }
    }

    entry.skin = None;
    entry.skin_player = Some(player_name.to_owned());
    state.stored_npcs.insert(id.to_owned(), entry.clone());
    save_stored_npcs(&state.stored_npcs);
    state
        .active_npcs
        .insert(id.to_owned(), (entry, NpcSource::Saved));

    Response::reply(format!(
        "&aUpdated skin of NPC &f{id} &ato &f{player_name}&a."
    ))
}

fn cmd_reload(state: &mut PluginState) -> Response {
    let new_cfg = match sweep_pdk::config::<Config>(DEFAULT_CONFIG_TOML) {
        Ok(cfg) => cfg,
        Err(err) => {
            sweep_pdk::warn!("failed to reload npcs.toml, keeping previous config: {err}");
            return Response::reply(format!(
                "&cFailed to reload npcs.toml: {err}. Keeping previous config."
            ));
        }
    };

    let old_ids: Vec<String> = state.active_npcs.keys().cloned().collect();
    state.config = new_cfg;
    state.initialized = true;
    state.stored_npcs = load_stored_npcs();
    state.active_npcs = merge_npcs(&state.config.npc, &state.stored_npcs);

    for id in old_ids {
        if !state.active_npcs.contains_key(&id) {
            let _ = sweep_pdk::npc_remove(&id);
        }
    }

    // Re-sync refresh timer period in case `refresh_secs` changed.
    if state.refresh_timer_active {
        let _ = sweep_pdk::cancel(REFRESH_TIMER_ID);
        state.refresh_timer_active = false;
    }

    spawn_all_npcs(state);

    Response::reply(format!(
        "&aReloaded NPCs &7(total: {}, config: {}, saved: {}).",
        state.active_npcs.len(),
        state.config.npc.len(),
        state.stored_npcs.len()
    ))
}

fn filter_prefix<'a>(items: impl IntoIterator<Item = &'a str>, prefix: &str) -> Vec<String> {
    let lower = prefix.to_ascii_lowercase();
    items
        .into_iter()
        .filter(|item| item.to_ascii_lowercase().starts_with(&lower))
        .map(str::to_owned)
        .collect()
}

fn on_tab_complete(args: &[String]) -> Response {
    let prefix = args.last().map(String::as_str).unwrap_or("");
    if args.len() <= 1 {
        return Response::suggestions(filter_prefix(
            ["create", "remove", "list", "skin", "reload"],
            prefix,
        ));
    }

    let sub = args[0].to_ascii_lowercase();
    if args.len() == 2 && (sub == "remove" || sub == "skin") {
        let ids: Vec<String> = with_state(|state| {
            ensure_initialized(state);
            state.active_npcs.keys().cloned().collect()
        });
        return Response::suggestions(filter_prefix(ids.iter().map(String::as_str), prefix));
    }

    if args.len() == 3 && sub == "create" {
        let servers = fetch_servers();
        return Response::suggestions(filter_prefix(
            servers.iter().map(|s| s.name.as_str()),
            prefix,
        ));
    }

    if args.len() == 3 && sub == "skin" {
        let players = sweep_pdk::players().unwrap_or_default();
        return Response::suggestions(filter_prefix(
            players.iter().map(|p| p.name.as_str()),
            prefix,
        ));
    }

    Response::suggestions(Vec::<String>::new())
}
