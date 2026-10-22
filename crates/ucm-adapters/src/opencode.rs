use crate::{AgentStorageAdapter, DiscoveredSession, ParsedSession};
use anyhow::{Context, Result};
use async_trait::async_trait;
use rusqlite::params;
use std::path::{Path, PathBuf};
use ucm_uir::{ContentBlock, HealthStatus, NodeRole, UirNode, UirSession, UirTelemetry};

pub struct OpenCodeAdapter;

impl OpenCodeAdapter {
    pub fn new() -> Self {
        Self
    }

    fn is_opencode_db(path: &Path) -> bool {
        if !path.is_file() {
            return false;
        }
        let filename = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        filename == "opencode.db" || filename.ends_with(".opencode.db")
    }

    fn find_dbs(dir: &Path, max_depth: usize) -> Vec<PathBuf> {
        let mut dbs = Vec::new();
        if max_depth == 0 || !dir.exists() || !dir.is_dir() {
            return dbs;
        }

        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() && Self::is_opencode_db(&p) {
                    dbs.push(p);
                } else if p.is_dir() && max_depth > 1 {
                    let mut sub = Self::find_dbs(&p, max_depth - 1);
                    dbs.append(&mut sub);
                }
            }
        }
        dbs
    }
}

impl Default for OpenCodeAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug)]
struct OpenCodePart {
    id: String,
    #[allow(dead_code)]
    session_id: String,
    part_type: String,
    role: String,
    content: String,
    timestamp: i64,
}

