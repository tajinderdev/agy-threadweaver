use crate::node::{
    ContentBlock, HealthStatus, NodeRole, OutboundState, UirNode, UirSession, UirTelemetry,
};
use anyhow::{Context, Result};
use rusqlite::{params, Connection, Row};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct UirStore {
    conn: Arc<Mutex<Connection>>,
}

impl UirStore {
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create parent directory for {:?}", db_path))?;
        }

        let conn = Connection::open(db_path)
            .with_context(|| format!("Failed to open SQLite database at {:?}", db_path))?;

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;

        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        store.init_schema()?;
        Ok(store)
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        store.init_schema()?;
        Ok(store)
    }

    fn init_schema(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS ucm_sessions (
                session_id TEXT PRIMARY KEY,
                native_session_id TEXT NOT NULL,
                agent_backend TEXT NOT NULL,
                adapter_id TEXT NOT NULL,
                title TEXT,
                cwd TEXT NOT NULL,
                cwd_hash TEXT NOT NULL,
                git_repo TEXT,
                git_branch TEXT,
                active_head_node_id TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS ucm_nodes (
                node_id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                parent_node_id TEXT,
                logical_parent_node_id TEXT,
                api_message_id TEXT,
                role TEXT NOT NULL,
                model TEXT,
                timestamp INTEGER NOT NULL,
                content_blocks_json TEXT NOT NULL,
                outbound_state TEXT DEFAULT 'UNMODIFIED',
                FOREIGN KEY(session_id) REFERENCES ucm_sessions(session_id) ON DELETE CASCADE
            );

            CREATE TABLE IF NOT EXISTS ucm_telemetry (
                session_id TEXT PRIMARY KEY,
                active_window_tokens INTEGER DEFAULT 0,
                cumulative_input_tokens INTEGER DEFAULT 0,
                cumulative_output_tokens INTEGER DEFAULT 0,
                cache_creation_tokens INTEGER DEFAULT 0,
                cache_read_tokens INTEGER DEFAULT 0,
                estimated_cost_usd REAL DEFAULT 0.0,
                health_status TEXT DEFAULT 'LIGHT',
                FOREIGN KEY(session_id) REFERENCES ucm_sessions(session_id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_nodes_session ON ucm_nodes(session_id);
            CREATE INDEX IF NOT EXISTS idx_nodes_parent ON ucm_nodes(parent_node_id);
            CREATE INDEX IF NOT EXISTS idx_sessions_cwd ON ucm_sessions(cwd_hash);
            CREATE INDEX IF NOT EXISTS idx_sessions_backend ON ucm_sessions(agent_backend);",
        )?;
        Ok(())
    }

    // ==================== Session Operations ====================

    pub fn upsert_session(&self, session: &UirSession) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO ucm_sessions (
                session_id, native_session_id, agent_backend, adapter_id, title,
                cwd, cwd_hash, git_repo, git_branch, active_head_node_id,
                created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
            ON CONFLICT(session_id) DO UPDATE SET
                native_session_id = excluded.native_session_id,
                agent_backend = excluded.agent_backend,
                adapter_id = excluded.adapter_id,
                title = excluded.title,
                cwd = excluded.cwd,
                cwd_hash = excluded.cwd_hash,
                git_repo = excluded.git_repo,
                git_branch = excluded.git_branch,
                active_head_node_id = excluded.active_head_node_id,
                updated_at = excluded.updated_at;",
            params![
                session.session_id,
                session.native_session_id,
                session.agent_backend,
                session.adapter_id,
                session.title,
                session.cwd,
                session.cwd_hash,
                session.git_repo,
                session.git_branch,
                session.active_head_node_id,
                session.created_at,
                session.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn get_session(&self, session_id: &str) -> Result<Option<UirSession>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT session_id, native_session_id, agent_backend, adapter_id, title,
                    cwd, cwd_hash, git_repo, git_branch, active_head_node_id,
                    created_at, updated_at
             FROM ucm_sessions WHERE session_id = ?1;",
        )?;

        let mut rows = stmt.query(params![session_id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(Self::parse_session_row(row)?))
        } else {
            Ok(None)
        }
    }

    pub fn get_session_by_native_id(
        &self,
        agent_backend: &str,
        native_session_id: &str,
    ) -> Result<Option<UirSession>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT session_id, native_session_id, agent_backend, adapter_id, title,
                    cwd, cwd_hash, git_repo, git_branch, active_head_node_id,
                    created_at, updated_at
             FROM ucm_sessions
             WHERE agent_backend = ?1 AND native_session_id = ?2;",
        )?;

        let mut rows = stmt.query(params![agent_backend, native_session_id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(Self::parse_session_row(row)?))
        } else {
            Ok(None)
        }
    }

    pub fn list_sessions(&self, limit: usize, offset: usize) -> Result<Vec<UirSession>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT session_id, native_session_id, agent_backend, adapter_id, title,
                    cwd, cwd_hash, git_repo, git_branch, active_head_node_id,
                    created_at, updated_at
             FROM ucm_sessions
             ORDER BY updated_at DESC
             LIMIT ?1 OFFSET ?2;",
        )?;

        let rows = stmt.query_map(params![limit as i64, offset as i64], Self::parse_session_row)?;
        let mut sessions = Vec::new();
        for s in rows {
            sessions.push(s?);
        }
        Ok(sessions)
    }

    pub fn list_sessions_by_cwd_hash(&self, cwd_hash: &str) -> Result<Vec<UirSession>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT session_id, native_session_id, agent_backend, adapter_id, title,
                    cwd, cwd_hash, git_repo, git_branch, active_head_node_id,
                    created_at, updated_at
             FROM ucm_sessions
             WHERE cwd_hash = ?1
             ORDER BY updated_at DESC;",
        )?;

        let rows = stmt.query_map(params![cwd_hash], Self::parse_session_row)?;
        let mut sessions = Vec::new();
        for s in rows {
            sessions.push(s?);
        }
        Ok(sessions)
    }

    pub fn update_active_head(&self, session_id: &str, head_node_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        conn.execute(
            "UPDATE ucm_sessions
             SET active_head_node_id = ?1, updated_at = ?2
             WHERE session_id = ?3;",
            params![head_node_id, now, session_id],
        )?;
        Ok(())
    }

    pub fn delete_session(&self, session_id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let affected = conn.execute(
            "DELETE FROM ucm_sessions WHERE session_id = ?1;",
            params![session_id],
        )?;
        Ok(affected > 0)
    }

    fn parse_session_row(row: &Row) -> rusqlite::Result<UirSession> {
        Ok(UirSession {
            session_id: row.get(0)?,
            native_session_id: row.get(1)?,
            agent_backend: row.get(2)?,
            adapter_id: row.get(3)?,
            title: row.get(4)?,
            cwd: row.get(5)?,
            cwd_hash: row.get(6)?,
            git_repo: row.get(7)?,
            git_branch: row.get(8)?,
            active_head_node_id: row.get(9)?,
            created_at: row.get(10)?,
            updated_at: row.get(11)?,
        })
    }

    // ==================== Node & DAG Operations ====================

    pub fn insert_node(&self, node: &UirNode) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let content_json = serde_json::to_string(&node.content_blocks)
            .context("Failed to serialize content blocks to JSON")?;

        conn.execute(
            "INSERT INTO ucm_nodes (
                node_id, session_id, parent_node_id, logical_parent_node_id,
                api_message_id, role, model, timestamp, content_blocks_json,
                outbound_state
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(node_id) DO UPDATE SET
                parent_node_id = excluded.parent_node_id,
                logical_parent_node_id = excluded.logical_parent_node_id,
                api_message_id = excluded.api_message_id,
                role = excluded.role,
                model = excluded.model,
                timestamp = excluded.timestamp,
                content_blocks_json = excluded.content_blocks_json,
                outbound_state = excluded.outbound_state;",
            params![
                node.node_id,
                node.session_id,
                node.parent_node_id,
                node.logical_parent_node_id,
                node.api_message_id,
                node.role.as_str(),
                node.model,
                node.timestamp,
                content_json,
                node.outbound_state.as_str(),
            ],
        )?;
        Ok(())
    }

    pub fn insert_nodes_batch(&self, nodes: &[UirNode]) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        for node in nodes {
            let content_json = serde_json::to_string(&node.content_blocks)
                .context("Failed to serialize content blocks to JSON")?;

            tx.execute(
                "INSERT INTO ucm_nodes (
                    node_id, session_id, parent_node_id, logical_parent_node_id,
                    api_message_id, role, model, timestamp, content_blocks_json,
                    outbound_state
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                ON CONFLICT(node_id) DO UPDATE SET
                    parent_node_id = excluded.parent_node_id,
                    logical_parent_node_id = excluded.logical_parent_node_id,
                    api_message_id = excluded.api_message_id,
                    role = excluded.role,
                    model = excluded.model,
                    timestamp = excluded.timestamp,
                    content_blocks_json = excluded.content_blocks_json,
                    outbound_state = excluded.outbound_state;",
                params![
                    node.node_id,
                    node.session_id,
                    node.parent_node_id,
                    node.logical_parent_node_id,
                    node.api_message_id,
                    node.role.as_str(),
                    node.model,
                    node.timestamp,
                    content_json,
                    node.outbound_state.as_str(),
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn get_node(&self, node_id: &str) -> Result<Option<UirNode>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT node_id, session_id, parent_node_id, logical_parent_node_id,
                    api_message_id, role, model, timestamp, content_blocks_json,
                    outbound_state
             FROM ucm_nodes WHERE node_id = ?1;",
        )?;

        let mut rows = stmt.query(params![node_id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(Self::parse_node_row(row)?))
        } else {
            Ok(None)
        }
    }

    pub fn get_children(&self, parent_node_id: &str) -> Result<Vec<UirNode>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT node_id, session_id, parent_node_id, logical_parent_node_id,
                    api_message_id, role, model, timestamp, content_blocks_json,
                    outbound_state
             FROM ucm_nodes
             WHERE parent_node_id = ?1
             ORDER BY timestamp ASC;",
        )?;

        let rows = stmt.query_map(params![parent_node_id], Self::parse_node_row)?;
        let mut nodes = Vec::new();
        for n in rows {
            nodes.push(n?);
        }
        Ok(nodes)
    }

    pub fn get_session_nodes(&self, session_id: &str) -> Result<Vec<UirNode>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT node_id, session_id, parent_node_id, logical_parent_node_id,
                    api_message_id, role, model, timestamp, content_blocks_json,
                    outbound_state
             FROM ucm_nodes
             WHERE session_id = ?1
             ORDER BY timestamp ASC;",
        )?;

        let rows = stmt.query_map(params![session_id], Self::parse_node_row)?;
        let mut nodes = Vec::new();
        for n in rows {
            nodes.push(n?);
        }
        Ok(nodes)
    }

    /// Traces the active thread path from the session's active_head_node_id backwards
    /// to the root, returning the nodes in chronological order (root -> head).
    pub fn get_active_thread(&self, session_id: &str) -> Result<Vec<UirNode>> {
        let session = match self.get_session(session_id)? {
            Some(s) => s,
            None => return Ok(Vec::new()),
        };

        let head_id = match session.active_head_node_id {
            Some(h) => h,
            None => return Ok(Vec::new()),
        };

        self.get_ancestor_trail(&head_id)
    }

    /// Traverses parent pointers from the target node back to the root,
    /// returning the linear chain in chronological order (root -> leaf).
    pub fn get_ancestor_trail(&self, leaf_node_id: &str) -> Result<Vec<UirNode>> {
        // Fast path: load all nodes in session or fetch iteratively
        let initial_node = match self.get_node(leaf_node_id)? {
            Some(n) => n,
            None => return Ok(Vec::new()),
        };

        let session_nodes = self.get_session_nodes(&initial_node.session_id)?;
        let node_map: HashMap<String, UirNode> = session_nodes
            .into_iter()
            .map(|n| (n.node_id.clone(), n))
            .collect();

        let mut trail = Vec::new();
        let mut curr_id = Some(leaf_node_id.to_string());

        while let Some(id) = curr_id {
            if let Some(node) = node_map.get(&id) {
                curr_id = node.parent_node_id.clone();
                trail.push(node.clone());
            } else {
                break;
            }
        }

        // Reverse so chain is Root -> Leaf (Chronological)
        trail.reverse();
        Ok(trail)
    }

    pub fn update_node_outbound_state(&self, node_id: &str, state: OutboundState) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE ucm_nodes SET outbound_state = ?1 WHERE node_id = ?2;",
            params![state.as_str(), node_id],
        )?;
        Ok(())
    }

    pub fn update_node_content_blocks(&self, node_id: &str, content_blocks: &[ContentBlock]) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let content_json = serde_json::to_string(content_blocks)
            .context("Failed to serialize content blocks to JSON")?;
        conn.execute(
            "UPDATE ucm_nodes SET content_blocks_json = ?1 WHERE node_id = ?2;",
            params![content_json, node_id],
        )?;
        Ok(())
    }

    fn parse_node_row(row: &Row) -> rusqlite::Result<UirNode> {
        let role_str: String = row.get(5)?;
        let content_json: String = row.get(8)?;
        let state_str: String = row.get(9)?;

        let content_blocks: Vec<ContentBlock> = serde_json::from_str(&content_json)
            .unwrap_or_else(|_| vec![ContentBlock::text("<invalid content JSON>")]);

        Ok(UirNode {
            node_id: row.get(0)?,
            session_id: row.get(1)?,
            parent_node_id: row.get(2)?,
            logical_parent_node_id: row.get(3)?,
            api_message_id: row.get(4)?,
            role: NodeRole::from_str_lossy(&role_str),
            model: row.get(6)?,
            timestamp: row.get(7)?,
            content_blocks,
            outbound_state: OutboundState::from_str_lossy(&state_str),
        })
    }

    // ==================== Telemetry Operations ====================

    pub fn upsert_telemetry(&self, telemetry: &UirTelemetry) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO ucm_telemetry (
                session_id, active_window_tokens, cumulative_input_tokens,
                cumulative_output_tokens, cache_creation_tokens, cache_read_tokens,
                estimated_cost_usd, health_status
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            ON CONFLICT(session_id) DO UPDATE SET
                active_window_tokens = excluded.active_window_tokens,
                cumulative_input_tokens = excluded.cumulative_input_tokens,
                cumulative_output_tokens = excluded.cumulative_output_tokens,
                cache_creation_tokens = excluded.cache_creation_tokens,
                cache_read_tokens = excluded.cache_read_tokens,
                estimated_cost_usd = excluded.estimated_cost_usd,
                health_status = excluded.health_status;",
            params![
                telemetry.session_id,
                telemetry.active_window_tokens,
                telemetry.cumulative_input_tokens,
                telemetry.cumulative_output_tokens,
                telemetry.cache_creation_tokens,
                telemetry.cache_read_tokens,
                telemetry.estimated_cost_usd,
                telemetry.health_status.as_str(),
            ],
        )?;
        Ok(())
    }

    pub fn get_telemetry(&self, session_id: &str) -> Result<Option<UirTelemetry>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT session_id, active_window_tokens, cumulative_input_tokens,
                    cumulative_output_tokens, cache_creation_tokens, cache_read_tokens,
                    estimated_cost_usd, health_status
             FROM ucm_telemetry WHERE session_id = ?1;",
        )?;

        let mut rows = stmt.query(params![session_id])?;
        if let Some(row) = rows.next()? {
            let health_str: String = row.get(7)?;
            Ok(Some(UirTelemetry {
                session_id: row.get(0)?,
                active_window_tokens: row.get(1)?,
                cumulative_input_tokens: row.get(2)?,
                cumulative_output_tokens: row.get(3)?,
                cache_creation_tokens: row.get(4)?,
                cache_read_tokens: row.get(5)?,
                estimated_cost_usd: row.get(6)?,
                health_status: HealthStatus::from_str_lossy(&health_str),
            }))
        } else {
            Ok(None)
        }
    }

    pub fn check_health(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let _: i64 = conn.query_row("SELECT 1", [], |r| r.get(0))?;
        Ok(())
    }

    pub fn execute_raw<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&Connection) -> Result<R>,
    {
        let conn = self.conn.lock().unwrap();
        f(&conn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_store_session_crud() {
        let store = UirStore::in_memory().unwrap();

        let mut session = UirSession::new(
            "uir_sess_001",
            "native_uuid_123",
            "antigravity-cli",
            "v1.0",
            "D:/Work/Project",
        );
        session.title = Some("Initial Debugging Session".to_string());

        // Upsert
        store.upsert_session(&session).unwrap();

        // Retrieve
        let retrieved = store.get_session("uir_sess_001").unwrap().expect("session not found");
        assert_eq!(retrieved.session_id, "uir_sess_001");
        assert_eq!(retrieved.native_session_id, "native_uuid_123");
        assert_eq!(retrieved.title, Some("Initial Debugging Session".to_string()));

        // Native ID lookup
        let by_native = store
            .get_session_by_native_id("antigravity-cli", "native_uuid_123")
            .unwrap()
            .expect("by_native not found");
        assert_eq!(by_native.session_id, "uir_sess_001");

        // CWD hash list
        let by_cwd = store.list_sessions_by_cwd_hash(&session.cwd_hash).unwrap();
        assert_eq!(by_cwd.len(), 1);

        // Update active head
        store.update_active_head("uir_sess_001", "node_999").unwrap();
        let updated = store.get_session("uir_sess_001").unwrap().unwrap();
        assert_eq!(updated.active_head_node_id, Some("node_999".to_string()));

        // Delete
        let deleted = store.delete_session("uir_sess_001").unwrap();
        assert!(deleted);
        assert!(store.get_session("uir_sess_001").unwrap().is_none());
    }

    #[test]
    fn test_store_dag_nodes_and_traversal() {
        let store = UirStore::in_memory().unwrap();

        let session = UirSession::new(
            "uir_sess_dag",
            "native_dag",
            "claude-code",
            "v1.0",
            "/repo",
        );
        store.upsert_session(&session).unwrap();

        // Build DAG tree:
        // node_0 (user)
        //   └── node_1 (assistant)
        //         ├── node_2a (user branch 1)
        //         │     └── node_3a (assistant branch 1 head)
        //         └── node_2b (user branch 2)
        //               └── node_3b (assistant branch 2 head)

        let node0 = UirNode::new(
            "node_0",
            "uir_sess_dag",
            None,
            NodeRole::User,
            vec![ContentBlock::text("Hello")],
        );

        let node1 = UirNode::new(
            "node_1",
            "uir_sess_dag",
            Some("node_0".to_string()),
            NodeRole::Assistant,
            vec![ContentBlock::text("Hi there, how can I help?")],
        );

        let node2a = UirNode::new(
            "node_2a",
            "uir_sess_dag",
            Some("node_1".to_string()),
            NodeRole::User,
            vec![ContentBlock::text("Let's look at Branch A")],
        );

        let node3a = UirNode::new(
            "node_3a",
            "uir_sess_dag",
            Some("node_2a".to_string()),
            NodeRole::Assistant,
            vec![ContentBlock::text("Here is solution A")],
        );

        let node2b = UirNode::new(
            "node_2b",
            "uir_sess_dag",
            Some("node_1".to_string()),
            NodeRole::User,
            vec![ContentBlock::text("Let's look at Branch B")],
        );

        let node3b = UirNode::new(
            "node_3b",
            "uir_sess_dag",
            Some("node_2b".to_string()),
            NodeRole::Assistant,
            vec![ContentBlock::text("Here is solution B")],
        );

        store
            .insert_nodes_batch(&[
                node0.clone(),
                node1.clone(),
                node2a.clone(),
                node3a.clone(),
                node2b.clone(),
                node3b.clone(),
            ])
            .unwrap();

        // Verify children lookup
        let children_of_1 = store.get_children("node_1").unwrap();
        assert_eq!(children_of_1.len(), 2);
        let child_ids: Vec<String> = children_of_1.into_iter().map(|n| n.node_id).collect();
        assert!(child_ids.contains(&"node_2a".to_string()));
        assert!(child_ids.contains(&"node_2b".to_string()));

        // Test Ancestor Trail for Branch A (node_3a -> node_2a -> node_1 -> node_0)
        let trail_a = store.get_ancestor_trail("node_3a").unwrap();
        let ids_a: Vec<&str> = trail_a.iter().map(|n| n.node_id.as_str()).collect();
        assert_eq!(ids_a, vec!["node_0", "node_1", "node_2a", "node_3a"]);

        // Test Ancestor Trail for Branch B (node_3b -> node_2b -> node_1 -> node_0)
        let trail_b = store.get_ancestor_trail("node_3b").unwrap();
        let ids_b: Vec<&str> = trail_b.iter().map(|n| n.node_id.as_str()).collect();
        assert_eq!(ids_b, vec!["node_0", "node_1", "node_2b", "node_3b"]);

        // Set active head to node_3a and retrieve active thread
        store.update_active_head("uir_sess_dag", "node_3a").unwrap();
        let active_thread = store.get_active_thread("uir_sess_dag").unwrap();
        let active_ids: Vec<&str> = active_thread.iter().map(|n| n.node_id.as_str()).collect();
        assert_eq!(active_ids, vec!["node_0", "node_1", "node_2a", "node_3a"]);

        // Update outbound state
        store.update_node_outbound_state("node_2a", OutboundState::Masked).unwrap();
        let retrieved_2a = store.get_node("node_2a").unwrap().unwrap();
        assert_eq!(retrieved_2a.outbound_state, OutboundState::Masked);
    }

    #[test]
    fn test_store_telemetry() {
        let store = UirStore::in_memory().unwrap();

        let session = UirSession::new(
            "uir_sess_telemetry",
            "native_telem",
            "cursor",
            "v1.0",
            "/repo",
        );
        store.upsert_session(&session).unwrap();

        let mut telemetry = UirTelemetry::new("uir_sess_telemetry");
        telemetry.active_window_tokens = 45_000;
        telemetry.cumulative_input_tokens = 120_000;
        telemetry.cumulative_output_tokens = 15_000;
        telemetry.cache_creation_tokens = 25_000;
        telemetry.cache_read_tokens = 80_000;
        telemetry.estimated_cost_usd = 0.42;
        telemetry.health_status = HealthStatus::Moderate;

        store.upsert_telemetry(&telemetry).unwrap();

        let retrieved = store
            .get_telemetry("uir_sess_telemetry")
            .unwrap()
            .expect("telemetry not found");
        assert_eq!(retrieved.active_window_tokens, 45_000);
        assert_eq!(retrieved.health_status, HealthStatus::Moderate);
        assert_eq!(retrieved.estimated_cost_usd, 0.42);
    }

    #[test]
    fn test_cascade_delete() {
        let store = UirStore::in_memory().unwrap();

        let session = UirSession::new("uir_cascade", "native_cas", "cursor", "v1.0", "/dir");
        store.upsert_session(&session).unwrap();

        let node = UirNode::new("node_c1", "uir_cascade", None, NodeRole::User, vec![]);
        store.insert_node(&node).unwrap();

        let telemetry = UirTelemetry::new("uir_cascade");
        store.upsert_telemetry(&telemetry).unwrap();

        // Delete session should cascade to nodes and telemetry
        store.delete_session("uir_cascade").unwrap();
        assert!(store.get_node("node_c1").unwrap().is_none());
        assert!(store.get_telemetry("uir_cascade").unwrap().is_none());
    }
}
