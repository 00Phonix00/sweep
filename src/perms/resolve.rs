//! Flattening a user's nodes and inherited groups into one lookup table.

use std::collections::{HashMap, HashSet, VecDeque};

use super::{Group, Node, Tristate, User};

/// A user's effective permissions on one server, ready for fast lookups.
#[derive(Clone, Debug, Default)]
pub struct Resolved {
    /// Lowercase key -> value. Wildcard keys (`a.b.*`, `*`) are kept as-is.
    map: HashMap<String, bool>,
}

impl Resolved {
    /// Builds the table for `user` on `server` at time `now` (unix seconds).
    ///
    /// Precedence, highest first (the first holder to set a key wins):
    /// 1. the user's own nodes,
    /// 2. inherited groups, breadth-first in the order their `group.<name>` nodes
    ///    appear (the user's direct groups, then theirs, ...), each group once,
    ///    with cycles ignored. Missing groups are skipped.
    ///
    /// Within one holder, a node for this specific server beats a global one with
    /// the same key. Expired nodes and nodes that don't apply on `server`
    /// (see [`super::Node::applies_on`]) are ignored, including inheritance nodes.
    /// Inheritance nodes set to false don't inherit.
    pub fn build(
        user: &User,
        groups: &HashMap<String, Group>,
        server: Option<&str>,
        now: i64,
    ) -> Self {
        let mut resolved = Self::default();
        visit_holders(user, groups, server, now, |effective| {
            for node in effective {
                resolved
                    .map
                    .entry(node.key.to_lowercase())
                    .or_insert(node.value);
            }
        });
        resolved
    }

    /// Looks a permission up: the exact key first, then wildcards from most to
    /// least specific (`a.b.c` -> `a.b.*` -> `a.*` -> `*`). Case-insensitive.
    pub fn check(&self, permission: &str) -> Tristate {
        let key = permission.to_lowercase();
        if let Some(&value) = self.map.get(&key) {
            return tristate(value);
        }

        let mut prefix = key.as_str();
        while let Some(dot) = prefix.rfind('.') {
            prefix = &prefix[..dot];
            let wildcard = format!("{prefix}.*");
            if let Some(&value) = self.map.get(&wildcard) {
                return tristate(value);
            }
        }

        if key != "*"
            && let Some(&value) = self.map.get("*")
        {
            return tristate(value);
        }

        Tristate::Undefined
    }
}

fn tristate(value: bool) -> Tristate {
    if value {
        Tristate::True
    } else {
        Tristate::False
    }
}

/// Returns the effective applicable nodes for one holder (unexpired at `now`, applying on
/// `server`), with server-specific nodes winning over global ones for the same key.
pub(crate) fn holder_effective_nodes<'a>(
    nodes: &'a [Node],
    server: Option<&str>,
    now: i64,
) -> Vec<&'a Node> {
    let applicable: Vec<&Node> = nodes
        .iter()
        .filter(|n| !n.is_expired(now) && n.applies_on(server))
        .collect();
    dedup_holder_nodes(&applicable).0
}

