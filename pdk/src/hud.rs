//! Plugin API 1.2: tab list, boss bars, sidebar and HUD settings (see "Tab list and HUD" in docs/plugins.md).
//!
//! All text fields (and template `order`) are templates rendered natively by Sweep per player on
//! its own timer (`hud_settings`). `"*"` sets persistent defaults and per-player updates are
//! overrides (use `.reset()` to drop stale overrides). Sweep diffs rendered output and only sends
//! packets when values change.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::{Value, json};

use crate::abi::{Error, host_call};
use crate::host::{check_host_error, parse_ok};

/// A field of an update: leave unchanged (omitted from the JSON), set, or clear (`null`).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Patch<T> {
    #[default]
    Keep,
    Set(T),
    Clear,
}

impl<T> Patch<T> {
    /// `true` for [`Patch::Keep`] (used to omit the field when serializing).
    pub fn is_keep(&self) -> bool {
        matches!(self, Patch::Keep)
    }
}

// Serializes Set(v) as v and Clear as null. Keep must be skipped by the containing struct
// (`#[serde(skip_serializing_if = "Patch::is_keep")]`).
impl<T: Serialize> Serialize for Patch<T> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Patch::Set(v) => v.serialize(s),
            Patch::Clear => s.serialize_none(),
            Patch::Keep => Err(serde::ser::Error::custom(
                "Patch::Keep must be skipped with skip_serializing_if",
            )),
        }
    }
}

#[derive(Serialize)]
struct UpdatesRequest<'a, T> {
    op: &'static str,
    updates: &'a [T],
}

pub(crate) fn parse_updated(val: Value) -> Result<usize, Error> {
    check_host_error(&val)?;
    if !val.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        return Err(Error::UnexpectedResponse(
            "object with `ok: true` and `updated` count",
        ));
    }
    let updated = val
        .get("updated")
        .and_then(Value::as_u64)
        .ok_or(Error::UnexpectedResponse(
            "object with integer `updated` field",
        ))?;
    usize::try_from(updated).map_err(|_| Error::UnexpectedResponse("`updated` count fits in usize"))
}

pub(crate) fn is_false(b: &bool) -> bool {
    !*b
}

/// Stateless frame animation definition for [`HudSettings`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Animation {
    pub interval_ms: u64,
    pub frames: Vec<String>,
}

impl Animation {
    /// Creates an animation cycling through `frames` every `interval_ms` milliseconds.
    pub fn new(interval_ms: u64, frames: Vec<String>) -> Self {
        Self {
            interval_ms,
            frames,
        }
    }
}

/// Global HUD rendering settings (`hud_settings` op). `None` fields are omitted (unchanged).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct HudSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub utc_offset_minutes: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub animations: Option<HashMap<String, Animation>>,
}

impl HudSettings {
    /// Creates empty HUD settings (all fields `None` / unchanged).
    pub fn new() -> Self {
        Self::default()
    }

    pub fn refresh_ms(mut self, refresh_ms: u64) -> Self {
        self.refresh_ms = Some(refresh_ms);
        self
    }

    pub fn utc_offset_minutes(mut self, utc_offset_minutes: i32) -> Self {
        self.utc_offset_minutes = Some(utc_offset_minutes);
        self
    }

    pub fn time_format(mut self, time_format: impl Into<String>) -> Self {
        self.time_format = Some(time_format.into());
        self
    }

    pub fn date_format(mut self, date_format: impl Into<String>) -> Self {
        self.date_format = Some(date_format.into());
        self
    }

    pub fn animations(mut self, animations: HashMap<String, Animation>) -> Self {
        self.animations = Some(animations);
        self
    }

    pub fn animation(mut self, name: impl Into<String>, animation: Animation) -> Self {
        self.animations
            .get_or_insert_with(HashMap::new)
            .insert(name.into(), animation);
        self
    }
}

#[derive(Serialize)]
struct HudSettingsRequest<'a> {
    op: &'static str,
    #[serde(flatten)]
    settings: &'a HudSettings,
}

fn hud_settings_request(settings: &HudSettings) -> Result<Value, Error> {
    Ok(serde_json::to_value(HudSettingsRequest {
        op: "hud_settings",
        settings,
    })?)
}

