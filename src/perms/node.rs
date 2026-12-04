//! A permission node, LuckPerms-style.

/// One permission node. Inheritance is a node too: `group.<name>` = true.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    /// Lowercase, e.g. `sweep.server.survival`, `sweep.*`, `*`, `group.admin`.
    pub key: String,
    pub value: bool,
    /// Only applies on this backend server. None = everywhere ("global" in storage).
    pub server: Option<String>,
    /// Only applies in this world. Worlds only exist on backends, so the proxy
    /// ignores nodes that have one. None = "global" in storage.
    pub world: Option<String>,
    /// Unix seconds after which the node no longer applies. None = permanent (0 in storage).
    pub expiry: Option<i64>,
}

/// Lowercases a permission key, except chat meta (`prefix.`, `suffix.`, `meta.`) whose text
/// part is case-sensitive. Permission checks compare keys case-insensitively anyway.
pub fn normalize_key(key: &str) -> String {
    let lower = key.to_lowercase();
    if ["prefix.", "suffix.", "meta."]
        .iter()
        .any(|p| lower.starts_with(p))
    {
        key.to_string()
    } else {
        lower
    }
}

impl Node {
    /// A permanent, global node set to true.
    pub fn new(key: &str) -> Self {
        Self {
            key: normalize_key(key),
            value: true,
            server: None,
            world: None,
            expiry: None,
        }
    }

    /// `group.<name>` = true: inherit from that group.
    pub fn inherit(group: &str) -> Self {
        Self::new(&format!("group.{group}"))
    }

    /// The group name if this is an inheritance node (`group.<name>`).
    pub fn group(&self) -> Option<&str> {
        self.key.strip_prefix("group.").filter(|g| !g.is_empty())
    }

    pub fn is_expired(&self, now: i64) -> bool {
        self.expiry.is_some_and(|exp| now >= exp)
    }

    /// Whether the node counts on the proxy when checking for `server`
    /// (None: checks with no server, which only global nodes satisfy).
    /// Nodes with a world never apply on the proxy; expiry is checked separately.
    pub fn applies_on(&self, server: Option<&str>) -> bool {
        if self.world.is_some() {
            return false;
        }
        match (&self.server, server) {
            (None, _) => true,
            (Some(node_server), Some(target)) => node_server.eq_ignore_ascii_case(target),
            (Some(_), None) => false,
        }
    }

    /// Same key, server and world: setting one replaces the other.
    pub fn same_slot(&self, other: &Node) -> bool {
        self.key.eq_ignore_ascii_case(&other.key)
            && opt_eq_ignore_case(&self.server, &other.server)
            && opt_eq_ignore_case(&self.world, &other.world)
    }
}

fn opt_eq_ignore_case(a: &Option<String>, b: &Option<String>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_and_inherit_lowercase() {
        let n = Node::new("Sweep.Server.Lobby");
        assert_eq!(n.key, "sweep.server.lobby");
        assert!(n.value);
        assert_eq!(n.server, None);
        assert_eq!(n.world, None);
        assert_eq!(n.expiry, None);

        let g = Node::inherit("Admin");
        assert_eq!(g.key, "group.admin");
        assert!(g.value);
        assert_eq!(g.group(), Some("admin"));
    }

    #[test]
    fn group_extraction() {
        assert_eq!(Node::inherit("mod").group(), Some("mod"));

        let mut negated = Node::inherit("vip");
        negated.value = false;
        assert_eq!(negated.group(), Some("vip"));

        assert_eq!(Node::new("group.").group(), None);
        assert_eq!(Node::new("sweep.admin").group(), None);
    }

    #[test]
    fn expiry() {
        let perm = Node::new("a.b");
        assert!(!perm.is_expired(0));
        assert!(!perm.is_expired(i64::MAX));

        let temp = Node {
            expiry: Some(100),
            ..Node::new("a.b")
        };
        assert!(!temp.is_expired(99));
        assert!(temp.is_expired(100));
        assert!(temp.is_expired(101));
    }

    #[test]
    fn applies_on_server_and_world() {
        let global = Node::new("a.b");
        assert!(global.applies_on(None));
        assert!(global.applies_on(Some("lobby")));

        let lobby_only = Node {
            server: Some("Lobby".into()),
            ..Node::new("a.b")
        };
        assert!(!lobby_only.applies_on(None));
        assert!(lobby_only.applies_on(Some("lobby")));
        assert!(lobby_only.applies_on(Some("LOBBY")));
        assert!(!lobby_only.applies_on(Some("survival")));

        let with_world_global = Node {
            world: Some("world_nether".into()),
            ..Node::new("a.b")
        };
        assert!(!with_world_global.applies_on(None));
        assert!(!with_world_global.applies_on(Some("lobby")));

        let with_world_and_server = Node {
            server: Some("lobby".into()),
            world: Some("world".into()),
            ..Node::new("a.b")
        };
        assert!(!with_world_and_server.applies_on(Some("lobby")));
    }

    #[test]
    fn same_slot_matching() {
        let a = Node {
            key: "Sweep.Fly".into(),
            value: true,
            server: Some("Lobby".into()),
            world: None,
            expiry: None,
        };
        let b = Node {
            key: "sweep.fly".into(),
            value: false,
            server: Some("lobby".into()),
            world: None,
            expiry: Some(999),
        };
        assert!(a.same_slot(&b));

        let diff_key = Node {
            key: "sweep.jump".into(),
            ..b.clone()
        };
        assert!(!a.same_slot(&diff_key));

        let diff_server = Node {
            server: None,
            ..b.clone()
        };
        assert!(!a.same_slot(&diff_server));

        let diff_world = Node {
            world: Some("nether".into()),
            ..b
        };
        assert!(!a.same_slot(&diff_world));
    }
}

#[cfg(test)]
mod key_tests {
    use super::normalize_key;

    #[test]
    fn meta_keys_keep_case() {
        assert_eq!(normalize_key("Sweep.Admin"), "sweep.admin");
        assert_eq!(
            normalize_key("prefix.100.&c[Admin] "),
            "prefix.100.&c[Admin] "
        );
        assert_eq!(normalize_key("SUFFIX.5.&7Pro"), "SUFFIX.5.&7Pro");
    }
}
