use crate::{AgentStorageAdapter, DiscoveredSession, ParsedSession};
use anyhow::{Context, Result};
use async_trait::async_trait;
use serde::Deserialize;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use ucm_uir::{ContentBlock, HealthStatus, NodeRole, UirNode, UirSession, UirTelemetry};

pub struct ClineRooAdapter;

impl ClineRooAdapter {
    pub fn new() -> Self {
        Self
    }

    fn locate_history_file(task_dir: &Path) -> Option<PathBuf> {
        if task_dir.is_file() {
            let filename = task_dir.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if filename == "api_conversation_history.json" || filename == "ui_messages.json" {
                return Some(task_dir.to_path_buf());
            }
        }

        if task_dir.is_dir() {
            let primary = task_dir.join("api_conversation_history.json");
            if primary.exists() && primary.is_file() {
                return Some(primary);
            }
            let fallback = task_dir.join("ui_messages.json");
            if fallback.exists() && fallback.is_file() {
                return Some(fallback);
            }
        }
        None
    }

    /// Invariant: Handles truncated or corrupted JSON gracefully.
    /// Recovers all completed JSON message objects up to the point of corruption.
    pub fn parse_with_recovery(raw: &str) -> Vec<ClineMessage> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }

        // Fast path: valid complete JSON
        if let Ok(msgs) = serde_json::from_str::<Vec<ClineMessage>>(trimmed) {
            return msgs;
        }

        // Recovery path: Truncated JSON recovery
        // Walk backwards looking for object boundaries '}'
        let mut end_idx = trimmed.len();
        while let Some(pos) = trimmed[..end_idx].rfind('}') {
            let candidate = format!("{}]", &trimmed[..=pos]);
            if let Ok(msgs) = serde_json::from_str::<Vec<ClineMessage>>(&candidate) {
                return msgs;
            }
            if pos == 0 {
                break;
            }
            end_idx = pos;
        }

        Vec::new()
    }
}

impl Default for ClineRooAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ClineMessage {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub say: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub content: Option<serde_json::Value>,
    #[serde(default)]
    pub ts: Option<i64>,
}

