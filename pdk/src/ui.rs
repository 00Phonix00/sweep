//! Plugin API 1.4: titles, action bar, sounds and GUI menus (see "Titles, sounds and menus" in docs/plugins.md).

use std::borrow::Borrow;

use serde::Serialize;
use serde_json::Value;

use crate::abi::{Error, host_call};
use crate::host::parse_ok;
use crate::hud::{is_false, parse_updated};

/// Title, subtitle, and fade/stay timings (in ticks) for [`title`].
///
/// `None` fields are omitted from the JSON request; Sweep defaults omitted timings to
/// `10` / `70` / `20` ticks whenever `title` or `subtitle` is present.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Title {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fade_in: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stay: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fade_out: Option<u32>,
}

impl Title {
    /// Creates an empty [`Title`] (all fields `None`).
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the main title text (supports `&` color codes and HUD placeholders).
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Sets the subtitle text (supports `&` color codes and HUD placeholders).
    pub fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// Sets the fade-in duration in ticks (20 ticks = 1 second).
    pub fn fade_in(mut self, ticks: u32) -> Self {
        self.fade_in = Some(ticks);
        self
    }

    /// Sets the stay duration in ticks (20 ticks = 1 second).
    pub fn stay(mut self, ticks: u32) -> Self {
        self.stay = Some(ticks);
        self
    }

    /// Sets the fade-out duration in ticks (20 ticks = 1 second).
    pub fn fade_out(mut self, ticks: u32) -> Self {
        self.fade_out = Some(ticks);
        self
    }

    /// Sets `fade_in`, `stay`, and `fade_out` together in ticks.
    pub fn times(mut self, fade_in: u32, stay: u32, fade_out: u32) -> Self {
        self.fade_in = Some(fade_in);
        self.stay = Some(stay);
        self.fade_out = Some(fade_out);
        self
    }
}

#[derive(Serialize)]
struct TitleRequest<'a> {
    op: &'static str,
    player: &'a str,
    #[serde(flatten)]
    title: &'a Title,
}

#[derive(Serialize)]
struct ClearTitleRequest<'a> {
    op: &'static str,
    player: &'a str,
    clear: bool,
}

fn title_request(player: &str, title: &Title) -> Result<Value, Error> {
    Ok(serde_json::to_value(TitleRequest {
        op: "title",
        player,
        title,
    })?)
}

fn clear_title_request(player: &str) -> Result<Value, Error> {
    Ok(serde_json::to_value(ClearTitleRequest {
        op: "title",
        player,
        clear: true,
    })?)
}

/// Sends a title/subtitle to `player` (name, UUID, or `"*"`). Returns players reached.
pub fn title(player: &str, title: impl Borrow<Title>) -> Result<usize, Error> {
    let val = host_call(&title_request(player, title.borrow())?)?;
    parse_updated(val)
}

/// Clears and resets any active title for `player` (name, UUID, or `"*"`). Returns players reached.
pub fn clear_title(player: &str) -> Result<usize, Error> {
    let val = host_call(&clear_title_request(player)?)?;
    parse_updated(val)
}

#[derive(Serialize)]
struct ActionBarRequest<'a> {
    op: &'static str,
    player: &'a str,
    text: &'a str,
}

fn actionbar_request(player: &str, text: &str) -> Result<Value, Error> {
    Ok(serde_json::to_value(ActionBarRequest {
        op: "actionbar",
        player,
        text,
    })?)
}

/// Shows an action bar message above the hotbar for `player` (name, UUID, or `"*"`).
///
/// Supports `&` color codes and HUD placeholders. Returns players reached.
pub fn actionbar(player: &str, text: &str) -> Result<usize, Error> {
    let val = host_call(&actionbar_request(player, text)?)?;
    parse_updated(val)
}

/// Minecraft sound source categories accepted by [`Sound`] and [`stop_sound`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SoundCategory {
    Master,
    Music,
    Record,
    Weather,
    Block,
    Hostile,
    Neutral,
    Player,
    Ambient,
    Voice,
    /// Requires Minecraft 1.21.6+ (protocol 771); older clients map this to `master`.
    Ui,
}