/// Configures Sweep's native template renderer (refresh interval, clock format/offset, animations).
pub fn hud_settings(settings: &HudSettings) -> Result<(), Error> {
    let val = host_call(&hud_settings_request(settings)?)?;
    let _ = parse_ok(val)?;
    Ok(())
}

/// Sort order in [`TabUpdate`]: either a fixed integer or a template string (e.g. `"%weight%"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Order {
    Number(i32),
    Template(String),
}

impl From<i32> for Order {
    fn from(n: i32) -> Self {
        Self::Number(n)
    }
}

impl From<String> for Order {
    fn from(s: String) -> Self {
        Self::Template(s)
    }
}

impl From<&str> for Order {
    fn from(s: &str) -> Self {
        Self::Template(s.to_owned())
    }
}

/// One entry of the `tab` operation.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct TabUpdate {
    /// Player name, UUID or `"*"`.
    pub player: String,
    #[serde(skip_serializing_if = "Patch::is_keep")]
    pub header: Patch<String>,
    #[serde(skip_serializing_if = "Patch::is_keep")]
    pub footer: Patch<String>,
    #[serde(skip_serializing_if = "Patch::is_keep")]
    pub display: Patch<String>,
    #[serde(skip_serializing_if = "Patch::is_keep")]
    pub order: Patch<Order>,
    /// `true` drops this player's `tab` overrides before applying other fields.
    #[serde(skip_serializing_if = "is_false")]
    pub reset: bool,
}

impl TabUpdate {
    /// An update for `player` that changes nothing yet.
    pub fn new(player: impl Into<String>) -> Self {
        Self {
            player: player.into(),
            ..Self::default()
        }
    }
    pub fn header(mut self, text: impl Into<String>) -> Self {
        self.header = Patch::Set(text.into());
        self
    }
    pub fn footer(mut self, text: impl Into<String>) -> Self {
        self.footer = Patch::Set(text.into());
        self
    }
    pub fn display(mut self, text: impl Into<String>) -> Self {
        self.display = Patch::Set(text.into());
        self
    }
    pub fn order(mut self, order: i32) -> Self {
        self.order = Patch::Set(Order::Number(order));
        self
    }
    pub fn order_template(mut self, template: impl Into<String>) -> Self {
        self.order = Patch::Set(Order::Template(template.into()));
        self
    }
    pub fn clear_header(mut self) -> Self {
        self.header = Patch::Clear;
        self
    }
    pub fn clear_footer(mut self) -> Self {
        self.footer = Patch::Clear;
        self
    }
    pub fn clear_display(mut self) -> Self {
        self.display = Patch::Clear;
        self
    }
    pub fn clear_order(mut self) -> Self {
        self.order = Patch::Clear;
        self
    }
    pub fn reset(mut self) -> Self {
        self.reset = true;
        self
    }
}

fn tab_request(updates: &[TabUpdate]) -> Result<Value, Error> {
    Ok(serde_json::to_value(UpdatesRequest { op: "tab", updates })?)
}

/// Sends `tab` updates. Returns how many applied to an online player.
pub fn tab(updates: &[TabUpdate]) -> Result<usize, Error> {
    let val = host_call(&tab_request(updates)?)?;
    parse_updated(val)
}

fn tab_global_request(groups: Option<&[Vec<String>]>) -> Value {
    json!({
        "op": "tab_global",
        "groups": groups,
    })
}

/// Sets the shared tab list groups (`None` turns it off). `vec!["*".into()]` = every server.
pub fn tab_global(groups: Option<&[Vec<String>]>) -> Result<(), Error> {
    let val = host_call(&tab_global_request(groups))?;
    let _ = parse_ok(val)?;
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BarColor {
    Pink,
    Blue,
    Red,
    Green,
    Yellow,
    #[default]
    Purple,
    White,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BarStyle {
    #[default]
    Progress,
    #[serde(rename = "notched_6")]
    Notched6,
    #[serde(rename = "notched_10")]
    Notched10,
    #[serde(rename = "notched_12")]
    Notched12,
    #[serde(rename = "notched_20")]
    Notched20,
}

/// One entry of the `bossbar` operation. `None` fields are omitted (unchanged).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct BossBarUpdate {
    pub player: String,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<BarColor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<BarStyle>,
    /// `true` removes the bar.
    #[serde(skip_serializing_if = "is_false")]
    pub remove: bool,
    /// `true` drops this player's overrides for `id` before applying other fields.
    #[serde(skip_serializing_if = "is_false")]
    pub reset: bool,
}

impl BossBarUpdate {
    /// Shows (or updates) bar `id` for `player` with `text`.
    pub fn show(player: impl Into<String>, id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            player: player.into(),
            id: id.into(),
            text: Some(text.into()),
            ..Self::default()
        }
    }
    /// Creates an empty update for bar `id` on `player` (chain setters to update specific fields).
    pub fn update(player: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            player: player.into(),
            id: id.into(),
            ..Self::default()
        }
    }
    /// Removes bar `id` for `player`.
    pub fn remove(player: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            player: player.into(),
            id: id.into(),
            remove: true,
            ..Self::default()
        }
    }
    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }
    pub fn progress(mut self, progress: f32) -> Self {
        self.progress = Some(progress);
        self
    }
    pub fn color(mut self, color: BarColor) -> Self {
        self.color = Some(color);
        self
    }
    pub fn style(mut self, style: BarStyle) -> Self {
        self.style = Some(style);
        self
    }
    pub fn reset(mut self) -> Self {
        self.reset = true;
        self
    }
}

