//! Permissions, compatible with LuckPerms.
//!
//! Sweep stores users, groups and permission nodes in LuckPerms' own SQL tables
//! (SQLite file or MySQL/MariaDB). Pointing Sweep and the LuckPerms plugins on the
//! backends at the same database gives the whole network one set of permissions.
//!
//! Layout:
//! - [`node`]: a permission node and when it applies.
//! - [`resolve`]: turning a user, their groups and inheritance into fast lookups.
//! - [`sql`]: reading and writing LuckPerms' tables.
//!
//! [`Permissions`] ties them together: it caches groups and online users so that
//! checks are synchronous and cheap, and writes every change straight to storage.

pub mod meta;
pub mod node;
pub mod resolve;
pub mod sql;

use std::collections::HashMap;
use std::path::Path;
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use uuid::Uuid;

pub use meta::Meta;
pub use node::Node;
pub use resolve::{CheckExplanation, MatchSource, MatchedNode, Resolved};

/// The group every user is in unless told otherwise (LuckPerms' name for it).
pub const DEFAULT_GROUP: &str = "default";

/// Result of a permission lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tristate {
    True,
    False,
    /// No node (exact or wildcard) decides it: the caller picks the default.
    Undefined,
}

impl Tristate {
    pub fn or(self, default: bool) -> bool {
        match self {
            Tristate::True => true,
            Tristate::False => false,
            Tristate::Undefined => default,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Group {
    /// Lowercase.
    pub name: String,
    pub nodes: Vec<Node>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    pub uuid: Uuid,
    /// Lowercase, as LuckPerms stores it.
    pub username: String,
    pub primary_group: String,
    pub nodes: Vec<Node>,
}

/// `[permissions]` in sweep.toml.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct PermissionsConfig {
    /// `sqlite:<file>` (relative to the config file) or `mysql://user:pass@host:port/db`.
    pub storage: String,
    /// LuckPerms' `table-prefix`.
    pub table_prefix: String,
    /// How often to re-read groups and online users, to pick up changes made by
    /// LuckPerms on the backends (or by another proxy).
    pub sync_interval_secs: u64,
}

impl Default for PermissionsConfig {
    fn default() -> Self {
        Self {
            storage: "sqlite:luckperms-sqlite.db".into(),
            table_prefix: "luckperms_".into(),
            sync_interval_secs: 30,
        }
    }
}

/// Proxy-wide permission state: storage plus a cache of all groups and online users.
pub struct Permissions {
    storage: sql::Storage,
    groups: RwLock<HashMap<String, Group>>,
    /// Online users only.
    users: RwLock<HashMap<Uuid, User>>,
}

impl Permissions {
    /// Connects to storage (creating LuckPerms' tables and the `default` group if
    /// missing) and loads all groups. `base_dir` resolves relative SQLite paths.
    pub async fn open(cfg: &PermissionsConfig, base_dir: &Path) -> Result<Self> {
        let url = resolve_storage_url(&cfg.storage, base_dir)?;
        let storage = sql::Storage::connect(&url, &cfg.table_prefix)
            .await
            .context("connecting permissions storage")?;
        let groups = storage
            .load_groups()
            .await
            .context("loading permission groups")?;

        Ok(Self {
            storage,
            groups: RwLock::new(groups),
            users: RwLock::new(HashMap::new()),
        })
    }

    /// Loads a joining user into the cache. A user not in storage yet is created
    /// like LuckPerms does: primary group `default` plus a `group.default` node.
    /// Also updates the stored username if it changed.
    pub async fn load_user(&self, uuid: Uuid, username: &str) -> Result<()> {
        let username = username.to_lowercase();
        let user = match self
            .storage
            .load_user(uuid)
            .await
            .with_context(|| format!("loading user {uuid}"))?
        {
            Some(mut existing) => {
                if existing.username != username {
                    existing.username = username;
                    self.storage
                        .save_user(&existing)
                        .await
                        .with_context(|| format!("updating username for {uuid}"))?;
                }
                existing
            }
            None => {
                let fresh = User {
                    uuid,
                    username,
                    primary_group: DEFAULT_GROUP.to_string(),
                    nodes: vec![Node::inherit(DEFAULT_GROUP)],
                };
                self.storage
                    .save_user(&fresh)
                    .await
                    .with_context(|| format!("creating default user {uuid}"))?;
                fresh
            }
        };

        self.users
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(uuid, user);
        Ok(())
    }

    /// Drops a user who left from the cache.
    pub fn unload_user(&self, uuid: Uuid) {
        self.users
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&uuid);
    }

    /// Re-reads all groups and every cached user from storage.
    pub async fn refresh(&self) -> Result<()> {
        let groups = self
            .storage
            .load_groups()
            .await
            .context("refreshing permission groups")?;
        let uuids: Vec<Uuid> = self
            .users
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .copied()
            .collect();

        let mut reloaded = Vec::with_capacity(uuids.len());
        for uuid in uuids {
            let user = self
                .storage
                .load_user(uuid)
                .await
                .with_context(|| format!("refreshing user {uuid}"))?;
            reloaded.push((uuid, user));
        }

        *self.groups.write().unwrap_or_else(|e| e.into_inner()) = groups;

        let mut users = self.users.write().unwrap_or_else(|e| e.into_inner());
        for (uuid, maybe_user) in reloaded {
            match maybe_user {
                Some(user) if users.contains_key(&uuid) => {
                    users.insert(uuid, user);
                }
                None => {
                    users.remove(&uuid);
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Looks `permission` up for an online user on `server` (None: proxy-wide only).
    /// Users not in the cache are Undefined. Synchronous and cheap: safe to call on
    /// every command.
    pub fn check(&self, uuid: Uuid, permission: &str, server: Option<&str>) -> Tristate {
        let user = {
            let users = self.users.read().unwrap_or_else(|e| e.into_inner());
            let Some(user) = users.get(&uuid) else {
                return Tristate::Undefined;
            };
            user.clone()
        };
        let groups = self.groups.read().unwrap_or_else(|e| e.into_inner());
        Resolved::build(&user, &groups, server, now_unix()).check(permission)
    }

    /// Evaluates `permission` for `user` (online or offline) on `server` at `now`
    /// (unix seconds), returning the effective result and the matching node.
    pub fn explain_user_at(
        &self,
        user: &User,
        permission: &str,
        server: Option<&str>,
        now: i64,
    ) -> CheckExplanation {
        let groups = self.groups.read().unwrap_or_else(|e| e.into_inner());
        resolve::explain(user, &groups, permission, server, now)
    }

    /// Prefix/suffix/primary group/weight of an online (cached) user on `server`
    /// (see [`meta::resolve`]). None if the user isn't cached. Cheap enough to call for
    /// every player once a second.
    pub fn meta(&self, uuid: Uuid, server: Option<&str>) -> Option<Meta> {
        let user = {
            let users = self.users.read().unwrap_or_else(|e| e.into_inner());
            users.get(&uuid).cloned()?
        };
        let groups = self.groups.read().unwrap_or_else(|e| e.into_inner());
        Some(meta::resolve(&user, &groups, server, now_unix()))
    }

    /// All groups, sorted by name.
    pub fn groups(&self) -> Vec<Group> {
        let groups = self.groups.read().unwrap_or_else(|e| e.into_inner());
        let mut list: Vec<Group> = groups.values().cloned().collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    pub fn group(&self, name: &str) -> Option<Group> {
        let lower = name.to_lowercase();
        self.groups
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&lower)
            .cloned()
    }

    /// An online or stored user by name (case-insensitive) or UUID string.
    pub async fn find_user(&self, name_or_uuid: &str) -> Result<Option<User>> {
        if let Ok(uuid) = Uuid::parse_str(name_or_uuid) {
            if let Some(user) = self
                .users
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(&uuid)
                .cloned()
            {
                return Ok(Some(user));
            }
            return self
                .storage
                .load_user(uuid)
                .await
                .with_context(|| format!("loading user {uuid}"));
        }

        let lower = name_or_uuid.to_lowercase();
        if let Some(user) = self
            .users
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .find(|u| u.username.eq_ignore_ascii_case(&lower))
            .cloned()
        {
            return Ok(Some(user));
        }

        let Some(uuid) = self
            .storage
            .find_uuid(&lower)
            .await
            .with_context(|| format!("finding uuid for `{lower}`"))?
        else {
            return Ok(None);
        };

        self.storage
            .load_user(uuid)
            .await
            .with_context(|| format!("loading user {uuid}"))
    }

    /// Adds `node` to a user, replacing a node with the same key, server and world.
    pub async fn set_user_node(&self, uuid: Uuid, mut node: Node) -> Result<()> {
        node.key = normalize_node_key(&node.key);
        let mut user = self.load_cached_or_stored_user(uuid).await?;
        user.nodes.retain(|existing| !existing.same_slot(&node));
        user.nodes.push(node);

        self.storage
            .save_user(&user)
            .await
            .with_context(|| format!("saving user {uuid}"))?;
        if let Some(cached) = self
            .users
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&uuid)
        {
            *cached = user;
        }
        Ok(())
    }

    /// Removes the user's node with this key on this server (None: the global one).
    /// Returns false if there was none.
    pub async fn unset_user_node(
        &self,
        uuid: Uuid,
        key: &str,
        server: Option<&str>,
    ) -> Result<bool> {
        let mut user = self.load_cached_or_stored_user(uuid).await?;
        if !remove_node(&mut user.nodes, key, server) {
            return Ok(false);
        }

        self.storage
            .save_user(&user)
            .await
            .with_context(|| format!("saving user {uuid}"))?;
        if let Some(cached) = self
            .users
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&uuid)
        {
            *cached = user;
        }
        Ok(true)
    }

    /// Sets the user's primary group and makes sure they have its `group.<name>` node.
    /// Fails if the group does not exist.
    pub async fn set_primary_group(&self, uuid: Uuid, group: &str) -> Result<()> {
        let group = group.to_lowercase();
        if !self
            .groups
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&group)
        {
            bail!("group `{group}` does not exist");
        }

        let mut user = self.load_cached_or_stored_user(uuid).await?;
        user.primary_group = group.clone();

        let inherit = Node::inherit(&group);
        let has_inherit = user.nodes.iter().any(|n| n.same_slot(&inherit) && n.value);
        if !has_inherit {
            user.nodes.retain(|n| !n.same_slot(&inherit));
            user.nodes.push(inherit);
        }

        self.storage
            .save_user(&user)
            .await
            .with_context(|| format!("saving primary group for {uuid}"))?;
        if let Some(cached) = self
            .users
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&uuid)
        {
            *cached = user;
        }
        Ok(())
    }

    /// Creates an empty group. Fails if it exists or the name is invalid
    /// (LuckPerms allows `[a-z0-9_-]`, at most 36 characters).
    pub async fn create_group(&self, name: &str) -> Result<()> {
        let name = name.to_lowercase();
        validate_group_name(&name)?;

        if self
            .groups
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&name)
        {
            bail!("group `{name}` already exists");
        }

        let group = Group {
            name: name.clone(),
            nodes: Vec::new(),
        };
        self.storage
            .save_group(&group)
            .await
            .with_context(|| format!("creating group `{name}`"))?;
        self.groups
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name, group);
        Ok(())
    }

    /// Deletes a group (not `default`). Fails if it does not exist.
    pub async fn delete_group(&self, name: &str) -> Result<()> {
        let name = name.to_lowercase();
        if name == DEFAULT_GROUP {
            bail!("cannot delete the `{DEFAULT_GROUP}` group");
        }
        if !self
            .groups
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&name)
        {
            bail!("group `{name}` does not exist");
        }

        self.storage
            .delete_group(&name)
            .await
            .with_context(|| format!("deleting group `{name}`"))?;
        self.groups
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&name);
        Ok(())
    }

    /// Adds `node` to a group, replacing one with the same key, server and world.
    pub async fn set_group_node(&self, group: &str, mut node: Node) -> Result<()> {
        let group_name = group.to_lowercase();
        node.key = normalize_node_key(&node.key);

        let mut grp = self
            .group(&group_name)
            .with_context(|| format!("group `{group_name}` does not exist"))?;
        grp.nodes.retain(|existing| !existing.same_slot(&node));
        grp.nodes.push(node);

        self.storage
            .save_group(&grp)
            .await
            .with_context(|| format!("saving group `{group_name}`"))?;
        self.groups
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(group_name, grp);
        Ok(())
    }

    /// Removes a group's node. Returns false if there was none.
    pub async fn unset_group_node(
        &self,
        group: &str,
        key: &str,
        server: Option<&str>,
    ) -> Result<bool> {
        let group_name = group.to_lowercase();
        let mut grp = self
            .group(&group_name)
            .with_context(|| format!("group `{group_name}` does not exist"))?;
        if !remove_node(&mut grp.nodes, key, server) {
            return Ok(false);
        }

        self.storage
            .save_group(&grp)
            .await
            .with_context(|| format!("saving group `{group_name}`"))?;
        self.groups
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(group_name, grp);
        Ok(true)
    }

    async fn load_cached_or_stored_user(&self, uuid: Uuid) -> Result<User> {
        if let Some(user) = self
            .users
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&uuid)
            .cloned()
        {
            return Ok(user);
        }
        self.storage
            .load_user(uuid)
            .await
            .with_context(|| format!("loading user {uuid}"))?
            .with_context(|| format!("user {uuid} does not exist"))
    }
}

