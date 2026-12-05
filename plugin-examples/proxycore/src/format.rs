//! Rich text formatting for ProxyCore: MiniMessage tags, gradients, legacy `&` / `&#RRGGBB`
//! codes, safe placeholder substitution, and clickable link detection.

use sweep_pdk::TextComponent;

use crate::config::LinksConfig;

/// Values substituted for `<player>`, `<message>`, `<server>`, and `<delay>` placeholders.
#[derive(Clone, Copy, Debug, Default)]
pub struct Placeholders<'a> {
    pub player: &'a str,
    pub message: Option<&'a str>,
    pub server: &'a str,
    pub delay: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Style {
    color: Option<String>,
    bold: Option<bool>,
    italic: Option<bool>,
    underlined: Option<bool>,
    strikethrough: Option<bool>,
    obfuscated: Option<bool>,
}

impl Style {
    fn clear_decorations(&mut self) {
        self.bold = None;
        self.italic = None;
        self.underlined = None;
        self.strikethrough = None;
        self.obfuscated = None;
    }

    fn reset(&mut self) {
        *self = Self::default();
    }

    fn to_component(&self, text: impl Into<String>) -> TextComponent {
        let mut comp = TextComponent::text(text);
        if let Some(ref c) = self.color {
            comp = comp.color(c.clone());
        }
        if let Some(b) = self.bold {
            comp = comp.bold(b);
        }
        if let Some(i) = self.italic {
            comp = comp.italic(i);
        }
        if let Some(u) = self.underlined {
            comp = comp.underlined(u);
        }
        if let Some(s) = self.strikethrough {
            comp = comp.strikethrough(s);
        }
        if let Some(o) = self.obfuscated {
            comp = comp.obfuscated(o);
        }
        comp
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameKind {
    Color,
    Bold,
    Italic,
    Underlined,
    Strikethrough,
    Obfuscated,
}

#[derive(Clone, Debug)]
struct StyleFrame {
    kind: FrameKind,
    previous: Style,
}

#[derive(Clone, Debug)]
struct StyledSpan {
    text: String,
    style: Style,
    link_url: Option<String>,
}

#[derive(Clone, Debug)]
struct ActiveGradient {
    stops: Vec<(u8, u8, u8)>,
    spans: Vec<StyledSpan>,
}

/// Renders a format template into a Sweep [`TextComponent`].
///
/// Supports:
/// - MiniMessage tags: named colors, `<#rrggbb>`, `<color:#rrggbb>`, decorations
///   (`<bold>`/`<b>`, `<italic>`/`<i>`, `<underlined>`/`<u>`, `<strikethrough>`/`<st>`,
///   `<obfuscated>`/`<obf>`, `<reset>`, negated `<!bold>`, closing tags `</...>`),
///   and `<gradient:c1:c2[:...]>...</gradient>`.
/// - Legacy `&` codes (`&0`-`&9`, `&a`-`&f`, `&l`, `&o`, `&n`, `&m`, `&k`, `&r`, `&#rrggbb`).
/// - Safe placeholders: `<player>`, `<message>`, `<server>`, `<delay>`.
///   User `<message>` content is NEVER parsed for MiniMessage or `&` codes; it inherits
///   the active style and optionally turns URLs/domains into clickable `open_url` links.
pub fn render_template(
    template: &str,
    placeholders: &Placeholders<'_>,
    links: Option<&LinksConfig>,
) -> TextComponent {
    let mut style = Style::default();
    let mut stack: Vec<StyleFrame> = Vec::new();
    let mut output: Vec<TextComponent> = Vec::new();
    let mut gradient: Option<ActiveGradient> = None;
    let mut literal_buf = String::new();

    let flush_literal = |buf: &mut String,
                         style: &Style,
                         gradient: &mut Option<ActiveGradient>,
                         output: &mut Vec<TextComponent>| {
        if buf.is_empty() {
            return;
        }
        let text = std::mem::take(buf);
        push_span(
            StyledSpan {
                text,
                style: style.clone(),
                link_url: None,
            },
            gradient,
            output,
        );
    };

    let bytes = template.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];

        // Legacy `&` formatting codes
        if b == b'&' && i + 1 < bytes.len() {
            // Hex `&#RRGGBB`
            if bytes[i + 1] == b'#'
                && i + 8 <= bytes.len()
                && bytes[i + 2..i + 8].iter().all(|c| c.is_ascii_hexdigit())
            {
                flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                let hex = template[i + 1..i + 8].to_ascii_lowercase();
                style.color = Some(hex);
                style.clear_decorations();
                i += 8;
                continue;
            }

            let code = bytes[i + 1].to_ascii_lowercase();
            if let Some(color) = legacy_color(code) {
                flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                style.color = Some(color.to_owned());
                style.clear_decorations();
                i += 2;
                continue;
            }
            match code {
                b'l' => {
                    flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                    style.bold = Some(true);
                    i += 2;
                    continue;
                }
                b'o' => {
                    flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                    style.italic = Some(true);
                    i += 2;
                    continue;
                }
                b'n' => {
                    flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                    style.underlined = Some(true);
                    i += 2;
                    continue;
                }
                b'm' => {
                    flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                    style.strikethrough = Some(true);
                    i += 2;
                    continue;
                }
                b'k' => {
                    flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                    style.obfuscated = Some(true);
                    i += 2;
                    continue;
                }
                b'r' => {
                    flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                    flush_gradient(&mut gradient, &mut output);
                    style.reset();
                    stack.clear();
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }

        // MiniMessage tag or placeholder `<...>`
        if b == b'<'
            && let Some(rel_end) = template[i + 1..].find('>')
        {
            let tag_raw = &template[i + 1..i + 1 + rel_end];
            if !tag_raw.is_empty() && !tag_raw.contains('<') {
                let tag_lower = tag_raw.trim().to_ascii_lowercase();

                // 1. Placeholders
                if tag_lower == "player" {
                    flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                    if !placeholders.player.is_empty() {
                        push_span(
                            StyledSpan {
                                text: placeholders.player.to_owned(),
                                style: style.clone(),
                                link_url: None,
                            },
                            &mut gradient,
                            &mut output,
                        );
                    }
                    i += rel_end + 2;
                    continue;
                }
                if tag_lower == "server" {
                    flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                    if !placeholders.server.is_empty() {
                        push_span(
                            StyledSpan {
                                text: placeholders.server.to_owned(),
                                style: style.clone(),
                                link_url: None,
                            },
                            &mut gradient,
                            &mut output,
                        );
                    }
                    i += rel_end + 2;
                    continue;
                }
                if tag_lower == "delay"
                    && let Some(delay) = placeholders.delay
                {
                    flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                    push_span(
                        StyledSpan {
                            text: delay.to_string(),
                            style: style.clone(),
                            link_url: None,
                        },
                        &mut gradient,
                        &mut output,
                    );
                    i += rel_end + 2;
                    continue;
                }
                if tag_lower == "message"
                    && let Some(msg) = placeholders.message
                {
                    flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                    emit_message_text(msg, &style, links, &mut gradient, &mut output);
                    i += rel_end + 2;
                    continue;
                }

                // 2. Gradient tags
                if let Some(stops) = parse_gradient_tag(&tag_lower) {
                    flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                    flush_gradient(&mut gradient, &mut output);
                    gradient = Some(ActiveGradient {
                        stops,
                        spans: Vec::new(),
                    });
                    i += rel_end + 2;
                    continue;
                }
                if tag_lower == "/gradient" {
                    flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                    flush_gradient(&mut gradient, &mut output);
                    i += rel_end + 2;
                    continue;
                }

                // 3. Reset tag
                if tag_lower == "reset" || tag_lower == "r" {
                    flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                    flush_gradient(&mut gradient, &mut output);
                    style.reset();
                    stack.clear();
                    i += rel_end + 2;
                    continue;
                }

                // 4. Closing tags `</...>`
                if let Some(closing) = tag_lower.strip_prefix('/')
                    && let Some(kind) = closing_tag_kind(closing)
                {
                    flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                    pop_style_frame(&mut style, &mut stack, kind);
                    i += rel_end + 2;
                    continue;
                }

                // 5. Opening decoration tags (including negated `<!bold>`)
                if let Some((kind, value)) = parse_decoration_tag(&tag_lower) {
                    flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                    stack.push(StyleFrame {
                        kind,
                        previous: style.clone(),
                    });
                    apply_decoration(&mut style, kind, value);
                    i += rel_end + 2;
                    continue;
                }

                // 6. Opening color tags (`<red>`, `<#rrggbb>`, `<color:#rrggbb>`, `<c:aqua>`)
                if let Some(color) = parse_color_tag(&tag_lower) {
                    flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
                    stack.push(StyleFrame {
                        kind: FrameKind::Color,
                        previous: style.clone(),
                    });
                    style.color = Some(color);
                    i += rel_end + 2;
                    continue;
                }
            }
        }

        // Regular UTF-8 character
        let ch = template[i..].chars().next().unwrap();
        literal_buf.push(ch);
        i += ch.len_utf8();
    }

    flush_literal(&mut literal_buf, &style, &mut gradient, &mut output);
    flush_gradient(&mut gradient, &mut output);

    match output.len() {
        0 => TextComponent::text(""),
        1 => output.into_iter().next().unwrap(),
        _ => TextComponent::text("").extras(output),
    }
}

fn push_span(
    span: StyledSpan,
    gradient: &mut Option<ActiveGradient>,
    output: &mut Vec<TextComponent>,
) {
    if span.text.is_empty() {
        return;
    }
    if let Some(grad) = gradient.as_mut() {
        grad.spans.push(span);
    } else {
        output.push(span_to_component(span));
    }
}

fn span_to_component(span: StyledSpan) -> TextComponent {
    let mut comp = span.style.to_component(span.text);
    if let Some(url) = span.link_url {
        comp = comp.open_url(url);
    }
    comp
}

fn flush_gradient(gradient: &mut Option<ActiveGradient>, output: &mut Vec<TextComponent>) {
    let Some(grad) = gradient.take() else {
        return;
    };
    if grad.spans.is_empty() || grad.stops.is_empty() {
        return;
    }

    let total_chars: usize = grad.spans.iter().map(|s| s.text.chars().count()).sum();
    if total_chars == 0 {
        return;
    }

    let mut char_idx = 0usize;
    for span in grad.spans {
        if span.link_url.is_some() {
            char_idx += span.text.chars().count();
            output.push(span_to_component(span));
            continue;
        }

        let mut current_color: Option<String> = None;
        let mut run = String::new();

        for ch in span.text.chars() {
            let color = interpolate_gradient(&grad.stops, char_idx, total_chars);
            char_idx += 1;

            if current_color.as_deref() == Some(color.as_str()) {
                run.push(ch);
            } else {
                if !run.is_empty() {
                    let mut st = span.style.clone();
                    st.color = current_color.take();
                    output.push(st.to_component(std::mem::take(&mut run)));
                }
                current_color = Some(color);
                run.push(ch);
            }
        }

        if !run.is_empty() {
            let mut st = span.style.clone();
            st.color = current_color;
            output.push(st.to_component(run));
        }
    }
}

fn interpolate_gradient(stops: &[(u8, u8, u8)], index: usize, total: usize) -> String {
    if stops.len() == 1 || total <= 1 {
        let (r, g, b) = stops[0];
        return format!("#{r:02x}{g:02x}{b:02x}");
    }
    let t = (index as f64) / ((total - 1) as f64);
    let scaled = t * ((stops.len() - 1) as f64);
    let seg = (scaled.floor() as usize).min(stops.len() - 2);
    let frac = scaled - (seg as f64);

    let (r0, g0, b0) = stops[seg];
    let (r1, g1, b1) = stops[seg + 1];

    let r = (f64::from(r0) + (f64::from(r1) - f64::from(r0)) * frac).round() as u8;
    let g = (f64::from(g0) + (f64::from(g1) - f64::from(g0)) * frac).round() as u8;
    let b = (f64::from(b0) + (f64::from(b1) - f64::from(b0)) * frac).round() as u8;

    format!("#{r:02x}{g:02x}{b:02x}")
}

fn emit_message_text(
    message: &str,
    base_style: &Style,
    links: Option<&LinksConfig>,
    gradient: &mut Option<ActiveGradient>,
    output: &mut Vec<TextComponent>,
) {
    if message.is_empty() {
        return;
    }

    let Some(links_cfg) = links.filter(|cfg| cfg.enabled) else {
        push_span(
            StyledSpan {
                text: message.to_owned(),
                style: base_style.clone(),
                link_url: None,
            },
            gradient,
            output,
        );
        return;
    };

    let link_color = normalize_color(&links_cfg.color).unwrap_or_else(|| "blue".to_owned());

    for segment in split_links(message) {
        match segment {
            LinkSegment::Plain(text) => {
                push_span(
                    StyledSpan {
                        text: text.to_owned(),
                        style: base_style.clone(),
                        link_url: None,
                    },
                    gradient,
                    output,
                );
            }
            LinkSegment::Link { display, url } => {
                let mut link_style = base_style.clone();
                link_style.color = Some(link_color.clone());
                if links_cfg.underline {
                    link_style.underlined = Some(true);
                } else if base_style.underlined == Some(true) {
                    link_style.underlined = Some(false);
                }
                push_span(
                    StyledSpan {
                        text: display.to_owned(),
                        style: link_style,
                        link_url: Some(url),
                    },
                    gradient,
                    output,
                );
            }
        }
    }
}

/// Segment produced when splitting a chat/PM message for clickable links.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkSegment<'a> {
    Plain(&'a str),
    Link { display: &'a str, url: String },
}

/// Splits `text` into alternating plain runs and detected URL/domain links.
pub fn split_links(text: &str) -> Vec<LinkSegment<'_>> {
    let mut matches: Vec<(usize, usize, String)> = Vec::new();
    let bytes = text.as_bytes();
    let mut pos = 0;

    while pos < bytes.len() {
        // Skip whitespace
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let token_start = pos;
        while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let token_end = pos;

        if let Some((start, end, url)) = extract_link_span(text, token_start, token_end) {
            matches.push((start, end, url));
        }
    }

    if matches.is_empty() {
        return if text.is_empty() {
            Vec::new()
        } else {
            vec![LinkSegment::Plain(text)]
        };
    }

    let mut segments = Vec::with_capacity(matches.len() * 2 + 1);
    let mut cursor = 0;
    for (start, end, url) in matches {
        if start > cursor {
            segments.push(LinkSegment::Plain(&text[cursor..start]));
        }
        segments.push(LinkSegment::Link {
            display: &text[start..end],
            url,
        });
        cursor = end;
    }
    if cursor < text.len() {
        segments.push(LinkSegment::Plain(&text[cursor..]));
    }
    segments
}

fn extract_link_span(
    text: &str,
    token_start: usize,
    token_end: usize,
) -> Option<(usize, usize, String)> {
    let mut start = token_start;
    let mut end = token_end;

    // Peel leading wrapper punctuation
    while start < end {
        let ch = text[start..end].chars().next()?;
        if matches!(ch, '(' | '[' | '{' | '<' | '"' | '\'') {
            start += ch.len_utf8();
        } else {
            break;
        }
    }

    // Peel trailing sentence punctuation (preserving balanced ')' inside URLs)
    while start < end {
        let ch = text[start..end].chars().next_back()?;
        let strip = match ch {
            '.' | ',' | '!' | '?' | ';' | ':' | ']' | '}' | '>' | '"' | '\'' => true,
            ')' => {
                let slice = &text[start..end];
                let opens = slice.bytes().filter(|&b| b == b'(').count();
                let closes = slice.bytes().filter(|&b| b == b')').count();
                closes > opens
            }
            _ => false,
        };
        if strip {
            end -= ch.len_utf8();
        } else {
            break;
        }
    }

    if start >= end {
        return None;
    }

    let candidate = &text[start..end];
    if is_valid_link(candidate) {
        let url = normalize_url(candidate);
        Some((start, end, url))
    } else {
        None
    }
}

fn normalize_url(candidate: &str) -> String {
    let lower = candidate.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        candidate.to_owned()
    } else {
        format!("https://{candidate}")
    }
}

fn is_valid_link(candidate: &str) -> bool {
    let lower = candidate.to_ascii_lowercase();

    // 1. Explicit http:// or https:// scheme
    if let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    {
        let host = extract_host(rest);
        return !host.is_empty() && (host.contains('.') || host == "localhost");
    }

    // 2. Reject emails or credentials before plain domain
    let authority = candidate.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return false;
    }

