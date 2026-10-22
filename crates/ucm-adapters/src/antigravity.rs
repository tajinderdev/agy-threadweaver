use crate::{AgentStorageAdapter, DiscoveredSession, ParsedSession};
use anyhow::{Context, Result};
use async_trait::async_trait;
use serde::Deserialize;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use ucm_uir::{ContentBlock, HealthStatus, NodeRole, UirNode, UirSession, UirTelemetry};

pub struct AntigravityAdapter;

impl AntigravityAdapter {
    pub fn new() -> Self {
        Self
    }

    fn locate_transcript_file(session_dir: &Path) -> Option<PathBuf> {
        if session_dir.is_file() {
            return Some(session_dir.to_path_buf());
        }

        let candidates = [
            session_dir.join(".system_generated").join("logs").join("transcript.jsonl"),
            session_dir.join(".system_generated").join("logs").join("transcript_full.jsonl"),
            session_dir.join("transcript.jsonl"),
            session_dir.join("transcript_full.jsonl"),
        ];

        for c in candidates {
            if c.exists() && c.is_file() {
                return Some(c);
            }
        }
        None
    }
}

impl Default for AntigravityAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Deserialize)]
struct TranscriptLine {
    #[serde(default)]
    step_index: Option<i64>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default, rename = "type")]
    step_type: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    timestamp: Option<serde_json::Value>,
    #[serde(default)]
    tool_calls: Option<Vec<RawToolCall>>,
    #[serde(default)]
    tool_call_id: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    tool_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawToolCall {
    #[serde(default)]
    id: Option<String>,
    name: String,
    #[serde(default)]
    arguments: Option<serde_json::Value>,
    #[serde(default)]
    args: Option<serde_json::Value>,
}