fn bossbar_request(updates: &[BossBarUpdate]) -> Result<Value, Error> {
    Ok(serde_json::to_value(UpdatesRequest {
        op: "bossbar",
        updates,
    })?)
}

/// Sends `bossbar` updates. Returns how many applied to an online player.
pub fn bossbar(updates: &[BossBarUpdate]) -> Result<usize, Error> {
    let val = host_call(&bossbar_request(updates)?)?;
    parse_updated(val)
}

/// One entry of the `sidebar` operation.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct SidebarUpdate {
    pub player: String,
    /// `Patch::Clear` removes the plugin sidebar (serialized as `"title": null`).
    #[serde(skip_serializing_if = "Patch::is_keep")]
    pub title: Patch<String>,
    /// Up to 15 lines, top to bottom. Omitted when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<String>,
    /// `true` drops this player's sidebar overrides before applying other fields.
    #[serde(skip_serializing_if = "is_false")]
    pub reset: bool,
}

impl SidebarUpdate {
    /// An update for `player` that changes nothing yet (useful with `.reset()`).
    pub fn new(player: impl Into<String>) -> Self {
        Self {
            player: player.into(),
            ..Self::default()
        }
    }
    pub fn show(player: impl Into<String>, title: impl Into<String>, lines: Vec<String>) -> Self {
        Self {
            player: player.into(),
            title: Patch::Set(title.into()),
            lines,
            reset: false,
        }
    }
    pub fn remove(player: impl Into<String>) -> Self {
        Self {
            player: player.into(),
            title: Patch::Clear,
            lines: Vec::new(),
            reset: false,
        }
    }
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Patch::Set(title.into());
        self
    }
    pub fn clear_title(mut self) -> Self {
        self.title = Patch::Clear;
        self
    }
    pub fn lines(mut self, lines: Vec<String>) -> Self {
        self.lines = lines;
        self
    }
    pub fn reset(mut self) -> Self {
        self.reset = true;
        self
    }
}

fn sidebar_request(updates: &[SidebarUpdate]) -> Result<Value, Error> {
    Ok(serde_json::to_value(UpdatesRequest {
        op: "sidebar",
        updates,
    })?)
}

/// Sends `sidebar` updates. Returns how many applied to an online player.
pub fn sidebar(updates: &[SidebarUpdate]) -> Result<usize, Error> {
    let val = host_call(&sidebar_request(updates)?)?;
    parse_updated(val)
}

/// Minecraft team colors accepted by [`NameTagUpdate::color`] (added in 1.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NameTagColor {
    Black,
    DarkBlue,
    DarkGreen,
    DarkAqua,
    DarkRed,
    DarkPurple,
    Gold,
    Gray,
    DarkGray,
    Blue,
    Green,
    Aqua,
    Red,
    LightPurple,
    Yellow,
    White,
}