#[async_trait]
impl AgentStorageAdapter for OpenCodeAdapter {
    fn adapter_id(&self) -> &'static str {
        "opencode-adapter-v1"
    }

    fn discover_sessions(&self, base_dirs: &[&Path]) -> Result<Vec<DiscoveredSession>> {
        let mut discovered = Vec::new();

        for base_dir in base_dirs {
            let db_paths = if base_dir.is_file() && Self::is_opencode_db(base_dir) {
                vec![base_dir.to_path_buf()]
            } else {
                Self::find_dbs(base_dir, 3)
            };

            for db_path in db_paths {
                let conn = match self.open_readonly_db(&db_path) {
                    Ok(c) => c,
                    Err(_) => continue,
                };

                let mut stmt = match conn.prepare(
                    "SELECT id, title, created_at, updated_at FROM session ORDER BY updated_at DESC;",
                ) {
                    Ok(s) => s,
                    Err(_) => continue,
                };

                let rows = match stmt.query_map([], |row| {
                    let id: String = row.get(0)?;
                    let updated_at: i64 = row.get(3)?;
                    Ok((id, updated_at))
                }) {
                    Ok(r) => r,
                    Err(_) => continue,
                };

                for item in rows.flatten() {
                    discovered.push(DiscoveredSession {
                        native_id: item.0,
                        agent: "opencode".to_string(),
                        path: db_path.clone(),
                        last_modified: (item.1 / 1000) as u64,
                    });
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
            Self::find_dbs(path, 3)
                .into_iter()
                .next()
                .with_context(|| format!("No OpenCode database found in {:?}", path))?
        };

        let conn = self.open_readonly_db(&db_path)
            .with_context(|| format!("Failed to open OpenCode database at {:?}", db_path))?;

        let mut stmt = conn.prepare(
            "SELECT id, title, created_at, updated_at, cwd FROM session ORDER BY updated_at DESC LIMIT 1;",
        )?;

        let mut session_row = stmt.query([])?;
        let (native_id, title, created_at, updated_at, cwd) = if let Some(row) = session_row.next()? {
            let id: String = row.get(0)?;
            let t: Option<String> = row.get(1)?;
            let ca: i64 = row.get(2)?;
            let ua: i64 = row.get(3)?;
            let c: String = row.get(4).unwrap_or_default();
            (id, t, ca, ua, c)
        } else {
            anyhow::bail!("No session found in OpenCode database {:?}", db_path);
        };

        // Invariant Rule: Never perform unbounded scans across `part` table.
        // Always use explicit indexed subqueries filtered by `session_id`.
        let mut part_stmt = conn.prepare(
            "SELECT id, session_id, type, role, content, timestamp
             FROM part
             WHERE session_id = ?1
             ORDER BY timestamp ASC;",
        )?;

        let parts = part_stmt.query_map(params![&native_id], |row| {
            Ok(OpenCodePart {
                id: row.get(0)?,
                session_id: row.get(1)?,
                part_type: row.get(2)?,
                role: row.get(3)?,
                content: row.get(4)?,
                timestamp: row.get(5)?,
            })
        })?;

        let session_id = format!("uir_sess_opencode_{}", native_id);
        let mut session = UirSession::new(
            &session_id,
            &native_id,
            "opencode",
            self.adapter_id(),
            cwd,
        );
        session.title = title.or_else(|| Some(format!("OpenCode Session {}", native_id)));
        session.created_at = created_at;
        session.updated_at = updated_at;

        let mut nodes = Vec::new();
        let mut prev_node_id: Option<String> = None;
        let mut total_tokens: i64 = 0;

        for part in parts.flatten() {
            total_tokens += (part.content.len() as i64) / 4 + 1;

            let (role, blocks) = match part.role.as_str() {
                "user" => (NodeRole::User, vec![ContentBlock::text(part.content)]),
                "tool" => (
                    NodeRole::Tool,
                    vec![ContentBlock::tool_result(part.id.clone(), part.content, None)],
                ),
                _ => {
                    if part.part_type == "tool_call" {
                        (
                            NodeRole::Assistant,
                            vec![ContentBlock::tool_use(
                                part.id.clone(),
                                "opencode_tool",
                                serde_json::json!({ "payload": part.content }),
                            )],
                        )
                    } else {
                        (NodeRole::Assistant, vec![ContentBlock::text(part.content)])
                    }
                }
            };

            let node_id = format!("node_opencode_{}_{}", native_id, part.id);
            let mut node = UirNode::new(
                &node_id,
                &session_id,
                prev_node_id.clone(),
                role,
                blocks,
            );
            node.timestamp = part.timestamp;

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
    async fn test_opencode_bounded_query_adapter() {
        let temp_dir = std::env::temp_dir().join("test_opencode_adapter");
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let db_path = temp_dir.join("opencode.db");

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS session (
                id TEXT PRIMARY KEY,
                title TEXT,
                created_at INTEGER,
                updated_at INTEGER,
                cwd TEXT
            );

            CREATE TABLE part (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                type TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                timestamp INTEGER NOT NULL
            );

            CREATE INDEX idx_part_session ON part(session_id);",
        )
        .unwrap();

        // Insert sessions
        conn.execute(
            "INSERT INTO session (id, title, created_at, updated_at, cwd)
             VALUES ('sess_open_1', 'Optimize Rust Memory Allocation', 1729500000000, 1729500050000, '/workspace/core');",
            [],
        )
        .unwrap();

        // Insert parts for session 1
        conn.execute(
            "INSERT INTO part (id, session_id, type, role, content, timestamp)
             VALUES ('p1', 'sess_open_1', 'text', 'user', 'Analyze jemalloc vs mimalloc for ucm-core', 1729500010000);",
            [],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO part (id, session_id, type, role, content, timestamp)
             VALUES ('p2', 'sess_open_1', 'text', 'assistant', 'mimalloc delivers 12% faster allocation on Windows.', 1729500020000);",
            [],
        )
        .unwrap();

        // Insert parts for an unrelated session 2 to verify bounded query invariant
        conn.execute(
            "INSERT INTO part (id, session_id, type, role, content, timestamp)
             VALUES ('p3', 'sess_open_2', 'text', 'user', 'Unrelated query from another session', 1729500030000);",
            [],
        )
        .unwrap();

        drop(conn);

        let adapter = OpenCodeAdapter::new();

        // 1. Discovery
        let discovered = adapter.discover_sessions(&[&temp_dir]).unwrap();
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].native_id, "sess_open_1");

        // 2. Parse (verifying bounded query does NOT include p3)
        let parsed = adapter.parse_session(&db_path).await.unwrap();
        assert_eq!(parsed.session.native_session_id, "sess_open_1");
        assert_eq!(parsed.session.title, Some("Optimize Rust Memory Allocation".to_string()));
        assert_eq!(parsed.nodes.len(), 2); // only p1 and p2!

        assert_eq!(parsed.nodes[0].role, NodeRole::User);
        assert_eq!(parsed.nodes[1].role, NodeRole::Assistant);
        assert_eq!(parsed.nodes[1].parent_node_id, Some(parsed.nodes[0].node_id.clone()));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
