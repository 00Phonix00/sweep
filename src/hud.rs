//! Native HUD template engine, settings, layering state, and date/time formatting
//! for plugin-controlled tab list, boss bars, and sidebar (plugin API 1.2).

use std::collections::{HashMap, HashSet};

use serde_json::Value;
use uuid::Uuid;

use crate::component::Text;
use crate::messages;
use crate::tab;

pub const DEFAULT_REFRESH_MS: u64 = 1000;
pub const MIN_REFRESH_MS: u64 = 50;
pub const DEFAULT_TIME_FORMAT: &str = "%H:%M:%S";
pub const DEFAULT_DATE_FORMAT: &str = "%d/%m/%Y";
pub const MAX_SIDEBAR_LINES: usize = 15;

/// Stateless frame animation definition (`%animation:<name>%`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Animation {
    pub interval_ms: u64,
    pub frames: Vec<String>,
}

/// Host-side HUD rendering settings set by `hud_settings`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HudSettings {
    pub refresh_ms: u64,
    pub utc_offset_minutes: i32,
    pub time_format: String,
    pub date_format: String,
    pub animations: HashMap<String, Animation>,
}

impl Default for HudSettings {
    fn default() -> Self {
        Self {
            refresh_ms: DEFAULT_REFRESH_MS,
            utc_offset_minutes: 0,
            time_format: DEFAULT_TIME_FORMAT.to_owned(),
            date_format: DEFAULT_DATE_FORMAT.to_owned(),
            animations: HashMap::new(),
        }
    }
}

impl HudSettings {
    /// Validates and applies a `hud_settings` request. Absent fields keep their value.
    pub fn apply_json(&mut self, request: &Value) -> Result<(), String> {
        let obj = request
            .as_object()
            .ok_or_else(|| "hud_settings request must be an object".to_string())?;

        let refresh_ms = match obj.get("refresh_ms") {
            None => None,
            Some(v) => {
                let n = v.as_u64().filter(|&n| n >= MIN_REFRESH_MS).ok_or_else(|| {
                    format!("'refresh_ms' must be an integer >= {MIN_REFRESH_MS}")
                })?;
                Some(n)
            }
        };

        let utc_offset_minutes = match obj.get("utc_offset_minutes") {
            None => None,
            Some(v) => {
                let n = v
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or_else(|| "invalid 'utc_offset_minutes'".to_string())?;
                Some(n)
            }
        };

        let time_format = match obj.get("time_format") {
            None => None,
            Some(v) => Some(
                v.as_str()
                    .ok_or_else(|| "invalid 'time_format'".to_string())?
                    .to_owned(),
            ),
        };

        let date_format = match obj.get("date_format") {
            None => None,
            Some(v) => Some(
                v.as_str()
                    .ok_or_else(|| "invalid 'date_format'".to_string())?
                    .to_owned(),
            ),
        };

        let animations = match obj.get("animations") {
            None => None,
            Some(v) => {
                let map = v
                    .as_object()
                    .ok_or_else(|| "invalid 'animations'".to_string())?;
                let mut parsed = HashMap::with_capacity(map.len());
                for (name, anim_val) in map {
                    if name.is_empty() {
                        return Err("animation name must not be empty".to_string());
                    }
                    let anim_obj = anim_val
                        .as_object()
                        .ok_or_else(|| format!("animation '{name}' must be an object"))?;
                    let interval_ms = match anim_obj.get("interval_ms") {
                        None => DEFAULT_REFRESH_MS,
                        Some(iv) => iv.as_u64().filter(|&n| n >= 1).ok_or_else(|| {
                            format!("animation '{name}' 'interval_ms' must be an integer >= 1")
                        })?,
                    };
                    let frames_arr = anim_obj
                        .get("frames")
                        .and_then(Value::as_array)
                        .ok_or_else(|| format!("animation '{name}' missing 'frames' array"))?;
                    let mut frames = Vec::with_capacity(frames_arr.len());
                    for item in frames_arr {
                        let s = item.as_str().ok_or_else(|| {
                            format!("animation '{name}' 'frames' must contain strings")
                        })?;
                        frames.push(s.to_owned());
                    }
                    parsed.insert(
                        name.clone(),
                        Animation {
                            interval_ms,
                            frames,
                        },
                    );
                }
                Some(parsed)
            }
        };

        if let Some(r) = refresh_ms {
            self.refresh_ms = r;
        }
        if let Some(off) = utc_offset_minutes {
            self.utc_offset_minutes = off;
        }
        if let Some(tf) = time_format {
            self.time_format = tf;
        }
        if let Some(df) = date_format {
            self.date_format = df;
        }
        if let Some(anims) = animations {
            self.animations = anims;
        }
        Ok(())
    }
}

/// Decomposed calendar date and wall-clock time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

impl DateTime {
    /// Converts `unix_ms` (milliseconds since 1970-01-01T00:00:00Z) shifted by
    /// `utc_offset_minutes` into calendar date and time components.
    pub fn from_unix_ms(unix_ms: u64, utc_offset_minutes: i32) -> Self {
        let unix_secs = (unix_ms / 1000) as i64;
        let local_secs = unix_secs.saturating_add(i64::from(utc_offset_minutes) * 60);
        let days = local_secs.div_euclid(86_400);
        let secs_of_day = local_secs.rem_euclid(86_400) as u32;

        let (year, month, day) = civil_from_days(days);
        let hour = secs_of_day / 3600;
        let minute = (secs_of_day % 3600) / 60;
        let second = secs_of_day % 60;

        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        }
    }

    /// Formats this date/time with `%H`, `%M`, `%S`, `%d`, `%m`, `%Y`, and `%%`.
    /// Unknown `%` sequences are preserved verbatim.
    pub fn format(&self, pattern: &str) -> String {
        let mut out = String::with_capacity(pattern.len() + 8);
        let mut chars = pattern.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch != '%' {
                out.push(ch);
                continue;
            }
            match chars.peek().copied() {
                Some('H') => {
                    chars.next();
                    push_two_digits(&mut out, self.hour);
                }
                Some('M') => {
                    chars.next();
                    push_two_digits(&mut out, self.minute);
                }
                Some('S') => {
                    chars.next();
                    push_two_digits(&mut out, self.second);
                }
                Some('d') => {
                    chars.next();
                    push_two_digits(&mut out, self.day);
                }
                Some('m') => {
                    chars.next();
                    push_two_digits(&mut out, self.month);
                }
                Some('Y') => {
                    chars.next();
                    push_four_digits(&mut out, self.year);
                }
                Some('%') => {
                    chars.next();
                    out.push('%');
                }
                _ => out.push('%'),
            }
        }
        out
    }
}

fn push_two_digits(out: &mut String, val: u32) {
    let clamped = val % 100;
    out.push((b'0' + (clamped / 10) as u8) as char);
    out.push((b'0' + (clamped % 10) as u8) as char);
}

fn push_four_digits(out: &mut String, year: i32) {
    if year >= 0 {
        let y = year as u32;
        out.push((b'0' + ((y / 1000) % 10) as u8) as char);
        out.push((b'0' + ((y / 100) % 10) as u8) as char);
        out.push((b'0' + ((y / 10) % 10) as u8) as char);
        out.push((b'0' + (y % 10) as u8) as char);
    } else {
        use std::fmt::Write;
        let _ = write!(out, "{year:04}");
    }
}

/// Converts days since 1970-01-01 (proleptic Gregorian) to `(year, month, day)`.
///
/// Uses Howard Hinnant's `civil_from_days` algorithm.
pub fn civil_from_days(days_since_epoch: i64) -> (i32, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year as i32, m as u32, d as u32)
}

/// Per-tick precomputed state shared across all players.
pub struct TickContext<'a> {
    pub online: usize,
    pub max: usize,
    pub server_online: HashMap<&'a str, usize>,
    pub time_str: String,
    pub date_str: String,
    pub animation_frames: HashMap<&'a str, &'a str>,
}

impl<'a> TickContext<'a> {
    /// Builds per-tick shared lookup tables.
    pub fn new(
        online: usize,
        max: usize,
        server_online: HashMap<&'a str, usize>,
        now_ms: u64,
        settings: &'a HudSettings,
    ) -> Self {
        let dt = DateTime::from_unix_ms(now_ms, settings.utc_offset_minutes);
        let time_str = dt.format(&settings.time_format);
        let date_str = dt.format(&settings.date_format);

        let mut animation_frames = HashMap::with_capacity(settings.animations.len());
        for (name, anim) in &settings.animations {
            if let Some(frame) = resolve_animation_frame(anim, now_ms) {
                animation_frames.insert(name.as_str(), frame);
            }
        }

        Self {
            online,
            max,
            server_online,
            time_str,
            date_str,
            animation_frames,
        }
    }
}