impl NameTagColor {
    /// Returns the wire color name expected by Sweep.
    pub const fn as_str(self) -> &'static str {
        match self {
            NameTagColor::Black => "black",
            NameTagColor::DarkBlue => "dark_blue",
            NameTagColor::DarkGreen => "dark_green",
            NameTagColor::DarkAqua => "dark_aqua",
            NameTagColor::DarkRed => "dark_red",
            NameTagColor::DarkPurple => "dark_purple",
            NameTagColor::Gold => "gold",
            NameTagColor::Gray => "gray",
            NameTagColor::DarkGray => "dark_gray",
            NameTagColor::Blue => "blue",
            NameTagColor::Green => "green",
            NameTagColor::Aqua => "aqua",
            NameTagColor::Red => "red",
            NameTagColor::LightPurple => "light_purple",
            NameTagColor::Yellow => "yellow",
            NameTagColor::White => "white",
        }
    }
}

impl From<NameTagColor> for String {
    fn from(color: NameTagColor) -> Self {
        color.as_str().to_owned()
    }
}

/// One entry of the `nametag` operation (added in 1.5).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct NameTagUpdate {
    /// Player name, UUID or `"*"`.
    pub player: String,
    #[serde(skip_serializing_if = "Patch::is_keep")]
    pub prefix: Patch<String>,
    #[serde(skip_serializing_if = "Patch::is_keep")]
    pub suffix: Patch<String>,
    #[serde(skip_serializing_if = "Patch::is_keep")]
    pub color: Patch<String>,
    #[serde(skip_serializing_if = "Patch::is_keep")]
    pub visible: Patch<bool>,
    /// `true` drops this player's `nametag` overrides before applying other fields.
    #[serde(skip_serializing_if = "is_false")]
    pub reset: bool,
}

impl NameTagUpdate {
    /// An update for `player` that changes nothing yet.
    pub fn new(player: impl Into<String>) -> Self {
        Self {
            player: player.into(),
            ..Self::default()
        }
    }

    pub fn prefix(mut self, text: impl Into<String>) -> Self {
        self.prefix = Patch::Set(text.into());
        self
    }

    pub fn suffix(mut self, text: impl Into<String>) -> Self {
        self.suffix = Patch::Set(text.into());
        self
    }

    /// Sets the name color (accepts [`NameTagColor`] or `&str`).
    pub fn color(mut self, color: impl Into<String>) -> Self {
        self.color = Patch::Set(color.into());
        self
    }

    pub fn visible(mut self, visible: bool) -> Self {
        self.visible = Patch::Set(visible);
        self
    }

    pub fn clear_prefix(mut self) -> Self {
        self.prefix = Patch::Clear;
        self
    }

    pub fn clear_suffix(mut self) -> Self {
        self.suffix = Patch::Clear;
        self
    }

    pub fn clear_color(mut self) -> Self {
        self.color = Patch::Clear;
        self
    }

    pub fn clear_visible(mut self) -> Self {
        self.visible = Patch::Clear;
        self
    }

    pub fn reset(mut self) -> Self {
        self.reset = true;
        self
    }
}

fn nametag_request(updates: &[NameTagUpdate]) -> Result<Value, Error> {
    Ok(serde_json::to_value(UpdatesRequest {
        op: "nametag",
        updates,
    })?)
}