impl SoundCategory {
    /// Returns the wire category name expected by Sweep.
    pub const fn as_str(self) -> &'static str {
        match self {
            SoundCategory::Master => "master",
            SoundCategory::Music => "music",
            SoundCategory::Record => "record",
            SoundCategory::Weather => "weather",
            SoundCategory::Block => "block",
            SoundCategory::Hostile => "hostile",
            SoundCategory::Neutral => "neutral",
            SoundCategory::Player => "player",
            SoundCategory::Ambient => "ambient",
            SoundCategory::Voice => "voice",
            SoundCategory::Ui => "ui",
        }
    }
}

impl From<SoundCategory> for String {
    fn from(category: SoundCategory) -> Self {
        category.as_str().to_owned()
    }
}

/// Sound effect parameters for [`sound`].
///
/// `None` optional fields are omitted from JSON (Sweep defaults to `"master"`, `1.0`, `1.0`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Sound {
    /// Sound key with or without the `minecraft:` namespace (e.g. `"ui.button.click"`).
    pub sound: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pitch: Option<f32>,
}

impl Sound {
    /// Creates a sound request for `sound` using Sweep's default category, volume, and pitch.
    pub fn new(sound: impl Into<String>) -> Self {
        Self {
            sound: sound.into(),
            category: None,
            volume: None,
            pitch: None,
        }
    }

    /// Sets the sound category (accepts [`SoundCategory`] or `&str`).
    pub fn category(mut self, category: impl Into<String>) -> Self {
        self.category = Some(category.into());
        self
    }

    /// Sets the playback volume (`0.0..=10.0`).
    pub fn volume(mut self, volume: f32) -> Self {
        self.volume = Some(volume);
        self
    }

    /// Sets the playback pitch (`0.5..=2.0`, clamped by Sweep).
    pub fn pitch(mut self, pitch: f32) -> Self {
        self.pitch = Some(pitch);
        self
    }
}

#[derive(Serialize)]
struct SoundRequest<'a> {
    op: &'static str,
    player: &'a str,
    #[serde(flatten)]
    sound: &'a Sound,
}

#[derive(Serialize)]
struct StopSoundRequest<'a> {
    op: &'static str,
    player: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    sound: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    category: Option<&'a str>,
}

fn sound_request(player: &str, sound: &Sound) -> Result<Value, Error> {
    Ok(serde_json::to_value(SoundRequest {
        op: "sound",
        player,
        sound,
    })?)
}

fn stop_sound_request(
    player: &str,
    sound: Option<&str>,
    category: Option<&str>,
) -> Result<Value, Error> {
    Ok(serde_json::to_value(StopSoundRequest {
        op: "stop_sound",
        player,
        sound,
        category,
    })?)
}

/// Plays a sound at `player`'s position (name, UUID, or `"*"`). Returns players reached.
pub fn sound(player: &str, sound: impl Borrow<Sound>) -> Result<usize, Error> {
    let val = host_call(&sound_request(player, sound.borrow())?)?;
    parse_updated(val)
}

/// Stops playing sounds for `player` (name, UUID, or `"*"`).
///
/// Pass `None` for both `sound` and `category` to stop all sounds. Returns players reached.
pub fn stop_sound(
    player: &str,
    sound: Option<&str>,
    category: Option<&str>,
) -> Result<usize, Error> {
    let val = host_call(&stop_sound_request(player, sound, category)?)?;
    parse_updated(val)
}

/// Item stack displayed inside a [`Menu`] slot or updated via [`gui_set`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MenuItem {
    /// Item identifier with or without `"minecraft:"` (e.g. `"diamond"` or `"minecraft:compass"`).
    pub item: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lore: Vec<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub glow: bool,
    /// Base64 `textures` property value for a `player_head` item (added in 1.5).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// Player name or UUID whose skin is used for a `player_head` item (added in 1.5).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_player: Option<String>,
}

