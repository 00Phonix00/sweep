//! LuckPerms-style chat meta: prefix, suffix and group weight (plugin API 1.2).
//!
//! LuckPerms stores meta as ordinary permission nodes in the same tables:
//! - `prefix.<priority>.<text>` / `suffix.<priority>.<text>` (value true),
//! - `weight.<n>` on a group.
//!
//! LuckPerms escapes the delimiter characters `.`, `/`, `-` and `$` inside the text with a
//! backslash when it writes these keys (its `Delimiters.escapeCharacters`), so
//! `prefix.100.&c[Admin\.] ` means the text `&c[Admin.] `. Read and write that form so rows
//! stay interchangeable with LuckPerms.

use std::collections::HashMap;

use super::{DEFAULT_GROUP, Group, User, resolve};

/// Resolved meta for one user.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Meta {
    /// Primary group (`"default"` when unset).
    pub group: String,
    pub prefix: Option<String>,
    pub suffix: Option<String>,
    /// Highest `weight.<n>` on the primary group, 0 if none.
    pub weight: i32,
}

/// Resolves meta for `user` on `server` at time `now` (unix seconds).
///
/// Holders are visited in the same order as permission checks ([`super::Resolved::build`]):
/// the user's own nodes, then inherited groups breadth-first. Only nodes that are true,
/// unexpired and apply on `server` count, and only groups inherited through applicable,
/// true `group.<name>` nodes. The highest priority prefix/suffix wins; on equal priority
/// the holder visited first wins.
pub fn resolve(
    user: &User,
    groups: &HashMap<String, Group>,
    server: Option<&str>,
    now: i64,
) -> Meta {
    let group_name = if user.primary_group.is_empty() {
        DEFAULT_GROUP.to_string()
    } else {
        user.primary_group.to_lowercase()
    };

    let mut best_prefix: Option<(i32, String)> = None;
    let mut best_suffix: Option<(i32, String)> = None;

    resolve::visit_holders(user, groups, server, now, |effective| {
        for node in effective {
            if !node.value {
                continue;
            }
            if let Some((prio, text)) = parse_chat_meta("prefix", &node.key)
                && best_prefix.as_ref().is_none_or(|(best, _)| prio > *best)
            {
                best_prefix = Some((prio, text));
            } else if let Some((prio, text)) = parse_chat_meta("suffix", &node.key)
                && best_suffix.as_ref().is_none_or(|(best, _)| prio > *best)
            {
                best_suffix = Some((prio, text));
            }
        }
    });

    let weight = groups
        .get(&group_name)
        .map(|g| group_weight(g, server, now))
        .unwrap_or(0);

    Meta {
        group: group_name,
        prefix: best_prefix.map(|(_, text)| text),
        suffix: best_suffix.map(|(_, text)| text),
        weight,
    }
}

/// `prefix.<priority>.<escaped text>` -> (priority, unescaped text). Same for `suffix`
/// with `kind` = "suffix". None if `key` isn't such a node.
pub fn parse_chat_meta(kind: &str, key: &str) -> Option<(i32, String)> {
    if kind.is_empty() {
        return None;
    }
    let (head, rest) = key.split_once('.')?;
    if !head.eq_ignore_ascii_case(kind) {
        return None;
    }
    let (prio_str, escaped) = rest.split_once('.')?;
    let priority: i32 = prio_str.parse().ok()?;
    Some((priority, unescape_delimiters(escaped)))
}

/// Builds the node key for `kind` ("prefix"/"suffix"), escaping the text like LuckPerms.
pub fn chat_meta_key(kind: &str, priority: i32, text: &str) -> String {
    format!(
        "{}.{}.{}",
        kind.to_ascii_lowercase(),
        priority,
        escape_delimiters(text)
    )
}

pub(crate) fn parse_weight(key: &str) -> Option<i32> {
    let (head, rest) = key.split_once('.')?;
    if !head.eq_ignore_ascii_case("weight") {
        return None;
    }
    rest.parse().ok()
}

pub(crate) fn group_weight(group: &Group, server: Option<&str>, now: i64) -> i32 {
    resolve::holder_effective_nodes(&group.nodes, server, now)
        .into_iter()
        .filter(|n| n.value)
        .filter_map(|n| parse_weight(&n.key))
        .max()
        .unwrap_or(0)
}

