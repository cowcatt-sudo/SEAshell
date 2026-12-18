use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tshell_core::teleport::{resolve_tsh_path, TshNode};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub tsh_path: String,
    pub teleport_proxy: String,
    pub teleport_connector: String,
    pub teleport_cluster: String,
    pub default_login: String,
    pub font_family: String,
    pub font_size: u16,
    pub scrollback_lines: u32,
    pub save_session_logs: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            tsh_path: resolve_tsh_path(None),
            teleport_proxy: String::new(),
            teleport_connector: String::new(),
            teleport_cluster: String::new(),
            default_login: "root".to_string(),
            font_family: "JetBrains Mono, Consolas, 'Courier New', monospace".to_string(),
            font_size: 13,
            scrollback_lines: 10_000,
            save_session_logs: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeGroup {
    pub id: String,
    pub name: String,
    pub sort_order: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostNodeDto {
    pub id: String,
    pub source: String, // "teleport" | "direct"
    pub uuid: String,
    pub hostname: String,
    pub addr: String,
    pub public_ip: String,
    pub ssh_port: u16,
    pub all_ips: Vec<String>,
    pub labels: BTreeMap<String, String>,
    pub group_id: Option<String>,
    pub starred: bool,
    pub last_login: Option<String>,
    pub is_new: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CmdCategory {
    pub id: String,
    pub name: String,
    pub sort_order: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CmdItem {
    pub id: String,
    pub category_id: String,
    pub name: String,
    pub content: String,
    pub auto_enter: bool,
    pub confirm: bool,
    pub sort_order: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CmdsBundle {
    pub categories: Vec<CmdCategory>,
    pub items: Vec<CmdItem>,
}

const MIGRATION_REMOVE_PRESET_CMDS_V1: &str = "migration_remove_preset_cmds_v1";

const LEGACY_PRESET_COMMAND_NAMES: &[&str] = &[
    "快车道ipv6",
    "批量",
    "root",
    "端口",
    "bbr",
    "bt",
    "233",
    "wegt",
    "换源",
    "DD",
    "gost",
    "ip检测",
    "swap",
    "禁邮箱",
    "修改ssh端口",
    "重启ssh",
    "系统守护gost",
    "查看gost守护",
    "重启gost守护",
    "停止gost守护",
    "禁用gost自启",
    "gost安装",
    "测速",
    "relay 脚本",
    "启动relay服务",
    "正版宝塔",
    "添加IP守护",
    "查看ip守护状态",
    "日志采集",
    "日志启动",
    "路由守护",
    "添加路由文件",
    "路由守护启动",
    "查询路由",
];

pub struct Database {
    conn: Connection,
}

impl Database {
    pub fn open_default() -> Result<Self> {
        // 产品正式名称为 SEAshell（内部 crate 与事件前缀保留 tshell）
        let base = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("seashell");
        std::fs::create_dir_all(&base).context("create %APPDATA%/seashell dir")?;
        let db_path = base.join("seashell.db");
        let conn = Connection::open(&db_path).context("open sqlite db")?;
        let mut db = Self { conn };
        db.init_schema()?;
        Ok(db)
    }

    fn init_schema(&mut self) -> Result<()> {
        self.conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS node_groups (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                sort_order INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS node_meta (
                node_id TEXT PRIMARY KEY,
                group_id TEXT,
                starred INTEGER NOT NULL DEFAULT 0,
                last_login TEXT,
                first_seen_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS node_cache (
                node_id TEXT PRIMARY KEY,
                uuid TEXT NOT NULL,
                hostname TEXT NOT NULL,
                addr TEXT NOT NULL,
                public_ip TEXT NOT NULL DEFAULT '',
                all_ips TEXT NOT NULL DEFAULT '[]',
                ssh_port INTEGER NOT NULL DEFAULT 22,
                labels_json TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS cmd_categories (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                sort_order INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS cmd_items (
                id TEXT PRIMARY KEY,
                category_id TEXT NOT NULL,
                name TEXT NOT NULL,
                content TEXT NOT NULL DEFAULT '',
                auto_enter INTEGER NOT NULL DEFAULT 1,
                confirm INTEGER NOT NULL DEFAULT 0,
                sort_order INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            "#,
        )?;
        // 兼容旧版数据库：安全追加 public_ip / all_ips / ssh_port 列
        for alter in [
            "ALTER TABLE node_cache ADD COLUMN public_ip TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE node_cache ADD COLUMN all_ips TEXT NOT NULL DEFAULT '[]'",
            "ALTER TABLE node_cache ADD COLUMN ssh_port INTEGER NOT NULL DEFAULT 22",
        ] {
            if let Err(e) = self.conn.execute(alter, []) {
                if !e.to_string().to_lowercase().contains("duplicate column") {
                    return Err(e.into());
                }
            }
        }
        self.ensure_default_category_and_migrate_presets()?;
        Ok(())
    }

    fn ensure_default_category_and_migrate_presets(&mut self) -> Result<()> {
        let cat_count: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM cmd_categories", [], |r| r.get(0))?;
        if cat_count == 0 {
            let default_cat_id = Uuid::new_v4().to_string();
            self.conn.execute(
                "INSERT INTO cmd_categories (id, name, sort_order) VALUES (?1, ?2, 0)",
                params![default_cat_id, "默认分类"],
            )?;
        }

        let already_migrated: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![MIGRATION_REMOVE_PRESET_CMDS_V1],
                |r| r.get(0),
            )
            .optional()?;

        if already_migrated.is_none() {
            let tx = self.conn.transaction()?;
            for name in LEGACY_PRESET_COMMAND_NAMES {
                tx.execute("DELETE FROM cmd_items WHERE name = ?1", params![name])?;
            }
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, '1')
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![MIGRATION_REMOVE_PRESET_CMDS_V1],
            )?;
            tx.commit()?;
        }
        Ok(())
    }

    pub fn get_settings(&self) -> Result<AppSettings> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'app_settings'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        match raw {
            Some(s) => Ok(serde_json::from_str(&s).unwrap_or_default()),
            None => Ok(AppSettings::default()),
        }
    }

    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        let json = serde_json::to_string(settings)?;
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES ('app_settings', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![json],
        )?;
        Ok(())
    }

    pub fn list_groups(&self) -> Result<Vec<NodeGroup>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, name, sort_order FROM node_groups ORDER BY sort_order ASC, name ASC")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(NodeGroup {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    sort_order: r.get(2)?,
                })
            })?
            .filter_map(Result::ok)
            .collect();
        Ok(rows)
    }

    pub fn create_group(&self, name: &str) -> Result<NodeGroup> {
        let id = Uuid::new_v4().to_string();
        let next_order: i64 = self
            .conn
            .query_row("SELECT COALESCE(MAX(sort_order), 0) + 1 FROM node_groups", [], |r| {
                r.get(0)
            })
            .unwrap_or(1);
        self.conn.execute(
            "INSERT INTO node_groups (id, name, sort_order) VALUES (?1, ?2, ?3)",
            params![id, name.trim(), next_order],
        )?;
        Ok(NodeGroup {
            id,
            name: name.trim().to_string(),
            sort_order: next_order,
        })
    }

    pub fn delete_group(&self, group_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE node_meta SET group_id = NULL WHERE group_id = ?1",
            params![group_id],
        )?;
        self.conn.execute("DELETE FROM node_groups WHERE id = ?1", params![group_id])?;
        Ok(())
    }

    pub fn toggle_star(&self, node_id: &str, starred: bool) -> Result<()> {
        let now = Utc::now().timestamp();
        self.conn.execute(
            "INSERT INTO node_meta (node_id, starred, first_seen_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(node_id) DO UPDATE SET starred = excluded.starred",
            params![node_id, if starred { 1 } else { 0 }, now],
        )?;
        Ok(())
    }

    pub fn set_node_group(&self, node_id: &str, group_id: Option<&str>) -> Result<()> {
        let now = Utc::now().timestamp();
        self.conn.execute(
            "INSERT INTO node_meta (node_id, group_id, first_seen_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(node_id) DO UPDATE SET group_id = excluded.group_id",
            params![node_id, group_id, now],
        )?;
        Ok(())
    }

    pub fn set_last_login(&self, node_id: &str, login: &str) -> Result<()> {
        let now = Utc::now().timestamp();
        self.conn.execute(
            "INSERT INTO node_meta (node_id, last_login, first_seen_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(node_id) DO UPDATE SET last_login = excluded.last_login",
            params![node_id, login, now],
        )?;
        Ok(())
    }

    /// Replaces the Teleport node cache and returns merged DTOs with `is_new` flags
    /// for nodes not previously recorded in `node_meta`.
    pub fn upsert_tsh_nodes(&mut self, cluster: &str, nodes: &[TshNode]) -> Result<(Vec<HostNodeDto>, usize)> {
        let now = Utc::now().timestamp();

        let existing_ids: HashSet<String> = {
            let mut stmt = self.conn.prepare("SELECT node_id FROM node_meta")?;
            let ids: HashSet<String> = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .filter_map(Result::ok)
                .collect();
            ids
        };
        let had_previous_cache = !existing_ids.is_empty();

        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM node_cache", [])?;
        let mut new_ids = HashSet::new();

        for n in nodes {
            let node_id = format!("tp:{}:{}", cluster, n.hostname);
            let labels_json = serde_json::to_string(&n.labels)?;
            let all_ips_json = serde_json::to_string(&n.all_ips)?;
            tx.execute(
                "INSERT INTO node_cache (node_id, uuid, hostname, addr, public_ip, all_ips, ssh_port, labels_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    node_id,
                    n.uuid,
                    n.hostname,
                    n.addr,
                    n.public_ip,
                    all_ips_json,
                    n.ssh_port as i64,
                    labels_json,
                    now
                ],
            )?;
            if !existing_ids.contains(&node_id) {
                tx.execute(
                    "INSERT INTO node_meta (node_id, starred, first_seen_at) VALUES (?1, 0, ?2)",
                    params![node_id, now],
                )?;
                if had_previous_cache {
                    new_ids.insert(node_id);
                }
            }
        }
        tx.commit()?;

        let mut dtos = self.list_cached_nodes()?;
        for d in &mut dtos {
            if new_ids.contains(&d.id) {
                d.is_new = true;
            }
        }
        Ok((dtos, new_ids.len()))
    }

    pub fn list_cached_nodes(&self) -> Result<Vec<HostNodeDto>> {
        let mut meta_map: HashMap<String, (Option<String>, bool, Option<String>)> = HashMap::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT node_id, group_id, starred, last_login FROM node_meta")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, i64>(2)? != 0,
                    r.get::<_, Option<String>>(3)?,
                ))
            })?;
            for row in rows.flatten() {
                meta_map.insert(row.0, (row.1, row.2, row.3));
            }
        }

        let mut stmt = self.conn.prepare(
            "SELECT node_id, uuid, hostname, addr, public_ip, all_ips, ssh_port, labels_json
             FROM node_cache ORDER BY hostname ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let id: String = r.get(0)?;
            let uuid: String = r.get(1)?;
            let hostname: String = r.get(2)?;
            let addr: String = r.get(3)?;
            let public_ip: String = r.get(4)?;
            let all_ips_json: String = r.get(5)?;
            let ssh_port: u16 = r.get::<_, i64>(6).unwrap_or(22).clamp(1, 65535) as u16;
            let labels_json: String = r.get(7)?;
            let all_ips: Vec<String> = serde_json::from_str(&all_ips_json).unwrap_or_default();
            let labels: BTreeMap<String, String> =
                serde_json::from_str(&labels_json).unwrap_or_default();
            let (group_id, starred, last_login) = meta_map
                .get(&id)
                .cloned()
                .unwrap_or((None, false, None));
            Ok(HostNodeDto {
                id,
                source: "teleport".to_string(),
                uuid,
                hostname,
                addr,
                public_ip,
                ssh_port,
                all_ips,
                labels,
                group_id,
                starred,
                last_login,
                is_new: false,
            })
        })?;

        Ok(rows.filter_map(Result::ok).collect())
    }

    // ============================================================
    // M3 快捷命令 CRUD / 排序 / 导入导出
    // ============================================================

    pub fn cmds_list(&self) -> Result<CmdsBundle> {
        let mut cat_stmt = self.conn.prepare(
            "SELECT id, name, sort_order FROM cmd_categories ORDER BY sort_order ASC, name ASC",
        )?;
        let categories: Vec<CmdCategory> = cat_stmt
            .query_map([], |r| {
                Ok(CmdCategory {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    sort_order: r.get(2)?,
                })
            })?
            .filter_map(Result::ok)
            .collect();

        let mut item_stmt = self.conn.prepare(
            "SELECT id, category_id, name, content, auto_enter, confirm, sort_order, created_at, updated_at
             FROM cmd_items ORDER BY sort_order ASC, created_at ASC",
        )?;
        let items: Vec<CmdItem> = item_stmt
            .query_map([], |r| {
                Ok(CmdItem {
                    id: r.get(0)?,
                    category_id: r.get(1)?,
                    name: r.get(2)?,
                    content: r.get(3)?,
                    auto_enter: r.get::<_, i64>(4)? != 0,
                    confirm: r.get::<_, i64>(5)? != 0,
                    sort_order: r.get(6)?,
                    created_at: r.get(7)?,
                    updated_at: r.get(8)?,
                })
            })?
            .filter_map(Result::ok)
            .collect();

        Ok(CmdsBundle { categories, items })
    }

    pub fn cmd_category_upsert(&self, id: Option<&str>, name: &str) -> Result<CmdCategory> {
        let trimmed = name.trim();
        if let Some(existing_id) = id.filter(|s| !s.is_empty()) {
            self.conn.execute(
                "UPDATE cmd_categories SET name = ?1 WHERE id = ?2",
                params![trimmed, existing_id],
            )?;
            let sort_order: i64 = self
                .conn
                .query_row(
                    "SELECT sort_order FROM cmd_categories WHERE id = ?1",
                    params![existing_id],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            return Ok(CmdCategory {
                id: existing_id.to_string(),
                name: trimmed.to_string(),
                sort_order,
            });
        }

        let new_id = Uuid::new_v4().to_string();
        let next_order: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM cmd_categories",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        self.conn.execute(
            "INSERT INTO cmd_categories (id, name, sort_order) VALUES (?1, ?2, ?3)",
            params![new_id, trimmed, next_order],
        )?;
        Ok(CmdCategory {
            id: new_id,
            name: trimmed.to_string(),
            sort_order: next_order,
        })
    }

    pub fn cmd_category_delete(&self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM cmd_items WHERE category_id = ?1", params![id])?;
        self.conn.execute("DELETE FROM cmd_categories WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn cmd_category_reorder(&mut self, ordered_ids: &[String]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for (idx, id) in ordered_ids.iter().enumerate() {
            tx.execute(
                "UPDATE cmd_categories SET sort_order = ?1 WHERE id = ?2",
                params![idx as i64, id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn cmd_item_upsert(
        &self,
        id: Option<&str>,
        category_id: &str,
        name: &str,
        content: &str,
        auto_enter: bool,
        confirm: bool,
    ) -> Result<CmdItem> {
        let now = Utc::now().timestamp();
        let trimmed = name.trim();
        if let Some(existing_id) = id.filter(|s| !s.is_empty()) {
            self.conn.execute(
                "UPDATE cmd_items
                 SET category_id = ?1, name = ?2, content = ?3, auto_enter = ?4, confirm = ?5, updated_at = ?6
                 WHERE id = ?7",
                params![
                    category_id,
                    trimmed,
                    content,
                    if auto_enter { 1 } else { 0 },
                    if confirm { 1 } else { 0 },
                    now,
                    existing_id
                ],
            )?;
            let (sort_order, created_at): (i64, i64) = self
                .conn
                .query_row(
                    "SELECT sort_order, created_at FROM cmd_items WHERE id = ?1",
                    params![existing_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap_or((0, now));
            return Ok(CmdItem {
                id: existing_id.to_string(),
                category_id: category_id.to_string(),
                name: trimmed.to_string(),
                content: content.to_string(),
                auto_enter,
                confirm,
                sort_order,
                created_at,
                updated_at: now,
            });
        }

        let new_id = Uuid::new_v4().to_string();
        let next_order: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM cmd_items WHERE category_id = ?1",
                params![category_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        self.conn.execute(
            "INSERT INTO cmd_items (id, category_id, name, content, auto_enter, confirm, sort_order, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            params![
                new_id,
                category_id,
                trimmed,
                content,
                if auto_enter { 1 } else { 0 },
                if confirm { 1 } else { 0 },
                next_order,
                now
            ],
        )?;
        Ok(CmdItem {
            id: new_id,
            category_id: category_id.to_string(),
            name: trimmed.to_string(),
            content: content.to_string(),
            auto_enter,
            confirm,
            sort_order: next_order,
            created_at: now,
            updated_at: now,
        })
    }

    pub fn cmd_item_delete(&self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM cmd_items WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn cmd_item_reorder(&mut self, category_id: &str, ordered_ids: &[String]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for (idx, id) in ordered_ids.iter().enumerate() {
            tx.execute(
                "UPDATE cmd_items SET sort_order = ?1 WHERE id = ?2 AND category_id = ?3",
                params![idx as i64, id, category_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn cmds_import(&mut self, bundle: CmdsBundle, replace: bool) -> Result<CmdsBundle> {
        let now = Utc::now().timestamp();
        let tx = self.conn.transaction()?;
        if replace {
            tx.execute("DELETE FROM cmd_items", [])?;
            tx.execute("DELETE FROM cmd_categories", [])?;
        }

        for cat in bundle.categories {
            let id = if cat.id.is_empty() {
                Uuid::new_v4().to_string()
            } else {
                cat.id
            };
            tx.execute(
                "INSERT INTO cmd_categories (id, name, sort_order) VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name, sort_order = excluded.sort_order",
                params![id, cat.name, cat.sort_order],
            )?;
        }

        for item in bundle.items {
            let id = if item.id.is_empty() {
                Uuid::new_v4().to_string()
            } else {
                item.id
            };
            let created = if item.created_at > 0 { item.created_at } else { now };
            let updated = if item.updated_at > 0 { item.updated_at } else { now };
            tx.execute(
                "INSERT INTO cmd_items (id, category_id, name, content, auto_enter, confirm, sort_order, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(id) DO UPDATE SET
                   category_id = excluded.category_id,
                   name = excluded.name,
                   content = excluded.content,
                   auto_enter = excluded.auto_enter,
                   confirm = excluded.confirm,
                   sort_order = excluded.sort_order,
                   updated_at = excluded.updated_at",
                params![
                    id,
                    item.category_id,
                    item.name,
                    item.content,
                    if item.auto_enter { 1 } else { 0 },
                    if item.confirm { 1 } else { 0 },
                    item.sort_order,
                    created,
                    updated
                ],
            )?;
        }
        tx.commit()?;
        self.cmds_list()
    }
}
