//! LuckPerms' SQL storage (SQLite and MySQL/MariaDB), read and written in place.
//!
//! Tables (with the configured prefix, default `luckperms_`), as LuckPerms 5 creates them:
//! - `players(uuid VARCHAR(36) PK, username VARCHAR(16), primary_group VARCHAR(36))`
//! - `user_permissions(id PK auto, uuid VARCHAR(36), permission VARCHAR(200), value BOOL,
//!    server VARCHAR(36), world VARCHAR(64), expiry BIGINT, contexts VARCHAR(200))`
//! - `groups(name VARCHAR(36) PK)`
//! - `group_permissions(id PK auto, name VARCHAR(36), permission VARCHAR(200), value BOOL,
//!    server VARCHAR(36), world VARCHAR(64), expiry BIGINT, contexts VARCHAR(200))`
//!
//! Conventions: UUIDs with dashes; usernames lowercase; `server`/`world` are "global"
//! when unset; `expiry` 0 means permanent; `contexts` is "{}" for nodes Sweep writes.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Once;

use anyhow::{Context, Result, bail};
use sqlx::any::AnyRow;
use sqlx::{AssertSqlSafe, Executor, Row};
use uuid::Uuid;

use super::{DEFAULT_GROUP, Group, Node, User};

static INSTALL_DRIVERS: Once = Once::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backend {
    Sqlite,
    MySql,
}

impl Backend {
    fn from_url(url: &str) -> Result<Self> {
        let scheme = url
            .split_once(':')
            .map(|(s, _)| s.to_ascii_lowercase())
            .unwrap_or_default();
        match scheme.as_str() {
            "sqlite" => Ok(Self::Sqlite),
            "mysql" | "mariadb" => Ok(Self::MySql),
            _ => bail!(
                "unsupported permissions storage URL scheme `{scheme}` (expected `sqlite:` or `mysql://`)"
            ),
        }
    }

    /// `sqlx::Any` cannot decode MySQL `TINYINT(1)` or SQLite declared `BOOL` columns
    /// directly, so we cast `value` to a 64-bit integer in SELECTs.
    fn cast_value_expr(self) -> &'static str {
        match self {
            Self::Sqlite => "CAST(value AS INTEGER) AS value",
            Self::MySql => "CAST(value AS SIGNED) AS value",
        }
    }
}

pub struct Storage {
    pool: sqlx::AnyPool,
    prefix: String,
    backend: Backend,
}

impl Storage {
    /// Connects to `url` (`sqlite:<absolute path>` or `mysql://...`), creates the four
    /// tables if they don't exist (same columns as LuckPerms, so LuckPerms can use the
    /// database too), and creates the `default` group row if missing.
    pub async fn connect(url: &str, prefix: &str) -> Result<Self> {
        validate_prefix(prefix)?;
        let backend = Backend::from_url(url)?;

        INSTALL_DRIVERS.call_once(sqlx::any::install_default_drivers);

        let connect_url = match backend {
            Backend::Sqlite => normalize_sqlite_url(url),
            Backend::MySql => Cow::Borrowed(url),
        };

        let pool = sqlx::AnyPool::connect(&connect_url)
            .await
            .with_context(|| format!("failed to connect permissions storage `{url}`"))?;

        let storage = Self {
            pool,
            prefix: prefix.to_string(),
            backend,
        };
        storage.init_schema().await?;
        Ok(storage)
    }

    pub async fn load_groups(&self) -> Result<HashMap<String, Group>> {
        let groups_sql = format!("SELECT name FROM `{}`", self.table("groups"));
        let group_rows = sqlx::query(AssertSqlSafe(groups_sql))
            .fetch_all(&self.pool)
            .await
            .context("failed to query permission groups")?;

        let mut groups = HashMap::with_capacity(group_rows.len());
        for row in group_rows {
            let name: String = row.try_get("name").context("failed to decode group name")?;
            let name = name.to_lowercase();
            groups.insert(
                name.clone(),
                Group {
                    name,
                    nodes: Vec::new(),
                },
            );
        }

        let perms_sql = format!(
            "SELECT name, permission, {}, server, world, expiry, contexts \
             FROM `{}` ORDER BY id ASC",
            self.backend.cast_value_expr(),
            self.table("group_permissions")
        );
        let perm_rows = sqlx::query(AssertSqlSafe(perms_sql))
            .fetch_all(&self.pool)
            .await
            .context("failed to query group permissions")?;

        for row in perm_rows {
            let name: String = row
                .try_get("name")
                .context("failed to decode group permission owner")?;
            let Some(node) = row_to_node(&row)? else {
                continue;
            };
            if let Some(group) = groups.get_mut(&name.to_lowercase()) {
                group.nodes.push(node);
            }
        }

        Ok(groups)
    }