fn escape_delimiters(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '.' | '/' | '-' | '$') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn unescape_delimiters(escaped: &str) -> String {
    let mut out = String::with_capacity(escaped.len());
    let mut chars = escaped.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && matches!(chars.peek(), Some('.' | '/' | '-' | '$')) {
            out.push(chars.next().unwrap());
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::perms::Node;

    fn user_with(primary_group: &str, nodes: Vec<Node>) -> User {
        User {
            uuid: Uuid::nil(),
            username: "alice".into(),
            primary_group: primary_group.into(),
            nodes,
        }
    }

    fn group(name: &str, nodes: Vec<Node>) -> (String, Group) {
        (
            name.to_string(),
            Group {
                name: name.to_string(),
                nodes,
            },
        )
    }

    fn raw_node(key: &str, value: bool) -> Node {
        Node {
            key: key.to_string(),
            value,
            server: None,
            world: None,
            expiry: None,
        }
    }

    #[test]
    fn escape_and_parse_round_trips() {
        let key = chat_meta_key("prefix", 100, "&c[Admin.] ");
        assert_eq!(key, r"prefix.100.&c[Admin\.] ");
        assert_eq!(
            parse_chat_meta("prefix", &key),
            Some((100, "&c[Admin.] ".to_string()))
        );
        assert_eq!(parse_chat_meta("suffix", &key), None);

        for text in [
            "a.b-c/d$e",
            "---///...$$$",
            "&b[Mod - VIP/1.2] $ ",
            "",
            r"keep\backslashes",
        ] {
            for kind in ["prefix", "suffix"] {
                for prio in [0, 100, -5] {
                    let k = chat_meta_key(kind, prio, text);
                    assert_eq!(parse_chat_meta(kind, &k), Some((prio, text.to_string())));
                }
            }
        }

        assert_eq!(parse_chat_meta("prefix", "prefix.100"), None);
        assert_eq!(parse_chat_meta("prefix", "prefix.abc.hi"), None);
        assert_eq!(parse_chat_meta("prefix", "prefix..hi"), None);
        assert_eq!(parse_chat_meta("", "prefix.100.hi"), None);
        assert_eq!(parse_chat_meta("prefix", "other.100.hi"), None);
    }

    #[test]
    fn priority_wins_over_holder_distance() {
        let groups = HashMap::from([group(
            "vip",
            vec![
                raw_node(&chat_meta_key("prefix", 200, "&6[VIP] "), true),
                raw_node(&chat_meta_key("suffix", 5, " &7*"), true),
            ],
        )]);
        let user = user_with(
            "vip",
            vec![
                Node::inherit("vip"),
                raw_node(&chat_meta_key("prefix", 100, "&7[User] "), true),
                raw_node(&chat_meta_key("suffix", 50, " &a+"), true),
            ],
        );

        let meta = resolve(&user, &groups, None, 100);
        assert_eq!(meta.prefix.as_deref(), Some("&6[VIP] "));
        assert_eq!(meta.suffix.as_deref(), Some(" &a+"));
    }

    #[test]
    fn tie_goes_to_nearer_holder_bfs() {
        // user -> [a, b], a -> [c]. All set priority 100.
        // Direct groups a and b are visited before grandchild c; a comes before b.
        let groups = HashMap::from([
            group(
                "a",
                vec![
                    Node::inherit("c"),
                    raw_node(&chat_meta_key("prefix", 100, "[A]"), true),
                ],
            ),
            group(
                "b",
                vec![
                    raw_node(&chat_meta_key("prefix", 100, "[B]"), true),
                    raw_node(&chat_meta_key("suffix", 100, "(B)"), true),
                ],
            ),
            group(
                "c",
                vec![
                    raw_node(&chat_meta_key("prefix", 100, "[C]"), true),
                    raw_node(&chat_meta_key("suffix", 100, "(C)"), true),
                ],
            ),
        ]);
        let user = user_with("a", vec![Node::inherit("a"), Node::inherit("b")]);
        let meta = resolve(&user, &groups, None, 100);
        assert_eq!(meta.prefix.as_deref(), Some("[A]"));
        assert_eq!(meta.suffix.as_deref(), Some("(B)"));

        // User beats direct group on equal priority.
        let user_override = user_with(
            "a",
            vec![
                Node::inherit("a"),
                raw_node(&chat_meta_key("prefix", 100, "[Me]"), true),
            ],
        );
        let meta2 = resolve(&user_override, &groups, None, 100);
        assert_eq!(meta2.prefix.as_deref(), Some("[Me]"));
    }

    #[test]
    fn server_specific_prefix_only_on_that_server() {
        let user = user_with(
            "default",
            vec![
                raw_node(&chat_meta_key("prefix", 50, "[Global]"), true),
                Node {
                    server: Some("lobby".into()),
                    ..raw_node(&chat_meta_key("prefix", 100, "[Lobby]"), true)
                },
                Node {
                    server: Some("lobby".into()),
                    ..raw_node(&chat_meta_key("prefix", 50, "[Global]"), false)
                },
            ],
        );
        let groups = HashMap::new();

        let on_lobby = resolve(&user, &groups, Some("Lobby"), 100);
        assert_eq!(on_lobby.prefix.as_deref(), Some("[Lobby]"));

        let on_survival = resolve(&user, &groups, Some("survival"), 100);
        assert_eq!(on_survival.prefix.as_deref(), Some("[Global]"));

        let proxy_wide = resolve(&user, &groups, None, 100);
        assert_eq!(proxy_wide.prefix.as_deref(), Some("[Global]"));
    }

    #[test]
    fn expired_world_and_false_nodes_ignored() {
        let groups = HashMap::from([
            group(
                "expired_parent",
                vec![raw_node(&chat_meta_key("prefix", 500, "[ExpParent]"), true)],
            ),
            group(
                "default",
                vec![
                    Node {
                        expiry: Some(100),
                        ..raw_node("weight.999", true)
                    },
                    raw_node("weight.10", true),
                ],
            ),
        ]);
        let user = user_with(
            "default",
            vec![
                Node::inherit("default"),
                Node {
                    expiry: Some(100),
                    ..Node::inherit("expired_parent")
                },
                Node {
                    expiry: Some(100),
                    ..raw_node(&chat_meta_key("prefix", 200, "[Exp]"), true)
                },
                Node {
                    world: Some("world".into()),
                    ..raw_node(&chat_meta_key("prefix", 200, "[World]"), true)
                },
                raw_node(&chat_meta_key("prefix", 200, "[Negated]"), false),
                raw_node(&chat_meta_key("prefix", 10, "[Active]"), true),
            ],
        );

        let meta = resolve(&user, &groups, Some("lobby"), 100);
        assert_eq!(meta.prefix.as_deref(), Some("[Active]"));
        assert_eq!(meta.weight, 10);
    }

    #[test]
    fn weight_from_primary_group_only_and_default_when_unset() {
        let groups = HashMap::from([
            group(
                "default",
                vec![
                    raw_node("weight.5", true),
                    raw_node(&chat_meta_key("prefix", 1, "[Def]"), true),
                ],
            ),
            group(
                "vip",
                vec![raw_node("weight.50", true), raw_node("weight.20", true)],
            ),
            group("staff", vec![raw_node("weight.100", true)]),
        ]);

        // Unset primary_group falls back to "default".
        let unset_user = user_with("", vec![Node::inherit("default"), Node::inherit("staff")]);
        let unset_meta = resolve(&unset_user, &groups, None, 100);
        assert_eq!(unset_meta.group, "default");
        assert_eq!(unset_meta.weight, 5);
        assert_eq!(unset_meta.prefix.as_deref(), Some("[Def]"));

        // Inherited higher-weight group doesn't override primary group's weight.
        let vip_user = user_with("VIP", vec![Node::inherit("vip"), Node::inherit("staff")]);
        let vip_meta = resolve(&vip_user, &groups, None, 100);
        assert_eq!(vip_meta.group, "vip");
        assert_eq!(vip_meta.weight, 50);

        // Missing primary group gives weight 0.
        let ghost_user = user_with("ghost", vec![]);
        let ghost_meta = resolve(&ghost_user, &groups, None, 100);
        assert_eq!(ghost_meta.group, "ghost");
        assert_eq!(ghost_meta.weight, 0);
        assert_eq!(ghost_meta.prefix, None);
        assert_eq!(ghost_meta.suffix, None);
    }
}