/// Per-player placeholder inputs for a single render pass.
pub struct PlayerContext<'a> {
    pub name: &'a str,
    pub uuid: &'a str,
    pub server: &'a str,
    pub ping: Option<u32>,
    pub prefix: &'a str,
    pub suffix: &'a str,
    pub group: &'a str,
    pub weight: i32,
}

/// Computes the stateless frame for `anim` at `now_ms`.
pub fn resolve_animation_frame(anim: &Animation, now_ms: u64) -> Option<&str> {
    if anim.frames.is_empty() {
        return None;
    }
    let interval = anim.interval_ms.max(1);
    let idx = ((now_ms / interval) % (anim.frames.len() as u64)) as usize;
    Some(anim.frames[idx].as_str())
}

/// Appends ping with `&` color thresholds (`&a` <80, `&e` <150, `&6` <300, else `&c`),
/// or `"?"` when unknown.
pub fn write_ping_colored(out: &mut String, ping: Option<u32>) {
    use std::fmt::Write;
    let Some(ms) = ping else {
        out.push('?');
        return;
    };
    let color = if ms < 80 {
        "&a"
    } else if ms < 150 {
        "&e"
    } else if ms < 300 {
        "&6"
    } else {
        "&c"
    };
    out.push_str(color);
    let _ = write!(out, "{ms}");
}

/// Formats ping with `&` color thresholds (`&a` <80, `&e` <150, `&6` <300, else `&c`),
/// or `"?"` when unknown.
pub fn format_ping_colored(ping: Option<u32>) -> String {
    let mut out = String::new();
    write_ping_colored(&mut out, ping);
    out
}

/// Expands all supported placeholders in `template` for `player`, appending to `out`.
///
/// Unknown `%...%` placeholders and literal `%` characters are preserved as-is.
/// Animation frames may themselves contain non-animation placeholders.
pub fn expand_into(
    template: &str,
    player: &PlayerContext<'_>,
    tick: &TickContext<'_>,
    out: &mut String,
) {
    if !template.contains('%') {
        out.push_str(template);
        return;
    }
    expand_inner(template, player, tick, true, out);
}

/// Convenience wrapper allocating a fresh [`String`] for `expand_into`.
pub fn expand(template: &str, player: &PlayerContext<'_>, tick: &TickContext<'_>) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    expand_into(template, player, tick, &mut out);
    out
}

/// Renders one template string for one player into a legacy-formatted [`Text`].
pub fn render_text(template: &str, player: &PlayerContext<'_>, tick: &TickContext<'_>) -> Text {
    let mut out = String::with_capacity(template.len() + 16);
    expand_into(template, player, tick, &mut out);
    messages::legacy(&out)
}

fn expand_inner(
    template: &str,
    player: &PlayerContext<'_>,
    tick: &TickContext<'_>,
    allow_animations: bool,
    out: &mut String,
) {
    let bytes = template.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'%' {
            let next_pct = template[i..].find('%').map_or(bytes.len(), |off| i + off);
            out.push_str(&template[i..next_pct]);
            i = next_pct;
            continue;
        }

        let Some(rel_end) = template[i + 1..].find('%') else {
            out.push_str(&template[i..]);
            break;
        };
        let end = i + 1 + rel_end;
        let token = &template[i + 1..end];

        // Treat empty `%%` or `%` followed by whitespace (e.g. `100% %player%`) as literal `%`.
        if token.is_empty() || token.bytes().any(|b| b.is_ascii_whitespace()) {
            out.push('%');
            i += 1;
            continue;
        }

        if write_token(out, token, player, tick, allow_animations) {
            i = end + 1;
        } else {
            out.push_str(&template[i..=end]);
            i = end + 1;
        }
    }
}

fn write_token(
    out: &mut String,
    token: &str,
    player: &PlayerContext<'_>,
    tick: &TickContext<'_>,
    allow_animations: bool,
) -> bool {
    use std::fmt::Write;

    match token {
        "player" => out.push_str(player.name),
        "uuid" => out.push_str(player.uuid),
        "server" => out.push_str(player.server),
        "online" => {
            let _ = write!(out, "{}", tick.online);
        }
        "max" => {
            let _ = write!(out, "{}", tick.max);
        }
        "server_online" => {
            let count = if player.server.is_empty() {
                0
            } else {
                tick.server_online.get(player.server).copied().unwrap_or(0)
            };
            let _ = write!(out, "{count}");
        }
        "ping" => match player.ping {
            Some(ms) => {
                let _ = write!(out, "{ms}");
            }
            None => out.push('?'),
        },
        "ping_colored" => write_ping_colored(out, player.ping),
        "prefix" => out.push_str(player.prefix),
        "suffix" => out.push_str(player.suffix),
        "group" => out.push_str(player.group),
        "weight" => {
            let _ = write!(out, "{}", player.weight);
        }
        "time" => out.push_str(&tick.time_str),
        "date" => out.push_str(&tick.date_str),
        _ => {
            if allow_animations
                && let Some(name) = token.strip_prefix("animation:")
                && let Some(frame) = tick.animation_frames.get(name)
            {
                if frame.contains('%') {
                    expand_inner(frame, player, tick, false, out);
                } else {
                    out.push_str(frame);
                }
                return true;
            }
            return false;
        }
    }
    true
}

/// Scans `template` for `%animation:<name>%` tokens and inserts `<name>` into `out`.
pub fn collect_animation_refs<'a>(template: &'a str, out: &mut HashSet<&'a str>) {
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'%' {
            i += 1;
            continue;
        }
        let Some(rel_end) = template[i + 1..].find('%') else {
            break;
        };
        let end = i + 1 + rel_end;
        let token = &template[i + 1..end];
        if token.is_empty() || token.bytes().any(|b| b.is_ascii_whitespace()) {
            i += 1;
            continue;
        }
        if let Some(name) = token.strip_prefix("animation:")
            && !name.is_empty()
        {
            out.insert(name);
        }
        i = end + 1;
    }
}

/// Three-way field update parsed from JSON: absent, explicit `null`, or value.
pub enum Patch<T> {
    Keep,
    Set(T),
    Clear,
}

impl<T> Patch<T> {
    pub fn is_keep(&self) -> bool {
        matches!(self, Patch::Keep)
    }

    fn apply_default(&self, dst: &mut Option<T>)
    where
        T: Clone,
    {
        match self {
            Patch::Keep => {}
            Patch::Set(v) => *dst = Some(v.clone()),
            Patch::Clear => *dst = None,
        }
    }

    fn apply_override(&self, dst: &mut Option<Option<T>>)
    where
        T: Clone,
    {
        match self {
            Patch::Keep => {}
            Patch::Set(v) => *dst = Some(Some(v.clone())),
            Patch::Clear => *dst = Some(None),
        }
    }
}

pub enum TargetPlayer {
    All,
    One(String),
}

pub enum ResolvedTarget {
    All(usize),
    One(Option<(Uuid, u64)>),
}

/// Tab list `order` field: either a fixed integer or a template string rendering to one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OrderTemplate {
    Int(i32),
    Template(String),
}

pub struct ParsedTabUpdate {
    pub player: TargetPlayer,
    pub reset: bool,
    pub header: Patch<String>,
    pub footer: Patch<String>,
    pub display: Patch<String>,
    pub order: Patch<OrderTemplate>,
}

pub struct ParsedBossBarUpdate {
    pub player: TargetPlayer,
    pub id: String,
    pub remove: bool,
    pub reset: bool,
    pub text: Patch<String>,
    pub progress: Option<f32>,
    pub color: Option<tab::BarColor>,
    pub style: Option<tab::BarStyle>,
}

pub struct ParsedSidebarUpdate {
    pub player: TargetPlayer,
    pub reset: bool,
    pub title: Patch<String>,
    pub lines: Patch<Vec<String>>,
}

pub struct ParsedNameTagUpdate {
    pub player: TargetPlayer,
    pub reset: bool,
    pub prefix: Patch<String>,
    pub suffix: Patch<String>,
    pub color: Patch<u8>,
    pub visible: Patch<bool>,
}

fn parse_target_player(obj: &serde_json::Map<String, Value>) -> Result<TargetPlayer, String> {
    let raw = obj
        .get("player")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing or empty 'player'".to_string())?;
    if raw == "*" {
        Ok(TargetPlayer::All)
    } else {
        Ok(TargetPlayer::One(raw.to_string()))
    }
}

fn parse_reset(obj: &serde_json::Map<String, Value>) -> Result<bool, String> {
    match obj.get("reset") {
        None => Ok(false),
        Some(v) => v.as_bool().ok_or_else(|| "invalid 'reset'".to_string()),
    }
}