    pub async fn load_user(&self, uuid: Uuid) -> Result<Option<User>> {
        let uuid_str = uuid.to_string();
        let player_sql = format!(
            "SELECT username, primary_group FROM `{}` WHERE uuid = ?",
            self.table("players")
        );
        let Some(player_row) = sqlx::query(AssertSqlSafe(player_sql))
            .bind(&uuid_str)
            .fetch_optional(&self.pool)
            .await
            .with_context(|| format!("failed to query player `{uuid_str}`"))?
        else {
            return Ok(None);
        };

        let username: String = player_row
            .try_get("username")
            .context("failed to decode player username")?;
        let primary_group: String = player_row
            .try_get("primary_group")
            .context("failed to decode player primary_group")?;

        let perms_sql = format!(
            "SELECT permission, {}, server, world, expiry, contexts \
             FROM `{}` WHERE uuid = ? ORDER BY id ASC",
            self.backend.cast_value_expr(),
            self.table("user_permissions")
        );
        let perm_rows = sqlx::query(AssertSqlSafe(perms_sql))
            .bind(&uuid_str)
            .fetch_all(&self.pool)
            .await
            .with_context(|| format!("failed to query permissions for `{uuid_str}`"))?;

        let mut nodes = Vec::with_capacity(perm_rows.len());
        for row in perm_rows {
            if let Some(node) = row_to_node(&row)? {
                nodes.push(node);
            }
        }

        Ok(Some(User {
            uuid,
            username: username.to_lowercase(),
            primary_group: primary_group.to_lowercase(),
            nodes,
        }))
    }

    /// The UUID stored for a username (case-insensitive).
    pub async fn find_uuid(&self, username: &str) -> Result<Option<Uuid>> {
        let sql = format!(
            "SELECT uuid FROM `{}` WHERE LOWER(username) = ? LIMIT 1",
            self.table("players")
        );
        let Some(row) = sqlx::query(AssertSqlSafe(sql))
            .bind(username.to_lowercase())
            .fetch_optional(&self.pool)
            .await
            .with_context(|| format!("failed to look up UUID for username `{username}`"))?
        else {
            return Ok(None);
        };

        let raw: String = row
            .try_get("uuid")
            .context("failed to decode player uuid")?;
        let uuid = Uuid::parse_str(&raw)
            .with_context(|| format!("invalid UUID `{raw}` stored for `{username}`"))?;
        Ok(Some(uuid))
    }

    /// Writes the players row and replaces all of the user's nodes, in one transaction.
    pub async fn save_user(&self, user: &User) -> Result<()> {
        let uuid_str = user.uuid.to_string();
        let mut tx = self
            .pool
            .begin()
            .await
            .context("failed to begin save_user transaction")?;

        let upsert_sql = match self.backend {
            Backend::Sqlite => format!(
                "INSERT INTO `{}` (uuid, username, primary_group) VALUES (?, ?, ?) \
                 ON CONFLICT(uuid) DO UPDATE SET \
                     username = excluded.username, \
                     primary_group = excluded.primary_group",
                self.table("players")
            ),
            Backend::MySql => format!(
                "INSERT INTO `{}` (uuid, username, primary_group) VALUES (?, ?, ?) \
                 ON DUPLICATE KEY UPDATE \
                     username = VALUES(username), \
                     primary_group = VALUES(primary_group)",
                self.table("players")
            ),
        };
        sqlx::query(AssertSqlSafe(upsert_sql))
            .bind(&uuid_str)
            .bind(user.username.to_lowercase())
            .bind(user.primary_group.to_lowercase())
            .execute(&mut *tx)
            .await
            .with_context(|| format!("failed to upsert player `{uuid_str}`"))?;

        // Preserve rows with non-empty contexts written by LuckPerms on backends.
        let delete_sql = format!(
            "DELETE FROM `{}` WHERE uuid = ? AND (contexts = '{{}}' OR contexts = '' OR contexts IS NULL)",
            self.table("user_permissions")
        );
        sqlx::query(AssertSqlSafe(delete_sql))
            .bind(&uuid_str)
            .execute(&mut *tx)
            .await
            .with_context(|| format!("failed to clear nodes for user `{uuid_str}`"))?;

        let insert_sql = format!(
            "INSERT INTO `{}` (uuid, permission, value, server, world, expiry, contexts) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            self.table("user_permissions")
        );
        insert_nodes(&mut tx, &insert_sql, &uuid_str, &user.nodes).await?;

        tx.commit()
            .await
            .context("failed to commit save_user transaction")?;
        Ok(())
    }

