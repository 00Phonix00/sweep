//! Chat message formatting and case-insensitive word filtering.

use sweep_pdk::Player;

/// Replaces tokens in `template` in a single pass so substituted values (such as a player's
/// chat message) are never re-scanned for placeholders.
pub fn replace_tokens(template: &str, pairs: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while !rest.is_empty() {
        if let Some((token, value)) = pairs.iter().find(|(tok, _)| rest.starts_with(tok)) {
            out.push_str(value);
            rest = &rest[token.len()..];
        } else if let Some(ch) = rest.chars().next() {
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}

/// Formats a chat or staff-chat line using `player` fields (`prefix`, `suffix`, `group`,
/// `server`, `name`) and `message`.
pub fn format_player_line(template: &str, player: &Player, message: &str) -> String {
    let prefix = player.prefix.as_deref().unwrap_or("");
    let suffix = player.suffix.as_deref().unwrap_or("");
    let server = player.server.as_deref().unwrap_or("");
    replace_tokens(
        template,
        &[
            ("%prefix%", prefix),
            ("%suffix%", suffix),
            ("%group%", &player.group),
            ("%server%", server),
            ("{player}", &player.name),
            ("{message}", message),
        ],
    )
}

/// Formats a staff-chat line sent from the Sweep console.
pub fn format_console_staff_line(template: &str, message: &str) -> String {
    replace_tokens(
        template,
        &[
            ("%prefix%", ""),
            ("%suffix%", ""),
            ("%group%", "console"),
            ("%server%", "console"),
            ("{player}", "Console"),
            ("{message}", message),
        ],
    )
}

/// Replaces all case-insensitive occurrences of any non-empty entry in `words` with `*`
/// (matching the matched substring's character length).
pub fn filter_words(input: &str, words: &[String]) -> String {
    if input.is_empty() || words.is_empty() {
        return input.to_owned();
    }

    let orig_chars: Vec<char> = input.chars().collect();
    let lower_chars: Vec<char> = orig_chars.iter().flat_map(|c| c.to_lowercase()).collect();
    // Map each lowercased char back to its original char index so Unicode 1->many
    // lowercasing (unlikely for ASCII, possible in Unicode) cannot go out of bounds.
    let mut lower_to_orig = Vec::with_capacity(lower_chars.len());
    for (orig_idx, ch) in orig_chars.iter().enumerate() {
        for _ in ch.to_lowercase() {
            lower_to_orig.push(orig_idx);
        }
    }

    let patterns: Vec<Vec<char>> = words
        .iter()
        .map(|w| w.trim())
        .filter(|w| !w.is_empty())
        .map(|w| w.chars().flat_map(char::to_lowercase).collect())
        .filter(|p: &Vec<char>| !p.is_empty())
        .collect();

    if patterns.is_empty() {
        return input.to_owned();
    }

    let mut masked = vec![false; orig_chars.len()];
    for pattern in &patterns {
        let plen = pattern.len();
        if plen > lower_chars.len() {
            continue;
        }
        let mut i = 0;
        while i + plen <= lower_chars.len() {
            if &lower_chars[i..i + plen] == pattern.as_slice() {
                for &orig_idx in &lower_to_orig[i..i + plen] {
                    masked[orig_idx] = true;
                }
                i += plen;
            } else {
                i += 1;
            }
        }
    }

    orig_chars
        .into_iter()
        .zip(masked)
        .map(|(ch, is_masked)| if is_masked { '*' } else { ch })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_player() -> Player {
        Player {
            uuid: "uuid-notch".to_owned(),
            name: "Notch".to_owned(),
            ip: "127.0.0.1".to_owned(),
            server: Some("lobby".to_owned()),
            protocol: 774,
            ping: Some(20),
            group: "admin".to_owned(),
            prefix: Some("&c[Admin] ".to_owned()),
            suffix: Some(" &e★".to_owned()),
            weight: 100,
        }
    }

    #[test]
    fn formats_prefix_suffix_player_and_message_without_reexpanding_message() {
        let player = sample_player();
        let line = format_player_line(
            "%prefix%{player}%suffix%&7: &f{message}",
            &player,
            "hello %prefix% {player}",
        );
        assert_eq!(line, "&c[Admin] Notch &e★&7: &fhello %prefix% {player}");
    }

    #[test]
    fn formats_missing_prefix_and_suffix_as_empty() {
        let mut player = sample_player();
        player.prefix = None;
        player.suffix = None;
        let line = format_player_line("%prefix%{player}%suffix%&7: &f{message}", &player, "hi!");
        assert_eq!(line, "Notch&7: &fhi!");
    }

    #[test]
    fn word_filter_is_case_insensitive_and_unicode_safe() {
        let words = vec!["bad".to_owned(), "Frack".to_owned(), String::new()];
        assert_eq!(
            filter_words("This is BAD and fRaCk! Café", &words),
            "This is *** and *****! Café"
        );
        assert_eq!(filter_words("clean message", &words), "clean message");
        assert_eq!(filter_words("nothing filtered", &[]), "nothing filtered");
    }
}