#[async_trait]
impl AgentStorageAdapter for ClineRooAdapter {
    fn adapter_id(&self) -> &'static str {
        "cline-roo-adapter-v1"
    }

    fn discover_sessions(&self, base_dirs: &[&Path]) -> Result<Vec<DiscoveredSession>> {
        let mut discovered = Vec::new();

        for base_dir in base_dirs {
            if !base_dir.exists() || !base_dir.is_dir() {
                continue;
            }

            let entries = match std::fs::read_dir(base_dir) {
                Ok(e) => e,
                Err(_) => continue,
            };

            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    let native_id = entry.file_name().to_string_lossy().to_string();
                    if let Some(history_file) = Self::locate_history_file(&p) {
                        let last_modified = std::fs::metadata(&history_file)
                            .and_then(|m| m.modified())
                            .ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_secs())
                            .unwrap_or(0);

                        discovered.push(DiscoveredSession {
                            native_id,
                            agent: "cline-roo".to_string(),
                            path: history_file,
                            last_modified,
                        });
                    }
                }
            }
        }

        discovered.sort_by(|a, b| b.last_modified.cmp(&a.last_modified));
        Ok(discovered)
    }

    async fn parse_session(&self, path: &Path) -> Result<ParsedSession> {
        let history_path = Self::locate_history_file(path)
            .with_context(|| format!("No Cline/Roo history file found in {:?}", path))?;

        let native_id = history_path
            .parent()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "cline_task".to_string());

        let mut file = File::open(&history_path)
            .with_context(|| format!("Failed to open Cline history at {:?}", history_path))?;
        let mut raw_content = String::new();
        file.read_to_string(&mut raw_content)?;

        let messages = Self::parse_with_recovery(&raw_content);

        let session_id = format!("uir_sess_clineroo_{}", native_id);
        let mut session = UirSession::new(
            &session_id,
            &native_id,
            "cline-roo",
            self.adapter_id(),
            "",
        );

        let mut nodes = Vec::new();
        let mut prev_node_id: Option<String> = None;
        let mut total_tokens: i64 = 0;
        let mut first_prompt: Option<String> = None;

        for (idx, msg) in messages.into_iter().enumerate() {
            let role = match msg.role.as_deref().or(msg.say.as_deref()) {
                Some("user") => NodeRole::User,
                Some("tool") => NodeRole::Tool,
                Some("assistant") => NodeRole::Assistant,
                _ => NodeRole::Assistant,
            };

            let mut blocks = Vec::new();
            if let Some(ref text) = msg.text {
                if !text.is_empty() {
                    total_tokens += (text.len() as i64) / 4 + 1;
                    blocks.push(ContentBlock::text(text.clone()));
                    if role == NodeRole::User && first_prompt.is_none() {
                        first_prompt = Some(text.clone());
                    }
                }
            } else if let Some(content_val) = msg.content {
                if let Some(s) = content_val.as_str() {
                    total_tokens += (s.len() as i64) / 4 + 1;
                    blocks.push(ContentBlock::text(s));
                    if role == NodeRole::User && first_prompt.is_none() {
                        first_prompt = Some(s.to_string());
                    }
                } else if let Some(arr) = content_val.as_array() {
                    for item in arr {
                        let it_type = item.get("type").and_then(|s| s.as_str()).unwrap_or("");
                        if it_type == "text" {
                            let t = item.get("text").and_then(|s| s.as_str()).unwrap_or("");
                            total_tokens += (t.len() as i64) / 4 + 1;
                            blocks.push(ContentBlock::text(t));
                        } else if it_type == "tool_use" {
                            let id = item.get("id").and_then(|s| s.as_str()).unwrap_or("");
                            let name = item.get("name").and_then(|s| s.as_str()).unwrap_or("");
                            let input = item.get("input").cloned().unwrap_or(serde_json::Value::Null);
                            blocks.push(ContentBlock::tool_use(id, name, input));
                        }
                    }
                }
            }

            if blocks.is_empty() {
                blocks.push(ContentBlock::text(""));
            }

            let node_id = format!("node_clineroo_{}_{}", native_id, idx);
            let mut node = UirNode::new(
                &node_id,
                &session_id,
                prev_node_id.clone(),
                role,
                blocks,
            );
            if let Some(ts) = msg.ts {
                node.timestamp = ts;
            }

            prev_node_id = Some(node_id);
            nodes.push(node);
        }

        if let Some(prompt) = first_prompt {
            let title = if prompt.len() > 60 {
                format!("{}...", &prompt[..57])
            } else {
                prompt
            };
            session.title = Some(title);
        } else {
            session.title = Some(format!("Cline/Roo Task {}", native_id));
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
    use std::io::Write;

    #[tokio::test]
    async fn test_cline_roo_truncated_json_recovery() {
        let temp_dir = std::env::temp_dir().join("test_cline_roo_adapter");
        let task_dir = temp_dir.join("task_uuid_999");
        std::fs::create_dir_all(&task_dir).unwrap();
        let history_file = task_dir.join("api_conversation_history.json");

        // Simulate a truncated JSON caused by unexpected process crash mid-write:
        // Message 1 is complete.
        // Message 2 is complete.
        // Message 3 is cut off in the middle of a string: `[{"role":"user"...`
        let truncated_content = r#"[
            {"role":"user","text":"Build an SQLite FTS5 index","ts":1729500000000},
            {"role":"assistant","text":"I will create the virtual table definition.","ts":1729500010000},
            {"role":"user","text":"Make sure you inc"#;

        let mut file = File::create(&history_file).unwrap();
        file.write_all(truncated_content.as_bytes()).unwrap();
        drop(file);

        let adapter = ClineRooAdapter::new();

        // 1. Discovery
        let discovered = adapter.discover_sessions(&[&temp_dir]).unwrap();
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].native_id, "task_uuid_999");

        // 2. Parse with graceful recovery
        let parsed = adapter.parse_session(&task_dir).await.unwrap();
        assert_eq!(parsed.session.native_session_id, "task_uuid_999");
        assert_eq!(parsed.session.title, Some("Build an SQLite FTS5 index".to_string()));
        // Exactly 2 messages salvaged despite corruption in message 3!
        assert_eq!(parsed.nodes.len(), 2);
        assert_eq!(parsed.nodes[0].role, NodeRole::User);
        assert_eq!(parsed.nodes[1].role, NodeRole::Assistant);
        assert_eq!(parsed.nodes[1].parent_node_id, Some(parsed.nodes[0].node_id.clone()));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