    // 3. Plain domain or www.*
    let host = extract_host(authority);
    is_valid_domain(host)
}

fn extract_host(authority_and_rest: &str) -> &str {
    let authority = authority_and_rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");
    // Strip optional :port
    if let Some((h, port)) = authority.rsplit_once(':')
        && !port.is_empty()
        && port.len() <= 5
        && port.bytes().all(|b| b.is_ascii_digit())
    {
        return h;
    }
    authority
}

fn is_valid_domain(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    for label in &labels {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
            return false;
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            return false;
        }
    }
    // TLD must be >= 2 ASCII letters (prevents matching `1.21.4` or `3.14`)
    let tld = labels[labels.len() - 1];
    tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Normalizes a MiniMessage/Minecraft color string (named or `#RRGGBB`, with or without `< >`).
pub fn normalize_color(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim()
        .to_ascii_lowercase();

    if let Some(hex) = trimmed.strip_prefix('#') {
        if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(format!("#{hex}"));
        }
        return None;
    }

    match trimmed.as_str() {
        "black" | "dark_blue" | "dark_green" | "dark_aqua" | "dark_red" | "dark_purple"
        | "gold" | "gray" | "dark_gray" | "blue" | "green" | "aqua" | "red" | "light_purple"
        | "yellow" | "white" => Some(trimmed),
        "grey" => Some("gray".to_owned()),
        "dark_grey" => Some("dark_gray".to_owned()),
        _ => None,
    }
}

