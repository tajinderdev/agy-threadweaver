use crate::{AgentStorageAdapter, DiscoveredSession, ParsedSession};
use anyhow::{Context, Result};
use async_trait::async_trait;
use serde::Deserialize;
use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use ucm_uir::{ContentBlock, HealthStatus, NodeRole, UirNode, UirSession, UirTelemetry};

pub struct ClaudeCodeAdapter;

impl ClaudeCodeAdapter {
    pub fn new() -> Self {
        Self
    }

    fn locate_session_file(path: &Path) -> Option<PathBuf> {
        if path.is_file() {
            return Some(path.to_path_buf());
        }

        if path.is_dir() {
            // Check for direct jsonl files in directory
            if let Ok(entries) = std::fs::read_dir(path) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_file() && p.extension().map_or(false, |ext| ext == "jsonl") {
                        return Some(p);
                    }
                }
            }
        }
        None
    }
}

impl Default for ClaudeCodeAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Deserialize)]
struct ClaudeLogEntry {
    #[serde(default, rename = "type")]
    entry_type: Option<String>,
    #[serde(default)]
    message: Option<ClaudeMessage>,
    #[serde(default, rename = "requestId")]
    request_id: Option<String>,
    #[serde(default)]
    timestamp: Option<i64>,
    #[serde(default)]
    tool_use_id: Option<String>,
    #[serde(default)]
    content: Option<serde_json::Value>,
    #[serde(default)]
    is_error: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct ClaudeMessage {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    content: Option<serde_json::Value>,
    #[serde(default)]
    usage: Option<ClaudeUsage>,
}

#[derive(Debug, Deserialize, Default)]
struct ClaudeUsage {
    #[serde(default)]
    input_tokens: Option<i64>,
    #[serde(default)]
    output_tokens: Option<i64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<i64>,
    #[serde(default)]
    cache_read_input_tokens: Option<i64>,
}

#[async_trait]
impl AgentStorageAdapter for ClaudeCodeAdapter {
    fn adapter_id(&self) -> &'static str {
        "claude-code-adapter-v1"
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
                if path.is_file() && path.extension().map_or(false, |ext| ext == "jsonl") {
                    let native_id = path
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| "unknown".to_string());

                    let last_modified = std::fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);

