//! Rust Plugin Development Kit (`sweep-pdk`) for Sweep WebAssembly plugins.
//!
//! Implements the Sweep plugin ABI (version 1, API 1.11) documented in `docs/plugins.md`.
//!
//! # Quick start
//!
//! ```ignore
//! use sweep_pdk::{Command, Event, EventKind, Manifest, Plugin, Response};
//!
//! struct MyPlugin;
//!
//! impl Plugin for MyPlugin {
//!     fn manifest() -> Manifest {
//!         Manifest::new("my-plugin", "0.1.0")
//!             .event(EventKind::Connected)
//!             .command(Command::new("hi").description("Say hi"))
//!     }
//!
//!     fn on_event(event: Event) -> Option<Response> {
//!         match event {
//!             Event::Connected { player, .. } => {
//!                 let _ = sweep_pdk::message(&player.name, "&aHi!");
//!                 None
//!             }
//!             _ => None,
//!         }
//!     }
//! }
//!
//! sweep_pdk::plugin!(MyPlugin);
//! ```

pub mod abi;
pub mod base64;
pub mod host;
pub mod hud;
pub mod npc;
#[cfg(not(target_arch = "wasm32"))]
pub mod testing;
pub mod types;
pub mod ui;

pub use abi::{
    ABI_VERSION, API_VERSION, Error, LogLevel, host_call, log, pack_ptr, sweep_alloc, sweep_free,
    unpack_ptr,
};
pub use base64::{decode as base64_decode, encode as base64_encode};
pub use host::{
    AnticheatInfo, ClickAction, ClickEvent, HoverContent, HttpRequest, MessageFilter, ProxyInfo,
    TextComponent, anticheat_exempt, anticheat_info, anticheat_reset, broadcast,
    broadcast_component, call, call_raw, cancel, config, console, data_delete, data_get, data_keys,
    data_set, emit, has_permission, http, is_vanished, kick, log_debug, log_error, log_info,
    log_warn, login_decision, message, message_component, message_component_with,
    message_permission, message_server, message_with, perm_user_group_add, perm_user_group_remove,
    perm_user_set, perm_user_unset, player, players, plugin_message, proxy_info, schedule_after,
    schedule_after_ms, schedule_every, schedule_every_ms, send, servers, time_ms, transfer, vanish,
};
pub use hud::{
    Animation, BarColor, BarStyle, BossBarUpdate, HudSettings, NameTagColor, NameTagUpdate, Order,
    Patch, SidebarUpdate, TabUpdate, bossbar, hud_settings, nametag, sidebar, tab, tab_global,
};
pub use npc::{
    Npc, NpcSkin, NpcUpdate, Position, npc_create, npc_list, npc_remove, npc_update,
    player_position,
};
pub use serde_json;
pub use types::{
    BedrockInfo, Cancel, ClickType, Command, DisableReason, EnableReason, Event, EventKind,
    Manifest, MessageSide, NpcClick, Player, Response, ServerInfo, ServerListResponse,
};
pub use ui::{
    Menu, MenuItem, Sound, SoundCategory, Title, actionbar, clear_title, gui_close, gui_open,
    gui_set, sound, stop_sound, title,
};

/// Trait implemented by Sweep plugins using [`plugin!`].
pub trait Plugin {
    /// Returns the plugin's manifest (called once during `sweep_init`).
    fn manifest() -> Manifest;

    /// Handles a subscribed event or registered command (called during `sweep_event`).
    fn on_event(event: Event) -> Option<Response>;
}

#[doc(hidden)]
pub mod __internal {
    use crate::abi::{into_packed_bytes, sweep_alloc, sweep_free};
    use crate::host::log_error;
    use crate::types::{Event, Manifest, Response};

    pub fn alloc(len: i32) -> i32 {
        sweep_alloc(len)
    }

    pub fn free(ptr: i32, len: i32) {
        sweep_free(ptr, len)
    }