fn parse_string_patch(
    obj: &serde_json::Map<String, Value>,
    field: &str,
) -> Result<Patch<String>, String> {
    match obj.get(field) {
        None => Ok(Patch::Keep),
        Some(Value::Null) => Ok(Patch::Clear),
        Some(Value::String(s)) => Ok(Patch::Set(s.clone())),
        Some(_) => Err(format!("invalid '{field}'")),
    }
}

pub fn parse_tab_update(val: &Value) -> Result<ParsedTabUpdate, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "tab update must be an object".to_string())?;
    let player = parse_target_player(obj)?;
    let reset = parse_reset(obj)?;
    let header = parse_string_patch(obj, "header")?;
    let footer = parse_string_patch(obj, "footer")?;
    let display = parse_string_patch(obj, "display")?;
    let order = match obj.get("order") {
        None => Patch::Keep,
        Some(Value::Null) => Patch::Clear,
        Some(Value::String(s)) => Patch::Set(OrderTemplate::Template(s.clone())),
        Some(v) => {
            let n = v
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(|| "invalid 'order'".to_string())?;
            Patch::Set(OrderTemplate::Int(n))
        }
    };
    Ok(ParsedTabUpdate {
        player,
        reset,
        header,
        footer,
        display,
        order,
    })
}

pub fn parse_bossbar_update(val: &Value) -> Result<ParsedBossBarUpdate, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "bossbar update must be an object".to_string())?;
    let player = parse_target_player(obj)?;
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing or empty 'id'".to_string())?
        .to_string();
    let remove = match obj.get("remove") {
        None => false,
        Some(v) => v.as_bool().ok_or_else(|| "invalid 'remove'".to_string())?,
    };
    let reset = parse_reset(obj)?;
    if remove {
        return Ok(ParsedBossBarUpdate {
            player,
            id,
            remove: true,
            reset,
            text: Patch::Keep,
            progress: None,
            color: None,
            style: None,
        });
    }
    let text = parse_string_patch(obj, "text")?;
    let progress = match obj.get("progress") {
        None => None,
        Some(v) => {
            let p = v
                .as_f64()
                .filter(|p| p.is_finite() && (0.0..=1.0).contains(p))
                .ok_or_else(|| "invalid 'progress' (must be 0.0..=1.0)".to_string())?;
            Some(p as f32)
        }
    };
    let color = match obj.get("color") {
        None => None,
        Some(v) => {
            let s = v.as_str().ok_or_else(|| "invalid 'color'".to_string())?;
            Some(tab::BarColor::parse(s).ok_or_else(|| "invalid 'color'".to_string())?)
        }
    };
    let style = match obj.get("style") {
        None => None,
        Some(v) => {
            let s = v.as_str().ok_or_else(|| "invalid 'style'".to_string())?;
            Some(tab::BarStyle::parse(s).ok_or_else(|| "invalid 'style'".to_string())?)
        }
    };
    Ok(ParsedBossBarUpdate {
        player,
        id,
        remove: false,
        reset,
        text,
        progress,
        color,
        style,
    })
}

pub fn parse_sidebar_update(val: &Value) -> Result<ParsedSidebarUpdate, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "sidebar update must be an object".to_string())?;
    let player = parse_target_player(obj)?;
    let reset = parse_reset(obj)?;
    let title = parse_string_patch(obj, "title")?;
    let lines = match obj.get("lines") {
        None => Patch::Keep,
        Some(Value::Null) => Patch::Clear,
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len().min(MAX_SIDEBAR_LINES));
            for item in arr {
                let s = item
                    .as_str()
                    .ok_or_else(|| "sidebar 'lines' must contain strings".to_string())?;
                if out.len() < MAX_SIDEBAR_LINES {
                    out.push(s.to_owned());
                }
            }
            Patch::Set(out)
        }
        Some(_) => return Err("invalid 'lines'".to_string()),
    };
    Ok(ParsedSidebarUpdate {
        player,
        reset,
        title,
        lines,
    })
}

fn parse_nametag_color(name: &str) -> Option<u8> {
    match name {
        "black" => Some(0),
        "dark_blue" => Some(1),
        "dark_green" => Some(2),
        "dark_aqua" => Some(3),
        "dark_red" => Some(4),
        "dark_purple" => Some(5),
        "gold" => Some(6),
        "gray" => Some(7),
        "dark_gray" => Some(8),
        "blue" => Some(9),
        "green" => Some(10),
        "aqua" => Some(11),
        "red" => Some(12),
        "light_purple" => Some(13),
        "yellow" => Some(14),
        "white" => Some(15),
        _ => None,
    }
}

pub fn parse_nametag_update(val: &Value) -> Result<ParsedNameTagUpdate, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "nametag update must be an object".to_string())?;
    let player = parse_target_player(obj)?;
    let reset = parse_reset(obj)?;
    let prefix = parse_string_patch(obj, "prefix")?;
    let suffix = parse_string_patch(obj, "suffix")?;
    let color = match obj.get("color") {
        None => Patch::Keep,
        Some(Value::Null) => Patch::Clear,
        Some(Value::String(s)) => {
            let id = parse_nametag_color(s).ok_or_else(|| "invalid 'color'".to_string())?;
            Patch::Set(id)
        }
        Some(_) => return Err("invalid 'color'".to_string()),
    };
    let visible = match obj.get("visible") {
        None => Patch::Keep,
        Some(Value::Null) => Patch::Clear,
        Some(Value::Bool(b)) => Patch::Set(*b),
        Some(_) => return Err("invalid 'visible'".to_string()),
    };
    Ok(ParsedNameTagUpdate {
        player,
        reset,
        prefix,
        suffix,
        color,
        visible,
    })
}

#[derive(Clone, Default)]
struct TabDefault {
    header: Option<String>,
    footer: Option<String>,
    display: Option<String>,
    order: Option<OrderTemplate>,
}

impl TabDefault {
    fn is_empty(&self) -> bool {
        self.header.is_none()
            && self.footer.is_none()
            && self.display.is_none()
            && self.order.is_none()
    }
}

#[derive(Clone, Default)]
struct TabOverride {
    header: Option<Option<String>>,
    footer: Option<Option<String>>,
    display: Option<Option<String>>,
    order: Option<Option<OrderTemplate>>,
}

impl TabOverride {
    fn is_empty(&self) -> bool {
        self.header.is_none()
            && self.footer.is_none()
            && self.display.is_none()
            && self.order.is_none()
    }
}

#[derive(Clone)]
struct BossBarTemplate {
    text: String,
    progress: f32,
    color: tab::BarColor,
    style: tab::BarStyle,
}

#[derive(Clone, Default)]
struct BossBarOverride {
    /// `None` = inherit default, `Some(None)` = explicitly hidden, `Some(Some(t))` = override.
    text: Option<Option<String>>,
    progress: Option<f32>,
    color: Option<tab::BarColor>,
    style: Option<tab::BarStyle>,
}

#[derive(Clone, Default)]
struct SidebarDefault {
    title: Option<String>,
    lines: Option<Vec<String>>,
}

impl SidebarDefault {
    fn is_empty(&self) -> bool {
        self.title.is_none() && self.lines.is_none()
    }
}

#[derive(Clone, Default)]
struct SidebarOverride {
    /// `None` = inherit default, `Some(None)` = hidden, `Some(Some(t))` = override.
    title: Option<Option<String>>,
    /// `None` = inherit default, `Some(None)` = cleared (empty), `Some(Some(l))` = override.
    lines: Option<Option<Vec<String>>>,
}

impl SidebarOverride {
    fn is_empty(&self) -> bool {
        self.title.is_none() && self.lines.is_none()
    }
}

#[derive(Clone, Default)]
struct NameTagDefault {
    prefix: Option<String>,
    suffix: Option<String>,
    color: Option<u8>,
    visible: Option<bool>,
}

impl NameTagDefault {
    fn is_empty(&self) -> bool {
        self.prefix.is_none()
            && self.suffix.is_none()
            && self.color.is_none()
            && self.visible.is_none()
    }
}

#[derive(Clone, Default)]
struct NameTagOverride {
    prefix: Option<Option<String>>,
    suffix: Option<Option<String>>,
    color: Option<Option<u8>>,
    visible: Option<Option<bool>>,
}

impl NameTagOverride {
    fn is_empty(&self) -> bool {
        self.prefix.is_none()
            && self.suffix.is_none()
            && self.color.is_none()
            && self.visible.is_none()
    }
}

#[derive(Clone, Default)]
struct PlayerOverrides {
    session_seq: u64,
    tab: TabOverride,
    nametag: NameTagOverride,
    bars: HashMap<String, BossBarOverride>,
    sidebar: SidebarOverride,
}

