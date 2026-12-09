//! Supported protocol versions and the packet ids Sweep needs to understand.
//!
//! Sweep only parses a handful of packets; everything else is relayed untouched, so
//! supporting a new version usually means adding one column of ids here.
//! Ids were taken from the protocol tables (cross-checked against Velocity's StateRegistry).

pub const MIN_PROTOCOL: i32 = 764; // 1.20.2: first version with the configuration phase
pub const MAX_PROTOCOL: i32 = 777; // 26.3

pub const VERSION_RANGE: &str = "1.20.2-26.3";

/// Protocol numbers that mark a version boundary.
pub mod p {
    pub const V1_20_2: i32 = 764;
    pub const V1_20_3: i32 = 765;
    pub const V1_20_5: i32 = 766;
    pub const V1_21: i32 = 767;
    pub const V1_21_2: i32 = 768;
    pub const V1_21_4: i32 = 769;
    pub const V1_21_5: i32 = 770;
    pub const V1_21_6: i32 = 771;
    pub const V1_21_9: i32 = 773;
    pub const V26_1: i32 = 775;
    pub const V26_2: i32 = 776;
    pub const V26_3: i32 = 777;
}

pub fn name(protocol: i32) -> &'static str {
    match protocol {
        764 => "1.20.2",
        765 => "1.20.3-1.20.4",
        766 => "1.20.5-1.20.6",
        767 => "1.21-1.21.1",
        768 => "1.21.2-1.21.3",
        769 => "1.21.4",
        770 => "1.21.5",
        771 => "1.21.6",
        772 => "1.21.7-1.21.8",
        773 => "1.21.9-1.21.10",
        774 => "1.21.11",
        775 => "26.1",
        776 => "26.2",
        777 => "26.3",
        _ => "unknown",
    }
}

/// Packet ids for one protocol version. `sb` = serverbound, `cb` = clientbound.
#[derive(Debug, Clone, Copy)]
pub struct Ids {
    pub cfg_sb_client_info: i32,
    pub cfg_cb_plugin: i32,
    pub cfg_sb_plugin: i32,
    pub cfg_sb_finish_ack: i32,
    pub cfg_cb_disconnect: i32,

    pub play_sb_chat: i32,
    pub play_sb_chat_ack: i32,
    pub play_sb_signed_command: i32,
    pub play_sb_unsigned_command: Option<i32>,
    pub play_sb_plugin: i32,
    pub play_sb_client_info: i32,
    pub play_sb_config_ack: i32,
    pub play_cb_plugin: i32,
    pub play_cb_disconnect: i32,
    pub play_cb_system_chat: i32,
    pub play_cb_start_config: i32,
    pub play_cb_commands: i32,
    pub play_cb_suggestions: i32,
    pub play_sb_suggestions_request: i32,

    // Used by seamless switching: the proxy runs the new server's configuration itself.
    pub cfg_cb_cookie_request: Option<i32>,
    pub cfg_sb_cookie_response: Option<i32>,
    pub cfg_cb_transfer: Option<i32>,
    pub login_cb_cookie_request: Option<i32>,
    pub login_sb_cookie_response: Option<i32>,
    pub cfg_cb_keepalive: i32,
    pub cfg_sb_keepalive: i32,
    pub cfg_cb_ping: i32,
    pub cfg_sb_pong: i32,
    pub cfg_cb_registry: i32,
    pub cfg_cb_feature_flags: i32,
    pub cfg_cb_tags: i32,
    pub cfg_cb_finish: i32,
    pub cfg_cb_known_packs: Option<i32>,
    pub cfg_sb_known_packs: Option<i32>,
    pub cfg_cb_resource_pack: i32,
    pub cfg_cb_show_dialog: Option<i32>,
    pub cfg_cb_code_of_conduct: Option<i32>,

    // Tracked so leftovers from the previous server can be cleared on a switch.
    pub play_cb_player_info_update: i32,
    pub play_cb_player_info_remove: i32,
    pub play_cb_boss_bar: i32,
    pub play_cb_title_clear: i32,
    pub play_cb_header_footer: i32,

    // Scoreboard (plugin sidebar), teams, and play keep-alive (ping measurement).
    pub play_cb_update_objectives: i32,
    pub play_cb_display_objective: i32,
    pub play_cb_update_score: i32,
    pub play_cb_reset_score: Option<i32>,
    pub play_cb_teams: i32,
    pub play_cb_keepalive: i32,
    pub play_sb_keepalive: i32,
    pub play_cb_store_cookie: Option<i32>,
    pub play_cb_transfer: Option<i32>,

    // Titles, action bar, sounds, and GUI containers (plugin API 1.4).
    pub play_cb_title_text: i32,
    pub play_cb_title_subtitle: i32,
    pub play_cb_title_times: i32,
    pub play_cb_action_bar: i32,
    pub play_cb_entity_sound: i32,
    pub play_cb_stop_sound: i32,
    pub play_cb_open_screen: i32,
    pub play_cb_container_content: i32,
    pub play_cb_container_close: i32,
    pub play_sb_container_click: i32,
    pub play_sb_container_close: i32,

    // Proxy-side NPCs (plugin API 1.6).
    pub play_cb_spawn_entity: i32,
    pub play_cb_entity_metadata: i32,
    pub play_cb_remove_entities: i32,
    pub play_cb_head_rotation: i32,
    pub play_cb_entity_rotation: i32,
    pub play_cb_entity_teleport: i32,
    pub play_sb_interact: i32,
    pub play_sb_attack: Option<i32>,
    pub play_sb_move_pos: i32,
    pub play_sb_move_pos_rot: i32,

    // Integrated limbo.
    pub play_cb_login: i32,
    pub play_cb_map_chunk: i32,
    pub play_cb_unload_chunk: i32,
    pub play_cb_game_state_change: i32,
    pub play_cb_abilities: i32,
    pub play_cb_position: i32,
    pub play_cb_update_view_position: i32,
    pub play_sb_teleport_confirm: i32,

    // Integrated anti-cheat.
    pub play_sb_move_rot: i32,
    pub play_sb_move_ground: i32,
    pub play_cb_entity_velocity: i32,
    pub play_cb_respawn: i32,
    pub play_cb_rel_entity_move: i32,
    pub play_cb_entity_move_look: i32,
    pub play_cb_entity_position_sync: Option<i32>,
    pub play_cb_block_change: i32,
    pub play_cb_multi_block_change: i32,
    pub play_sb_held_item_slot: Option<i32>,
    pub play_cb_held_item_slot: i32,
    pub play_sb_entity_action: i32,
    pub play_sb_player_input: Option<i32>,
    pub play_cb_update_health: i32,
    pub play_cb_open_horse_window: i32,
    pub play_sb_player_action: i32,
    pub play_sb_use_item_on: i32,
    pub play_sb_swing: Option<i32>,
    pub play_cb_entity_effect: i32,
    pub play_cb_remove_entity_effect: i32,
    pub play_cb_update_attributes: i32,
    pub play_cb_set_passengers: i32,
    pub play_cb_explosion: Option<i32>,
    pub play_cb_ping: i32,
    pub play_sb_pong: i32,
    pub play_cb_vehicle_move: i32,
    pub play_sb_vehicle_move: i32,
    pub play_sb_use_item: i32,
    pub play_cb_container_set_slot: i32,

    // Integrated vanish.
    pub play_cb_entity_equipment: i32,
}

/// Picks the id of the last entry whose version is <= `protocol`.
fn pick(protocol: i32, table: &[(i32, i32)]) -> i32 {
    table
        .iter()
        .rev()
        .find(|(v, _)| protocol >= *v)
        .map(|(_, id)| *id)
        .unwrap()
}