    pub fn init(manifest: Manifest) -> i64 {
        match serde_json::to_vec(&manifest) {
            Ok(bytes) => into_packed_bytes(bytes),
            Err(err) => {
                log_error(&format!("failed to serialize plugin manifest: {err}"));
                0
            }
        }
    }

    pub fn event<F>(ptr: i32, len: i32, handler: F) -> i64
    where
        F: FnOnce(Event) -> Option<Response>,
    {
        if ptr == 0 || len <= 0 {
            return 0;
        }
        // SAFETY: Sweep allocated `(ptr, len)` via `sweep_alloc` and keeps it valid
        // until after `sweep_event` returns (Sweep calls `sweep_free` afterwards).
        let input =
            unsafe { core::slice::from_raw_parts(ptr as u32 as usize as *const u8, len as usize) };
        let event: Event = match serde_json::from_slice(input) {
            Ok(ev) => ev,
            Err(err) => {
                log_error(&format!("failed to deserialize event payload: {err}"));
                return 0;
            }
        };

        let Some(response) = handler(event) else {
            return 0;
        };

        match serde_json::to_vec(&response) {
            Ok(bytes) => into_packed_bytes(bytes),
            Err(err) => {
                log_error(&format!("failed to serialize event response: {err}"));
                0
            }
        }
    }
}