fn normalize_node_key(key: &str) -> String {
    if let Some((head, rest)) = key.split_once('.')
        && (head.eq_ignore_ascii_case("prefix") || head.eq_ignore_ascii_case("suffix"))
    {
        return format!("{}.{rest}", head.to_ascii_lowercase());
    }
    key.to_lowercase()
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn validate_group_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 36 {
        bail!("invalid group name `{name}`: must be 1-36 characters");
    }
    if !name
        .bytes()
        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
    {
        bail!("invalid group name `{name}`: only [a-z0-9_-] allowed");
    }
    Ok(())
}

fn remove_node(nodes: &mut Vec<Node>, key: &str, server: Option<&str>) -> bool {
    let before = nodes.len();
    nodes.retain(|n| {
        !(n.world.is_none()
            && n.key.eq_ignore_ascii_case(key)
            && match (&n.server, server) {
                (None, None) => true,
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                _ => false,
            })
    });
    nodes.len() != before
}

fn resolve_storage_url(storage: &str, base_dir: &Path) -> Result<String> {
    let Some(rest) = storage.strip_prefix("sqlite:") else {
        return Ok(storage.to_string());
    };
    if rest == ":memory:" || rest.starts_with(":memory:?") {
        return Ok(storage.to_string());
    }
    let (raw_path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };
    let path_str = raw_path.strip_prefix("//").unwrap_or(raw_path);
    let path = Path::new(path_str);
    let joined = if path.is_relative() {
        base_dir.join(path)
    } else {
        path.to_path_buf()
    };
    let abs = std::path::absolute(&joined)
        .with_context(|| format!("resolving sqlite path {}", joined.display()))?;
    let mut url = format!("sqlite:{}", abs.display());
    match query {
        Some(q) if q.split('&').any(|kv| kv.starts_with("mode=")) => {
            url.push('?');
            url.push_str(q);
        }
        Some(q) if !q.is_empty() => {
            url.push('?');
            url.push_str(q);
            url.push_str("&mode=rwc");
        }
        _ => {
            url.push_str("?mode=rwc");
        }
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_storage_url_handles_sqlite_and_mysql() {
        let base = Path::new("/tmp/sweep-test");
        assert_eq!(
            resolve_storage_url("sqlite:lp.db", base).unwrap(),
            "sqlite:/tmp/sweep-test/lp.db?mode=rwc"
        );
        assert_eq!(
            resolve_storage_url("sqlite:/var/data/lp.db", base).unwrap(),
            "sqlite:/var/data/lp.db?mode=rwc"
        );
        assert_eq!(
            resolve_storage_url("sqlite:lp.db?cache=shared", base).unwrap(),
            "sqlite:/tmp/sweep-test/lp.db?cache=shared&mode=rwc"
        );
        assert_eq!(
            resolve_storage_url("mysql://user:pass@localhost:3306/lp", base).unwrap(),
            "mysql://user:pass@localhost:3306/lp"
        );
    }

    #[test]
    fn group_name_validation() {
        assert!(validate_group_name("default").is_ok());
        assert!(validate_group_name("vip_1-plus").is_ok());
        assert!(validate_group_name(&"a".repeat(36)).is_ok());
        assert!(validate_group_name("").is_err());
        assert!(validate_group_name(&"a".repeat(37)).is_err());
        assert!(validate_group_name("bad.name").is_err());
        assert!(validate_group_name("bad name").is_err());
    }

    #[tokio::test]
    async fn end_to_end_sqlite_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = PermissionsConfig {
            storage: "sqlite:perms.sqlite".into(),
            ..Default::default()
        };

        let perms = Permissions::open(&cfg, dir.path()).await.unwrap();
        assert!(dir.path().join("perms.sqlite").exists());
        assert!(perms.group(DEFAULT_GROUP).is_some());

        // load_user creates default membership and lowercases username.
        let uuid = Uuid::new_v4();
        perms.load_user(uuid, "Alice").await.unwrap();
        let found = perms.find_user("alice").await.unwrap().unwrap();
        assert_eq!(found.username, "alice");
        assert_eq!(found.primary_group, DEFAULT_GROUP);
        assert!(found.nodes.contains(&Node::inherit(DEFAULT_GROUP)));

        // Group creation, node setting, parent inheritance, check results.
        assert!(perms.create_group("bad.name").await.is_err());
        assert!(perms.delete_group(DEFAULT_GROUP).await.is_err());

        perms.create_group("Staff").await.unwrap();
        perms.create_group("Admin").await.unwrap();
        perms
            .set_group_node("staff", Node::new("sweep.kick"))
            .await
            .unwrap();
        perms
            .set_group_node("admin", Node::inherit("staff"))
            .await
            .unwrap();
        perms
            .set_group_node("admin", Node::new("sweep.ban"))
            .await
            .unwrap();

        assert_eq!(perms.check(uuid, "sweep.kick", None), Tristate::Undefined);
        perms.set_primary_group(uuid, "Admin").await.unwrap();
        assert_eq!(perms.check(uuid, "sweep.kick", None), Tristate::True);
        assert_eq!(perms.check(uuid, "sweep.ban", None), Tristate::True);

        // User node overrides group node; unset restores group value.
        perms
            .set_user_node(
                uuid,
                Node {
                    value: false,
                    server: Some("lobby".into()),
                    ..Node::new("sweep.ban")
                },
            )
            .await
            .unwrap();
        assert_eq!(
            perms.check(uuid, "sweep.ban", Some("lobby")),
            Tristate::False
        );
        assert_eq!(
            perms.check(uuid, "sweep.ban", Some("survival")),
            Tristate::True
        );
        assert!(
            perms
                .unset_user_node(uuid, "sweep.ban", Some("lobby"))
                .await
                .unwrap()
        );
        assert!(
            !perms
                .unset_user_node(uuid, "sweep.ban", Some("lobby"))
                .await
                .unwrap()
        );
        assert_eq!(
            perms.check(uuid, "sweep.ban", Some("lobby")),
            Tristate::True
        );

        // Refresh picks up changes from a second Permissions instance pointing at the same DB.
        let other = Permissions::open(&cfg, dir.path()).await.unwrap();
        other
            .set_group_node("staff", Node::new("sweep.mute"))
            .await
            .unwrap();
        assert_eq!(perms.check(uuid, "sweep.mute", None), Tristate::Undefined);
        perms.refresh().await.unwrap();
        assert_eq!(perms.check(uuid, "sweep.mute", None), Tristate::True);

        // Unset group node and delete group.
        assert!(
            perms
                .unset_group_node("staff", "sweep.mute", None)
                .await
                .unwrap()
        );
        assert!(
            !perms
                .unset_group_node("staff", "sweep.mute", None)
                .await
                .unwrap()
        );
        perms.delete_group("staff").await.unwrap();
        assert!(perms.group("staff").is_none());
        assert_eq!(perms.check(uuid, "sweep.kick", None), Tristate::Undefined);

        perms.unload_user(uuid);
        assert_eq!(perms.check(uuid, "sweep.ban", None), Tristate::Undefined);
        assert_eq!(perms.meta(uuid, None), None);
    }

    #[tokio::test]
    async fn permissions_meta_resolves_cached_user() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = PermissionsConfig {
            storage: "sqlite:meta.sqlite".into(),
            ..Default::default()
        };
        let perms = Permissions::open(&cfg, dir.path()).await.unwrap();
        let uuid = Uuid::new_v4();
        assert_eq!(perms.meta(uuid, None), None);

        perms.load_user(uuid, "Bob").await.unwrap();
        perms.create_group("admin").await.unwrap();
        perms
            .set_group_node("admin", Node::new("weight.100"))
            .await
            .unwrap();
        perms
            .set_group_node(
                "admin",
                Node {
                    key: meta::chat_meta_key("prefix", 100, "&c[Admin.] "),
                    value: true,
                    server: None,
                    world: None,
                    expiry: None,
                },
            )
            .await
            .unwrap();
        perms.set_primary_group(uuid, "admin").await.unwrap();

        let m = perms.meta(uuid, Some("lobby")).unwrap();
        assert_eq!(m.group, "admin");
        assert_eq!(m.prefix.as_deref(), Some("&c[Admin.] "));
        assert_eq!(m.suffix, None);
        assert_eq!(m.weight, 100);
    }
}
