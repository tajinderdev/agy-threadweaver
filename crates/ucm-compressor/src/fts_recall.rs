use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallResult {
    pub ref_id: String,
    pub session_id: String,
    pub tool_name: String,
    pub raw_output: String,
    pub score: f64,
}

#[derive(Clone)]
pub struct FtsRecallEngine {
    conn: Arc<Mutex<Connection>>,
}

impl FtsRecallEngine {
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create parent dir for {:?}", db_path))?;
        }

        let conn = Connection::open(db_path)
            .with_context(|| format!("Failed to open FTS5 recall database at {:?}", db_path))?;

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;",
        )?;

        let engine = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        engine.init_schema()?;
        Ok(engine)
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let engine = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        engine.init_schema()?;
        Ok(engine)
    }

    fn init_schema(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(
            "CREATE VIRTUAL TABLE IF NOT EXISTS recall_fts5 USING fts5(
                ref_id UNINDEXED,
                session_id,
                tool_name,
                raw_output,
                tokenize = 'unicode61'
            );",
        )?;
        Ok(())
    }

    /// Generates canonical 'ucm://ref/<hash>' identifier based on output content hash
    pub fn generate_ref_id(content: &str) -> String {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        content.hash(&mut hasher);
        format!("ucm://ref/{:016x}", hasher.finish())
    }

    /// Indexes a tool output, returning its canonical ref_id
    pub fn index_tool_output(
        &self,
        session_id: &str,
        tool_name: &str,
        raw_output: &str,
    ) -> Result<String> {
        let ref_id = Self::generate_ref_id(raw_output);
        let conn = self.conn.lock().unwrap();

        // Delete any existing entry for this exact ref_id to avoid duplication
        let _ = conn.execute("DELETE FROM recall_fts5 WHERE ref_id = ?1;", params![&ref_id]);

        conn.execute(
            "INSERT INTO recall_fts5 (ref_id, session_id, tool_name, raw_output)
             VALUES (?1, ?2, ?3, ?4);",
            params![&ref_id, session_id, tool_name, raw_output],
        )?;

        Ok(ref_id)
    }

    /// Exact lookup by canonical ref_id
    pub fn fetch_by_ref_id(&self, ref_id: &str) -> Result<Option<RecallResult>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT ref_id, session_id, tool_name, raw_output
             FROM recall_fts5
             WHERE ref_id = ?1
             LIMIT 1;",
        )?;

        let mut rows = stmt.query(params![ref_id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(RecallResult {
                ref_id: row.get(0)?,
                session_id: row.get(1)?,
                tool_name: row.get(2)?,
                raw_output: row.get(3)?,
                score: 0.0,
            }))
        } else {
            Ok(None)
        }
    }

    /// Full-text search with optional session filter and BM25 ranking
    pub fn search(
        &self,
        query: &str,
        session_id_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<RecallResult>> {
        let conn = self.conn.lock().unwrap();

        // Sanitize search query for SQLite FTS5 (escape special chars)
        let clean_query = sanitize_fts5_query(query);
        if clean_query.is_empty() {
            return Ok(Vec::new());
        }

        let mut results = Vec::new();

        if let Some(sess_id) = session_id_filter {
            let mut stmt = conn.prepare(
                "SELECT ref_id, session_id, tool_name, raw_output, bm25(recall_fts5) AS rank
                 FROM recall_fts5
                 WHERE recall_fts5 MATCH ?1 AND session_id = ?2
                 ORDER BY rank ASC
                 LIMIT ?3;",
            )?;

            let rows = stmt.query_map(params![&clean_query, sess_id, limit as i64], |row| {
                Ok(RecallResult {
                    ref_id: row.get(0)?,
                    session_id: row.get(1)?,
                    tool_name: row.get(2)?,
                    raw_output: row.get(3)?,
                    score: row.get(4)?,
                })
            })?;

            for r in rows {
                results.push(r?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT ref_id, session_id, tool_name, raw_output, bm25(recall_fts5) AS rank
                 FROM recall_fts5
                 WHERE recall_fts5 MATCH ?1
                 ORDER BY rank ASC
                 LIMIT ?2;",
            )?;

            let rows = stmt.query_map(params![&clean_query, limit as i64], |row| {
                Ok(RecallResult {
                    ref_id: row.get(0)?,
                    session_id: row.get(1)?,
                    tool_name: row.get(2)?,
                    raw_output: row.get(3)?,
                    score: row.get(4)?,
                })
            })?;

            for r in rows {
                results.push(r?);
            }
        }

        Ok(results)
    }

    pub fn delete_by_session_id(&self, session_id: &str) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let affected = conn.execute(
            "DELETE FROM recall_fts5 WHERE session_id = ?1;",
            params![session_id],
        )?;
        Ok(affected)
    }
}

fn sanitize_fts5_query(q: &str) -> String {
    // Strip characters that disrupt FTS5 syntax like quotes, asterisks, brackets
    let sanitized: String = q
        .chars()
        .map(|c| if c.is_alphanumeric() || c.is_whitespace() || c == '_' { c } else { ' ' })
        .collect();

    let tokens: Vec<&str> = sanitized.split_whitespace().collect();
    if tokens.is_empty() {
        return String::new();
    }
    tokens.join(" OR ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fts5_indexing_and_search() {
        let engine = FtsRecallEngine::in_memory().expect("failed to open in-memory FTS5 engine");

        // Index sample tool outputs
        let ref1 = engine
            .index_tool_output(
                "sess_01",
                "git_diff",
                "diff --git a/src/main.rs b/src/main.rs\n+use tokio::net::TcpListener;\n+let listener = TcpListener::bind(addr).await?;",
            )
            .unwrap();
        assert!(ref1.starts_with("ucm://ref/"));

        let ref2 = engine
            .index_tool_output(
                "sess_01",
                "read_file",
                "pub struct UirStore { conn: Arc<Mutex<Connection>> }\nimpl UirStore { pub fn open() {} }",
            )
            .unwrap();

        let ref3 = engine
            .index_tool_output(
                "sess_02",
                "run_command",
                "cargo check --workspace\nFinished dev profile [unoptimized + debuginfo]",
            )
            .unwrap();

        // 1. Direct fetch by ref_id
        let fetched = engine.fetch_by_ref_id(&ref1).unwrap().expect("should find ref1");
        assert_eq!(fetched.tool_name, "git_diff");
        assert!(fetched.raw_output.contains("TcpListener"));

        // 2. Full-text search across all sessions
        let search_results = engine.search("TcpListener", None, 10).unwrap();
        assert_eq!(search_results.len(), 1);
        assert_eq!(search_results[0].ref_id, ref1);

        // 3. Search with session filter
        let sess1_results = engine.search("cargo", Some("sess_01"), 10).unwrap();
        assert_eq!(sess1_results.len(), 0); // "cargo" is in sess_02

        let sess2_results = engine.search("cargo", Some("sess_02"), 10).unwrap();
        assert_eq!(sess2_results.len(), 1);
        assert_eq!(sess2_results[0].ref_id, ref3);

        // 4. Delete by session id
        let deleted = engine.delete_by_session_id("sess_01").unwrap();
        assert_eq!(deleted, 2);
        assert!(engine.fetch_by_ref_id(&ref1).unwrap().is_none());
        assert!(engine.fetch_by_ref_id(&ref2).unwrap().is_none());
        assert!(engine.fetch_by_ref_id(&ref3).unwrap().is_some());
    }
}