impl MenuItem {
    /// Creates an item stack for `item` (count defaults to `1` on the host).
    pub fn new(item: impl Into<String>) -> Self {
        Self {
            item: item.into(),
            count: None,
            name: None,
            lore: Vec::new(),
            glow: false,
            head: None,
            head_player: None,
        }
    }

    /// Creates a `player_head` item stack using base64 `textures` property data (added in 1.5).
    pub fn head(textures: impl Into<String>) -> Self {
        Self::new("player_head").with_head(textures)
    }

    /// Creates a `player_head` item stack using the skin of `player` (name or UUID, added in 1.5).
    pub fn head_player(player: impl Into<String>) -> Self {
        Self::new("player_head").with_head_player(player)
    }

    /// Sets the base64 `textures` property value for a `player_head` (added in 1.5).
    pub fn with_head(mut self, textures: impl Into<String>) -> Self {
        self.head = Some(textures.into());
        self
    }

    /// Sets the player name or UUID whose skin is shown on a `player_head` (added in 1.5).
    pub fn with_head_player(mut self, player: impl Into<String>) -> Self {
        self.head_player = Some(player.into());
        self
    }

    /// Sets the stack size (`1..=99`).
    pub fn count(mut self, count: u8) -> Self {
        self.count = Some(count);
        self
    }

    /// Sets the display name (non-italic; supports `&` color codes).
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Sets all lore lines (non-italic; supports `&` color codes).
    pub fn lore<I, S>(mut self, lines: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.lore = lines.into_iter().map(Into::into).collect();
        self
    }

    /// Appends one lore line.
    pub fn lore_line(mut self, line: impl Into<String>) -> Self {
        self.lore.push(line.into());
        self
    }

    /// Enables or disables the enchantment glint on this item.
    pub fn glow(mut self, glow: bool) -> Self {
        self.glow = glow;
        self
    }
}

/// Chest-style GUI menu definition opened via [`gui_open`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Menu {
    pub id: String,
    pub title: String,
    pub rows: u8,
    pub items: Vec<(u8, MenuItem)>,
}

impl Menu {
    /// Creates a menu with `id` (<= 64 chars), `title`, and `rows` (`1..=6`).
    pub fn new(id: impl Into<String>, title: impl Into<String>, rows: u8) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            rows,
            items: Vec::new(),
        }
    }

    /// Places `item` at `slot` (`0..rows * 9 - 1`).
    pub fn item(mut self, slot: u8, item: MenuItem) -> Self {
        self.items.push((slot, item));
        self
    }

    /// Adds multiple `(slot, item)` entries to the menu.
    pub fn items<I>(mut self, items: I) -> Self
    where
        I: IntoIterator<Item = (u8, MenuItem)>,
    {
        self.items.extend(items);
        self
    }
}

#[derive(Serialize)]
struct SlottedItem<'a> {
    slot: u8,
    #[serde(flatten)]
    item: &'a MenuItem,
}

#[derive(Serialize)]
struct GuiOpenRequest<'a> {
    op: &'static str,
    player: &'a str,
    id: &'a str,
    title: &'a str,
    rows: u8,
    items: Vec<SlottedItem<'a>>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum GuiSetEntry<'a> {
    Set {
        slot: u8,
        #[serde(flatten)]
        item: &'a MenuItem,
    },
    Clear {
        slot: u8,
        item: Option<&'static str>,
    },
}

#[derive(Serialize)]
struct GuiSetRequest<'a> {
    op: &'static str,
    player: &'a str,
    id: &'a str,
    items: Vec<GuiSetEntry<'a>>,
}

#[derive(Serialize)]
struct GuiCloseRequest<'a> {
    op: &'static str,
    player: &'a str,
    id: &'a str,
}

fn gui_open_request(player: &str, menu: &Menu) -> Result<Value, Error> {
    let items = menu
        .items
        .iter()
        .map(|(slot, item)| SlottedItem { slot: *slot, item })
        .collect();
    Ok(serde_json::to_value(GuiOpenRequest {
        op: "gui_open",
        player,
        id: &menu.id,
        title: &menu.title,
        rows: menu.rows,
        items,
    })?)
}