/// Sends `nametag` updates. Returns how many applied to an online player (added in 1.5).
pub fn nametag(updates: &[NameTagUpdate]) -> Result<usize, Error> {
    let val = host_call(&nametag_request(updates)?)?;
    parse_updated(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_serialization() {
        assert_eq!(
            serde_json::to_value(Patch::Set("abc")).unwrap(),
            json!("abc")
        );
        assert_eq!(
            serde_json::to_value(Patch::<String>::Clear).unwrap(),
            Value::Null
        );
        assert!(serde_json::to_value(Patch::<String>::Keep).is_err());

        let update = TabUpdate::new("Notch").header("&bHeader").clear_footer();
        assert_eq!(
            serde_json::to_value(&update).unwrap(),
            json!({
                "player": "Notch",
                "header": "&bHeader",
                "footer": null
            })
        );
    }

    #[test]
    fn tab_request_matches_abi_shape() {
        let req = tab_request(&[TabUpdate::new("Notch")
            .header("&bMy Network\n&7Online: 12")
            .footer("&7lobby")
            .display("&c[Admin] &fNotch")
            .order(100)])
        .expect("build tab request");

        assert_eq!(
            req,
            json!({
                "op": "tab",
                "updates": [
                    {
                        "player": "Notch",
                        "header": "&bMy Network\n&7Online: 12",
                        "footer": "&7lobby",
                        "display": "&c[Admin] &fNotch",
                        "order": 100
                    }
                ]
            })
        );

        let clear_req = tab_request(&[TabUpdate::new("*")
            .clear_header()
            .clear_display()
            .clear_order()])
        .expect("build clear tab request");
        assert_eq!(
            clear_req,
            json!({
                "op": "tab",
                "updates": [
                    {
                        "player": "*",
                        "header": null,
                        "display": null,
                        "order": null
                    }
                ]
            })
        );

        let template_req =
            tab_request(&[TabUpdate::new("Notch").order_template("%weight%").reset()])
                .expect("build template/reset tab request");
        assert_eq!(
            template_req,
            json!({
                "op": "tab",
                "updates": [
                    {
                        "player": "Notch",
                        "order": "%weight%",
                        "reset": true
                    }
                ]
            })
        );
    }

    #[test]
    fn hud_settings_request_omits_none_and_matches_abi_shape() {
        let empty = hud_settings_request(&HudSettings::new()).expect("empty hud_settings");
        assert_eq!(empty, json!({ "op": "hud_settings" }));

        let full = hud_settings_request(
            &HudSettings::new()
                .refresh_ms(1000)
                .utc_offset_minutes(60)
                .time_format("%H:%M:%S")
                .date_format("%d/%m/%Y")
                .animation(
                    "title",
                    Animation::new(250, vec!["&bSWEEP".to_owned(), "&3SWEEP".to_owned()]),
                ),
        )
        .expect("full hud_settings");
        assert_eq!(
            full,
            json!({
                "op": "hud_settings",
                "refresh_ms": 1000,
                "utc_offset_minutes": 60,
                "time_format": "%H:%M:%S",
                "date_format": "%d/%m/%Y",
                "animations": {
                    "title": {
                        "interval_ms": 250,
                        "frames": ["&bSWEEP", "&3SWEEP"]
                    }
                }
            })
        );
    }

    #[test]
    fn tab_global_request_matches_abi_shape() {
        let groups = vec![
            vec!["lobby".to_owned(), "survival".to_owned()],
            vec!["*".to_owned()],
        ];
        assert_eq!(
            tab_global_request(Some(&groups)),
            json!({
                "op": "tab_global",
                "groups": [["lobby", "survival"], ["*"]]
            })
        );
        assert_eq!(
            tab_global_request(None),
            json!({
                "op": "tab_global",
                "groups": null
            })
        );
    }

    #[test]
    fn bossbar_request_and_enums_match_abi_shape() {
        let req = bossbar_request(&[
            BossBarUpdate::show("*", "news", "&eWelcome!")
                .progress(1.0)
                .color(BarColor::Yellow)
                .style(BarStyle::Progress),
            BossBarUpdate::update("Notch", "news")
                .progress(0.5)
                .style(BarStyle::Notched10)
                .reset(),
            BossBarUpdate::remove("Notch", "old"),
        ])
        .expect("build bossbar request");

        assert_eq!(
            req,
            json!({
                "op": "bossbar",
                "updates": [
                    {
                        "player": "*",
                        "id": "news",
                        "text": "&eWelcome!",
                        "progress": 1.0,
                        "color": "yellow",
                        "style": "progress"
                    },
                    {
                        "player": "Notch",
                        "id": "news",
                        "progress": 0.5,
                        "style": "notched_10",
                        "reset": true
                    },
                    {
                        "player": "Notch",
                        "id": "old",
                        "remove": true
                    }
                ]
            })
        );

        assert_eq!(
            serde_json::to_value(BarStyle::Notched6).unwrap(),
            json!("notched_6")
        );
        assert_eq!(
            serde_json::to_value(BarStyle::Notched10).unwrap(),
            json!("notched_10")
        );
        assert_eq!(
            serde_json::to_value(BarStyle::Notched12).unwrap(),
            json!("notched_12")
        );
        assert_eq!(
            serde_json::to_value(BarStyle::Notched20).unwrap(),
            json!("notched_20")
        );
        assert_eq!(serde_json::to_value(BarColor::Pink).unwrap(), json!("pink"));
        assert_eq!(serde_json::to_value(BarColor::Blue).unwrap(), json!("blue"));
        assert_eq!(serde_json::to_value(BarColor::Red).unwrap(), json!("red"));
        assert_eq!(
            serde_json::to_value(BarColor::Green).unwrap(),
            json!("green")
        );
        assert_eq!(
            serde_json::to_value(BarColor::Yellow).unwrap(),
            json!("yellow")
        );
        assert_eq!(
            serde_json::to_value(BarColor::Purple).unwrap(),
            json!("purple")
        );
        assert_eq!(
            serde_json::to_value(BarColor::White).unwrap(),
            json!("white")
        );
    }

    #[test]
    fn sidebar_request_matches_abi_shape() {
        let req = sidebar_request(&[
            SidebarUpdate::show(
                "Notch",
                "&b&lMY NETWORK",
                vec![
                    "&7Rank: &cAdmin".to_owned(),
                    String::new(),
                    "&7Server: &flobby".to_owned(),
                ],
            ),
            SidebarUpdate::remove("Alex"),
            SidebarUpdate::new("Steve").reset(),
            SidebarUpdate::remove("Herobrine").reset(),
        ])
        .expect("build sidebar request");

        assert_eq!(
            req,
            json!({
                "op": "sidebar",
                "updates": [
                    {
                        "player": "Notch",
                        "title": "&b&lMY NETWORK",
                        "lines": ["&7Rank: &cAdmin", "", "&7Server: &flobby"]
                    },
                    {
                        "player": "Alex",
                        "title": null
                    },
                    {
                        "player": "Steve",
                        "reset": true
                    },
                    {
                        "player": "Herobrine",
                        "title": null,
                        "reset": true
                    }
                ]
            })
        );
    }

    #[test]
    fn parse_updated_handles_ok_and_error() {
        assert_eq!(
            parse_updated(json!({ "ok": true, "updated": 3 })).unwrap(),
            3
        );
        assert_eq!(
            parse_updated(json!({ "ok": true, "updated": 0 })).unwrap(),
            0
        );
        assert!(matches!(
            parse_updated(json!({ "error": "invalid color" })),
            Err(Error::Host(msg)) if msg == "invalid color"
        ));
        assert!(matches!(
            parse_updated(json!({ "ok": false })),
            Err(Error::UnexpectedResponse(_))
        ));
        assert!(matches!(
            parse_updated(json!({ "ok": true })),
            Err(Error::UnexpectedResponse(_))
        ));
    }

    #[test]
    fn nametag_request_and_colors_match_abi_shape() {
        let req = nametag_request(&[
            NameTagUpdate::new("*")
                .prefix("%prefix%")
                .suffix("%suffix%")
                .clear_color()
                .visible(true),
            NameTagUpdate::new("Notch")
                .prefix("&c[Admin] ")
                .suffix(" &7✦")
                .color(NameTagColor::Red)
                .visible(false)
                .reset(),
            NameTagUpdate::new("Alex")
                .clear_prefix()
                .clear_suffix()
                .clear_visible(),
        ])
        .expect("build nametag request");

        assert_eq!(
            req,
            json!({
                "op": "nametag",
                "updates": [
                    {
                        "player": "*",
                        "prefix": "%prefix%",
                        "suffix": "%suffix%",
                        "color": null,
                        "visible": true
                    },
                    {
                        "player": "Notch",
                        "prefix": "&c[Admin] ",
                        "suffix": " &7✦",
                        "color": "red",
                        "visible": false,
                        "reset": true
                    },
                    {
                        "player": "Alex",
                        "prefix": null,
                        "suffix": null,
                        "visible": null
                    }
                ]
            })
        );

        let all_colors = [
            (NameTagColor::Black, "black"),
            (NameTagColor::DarkBlue, "dark_blue"),
            (NameTagColor::DarkGreen, "dark_green"),
            (NameTagColor::DarkAqua, "dark_aqua"),
            (NameTagColor::DarkRed, "dark_red"),
            (NameTagColor::DarkPurple, "dark_purple"),
            (NameTagColor::Gold, "gold"),
            (NameTagColor::Gray, "gray"),
            (NameTagColor::DarkGray, "dark_gray"),
            (NameTagColor::Blue, "blue"),
            (NameTagColor::Green, "green"),
            (NameTagColor::Aqua, "aqua"),
            (NameTagColor::Red, "red"),
            (NameTagColor::LightPurple, "light_purple"),
            (NameTagColor::Yellow, "yellow"),
            (NameTagColor::White, "white"),
        ];
        for (color, wire) in all_colors {
            assert_eq!(serde_json::to_value(color).unwrap(), json!(wire));
            assert_eq!(String::from(color), wire);
        }
    }
}