    /// Writes the groups row and replaces all of the group's nodes, in one transaction.
    pub async fn save_group(&self, group: &Group) -> Result<()> {
        let name = group.name.to_lowercase();
        let mut tx = self
            .pool
            .begin()
            .await
            .context("failed to begin save_group transaction")?;

        let insert_group_sql = self.insert_ignore_group_sql();
        sqlx::query(AssertSqlSafe(insert_group_sql))
            .bind(&name)
            .execute(&mut *tx)
            .await
            .with_context(|| format!("failed to ensure group `{name}` exists"))?;

        // Preserve rows with non-empty contexts written by LuckPerms on backends.
        let delete_sql = format!(
            "DELETE FROM `{}` WHERE name = ? AND (contexts = '{{}}' OR contexts = '' OR contexts IS NULL)",
            self.table("group_permissions")
        );
        sqlx::query(AssertSqlSafe(delete_sql))
            .bind(&name)
            .execute(&mut *tx)
            .await
            .with_context(|| format!("failed to clear nodes for group `{name}`"))?;

        let insert_sql = format!(
            "INSERT INTO `{}` (name, permission, value, server, world, expiry, contexts) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            self.table("group_permissions")
        );
        insert_nodes(&mut tx, &insert_sql, &name, &group.nodes).await?;

        tx.commit()
            .await
            .context("failed to commit save_group transaction")?;
        Ok(())
    }

    /// Deletes the group row and its nodes.
    pub async fn delete_group(&self, name: &str) -> Result<()> {
        let name = name.to_lowercase();
        let mut tx = self
            .pool
            .begin()
            .await
            .context("failed to begin delete_group transaction")?;

        let delete_perms_sql = format!(
            "DELETE FROM `{}` WHERE name = ?",
            self.table("group_permissions")
        );
        sqlx::query(AssertSqlSafe(delete_perms_sql))
            .bind(&name)
            .execute(&mut *tx)
            .await
            .with_context(|| format!("failed to delete nodes for group `{name}`"))?;

        let delete_group_sql = format!("DELETE FROM `{}` WHERE name = ?", self.table("groups"));
        sqlx::query(AssertSqlSafe(delete_group_sql))
            .bind(&name)
            .execute(&mut *tx)
            .await
            .with_context(|| format!("failed to delete group `{name}`"))?;

        tx.commit()
            .await
            .context("failed to commit delete_group transaction")?;
        Ok(())
    }

    fn table(&self, name: &str) -> String {
        format!("{}{name}", self.prefix)
    }

    fn insert_ignore_group_sql(&self) -> String {
        match self.backend {
            Backend::Sqlite => {
                format!(
                    "INSERT OR IGNORE INTO `{}` (name) VALUES (?)",
                    self.table("groups")
                )
            }
            Backend::MySql => {
                format!(
                    "INSERT IGNORE INTO `{}` (name) VALUES (?)",
                    self.table("groups")
                )
            }
        }
    }