fn gui_set_request(
    player: &str,
    id: &str,
    items: &[(u8, Option<MenuItem>)],
) -> Result<Value, Error> {
    let entries = items
        .iter()
        .map(|(slot, item)| match item {
            Some(item) => GuiSetEntry::Set { slot: *slot, item },
            None => GuiSetEntry::Clear {
                slot: *slot,
                item: None,
            },
        })
        .collect();
    Ok(serde_json::to_value(GuiSetRequest {
        op: "gui_set",
        player,
        id,
        items: entries,
    })?)
}

fn gui_close_request(player: &str, id: &str) -> Result<Value, Error> {
    Ok(serde_json::to_value(GuiCloseRequest {
        op: "gui_close",
        player,
        id,
    })?)
}

/// Opens `menu` for a single online `player` (does not accept `"*"`).
pub fn gui_open(player: &str, menu: &Menu) -> Result<bool, Error> {
    let val = host_call(&gui_open_request(player, menu)?)?;
    parse_ok(val)
}

/// Updates slots of an already-open menu `id` for `player` in place (`None` clears a slot).
///
/// Returns `false` if `player` does not currently have an open menu with `id` owned by this plugin.
pub fn gui_set(player: &str, id: &str, items: &[(u8, Option<MenuItem>)]) -> Result<bool, Error> {
    let val = host_call(&gui_set_request(player, id, items)?)?;
    parse_ok(val)
}

