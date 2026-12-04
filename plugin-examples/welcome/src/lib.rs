//! Example Sweep plugin that greets first-time players and provides `/hello`.

use sweep_pdk::{Command, Event, EventKind, Manifest, Plugin, Response};

struct WelcomePlugin;

impl Plugin for WelcomePlugin {
    fn manifest() -> Manifest {
        Manifest::new("welcome", "0.1.0")
            .events([
                EventKind::Connected,
                EventKind::Command,
                EventKind::TabComplete,
            ])
            .command(Command::new("hello").description("Greet the player and show their server"))
    }

    fn on_event(event: Event) -> Option<Response> {
        match event {
            Event::Connected {
                player, previous, ..
            } => {
                // Only greet on initial network join, not when switching backends.
                if previous.is_none() {
                    let greeting = format!("Welcome to the network, {}!", player.name);
                    if let Err(err) = sweep_pdk::message(&player.name, &greeting) {
                        sweep_pdk::warn!("failed to greet {}: {err}", player.name);
                    }
                }
                None
            }
            Event::Command {
                player, command, ..
            } if command == "hello" => {
                let reply = match player {
                    Some(p) => {
                        let server = p.server.as_deref().unwrap_or("unknown");
                        format!("Hello, {}! You are on {}.", p.name, server)
                    }
                    None => "Only players can use /hello.".to_owned(),
                };
                Some(Response::reply(reply))
            }
            Event::TabComplete { command, .. } if command == "hello" => {
                Some(Response::suggestions(std::iter::empty::<&str>()))
            }
            _ => None,
        }
    }
}

sweep_pdk::plugin!(WelcomePlugin);