    async fn init_schema(&self) -> Result<()> {
        let players = self.table("players");
        let user_perms = self.table("user_permissions");
        let groups = self.table("groups");
        let group_perms = self.table("group_permissions");

        let statements: Vec<String> = match self.backend {
            Backend::Sqlite => vec![
                format!(
                    "CREATE TABLE IF NOT EXISTS `{players}` (\
                        `uuid` VARCHAR(36) NOT NULL, \
                        `username` VARCHAR(16) NOT NULL, \
                        `primary_group` VARCHAR(36) NOT NULL, \
                        PRIMARY KEY (`uuid`)\
                    )"
                ),
                format!(
                    "CREATE TABLE IF NOT EXISTS `{user_perms}` (\
                        `id` INTEGER PRIMARY KEY AUTOINCREMENT, \
                        `uuid` VARCHAR(36) NOT NULL, \
                        `permission` VARCHAR(200) NOT NULL, \
                        `value` BOOL NOT NULL, \
                        `server` VARCHAR(36) NOT NULL, \
                        `world` VARCHAR(64) NOT NULL, \
                        `expiry` BIGINT NOT NULL, \
                        `contexts` VARCHAR(200) NOT NULL\
                    )"
                ),
                format!(
                    "CREATE INDEX IF NOT EXISTS `{user_perms}_uuid` ON `{user_perms}` (`uuid`)"
                ),
                format!(
                    "CREATE TABLE IF NOT EXISTS `{groups}` (\
                        `name` VARCHAR(36) NOT NULL, \
                        PRIMARY KEY (`name`)\
                    )"
                ),
                format!(
                    "CREATE TABLE IF NOT EXISTS `{group_perms}` (\
                        `id` INTEGER PRIMARY KEY AUTOINCREMENT, \
                        `name` VARCHAR(36) NOT NULL, \
                        `permission` VARCHAR(200) NOT NULL, \
                        `value` BOOL NOT NULL, \
                        `server` VARCHAR(36) NOT NULL, \
                        `world` VARCHAR(64) NOT NULL, \
                        `expiry` BIGINT NOT NULL, \
                        `contexts` VARCHAR(200) NOT NULL\
                    )"
                ),
                format!(
                    "CREATE INDEX IF NOT EXISTS `{group_perms}_name` ON `{group_perms}` (`name`)"
                ),
            ],
            Backend::MySql => vec![
                format!(
                    "CREATE TABLE IF NOT EXISTS `{players}` (\
                        `uuid` VARCHAR(36) NOT NULL, \
                        `username` VARCHAR(16) NOT NULL, \
                        `primary_group` VARCHAR(36) NOT NULL, \
                        PRIMARY KEY (`uuid`)\
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4"
                ),
                format!(
                    "CREATE TABLE IF NOT EXISTS `{user_perms}` (\
                        `id` INT AUTO_INCREMENT NOT NULL, \
                        `uuid` VARCHAR(36) NOT NULL, \
                        `permission` VARCHAR(200) NOT NULL, \
                        `value` BOOL NOT NULL, \
                        `server` VARCHAR(36) NOT NULL, \
                        `world` VARCHAR(64) NOT NULL, \
                        `expiry` BIGINT NOT NULL, \
                        `contexts` VARCHAR(200) NOT NULL, \
                        PRIMARY KEY (`id`), \
                        INDEX `{user_perms}_uuid` (`uuid`)\
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4"
                ),
                format!(
                    "CREATE TABLE IF NOT EXISTS `{groups}` (\
                        `name` VARCHAR(36) NOT NULL, \
                        PRIMARY KEY (`name`)\
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4"
                ),
                format!(
                    "CREATE TABLE IF NOT EXISTS `{group_perms}` (\
                        `id` INT AUTO_INCREMENT NOT NULL, \
                        `name` VARCHAR(36) NOT NULL, \
                        `permission` VARCHAR(200) NOT NULL, \
                        `value` BOOL NOT NULL, \
                        `server` VARCHAR(36) NOT NULL, \
                        `world` VARCHAR(64) NOT NULL, \
                        `expiry` BIGINT NOT NULL, \
                        `contexts` VARCHAR(200) NOT NULL, \
                        PRIMARY KEY (`id`), \
                        INDEX `{group_perms}_name` (`name`)\
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4"
                ),
            ],
        };

        for stmt in statements {
            self.pool
                .execute(AssertSqlSafe(stmt))
                .await
                .context("failed to initialize permissions schema")?;
        }

        let default_group_sql = self.insert_ignore_group_sql();
        sqlx::query(AssertSqlSafe(default_group_sql))
            .bind(DEFAULT_GROUP)
            .execute(&self.pool)
            .await
            .context("failed to ensure default group exists")?;

        Ok(())
    }
}

fn validate_prefix(prefix: &str) -> Result<()> {
    if !prefix
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        bail!("invalid table prefix `{prefix}`: must match [A-Za-z0-9_]*");
    }
    Ok(())
}