impl PlayerOverrides {
    fn is_empty(&self) -> bool {
        self.tab.is_empty()
            && self.nametag.is_empty()
            && self.bars.is_empty()
            && self.sidebar.is_empty()
    }
}

#[derive(Clone, PartialEq)]
struct RenderedBar {
    text: String,
    progress: f32,
    color: tab::BarColor,
    style: tab::BarStyle,
}

#[derive(Clone, PartialEq, Eq)]
struct RenderedNameTag {
    prefix: Option<String>,
    suffix: Option<String>,
    color: Option<u8>,
    visible: bool,
}

#[derive(Clone, Default)]
struct RenderedHud {
    session_seq: u64,
    header: Option<String>,
    footer: Option<String>,
    display: Option<String>,
    order: Option<i32>,
    tag: Option<RenderedNameTag>,
    bars: HashMap<String, RenderedBar>,
    sidebar: Option<(String, Vec<String>)>,
}

/// Input for rendering one online-in-play player during a HUD tick.
pub struct PlayerRenderInput<'a> {
    pub uuid: Uuid,
    pub session_seq: u64,
    pub ctx: PlayerContext<'a>,
}

/// Output of rendering one player's HUD: only fields that changed vs the last render.
#[derive(Default)]
pub struct RenderedActions {
    pub header_footer: Option<(Option<Text>, Option<Text>)>,
    pub look: Option<tab::Look>,
    pub bars: Vec<(String, Option<tab::Bar>)>,
    pub sidebar: Option<Option<(Text, Vec<Text>)>>,
}

impl RenderedActions {
    pub fn is_empty(&self) -> bool {
        self.header_footer.is_none()
            && self.look.is_none()
            && self.bars.is_empty()
            && self.sidebar.is_none()
    }
}

/// Complete proxy-side HUD template store, overrides, and last-rendered cache.
#[derive(Default)]
pub struct HudState {
    pub settings: HudSettings,
    tab_default: TabDefault,
    nametag_default: NameTagDefault,
    bars_default: HashMap<String, BossBarTemplate>,
    sidebar_default: SidebarDefault,
    overrides: HashMap<Uuid, PlayerOverrides>,
    rendered: HashMap<Uuid, RenderedHud>,
}

impl HudState {
    pub fn is_idle(&self) -> bool {
        self.tab_default.is_empty()
            && self.nametag_default.is_empty()
            && self.bars_default.is_empty()
            && self.sidebar_default.is_empty()
            && self.overrides.is_empty()
            && self.rendered.is_empty()
    }

    pub fn effective_refresh_ms(&self) -> u64 {
        let base = self.settings.refresh_ms.max(MIN_REFRESH_MS);
        if self.settings.animations.is_empty() {
            return base;
        }
        let mut used = HashSet::new();
        if let Some(s) = &self.tab_default.header {
            collect_animation_refs(s, &mut used);
        }
        if let Some(s) = &self.tab_default.footer {
            collect_animation_refs(s, &mut used);
        }
        if let Some(s) = &self.tab_default.display {
            collect_animation_refs(s, &mut used);
        }
        if let Some(OrderTemplate::Template(s)) = &self.tab_default.order {
            collect_animation_refs(s, &mut used);
        }
        if let Some(s) = &self.nametag_default.prefix {
            collect_animation_refs(s, &mut used);
        }
        if let Some(s) = &self.nametag_default.suffix {
            collect_animation_refs(s, &mut used);
        }
        for bar in self.bars_default.values() {
            collect_animation_refs(&bar.text, &mut used);
        }
        if let Some(s) = &self.sidebar_default.title {
            collect_animation_refs(s, &mut used);
        }
        if let Some(lines) = &self.sidebar_default.lines {
            for line in lines.iter().take(MAX_SIDEBAR_LINES) {
                collect_animation_refs(line, &mut used);
            }
        }
        for ov in self.overrides.values() {
            if let Some(Some(s)) = &ov.tab.header {
                collect_animation_refs(s, &mut used);
            }
            if let Some(Some(s)) = &ov.tab.footer {
                collect_animation_refs(s, &mut used);
            }
            if let Some(Some(s)) = &ov.tab.display {
                collect_animation_refs(s, &mut used);
            }
            if let Some(Some(OrderTemplate::Template(s))) = &ov.tab.order {
                collect_animation_refs(s, &mut used);
            }
            if let Some(Some(s)) = &ov.nametag.prefix {
                collect_animation_refs(s, &mut used);
            }
            if let Some(Some(s)) = &ov.nametag.suffix {
                collect_animation_refs(s, &mut used);
            }
            for bar in ov.bars.values() {
                if let Some(Some(s)) = &bar.text {
                    collect_animation_refs(s, &mut used);
                }
            }
            if let Some(Some(s)) = &ov.sidebar.title {
                collect_animation_refs(s, &mut used);
            }
            if let Some(Some(lines)) = &ov.sidebar.lines {
                for line in lines.iter().take(MAX_SIDEBAR_LINES) {
                    collect_animation_refs(line, &mut used);
                }
            }
        }
        let min_anim = used
            .into_iter()
            .filter_map(|name| self.settings.animations.get(name))
            .filter(|anim| !anim.frames.is_empty())
            .map(|anim| anim.interval_ms.max(MIN_REFRESH_MS))
            .min();
        match min_anim {
            Some(anim_ms) => base.min(anim_ms).max(MIN_REFRESH_MS),
            None => base,
        }
    }

    pub fn remove_player(&mut self, uuid: Uuid, session_seq: u64) {
        if self
            .overrides
            .get(&uuid)
            .is_some_and(|ov| ov.session_seq == session_seq)
        {
            self.overrides.remove(&uuid);
        }
        if self
            .rendered
            .get(&uuid)
            .is_some_and(|r| r.session_seq == session_seq)
        {
            self.rendered.remove(&uuid);
        }
    }

    fn player_overrides_mut(&mut self, uuid: Uuid, seq: u64) -> &mut PlayerOverrides {
        let entry = self
            .overrides
            .entry(uuid)
            .or_insert_with(|| PlayerOverrides {
                session_seq: seq,
                ..Default::default()
            });
        if entry.session_seq != seq {
            *entry = PlayerOverrides {
                session_seq: seq,
                ..Default::default()
            };
        }
        entry
    }

    pub fn apply_tab(&mut self, updates: &[(ParsedTabUpdate, ResolvedTarget)]) -> usize {
        let mut updated = 0usize;
        for (u, target) in updates {
            match target {
                ResolvedTarget::All(online) => {
                    updated += *online;
                    if u.reset {
                        self.tab_default = TabDefault::default();
                    }
                    u.header.apply_default(&mut self.tab_default.header);
                    u.footer.apply_default(&mut self.tab_default.footer);
                    u.display.apply_default(&mut self.tab_default.display);
                    u.order.apply_default(&mut self.tab_default.order);
                }
                ResolvedTarget::One(None) => {}
                ResolvedTarget::One(Some((uuid, seq))) => {
                    updated += 1;
                    let ov = self.player_overrides_mut(*uuid, *seq);
                    if u.reset {
                        ov.tab = TabOverride::default();
                    }
                    u.header.apply_override(&mut ov.tab.header);
                    u.footer.apply_override(&mut ov.tab.footer);
                    u.display.apply_override(&mut ov.tab.display);
                    u.order.apply_override(&mut ov.tab.order);
                    if ov.is_empty() {
                        self.overrides.remove(uuid);
                    }
                }
            }
        }
        updated
    }

    pub fn apply_nametag(&mut self, updates: &[(ParsedNameTagUpdate, ResolvedTarget)]) -> usize {
        let mut updated = 0usize;
        for (u, target) in updates {
            match target {
                ResolvedTarget::All(online) => {
                    updated += *online;
                    if u.reset {
                        self.nametag_default = NameTagDefault::default();
                    }
                    u.prefix.apply_default(&mut self.nametag_default.prefix);
                    u.suffix.apply_default(&mut self.nametag_default.suffix);
                    u.color.apply_default(&mut self.nametag_default.color);
                    u.visible.apply_default(&mut self.nametag_default.visible);
                }
                ResolvedTarget::One(None) => {}
                ResolvedTarget::One(Some((uuid, seq))) => {
                    updated += 1;
                    let ov = self.player_overrides_mut(*uuid, *seq);
                    if u.reset {
                        ov.nametag = NameTagOverride::default();
                    }
                    u.prefix.apply_override(&mut ov.nametag.prefix);
                    u.suffix.apply_override(&mut ov.nametag.suffix);
                    u.color.apply_override(&mut ov.nametag.color);
                    u.visible.apply_override(&mut ov.nametag.visible);
                    if ov.is_empty() {
                        self.overrides.remove(uuid);
                    }
                }
            }
        }
        updated
    }