fn color_to_rgb(color: &str) -> Option<(u8, u8, u8)> {
    let norm = normalize_color(color)?;
    if let Some(hex) = norm.strip_prefix('#') {
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        return Some((r, g, b));
    }
    Some(match norm.as_str() {
        "black" => (0x00, 0x00, 0x00),
        "dark_blue" => (0x00, 0x00, 0xAA),
        "dark_green" => (0x00, 0xAA, 0x00),
        "dark_aqua" => (0x00, 0xAA, 0xAA),
        "dark_red" => (0xAA, 0x00, 0x00),
        "dark_purple" => (0xAA, 0x00, 0xAA),
        "gold" => (0xFF, 0xAA, 0x00),
        "gray" => (0xAA, 0xAA, 0xAA),
        "dark_gray" => (0x55, 0x55, 0x55),
        "blue" => (0x55, 0x55, 0xFF),
        "green" => (0x55, 0xFF, 0x55),
        "aqua" => (0x55, 0xFF, 0xFF),
        "red" => (0xFF, 0x55, 0x55),
        "light_purple" => (0xFF, 0x55, 0xFF),
        "yellow" => (0xFF, 0xFF, 0x55),
        "white" => (0xFF, 0xFF, 0xFF),
        _ => return None,
    })
}

fn parse_gradient_tag(tag_lower: &str) -> Option<Vec<(u8, u8, u8)>> {
    let rest = tag_lower.strip_prefix("gradient:")?;
    let mut stops = Vec::new();
    for part in rest.split(':') {
        if let Some(rgb) = color_to_rgb(part) {
            stops.push(rgb);
        } else if part.parse::<f64>().is_ok() {
            // Optional MiniMessage gradient phase float; ignore gracefully
            continue;
        } else {
            return None;
        }
    }
    if stops.len() >= 2 { Some(stops) } else { None }
}