/// SQLite URLs without an explicit `mode=` default to `rw` in sqlx, which fails if
/// the file does not exist yet; add `mode=rwc` unless it's an in-memory database.
fn normalize_sqlite_url(url: &str) -> Cow<'_, str> {
    let (_, rest) = url.split_once(':').unwrap_or(("", url));
    let (db, params) = rest.split_once('?').unwrap_or((rest, ""));
    let is_memory = db.trim_start_matches('/') == ":memory:";
    let has_mode = params
        .split('&')
        .any(|kv| kv.split('=').next() == Some("mode"));
    if is_memory || has_mode {
        Cow::Borrowed(url)
    } else if rest.contains('?') {
        Cow::Owned(format!("{url}&mode=rwc"))
    } else {
        Cow::Owned(format!("{url}?mode=rwc"))
    }
}

async fn insert_nodes(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    insert_sql: &str,
    owner: &str,
    nodes: &[Node],
) -> Result<()> {
    for node in nodes {
        let value: i32 = i32::from(node.value);
        let server = node.server.as_deref().unwrap_or("global");
        let world = node.world.as_deref().unwrap_or("global");
        let expiry = node.expiry.unwrap_or(0);
        sqlx::query(AssertSqlSafe(insert_sql))
            .bind(owner)
            .bind(super::node::normalize_key(&node.key))
            .bind(value)
            .bind(server)
            .bind(world)
            .bind(expiry)
            .bind("{}")
            .execute(&mut **tx)
            .await
            .with_context(|| format!("failed to insert node `{}` for `{owner}`", node.key))?;
    }
    Ok(())
}

fn row_to_node(row: &AnyRow) -> Result<Option<Node>> {
    let contexts: Option<String> = row
        .try_get("contexts")
        .context("failed to decode permission contexts")?;
    if contexts
        .as_deref()
        .is_some_and(|c| !c.is_empty() && c != "{}")
    {
        return Ok(None);
    }

    let key: String = row
        .try_get("permission")
        .context("failed to decode permission key")?;
    let value: i64 = row
        .try_get("value")
        .context("failed to decode permission value")?;
    let server: Option<String> = row
        .try_get("server")
        .context("failed to decode permission server")?;
    let world: Option<String> = row
        .try_get("world")
        .context("failed to decode permission world")?;
    let expiry: i64 = row
        .try_get("expiry")
        .context("failed to decode permission expiry")?;

    Ok(Some(Node {
        key: super::node::normalize_key(&key),
        value: value != 0,
        server: parse_scope(server),
        world: parse_scope(world),
        expiry: if expiry <= 0 { None } else { Some(expiry) },
    }))
}