/// Generates the required WebAssembly exports for a Sweep plugin.
///
/// Accepts either a type implementing [`Plugin`] (`sweep_pdk::plugin!(MyPlugin);`)
/// or a `(manifest_fn, on_event_fn)` pair (`sweep_pdk::plugin!(manifest, on_event);`).
#[macro_export]
macro_rules! plugin {
    ($plugin_ty:ty) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn sweep_init() -> i64 {
            $crate::__internal::init(<$plugin_ty as $crate::Plugin>::manifest())
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn sweep_event(ptr: i32, len: i32) -> i64 {
            $crate::__internal::event(ptr, len, <$plugin_ty as $crate::Plugin>::on_event)
        }
    };
    ($manifest_fn:path, $event_fn:path) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn sweep_init() -> i64 {
            $crate::__internal::init($manifest_fn())
        }

        #[unsafe(no_mangle)]
        pub extern "C" fn sweep_event(ptr: i32, len: i32) -> i64 {
            $crate::__internal::event(ptr, len, $event_fn)
        }
    };
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn pack_and_unpack_ptr_roundtrip() {
        assert_eq!(unpack_ptr(0), None);
        assert_eq!(pack_ptr(core::ptr::null(), 0), 0);

        let raw_ptr = 0x8000_1234usize as *const u8;
        let packed = pack_ptr(raw_ptr, 256);
        let (ptr, len) = unpack_ptr(packed).expect("non-zero packed ptr");
        assert_eq!(ptr as usize, 0x8000_1234);
        assert_eq!(len, 256);
    }

    #[test]
    fn manifest_serializes_to_abi_shape() {
        let manifest = Manifest::new("welcome", "1.0.0")
            .events([EventKind::Connected, EventKind::Command])
            .command(
                Command::new("hello")
                    .description("Say hello")
                    .permission("welcome.hello"),
            )
            .command(Command::new("open"));

        let value = serde_json::to_value(&manifest).expect("serialize manifest");
        assert_eq!(
            value,
            json!({
                "abi": 1,
                "name": "welcome",
                "version": "1.0.0",
                "events": ["connected", "command"],
                "commands": [
                    {
                        "name": "hello",
                        "description": "Say hello",
                        "permission": "welcome.hello"
                    },
                    {
                        "name": "open"
                    }
                ]
            })
        );
    }

    #[test]
    fn events_deserialize_all_documented_variants() {
        let player_json = json!({
            "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5",
            "name": "Notch",
            "ip": "203.0.113.7",
            "server": "lobby",
            "protocol": 774
        });
        let joining_player_json = json!({
            "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5",
            "name": "Notch",
            "ip": "203.0.113.7",
            "server": null,
            "protocol": 774
        });

        let cases = [
            json!({ "event": "login", "player": joining_player_json }),
            json!({ "event": "choose_server", "player": joining_player_json, "server": "lobby" }),
            json!({ "event": "switch", "player": player_json, "from": "lobby", "to": "survival" }),
            json!({
                "event": "kicked",
                "player": player_json,
                "server": "survival",
                "reason": "Restarting",
                "fallback": "lobby"
            }),
            json!({
                "event": "connected",
                "player": player_json,
                "server": "lobby",
                "previous": null
            }),
            json!({ "event": "disconnect", "player": player_json }),
            json!({ "event": "command", "player": null, "command": "maintenance", "args": ["on"] }),
            json!({ "event": "tab_complete", "player": player_json, "command": "maintenance", "args": [""] }),
            json!({ "event": "chat", "player": player_json, "message": "hello world" }),
            json!({
                "event": "plugin_message",
                "player": player_json,
                "channel": "myplugin:main",
                "data": "AQID",
                "from": "client"
            }),
            json!({ "event": "timer", "id": "announce" }),
            json!({
                "event": "http_response",
                "id": 7,
                "status": 200,
                "body": "{\"status\":\"ok\"}",
                "error": null
            }),
            json!({
                "event": "http_response",
                "id": 8,
                "status": 0,
                "body": "",
                "error": "timed out"
            }),
            json!({
                "event": "gui_click",
                "player": player_json,
                "id": "main",
                "slot": 13,
                "click": "left"
            }),
            json!({
                "event": "gui_click",
                "player": player_json,
                "id": "main",
                "slot": 4,
                "click": "number_key",
                "key": 2
            }),
            json!({
                "event": "gui_close",
                "player": player_json,
                "id": "main",
                "reason": "player"
            }),
            json!({
                "event": "server_list",
                "address": "1.2.3.4",
                "protocol": 774,
                "host": "play.example.com"
            }),
            json!({
                "event": "npc_click",
                "player": player_json,
                "id": "survival",
                "click": "right",
                "sneaking": false
            }),
            json!({
                "event": "enable",
                "reason": "startup"
            }),
        ];

        for case in cases {
            let parsed: Event = serde_json::from_value(case).expect("deserialize event");
            let reserialized: Value = serde_json::to_value(&parsed).expect("reserialize event");
            assert!(reserialized.get("event").is_some());
        }
    }

    #[test]
    fn response_builders_omit_unset_fields() {
        assert_eq!(serde_json::to_value(Response::new()).unwrap(), json!({}));
        assert_eq!(
            serde_json::to_value(Response::deny("&cClosed")).unwrap(),
            json!({ "deny": "&cClosed" })
        );
        assert_eq!(
            serde_json::to_value(Response::hold(4000)).unwrap(),
            json!({ "hold": 4000 })
        );
        assert_eq!(
            serde_json::to_value(Response::new().with_hold(2500)).unwrap(),
            json!({ "hold": 2500 })
        );
        assert_eq!(
            serde_json::to_value(Response::reply("ok")).unwrap(),
            json!({ "reply": "ok" })
        );
        assert_eq!(
            serde_json::to_value(Response::suggestions(["on", "off"])).unwrap(),
            json!({ "suggestions": ["on", "off"] })
        );
    }

    #[test]
    fn server_info_deserializes_nullable_online() {
        let info: ServerInfo = serde_json::from_value(json!({
            "name": "lobby",
            "address": "127.0.0.1:30066",
            "online": null,
            "players": 3
        }))
        .expect("deserialize server info");
        assert_eq!(info.online, None);
        assert_eq!(info.players, 3);
    }

    #[test]
    fn manifest_v1_1_fields_serialize_when_present() {
        let manifest = Manifest::new("bridge", "1.1.0")
            .events([EventKind::Chat, EventKind::PluginMessage, EventKind::Timer])
            .channel("myplugin:main")
            .channels(["other:sub/path"])
            .console(true);

        let value = serde_json::to_value(&manifest).expect("serialize manifest");
        assert_eq!(
            value,
            json!({
                "abi": 1,
                "name": "bridge",
                "version": "1.1.0",
                "events": ["chat", "plugin_message", "timer"],
                "commands": [],
                "channels": ["myplugin:main", "other:sub/path"],
                "console": true
            })
        );
    }

    #[test]
    fn player_deserializes_with_and_without_v1_2_fields() {
        let legacy: Player = serde_json::from_value(json!({
            "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5",
            "name": "Notch",
            "ip": "203.0.113.7",
            "server": "lobby",
            "protocol": 774
        }))
        .expect("deserialize legacy player");
        assert_eq!(legacy.ping, None);
        assert_eq!(legacy.group, "");
        assert_eq!(legacy.prefix, None);
        assert_eq!(legacy.suffix, None);
        assert_eq!(legacy.weight, 0);

        let full: Player = serde_json::from_value(json!({
            "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5",
            "name": "Notch",
            "ip": "203.0.113.7",
            "server": "lobby",
            "protocol": 774,
            "ping": 23,
            "group": "admin",
            "prefix": "&c[Admin] ",
            "suffix": null,
            "weight": 100
        }))
        .expect("deserialize v1.2 player");
        assert_eq!(full.ping, Some(23));
        assert_eq!(full.group, "admin");
        assert_eq!(full.prefix.as_deref(), Some("&c[Admin] "));
        assert_eq!(full.suffix, None);
        assert_eq!(full.weight, 100);

        let nullable_ping: Player = serde_json::from_value(json!({
            "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5",
            "name": "Notch",
            "ip": "203.0.113.7",
            "server": null,
            "protocol": 774,
            "ping": null,
            "group": "default",
            "prefix": null,
            "suffix": null,
            "weight": 0
        }))
        .expect("deserialize v1.2 player with null ping");
        assert_eq!(nullable_ping.server, None);
        assert_eq!(nullable_ping.ping, None);
        assert_eq!(nullable_ping.group, "default");
    }

    #[test]
    fn base64_encode_and_decode_roundtrip_and_errors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_decode("").unwrap(), b"");

        let vectors: &[(&[u8], &str)] = &[
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
        ];
        for &(raw, expected) in vectors {
            assert_eq!(base64_encode(raw), expected);
            assert_eq!(base64_decode(expected).unwrap(), raw);
        }

        let all_bytes: Vec<u8> = (0..=255).collect();
        let encoded = base64_encode(&all_bytes);
        assert_eq!(base64_decode(&encoded).unwrap(), all_bytes);

        for bad in ["abc", "ab=d", "a===", "Zg=a", "Zm9=", "Zg?=", "===="] {
            assert!(
                matches!(base64_decode(bad), Err(Error::Base64(_))),
                "expected base64 error for `{bad}`"
            );
        }
    }

    #[test]
    fn manifest_v1_3_http_and_event_parsing() {
        let manifest = Manifest::new("antivpn", "0.1.0")
            .events([EventKind::Login, EventKind::HttpResponse])
            .http(["proxycheck.io", "ip-api.com"]);
        let value = serde_json::to_value(&manifest).expect("serialize v1.3 manifest");
        assert_eq!(
            value,
            json!({
                "abi": 1,
                "name": "antivpn",
                "version": "0.1.0",
                "events": ["login", "http_response"],
                "commands": [],
                "http": ["proxycheck.io", "ip-api.com"]
            })
        );

        let ok_ev: Event = serde_json::from_value(json!({
            "event": "http_response",
            "id": 42,
            "status": 200,
            "body": "hello",
            "error": null
        }))
        .expect("deserialize ok http_response");
        assert_eq!(
            ok_ev,
            Event::HttpResponse {
                id: 42,
                status: 200,
                body: "hello".to_owned(),
                error: None,
            }
        );

        let err_ev: Event = serde_json::from_value(json!({
            "event": "http_response",
            "id": 43,
            "status": 0,
            "body": "",
            "error": "connection refused"
        }))
        .expect("deserialize error http_response");
        assert_eq!(
            err_ev,
            Event::HttpResponse {
                id: 43,
                status: 0,
                body: String::new(),
                error: Some("connection refused".to_owned()),
            }
        );
    }

    #[test]
    fn manifest_v1_4_gui_events_and_click_types() {
        let manifest =
            Manifest::new("selector", "0.1.0").events([EventKind::GuiClick, EventKind::GuiClose]);
        assert_eq!(
            serde_json::to_value(&manifest).expect("serialize v1.4 manifest"),
            json!({
                "abi": 1,
                "name": "selector",
                "version": "0.1.0",
                "events": ["gui_click", "gui_close"],
                "commands": []
            })
        );

        let player_json = json!({
            "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5",
            "name": "Notch",
            "ip": "203.0.113.7",
            "server": "lobby",
            "protocol": 774
        });

        let click_cases = [
            ("left", ClickType::Left, None),
            ("right", ClickType::Right, None),
            ("shift_left", ClickType::ShiftLeft, None),
            ("shift_right", ClickType::ShiftRight, None),
            ("middle", ClickType::Middle, None),
            ("number_key", ClickType::NumberKey, Some(5u8)),
            ("offhand_swap", ClickType::OffhandSwap, None),
            ("double", ClickType::Double, None),
            ("drop", ClickType::Drop, None),
            ("drop_all", ClickType::DropAll, None),
        ];

        for (wire, expected_click, expected_key) in click_cases {
            let mut ev_json = json!({
                "event": "gui_click",
                "player": player_json,
                "id": "servers",
                "slot": 11,
                "click": wire,
            });
            if let Some(k) = expected_key {
                ev_json["key"] = json!(k);
            }
            let parsed: Event = serde_json::from_value(ev_json).expect("deserialize gui_click");
            match parsed {
                Event::GuiClick {
                    player,
                    id,
                    slot,
                    click,
                    key,
                } => {
                    assert_eq!(player.name, "Notch");
                    assert_eq!(id, "servers");
                    assert_eq!(slot, 11);
                    assert_eq!(click, expected_click);
                    assert_eq!(key, expected_key);
                }
                other => panic!("unexpected event: {other:?}"),
            }
        }

        let close_ev: Event = serde_json::from_value(json!({
            "event": "gui_close",
            "player": player_json,
            "id": "servers",
            "reason": "replaced"
        }))
        .expect("deserialize gui_close");
        match close_ev {
            Event::GuiClose { player, id, reason } => {
                assert_eq!(player.name, "Notch");
                assert_eq!(id, "servers");
                assert_eq!(reason, "replaced");
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn api_v1_5_version_events_and_responses() {
        let manifest = Manifest::new("motd", "0.1.0").event(EventKind::ServerList);
        assert_eq!(
            serde_json::to_value(&manifest).unwrap(),
            json!({
                "abi": 1,
                "name": "motd",
                "version": "0.1.0",
                "events": ["server_list"],
                "commands": []
            })
        );

        let ev: Event = serde_json::from_value(json!({
            "event": "server_list",
            "address": "1.2.3.4",
            "protocol": 774,
            "host": "play.example.com"
        }))
        .expect("deserialize server_list");
        assert_eq!(
            ev,
            Event::ServerList {
                address: "1.2.3.4".to_owned(),
                protocol: 774,
                host: "play.example.com".to_owned(),
            }
        );

        assert_eq!(
            serde_json::to_value(Response::cancel_chat()).unwrap(),
            json!({ "cancel": true })
        );
        assert_eq!(
            serde_json::to_value(Response::cancel_chat_with("&cYou are muted")).unwrap(),
            json!({ "cancel": "&cYou are muted" })
        );
        assert_eq!(
            serde_json::to_value(Response::cancel("&cNope")).unwrap(),
            json!({ "cancel": "&cNope" })
        );

        let bool_cancel: Response = serde_json::from_value(json!({ "cancel": true })).unwrap();
        assert_eq!(bool_cancel.cancel, Some(Cancel::Bool(true)));
        let msg_cancel: Response = serde_json::from_value(json!({ "cancel": "&cMuted" })).unwrap();
        assert_eq!(msg_cancel.cancel, Some(Cancel::Message("&cMuted".into())));

        let sl = Response::server_list(ServerListResponse {
            motd: Some("&bLine 1\n&7Line 2".to_owned()),
            online: Some(120),
            max: Some(500),
            players: Some(vec!["&aHover line 1".to_owned(), "&7line 2".to_owned()]),
            version_name: Some("&cMaintenance".to_owned()),
            version_protocol: Some(-1),
            favicon: Some("data:image/png;base64,AAAA".to_owned()),
        });
        assert_eq!(
            serde_json::to_value(&sl).unwrap(),
            json!({
                "motd": "&bLine 1\n&7Line 2",
                "online": 120,
                "max": 500,
                "players": ["&aHover line 1", "&7line 2"],
                "version_name": "&cMaintenance",
                "version_protocol": -1,
                "favicon": "data:image/png;base64,AAAA"
            })
        );
        assert_eq!(
            serde_json::from_value::<Response>(json!({})).unwrap(),
            Response::new()
        );
    }

    #[test]
    fn api_v1_6_version_and_npc_click_event() {
        let manifest = Manifest::new("npcs", "0.1.0").event(EventKind::NpcClick);
        assert_eq!(
            serde_json::to_value(&manifest).unwrap(),
            json!({
                "abi": 1,
                "name": "npcs",
                "version": "0.1.0",
                "events": ["npc_click"],
                "commands": []
            })
        );

        let player_json = json!({
            "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5",
            "name": "Notch",
            "ip": "203.0.113.7",
            "server": "lobby",
            "protocol": 774
        });

        for (wire, expected_click, sneaking) in [
            ("left", NpcClick::Left, true),
            ("right", NpcClick::Right, false),
        ] {
            let parsed: Event = serde_json::from_value(json!({
                "event": "npc_click",
                "player": player_json,
                "id": "survival",
                "click": wire,
                "sneaking": sneaking
            }))
            .expect("deserialize npc_click");
            match parsed {
                Event::NpcClick {
                    player,
                    id,
                    click,
                    sneaking: parsed_sneaking,
                } => {
                    assert_eq!(player.name, "Notch");
                    assert_eq!(id, "survival");
                    assert_eq!(click, expected_click);
                    assert_eq!(parsed_sneaking, sneaking);
                }
                other => panic!("unexpected event: {other:?}"),
            }
        }
    }

    #[test]
    fn api_v1_7_version_and_enable_event() {
        let manifest = Manifest::new("starter", "0.1.0").event(EventKind::Enable);
        assert_eq!(
            serde_json::to_value(&manifest).unwrap(),
            json!({
                "abi": 1,
                "name": "starter",
                "version": "0.1.0",
                "events": ["enable"],
                "commands": []
            })
        );

        for (wire, expected_reason) in [
            ("startup", EnableReason::Startup),
            ("load", EnableReason::Load),
            ("reload", EnableReason::Reload),
        ] {
            let parsed: Event = serde_json::from_value(json!({
                "event": "enable",
                "reason": wire,
            }))
            .expect("deserialize enable");
            assert_eq!(
                parsed,
                Event::Enable {
                    reason: expected_reason,
                }
            );
            assert_eq!(
                serde_json::to_value(&parsed).unwrap(),
                json!({ "event": "enable", "reason": wire })
            );
        }

        let limbo_manifest = Manifest::new("queue", "0.1.0").limbo(true);
        assert_eq!(
            serde_json::to_value(&limbo_manifest).unwrap(),
            json!({
                "abi": 1,
                "name": "queue",
                "version": "0.1.0",
                "events": [],
                "commands": [],
                "limbo": true
            })
        );
        let non_limbo = Manifest::new("queue", "0.1.0").limbo(false);
        assert!(
            serde_json::to_value(&non_limbo)
                .unwrap()
                .get("limbo")
                .is_none()
        );

        let backend_srv: ServerInfo = serde_json::from_value(json!({
            "name": "lobby",
            "address": "127.0.0.1:30066",
            "online": true,
            "players": 3
        }))
        .expect("deserialize backend server");
        assert!(!backend_srv.limbo);

        let limbo_srv: ServerInfo = serde_json::from_value(json!({
            "name": "limbo",
            "address": "",
            "online": true,
            "players": 2,
            "limbo": true
        }))
        .expect("deserialize limbo server");
        assert!(limbo_srv.limbo);
        assert_eq!(limbo_srv.address, "");
        assert_eq!(limbo_srv.players, 2);

        let java_player: Player = serde_json::from_value(json!({
            "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5",
            "name": "Notch",
            "ip": "203.0.113.7",
            "server": "lobby",
            "protocol": 774,
            "ping": 23,
            "group": "default",
            "prefix": null,
            "suffix": null,
            "weight": 0,
            "bedrock": null
        }))
        .expect("deserialize java player with null bedrock");
        assert_eq!(java_player.bedrock, None);

        let bedrock_player: Player = serde_json::from_value(json!({
            "uuid": "00000000-0000-0000-0009-01f1b0392c35",
            "name": ".Steve_Bed",
            "ip": "198.51.100.42",
            "server": "lobby",
            "protocol": 774,
            "ping": 40,
            "group": "default",
            "prefix": null,
            "suffix": null,
            "weight": 0,
            "bedrock": {
                "xuid": "2535412345678901",
                "gamertag": "Steve Bed",
                "version": "1.21.50",
                "device_os": 7,
                "language": "en_US",
                "ui_profile": 0,
                "input_mode": 1,
                "linked": false
            }
        }))
        .expect("deserialize bedrock player");
        assert_eq!(
            bedrock_player.bedrock,
            Some(BedrockInfo {
                xuid: "2535412345678901".into(),
                gamertag: "Steve Bed".into(),
                version: "1.21.50".into(),
                device_os: 7,
                language: "en_US".into(),
                ui_profile: 0,
                input_mode: 1,
                linked: false,
            })
        );
    }

    #[test]
    fn api_v1_8_manifest_and_events() {
        assert_eq!(API_VERSION, "1.11");

        let manifest = Manifest::new("admin", "0.1.0")
            .events([
                EventKind::Disable,
                EventKind::ServerStatus,
                EventKind::PlayerCommand,
            ])
            .command(Command::new("hub").alias("lobby").aliases(["l", "spawn"]))
            .permissions(true);
        assert_eq!(
            serde_json::to_value(&manifest).unwrap(),
            json!({
                "abi": 1,
                "name": "admin",
                "version": "0.1.0",
                "events": ["disable", "server_status", "player_command"],
                "commands": [
                    {
                        "name": "hub",
                        "aliases": ["lobby", "l", "spawn"]
                    }
                ],
                "permissions": true
            })
        );

        for (wire, expected_reason) in [
            ("unload", DisableReason::Unload),
            ("reload", DisableReason::Reload),
            ("shutdown", DisableReason::Shutdown),
        ] {
            let parsed: Event = serde_json::from_value(json!({
                "event": "disable",
                "reason": wire,
            }))
            .expect("deserialize disable");
            assert_eq!(
                parsed,
                Event::Disable {
                    reason: expected_reason,
                }
            );
            assert_eq!(
                serde_json::to_value(&parsed).unwrap(),
                json!({ "event": "disable", "reason": wire })
            );
        }

        let status: Event = serde_json::from_value(json!({
            "event": "server_status",
            "server": "survival",
            "online": true,
            "players": 14
        }))
        .expect("deserialize server_status");
        assert_eq!(
            status,
            Event::ServerStatus {
                server: "survival".to_owned(),
                online: true,
                players: 14,
            }
        );

        let cmd: Event = serde_json::from_value(json!({
            "event": "player_command",
            "player": {
                "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5",
                "name": "Notch",
                "ip": "203.0.113.7",
                "server": "survival",
                "protocol": 774
            },
            "command": "msg",
            "args": ["Alex", "hello"]
        }))
        .expect("deserialize player_command");
        match cmd {
            Event::PlayerCommand {
                player,
                command,
                args,
            } => {
                assert_eq!(player.name, "Notch");
                assert_eq!(command, "msg");
                assert_eq!(args, vec!["Alex", "hello"]);
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn api_v1_9_anticheat_flag_manifest_and_event() {
        let manifest = Manifest::new("ac-bridge", "0.1.0").event(EventKind::AnticheatFlag);
        assert_eq!(
            serde_json::to_value(&manifest).unwrap(),
            json!({
                "abi": 1,
                "name": "ac-bridge",
                "version": "0.1.0",
                "events": ["anticheat_flag"],
                "commands": []
            })
        );

        let ev: Event = serde_json::from_value(json!({
            "event": "anticheat_flag",
            "player": {
                "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5",
                "name": "Notch",
                "ip": "203.0.113.7",
                "server": "lobby",
                "protocol": 774
            },
            "check": "speed",
            "vl": 4,
            "detail": "horiz=1.50 max=0.95",
            "server": "lobby"
        }))
        .expect("deserialize anticheat_flag");
        match ev {
            Event::AnticheatFlag {
                player,
                check,
                vl,
                detail,
                server,
            } => {
                assert_eq!(player.name, "Notch");
                assert_eq!(check, "speed");
                assert_eq!(vl, 4);
                assert_eq!(detail, "horiz=1.50 max=0.95");
                assert_eq!(server, "lobby");
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn api_v1_10_vanish_manifest_event_and_player_field() {
        let manifest = Manifest::new("vanish-hook", "0.1.0").event(EventKind::Vanish);
        assert_eq!(
            serde_json::to_value(&manifest).unwrap(),
            json!({
                "abi": 1,
                "name": "vanish-hook",
                "version": "0.1.0",
                "events": ["vanish"],
                "commands": []
            })
        );

        let ev: Event = serde_json::from_value(json!({
            "event": "vanish",
            "player": {
                "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5",
                "name": "Notch",
                "ip": "203.0.113.7",
                "server": "lobby",
                "protocol": 774,
                "vanished": true
            },
            "vanished": true
        }))
        .expect("deserialize vanish");
        match ev {
            Event::Vanish { player, vanished } => {
                assert_eq!(player.name, "Notch");
                assert!(player.vanished);
                assert!(vanished);
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn api_v1_11_inter_plugin_manifest_events_and_response() {
        let manifest = Manifest::new("shop", "1.0.0")
            .export("buy")
            .exports(["price", "catalog"])
            .depend("economy")
            .soft_depend("logger")
            .custom_event("economy:transfer")
            .all_custom_events();
        assert_eq!(
            serde_json::to_value(&manifest).unwrap(),
            json!({
                "abi": 1,
                "name": "shop",
                "version": "1.0.0",
                "events": ["custom:economy:transfer", "custom:*"],
                "commands": [],
                "exports": ["buy", "price", "catalog"],
                "depends": ["economy"],
                "soft_depends": ["logger"]
            })
        );

        let call_ev: Event = serde_json::from_value(json!({
            "event": "call",
            "from": "shop",
            "fn": "balance",
            "args": { "player": "Notch" }
        }))
        .expect("deserialize call event");
        match call_ev {
            Event::Call { from, func, args } => {
                assert_eq!(from, "shop");
                assert_eq!(func, "balance");
                assert_eq!(args, json!({ "player": "Notch" }));
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let custom_ev: Event = serde_json::from_value(json!({
            "event": "custom",
            "from": "shop",
            "channel": "shop:purchase",
            "data": { "item": "sword" }
        }))
        .expect("deserialize custom event");
        match custom_ev {
            Event::Custom {
                from,
                channel,
                data,
            } => {
                assert_eq!(from, "shop");
                assert_eq!(channel, "shop:purchase");
                assert_eq!(data, json!({ "item": "sword" }));
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let resp = Response::result_json(&json!({ "balance": 100 })).unwrap();
        assert_eq!(
            serde_json::to_value(resp).unwrap(),
            json!({ "result": { "balance": 100 } })
        );
    }
}