pub fn ids(protocol: i32) -> Option<Ids> {
    use p::*;
    if !(MIN_PROTOCOL..=MAX_PROTOCOL).contains(&protocol) {
        return None;
    }
    let pr = protocol;
    Some(Ids {
        cfg_sb_client_info: 0x00,
        cfg_cb_plugin: pick(pr, &[(V1_20_2, 0x00), (V1_20_5, 0x01)]),
        cfg_sb_plugin: pick(pr, &[(V1_20_2, 0x01), (V1_20_5, 0x02)]),
        cfg_sb_finish_ack: pick(pr, &[(V1_20_2, 0x02), (V1_20_5, 0x03)]),
        cfg_cb_disconnect: pick(pr, &[(V1_20_2, 0x01), (V1_20_5, 0x02)]),

        play_sb_chat: pick(
            pr,
            &[
                (V1_20_2, 0x05),
                (V1_20_5, 0x06),
                (V1_21_2, 0x07),
                (V1_21_6, 0x08),
                (V26_1, 0x09),
            ],
        ),
        play_sb_chat_ack: pick(
            pr,
            &[
                (V1_20_2, 0x03),
                (V1_21_2, 0x04),
                (V1_21_6, 0x05),
                (V26_1, 0x06),
            ],
        ),
        play_sb_signed_command: pick(
            pr,
            &[
                (V1_20_2, 0x04),
                (V1_20_5, 0x05),
                (V1_21_2, 0x06),
                (V1_21_6, 0x07),
                (V26_1, 0x08),
            ],
        ),
        play_sb_unsigned_command: (pr >= V1_20_5).then(|| {
            pick(
                pr,
                &[
                    (V1_20_5, 0x04),
                    (V1_21_2, 0x05),
                    (V1_21_6, 0x06),
                    (V26_1, 0x07),
                ],
            )
        }),
        play_sb_plugin: pick(
            pr,
            &[
                (V1_20_2, 0x0F),
                (V1_20_3, 0x10),
                (V1_20_5, 0x12),
                (V1_21_2, 0x14),
                (V1_21_6, 0x15),
                (V26_1, 0x16),
            ],
        ),
        play_sb_client_info: pick(
            pr,
            &[
                (V1_20_2, 0x09),
                (V1_20_5, 0x0A),
                (V1_21_2, 0x0C),
                (V1_21_6, 0x0D),
                (V26_1, 0x0E),
            ],
        ),
        play_sb_config_ack: pick(
            pr,
            &[
                (V1_20_2, 0x0B),
                (V1_20_5, 0x0C),
                (V1_21_2, 0x0E),
                (V1_21_6, 0x0F),
                (V26_1, 0x10),
            ],
        ),
        play_cb_plugin: pick(pr, &[(V1_20_2, 0x18), (V1_20_5, 0x19), (V1_21_5, 0x18)]),
        play_cb_disconnect: pick(
            pr,
            &[
                (V1_20_2, 0x1B),
                (V1_20_5, 0x1D),
                (V1_21_5, 0x1C),
                (V1_21_9, 0x20),
            ],
        ),
        play_cb_system_chat: pick(
            pr,
            &[
                (V1_20_2, 0x67),
                (V1_20_3, 0x69),
                (V1_20_5, 0x6C),
                (V1_21_2, 0x73),
                (V1_21_5, 0x72),
                (V1_21_9, 0x77),
                (V26_1, 0x79),
                (V26_3, 0x7C),
            ],
        ),
        play_cb_start_config: pick(
            pr,
            &[
                (V1_20_2, 0x65),
                (V1_20_3, 0x67),
                (V1_20_5, 0x69),
                (V1_21_2, 0x70),
                (V1_21_5, 0x6F),
                (V1_21_9, 0x74),
                (V26_1, 0x76),
                (V26_3, 0x78),
            ],
        ),
        play_cb_commands: pick(pr, &[(V1_20_2, 0x11), (V1_21_5, 0x10)]),
        play_cb_suggestions: pick(pr, &[(V1_20_2, 0x10), (V1_21_5, 0x0F)]),
        play_sb_suggestions_request: pick(
            pr,
            &[
                (V1_20_2, 0x0A),
                (V1_20_5, 0x0B),
                (V1_21_2, 0x0D),
                (V1_21_6, 0x0E),
                (V26_1, 0x0F),
            ],
        ),

        cfg_cb_cookie_request: (pr >= V1_20_5).then_some(0x00),
        cfg_sb_cookie_response: (pr >= V1_20_5).then_some(0x01),
        cfg_cb_transfer: (pr >= V1_20_5).then(|| pick(pr, &[(V1_20_5, 0x0B), (V26_3, 0x0C)])),
        login_cb_cookie_request: (pr >= V1_20_5).then_some(0x05),
        login_sb_cookie_response: (pr >= V1_20_5).then_some(0x04),
        cfg_cb_keepalive: pick(pr, &[(V1_20_2, 0x03), (V1_20_5, 0x04)]),
        cfg_sb_keepalive: pick(pr, &[(V1_20_2, 0x03), (V1_20_5, 0x04)]),
        cfg_cb_ping: pick(pr, &[(V1_20_2, 0x04), (V1_20_5, 0x05)]),
        cfg_sb_pong: pick(pr, &[(V1_20_2, 0x04), (V1_20_5, 0x05)]),
        cfg_cb_registry: pick(pr, &[(V1_20_2, 0x05), (V1_20_5, 0x07)]),
        cfg_cb_feature_flags: pick(
            pr,
            &[
                (V1_20_2, 0x07),
                (V1_20_3, 0x08),
                (V1_20_5, 0x0C),
                (V26_3, 0x0D),
            ],
        ),
        cfg_cb_tags: pick(
            pr,
            &[
                (V1_20_2, 0x08),
                (V1_20_3, 0x09),
                (V1_20_5, 0x0D),
                (V26_3, 0x0E),
            ],
        ),
        cfg_cb_finish: pick(pr, &[(V1_20_2, 0x02), (V1_20_5, 0x03)]),
        cfg_cb_known_packs: (pr >= V1_20_5).then(|| pick(pr, &[(V1_20_5, 0x0E), (V26_3, 0x0F)])),
        cfg_sb_known_packs: (pr >= V1_20_5).then_some(0x07),
        cfg_cb_resource_pack: pick(pr, &[(V1_20_2, 0x06), (V1_20_3, 0x07), (V1_20_5, 0x09)]),
        cfg_cb_show_dialog: (pr >= V1_21_6).then(|| pick(pr, &[(V1_21_6, 0x12), (V26_3, 0x13)])),
        cfg_cb_code_of_conduct: (pr >= V1_21_9)
            .then(|| pick(pr, &[(V1_21_9, 0x13), (V26_3, 0x14)])),

        play_cb_player_info_update: pick(
            pr,
            &[
                (V1_20_2, 0x3C),
                (V1_20_5, 0x3E),
                (V1_21_2, 0x40),
                (V1_21_5, 0x3F),
                (V1_21_9, 0x44),
                (V26_1, 0x46),
                (V26_3, 0x47),
            ],
        ),
        play_cb_player_info_remove: pick(
            pr,
            &[
                (V1_20_2, 0x3B),
                (V1_20_5, 0x3D),
                (V1_21_2, 0x3F),
                (V1_21_5, 0x3E),
                (V1_21_9, 0x43),
                (V26_1, 0x45),
                (V26_3, 0x46),
            ],
        ),
        play_cb_boss_bar: pick(pr, &[(V1_20_2, 0x0A), (V1_21_5, 0x09)]),
        play_cb_title_clear: pick(pr, &[(V1_20_2, 0x0F), (V1_21_5, 0x0E)]),
        play_cb_header_footer: pick(
            pr,
            &[
                (V1_20_2, 0x68),
                (V1_20_3, 0x6A),
                (V1_20_5, 0x6D),
                (V1_21_2, 0x74),
                (V1_21_5, 0x73),
                (V1_21_9, 0x78),
                (V26_1, 0x7A),
                (V26_3, 0x7D),
            ],
        ),

        // 26.2 (776) keeps the same play packet ids as 26.1 (775).
        // 26.3 (777) verified directly from Mojang's official 26.3 server jar
        // (GameProtocols / ConfigurationProtocols / LoginProtocols) and Velocity's StateRegistry.
        play_cb_update_objectives: pick(
            pr,
            &[
                (V1_20_2, 0x5A),
                (V1_20_3, 0x5C),
                (V1_20_5, 0x5E),
                (V1_21_2, 0x64),
                (V1_21_5, 0x63),
                (V1_21_9, 0x68),
                (V26_1, 0x6A),
                (V26_3, 0x6C),
            ],
        ),
        play_cb_display_objective: pick(
            pr,
            &[
                (V1_20_2, 0x53),
                (V1_20_3, 0x55),
                (V1_20_5, 0x57),
                (V1_21_2, 0x5C),
                (V1_21_5, 0x5B),
                (V1_21_9, 0x60),
                (V26_1, 0x62),
                (V26_3, 0x64),
            ],
        ),
        play_cb_update_score: pick(
            pr,
            &[
                (V1_20_2, 0x5D),
                (V1_20_3, 0x5F),
                (V1_20_5, 0x61),
                (V1_21_2, 0x68),
                (V1_21_5, 0x67),
                (V1_21_9, 0x6C),
                (V26_1, 0x6E),
                (V26_3, 0x70),
            ],
        ),
        play_cb_reset_score: (pr >= V1_20_3).then(|| {
            pick(
                pr,
                &[
                    (V1_20_3, 0x42),
                    (V1_20_5, 0x44),
                    (V1_21_2, 0x49),
                    (V1_21_5, 0x48),
                    (V1_21_9, 0x4D),
                    (V26_1, 0x4F),
                    (V26_3, 0x50),
                ],
            )
        }),
        play_cb_teams: pick(
            pr,
            &[
                (V1_20_2, 0x5C),
                (V1_20_3, 0x5E),
                (V1_20_5, 0x60),
                (V1_21_2, 0x67),
                (V1_21_5, 0x66),
                (V1_21_9, 0x6B),
                (V26_1, 0x6D),
                (V26_3, 0x6F),
            ],
        ),
        play_cb_keepalive: pick(
            pr,
            &[
                (V1_20_2, 0x24),
                (V1_20_5, 0x26),
                (V1_21_2, 0x27),
                (V1_21_5, 0x26),
                (V1_21_9, 0x2B),
                (V26_1, 0x2C),
                (V26_3, 0x2D),
            ],
        ),
        play_sb_keepalive: pick(
            pr,
            &[
                (V1_20_2, 0x14),
                (V1_20_3, 0x15),
                (V1_20_5, 0x18),
                (V1_21_2, 0x1A),
                (V1_21_6, 0x1B),
                (V26_1, 0x1C),
            ],
        ),
        play_cb_store_cookie: (pr >= V1_20_5).then(|| {
            pick(
                pr,
                &[
                    (V1_20_5, 0x6B),
                    (V1_21_2, 0x72),
                    (V1_21_5, 0x71),
                    (V1_21_9, 0x76),
                    (V26_1, 0x78),
                    (V26_3, 0x7A),
                ],
            )
        }),
        play_cb_transfer: (pr >= V1_20_5).then(|| {
            pick(
                pr,
                &[
                    (V1_20_5, 0x73),
                    (V1_21_2, 0x7A),
                    (V1_21_9, 0x7F),
                    (V26_1, 0x81),
                    (V26_3, 0x84),
                ],
            )
        }),

        play_cb_title_text: pick(
            pr,
            &[
                (V1_20_2, 0x61),
                (V1_20_3, 0x63),
                (V1_20_5, 0x65),
                (V1_21_2, 0x6C),
                (V1_21_5, 0x6B),
                (V1_21_9, 0x70),
                (V26_1, 0x72),
                (V26_3, 0x74),
            ],
        ),
        play_cb_title_subtitle: pick(
            pr,
            &[
                (V1_20_2, 0x5F),
                (V1_20_3, 0x61),
                (V1_20_5, 0x63),
                (V1_21_2, 0x6A),
                (V1_21_5, 0x69),
                (V1_21_9, 0x6E),
                (V26_1, 0x70),
                (V26_3, 0x72),
            ],
        ),
        play_cb_title_times: pick(
            pr,
            &[
                (V1_20_2, 0x62),
                (V1_20_3, 0x64),
                (V1_20_5, 0x66),
                (V1_21_2, 0x6D),
                (V1_21_5, 0x6C),
                (V1_21_9, 0x71),
                (V26_1, 0x73),
                (V26_3, 0x75),
            ],
        ),
        play_cb_action_bar: pick(
            pr,
            &[
                (V1_20_2, 0x48),
                (V1_20_3, 0x4A),
                (V1_20_5, 0x4C),
                (V1_21_2, 0x51),
                (V1_21_5, 0x50),
                (V1_21_9, 0x55),
                (V26_1, 0x57),
                (V26_3, 0x59),
            ],
        ),
        play_cb_entity_sound: pick(
            pr,
            &[
                (V1_20_2, 0x63),
                (V1_20_3, 0x65),
                (V1_20_5, 0x67),
                (V1_21_2, 0x6E),
                (V1_21_5, 0x6D),
                (V1_21_9, 0x72),
                (V26_1, 0x74),
                (V26_3, 0x76),
            ],
        ),
        play_cb_stop_sound: pick(
            pr,
            &[
                (V1_20_2, 0x66),
                (V1_20_3, 0x68),
                (V1_20_5, 0x6A),
                (V1_21_2, 0x71),
                (V1_21_5, 0x70),
                (V1_21_9, 0x75),
                (V26_1, 0x77),
                (V26_3, 0x79),
            ],
        ),
        play_cb_open_screen: pick(
            pr,
            &[
                (V1_20_2, 0x31),
                (V1_20_5, 0x33),
                (V1_21_2, 0x35),
                (V1_21_5, 0x34),
                (V1_21_9, 0x39),
                (V26_1, 0x3B),
                (V26_3, 0x3C),
            ],
        ),
        play_cb_container_content: pick(pr, &[(V1_20_2, 0x13), (V1_21_5, 0x12)]),
        play_cb_container_close: pick(pr, &[(V1_20_2, 0x12), (V1_21_5, 0x11)]),
        play_sb_container_click: pick(
            pr,
            &[
                (V1_20_2, 0x0D),
                (V1_20_5, 0x0E),
                (V1_21_2, 0x10),
                (V1_21_6, 0x11),
                (V26_1, 0x12),
            ],
        ),
        play_sb_container_close: pick(
            pr,
            &[
                (V1_20_2, 0x0E),
                (V1_20_5, 0x0F),
                (V1_21_2, 0x11),
                (V1_21_6, 0x12),
                (V26_1, 0x13),
            ],
        ),

        play_cb_spawn_entity: 0x01,
        play_cb_entity_metadata: pick(
            pr,
            &[
                (V1_20_2, 0x54),
                (V1_20_3, 0x56),
                (V1_20_5, 0x58),
                (V1_21_2, 0x5D),
                (V1_21_5, 0x5C),
                (V1_21_9, 0x61),
                (V26_1, 0x63),
                (V26_3, 0x65),
            ],
        ),
        play_cb_remove_entities: pick(
            pr,
            &[
                (V1_20_2, 0x40),
                (V1_20_5, 0x42),
                (V1_21_2, 0x47),
                (V1_21_5, 0x46),
                (V1_21_9, 0x4B),
                (V26_1, 0x4D),
                (V26_3, 0x4E),
            ],
        ),
        play_cb_head_rotation: pick(
            pr,
            &[
                (V1_20_2, 0x44),
                (V1_20_3, 0x46),
                (V1_20_5, 0x48),
                (V1_21_2, 0x4D),
                (V1_21_5, 0x4C),
                (V1_21_9, 0x51),
                (V26_1, 0x53),
                (V26_3, 0x55),
            ],
        ),
        play_cb_entity_rotation: pick(
            pr,
            &[
                (V1_20_2, 0x2E),
                (V1_20_5, 0x30),
                (V1_21_2, 0x32),
                (V1_21_5, 0x31),
                (V1_21_9, 0x36),
                (V26_1, 0x38),
                (V26_3, 0x39),
            ],
        ),
        play_cb_entity_teleport: pick(
            pr,
            &[
                (V1_20_2, 0x6B),
                (V1_20_3, 0x6D),
                (V1_20_5, 0x70),
                (V1_21_2, 0x77),
                (V1_21_5, 0x76),
                (V1_21_9, 0x7B),
                (V26_1, 0x7D),
                (V26_3, 0x80),
            ],
        ),
        play_sb_interact: pick(
            pr,
            &[
                (V1_20_2, 0x12),
                (V1_20_3, 0x13),
                (V1_20_5, 0x16),
                (V1_21_2, 0x18),
                (V1_21_6, 0x19),
                (V26_1, 0x1A),
            ],
        ),
        play_sb_attack: (pr >= V26_1).then_some(0x01),
        play_sb_move_pos: pick(
            pr,
            &[
                (V1_20_2, 0x16),
                (V1_20_3, 0x17),
                (V1_20_5, 0x1A),
                (V1_21_2, 0x1C),
                (V1_21_6, 0x1D),
                (V26_1, 0x1E),
            ],
        ),
        play_sb_move_pos_rot: pick(
            pr,
            &[
                (V1_20_2, 0x17),
                (V1_20_3, 0x18),
                (V1_20_5, 0x1B),
                (V1_21_2, 0x1D),
                (V1_21_6, 0x1E),
                (V26_1, 0x1F),
            ],
        ),

        play_cb_login: pick(
            pr,
            &[
                (V1_20_2, 0x29),
                (V1_20_5, 0x2B),
                (V1_21_2, 0x2C),
                (V1_21_5, 0x2B),
                (V1_21_9, 0x30),
                (V26_1, 0x31),
                (V26_3, 0x32),
            ],
        ),
        play_cb_map_chunk: pick(
            pr,
            &[
                (V1_20_2, 0x25),
                (V1_20_5, 0x27),
                (V1_21_2, 0x28),
                (V1_21_5, 0x27),
                (V1_21_9, 0x2C),
                (V26_1, 0x2D),
                (V26_3, 0x2E),
            ],
        ),
        play_cb_unload_chunk: pick(
            pr,
            &[
                (V1_20_2, 0x1F),
                (V1_20_5, 0x21),
                (V1_21_2, 0x22),
                (V1_21_5, 0x21),
                (V1_21_9, 0x25),
                (V26_3, 0x26),
            ],
        ),
        play_cb_game_state_change: pick(
            pr,
            &[
                (V1_20_2, 0x20),
                (V1_20_5, 0x22),
                (V1_21_2, 0x23),
                (V1_21_5, 0x22),
                (V1_21_9, 0x26),
                (V26_3, 0x27),
            ],
        ),
        play_cb_abilities: pick(
            pr,
            &[
                (V1_20_2, 0x36),
                (V1_20_5, 0x38),
                (V1_21_2, 0x3A),
                (V1_21_5, 0x39),
                (V1_21_9, 0x3E),
                (V26_1, 0x40),
                (V26_3, 0x41),
            ],
        ),
        play_cb_position: pick(
            pr,
            &[
                (V1_20_2, 0x3E),
                (V1_20_5, 0x40),
                (V1_21_2, 0x42),
                (V1_21_5, 0x41),
                (V1_21_9, 0x46),
                (V26_1, 0x48),
                (V26_3, 0x49),
            ],
        ),
        play_cb_update_view_position: pick(
            pr,
            &[
                (V1_20_2, 0x50),
                (V1_20_3, 0x52),
                (V1_20_5, 0x54),
                (V1_21_2, 0x58),
                (V1_21_5, 0x57),
                (V1_21_9, 0x5C),
                (V26_1, 0x5E),
                (V26_3, 0x60),
            ],
        ),
        play_sb_teleport_confirm: 0x00,

        play_sb_move_rot: pick(
            pr,
            &[
                (V1_20_2, 0x18),
                (V1_20_3, 0x19),
                (V1_20_5, 0x1C),
                (V1_21_2, 0x1E),
                (V1_21_6, 0x1F),
                (V26_1, 0x20),
            ],
        ),
        play_sb_move_ground: pick(
            pr,
            &[
                (V1_20_2, 0x19),
                (V1_20_3, 0x1A),
                (V1_20_5, 0x1D),
                (V1_21_2, 0x1F),
                (V1_21_6, 0x20),
                (V26_1, 0x21),
            ],
        ),
        play_cb_entity_velocity: pick(
            pr,
            &[
                (V1_20_2, 0x56),
                (V1_20_3, 0x58),
                (V1_20_5, 0x5A),
                (V1_21_2, 0x5F),
                (V1_21_5, 0x5E),
                (V1_21_9, 0x63),
                (V26_1, 0x65),
                (V26_3, 0x67),
            ],
        ),
        play_cb_respawn: pick(
            pr,
            &[
                (V1_20_2, 0x43),
                (V1_20_3, 0x45),
                (V1_20_5, 0x47),
                (V1_21_2, 0x4C),
                (V1_21_5, 0x4B),
                (V1_21_9, 0x50),
                (V26_1, 0x52),
                (V26_3, 0x54),
            ],
        ),
        play_cb_rel_entity_move: pick(
            pr,
            &[
                (V1_20_2, 0x2C),
                (V1_20_5, 0x2E),
                (V1_21_2, 0x2F),
                (V1_21_5, 0x2E),
                (V1_21_9, 0x33),
                (V26_1, 0x35),
                (V26_3, 0x36),
            ],
        ),
        play_cb_entity_move_look: pick(
            pr,
            &[
                (V1_20_2, 0x2D),
                (V1_20_5, 0x2F),
                (V1_21_2, 0x30),
                (V1_21_5, 0x2F),
                (V1_21_9, 0x34),
                (V26_1, 0x36),
                (V26_3, 0x37),
            ],
        ),
        play_cb_entity_position_sync: (pr >= V1_21_2)
            .then(|| pick(pr, &[(V1_21_2, 0x20), (V1_21_5, 0x1F), (V1_21_9, 0x23)])),
        play_cb_block_change: pick(pr, &[(V1_20_2, 0x09), (V1_21_5, 0x08)]),
        play_cb_multi_block_change: pick(
            pr,
            &[
                (V1_20_2, 0x45),
                (V1_20_3, 0x47),
                (V1_20_5, 0x49),
                (V1_21_2, 0x4E),
                (V1_21_5, 0x4D),
                (V1_21_9, 0x52),
                (V26_1, 0x54),
                (V26_3, 0x56),
            ],
        ),
        play_sb_held_item_slot: Some(pick(
            pr,
            &[
                (V1_20_2, 0x2B),
                (V1_20_3, 0x2C),
                (V1_20_5, 0x2F),
                (V1_21_2, 0x31),
                (V1_21_4, 0x33),
                (V1_21_6, 0x34),
                (V26_1, 0x35),
                (V26_3, 0x36),
            ],
        )),
        play_cb_held_item_slot: pick(
            pr,
            &[
                (V1_20_2, 0x4F),
                (V1_20_3, 0x51),
                (V1_20_5, 0x53),
                (V1_21_2, 0x63),
                (V1_21_5, 0x62),
                (V1_21_9, 0x67),
                (V26_1, 0x69),
                (V26_3, 0x6B),
            ],
        ),
        play_sb_player_action: pick(
            pr,
            &[
                (V1_20_2, 0x20),
                (V1_20_3, 0x21),
                (V1_20_5, 0x24),
                (V1_21_2, 0x26),
                (V1_21_4, 0x27),
                (V1_21_6, 0x28),
                (V26_1, 0x29),
            ],
        ),
        play_sb_use_item_on: pick(
            pr,
            &[
                (V1_20_2, 0x34),
                (V1_20_3, 0x35),
                (V1_20_5, 0x38),
                (V1_21_2, 0x3A),
                (V1_21_4, 0x3C),
                (V1_21_5, 0x3E),
                (V1_21_6, 0x3F),
                (V26_1, 0x42),
            ],
        ),
        play_sb_entity_action: pick(
            pr,
            &[
                (V1_20_2, 0x21),
                (V1_20_3, 0x22),
                (V1_20_5, 0x25),
                (V1_21_2, 0x27),
                (V1_21_4, 0x28),
                (V1_21_6, 0x29),
                (V26_1, 0x2A),
            ],
        ),
        play_sb_player_input: (pr >= V1_21_2).then(|| {
            pick(
                pr,
                &[
                    (V1_21_2, 0x28),
                    (V1_21_4, 0x29),
                    (V1_21_6, 0x2A),
                    (V26_1, 0x2B),
                ],
            )
        }),
        play_cb_update_health: pick(
            pr,
            &[
                (V1_20_2, 0x59),
                (V1_20_3, 0x5B),
                (V1_20_5, 0x5D),
                (V1_21_2, 0x62),
                (V1_21_5, 0x61),
                (V1_21_9, 0x66),
                (V26_1, 0x68),
                (V26_3, 0x6A),
            ],
        ),
        play_cb_open_horse_window: pick(
            pr,
            &[
                (V1_20_2, 0x21),
                (V1_20_5, 0x23),
                (V1_21_2, 0x24),
                (V1_21_5, 0x23),
                (V1_21_9, 0x28),
                (V26_1, 0x29),
                (V26_3, 0x2A),
            ],
        ),
        // 26.3 (777) removed serverbound `swing` (moving right-click swings server-side) and
        // replaced left-click/attack swings with `punch` (0x2E, 0-byte unit packet).
        play_sb_swing: Some(pick(
            pr,
            &[
                (V1_20_2, 0x32),
                (V1_20_3, 0x33),
                (V1_20_5, 0x36),
                (V1_21_2, 0x38),
                (V1_21_4, 0x3A),
                (V1_21_5, 0x3B),
                (V1_21_6, 0x3C),
                (V26_1, 0x3F),
                (V26_3, 0x2E),
            ],
        )),
        play_cb_entity_effect: pick(
            pr,
            &[
                (V1_20_2, 0x6E),
                (V1_20_3, 0x72),
                (V1_20_5, 0x76),
                (V1_21_2, 0x7D),
                (V1_21_9, 0x82),
                (V26_1, 0x84),
                (V26_3, 0x87),
            ],
        ),
        play_cb_remove_entity_effect: pick(
            pr,
            &[
                (V1_20_2, 0x41),
                (V1_20_5, 0x43),
                (V1_21_2, 0x48),
                (V1_21_5, 0x47),
                (V1_21_9, 0x4C),
                (V26_1, 0x4E),
                (V26_3, 0x4F),
            ],
        ),
        play_cb_update_attributes: pick(
            pr,
            &[
                (V1_20_2, 0x6D),
                (V1_20_3, 0x71),
                (V1_20_5, 0x75),
                (V1_21_2, 0x7C),
                (V1_21_9, 0x81),
                (V26_1, 0x83),
                (V26_3, 0x86),
            ],
        ),
        play_cb_set_passengers: pick(
            pr,
            &[
                (V1_20_2, 0x5B),
                (V1_20_3, 0x5D),
                (V1_20_5, 0x5F),
                (V1_21_2, 0x65),
                (V1_21_5, 0x64),
                (V1_21_9, 0x69),
                (V26_1, 0x6B),
                (V26_3, 0x6D),
            ],
        ),
        play_cb_explosion: Some(pick(
            pr,
            &[
                (V1_20_2, 0x1E),
                (V1_20_5, 0x20),
                (V1_21_2, 0x21),
                (V1_21_5, 0x20),
                (V1_21_9, 0x24),
            ],
        )),
        play_cb_ping: pick(
            pr,
            &[
                (V1_20_2, 0x33),
                (V1_20_5, 0x35),
                (V1_21_2, 0x37),
                (V1_21_5, 0x36),
                (V1_21_9, 0x3B),
                (V26_1, 0x3D),
                (V26_3, 0x3E),
            ],
        ),
        play_sb_pong: pick(
            pr,
            &[
                (V1_20_2, 0x23),
                (V1_20_3, 0x24),
                (V1_20_5, 0x27),
                (V1_21_2, 0x29),
                (V1_21_4, 0x2B),
                (V1_21_6, 0x2C),
                (V26_1, 0x2D),
            ],
        ),
        play_cb_vehicle_move: pick(
            pr,
            &[
                (V1_20_2, 0x2F),
                (V1_20_5, 0x31),
                (V1_21_2, 0x33),
                (V1_21_5, 0x32),
                (V1_21_9, 0x37),
                (V26_1, 0x39),
                (V26_3, 0x3A),
            ],
        ),
        play_sb_vehicle_move: pick(
            pr,
            &[
                (V1_20_2, 0x1A),
                (V1_20_3, 0x1B),
                (V1_20_5, 0x1E),
                (V1_21_2, 0x20),
                (V1_21_6, 0x21),
                (V26_1, 0x22),
            ],
        ),
        play_sb_use_item: pick(
            pr,
            &[
                (V1_20_2, 0x35),
                (V1_20_3, 0x36),
                (V1_20_5, 0x39),
                (V1_21_2, 0x3B),
                (V1_21_4, 0x3D),
                (V1_21_5, 0x3F),
                (V1_21_6, 0x40),
                (V26_1, 0x43),
            ],
        ),
        play_cb_container_set_slot: pick(pr, &[(V1_20_2, 0x15), (V1_21_5, 0x14)]),
        play_cb_entity_equipment: pick(
            pr,
            &[
                (V1_20_2, 0x57),
                (V1_20_3, 0x59),
                (V1_20_5, 0x5B),
                (V1_21_2, 0x60),
                (V1_21_5, 0x5F),
                (V1_21_9, 0x64),
                (V26_1, 0x66),
                (V26_3, 0x68),
            ],
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_supported_version_has_ids() {
        for pr in MIN_PROTOCOL..=MAX_PROTOCOL {
            assert!(ids(pr).is_some());
            assert_ne!(name(pr), "unknown");
        }
        assert!(ids(763).is_none());
        assert!(ids(778).is_none());
        assert_eq!(name(777), "26.3");
    }

    #[test]
    fn spot_check() {
        let v = ids(767).unwrap(); // 1.21.1
        assert_eq!(v.play_cb_start_config, 0x69);
        assert_eq!(v.play_sb_config_ack, 0x0C);
        assert_eq!(v.play_sb_unsigned_command, Some(0x04));
        assert_eq!(v.play_cb_plugin, 0x19);
        assert_eq!(v.play_sb_plugin, 0x12);
        assert_eq!(v.play_sb_chat, 0x06);
        assert_eq!(v.play_cb_teams, 0x60);
        let v = ids(764).unwrap(); // 1.20.2
        assert!(v.play_sb_unsigned_command.is_none());
        assert_eq!(v.play_cb_plugin, 0x18);
        assert_eq!(v.play_sb_plugin, 0x0F);
        assert_eq!(v.play_sb_chat, 0x05);
        assert_eq!(v.play_cb_update_objectives, 0x5A);
        assert_eq!(v.play_cb_display_objective, 0x53);
        assert_eq!(v.play_cb_update_score, 0x5D);
        assert_eq!(v.play_cb_reset_score, None);
        assert_eq!(v.play_cb_teams, 0x5C);
        assert_eq!(v.play_cb_keepalive, 0x24);
        assert_eq!(v.play_sb_keepalive, 0x14);
        assert_eq!(v.play_cb_title_text, 0x61);
        assert_eq!(v.play_cb_title_subtitle, 0x5F);
        assert_eq!(v.play_cb_title_times, 0x62);
        assert_eq!(v.play_cb_action_bar, 0x48);
        assert_eq!(v.play_cb_entity_sound, 0x63);
        assert_eq!(v.play_cb_stop_sound, 0x66);
        assert_eq!(v.play_cb_open_screen, 0x31);
        assert_eq!(v.play_cb_container_content, 0x13);
        assert_eq!(v.play_cb_container_close, 0x12);
        assert_eq!(v.play_sb_container_click, 0x0D);
        assert_eq!(v.play_sb_container_close, 0x0E);
        assert_eq!(v.play_cb_spawn_entity, 0x01);
        assert_eq!(v.play_cb_entity_metadata, 0x54);
        assert_eq!(v.play_cb_remove_entities, 0x40);
        assert_eq!(v.play_cb_head_rotation, 0x44);
        assert_eq!(v.play_cb_entity_rotation, 0x2E);
        assert_eq!(v.play_cb_entity_teleport, 0x6B);
        assert_eq!(v.play_sb_interact, 0x12);
        assert_eq!(v.play_sb_attack, None);
        assert_eq!(v.play_sb_move_pos, 0x16);
        assert_eq!(v.play_sb_move_pos_rot, 0x17);
        assert_eq!(v.play_cb_login, 0x29);
        assert_eq!(v.play_cb_map_chunk, 0x25);
        assert_eq!(v.play_cb_unload_chunk, 0x1F);
        assert_eq!(v.play_cb_game_state_change, 0x20);
        assert_eq!(v.play_cb_abilities, 0x36);
        assert_eq!(v.play_cb_position, 0x3E);
        assert_eq!(v.play_cb_update_view_position, 0x50);
        assert_eq!(v.play_sb_teleport_confirm, 0x00);
        assert_eq!(v.play_sb_move_rot, 0x18);
        assert_eq!(v.play_sb_move_ground, 0x19);
        assert_eq!(v.play_cb_entity_velocity, 0x56);
        assert_eq!(v.play_cb_respawn, 0x43);
        assert_eq!(v.play_cb_rel_entity_move, 0x2C);
        assert_eq!(v.play_cb_entity_move_look, 0x2D);
        assert_eq!(v.play_cb_entity_position_sync, None);
        assert_eq!(v.play_cb_block_change, 0x09);
        assert_eq!(v.play_cb_multi_block_change, 0x45);
        assert_eq!(v.play_sb_held_item_slot, Some(0x2B));
        assert_eq!(v.play_cb_held_item_slot, 0x4F);
        assert_eq!(v.play_sb_entity_action, 0x21);
        assert_eq!(v.play_sb_player_input, None);
        assert_eq!(v.play_cb_update_health, 0x59);
        assert_eq!(v.play_cb_open_horse_window, 0x21);
        assert_eq!(v.play_sb_player_action, 0x20);
        assert_eq!(v.play_sb_use_item_on, 0x34);
        assert_eq!(v.play_sb_swing, Some(0x32));
        assert_eq!(v.play_cb_entity_effect, 0x6E);
        assert_eq!(v.play_cb_remove_entity_effect, 0x41);
        assert_eq!(v.play_cb_update_attributes, 0x6D);
        assert_eq!(v.play_cb_set_passengers, 0x5B);
        assert_eq!(v.play_cb_explosion, Some(0x1E));
        assert_eq!(v.play_cb_entity_equipment, 0x57);

        let v = ids(765).unwrap(); // 1.20.3-1.20.4
        assert_eq!(v.play_cb_update_objectives, 0x5C);
        assert_eq!(v.play_cb_display_objective, 0x55);
        assert_eq!(v.play_cb_update_score, 0x5F);
        assert_eq!(v.play_cb_reset_score, Some(0x42));
        assert_eq!(v.play_cb_teams, 0x5E);
        assert_eq!(v.play_cb_keepalive, 0x24);
        assert_eq!(v.play_sb_keepalive, 0x15);
        assert_eq!(v.play_cb_entity_metadata, 0x56);
        assert_eq!(v.play_cb_remove_entities, 0x40);
        assert_eq!(v.play_cb_head_rotation, 0x46);
        assert_eq!(v.play_cb_entity_rotation, 0x2E);
        assert_eq!(v.play_cb_entity_teleport, 0x6D);
        assert_eq!(v.play_sb_interact, 0x13);
        assert_eq!(v.play_sb_attack, None);
        assert_eq!(v.play_sb_move_pos, 0x17);
        assert_eq!(v.play_sb_move_pos_rot, 0x18);
        assert_eq!(v.play_cb_block_change, 0x09);
        assert_eq!(v.play_cb_multi_block_change, 0x47);
        assert_eq!(v.play_sb_held_item_slot, Some(0x2C));
        assert_eq!(v.play_cb_held_item_slot, 0x51);
        assert_eq!(v.play_sb_entity_action, 0x22);
        assert_eq!(v.play_sb_player_input, None);
        assert_eq!(v.play_cb_update_health, 0x5B);
        assert_eq!(v.play_cb_open_horse_window, 0x21);
        assert_eq!(v.play_sb_player_action, 0x21);
        assert_eq!(v.play_sb_use_item_on, 0x35);
        assert_eq!(v.play_sb_swing, Some(0x33));
        assert_eq!(v.play_cb_entity_effect, 0x72);
        assert_eq!(v.play_cb_remove_entity_effect, 0x41);
        assert_eq!(v.play_cb_update_attributes, 0x71);
        assert_eq!(v.play_cb_set_passengers, 0x5D);
        assert_eq!(v.play_cb_explosion, Some(0x1E));
        assert_eq!(v.play_cb_entity_equipment, 0x59);

        let v = ids(769).unwrap(); // 1.21.4
        assert_eq!(v.play_sb_player_action, 0x27);
        assert_eq!(v.play_sb_use_item_on, 0x3C);
        assert_eq!(v.play_sb_entity_action, 0x28);
        assert_eq!(v.play_sb_player_input, Some(0x29));
        assert_eq!(v.play_sb_swing, Some(0x3A));
        assert_eq!(v.play_cb_update_objectives, 0x64);
        assert_eq!(v.play_cb_display_objective, 0x5C);
        assert_eq!(v.play_cb_update_score, 0x68);
        assert_eq!(v.play_cb_reset_score, Some(0x49));
        assert_eq!(v.play_cb_teams, 0x67);
        assert_eq!(v.play_cb_keepalive, 0x27);
        assert_eq!(v.play_sb_keepalive, 0x1A);
        assert_eq!(v.play_cb_entity_metadata, 0x5D);
        assert_eq!(v.play_cb_entity_effect, 0x7D);
        assert_eq!(v.play_cb_remove_entity_effect, 0x48);
        assert_eq!(v.play_cb_update_attributes, 0x7C);
        assert_eq!(v.play_cb_set_passengers, 0x65);
        assert_eq!(v.play_cb_explosion, Some(0x21));
        assert_eq!(v.play_cb_entity_equipment, 0x60);
        assert_eq!(v.play_cb_remove_entities, 0x47);
        assert_eq!(v.play_cb_head_rotation, 0x4D);
        assert_eq!(v.play_cb_entity_rotation, 0x32);
        assert_eq!(v.play_cb_entity_teleport, 0x77);
        assert_eq!(v.play_sb_interact, 0x18);
        assert_eq!(v.play_sb_attack, None);
        assert_eq!(v.play_sb_move_pos, 0x1C);
        assert_eq!(v.play_sb_move_pos_rot, 0x1D);
        assert_eq!(v.play_sb_held_item_slot, Some(0x33));
        assert_eq!(v.play_cb_held_item_slot, 0x63);
        assert_eq!(v.play_sb_entity_action, 0x28);
        assert_eq!(v.play_sb_player_input, Some(0x29));
        assert_eq!(v.play_cb_update_health, 0x62);
        assert_eq!(v.play_cb_open_horse_window, 0x24);

        let v = ids(774).unwrap(); // 1.21.11
        assert_eq!(v.play_sb_player_action, 0x28);
        assert_eq!(v.play_sb_use_item_on, 0x3F);
        assert_eq!(v.play_sb_entity_action, 0x29);
        assert_eq!(v.play_sb_player_input, Some(0x2A));
        assert_eq!(v.play_sb_swing, Some(0x3C));
        assert_eq!(v.play_cb_system_chat, 0x77);
        assert_eq!(v.play_sb_unsigned_command, Some(0x06));
        assert_eq!(v.play_cb_plugin, 0x18);
        assert_eq!(v.play_sb_plugin, 0x15);
        assert_eq!(v.play_sb_chat, 0x08);
        assert_eq!(v.play_cb_update_objectives, 0x68);
        assert_eq!(v.play_cb_display_objective, 0x60);
        assert_eq!(v.play_cb_update_score, 0x6C);
        assert_eq!(v.play_cb_reset_score, Some(0x4D));
        assert_eq!(v.play_cb_teams, 0x6B);
        assert_eq!(v.play_cb_keepalive, 0x2B);
        assert_eq!(v.play_sb_keepalive, 0x1B);
        assert_eq!(v.play_cb_title_text, 0x70);
        assert_eq!(v.play_cb_title_subtitle, 0x6E);
        assert_eq!(v.play_cb_title_times, 0x71);
        assert_eq!(v.play_cb_action_bar, 0x55);
        assert_eq!(v.play_cb_entity_sound, 0x72);
        assert_eq!(v.play_cb_stop_sound, 0x75);
        assert_eq!(v.play_cb_open_screen, 0x39);
        assert_eq!(v.play_cb_container_content, 0x12);
        assert_eq!(v.play_cb_container_close, 0x11);
        assert_eq!(v.play_sb_container_click, 0x11);
        assert_eq!(v.play_sb_container_close, 0x12);
        assert_eq!(v.play_cb_entity_metadata, 0x61);
        assert_eq!(v.play_cb_entity_effect, 0x82);
        assert_eq!(v.play_cb_remove_entity_effect, 0x4C);
        assert_eq!(v.play_cb_update_attributes, 0x81);
        assert_eq!(v.play_cb_set_passengers, 0x69);
        assert_eq!(v.play_cb_explosion, Some(0x24));
        assert_eq!(v.play_cb_entity_equipment, 0x64);
        assert_eq!(v.play_cb_remove_entities, 0x4B);
        assert_eq!(v.play_cb_head_rotation, 0x51);
        assert_eq!(v.play_cb_entity_rotation, 0x36);
        assert_eq!(v.play_cb_entity_teleport, 0x7B);
        assert_eq!(v.play_sb_interact, 0x19);
        assert_eq!(v.play_sb_attack, None);
        assert_eq!(v.play_sb_move_pos, 0x1D);
        assert_eq!(v.play_sb_move_pos_rot, 0x1E);
        assert_eq!(v.play_cb_block_change, 0x08);
        assert_eq!(v.play_cb_multi_block_change, 0x52);
        assert_eq!(v.play_sb_held_item_slot, Some(0x34));
        assert_eq!(v.play_cb_held_item_slot, 0x67);
        assert_eq!(v.play_sb_entity_action, 0x29);
        assert_eq!(v.play_sb_player_input, Some(0x2A));
        assert_eq!(v.play_cb_update_health, 0x66);
        assert_eq!(v.play_cb_open_horse_window, 0x28);

        let v = ids(766).unwrap(); // 1.20.5-1.20.6
        assert_eq!(v.play_cb_block_change, 0x09);
        assert_eq!(v.play_cb_multi_block_change, 0x49);
        assert_eq!(v.play_sb_player_action, 0x24);
        assert_eq!(v.play_sb_use_item_on, 0x38);
        assert_eq!(v.play_sb_entity_action, 0x25);
        assert_eq!(v.play_sb_player_input, None);
        assert_eq!(v.play_sb_swing, Some(0x36));
        assert_eq!(v.play_cb_teams, 0x60);
        assert_eq!(v.play_cb_title_text, 0x65);
        assert_eq!(v.play_cb_title_subtitle, 0x63);
        assert_eq!(v.play_cb_title_times, 0x66);
        assert_eq!(v.play_cb_action_bar, 0x4C);
        assert_eq!(v.play_cb_entity_sound, 0x67);
        assert_eq!(v.play_cb_stop_sound, 0x6A);
        assert_eq!(v.play_cb_open_screen, 0x33);
        assert_eq!(v.play_cb_container_content, 0x13);
        assert_eq!(v.play_cb_container_close, 0x12);
        assert_eq!(v.play_sb_container_click, 0x0E);
        assert_eq!(v.play_sb_container_close, 0x0F);
        assert_eq!(v.play_cb_entity_metadata, 0x58);
        assert_eq!(v.play_cb_remove_entities, 0x42);
        assert_eq!(v.play_cb_head_rotation, 0x48);
        assert_eq!(v.play_cb_entity_rotation, 0x30);
        assert_eq!(v.play_cb_entity_teleport, 0x70);
        assert_eq!(v.play_sb_interact, 0x16);
        assert_eq!(v.play_sb_attack, None);
        assert_eq!(v.play_sb_move_pos, 0x1A);
        assert_eq!(v.play_sb_move_pos_rot, 0x1B);
        assert_eq!(v.play_sb_held_item_slot, Some(0x2F));
        assert_eq!(v.play_cb_held_item_slot, 0x53);
        assert_eq!(v.play_sb_entity_action, 0x25);
        assert_eq!(v.play_sb_player_input, None);
        assert_eq!(v.play_cb_update_health, 0x5D);
        assert_eq!(v.play_cb_open_horse_window, 0x23);
        assert_eq!(v.play_cb_entity_effect, 0x76);
        assert_eq!(v.play_cb_remove_entity_effect, 0x43);
        assert_eq!(v.play_cb_update_attributes, 0x75);
        assert_eq!(v.play_cb_set_passengers, 0x5F);
        assert_eq!(v.play_cb_explosion, Some(0x20));
        assert_eq!(v.play_cb_entity_equipment, 0x5B);

        let v = ids(768).unwrap(); // 1.21.2-1.21.3
        assert_eq!(v.play_cb_block_change, 0x09);
        assert_eq!(v.play_cb_multi_block_change, 0x4E);
        assert_eq!(v.play_sb_player_action, 0x26);
        assert_eq!(v.play_sb_use_item_on, 0x3A);
        assert_eq!(v.play_sb_entity_action, 0x27);
        assert_eq!(v.play_sb_player_input, Some(0x28));
        assert_eq!(v.play_sb_swing, Some(0x38));
        assert_eq!(v.play_cb_teams, 0x67);
        assert_eq!(v.play_cb_title_text, 0x6C);
        assert_eq!(v.play_cb_title_subtitle, 0x6A);
        assert_eq!(v.play_cb_title_times, 0x6D);
        assert_eq!(v.play_cb_action_bar, 0x51);
        assert_eq!(v.play_cb_entity_sound, 0x6E);
        assert_eq!(v.play_cb_stop_sound, 0x71);
        assert_eq!(v.play_cb_open_screen, 0x35);
        assert_eq!(v.play_cb_container_content, 0x13);
        assert_eq!(v.play_cb_container_close, 0x12);
        assert_eq!(v.play_sb_container_click, 0x10);
        assert_eq!(v.play_sb_container_close, 0x11);
        assert_eq!(v.play_cb_entity_metadata, 0x5D);
        assert_eq!(v.play_cb_entity_effect, 0x7D);
        assert_eq!(v.play_cb_remove_entity_effect, 0x48);
        assert_eq!(v.play_cb_update_attributes, 0x7C);
        assert_eq!(v.play_cb_set_passengers, 0x65);
        assert_eq!(v.play_cb_explosion, Some(0x21));
        assert_eq!(v.play_cb_entity_equipment, 0x60);
        assert_eq!(v.play_cb_remove_entities, 0x47);
        assert_eq!(v.play_cb_head_rotation, 0x4D);
        assert_eq!(v.play_cb_entity_rotation, 0x32);
        assert_eq!(v.play_cb_entity_teleport, 0x77);
        assert_eq!(v.play_sb_interact, 0x18);
        assert_eq!(v.play_sb_attack, None);
        assert_eq!(v.play_sb_move_pos, 0x1C);
        assert_eq!(v.play_sb_move_pos_rot, 0x1D);
        assert_eq!(v.play_sb_held_item_slot, Some(0x31));
        assert_eq!(v.play_cb_held_item_slot, 0x63);
        assert_eq!(v.play_sb_entity_action, 0x27);
        assert_eq!(v.play_sb_player_input, Some(0x28));
        assert_eq!(v.play_cb_update_health, 0x62);
        assert_eq!(v.play_cb_open_horse_window, 0x24);

        let v = ids(770).unwrap(); // 1.21.5
        assert_eq!(v.play_cb_block_change, 0x08);
        assert_eq!(v.play_cb_multi_block_change, 0x4D);
        assert_eq!(v.play_sb_player_action, 0x27);
        assert_eq!(v.play_sb_use_item_on, 0x3E);
        assert_eq!(v.play_sb_entity_action, 0x28);
        assert_eq!(v.play_sb_player_input, Some(0x29));
        assert_eq!(v.play_sb_swing, Some(0x3B));
        assert_eq!(v.play_cb_teams, 0x66);
        assert_eq!(v.play_cb_title_text, 0x6B);
        assert_eq!(v.play_cb_title_subtitle, 0x69);
        assert_eq!(v.play_cb_title_times, 0x6C);
        assert_eq!(v.play_cb_action_bar, 0x50);
        assert_eq!(v.play_cb_entity_sound, 0x6D);
        assert_eq!(v.play_cb_stop_sound, 0x70);
        assert_eq!(v.play_cb_open_screen, 0x34);
        assert_eq!(v.play_cb_container_content, 0x12);
        assert_eq!(v.play_cb_container_close, 0x11);
        assert_eq!(v.play_sb_container_click, 0x10);
        assert_eq!(v.play_sb_container_close, 0x11);
        assert_eq!(v.play_cb_entity_metadata, 0x5C);
        assert_eq!(v.play_cb_entity_effect, 0x7D);
        assert_eq!(v.play_cb_remove_entity_effect, 0x47);
        assert_eq!(v.play_cb_update_attributes, 0x7C);
        assert_eq!(v.play_cb_set_passengers, 0x64);
        assert_eq!(v.play_cb_explosion, Some(0x20));
        assert_eq!(v.play_cb_entity_equipment, 0x5F);
        assert_eq!(v.play_cb_remove_entities, 0x46);
        assert_eq!(v.play_cb_head_rotation, 0x4C);
        assert_eq!(v.play_cb_entity_rotation, 0x31);
        assert_eq!(v.play_cb_entity_teleport, 0x76);
        assert_eq!(v.play_sb_interact, 0x18);
        assert_eq!(v.play_sb_attack, None);
        assert_eq!(v.play_sb_move_pos, 0x1C);
        assert_eq!(v.play_sb_move_pos_rot, 0x1D);
        assert_eq!(v.play_sb_held_item_slot, Some(0x33));
        assert_eq!(v.play_cb_held_item_slot, 0x62);
        assert_eq!(v.play_sb_entity_action, 0x28);
        assert_eq!(v.play_sb_player_input, Some(0x29));
        assert_eq!(v.play_cb_update_health, 0x61);
        assert_eq!(v.play_cb_open_horse_window, 0x23);

        let v = ids(771).unwrap(); // 1.21.6
        assert_eq!(v.play_sb_player_action, 0x28);
        assert_eq!(v.play_sb_use_item_on, 0x3F);
        assert_eq!(v.play_sb_entity_action, 0x29);
        assert_eq!(v.play_sb_player_input, Some(0x2A));
        assert_eq!(v.play_sb_swing, Some(0x3C));
        assert_eq!(v.play_cb_teams, 0x66);
        assert_eq!(v.play_cb_title_text, 0x6B);
        assert_eq!(v.play_cb_title_subtitle, 0x69);
        assert_eq!(v.play_cb_title_times, 0x6C);
        assert_eq!(v.play_cb_action_bar, 0x50);
        assert_eq!(v.play_cb_entity_sound, 0x6D);
        assert_eq!(v.play_cb_stop_sound, 0x70);
        assert_eq!(v.play_cb_open_screen, 0x34);
        assert_eq!(v.play_cb_container_content, 0x12);
        assert_eq!(v.play_cb_container_close, 0x11);
        assert_eq!(v.play_sb_container_click, 0x11);
        assert_eq!(v.play_sb_container_close, 0x12);
        assert_eq!(v.play_cb_entity_metadata, 0x5C);
        assert_eq!(v.play_cb_entity_effect, 0x7D);
        assert_eq!(v.play_cb_remove_entity_effect, 0x47);
        assert_eq!(v.play_cb_update_attributes, 0x7C);
        assert_eq!(v.play_cb_set_passengers, 0x64);
        assert_eq!(v.play_cb_explosion, Some(0x20));
        assert_eq!(v.play_cb_entity_equipment, 0x5F);
        assert_eq!(v.play_cb_remove_entities, 0x46);
        assert_eq!(v.play_cb_head_rotation, 0x4C);
        assert_eq!(v.play_cb_entity_rotation, 0x31);
        assert_eq!(v.play_cb_entity_teleport, 0x76);
        assert_eq!(v.play_sb_interact, 0x19);
        assert_eq!(v.play_sb_attack, None);
        assert_eq!(v.play_sb_move_pos, 0x1D);
        assert_eq!(v.play_sb_move_pos_rot, 0x1E);
        assert_eq!(v.play_sb_held_item_slot, Some(0x34));
        assert_eq!(v.play_cb_held_item_slot, 0x62);
        assert_eq!(v.play_sb_entity_action, 0x29);
        assert_eq!(v.play_sb_player_input, Some(0x2A));
        assert_eq!(v.play_cb_update_health, 0x61);
        assert_eq!(v.play_cb_open_horse_window, 0x23);

        let v = ids(775).unwrap(); // 26.1
        assert_eq!(v.play_sb_player_action, 0x29);
        assert_eq!(v.play_sb_use_item_on, 0x42);
        assert_eq!(v.play_sb_entity_action, 0x2A);
        assert_eq!(v.play_sb_player_input, Some(0x2B));
        assert_eq!(v.play_sb_swing, Some(0x3F));
        assert_eq!(v.play_cb_spawn_entity, 0x01);
        assert_eq!(v.play_cb_entity_metadata, 0x63);
        assert_eq!(v.play_cb_entity_effect, 0x84);
        assert_eq!(v.play_cb_remove_entity_effect, 0x4E);
        assert_eq!(v.play_cb_update_attributes, 0x83);
        assert_eq!(v.play_cb_set_passengers, 0x6B);
        assert_eq!(v.play_cb_explosion, Some(0x24));
        assert_eq!(v.play_cb_entity_equipment, 0x66);
        assert_eq!(v.play_cb_remove_entities, 0x4D);
        assert_eq!(v.play_cb_head_rotation, 0x53);
        assert_eq!(v.play_cb_entity_rotation, 0x38);
        assert_eq!(v.play_cb_entity_teleport, 0x7D);
        assert_eq!(v.play_sb_interact, 0x1A);
        assert_eq!(v.play_sb_attack, Some(0x01));
        assert_eq!(v.play_sb_move_pos, 0x1E);
        assert_eq!(v.play_sb_move_pos_rot, 0x1F);
        assert_eq!(v.play_cb_login, 0x31);
        assert_eq!(v.play_cb_map_chunk, 0x2D);
        assert_eq!(v.play_cb_unload_chunk, 0x25);
        assert_eq!(v.play_cb_game_state_change, 0x26);
        assert_eq!(v.play_cb_abilities, 0x40);
        assert_eq!(v.play_cb_position, 0x48);
        assert_eq!(v.play_cb_update_view_position, 0x5E);
        assert_eq!(v.play_sb_teleport_confirm, 0x00);
        assert_eq!(v.play_cb_block_change, 0x08);
        assert_eq!(v.play_cb_multi_block_change, 0x54);

        let v = ids(776).unwrap(); // 26.2
        assert_eq!(v.play_cb_block_change, 0x08);
        assert_eq!(v.play_cb_multi_block_change, 0x54);
        assert_eq!(v.play_sb_player_action, 0x29);
        assert_eq!(v.play_sb_use_item_on, 0x42);
        assert_eq!(v.play_sb_entity_action, 0x2A);
        assert_eq!(v.play_sb_player_input, Some(0x2B));
        assert_eq!(v.play_sb_swing, Some(0x3F));
        assert_eq!(v.play_cb_plugin, 0x18);
        assert_eq!(v.play_sb_plugin, 0x16);
        assert_eq!(v.play_sb_chat, 0x09);
        assert_eq!(v.play_cb_update_objectives, 0x6A);
        assert_eq!(v.play_cb_display_objective, 0x62);
        assert_eq!(v.play_cb_update_score, 0x6E);
        assert_eq!(v.play_cb_reset_score, Some(0x4F));
        assert_eq!(v.play_cb_teams, 0x6D);
        assert_eq!(v.play_cb_keepalive, 0x2C);
        assert_eq!(v.play_sb_keepalive, 0x1C);
        assert_eq!(v.play_cb_title_text, 0x72);
        assert_eq!(v.play_cb_title_subtitle, 0x70);
        assert_eq!(v.play_cb_title_times, 0x73);
        assert_eq!(v.play_cb_action_bar, 0x57);
        assert_eq!(v.play_cb_entity_sound, 0x74);
        assert_eq!(v.play_cb_stop_sound, 0x77);
        assert_eq!(v.play_cb_open_screen, 0x3B);
        assert_eq!(v.play_cb_container_content, 0x12);
        assert_eq!(v.play_cb_container_close, 0x11);
        assert_eq!(v.play_sb_container_click, 0x12);
        assert_eq!(v.play_sb_container_close, 0x13);
        assert_eq!(v.play_cb_spawn_entity, 0x01);
        assert_eq!(v.play_cb_entity_metadata, 0x63);
        assert_eq!(v.play_cb_entity_effect, 0x84);
        assert_eq!(v.play_cb_remove_entity_effect, 0x4E);
        assert_eq!(v.play_cb_update_attributes, 0x83);
        assert_eq!(v.play_cb_set_passengers, 0x6B);
        assert_eq!(v.play_cb_explosion, Some(0x24));
        assert_eq!(v.play_cb_entity_equipment, 0x66);
        assert_eq!(v.play_cb_remove_entities, 0x4D);
        assert_eq!(v.play_cb_head_rotation, 0x53);
        assert_eq!(v.play_cb_entity_rotation, 0x38);
        assert_eq!(v.play_cb_entity_teleport, 0x7D);
        assert_eq!(v.play_sb_interact, 0x1A);
        assert_eq!(v.play_sb_attack, Some(0x01));
        assert_eq!(v.play_sb_move_pos, 0x1E);
        assert_eq!(v.play_sb_move_pos_rot, 0x1F);
        assert_eq!(v.play_cb_login, 0x31);
        assert_eq!(v.play_cb_map_chunk, 0x2D);
        assert_eq!(v.play_cb_unload_chunk, 0x25);
        assert_eq!(v.play_cb_game_state_change, 0x26);
        assert_eq!(v.play_cb_abilities, 0x40);
        assert_eq!(v.play_cb_position, 0x48);
        assert_eq!(v.play_cb_update_view_position, 0x5E);
        assert_eq!(v.play_sb_teleport_confirm, 0x00);
        assert_eq!(v.play_sb_move_rot, 0x20);
        assert_eq!(v.play_sb_move_ground, 0x21);
        assert_eq!(v.play_cb_entity_velocity, 0x65);
        assert_eq!(v.play_cb_respawn, 0x52);
        assert_eq!(v.play_cb_rel_entity_move, 0x35);
        assert_eq!(v.play_cb_entity_move_look, 0x36);
        assert_eq!(v.play_cb_entity_position_sync, Some(0x23));
        assert_eq!(v.play_sb_held_item_slot, Some(0x35));
        assert_eq!(v.play_cb_held_item_slot, 0x69);
        assert_eq!(v.play_sb_entity_action, 0x2A);
        assert_eq!(v.play_sb_player_input, Some(0x2B));
        assert_eq!(v.play_cb_update_health, 0x68);
        assert_eq!(v.play_cb_open_horse_window, 0x29);
        assert_eq!(ids(766).unwrap().play_cb_rel_entity_move, 0x2E);
        assert_eq!(ids(766).unwrap().play_cb_entity_move_look, 0x2F);
        assert_eq!(ids(766).unwrap().play_cb_entity_position_sync, None);
        assert_eq!(ids(768).unwrap().play_cb_rel_entity_move, 0x2F);
        assert_eq!(ids(768).unwrap().play_cb_entity_move_look, 0x30);
        assert_eq!(ids(768).unwrap().play_cb_entity_position_sync, Some(0x20));
        assert_eq!(ids(770).unwrap().play_cb_rel_entity_move, 0x2E);
        assert_eq!(ids(770).unwrap().play_cb_entity_move_look, 0x2F);
        assert_eq!(ids(770).unwrap().play_cb_entity_position_sync, Some(0x1F));
        assert_eq!(ids(773).unwrap().play_cb_rel_entity_move, 0x33);
        assert_eq!(ids(773).unwrap().play_cb_entity_move_look, 0x34);
        assert_eq!(ids(773).unwrap().play_cb_entity_position_sync, Some(0x23));
        assert_eq!(v.play_cb_store_cookie, Some(0x78));
        assert_eq!(v.play_cb_transfer, Some(0x81));
        assert_eq!(v.login_cb_cookie_request, Some(0x05));
        assert_eq!(v.login_sb_cookie_response, Some(0x04));
        assert_eq!(v.cfg_cb_transfer, Some(0x0B));
        assert_eq!(ids(764).unwrap().play_cb_transfer, None);
        assert_eq!(ids(765).unwrap().play_cb_store_cookie, None);
        assert_eq!(ids(766).unwrap().play_cb_transfer, Some(0x73));
        assert_eq!(ids(766).unwrap().play_cb_store_cookie, Some(0x6B));
        assert_eq!(ids(768).unwrap().play_cb_transfer, Some(0x7A));
        assert_eq!(ids(768).unwrap().play_cb_store_cookie, Some(0x72));
        assert_eq!(ids(770).unwrap().play_cb_transfer, Some(0x7A));
        assert_eq!(ids(770).unwrap().play_cb_store_cookie, Some(0x71));
        assert_eq!(ids(773).unwrap().play_cb_transfer, Some(0x7F));
        assert_eq!(ids(773).unwrap().play_cb_store_cookie, Some(0x76));

        let v = ids(777).unwrap(); // 26.3
        assert_eq!(v.cfg_cb_transfer, Some(0x0C));
        assert_eq!(v.cfg_cb_feature_flags, 0x0D);
        assert_eq!(v.cfg_cb_tags, 0x0E);
        assert_eq!(v.cfg_cb_known_packs, Some(0x0F));
        assert_eq!(v.cfg_cb_show_dialog, Some(0x13));
        assert_eq!(v.cfg_cb_code_of_conduct, Some(0x14));
        assert_eq!(v.login_cb_cookie_request, Some(0x05));
        assert_eq!(v.login_sb_cookie_response, Some(0x04));
        assert_eq!(v.play_cb_plugin, 0x18);
        assert_eq!(v.play_sb_plugin, 0x16);
        assert_eq!(v.play_cb_disconnect, 0x20);
        assert_eq!(v.play_sb_chat, 0x09);
        assert_eq!(v.play_cb_system_chat, 0x7C);
        assert_eq!(v.play_cb_start_config, 0x78);
        assert_eq!(v.play_cb_player_info_remove, 0x46);
        assert_eq!(v.play_cb_player_info_update, 0x47);
        assert_eq!(v.play_cb_header_footer, 0x7D);
        assert_eq!(v.play_cb_update_objectives, 0x6C);
        assert_eq!(v.play_cb_display_objective, 0x64);
        assert_eq!(v.play_cb_update_score, 0x70);
        assert_eq!(v.play_cb_reset_score, Some(0x50));
        assert_eq!(v.play_cb_teams, 0x6F);
        assert_eq!(v.play_cb_keepalive, 0x2D);
        assert_eq!(v.play_sb_keepalive, 0x1C);
        assert_eq!(v.play_cb_store_cookie, Some(0x7A));
        assert_eq!(v.play_cb_transfer, Some(0x84));
        assert_eq!(v.play_cb_title_text, 0x74);
        assert_eq!(v.play_cb_title_subtitle, 0x72);
        assert_eq!(v.play_cb_title_times, 0x75);
        assert_eq!(v.play_cb_action_bar, 0x59);
        assert_eq!(v.play_cb_entity_sound, 0x76);
        assert_eq!(v.play_cb_stop_sound, 0x79);
        assert_eq!(v.play_cb_open_screen, 0x3C);
        assert_eq!(v.play_cb_container_content, 0x12);
        assert_eq!(v.play_cb_container_close, 0x11);
        assert_eq!(v.play_sb_container_click, 0x12);
        assert_eq!(v.play_sb_container_close, 0x13);
        assert_eq!(v.play_cb_spawn_entity, 0x01);
        assert_eq!(v.play_cb_entity_metadata, 0x65);
        assert_eq!(v.play_cb_remove_entities, 0x4E);
        assert_eq!(v.play_cb_head_rotation, 0x55);
        assert_eq!(v.play_cb_entity_rotation, 0x39);
        assert_eq!(v.play_cb_entity_teleport, 0x80);
        assert_eq!(v.play_sb_interact, 0x1A);
        assert_eq!(v.play_sb_attack, Some(0x01));
        assert_eq!(v.play_sb_move_pos, 0x1E);
        assert_eq!(v.play_sb_move_pos_rot, 0x1F);
        assert_eq!(v.play_cb_login, 0x32);
        assert_eq!(v.play_cb_map_chunk, 0x2E);
        assert_eq!(v.play_cb_unload_chunk, 0x26);
        assert_eq!(v.play_cb_game_state_change, 0x27);
        assert_eq!(v.play_cb_abilities, 0x41);
        assert_eq!(v.play_cb_position, 0x49);
        assert_eq!(v.play_cb_update_view_position, 0x60);
        assert_eq!(v.play_sb_teleport_confirm, 0x00);
        assert_eq!(v.play_sb_move_rot, 0x20);
        assert_eq!(v.play_sb_move_ground, 0x21);
        assert_eq!(v.play_cb_entity_velocity, 0x67);
        assert_eq!(v.play_cb_respawn, 0x54);
        assert_eq!(v.play_cb_rel_entity_move, 0x36);
        assert_eq!(v.play_cb_entity_move_look, 0x37);
        assert_eq!(v.play_cb_entity_position_sync, Some(0x23));
        assert_eq!(v.play_cb_block_change, 0x08);
        assert_eq!(v.play_cb_multi_block_change, 0x56);
        assert_eq!(v.play_sb_held_item_slot, Some(0x36));
        assert_eq!(v.play_cb_held_item_slot, 0x6B);
        assert_eq!(v.play_sb_entity_action, 0x2A);
        assert_eq!(v.play_sb_player_input, Some(0x2B));
        assert_eq!(v.play_cb_update_health, 0x6A);
        assert_eq!(v.play_cb_open_horse_window, 0x2A);
        assert_eq!(v.play_sb_player_action, 0x29);
        assert_eq!(v.play_sb_use_item_on, 0x42);
        assert_eq!(v.play_sb_swing, Some(0x2E));
        assert_eq!(v.play_cb_entity_effect, 0x87);
        assert_eq!(v.play_cb_remove_entity_effect, 0x4F);
        assert_eq!(v.play_cb_update_attributes, 0x86);
        assert_eq!(v.play_cb_set_passengers, 0x6D);
        assert_eq!(v.play_cb_explosion, Some(0x24));
        assert_eq!(v.play_cb_ping, 0x3E);
        assert_eq!(v.play_sb_pong, 0x2D);
        assert_eq!(v.play_cb_vehicle_move, 0x3A);
        assert_eq!(v.play_sb_vehicle_move, 0x22);
        assert_eq!(v.play_sb_use_item, 0x43);
        assert_eq!(v.play_cb_container_set_slot, 0x14);

        // Spot-check transaction, vehicle, use_item, and set_slot IDs across all protocol milestones.
        for (proto, cb_ping, sb_pong, cb_veh, sb_veh, sb_use, cb_slot) in [
            (764, 0x33, 0x23, 0x2F, 0x1A, 0x35, 0x15),
            (765, 0x33, 0x24, 0x2F, 0x1B, 0x36, 0x15),
            (766, 0x35, 0x27, 0x31, 0x1E, 0x39, 0x15),
            (767, 0x35, 0x27, 0x31, 0x1E, 0x39, 0x15),
            (768, 0x37, 0x29, 0x33, 0x20, 0x3B, 0x15),
            (769, 0x37, 0x2B, 0x33, 0x20, 0x3D, 0x15),
            (770, 0x36, 0x2B, 0x32, 0x20, 0x3F, 0x14),
            (771, 0x36, 0x2C, 0x32, 0x21, 0x40, 0x14),
            (773, 0x3B, 0x2C, 0x37, 0x21, 0x40, 0x14),
            (774, 0x3B, 0x2C, 0x37, 0x21, 0x40, 0x14),
            (775, 0x3D, 0x2D, 0x39, 0x22, 0x43, 0x14),
            (776, 0x3D, 0x2D, 0x39, 0x22, 0x43, 0x14),
            (777, 0x3E, 0x2D, 0x3A, 0x22, 0x43, 0x14),
        ] {
            let v = ids(proto).unwrap();
            assert_eq!(v.play_cb_ping, cb_ping, "play_cb_ping for {proto}");
            assert_eq!(v.play_sb_pong, sb_pong, "play_sb_pong for {proto}");
            assert_eq!(
                v.play_cb_vehicle_move, cb_veh,
                "play_cb_vehicle_move for {proto}"
            );
            assert_eq!(
                v.play_sb_vehicle_move, sb_veh,
                "play_sb_vehicle_move for {proto}"
            );
            assert_eq!(v.play_sb_use_item, sb_use, "play_sb_use_item for {proto}");
            assert_eq!(
                v.play_cb_container_set_slot, cb_slot,
                "play_cb_container_set_slot for {proto}"
            );
        }
        assert_eq!(v.play_cb_entity_equipment, 0x68);
    }

    #[test]
    fn verify_26_2_and_26_3_ids() {
        // Verified directly against Mojang official data-generator reports/packets.json
        // for 26.2 (776) and 26.3 (777), covering all anti-cheat and core proxy packet IDs.
        let v776 = ids(p::V26_2).unwrap();
        assert_eq!(v776.cfg_sb_client_info, 0x00);
        assert_eq!(v776.cfg_cb_plugin, 0x01);
        assert_eq!(v776.cfg_sb_plugin, 0x02);
        assert_eq!(v776.cfg_cb_finish, 0x03);
        assert_eq!(v776.cfg_cb_registry, 0x07);
        assert_eq!(v776.cfg_cb_transfer, Some(0x0B));
        assert_eq!(v776.cfg_cb_feature_flags, 0x0C);
        assert_eq!(v776.cfg_cb_tags, 0x0D);
        assert_eq!(v776.cfg_cb_known_packs, Some(0x0E));
        assert_eq!(v776.cfg_cb_show_dialog, Some(0x12));
        assert_eq!(v776.cfg_cb_code_of_conduct, Some(0x13));
        assert_eq!(v776.login_cb_cookie_request, Some(0x05));
        assert_eq!(v776.login_sb_cookie_response, Some(0x04));
        assert_eq!(v776.play_sb_teleport_confirm, 0x00);
        assert_eq!(v776.play_sb_attack, Some(0x01));
        assert_eq!(v776.play_sb_container_click, 0x12);
        assert_eq!(v776.play_sb_container_close, 0x13);
        assert_eq!(v776.play_sb_interact, 0x1A);
        assert_eq!(v776.play_sb_keepalive, 0x1C);
        assert_eq!(v776.play_sb_move_pos, 0x1E);
        assert_eq!(v776.play_sb_move_pos_rot, 0x1F);
        assert_eq!(v776.play_sb_move_rot, 0x20);
        assert_eq!(v776.play_sb_move_ground, 0x21);
        assert_eq!(v776.play_sb_player_action, 0x29);
        assert_eq!(v776.play_sb_entity_action, 0x2A);
        assert_eq!(v776.play_sb_player_input, Some(0x2B));
        assert_eq!(v776.play_sb_held_item_slot, Some(0x35));
        assert_eq!(v776.play_sb_swing, Some(0x3F));
        assert_eq!(v776.play_cb_spawn_entity, 0x01);
        assert_eq!(v776.play_cb_block_change, 0x08);
        assert_eq!(v776.play_cb_container_close, 0x11);
        assert_eq!(v776.play_cb_entity_position_sync, Some(0x23));
        assert_eq!(v776.play_cb_explosion, Some(0x24));
        assert_eq!(v776.play_cb_unload_chunk, 0x25);
        assert_eq!(v776.play_cb_game_state_change, 0x26);
        assert_eq!(v776.play_cb_open_horse_window, 0x29);
        assert_eq!(v776.play_cb_keepalive, 0x2C);
        assert_eq!(v776.play_cb_map_chunk, 0x2D);
        assert_eq!(v776.play_cb_login, 0x31);
        assert_eq!(v776.play_cb_rel_entity_move, 0x35);
        assert_eq!(v776.play_cb_entity_move_look, 0x36);
        assert_eq!(v776.play_cb_open_screen, 0x3B);
        assert_eq!(v776.play_cb_abilities, 0x40);
        assert_eq!(v776.play_cb_position, 0x48);
        assert_eq!(v776.play_cb_remove_entities, 0x4D);
        assert_eq!(v776.play_cb_remove_entity_effect, 0x4E);
        assert_eq!(v776.play_cb_respawn, 0x52);
        assert_eq!(v776.play_cb_multi_block_change, 0x54);
        assert_eq!(v776.play_cb_update_view_position, 0x5E);
        assert_eq!(v776.play_cb_entity_metadata, 0x63);
        assert_eq!(v776.play_cb_entity_velocity, 0x65);
        assert_eq!(v776.play_cb_update_health, 0x68);
        assert_eq!(v776.play_cb_held_item_slot, 0x69);
        assert_eq!(v776.play_cb_set_passengers, 0x6B);
        assert_eq!(v776.play_cb_entity_teleport, 0x7D);
        assert_eq!(v776.play_cb_update_attributes, 0x83);
        assert_eq!(v776.play_cb_entity_effect, 0x84);

        let v777 = ids(p::V26_3).unwrap();
        assert_eq!(v777.cfg_sb_client_info, 0x00);
        assert_eq!(v777.cfg_cb_plugin, 0x01);
        assert_eq!(v777.cfg_sb_plugin, 0x02);
        assert_eq!(v777.cfg_cb_finish, 0x03);
        assert_eq!(v777.cfg_cb_registry, 0x07);
        assert_eq!(v777.cfg_cb_transfer, Some(0x0C));
        assert_eq!(v777.cfg_cb_feature_flags, 0x0D);
        assert_eq!(v777.cfg_cb_tags, 0x0E);
        assert_eq!(v777.cfg_cb_known_packs, Some(0x0F));
        assert_eq!(v777.cfg_cb_show_dialog, Some(0x13));
        assert_eq!(v777.cfg_cb_code_of_conduct, Some(0x14));
        assert_eq!(v777.login_cb_cookie_request, Some(0x05));
        assert_eq!(v777.login_sb_cookie_response, Some(0x04));
        assert_eq!(v777.play_sb_teleport_confirm, 0x00);
        assert_eq!(v777.play_sb_attack, Some(0x01));
        assert_eq!(v777.play_sb_container_click, 0x12);
        assert_eq!(v777.play_sb_container_close, 0x13);
        assert_eq!(v777.play_sb_interact, 0x1A);
        assert_eq!(v777.play_sb_keepalive, 0x1C);
        assert_eq!(v777.play_sb_move_pos, 0x1E);
        assert_eq!(v777.play_sb_move_pos_rot, 0x1F);
        assert_eq!(v777.play_sb_move_rot, 0x20);
        assert_eq!(v777.play_sb_move_ground, 0x21);
        assert_eq!(v777.play_sb_player_action, 0x29);
        assert_eq!(v777.play_sb_entity_action, 0x2A);
        assert_eq!(v777.play_sb_player_input, Some(0x2B));
        assert_eq!(v777.play_sb_swing, Some(0x2E));
        assert_eq!(v777.play_sb_held_item_slot, Some(0x36));
        assert_eq!(v777.play_cb_spawn_entity, 0x01);
        assert_eq!(v777.play_cb_block_change, 0x08);
        assert_eq!(v777.play_cb_container_close, 0x11);
        assert_eq!(v777.play_cb_entity_position_sync, Some(0x23));
        assert_eq!(v777.play_cb_explosion, Some(0x24));
        assert_eq!(v777.play_cb_unload_chunk, 0x26);
        assert_eq!(v777.play_cb_game_state_change, 0x27);
        assert_eq!(v777.play_cb_open_horse_window, 0x2A);
        assert_eq!(v777.play_cb_keepalive, 0x2D);
        assert_eq!(v777.play_cb_map_chunk, 0x2E);
        assert_eq!(v777.play_cb_login, 0x32);
        assert_eq!(v777.play_cb_rel_entity_move, 0x36);
        assert_eq!(v777.play_cb_entity_move_look, 0x37);
        assert_eq!(v777.play_cb_open_screen, 0x3C);
        assert_eq!(v777.play_cb_abilities, 0x41);
        assert_eq!(v777.play_cb_position, 0x49);
        assert_eq!(v777.play_cb_remove_entities, 0x4E);
        assert_eq!(v777.play_cb_remove_entity_effect, 0x4F);
        assert_eq!(v777.play_cb_respawn, 0x54);
        assert_eq!(v777.play_cb_multi_block_change, 0x56);
        assert_eq!(v777.play_cb_update_view_position, 0x60);
        assert_eq!(v777.play_cb_entity_metadata, 0x65);
        assert_eq!(v777.play_cb_entity_velocity, 0x67);
        assert_eq!(v777.play_cb_update_health, 0x6A);
        assert_eq!(v777.play_cb_held_item_slot, 0x6B);
        assert_eq!(v777.play_cb_set_passengers, 0x6D);
        assert_eq!(v777.play_cb_entity_teleport, 0x80);
        assert_eq!(v777.play_cb_update_attributes, 0x86);
        assert_eq!(v777.play_cb_entity_effect, 0x87);
    }
}