#[async_trait]
impl AgentStorageAdapter for AntigravityAdapter {
    fn adapter_id(&self) -> &'static str {
        "antigravity-adapter-v1"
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
                let path = entry.path();
                if path.is_dir() {
                    let native_id = entry.file_name().to_string_lossy().to_string();
                    if let Some(transcript_path) = Self::locate_transcript_file(&path) {
                        let last_modified = std::fs::metadata(&transcript_path)
                            .and_then(|m| m.modified())
                            .ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_secs())
                            .unwrap_or(0);

                        discovered.push(DiscoveredSession {
                            native_id,
                            agent: "antigravity".to_string(),
                            path,
                            last_modified,
                        });
                    }
                }
            }
        }

        // Sort by last_modified descending (most recent first)
        discovered.sort_by(|a, b| b.last_modified.cmp(&a.last_modified));
        Ok(discovered)
    }

    async fn parse_session(&self, path: &Path) -> Result<ParsedSession> {
        let transcript_path = Self::locate_transcript_file(path)
            .with_context(|| format!("No transcript found in Antigravity path {:?}", path))?;

        let native_id = if path.is_file() {
            path.parent()
                .and_then(|p| p.file_name())
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "unknown_native_id".to_string())
        } else {
            path.file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "unknown_native_id".to_string())
        };

        let file = File::open(&transcript_path)
            .with_context(|| format!("Failed to open transcript at {:?}", transcript_path))?;
        let reader = BufReader::new(file);

        let session_id = format!("uir_sess_agy_{}", native_id);
        let mut session = UirSession::new(
            &session_id,
            &native_id,
            "antigravity",
            self.adapter_id(),
            "",
        );

        let mut nodes = Vec::new();
        let mut prev_node_id: Option<String> = None;
        let mut estimated_tokens: i64 = 0;
        let mut first_user_prompt: Option<String> = None;

        for (idx, line_res) in reader.lines().enumerate() {
            let line = line_res?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            let item: TranscriptLine = match serde_json::from_str(trimmed) {
                Ok(item) => item,
                Err(_) => continue, // skip malformed lines gracefully
            };

            let source = item.source.as_deref().unwrap_or("");
            let step_type = item.step_type.as_deref().unwrap_or("");
            let content_text = item.content.unwrap_or_default();

            // Track estimated tokens (~ 4 chars per token)
            estimated_tokens += (content_text.len() as i64) / 4 + 1;

            let (role, mut blocks) = match (source, step_type) {
                ("USER_EXPLICIT", _) | (_, "USER_INPUT") => {
                    if first_user_prompt.is_none() && !content_text.is_empty() {
                        first_user_prompt = Some(content_text.clone());
                    }
                    (NodeRole::User, vec![ContentBlock::text(content_text)])
                }
                ("MODEL", _) | (_, "PLANNER_RESPONSE") => {
                    let mut b = Vec::new();
                    if !content_text.is_empty() {
                        b.push(ContentBlock::text(content_text));
                    }
                    if let Some(tool_calls) = item.tool_calls {
                        for (tc_idx, tc) in tool_calls.into_iter().enumerate() {
                            let id = tc.id.unwrap_or_else(|| format!("tc_{}_{}", idx, tc_idx));
                            let input = tc.arguments.or(tc.args).unwrap_or(serde_json::Value::Null);
                            b.push(ContentBlock::tool_use(id, tc.name, input));
                        }
                    }
                    (NodeRole::Assistant, b)
                }
                ("TOOL", _) | (_, "TOOL_RESULT") => {
                    let call_id = item.tool_call_id.unwrap_or_else(|| format!("tc_ref_{}", idx));
                    let b = vec![ContentBlock::tool_result(call_id, content_text, None)];
                    (NodeRole::Tool, b)
                }
                _ => {
                    // Default to Assistant or System
                    (NodeRole::System, vec![ContentBlock::text(content_text)])
                }
            };

            if blocks.is_empty() {
                blocks.push(ContentBlock::text(""));
            }

            let node_id = format!("node_agy_{}_{}", native_id, item.step_index.unwrap_or(idx as i64));
            let mut node = UirNode::new(
                &node_id,
                &session_id,
                prev_node_id.clone(),
                role,
                blocks,
            );

            // Extract numeric timestamp if possible
            if let Some(ts_val) = item.timestamp {
                if let Some(ts_num) = ts_val.as_i64() {
                    node.timestamp = ts_num;
                } else if let Some(ts_str) = ts_val.as_str() {
                    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(ts_str) {
                        node.timestamp = parsed.timestamp_millis();
                    }
                }
            }

            prev_node_id = Some(node_id);
            nodes.push(node);
        }

        // Set session metadata
        if let Some(prompt) = first_user_prompt {
            let title = if prompt.len() > 60 {
                format!("{}...", &prompt[..57])
            } else {
                prompt
            };
            session.title = Some(title);
        } else {
            session.title = Some(format!("Antigravity Session {}", native_id));
        }

        if let Some(ref last_id) = prev_node_id {
            session.active_head_node_id = Some(last_id.clone());
        }

        // Build telemetry
        let health_status = if estimated_tokens < 100_000 {
            HealthStatus::Light
        } else if estimated_tokens <= 500_000 {
            HealthStatus::Moderate
        } else {
            HealthStatus::Heavy
        };

        let mut telemetry = UirTelemetry::new(&session_id);
        telemetry.active_window_tokens = estimated_tokens;
        telemetry.cumulative_input_tokens = estimated_tokens;
        telemetry.health_status = health_status;
        telemetry.estimated_cost_usd = (estimated_tokens as f64 / 1_000_000.0) * 3.0; // ~$3 per 1M tokens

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
    async fn test_antigravity_discovery_and_parse() {
        let temp_dir = std::env::temp_dir().join("test_agy_adapter");
        let session_dir = temp_dir.join("conv_12345");
        let logs_dir = session_dir.join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();

        let transcript_file = logs_dir.join("transcript.jsonl");
        let mut file = File::create(&transcript_file).unwrap();

        writeln!(
            file,
            r#"{{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"Fix the database connection pooling"}}"#
        )
        .unwrap();

        writeln!(
            file,
            r#"{{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Checking Cargo.toml","tool_calls":[{{"id":"c1","name":"view_file","arguments":{{"path":"Cargo.toml"}}}}]}}"#
        )
        .unwrap();

        writeln!(
            file,
            r#"{{"step_index":2,"source":"TOOL","type":"TOOL_RESULT","tool_call_id":"c1","content":"[dependencies]\nrusqlite = '0.31'"}}"#
        )
        .unwrap();

        let adapter = AntigravityAdapter::new();

        // 1. Discovery
        let discovered = adapter.discover_sessions(&[&temp_dir]).unwrap();
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].native_id, "conv_12345");
        assert_eq!(discovered[0].agent, "antigravity");

        // 2. Parse
        let parsed = adapter.parse_session(&session_dir).await.unwrap();
        assert_eq!(parsed.session.native_session_id, "conv_12345");
        assert_eq!(parsed.session.title, Some("Fix the database connection pooling".to_string()));
        assert_eq!(parsed.nodes.len(), 3);

        // Verify DAG sequence
        assert_eq!(parsed.nodes[0].role, NodeRole::User);
        assert_eq!(parsed.nodes[0].parent_node_id, None);

        assert_eq!(parsed.nodes[1].role, NodeRole::Assistant);
        assert_eq!(parsed.nodes[1].parent_node_id, Some(parsed.nodes[0].node_id.clone()));
        assert_eq!(parsed.nodes[1].content_blocks.len(), 2); // text + tool_use

        assert_eq!(parsed.nodes[2].role, NodeRole::Tool);
        assert_eq!(parsed.nodes[2].parent_node_id, Some(parsed.nodes[1].node_id.clone()));

        assert_eq!(
            parsed.session.active_head_node_id,
            Some(parsed.nodes[2].node_id.clone())
        );

        // Verify Telemetry
        assert!(parsed.telemetry.is_some());
        let telem = parsed.telemetry.unwrap();
        assert_eq!(telem.health_status, HealthStatus::Light);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
