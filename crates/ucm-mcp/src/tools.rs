use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use ucm_compressor::{FtsRecallEngine, PRUNE_MINIMUM_TOKENS, PRUNE_PROTECT_TOKENS};
use ucm_uir::UirStore;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallResult {
    pub content: Vec<ToolContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ToolContent {
    #[serde(rename = "text")]
    Text { text: String },
}

pub fn get_available_tools() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: "ucm_recall".to_string(),
            description: "Recall a verbatim observation, source code file, or tool output previously compacted by UCM using its canonical ucm://ref/<hash> identifier.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "ref_id": {
                        "type": "string",
                        "description": "Canonical reference URI (e.g., 'ucm://ref/7f8a12bc09e1')"
                    }
                },
                "required": ["ref_id"]
            }),
        },
        ToolDefinition {
            name: "ucm_cross_agent_search".to_string(),
            description: "Search across all developer sessions (Antigravity, Cursor, Claude Code, OpenCode, Cline/Roo) using BM25 full-text recall.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Full-text search keywords or symbols to retrieve from past tool outputs"
                    },
                    "session_id": {
                        "type": "string",
                        "description": "Optional canonical session ID filter (e.g., 'uir_sess_...')"
                    },
                    "limit": {
                        "type": "number",
                        "description": "Maximum number of results to return (default: 10)"
                    }
                },
                "required": ["query"]
            }),
        },
        ToolDefinition {
            name: "ucm_compress".to_string(),
            description: "Analyze context health and compaction potential for a thread based on UCM KV-cache alignment rules.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Canonical session ID to evaluate"
                    },
                    "target_tokens": {
                        "type": "number",
                        "description": "Optional target token budget"
                    }
                },
                "required": ["session_id"]
            }),
        },
    ]
}

pub fn handle_tool_call(
    store: &UirStore,
    recall: &FtsRecallEngine,
    name: &str,
    arguments: &serde_json::Value,
) -> Result<ToolCallResult> {
    match name {
        "ucm_recall" => {
            let ref_id = arguments
                .get("ref_id")
                .and_then(|v| v.as_str())
                .context("Missing required argument 'ref_id'")?;

            match recall.fetch_by_ref_id(ref_id)? {
                Some(record) => Ok(ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!(
                            "=== Recalled Observation [{}] (Tool: {}) ===\n{}",
                            record.ref_id, record.tool_name, record.raw_output
                        ),
                    }],
                    is_error: None,
                }),
                None => Ok(ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!("Error: Reference '{}' not found in recall index.", ref_id),
                    }],
                    is_error: Some(true),
                }),
            }
        }
        "ucm_cross_agent_search" => {
            let query = arguments
                .get("query")
                .and_then(|v| v.as_str())
                .context("Missing required argument 'query'")?;

            let session_id = arguments.get("session_id").and_then(|v| v.as_str());
            let limit = arguments.get("limit").and_then(|v| v.as_u64()).unwrap_or(10) as usize;

            let matches = recall.search(query, session_id, limit)?;
            if matches.is_empty() {
                return Ok(ToolCallResult {
                    content: vec![ToolContent::Text {
                        text: format!("No matches found for query: '{}'", query),
                    }],
                    is_error: None,
                });
            }

            let mut out = format!("Found {} recall matches for '{}':\n\n", matches.len(), query);
            for (idx, m) in matches.iter().enumerate() {
                let preview = if m.raw_output.len() > 300 {
                    format!("{}...", &m.raw_output[..297])
                } else {
                    m.raw_output.clone()
                };
                out.push_str(&format!(
                    "{}. Ref: `{}` | Tool: `{}` | Session: `{}` | Score: {:.3}\n```\n{}\n```\n\n",
                    idx + 1,
                    m.ref_id,
                    m.tool_name,
                    m.session_id,
                    m.score,
                    preview
                ));
            }

            Ok(ToolCallResult {
                content: vec![ToolContent::Text { text: out }],
                is_error: None,
            })
        }
        "ucm_compress" => {
            let session_id = arguments
                .get("session_id")
                .and_then(|v| v.as_str())
                .context("Missing required argument 'session_id'")?;

            let session = match store.get_session(session_id)? {
                Some(s) => s,
                None => {
                    return Ok(ToolCallResult {
                        content: vec![ToolContent::Text {
                            text: format!("Session '{}' not found in UIR store.", session_id),
                        }],
                        is_error: Some(true),
                    });
                }
            };

            let telemetry = store.get_telemetry(session_id)?.unwrap_or_else(|| {
                ucm_uir::UirTelemetry::new(session_id)
            });

            let nodes = store.get_session_nodes(session_id)?;
            let total_nodes = nodes.len();
            let active_tokens = telemetry.active_window_tokens;

            let prune_eligible = active_tokens > (PRUNE_MINIMUM_TOKENS + PRUNE_PROTECT_TOKENS) as i64;
            let estimated_savings = if prune_eligible {
                active_tokens - PRUNE_PROTECT_TOKENS as i64
            } else {
                0
            };

            let report = format!(
                "=== Universal Context Manager Compaction Report ===\n\
                 Session ID:         {}\n\
                 Agent Backend:      {}\n\
                 Title:              {}\n\
                 Total DAG Nodes:    {}\n\
                 Active Window:      {} tokens\n\
                 Health Status:      {:?}\n\
                 Cache Minimum Gate: {} tokens (PRUNE_MINIMUM)\n\
                 Protected Tail:     {} tokens (PRUNE_PROTECT)\n\
                 Prune Eligible:     {}\n\
                 Estimated Savings:  {} tokens\n",
                session.session_id,
                session.agent_backend,
                session.title.unwrap_or_default(),
                total_nodes,
                active_tokens,
                telemetry.health_status,
                PRUNE_MINIMUM_TOKENS,
                PRUNE_PROTECT_TOKENS,
                if prune_eligible { "YES (Cache-Safe)" } else { "NO (Below Amortization Threshold)" },
                estimated_savings
            );

            Ok(ToolCallResult {
                content: vec![ToolContent::Text { text: report }],
                is_error: None,
            })
        }
        unknown => anyhow::bail!("Unknown MCP tool name: '{}'", unknown),
    }
}
