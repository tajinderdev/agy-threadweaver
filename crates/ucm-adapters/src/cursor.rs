use crate::{AgentStorageAdapter, DiscoveredSession, ParsedSession};
use anyhow::{Context, Result};
use async_trait::async_trait;
use rusqlite::params;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use ucm_uir::{ContentBlock, HealthStatus, NodeRole, UirNode, UirSession, UirTelemetry};

pub const ALLOWED_ITEM_KEYS: &[&str] = &[
    "composer.composerHeaders",
    "composer.composerData",
    "inline-chat-history",
    "workbench.panel.aichat.chatdata",
];

pub struct CursorAdapter;

impl CursorAdapter {
    pub fn new() -> Self {
        Self
    }

    fn is_cursor_db(path: &Path) -> bool {
        if !path.is_file() {
            return false;
        }
        let filename = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        filename == "state.vscdb" || filename == "store.db" || filename.ends_with(".vscdb")
    }

    fn find_cursor_dbs_in_dir(dir: &Path, max_depth: usize) -> Vec<PathBuf> {
        let mut dbs = Vec::new();
        if max_depth == 0 || !dir.exists() || !dir.is_dir() {
            return dbs;
        }

        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() && Self::is_cursor_db(&p) {
                    dbs.push(p);
                } else if p.is_dir() && max_depth > 1 {
                    let mut sub = Self::find_cursor_dbs_in_dir(&p, max_depth - 1);
                    dbs.append(&mut sub);
                }
            }
        }
        dbs
    }

    fn read_filtered_key(conn: &rusqlite::Connection, key: &str) -> Result<Option<String>> {
        // Enforce Security Invariant: Only allow explicit keys from ALLOWED_ITEM_KEYS or composerData:*
        let is_allowed = ALLOWED_ITEM_KEYS.contains(&key) || key.starts_with("composerData:");
        if !is_allowed {
            anyhow::bail!("Security invariant violation: key '{}' is not in ALLOWED_ITEM_KEYS", key);
        }

        let mut stmt = conn.prepare("SELECT value FROM ItemTable WHERE key = ?1 LIMIT 1;")?;
        let mut rows = stmt.query(params![key])?;
        if let Some(row) = rows.next()? {
            let val_blob: rusqlite::types::Value = row.get(0)?;
            match val_blob {
                rusqlite::types::Value::Text(s) => Ok(Some(s)),
                rusqlite::types::Value::Blob(b) => {
                    let s = String::from_utf8(b).unwrap_or_default();
                    Ok(Some(s))
                }
                _ => Ok(None),
            }
        } else {
            Ok(None)
        }
    }
}

impl Default for CursorAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Deserialize)]
struct ComposerHeaderItem {
    #[serde(rename = "composerId", default)]
    composer_id: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, rename = "createdAt")]
    created_at: Option<i64>,
    #[serde(default, rename = "lastUpdatedAt")]
    last_updated_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct ComposerHeadersContainer {
    #[serde(default)]
    all_composers: Option<Vec<ComposerHeaderItem>>,
    #[serde(default)]
    composers: Option<Vec<ComposerHeaderItem>>,
}

#[derive(Debug, Deserialize)]
struct ComposerMessageItem {
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    content: Option<serde_json::Value>,
    #[serde(default)]
    timestamp: Option<i64>,
    #[serde(default, rename = "codeBlocks")]
    code_blocks: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Deserialize)]
struct ComposerDataContainer {
    #[serde(default)]
    all_composers: Option<Vec<ComposerDetailItem>>,
    #[serde(default)]
    conversation: Option<Vec<ComposerMessageItem>>,
}

#[derive(Debug, Deserialize)]
struct ComposerDetailItem {
    #[serde(rename = "composerId", default)]
    composer_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    conversation: Option<Vec<ComposerMessageItem>>,
}