fn parse_scope(raw: Option<String>) -> Option<String> {
    raw.filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("global"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn temp_db_url(dir: &TempDir, name: &str) -> String {
        format!("sqlite:{}", dir.path().join(name).display())
    }

    #[tokio::test]
    async fn connect_creates_tables_and_default_group() {
        let dir = TempDir::new().unwrap();
        let url = temp_db_url(&dir, "perms.db");
        let storage = Storage::connect(&url, "luckperms_").await.unwrap();

        let groups = storage.load_groups().await.unwrap();
        assert!(groups.contains_key(DEFAULT_GROUP));
        assert!(groups[DEFAULT_GROUP].nodes.is_empty());

        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN \
             ('luckperms_players', 'luckperms_user_permissions', 'luckperms_groups', 'luckperms_group_permissions')",
        )
        .fetch_one(&storage.pool)
        .await
        .unwrap();
        assert_eq!(count, 4);
    }

    #[tokio::test]
    async fn save_and_load_user_round_trip() {
        let dir = TempDir::new().unwrap();
        let storage = Storage::connect(&temp_db_url(&dir, "user.db"), "lp_")
            .await
            .unwrap();

        let uuid = Uuid::new_v4();
        let user = User {
            uuid,
            username: "Notch".to_string(),
            primary_group: "admin".to_string(),
            nodes: vec![
                Node {
                    key: "Sweep.Admin".to_string(),
                    value: true,
                    server: None,
                    world: None,
                    expiry: None,
                },
                Node {
                    key: "sweep.ban".to_string(),
                    value: false,
                    server: Some("survival".to_string()),
                    world: Some("nether".to_string()),
                    expiry: Some(1_900_000_000),
                },
            ],
        };

        storage.save_user(&user).await.unwrap();

        let loaded = storage.load_user(uuid).await.unwrap().expect("user exists");
        assert_eq!(loaded.uuid, uuid);
        assert_eq!(loaded.username, "notch");
        assert_eq!(loaded.primary_group, "admin");
        assert_eq!(
            loaded.nodes,
            vec![
                Node {
                    key: "sweep.admin".to_string(),
                    value: true,
                    server: None,
                    world: None,
                    expiry: None,
                },
                Node {
                    key: "sweep.ban".to_string(),
                    value: false,
                    server: Some("survival".to_string()),
                    world: Some("nether".to_string()),
                    expiry: Some(1_900_000_000),
                },
            ]
        );

        assert!(storage.load_user(Uuid::new_v4()).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn find_uuid_is_case_insensitive() {
        let dir = TempDir::new().unwrap();
        let storage = Storage::connect(&temp_db_url(&dir, "find.db"), "lp_")
            .await
            .unwrap();

        let uuid = Uuid::new_v4();
        let user = User {
            uuid,
            username: "MixedCaseUser".to_string(),
            primary_group: DEFAULT_GROUP.to_string(),
            nodes: vec![],
        };
        storage.save_user(&user).await.unwrap();

        assert_eq!(
            storage.find_uuid("mixedcaseuser").await.unwrap(),
            Some(uuid)
        );
        assert_eq!(
            storage.find_uuid("MIXEDCASEUSER").await.unwrap(),
            Some(uuid)
        );
        assert_eq!(
            storage.find_uuid("MixedCaseUser").await.unwrap(),
            Some(uuid)
        );
        assert_eq!(storage.find_uuid("nobody").await.unwrap(), None);
    }

    #[tokio::test]
    async fn save_load_and_delete_group() {
        let dir = TempDir::new().unwrap();
        let storage = Storage::connect(&temp_db_url(&dir, "groups.db"), "lp_")
            .await
            .unwrap();

        let mod_group = Group {
            name: "mod".to_string(),
            nodes: vec![Node {
                key: "group.default".to_string(),
                value: true,
                server: None,
                world: None,
                expiry: None,
            }],
        };
        storage.save_group(&mod_group).await.unwrap();

        let groups = storage.load_groups().await.unwrap();
        assert!(groups.contains_key(DEFAULT_GROUP));
        assert_eq!(groups.get("mod"), Some(&mod_group));

        // Re-saving replaces the group's Sweep-managed nodes.
        let updated_group = Group {
            name: "mod".to_string(),
            nodes: vec![Node {
                key: "sweep.kick".to_string(),
                value: false,
                server: Some("lobby".to_string()),
                world: None,
                expiry: None,
            }],
        };
        storage.save_group(&updated_group).await.unwrap();
        let groups = storage.load_groups().await.unwrap();
        assert_eq!(groups.get("mod"), Some(&updated_group));

        storage.delete_group("mod").await.unwrap();
        let groups = storage.load_groups().await.unwrap();
        assert!(!groups.contains_key("mod"));
    }

    #[tokio::test]
    async fn non_empty_contexts_are_skipped_on_read_and_preserved_on_save() {
        let dir = TempDir::new().unwrap();
        let storage = Storage::connect(&temp_db_url(&dir, "ctx.db"), "lp_")
            .await
            .unwrap();

        let uuid = Uuid::new_v4();
        let user = User {
            uuid,
            username: "alex".to_string(),
            primary_group: DEFAULT_GROUP.to_string(),
            nodes: vec![Node {
                key: "sweep.play".to_string(),
                value: true,
                server: None,
                world: None,
                expiry: None,
            }],
        };
        storage.save_user(&user).await.unwrap();

        // Insert a LuckPerms node with custom contexts and mixed-case "GLOBAL" directly.
        sqlx::query(
            "INSERT INTO lp_user_permissions \
             (uuid, permission, value, server, world, expiry, contexts) \
             VALUES (?, 'backend.fly', 1, 'GLOBAL', 'GLOBAL', 0, '{\"gamemode\":\"creative\"}')",
        )
        .bind(uuid.to_string())
        .execute(&storage.pool)
        .await
        .unwrap();

        let group = Group {
            name: "vip".to_string(),
            nodes: vec![Node {
                key: "sweep.vip".to_string(),
                value: true,
                server: None,
                world: None,
                expiry: None,
            }],
        };
        storage.save_group(&group).await.unwrap();

        sqlx::query(
            "INSERT INTO lp_group_permissions \
             (name, permission, value, server, world, expiry, contexts) \
             VALUES ('vip', 'backend.nick', 1, 'global', 'global', 0, '{\"world\":\"spawn\"}')",
        )
        .execute(&storage.pool)
        .await
        .unwrap();

        // Reads skip non-"{}" context rows.
        let loaded_user = storage.load_user(uuid).await.unwrap().unwrap();
        assert_eq!(loaded_user.nodes.len(), 1);
        assert_eq!(loaded_user.nodes[0].key, "sweep.play");

        let loaded_groups = storage.load_groups().await.unwrap();
        assert_eq!(loaded_groups["vip"].nodes.len(), 1);
        assert_eq!(loaded_groups["vip"].nodes[0].key, "sweep.vip");

        // Saving updated Sweep nodes preserves the custom-context rows.
        storage
            .save_user(&User {
                uuid,
                username: "alex".to_string(),
                primary_group: DEFAULT_GROUP.to_string(),
                nodes: vec![],
            })
            .await
            .unwrap();
        storage
            .save_group(&Group {
                name: "vip".to_string(),
                nodes: vec![],
            })
            .await
            .unwrap();

        let user_ctx_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM lp_user_permissions WHERE uuid = ? AND contexts = '{\"gamemode\":\"creative\"}'",
        )
        .bind(uuid.to_string())
        .fetch_one(&storage.pool)
        .await
        .unwrap();
        assert_eq!(user_ctx_count, 1);

        let group_ctx_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM lp_group_permissions WHERE name = 'vip' AND contexts = '{\"world\":\"spawn\"}'",
        )
        .fetch_one(&storage.pool)
        .await
        .unwrap();
        assert_eq!(group_ctx_count, 1);
    }

    #[tokio::test]
    async fn connect_twice_on_same_file_preserves_data() {
        let dir = TempDir::new().unwrap();
        let url = temp_db_url(&dir, "reopen.db");

        let uuid = Uuid::new_v4();
        {
            let first = Storage::connect(&url, "luckperms_").await.unwrap();
            first
                .save_user(&User {
                    uuid,
                    username: "steve".to_string(),
                    primary_group: DEFAULT_GROUP.to_string(),
                    nodes: vec![Node {
                        key: "sweep.join".to_string(),
                        value: true,
                        server: None,
                        world: None,
                        expiry: None,
                    }],
                })
                .await
                .unwrap();
        }

        let second = Storage::connect(&url, "luckperms_").await.unwrap();
        let loaded = second.load_user(uuid).await.unwrap().unwrap();
        assert_eq!(loaded.username, "steve");
        assert_eq!(loaded.nodes.len(), 1);
    }

    #[tokio::test]
    async fn bad_prefix_is_rejected() {
        let dir = TempDir::new().unwrap();
        let url = temp_db_url(&dir, "bad.db");

        for bad in ["lp-test_", "lp; DROP TABLE", "lp.prefix", "lp prefix"] {
            assert!(
                Storage::connect(&url, bad).await.is_err(),
                "expected prefix `{bad}` to be rejected"
            );
        }
    }

    #[tokio::test]
    async fn reads_luckperms_conventions_and_empty_prefix() {
        let dir = TempDir::new().unwrap();
        let storage = Storage::connect(&temp_db_url(&dir, "lp.db"), "")
            .await
            .unwrap();

        let uuid = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO players (uuid, username, primary_group) VALUES (?, 'Steve', 'Default')",
        )
        .bind(uuid.to_string())
        .execute(&storage.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO user_permissions \
             (uuid, permission, value, server, world, expiry, contexts) \
             VALUES (?, 'Sweep.External', 1, 'GLOBAL', 'Global', 0, '{}')",
        )
        .bind(uuid.to_string())
        .execute(&storage.pool)
        .await
        .unwrap();

        let loaded = storage.load_user(uuid).await.unwrap().unwrap();
        assert_eq!(loaded.username, "steve");
        assert_eq!(loaded.primary_group, "default");
        assert_eq!(
            loaded.nodes,
            vec![Node {
                key: "sweep.external".to_string(),
                value: true,
                server: None,
                world: None,
                expiry: None,
            }]
        );
    }
}
