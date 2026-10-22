pub mod antigravity;
pub mod claude_code;
pub mod cline_roo;
pub mod cursor;
pub mod opencode;

use async_trait::async_trait;
use std::path::{Path, PathBuf};
use ucm_uir::{UirNode, UirSession, UirTelemetry};

#[derive(Debug, Clone)]
pub struct DiscoveredSession {
    pub native_id: String,
    pub agent: String,
    pub path: PathBuf,
    pub last_modified: u64,
}

#[derive(Debug, Clone)]
pub struct ParsedSession {
    pub session: UirSession,
    pub nodes: Vec<UirNode>,
    pub telemetry: Option<UirTelemetry>,
}

#[async_trait]
pub trait AgentStorageAdapter: Send + Sync {
    fn adapter_id(&self) -> &'static str;
    fn discover_sessions(&self, base_dirs: &[&Path]) -> anyhow::Result<Vec<DiscoveredSession>>;
    async fn parse_session(&self, path: &Path) -> anyhow::Result<ParsedSession>;

    // Non-blocking read-only WAL mode for SQLite
    fn open_readonly_db(&self, db_path: &Path) -> anyhow::Result<rusqlite::Connection> {
        let uri = format!("file:{}?mode=ro", db_path.to_string_lossy().replace('\\', "/"));
        let conn = rusqlite::Connection::open_with_flags(
            &uri,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
        )?;
        conn.execute_batch("PRAGMA query_only = ON; PRAGMA busy_timeout = 5000;")?;
        Ok(conn)
    }
}

pub use antigravity::AntigravityAdapter;
pub use claude_code::ClaudeCodeAdapter;
pub use cline_roo::ClineRooAdapter;
pub use cursor::CursorAdapter;
pub use opencode::OpenCodeAdapter;