#[async_trait]
impl AgentStorageAdapter for CursorAdapter {
    fn adapter_id(&self) -> &'static str {
        "cursor-adapter-v1"
    }

    fn discover_sessions(&self, base_dirs: &[&Path]) -> Result<Vec<DiscoveredSession>> {
        let mut discovered = Vec::new();

        for base_dir in base_dirs {
            let db_paths = if base_dir.is_file() && Self::is_cursor_db(base_dir) {
                vec![base_dir.to_path_buf()]
            } else {
                Self::find_cursor_dbs_in_dir(base_dir, 4)
            };

            for db_path in db_paths {
                let conn = match self.open_readonly_db(&db_path) {
                    Ok(c) => c,
                    Err(_) => continue,
                };

                // Query composer headers using secure token-filtered query
                let headers_json = match Self::read_filtered_key(&conn, "composer.composerHeaders") {
                    Ok(Some(j)) => j,
                    _ => continue,
                };

                let last_mod = std::fs::metadata(&db_path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);

                // Parse headers list
                let headers_list: Vec<ComposerHeaderItem> = if let Ok(container) =
                    serde_json::from_str::<ComposerHeadersContainer>(&headers_json)
                {
                    container.all_composers.or(container.composers).unwrap_or_default()
                } else if let Ok(items) = serde_json::from_str::<Vec<ComposerHeaderItem>>(&headers_json) {
                    items
                } else {
                    Vec::new()
                };

                for h in headers_list {
                    let native_id = h.composer_id.or(h.id).unwrap_or_default();
                    if !native_id.is_empty() {
                        let sess_mod = h.last_updated_at.map(|t| (t / 1000) as u64).unwrap_or(last_mod);
                        discovered.push(DiscoveredSession {
                            native_id,
                            agent: "cursor".to_string(),
                            path: db_path.clone(),
                            last_modified: sess_mod,
                        });
                    }
                }
            }
        }

        discovered.sort_by(|a, b| b.last_modified.cmp(&a.last_modified));
        Ok(discovered)
    }

    async fn parse_session(&self, path: &Path) -> Result<ParsedSession> {
        let db_path = if path.is_file() {
            path.to_path_buf()
        } else {
            Self::find_cursor_dbs_in_dir(path, 3)
                .into_iter()
                .next()
                .with_context(|| format!("No Cursor database found in {:?}", path))?
        };

        let conn = self.open_readonly_db(&db_path)
            .with_context(|| format!("Failed to open Cursor database at {:?}", db_path))?;

        // 1. Read composer headers to get session title & timestamps
        let headers_json = Self::read_filtered_key(&conn, "composer.composerHeaders")?
            .unwrap_or_default();

        let mut title: Option<String> = None;
        let mut session_native_id: Option<String> = None;
        let mut created_at: i64 = chrono::Utc::now().timestamp_millis();
        let mut updated_at: i64 = created_at;

        if let Ok(container) = serde_json::from_str::<ComposerHeadersContainer>(&headers_json) {
            let list = container.all_composers.or(container.composers).unwrap_or_default();
            if let Some(first) = list.into_iter().next() {
                session_native_id = first.composer_id.or(first.id);
                title = first.name;
                if let Some(ca) = first.created_at {
                    created_at = ca;
                }
                if let Some(ua) = first.last_updated_at {
                    updated_at = ua;
                }
            }
        }

        let native_id = session_native_id.unwrap_or_else(|| {
            db_path
                .parent()
                .and_then(|p| p.file_name())
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "cursor_session".to_string())
        });

        // 2. Read composer conversation data
        let mut messages: Vec<ComposerMessageItem> = Vec::new();

        if let Ok(Some(data_json)) = Self::read_filtered_key(&conn, "composer.composerData") {
            if let Ok(container) = serde_json::from_str::<ComposerDataContainer>(&data_json) {
                if let Some(conv) = container.conversation {
                    messages = conv;
                } else if let Some(composers) = container.all_composers {
                    for c in composers {
                        if c.composer_id.as_deref() == Some(&native_id) {
                            if let Some(conv) = c.conversation {
                                messages = conv;
                                if title.is_none() && c.name.is_some() {
                                    title = c.name;
                                }
                                break;
                            }
                        }
                    }
                }
            }
        }

        let session_id = format!("uir_sess_cursor_{}", native_id);
        let mut session = UirSession::new(
            &session_id,
            &native_id,
            "cursor",
            self.adapter_id(),
            db_path.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        );
        session.title = title.or_else(|| Some(format!("Cursor Session {}", native_id)));
        session.created_at = created_at;
        session.updated_at = updated_at;

        let mut nodes = Vec::new();
        let mut prev_node_id: Option<String> = None;
        let mut total_tokens: i64 = 0;

        for (idx, msg) in messages.into_iter().enumerate() {
            let role = match msg.role.as_deref() {
                Some("user") => NodeRole::User,
                Some("assistant") => NodeRole::Assistant,
                _ => NodeRole::Assistant,
            };

            let mut blocks = Vec::new();
            if let Some(text) = msg.text {
                if !text.is_empty() {
                    total_tokens += (text.len() as i64) / 4 + 1;
                    blocks.push(ContentBlock::text(text));
                }
            } else if let Some(content_val) = msg.content {
                if let Some(s) = content_val.as_str() {
                    total_tokens += (s.len() as i64) / 4 + 1;
                    blocks.push(ContentBlock::text(s));
                } else {
                    let s = serde_json::to_string(&content_val).unwrap_or_default();
                    total_tokens += (s.len() as i64) / 4 + 1;
                    blocks.push(ContentBlock::text(s));
                }
            }

            if let Some(code_blocks) = msg.code_blocks {
                for cb in code_blocks {
                    let cb_str = serde_json::to_string(&cb).unwrap_or_default();
                    total_tokens += (cb_str.len() as i64) / 4 + 1;
                    blocks.push(ContentBlock::tool_result("cursor_code_block", cb_str, None));
                }
            }

            if blocks.is_empty() {
                blocks.push(ContentBlock::text(""));
            }

            let node_id = format!("node_cursor_{}_{}", native_id, idx);
            let mut node = UirNode::new(
                &node_id,
                &session_id,
                prev_node_id.clone(),
                role,
                blocks,
            );
            if let Some(ts) = msg.timestamp {
                node.timestamp = ts;
            }

            prev_node_id = Some(node_id);
            nodes.push(node);
        }

        if let Some(ref last_id) = prev_node_id {
            session.active_head_node_id = Some(last_id.clone());
        }

        let health_status = if total_tokens < 100_000 {
            HealthStatus::Light
        } else if total_tokens <= 500_000 {
            HealthStatus::Moderate
        } else {
            HealthStatus::Heavy
        };

        let mut telemetry = UirTelemetry::new(&session_id);
        telemetry.active_window_tokens = total_tokens;
        telemetry.cumulative_input_tokens = total_tokens;
        telemetry.estimated_cost_usd = (total_tokens as f64 / 1_000_000.0) * 3.0;
        telemetry.health_status = health_status;

        Ok(ParsedSession {
            session,
            nodes,
            telemetry: Some(telemetry),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_cursor_adapter_token_filtering_and_parsing() {
        let temp_dir = std::env::temp_dir().join("test_cursor_adapter");
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let db_path = temp_dir.join("state.vscdb");

        // 1. Create SQLite state.vscdb with ItemTable
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT PRIMARY KEY, value BLOB);",
        )
        .unwrap();

        // 2. Insert valid composer headers & data
        let headers_json = serde_json::json!({
            "all_composers": [
                {
                    "composerId": "comp_abc_123",
                    "name": "Refactoring Database Pool",
                    "createdAt": 1729500000000i64,
                    "lastUpdatedAt": 1729500050000i64
                }
            ]
        })
        .to_string();

        let data_json = serde_json::json!({
            "all_composers": [
                {
                    "composerId": "comp_abc_123",
                    "name": "Refactoring Database Pool",
                    "conversation": [
                        {
                            "role": "user",
                            "text": "Refactor the database connection pool to use deadpool-sqlite",
                            "timestamp": 1729500010000i64
                        },
                        {
                            "role": "assistant",
                            "text": "I will update the connection pool struct.",
                            "timestamp": 1729500020000i64,
                            "codeBlocks": [
                                { "filename": "db.rs", "content": "pub struct Pool { ... }" }
                            ]
                        }
                    ]
                }
            ]
        })
        .to_string();

        conn.execute(
            "INSERT INTO ItemTable (key, value) VALUES (?1, ?2);",
            params!["composer.composerHeaders", headers_json],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO ItemTable (key, value) VALUES (?1, ?2);",
            params!["composer.composerData", data_json],
        )
        .unwrap();

        // 3. Insert sensitive secret key to verify security invariant
        conn.execute(
            "INSERT INTO ItemTable (key, value) VALUES (?1, ?2);",
            params!["cursorAuth/secretApiKey", "sk-secret-do-not-read"],
        )
        .unwrap();

        drop(conn);

        let adapter = CursorAdapter::new();

        // 4. Test security invariant: reading an unauthorized key must fail
        let readonly_conn = adapter.open_readonly_db(&db_path).unwrap();
        let security_check = CursorAdapter::read_filtered_key(&readonly_conn, "cursorAuth/secretApiKey");
        assert!(security_check.is_err(), "Reading secret keys must trigger security violation");

        // 5. Discovery
        let discovered = adapter.discover_sessions(&[&temp_dir]).unwrap();
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].native_id, "comp_abc_123");
        assert_eq!(discovered[0].agent, "cursor");

        // 6. Parse
        let parsed = adapter.parse_session(&db_path).await.unwrap();
        assert_eq!(parsed.session.native_session_id, "comp_abc_123");
        assert_eq!(parsed.session.title, Some("Refactoring Database Pool".to_string()));
        assert_eq!(parsed.nodes.len(), 2);

        // Verify DAG nodes
        assert_eq!(parsed.nodes[0].role, NodeRole::User);
        assert_eq!(parsed.nodes[1].role, NodeRole::Assistant);
        assert_eq!(parsed.nodes[1].parent_node_id, Some(parsed.nodes[0].node_id.clone()));
        // Node 1 should have text block + code block
        assert_eq!(parsed.nodes[1].content_blocks.len(), 2);

        // Verify Telemetry
        assert!(parsed.telemetry.is_some());
        let telem = parsed.telemetry.unwrap();
        assert_eq!(telem.health_status, HealthStatus::Light);
        assert!(telem.active_window_tokens > 0);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
