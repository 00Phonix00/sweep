//! Example Sweep plugin that broadcasts periodic announcements on a timer.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use sweep_pdk::{Command, Event, EventKind, Manifest, Plugin, Response};

const INTERVAL_KEY: &str = "interval";
const MESSAGES_KEY: &str = "messages";
const TIMER_ID: &str = "announce";
const ADMIN_PERMISSION: &str = "announcer.admin";
const DEFAULT_INTERVAL_SECS: u64 = 300;

const DEFAULT_MESSAGES: &[&str] = &[
    "&a[Sweep] &fWelcome to the network! Use &e/server &fto switch servers.",
    "&b[Tip] &fRun &e/glist &fto see who is online across the network.",
    "&d[Info] &fNeed help? Ask a staff member in chat.",
];

static TIMER_STARTED: AtomicBool = AtomicBool::new(false);
static NEXT_INDEX: AtomicUsize = AtomicUsize::new(0);

struct AnnouncerPlugin;

fn default_messages() -> Vec<String> {
    DEFAULT_MESSAGES.iter().map(|s| (*s).to_owned()).collect()
}

fn load_interval() -> u64 {
    match sweep_pdk::data_get::<u64>(INTERVAL_KEY) {
        Ok(Some(secs)) => secs.max(1),
        Ok(None) => DEFAULT_INTERVAL_SECS,
        Err(err) => {
            sweep_pdk::warn!("failed to read announcer interval: {err}");
            DEFAULT_INTERVAL_SECS
        }
    }
}

fn load_messages() -> Vec<String> {
    match sweep_pdk::data_get::<Vec<String>>(MESSAGES_KEY) {
        Ok(Some(msgs)) => msgs,
        Ok(None) => default_messages(),
        Err(err) => {
            sweep_pdk::warn!("failed to read announcer messages: {err}");
            default_messages()
        }
    }
}

fn ensure_timer_started() {
    if TIMER_STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let interval = load_interval();
    if let Err(err) = sweep_pdk::schedule_every(TIMER_ID, interval) {
        TIMER_STARTED.store(false, Ordering::Relaxed);
        sweep_pdk::warn!("failed to schedule announcer timer: {err}");
    }
}

fn broadcast_next() {
    let msgs = load_messages();
    if msgs.is_empty() {
        return;
    }
    let idx = NEXT_INDEX.load(Ordering::Relaxed) % msgs.len();
    NEXT_INDEX.store((idx + 1) % msgs.len(), Ordering::Relaxed);
    if let Err(err) = sweep_pdk::broadcast(&msgs[idx]) {
        sweep_pdk::warn!("failed to broadcast announcement: {err}");
    }
}

fn format_list() -> Response {
    let interval = load_interval();
    let msgs = load_messages();
    if msgs.is_empty() {
        return Response::reply(format!(
            "&eAnnouncer interval: &f{interval}s&e. No messages configured."
        ));
    }
    let mut lines = vec![format!(
        "&eAnnouncer interval: &f{interval}s&e ({} message(s)):",
        msgs.len()
    )];
    for (i, msg) in msgs.iter().enumerate() {
        lines.push(format!("&7{}. &r{msg}", i + 1));
    }
    Response::reply(lines.join("\n"))
}

fn handle_command(args: &[String]) -> Response {
    if args.is_empty() || (args.len() == 1 && args[0].eq_ignore_ascii_case("list")) {
        ensure_timer_started();
        return format_list();
    }

    if args[0].eq_ignore_ascii_case("add") && args.len() >= 2 {
        ensure_timer_started();
        let text = args[1..].join(" ");
        let mut msgs = load_messages();
        msgs.push(text);
        return match sweep_pdk::data_set(MESSAGES_KEY, &msgs) {
            Ok(()) => Response::reply(format!("&aAdded announcement #{}.", msgs.len())),
            Err(err) => Response::reply(format!("&cFailed to save messages: {err}")),
        };
    }

    if args[0].eq_ignore_ascii_case("remove") && args.len() == 2 {
        ensure_timer_started();
        let Ok(index) = args[1].parse::<usize>() else {
            return Response::reply("&cInvalid announcement number.");
        };
        let mut msgs = load_messages();
        if index == 0 || index > msgs.len() {
            return Response::reply(format!(
                "&cAnnouncement number must be between 1 and {}.",
                msgs.len()
            ));
        }
        let removed = msgs.remove(index - 1);
        return match sweep_pdk::data_set(MESSAGES_KEY, &msgs) {
            Ok(()) => Response::reply(format!("&aRemoved announcement #{index}: &r{removed}")),
            Err(err) => Response::reply(format!("&cFailed to save messages: {err}")),
        };
    }

    if args[0].eq_ignore_ascii_case("interval") && args.len() == 2 {
        let Ok(secs) = args[1].parse::<u64>() else {
            return Response::reply("&cInvalid interval (expected whole seconds).");
        };
        if secs == 0 {
            return Response::reply("&cInterval must be at least 1 second.");
        }
        if let Err(err) = sweep_pdk::data_set(INTERVAL_KEY, secs) {
            return Response::reply(format!("&cFailed to save interval: {err}"));
        }
        return match sweep_pdk::schedule_every(TIMER_ID, secs) {
            Ok(()) => {
                TIMER_STARTED.store(true, Ordering::Relaxed);
                Response::reply(format!("&aAnnouncement interval set to {secs}s."))
            }
            Err(err) => Response::reply(format!("&cFailed to reschedule timer: {err}")),
        };
    }

    Response::reply("Usage: /announcer [list|add <text>|remove <n>|interval <secs>]")
}

fn handle_tab_complete(args: &[String]) -> Response {
    const SUBCOMMANDS: [&str; 4] = ["list", "add", "remove", "interval"];
    let suggestions: Vec<String> = match args {
        [] => SUBCOMMANDS.into_iter().map(str::to_owned).collect(),
        [partial] => {
            let prefix = partial.to_ascii_lowercase();
            SUBCOMMANDS
                .into_iter()
                .filter(|opt| opt.starts_with(&prefix))
                .map(str::to_owned)
                .collect()
        }
        [sub, partial] if sub.eq_ignore_ascii_case("remove") => {
            let count = load_messages().len();
            (1..=count)
                .map(|i| i.to_string())
                .filter(|s| s.starts_with(partial.as_str()))
                .collect()
        }
        _ => Vec::new(),
    };
    Response::suggestions(suggestions)
}

impl Plugin for AnnouncerPlugin {
    fn manifest() -> Manifest {
        Manifest::new("announcer", "0.1.0")
            .events([
                EventKind::Connected,
                EventKind::Timer,
                EventKind::Command,
                EventKind::TabComplete,
            ])
            .command(
                Command::new("announcer")
                    .description("Manage periodic network announcements")
                    .permission(ADMIN_PERMISSION),
            )
    }

    fn on_event(event: Event) -> Option<Response> {
        match event {
            Event::Connected { .. } => {
                ensure_timer_started();
                None
            }
            Event::Timer { id } if id == TIMER_ID => {
                broadcast_next();
                None
            }
            Event::Command { command, args, .. } if command == "announcer" => {
                Some(handle_command(&args))
            }
            Event::TabComplete { command, args, .. } if command == "announcer" => {
                Some(handle_tab_complete(&args))
            }
            _ => None,
        }
    }
}

sweep_pdk::plugin!(AnnouncerPlugin);