/// Visits `user` and then inherited groups breadth-first in permission precedence order,
/// passing each holder's effective applicable nodes to `visit`.
pub(crate) fn visit_holders<'a>(
    user: &'a User,
    groups: &'a HashMap<String, Group>,
    server: Option<&str>,
    now: i64,
    mut visit: impl FnMut(&[&'a Node]),
) {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();

    visit_one_holder(
        &user.nodes,
        server,
        now,
        &mut visited,
        &mut queue,
        &mut visit,
    );

    while let Some(group_name) = queue.pop_front() {
        let Some(group) = groups.get(&group_name) else {
            continue;
        };
        visit_one_holder(
            &group.nodes,
            server,
            now,
            &mut visited,
            &mut queue,
            &mut visit,
        );
    }
}

fn visit_one_holder<'a>(
    nodes: &'a [Node],
    server: Option<&str>,
    now: i64,
    visited: &mut HashSet<String>,
    queue: &mut VecDeque<String>,
    visit: &mut impl FnMut(&[&'a Node]),
) {
    let applicable: Vec<&Node> = nodes
        .iter()
        .filter(|n| !n.is_expired(now) && n.applies_on(server))
        .collect();
    let (effective, holder_values) = dedup_holder_nodes(&applicable);
    visit(&effective);

    // Enqueue inherited groups in the order their `group.<name>` nodes appear.
    for node in applicable {
        let Some(group) = node.group() else {
            continue;
        };
        let key_lower = node.key.to_lowercase();
        if holder_values.get(&key_lower) == Some(&true) {
            let group_lower = group.to_lowercase();
            if visited.insert(group_lower.clone()) {
                queue.push_back(group_lower);
            }
        }
    }
}

fn dedup_holder_nodes<'a>(applicable: &[&'a Node]) -> (Vec<&'a Node>, HashMap<String, bool>) {
    let mut values: HashMap<String, bool> = HashMap::with_capacity(applicable.len());
    let mut effective: Vec<&'a Node> = Vec::with_capacity(applicable.len());
    // Within one holder, server-specific nodes beat global ones for the same key.
    for node in applicable
        .iter()
        .copied()
        .filter(|n| n.server.is_some())
        .chain(applicable.iter().copied().filter(|n| n.server.is_none()))
    {
        values.entry(node.key.to_lowercase()).or_insert_with(|| {
            effective.push(node);
            node.value
        });
    }
    (effective, values)
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn user_with(nodes: Vec<Node>) -> User {
        User {
            uuid: Uuid::nil(),
            username: "alice".into(),
            primary_group: "default".into(),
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

    fn node(key: &str, value: bool) -> Node {
        Node {
            value,
            ..Node::new(key)
        }
    }

    #[test]
    fn user_beats_group() {
        let groups = HashMap::from([group("vip", vec![node("sweep.fly", true)])]);
        let user = user_with(vec![Node::inherit("vip"), node("sweep.fly", false)]);

        let r = Resolved::build(&user, &groups, None, 100);
        assert_eq!(r.check("sweep.fly"), Tristate::False);
    }

    #[test]
    fn nearer_group_beats_farther_bfs() {
        // user -> [a, b], a -> [c], b sets perm=false, c sets perm=true.
        // Direct groups a and b are visited before grandchild c, so b wins.
        let groups = HashMap::from([
            group("a", vec![Node::inherit("c")]),
            group("b", vec![node("sweep.tp", false)]),
            group(
                "c",
                vec![node("sweep.tp", true), node("sweep.only_c", true)],
            ),
        ]);
        let user = user_with(vec![Node::inherit("a"), Node::inherit("b")]);

        let r = Resolved::build(&user, &groups, None, 100);
        assert_eq!(r.check("sweep.tp"), Tristate::False);
        assert_eq!(r.check("sweep.only_c"), Tristate::True);
    }

    #[test]
    fn server_specific_beats_global_within_holder() {
        // Put the global node first to ensure order in Vec doesn't override specificity.
        let user = user_with(vec![
            node("sweep.build", true),
            Node {
                server: Some("Lobby".into()),
                ..node("sweep.build", false)
            },
            Node {
                server: Some("survival".into()),
                ..node("sweep.survival_only", true)
            },
        ]);
        let groups = HashMap::new();

        let on_lobby = Resolved::build(&user, &groups, Some("lobby"), 100);
        assert_eq!(on_lobby.check("sweep.build"), Tristate::False);
        assert_eq!(on_lobby.check("sweep.survival_only"), Tristate::Undefined);

        let on_survival = Resolved::build(&user, &groups, Some("survival"), 100);
        assert_eq!(on_survival.check("sweep.build"), Tristate::True);
        assert_eq!(on_survival.check("sweep.survival_only"), Tristate::True);

        let proxy_wide = Resolved::build(&user, &groups, None, 100);
        assert_eq!(proxy_wide.check("sweep.build"), Tristate::True);
        assert_eq!(proxy_wide.check("sweep.survival_only"), Tristate::Undefined);
    }

    #[test]
    fn wildcards_order_and_false_values() {
        let user = user_with(vec![
            node("*", true),
            node("a.*", false),
            node("a.b.*", true),
            node("a.b.c", false),
        ]);
        let r = Resolved::build(&user, &HashMap::new(), None, 100);

        assert_eq!(r.check("A.B.C"), Tristate::False);
        assert_eq!(r.check("a.b.d"), Tristate::True);
        assert_eq!(r.check("a.x.y"), Tristate::False);
        assert_eq!(r.check("other.perm"), Tristate::True);
    }

    #[test]
    fn undefined_when_absent() {
        let user = user_with(vec![node("a.b", true)]);
        let r = Resolved::build(&user, &HashMap::new(), None, 100);
        assert_eq!(r.check("a.c"), Tristate::Undefined);
    }

    #[test]
    fn expired_and_world_nodes_ignored() {
        let groups = HashMap::from([group("expired_group", vec![node("from.expired", true)])]);
        let user = user_with(vec![
            Node {
                expiry: Some(100),
                ..node("sweep.temp", true)
            },
            Node {
                expiry: Some(101),
                ..node("sweep.active", true)
            },
            Node {
                world: Some("world".into()),
                ..node("sweep.world", true)
            },
            Node {
                expiry: Some(100),
                ..Node::inherit("expired_group")
            },
        ]);

        let r = Resolved::build(&user, &groups, Some("lobby"), 100);
        assert_eq!(r.check("sweep.temp"), Tristate::Undefined);
        assert_eq!(r.check("sweep.active"), Tristate::True);
        assert_eq!(r.check("sweep.world"), Tristate::Undefined);
        assert_eq!(r.check("from.expired"), Tristate::Undefined);
    }

    #[test]
    fn inheritance_cycles_and_missing_groups() {
        let groups = HashMap::from([
            group("a", vec![Node::inherit("b"), Node::inherit("missing")]),
            group("b", vec![Node::inherit("a"), node("sweep.ok", true)]),
        ]);
        let user = user_with(vec![Node::inherit("a")]);

        let r = Resolved::build(&user, &groups, None, 100);
        assert_eq!(r.check("sweep.ok"), Tristate::True);
        assert_eq!(r.check("sweep.none"), Tristate::Undefined);
    }

    #[test]
    fn negated_inheritance_does_not_inherit() {
        let groups = HashMap::from([group("x", vec![node("sweep.secret", true)])]);
        let user = user_with(vec![Node {
            value: false,
            ..Node::inherit("x")
        }]);

        let r = Resolved::build(&user, &groups, None, 100);
        assert_eq!(r.check("sweep.secret"), Tristate::Undefined);
        assert_eq!(r.check("group.x"), Tristate::False);
    }

    #[test]
    fn server_specific_negated_inheritance_blocks_global_inheritance_in_same_holder() {
        let groups = HashMap::from([group("x", vec![node("sweep.secret", true)])]);
        let user = user_with(vec![
            Node::inherit("x"),
            Node {
                value: false,
                server: Some("lobby".into()),
                ..Node::inherit("x")
            },
        ]);

        let on_lobby = Resolved::build(&user, &groups, Some("lobby"), 100);
        assert_eq!(on_lobby.check("sweep.secret"), Tristate::Undefined);

        let on_other = Resolved::build(&user, &groups, Some("survival"), 100);
        assert_eq!(on_other.check("sweep.secret"), Tristate::True);
    }
}