fn parse_color_tag(tag_lower: &str) -> Option<String> {
    if let Some(rest) = tag_lower
        .strip_prefix("color:")
        .or_else(|| tag_lower.strip_prefix("colour:"))
        .or_else(|| tag_lower.strip_prefix("c:"))
    {
        return normalize_color(rest);
    }
    normalize_color(tag_lower)
}

fn parse_decoration_tag(tag_lower: &str) -> Option<(FrameKind, bool)> {
    let (negated, name) = match tag_lower.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, tag_lower),
    };
    let kind = match name {
        "bold" | "b" => FrameKind::Bold,
        "italic" | "i" | "em" => FrameKind::Italic,
        "underlined" | "u" => FrameKind::Underlined,
        "strikethrough" | "st" => FrameKind::Strikethrough,
        "obfuscated" | "obf" => FrameKind::Obfuscated,
        _ => return None,
    };
    Some((kind, !negated))
}

fn closing_tag_kind(closing: &str) -> Option<FrameKind> {
    match closing {
        "bold" | "b" => Some(FrameKind::Bold),
        "italic" | "i" | "em" => Some(FrameKind::Italic),
        "underlined" | "u" => Some(FrameKind::Underlined),
        "strikethrough" | "st" => Some(FrameKind::Strikethrough),
        "obfuscated" | "obf" => Some(FrameKind::Obfuscated),
        "color" | "colour" | "c" => Some(FrameKind::Color),
        other if parse_color_tag(other).is_some() => Some(FrameKind::Color),
        _ => None,
    }
}