                    discovered.push(DiscoveredSession {
                        native_id,
                        agent: "claude-code".to_string(),
                        path,
                        last_modified,
                    });
                } else if path.is_dir() {
                    if let Some(jsonl_file) = Self::locate_session_file(&path) {
                        let native_id = entry.file_name().to_string_lossy().to_string();
                        let last_modified = std::fs::metadata(&jsonl_file)
                            .and_then(|m| m.modified())
                            .ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_secs())
                            .unwrap_or(0);

                        discovered.push(DiscoveredSession {
                            native_id,
                            agent: "claude-code".to_string(),
                            path: jsonl_file,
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
        let session_file = Self::locate_session_file(path)
            .with_context(|| format!("No Claude Code session file found in {:?}", path))?;

        let native_id = session_file
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "unknown_claude_id".to_string());

        let file = File::open(&session_file)
            .with_context(|| format!("Failed to open Claude Code session at {:?}", session_file))?;
        let reader = BufReader::new(file);

        let session_id = format!("uir_sess_claude_{}", native_id);
        let mut session = UirSession::new(
            &session_id,
            &native_id,
            "claude-code",
            self.adapter_id(),
            "",
        );

        let mut nodes = Vec::new();
        let mut prev_node_id: Option<String> = None;
        let mut first_user_prompt: Option<String> = None;

        // Invariant Rule: Deduplicate tokens by (message.id, requestId) tuple to prevent 1.92x overcounting
        let mut seen_tuples: HashSet<(String, String)> = HashSet::new();

        let mut cumulative_input_tokens: i64 = 0;
        let mut cumulative_output_tokens: i64 = 0;
        let mut cache_creation_tokens: i64 = 0;
        let mut cache_read_tokens: i64 = 0;
        let mut latest_window_tokens: i64 = 0;

        for (idx, line_res) in reader.lines().enumerate() {
            let line = line_res?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            let entry: ClaudeLogEntry = match serde_json::from_str(trimmed) {
                Ok(e) => e,
                Err(_) => continue,
            };

            let entry_type = entry.entry_type.as_deref().unwrap_or("");
            let req_id = entry.request_id.clone().unwrap_or_else(|| format!("req_{}", idx));

            if let Some(msg) = entry.message {
                let msg_id = msg.id.clone().unwrap_or_else(|| format!("msg_{}", idx));
                let tuple_key = (msg_id.clone(), req_id.clone());

                // Token deduplication logic
                if seen_tuples.insert(tuple_key) {
                    if let Some(usage) = msg.usage {
                        let inp = usage.input_tokens.unwrap_or(0);
                        let outp = usage.output_tokens.unwrap_or(0);
                        let cc = usage.cache_creation_input_tokens.unwrap_or(0);
                        let cr = usage.cache_read_input_tokens.unwrap_or(0);

                        cumulative_input_tokens += inp;
                        cumulative_output_tokens += outp;
                        cache_creation_tokens += cc;
                        cache_read_tokens += cr;
                        latest_window_tokens = inp + outp + cc + cr;
                    }
                }

                let role = match msg.role.as_deref() {
                    Some("user") => NodeRole::User,
                    Some("assistant") => NodeRole::Assistant,
                    Some("system") => NodeRole::System,
                    _ => NodeRole::Assistant,
                };

                let mut blocks = Vec::new();
                if let Some(c_val) = msg.content {
                    if let Some(text) = c_val.as_str() {
                        blocks.push(ContentBlock::text(text));
                        if role == NodeRole::User && first_user_prompt.is_none() {
                            first_user_prompt = Some(text.to_string());
                        }
                    } else if let Some(arr) = c_val.as_array() {
                        for item in arr {
                            let item_type = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
                            match item_type {
                                "text" => {
                                    if let Some(t) = item.get("text").and_then(|s| s.as_str()) {
                                        blocks.push(ContentBlock::text(t));
                                        if role == NodeRole::User && first_user_prompt.is_none() {
                                            first_user_prompt = Some(t.to_string());
                                        }
                                    }
                                }
                                "tool_use" => {
                                    let id = item.get("id").and_then(|s| s.as_str()).unwrap_or("");
                                    let name = item.get("name").and_then(|s| s.as_str()).unwrap_or("");
                                    let input = item.get("input").cloned().unwrap_or(serde_json::Value::Null);
                                    blocks.push(ContentBlock::tool_use(id, name, input));
                                }
                                _ => {}
                            }
                        }
                    }
                }

                if blocks.is_empty() {
                    blocks.push(ContentBlock::text(""));
                }

                let node_id = format!("node_claude_{}_{}", native_id, idx);
                let mut node = UirNode::new(
                    &node_id,
                    &session_id,
                    prev_node_id.clone(),
                    role,
                    blocks,
                );
                node.api_message_id = Some(msg_id);
                node.model = msg.model;
                if let Some(ts) = entry.timestamp {
                    node.timestamp = ts;
                }

                prev_node_id = Some(node_id);
                nodes.push(node);
            } else if entry_type == "tool_result" || entry.tool_use_id.is_some() {
                let call_id = entry.tool_use_id.unwrap_or_else(|| format!("tu_{}", idx));
                let content_str = if let Some(c) = entry.content {
                    if let Some(s) = c.as_str() {
                        s.to_string()
                    } else {
                        serde_json::to_string(&c).unwrap_or_default()
                    }
                } else {
                    String::new()
                };

                let node_id = format!("node_claude_{}_{}", native_id, idx);
                let mut node = UirNode::new(
                    &node_id,
                    &session_id,
                    prev_node_id.clone(),
                    NodeRole::Tool,
                    vec![ContentBlock::tool_result(call_id, content_str, entry.is_error)],
                );
                if let Some(ts) = entry.timestamp {
                    node.timestamp = ts;
                }

                prev_node_id = Some(node_id);
                nodes.push(node);
            }
        }

        if let Some(prompt) = first_user_prompt {
            let title = if prompt.len() > 60 {
                format!("{}...", &prompt[..57])
            } else {
                prompt
            };
            session.title = Some(title);
        } else {
            session.title = Some(format!("Claude Code Session {}", native_id));
        }

        if let Some(ref last_id) = prev_node_id {
            session.active_head_node_id = Some(last_id.clone());
        }

        // Telemetry calculation
        let active_tokens = if latest_window_tokens > 0 {
            latest_window_tokens
        } else {
            cumulative_input_tokens + cumulative_output_tokens
        };

        let health_status = if active_tokens < 100_000 {
            HealthStatus::Light
        } else if active_tokens <= 500_000 {
            HealthStatus::Moderate
        } else {
            HealthStatus::Heavy
        };

        // Claude 3.5 Sonnet pricing: $3/M input, $15/M output, $3.75/M cache write, $0.30/M cache read
        let cost = (cumulative_input_tokens as f64 / 1_000_000.0) * 3.0
            + (cumulative_output_tokens as f64 / 1_000_000.0) * 15.0
            + (cache_creation_tokens as f64 / 1_000_000.0) * 3.75
            + (cache_read_tokens as f64 / 1_000_000.0) * 0.30;

        let mut telemetry = UirTelemetry::new(&session_id);
        telemetry.active_window_tokens = active_tokens;
        telemetry.cumulative_input_tokens = cumulative_input_tokens;
        telemetry.cumulative_output_tokens = cumulative_output_tokens;
        telemetry.cache_creation_tokens = cache_creation_tokens;
        telemetry.cache_read_tokens = cache_read_tokens;
        telemetry.estimated_cost_usd = (cost * 100.0).round() / 100.0;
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
    async fn test_claude_code_token_deduplication_invariant() {
        let temp_dir = std::env::temp_dir().join("test_claude_adapter");
        std::fs::create_dir_all(&temp_dir).unwrap();
        let session_file = temp_dir.join("claude_sess_01.jsonl");

        let mut file = File::create(&session_file).unwrap();

        // Line 1: User prompt
        writeln!(
            file,
            r#"{{"type":"user","message":{{"id":"msg_u1","role":"user","content":"Implement auth","usage":{{"input_tokens":500,"output_tokens":0}}}},"requestId":"req_1"}}"#
        )
        .unwrap();

        // Line 2: Assistant response (first chunk with token usage)
        writeln!(
            file,
            r#"{{"type":"assistant","message":{{"id":"msg_a1","role":"assistant","content":[{{"type":"text","text":"I will check files"}},{{"type":"tool_use","id":"tu_1","name":"glob","input":{{"pattern":"*.rs"}}}}],"usage":{{"input_tokens":1000,"output_tokens":200,"cache_creation_input_tokens":5000,"cache_read_input_tokens":10000}}}},"requestId":"req_2"}}"#
        )
        .unwrap();

        // Line 3: DUPLICATE chunk for msg_a1 / req_2 (which caused the 1.92x overcount bug)
        writeln!(
            file,
            r#"{{"type":"assistant","message":{{"id":"msg_a1","role":"assistant","content":[{{"type":"text","text":"I will check files"}}],"usage":{{"input_tokens":1000,"output_tokens":200,"cache_creation_input_tokens":5000,"cache_read_input_tokens":10000}}}},"requestId":"req_2"}}"#
        )
        .unwrap();

        // Line 4: Tool result
        writeln!(
            file,
            r#"{{"type":"tool_result","tool_use_id":"tu_1","content":"main.rs\nlib.rs","requestId":"req_3"}}"#
        )
        .unwrap();

        let adapter = ClaudeCodeAdapter::new();

        // 1. Discovery
        let discovered = adapter.discover_sessions(&[&temp_dir]).unwrap();
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].native_id, "claude_sess_01");

        // 2. Parse
        let parsed = adapter.parse_session(&session_file).await.unwrap();
        assert_eq!(parsed.session.native_session_id, "claude_sess_01");
        assert_eq!(parsed.session.title, Some("Implement auth".to_string()));

        // 3. Verify deduplication invariant:
        // Input tokens should be exactly 500 (user) + 1000 (assistant) = 1500 (NOT 2500)
        let telem = parsed.telemetry.expect("telemetry should be present");
        assert_eq!(telem.cumulative_input_tokens, 1500);
        assert_eq!(telem.cumulative_output_tokens, 200);
        assert_eq!(telem.cache_creation_tokens, 5000);
        assert_eq!(telem.cache_read_tokens, 10000);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