    pub fn apply_bossbar(
        &mut self,
        plugin: &str,
        updates: &[(ParsedBossBarUpdate, ResolvedTarget)],
    ) -> Result<usize, String> {
        // Validate new bars across the whole batch before mutating any state.
        let mut sim_defaults: HashSet<String> = self.bars_default.keys().cloned().collect();
        let mut sim_player: HashMap<Uuid, HashMap<String, bool>> = HashMap::new();

        for (u, target) in updates {
            let key = format!("{plugin}/{}", u.id);
            match target {
                ResolvedTarget::All(_) => {
                    if u.remove {
                        sim_defaults.remove(&key);
                        continue;
                    }
                    if u.reset {
                        sim_defaults.remove(&key);
                    }
                    match &u.text {
                        Patch::Set(_) => {
                            sim_defaults.insert(key);
                        }
                        Patch::Clear => {
                            sim_defaults.remove(&key);
                        }
                        Patch::Keep => {
                            let has_fields =
                                u.progress.is_some() || u.color.is_some() || u.style.is_some();
                            if (!u.reset || has_fields) && !sim_defaults.contains(&key) {
                                return Err("missing 'text' for new bossbar".to_string());
                            }
                        }
                    }
                }
                ResolvedTarget::One(None) => {}
                ResolvedTarget::One(Some((uuid, seq))) => {
                    let p_map = sim_player.entry(*uuid).or_insert_with(|| {
                        self.overrides
                            .get(uuid)
                            .filter(|ov| ov.session_seq == *seq)
                            .map(|ov| {
                                ov.bars
                                    .iter()
                                    .filter_map(|(k, b)| match &b.text {
                                        Some(Some(_)) => Some((k.clone(), true)),
                                        Some(None) => Some((k.clone(), false)),
                                        None => None,
                                    })
                                    .collect()
                            })
                            .unwrap_or_default()
                    });
                    if u.remove {
                        p_map.insert(key, false);
                        continue;
                    }
                    if u.reset {
                        p_map.remove(&key);
                    }
                    match &u.text {
                        Patch::Set(_) => {
                            p_map.insert(key, true);
                        }
                        Patch::Clear => {
                            p_map.insert(key, false);
                        }
                        Patch::Keep => {
                            let has_fields =
                                u.progress.is_some() || u.color.is_some() || u.style.is_some();
                            if u.reset && !has_fields {
                                continue;
                            }
                            let exists = match p_map.get(&key) {
                                Some(&v) => v,
                                None => sim_defaults.contains(&key),
                            };
                            if !exists {
                                return Err("missing 'text' for new bossbar".to_string());
                            }
                        }
                    }
                }
            }
        }

        let mut updated = 0usize;
        for (u, target) in updates {
            let key = format!("{plugin}/{}", u.id);
            match target {
                ResolvedTarget::All(online) => {
                    updated += *online;
                    if u.remove {
                        self.bars_default.remove(&key);
                        // Prune per-player entries for `key` that only hid or tweaked the default.
                        self.overrides.retain(|_, ov| {
                            if let Some(bar_ov) = ov.bars.get(&key)
                                && !matches!(bar_ov.text, Some(Some(_)))
                            {
                                ov.bars.remove(&key);
                            }
                            !ov.is_empty()
                        });
                        continue;
                    }
                    if u.reset {
                        self.bars_default.remove(&key);
                    }
                    match &u.text {
                        Patch::Clear => {
                            self.bars_default.remove(&key);
                        }
                        Patch::Set(t) => {
                            let entry =
                                self.bars_default
                                    .entry(key)
                                    .or_insert_with(|| BossBarTemplate {
                                        text: t.clone(),
                                        progress: 1.0,
                                        color: tab::BarColor::Purple,
                                        style: tab::BarStyle::Progress,
                                    });
                            entry.text = t.clone();
                            if let Some(p) = u.progress {
                                entry.progress = p;
                            }
                            if let Some(c) = u.color {
                                entry.color = c;
                            }
                            if let Some(s) = u.style {
                                entry.style = s;
                            }
                        }
                        Patch::Keep => {
                            if let Some(entry) = self.bars_default.get_mut(&key) {
                                if let Some(p) = u.progress {
                                    entry.progress = p;
                                }
                                if let Some(c) = u.color {
                                    entry.color = c;
                                }
                                if let Some(s) = u.style {
                                    entry.style = s;
                                }
                            }
                        }
                    }
                }
                ResolvedTarget::One(None) => {}
                ResolvedTarget::One(Some((uuid, seq))) => {
                    updated += 1;
                    let has_default = self.bars_default.contains_key(&key);
                    let ov = self.player_overrides_mut(*uuid, *seq);
                    if u.remove {
                        if has_default {
                            ov.bars.insert(
                                key,
                                BossBarOverride {
                                    text: Some(None),
                                    progress: None,
                                    color: None,
                                    style: None,
                                },
                            );
                        } else {
                            ov.bars.remove(&key);
                        }
                        if ov.is_empty() {
                            self.overrides.remove(uuid);
                        }
                        continue;
                    }
                    if u.reset {
                        ov.bars.remove(&key);
                    }
                    let has_fields = !u.text.is_keep()
                        || u.progress.is_some()
                        || u.color.is_some()
                        || u.style.is_some();
                    if has_fields {
                        let bar_ov = ov.bars.entry(key).or_default();
                        u.text.apply_override(&mut bar_ov.text);
                        if matches!(u.text, Patch::Clear) {
                            bar_ov.progress = None;
                            bar_ov.color = None;
                            bar_ov.style = None;
                        } else {
                            if let Some(p) = u.progress {
                                bar_ov.progress = Some(p);
                            }
                            if let Some(c) = u.color {
                                bar_ov.color = Some(c);
                            }
                            if let Some(s) = u.style {
                                bar_ov.style = Some(s);
                            }
                        }
                    }
                    if ov.is_empty() {
                        self.overrides.remove(uuid);
                    }
                }
            }
        }
        Ok(updated)
    }

    pub fn apply_sidebar(
        &mut self,
        updates: &[(ParsedSidebarUpdate, ResolvedTarget)],
    ) -> Result<usize, String> {
        let mut sim_def_title = self.sidebar_default.title.is_some();
        let mut sim_player_title: HashMap<Uuid, Option<bool>> = HashMap::new();

        for (u, target) in updates {
            match target {
                ResolvedTarget::All(_) => {
                    if u.reset {
                        sim_def_title = false;
                    }
                    match &u.title {
                        Patch::Set(_) => sim_def_title = true,
                        Patch::Clear => sim_def_title = false,
                        Patch::Keep => {
                            if !u.lines.is_keep() && !sim_def_title {
                                return Err("missing 'title' for new sidebar".to_string());
                            }
                        }
                    }
                }
                ResolvedTarget::One(None) => {}
                ResolvedTarget::One(Some((uuid, seq))) => {
                    let p_title = sim_player_title.entry(*uuid).or_insert_with(|| {
                        self.overrides
                            .get(uuid)
                            .filter(|ov| ov.session_seq == *seq)
                            .and_then(|ov| ov.sidebar.title.as_ref().map(|opt| opt.is_some()))
                    });
                    if u.reset {
                        *p_title = None;
                    }
                    match &u.title {
                        Patch::Set(_) => *p_title = Some(true),
                        Patch::Clear => *p_title = Some(false),
                        Patch::Keep => {
                            if !u.lines.is_keep() && !p_title.unwrap_or(sim_def_title) {
                                return Err("missing 'title' for new sidebar".to_string());
                            }
                        }
                    }
                }
            }
        }

        let mut updated = 0usize;
        for (u, target) in updates {
            match target {
                ResolvedTarget::All(online) => {
                    updated += *online;
                    if u.reset {
                        self.sidebar_default = SidebarDefault::default();
                    }
                    u.title.apply_default(&mut self.sidebar_default.title);
                    if matches!(u.title, Patch::Clear) && u.lines.is_keep() {
                        self.sidebar_default.lines = None;
                    } else {
                        u.lines.apply_default(&mut self.sidebar_default.lines);
                    }
                }
                ResolvedTarget::One(None) => {}
                ResolvedTarget::One(Some((uuid, seq))) => {
                    updated += 1;
                    let ov = self.player_overrides_mut(*uuid, *seq);
                    if u.reset {
                        ov.sidebar = SidebarOverride::default();
                    }
                    u.title.apply_override(&mut ov.sidebar.title);
                    if matches!(u.title, Patch::Clear) && u.lines.is_keep() {
                        ov.sidebar.lines = None;
                    } else {
                        u.lines.apply_override(&mut ov.sidebar.lines);
                    }
                    if ov.is_empty() {
                        self.overrides.remove(uuid);
                    }
                }
            }
        }
        Ok(updated)
    }