fn apply_decoration(style: &mut Style, kind: FrameKind, value: bool) {
    match kind {
        FrameKind::Bold => style.bold = Some(value),
        FrameKind::Italic => style.italic = Some(value),
        FrameKind::Underlined => style.underlined = Some(value),
        FrameKind::Strikethrough => style.strikethrough = Some(value),
        FrameKind::Obfuscated => style.obfuscated = Some(value),
        FrameKind::Color => {}
    }
}

fn pop_style_frame(style: &mut Style, stack: &mut Vec<StyleFrame>, kind: FrameKind) {
    if let Some(pos) = stack.iter().rposition(|f| f.kind == kind) {
        let frame = stack.remove(pos);
        match kind {
            FrameKind::Color => style.color = frame.previous.color,
            FrameKind::Bold => style.bold = frame.previous.bold,
            FrameKind::Italic => style.italic = frame.previous.italic,
            FrameKind::Underlined => style.underlined = frame.previous.underlined,
            FrameKind::Strikethrough => style.strikethrough = frame.previous.strikethrough,
            FrameKind::Obfuscated => style.obfuscated = frame.previous.obfuscated,
        }
    } else {
        match kind {
            FrameKind::Color => style.color = None,
            FrameKind::Bold => style.bold = None,
            FrameKind::Italic => style.italic = None,
            FrameKind::Underlined => style.underlined = None,
            FrameKind::Strikethrough => style.strikethrough = None,
            FrameKind::Obfuscated => style.obfuscated = None,
        }
    }
}

fn legacy_color(code: u8) -> Option<&'static str> {
    Some(match code {
        b'0' => "black",
        b'1' => "dark_blue",
        b'2' => "dark_green",
        b'3' => "dark_aqua",
        b'4' => "dark_red",
        b'5' => "dark_purple",
        b'6' => "gold",
        b'7' => "gray",
        b'8' => "dark_gray",
        b'9' => "blue",
        b'a' => "green",
        b'b' => "aqua",
        b'c' => "red",
        b'd' => "light_purple",
        b'e' => "yellow",
        b'f' => "white",
        _ => return None,
    })
}