/// Closes an open menu `id` owned by this plugin for `player` (emits no `gui_close` event).
///
/// Returns `false` if `player` does not currently have an open menu with `id` owned by this plugin.
pub fn gui_close(player: &str, id: &str) -> Result<bool, Error> {
    let val = host_call(&gui_close_request(player, id)?)?;
    parse_ok(val)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn title_and_clear_title_requests_match_abi_shape() {
        let empty = title_request("Notch", &Title::new()).expect("serialize empty title");
        assert_eq!(empty, json!({ "op": "title", "player": "Notch" }));

        let full = title_request(
            "*",
            &Title::new()
                .title("&aHi")
                .subtitle("&7sub")
                .fade_in(10)
                .stay(70)
                .fade_out(20),
        )
        .expect("serialize full title");
        assert_eq!(
            full,
            json!({
                "op": "title",
                "player": "*",
                "title": "&aHi",
                "subtitle": "&7sub",
                "fade_in": 10,
                "stay": 70,
                "fade_out": 20
            })
        );

        let partial = title_request(
            "Notch",
            &Title {
                subtitle: Some("&7Only sub".to_owned()),
                ..Title::default()
            }
            .times(5, 40, 10),
        )
        .expect("serialize partial title");
        assert_eq!(
            partial,
            json!({
                "op": "title",
                "player": "Notch",
                "subtitle": "&7Only sub",
                "fade_in": 5,
                "stay": 40,
                "fade_out": 10
            })
        );

        assert_eq!(
            clear_title_request("*").expect("serialize clear title"),
            json!({
                "op": "title",
                "player": "*",
                "clear": true
            })
        );
    }

    #[test]
    fn actionbar_request_matches_abi_shape() {
        assert_eq!(
            actionbar_request("Notch", "&eHello").expect("serialize actionbar"),
            json!({
                "op": "actionbar",
                "player": "Notch",
                "text": "&eHello"
            })
        );
    }

    #[test]
    fn sound_and_stop_sound_requests_match_abi_shape() {
        let minimal = sound_request("Notch", &Sound::new("ui.button.click"))
            .expect("serialize minimal sound");
        assert_eq!(
            minimal,
            json!({
                "op": "sound",
                "player": "Notch",
                "sound": "ui.button.click"
            })
        );

        let full = sound_request(
            "*",
            &Sound::new("minecraft:entity.experience_orb.pickup")
                .category(SoundCategory::Ui)
                .volume(0.8)
                .pitch(1.5),
        )
        .expect("serialize full sound");
        assert_eq!(
            full,
            json!({
                "op": "sound",
                "player": "*",
                "sound": "minecraft:entity.experience_orb.pickup",
                "category": "ui",
                "volume": 0.8f32,
                "pitch": 1.5f32
            })
        );

        assert_eq!(
            stop_sound_request("*", None, None).expect("serialize stop all"),
            json!({ "op": "stop_sound", "player": "*" })
        );
        assert_eq!(
            stop_sound_request("Notch", Some("ui.button.click"), Some("ui"))
                .expect("serialize stop specific"),
            json!({
                "op": "stop_sound",
                "player": "Notch",
                "sound": "ui.button.click",
                "category": "ui"
            })
        );
    }

    #[test]
    fn gui_open_set_and_close_requests_match_abi_shape() {
        let menu = Menu::new("main", "&8Menu", 3)
            .item(
                13,
                MenuItem::new("diamond")
                    .name("&bShop")
                    .lore(["&7x"])
                    .glow(true)
                    .count(2),
            )
            .item(0, MenuItem::new("minecraft:stone"));

        assert_eq!(
            gui_open_request("Notch", &menu).expect("serialize gui_open"),
            json!({
                "op": "gui_open",
                "player": "Notch",
                "id": "main",
                "title": "&8Menu",
                "rows": 3,
                "items": [
                    {
                        "slot": 13,
                        "item": "diamond",
                        "count": 2,
                        "name": "&bShop",
                        "lore": ["&7x"],
                        "glow": true
                    },
                    {
                        "slot": 0,
                        "item": "minecraft:stone"
                    }
                ]
            })
        );

        let updates = vec![
            (
                13,
                Some(
                    MenuItem::new("emerald")
                        .name("&aUpdated")
                        .lore_line("&7New"),
                ),
            ),
            (4, None),
        ];
        assert_eq!(
            gui_set_request("Notch", "main", &updates).expect("serialize gui_set"),
            json!({
                "op": "gui_set",
                "player": "Notch",
                "id": "main",
                "items": [
                    {
                        "slot": 13,
                        "item": "emerald",
                        "name": "&aUpdated",
                        "lore": ["&7New"]
                    },
                    {
                        "slot": 4,
                        "item": null
                    }
                ]
            })
        );

        assert_eq!(
            gui_close_request("Notch", "main").expect("serialize gui_close"),
            json!({
                "op": "gui_close",
                "player": "Notch",
                "id": "main"
            })
        );
    }

    #[test]
    fn gui_menu_item_head_fields_match_abi_shape() {
        let menu = Menu::new("heads", "&8Heads", 1)
            .item(2, MenuItem::head("eyJ0ZXh0dXJlcyI6e319").name("&bCustom"))
            .item(6, MenuItem::head_player("Notch").name("&eNotch"));

        assert_eq!(
            gui_open_request("Steve", &menu).expect("serialize gui_open with heads"),
            json!({
                "op": "gui_open",
                "player": "Steve",
                "id": "heads",
                "title": "&8Heads",
                "rows": 1,
                "items": [
                    {
                        "slot": 2,
                        "item": "player_head",
                        "name": "&bCustom",
                        "head": "eyJ0ZXh0dXJlcyI6e319"
                    },
                    {
                        "slot": 6,
                        "item": "player_head",
                        "name": "&eNotch",
                        "head_player": "Notch"
                    }
                ]
            })
        );

        let updates = vec![(
            2,
            Some(MenuItem::new("player_head").with_head_player("Alex")),
        )];
        assert_eq!(
            gui_set_request("Steve", "heads", &updates).expect("serialize gui_set head"),
            json!({
                "op": "gui_set",
                "player": "Steve",
                "id": "heads",
                "items": [
                    {
                        "slot": 2,
                        "item": "player_head",
                        "head_player": "Alex"
                    }
                ]
            })
        );
    }
}