    /// Renders all `players` with a single shared [`TickContext`] and reusable scratch buffer.
    /// Returns `(player_index, actions)` only for players whose rendered output changed.
    pub fn render_all(
        &mut self,
        online: usize,
        max: usize,
        server_online: HashMap<&str, usize>,
        now_ms: u64,
        players: &[PlayerRenderInput<'_>],
    ) -> Vec<(usize, RenderedActions)> {
        let tick = TickContext::new(online, max, server_online, now_ms, &self.settings);
        let mut scratch = String::with_capacity(128);
        let mut out = Vec::new();
        for (idx, p) in players.iter().enumerate() {
            let actions = render_player_parts(
                &self.tab_default,
                &self.nametag_default,
                &self.bars_default,
                &self.sidebar_default,
                &self.overrides,
                &mut self.rendered,
                p.uuid,
                p.session_seq,
                &p.ctx,
                &tick,
                &mut scratch,
            );
            if !actions.is_empty() {
                out.push((idx, actions));
            }
        }
        out
    }

    /// Renders effective templates for `uuid` (`session_seq`), compares against `rendered`,
    /// updates `rendered` in place, and returns only what changed.
    pub fn render_player(
        &mut self,
        uuid: Uuid,
        session_seq: u64,
        player: &PlayerContext<'_>,
        tick: &TickContext<'_>,
        scratch: &mut String,
    ) -> RenderedActions {
        render_player_parts(
            &self.tab_default,
            &self.nametag_default,
            &self.bars_default,
            &self.sidebar_default,
            &self.overrides,
            &mut self.rendered,
            uuid,
            session_seq,
            player,
            tick,
            scratch,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn render_player_parts(
    tab_default: &TabDefault,
    nametag_default: &NameTagDefault,
    bars_default: &HashMap<String, BossBarTemplate>,
    sidebar_default: &SidebarDefault,
    overrides: &HashMap<Uuid, PlayerOverrides>,
    rendered_map: &mut HashMap<Uuid, RenderedHud>,
    uuid: Uuid,
    session_seq: u64,
    player: &PlayerContext<'_>,
    tick: &TickContext<'_>,
    scratch: &mut String,
) -> RenderedActions {
    let mut actions = RenderedActions::default();

    let ov = overrides
        .get(&uuid)
        .filter(|o| o.session_seq == session_seq);

    let rendered = rendered_map.entry(uuid).or_insert_with(|| RenderedHud {
        session_seq,
        ..Default::default()
    });
    if rendered.session_seq != session_seq {
        *rendered = RenderedHud {
            session_seq,
            ..Default::default()
        };
    }

    // 1. Tab header & footer
    let header_tpl = effective_field(&tab_default.header, ov.and_then(|o| o.tab.header.as_ref()));
    let footer_tpl = effective_field(&tab_default.footer, ov.and_then(|o| o.tab.footer.as_ref()));

    let mut hf_changed = false;
    let next_header = header_tpl.map(|tpl| {
        scratch.clear();
        expand_into(tpl, player, tick, scratch);
        if rendered.header.as_deref() != Some(scratch.as_str()) {
            hf_changed = true;
        }
        scratch.clone()
    });
    if next_header.is_none() && rendered.header.is_some() {
        hf_changed = true;
    }

    let next_footer = footer_tpl.map(|tpl| {
        scratch.clear();
        expand_into(tpl, player, tick, scratch);
        if rendered.footer.as_deref() != Some(scratch.as_str()) {
            hf_changed = true;
        }
        scratch.clone()
    });
    if next_footer.is_none() && rendered.footer.is_some() {
        hf_changed = true;
    }

    if hf_changed {
        rendered.header = next_header;
        rendered.footer = next_footer;
        actions.header_footer = Some((
            rendered.header.as_deref().map(messages::legacy),
            rendered.footer.as_deref().map(messages::legacy),
        ));
    }

    // 2. Tab display, order & name tag
    let display_tpl = effective_field(
        &tab_default.display,
        ov.and_then(|o| o.tab.display.as_ref()),
    );
    let order_tpl = effective_field(&tab_default.order, ov.and_then(|o| o.tab.order.as_ref()));

    let mut look_changed = false;
    let next_display = display_tpl.map(|tpl| {
        scratch.clear();
        expand_into(tpl, player, tick, scratch);
        if rendered.display.as_deref() != Some(scratch.as_str()) {
            look_changed = true;
        }
        scratch.clone()
    });
    if next_display.is_none() && rendered.display.is_some() {
        look_changed = true;
    }

    let next_order = match order_tpl {
        None => None,
        Some(OrderTemplate::Int(n)) => Some(*n),
        Some(OrderTemplate::Template(tpl)) => {
            scratch.clear();
            expand_into(tpl, player, tick, scratch);
            scratch.trim().parse::<i32>().ok()
        }
    };
    if next_order != rendered.order {
        look_changed = true;
    }

    let prefix_tpl = effective_field(
        &nametag_default.prefix,
        ov.and_then(|o| o.nametag.prefix.as_ref()),
    );
    let suffix_tpl = effective_field(
        &nametag_default.suffix,
        ov.and_then(|o| o.nametag.suffix.as_ref()),
    );
    let color_val = effective_field(
        &nametag_default.color,
        ov.and_then(|o| o.nametag.color.as_ref()),
    )
    .copied();
    let visible_val = effective_field(
        &nametag_default.visible,
        ov.and_then(|o| o.nametag.visible.as_ref()),
    )
    .copied();

    let next_tag = if prefix_tpl.is_some()
        || suffix_tpl.is_some()
        || color_val.is_some()
        || visible_val.is_some()
    {
        let prefix = prefix_tpl.map(|tpl| {
            scratch.clear();
            expand_into(tpl, player, tick, scratch);
            scratch.clone()
        });
        let suffix = suffix_tpl.map(|tpl| {
            scratch.clear();
            expand_into(tpl, player, tick, scratch);
            scratch.clone()
        });
        Some(RenderedNameTag {
            prefix,
            suffix,
            color: color_val,
            visible: visible_val.unwrap_or(true),
        })
    } else {
        None
    };
    if next_tag != rendered.tag {
        look_changed = true;
    }

    if look_changed {
        rendered.display = next_display;
        rendered.order = next_order;
        rendered.tag = next_tag;
        let has_look =
            rendered.display.is_some() || rendered.order.is_some() || rendered.tag.is_some();
        actions.look = Some(tab::Look {
            display: rendered.display.as_deref().map(messages::legacy),
            order: rendered.order,
            tag: rendered.tag.as_ref().map(|t| tab::NameTag {
                prefix: t
                    .prefix
                    .as_deref()
                    .map(messages::legacy)
                    .unwrap_or_default(),
                suffix: t
                    .suffix
                    .as_deref()
                    .map(messages::legacy)
                    .unwrap_or_default(),
                color: t.color,
                visible: t.visible,
            }),
            name: has_look.then(|| player.name.to_owned()),
        });
    }

    // 3. Boss bars
    let mut bar_keys: Vec<String> = Vec::with_capacity(
        bars_default.len() + ov.map_or(0, |o| o.bars.len()) + rendered.bars.len(),
    );
    for k in bars_default.keys() {
        bar_keys.push(k.clone());
    }
    if let Some(o) = ov {
        for k in o.bars.keys() {
            if !bar_keys.contains(k) {
                bar_keys.push(k.clone());
            }
        }
    }
    for k in rendered.bars.keys() {
        if !bar_keys.contains(k) {
            bar_keys.push(k.clone());
        }
    }

    for key in bar_keys {
        let def = bars_default.get(&key);
        let bar_ov = ov.and_then(|o| o.bars.get(&key));
        let text_tpl = match bar_ov.and_then(|b| b.text.as_ref()) {
            Some(Some(t)) => Some(t.as_str()),
            Some(None) => None,
            None => def.map(|d| d.text.as_str()),
        };
        let Some(tpl) = text_tpl else {
            if rendered.bars.remove(&key).is_some() {
                actions.bars.push((key, None));
            }
            continue;
        };
        let progress = bar_ov
            .and_then(|b| b.progress)
            .or_else(|| def.map(|d| d.progress))
            .unwrap_or(1.0);
        let color = bar_ov
            .and_then(|b| b.color)
            .or_else(|| def.map(|d| d.color))
            .unwrap_or(tab::BarColor::Purple);
        let style = bar_ov
            .and_then(|b| b.style)
            .or_else(|| def.map(|d| d.style))
            .unwrap_or(tab::BarStyle::Progress);

        scratch.clear();
        expand_into(tpl, player, tick, scratch);

        let unchanged = rendered.bars.get(&key).is_some_and(|prev| {
            prev.text == *scratch
                && prev.progress == progress
                && prev.color == color
                && prev.style == style
        });
        if !unchanged {
            let text = messages::legacy(scratch);
            rendered.bars.insert(
                key.clone(),
                RenderedBar {
                    text: scratch.clone(),
                    progress,
                    color,
                    style,
                },
            );
            actions.bars.push((
                key,
                Some(tab::Bar {
                    text,
                    progress,
                    color,
                    style,
                }),
            ));
        }
    }

    // 4. Sidebar
    let sb_title_tpl = effective_field(
        &sidebar_default.title,
        ov.and_then(|o| o.sidebar.title.as_ref()),
    );
    if let Some(title_tpl) = sb_title_tpl {
        let lines_tpl: &[String] = match ov.and_then(|o| o.sidebar.lines.as_ref()) {
            Some(Some(l)) => l.as_slice(),
            Some(None) => &[],
            None => sidebar_default.lines.as_deref().unwrap_or(&[]),
        };
        scratch.clear();
        expand_into(title_tpl, player, tick, scratch);
        let next_title = scratch.clone();
        let mut next_lines = Vec::with_capacity(lines_tpl.len().min(MAX_SIDEBAR_LINES));
        for line_tpl in lines_tpl.iter().take(MAX_SIDEBAR_LINES) {
            scratch.clear();
            expand_into(line_tpl, player, tick, scratch);
            next_lines.push(scratch.clone());
        }
        let unchanged = rendered
            .sidebar
            .as_ref()
            .is_some_and(|(t, l)| *t == next_title && *l == next_lines);
        if !unchanged {
            let title_text = messages::legacy(&next_title);
            let line_texts = next_lines.iter().map(|s| messages::legacy(s)).collect();
            rendered.sidebar = Some((next_title, next_lines));
            actions.sidebar = Some(Some((title_text, line_texts)));
        }
    } else if rendered.sidebar.take().is_some() {
        actions.sidebar = Some(None);
    }

    // Clean up rendered entry if nothing is currently rendered on screen for this player.
    if rendered.header.is_none()
        && rendered.footer.is_none()
        && rendered.display.is_none()
        && rendered.order.is_none()
        && rendered.tag.is_none()
        && rendered.bars.is_empty()
        && rendered.sidebar.is_none()
    {
        rendered_map.remove(&uuid);
    }

    actions
}

fn effective_field<'a, T>(def: &'a Option<T>, ov: Option<&'a Option<T>>) -> Option<&'a T> {
    match ov {
        Some(inner) => inner.as_ref(),
        None => def.as_ref(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_player<'a>() -> PlayerContext<'a> {
        PlayerContext {
            name: "Notch",
            uuid: "069a79f4-44e9-4726-a5be-fca90e38aaf5",
            server: "lobby",
            ping: Some(23),
            prefix: "&c[Admin] ",
            suffix: "",
            group: "admin",
            weight: 100,
        }
    }

    #[test]
    fn civil_from_days_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(10_957), (2000, 1, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        assert_eq!(civil_from_days(19_783), (2024, 3, 1));
        assert_eq!(civil_from_days(47_482), (2100, 1, 1));
        assert_eq!(civil_from_days(47_541), (2100, 3, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }

    #[test]
    fn datetime_from_unix_ms_and_offsets() {
        let unix_ms = (20_791u64 * 86_400 + 72_550) * 1000;
        let utc = DateTime::from_unix_ms(unix_ms, 0);
        assert_eq!(
            utc,
            DateTime {
                year: 2026,
                month: 12,
                day: 4,
                hour: 20,
                minute: 9,
                second: 10,
            }
        );
        assert_eq!(utc.format("%H:%M:%S"), "20:09:10");
        assert_eq!(utc.format("%d/%m/%Y"), "04/12/2026");

        let plus5 = DateTime::from_unix_ms(unix_ms, 300);
        assert_eq!(plus5.format("%Y-%m-%d %H:%M:%S"), "2026-12-05 01:09:10");

        let before_epoch = DateTime::from_unix_ms(0, -60);
        assert_eq!(
            before_epoch.format("%Y-%m-%d %H:%M:%S"),
            "1969-12-31 23:00:00"
        );
    }

    #[test]
    fn format_preserves_unknown_percent_sequences() {
        let dt = DateTime {
            year: 2026,
            month: 7,
            day: 9,
            hour: 5,
            minute: 4,
            second: 3,
        };
        assert_eq!(dt.format("%H:%M %% %q %d/%m/%Y"), "05:04 % %q 09/07/2026");
    }

    #[test]
    fn ping_formatting_thresholds() {
        assert_eq!(format_ping_colored(None), "?");
        assert_eq!(format_ping_colored(Some(0)), "&a0");
        assert_eq!(format_ping_colored(Some(79)), "&a79");
        assert_eq!(format_ping_colored(Some(80)), "&e80");
        assert_eq!(format_ping_colored(Some(149)), "&e149");
        assert_eq!(format_ping_colored(Some(150)), "&6150");
        assert_eq!(format_ping_colored(Some(299)), "&6299");
        assert_eq!(format_ping_colored(Some(300)), "&c300");
    }

    #[test]
    fn expand_all_placeholders_and_keep_unknown() {
        let p1 = sample_player();
        let p2 = PlayerContext {
            name: "Alex",
            ping: None,
            ..sample_player()
        };

        let mut settings = HudSettings::default();
        settings.animations.insert(
            "title".to_owned(),
            Animation {
                interval_ms: 500,
                frames: vec!["F0".to_owned(), "F1-%player%".to_owned()],
            },
        );
        // 2026-12-04T20:09:10Z, plus 500ms -> frame 1
        let now_ms = (20_791u64 * 86_400 + 72_550) * 1000 + 500;
        let server_online = HashMap::from([("lobby", 2), ("survival", 1)]);
        let tick = TickContext::new(12, 500, server_online, now_ms, &settings);

        let tpl = "%prefix%%player%%suffix% (%uuid%) %server% %server_online%/%online%/%max% %ping% %ping_colored% %group% %weight% %time% %date% %animation:title% %unknown% %animation:missing%";
        assert_eq!(
            expand(tpl, &p1, &tick),
            "&c[Admin] Notch (069a79f4-44e9-4726-a5be-fca90e38aaf5) lobby 2/12/500 23 &a23 admin 100 20:09:10 04/12/2026 F1-Notch %unknown% %animation:missing%"
        );

        assert_eq!(expand("%ping% %ping_colored%", &p2, &tick), "? ?");
    }

    #[test]
    fn literal_percent_does_not_swallow_next_placeholder() {
        let p1 = sample_player();
        let settings = HudSettings::default();
        let tick = TickContext::new(1, 10, HashMap::new(), 0, &settings);

        assert_eq!(expand("100% %player% 50%", &p1, &tick), "100% Notch 50%");
    }

    #[test]
    fn animation_wraps_and_handles_empty_frames() {
        let empty = Animation {
            interval_ms: 100,
            frames: vec![],
        };
        assert_eq!(resolve_animation_frame(&empty, 1000), None);

        let anim = Animation {
            interval_ms: 250,
            frames: vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
        };
        assert_eq!(resolve_animation_frame(&anim, 0), Some("a"));
        assert_eq!(resolve_animation_frame(&anim, 249), Some("a"));
        assert_eq!(resolve_animation_frame(&anim, 250), Some("b"));
        assert_eq!(resolve_animation_frame(&anim, 500), Some("c"));
        assert_eq!(resolve_animation_frame(&anim, 750), Some("a"));
    }

    #[test]
    fn effective_refresh_respects_used_animations_and_min_50() {
        let mut state = HudState::default();
        state.settings.animations.insert(
            "unused".to_owned(),
            Animation {
                interval_ms: 100,
                frames: vec!["a".to_owned(), "b".to_owned()],
            },
        );
        assert_eq!(state.effective_refresh_ms(), 1000);

        state.settings.animations.insert(
            "title".to_owned(),
            Animation {
                interval_ms: 250,
                frames: vec!["&bSweep".to_owned(), "&fSweep".to_owned()],
            },
        );
        state.tab_default.header = Some("%animation:title%".to_owned());
        assert_eq!(state.effective_refresh_ms(), 250);

        state.settings.animations.insert(
            "fast".to_owned(),
            Animation {
                interval_ms: 10,
                frames: vec!["1".to_owned(), "2".to_owned()],
            },
        );
        state.tab_default.display = Some("%animation:fast% %player%".to_owned());
        assert_eq!(state.effective_refresh_ms(), 50);

        state
            .settings
            .animations
            .get_mut("fast")
            .unwrap()
            .interval_ms = 400;
        state.settings.refresh_ms = 120;
        assert_eq!(state.effective_refresh_ms(), 120);
    }

    #[test]
    fn collect_animation_refs_handles_literal_percent_and_multiple_tokens() {
        let mut names = HashSet::new();
        collect_animation_refs(
            "100% %animation:glow% text %unknown% %animation:spin%",
            &mut names,
        );
        assert_eq!(names.len(), 2);
        assert!(names.contains("glow"));
        assert!(names.contains("spin"));
    }

    #[test]
    fn hud_settings_validation_and_partial_updates() {
        let mut settings = HudSettings::default();
        assert!(
            settings
                .apply_json(&serde_json::json!({"refresh_ms": 20}))
                .is_err()
        );
        assert!(
            settings
                .apply_json(&serde_json::json!({"utc_offset_minutes": "bad"}))
                .is_err()
        );
        assert!(
            settings
                .apply_json(
                    &serde_json::json!({"animations": {"a": {"interval_ms": 0, "frames": ["x"]}}})
                )
                .is_err()
        );

        settings
            .apply_json(&serde_json::json!({
                "refresh_ms": 250,
                "utc_offset_minutes": 60,
                "time_format": "%H:%M",
                "animations": {"spin": {"interval_ms": 100, "frames": ["1", "2"]}}
            }))
            .unwrap();
        assert_eq!(settings.refresh_ms, 250);
        assert_eq!(settings.utc_offset_minutes, 60);
        assert_eq!(settings.time_format, "%H:%M");
        assert_eq!(settings.date_format, "%d/%m/%Y");

        // Absent fields keep their value
        settings
            .apply_json(&serde_json::json!({"date_format": "%Y-%m-%d"}))
            .unwrap();
        assert_eq!(settings.refresh_ms, 250);
        assert_eq!(settings.time_format, "%H:%M");
        assert_eq!(settings.date_format, "%Y-%m-%d");
        assert_eq!(settings.animations.len(), 1);
    }

    #[test]
    fn layering_reset_and_order_templates() {
        let mut state = HudState::default();
        let u1 = Uuid::new_v4();
        let u2 = Uuid::new_v4();

        // Set "*" defaults with %weight% order
        let updates = vec![(
            parse_tab_update(&serde_json::json!({
                "player": "*",
                "header": "Hi %player%",
                "order": "%weight%"
            }))
            .unwrap(),
            ResolvedTarget::All(2),
        )];
        assert_eq!(state.apply_tab(&updates), 2);

        // Override u1 header, set non-integer order on u2
        let updates = vec![
            (
                parse_tab_update(&serde_json::json!({
                    "player": "Alice",
                    "header": "Custom %player%"
                }))
                .unwrap(),
                ResolvedTarget::One(Some((u1, 1))),
            ),
            (
                parse_tab_update(&serde_json::json!({
                    "player": "Bob",
                    "order": "not_an_int"
                }))
                .unwrap(),
                ResolvedTarget::One(Some((u2, 2))),
            ),
        ];
        assert_eq!(state.apply_tab(&updates), 2);

        let settings = HudSettings::default();
        let tick = TickContext::new(2, 10, HashMap::new(), 0, &settings);
        let mut buf = String::new();

        let p1 = PlayerContext {
            name: "Alice",
            uuid: "u1",
            server: "lobby",
            ping: None,
            prefix: "",
            suffix: "",
            group: "admin",
            weight: 100,
        };
        let a1 = state.render_player(u1, 1, &p1, &tick, &mut buf);
        assert!(a1.header_footer.is_some());
        assert_eq!(a1.look.as_ref().unwrap().order, Some(100));
        assert_eq!(state.rendered[&u1].header.as_deref(), Some("Custom Alice"));

        let p2 = PlayerContext {
            name: "Bob",
            uuid: "u2",
            server: "lobby",
            ping: None,
            prefix: "",
            suffix: "",
            group: "default",
            weight: 10,
        };
        let a2 = state.render_player(u2, 2, &p2, &tick, &mut buf);
        assert_eq!(state.rendered[&u2].header.as_deref(), Some("Hi Bob"));
        assert_eq!(a2.look, None); // order non-integer ignored, display None -> unchanged

        // Reset u1 restores default header
        let reset = vec![(
            parse_tab_update(&serde_json::json!({"player": "Alice", "reset": true})).unwrap(),
            ResolvedTarget::One(Some((u1, 1))),
        )];
        state.apply_tab(&reset);
        let a1_after = state.render_player(u1, 1, &p1, &tick, &mut buf);
        assert!(a1_after.header_footer.is_some());
        assert_eq!(state.rendered[&u1].header.as_deref(), Some("Hi Alice"));

        let rendered = render_text("&aHi %player% (%online%)", &p1, &tick);
        assert_eq!(rendered, messages::legacy("&aHi Alice (2)"));
    }

    #[test]
    fn nametag_parsing_layering_and_look_name() {
        assert!(
            parse_nametag_update(&serde_json::json!({"player": "Alice", "color": "nope"})).is_err()
        );
        assert!(
            parse_nametag_update(&serde_json::json!({"player": "Alice", "visible": "yes"}))
                .is_err()
        );

        let mut state = HudState::default();
        let u1 = Uuid::new_v4();
        let u2 = Uuid::new_v4();

        let defs = vec![(
            parse_nametag_update(&serde_json::json!({
                "player": "*",
                "prefix": "%prefix%",
                "suffix": " &7[%server%]",
                "color": "gray",
                "visible": true
            }))
            .unwrap(),
            ResolvedTarget::All(2),
        )];
        assert_eq!(state.apply_nametag(&defs), 2);
        assert!(!state.is_idle());

        let ovs = vec![(
            parse_nametag_update(&serde_json::json!({
                "player": "Alice",
                "color": "red",
                "visible": false
            }))
            .unwrap(),
            ResolvedTarget::One(Some((u1, 1))),
        )];
        assert_eq!(state.apply_nametag(&ovs), 1);

        let settings = HudSettings::default();
        let tick = TickContext::new(2, 10, HashMap::new(), 0, &settings);
        let mut buf = String::new();
        let p1 = PlayerContext {
            name: "Alice",
            uuid: "u1",
            server: "lobby",
            ping: None,
            prefix: "&c[Admin] ",
            suffix: "",
            group: "admin",
            weight: 100,
        };
        let p2 = PlayerContext {
            name: "Bob",
            uuid: "u2",
            server: "lobby",
            ping: None,
            prefix: "",
            suffix: "",
            group: "default",
            weight: 0,
        };

        let a1 = state.render_player(u1, 1, &p1, &tick, &mut buf);
        let l1 = a1.look.unwrap();
        assert_eq!(l1.name.as_deref(), Some("Alice"));
        let t1 = l1.tag.unwrap();
        assert_eq!(t1.prefix, messages::legacy("&c[Admin] "));
        assert_eq!(t1.suffix, messages::legacy(" &7[lobby]"));
        assert_eq!(t1.color, Some(12)); // red
        assert!(!t1.visible);

        let a2 = state.render_player(u2, 2, &p2, &tick, &mut buf);
        let l2 = a2.look.unwrap();
        assert_eq!(l2.name.as_deref(), Some("Bob"));
        let t2 = l2.tag.unwrap();
        assert_eq!(t2.color, Some(7)); // gray
        assert!(t2.visible);

        // Clear all fields for Alice -> tag becomes None and Look.name is None
        let clr = vec![(
            parse_nametag_update(&serde_json::json!({
                "player": "Alice",
                "prefix": null,
                "suffix": null,
                "color": null,
                "visible": null
            }))
            .unwrap(),
            ResolvedTarget::One(Some((u1, 1))),
        )];
        state.apply_nametag(&clr);
        let a1_clr = state.render_player(u1, 1, &p1, &tick, &mut buf);
        let l1_clr = a1_clr.look.unwrap();
        assert_eq!(l1_clr.tag, None);
        assert_eq!(l1_clr.name, None);

        // Order-only tab look still sets Look.name
        let ord = vec![(
            parse_tab_update(&serde_json::json!({"player": "Alice", "order": 50})).unwrap(),
            ResolvedTarget::One(Some((u1, 1))),
        )];
        state.apply_tab(&ord);
        let a1_ord = state.render_player(u1, 1, &p1, &tick, &mut buf);
        let l1_ord = a1_ord.look.unwrap();
        assert_eq!(l1_ord.order, Some(50));
        assert_eq!(l1_ord.name.as_deref(), Some("Alice"));
    }
}
