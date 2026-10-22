use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NodeRole {
    User,
    Assistant,
    System,
    Tool,
}

impl NodeRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            NodeRole::User => "user",
            NodeRole::Assistant => "assistant",
            NodeRole::System => "system",
            NodeRole::Tool => "tool",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "user" => NodeRole::User,
            "assistant" => NodeRole::Assistant,
            "system" => NodeRole::System,
            "tool" => NodeRole::Tool,
            _ => NodeRole::User,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OutboundState {
    Unmodified,
    Masked,
    Edited,
    Pruned,
}

impl OutboundState {
    pub fn as_str(&self) -> &'static str {
        match self {
            OutboundState::Unmodified => "UNMODIFIED",
            OutboundState::Masked => "MASKED",
            OutboundState::Edited => "EDITED",
            OutboundState::Pruned => "PRUNED",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.to_ascii_uppercase().as_str() {
            "UNMODIFIED" => OutboundState::Unmodified,
            "MASKED" => OutboundState::Masked,
            "EDITED" => OutboundState::Edited,
            "PRUNED" => OutboundState::Pruned,
            _ => OutboundState::Unmodified,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HealthStatus {
    Light,
    Moderate,
    Heavy,
}

impl HealthStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            HealthStatus::Light => "LIGHT",
            HealthStatus::Moderate => "MODERATE",
            HealthStatus::Heavy => "HEAVY",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.to_ascii_uppercase().as_str() {
            "LIGHT" => HealthStatus::Light,
            "MODERATE" => HealthStatus::Moderate,
            "HEAVY" => HealthStatus::Heavy,
            _ => HealthStatus::Light,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        is_error: Option<bool>,
    },
    Image {
        media_type: String,
        data: String,
    },
    Ref {
        uri: String,
        preview: String,
    },
}

impl ContentBlock {
    pub fn text(text: impl Into<String>) -> Self {
        ContentBlock::Text { text: text.into() }
    }

    pub fn tool_use(id: impl Into<String>, name: impl Into<String>, input: serde_json::Value) -> Self {
        ContentBlock::ToolUse {
            id: id.into(),
            name: name.into(),
            input,
        }
    }

    pub fn tool_result(tool_use_id: impl Into<String>, content: impl Into<String>, is_error: Option<bool>) -> Self {
        ContentBlock::ToolResult {
            tool_use_id: tool_use_id.into(),
            content: content.into(),
            is_error,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UirSession {
    pub session_id: String,
    pub native_session_id: String,
    pub agent_backend: String,
    pub adapter_id: String,
    pub title: Option<String>,
    pub cwd: String,
    pub cwd_hash: String,
    pub git_repo: Option<String>,
    pub git_branch: Option<String>,
    pub active_head_node_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl UirSession {
    pub fn new(
        session_id: impl Into<String>,
        native_session_id: impl Into<String>,
        agent_backend: impl Into<String>,
        adapter_id: impl Into<String>,
        cwd: impl Into<String>,
    ) -> Self {
        let cwd_str = cwd.into();
        let cwd_hash = format!("{:016x}", calculate_hash(&cwd_str));
        let now = chrono::Utc::now().timestamp_millis();

        Self {
            session_id: session_id.into(),
            native_session_id: native_session_id.into(),
            agent_backend: agent_backend.into(),
            adapter_id: adapter_id.into(),
            title: None,
            cwd: cwd_str,
            cwd_hash,
            git_repo: None,
            git_branch: None,
            active_head_node_id: None,
            created_at: now,
            updated_at: now,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UirNode {
    pub node_id: String,
    pub session_id: String,
    pub parent_node_id: Option<String>,
    pub logical_parent_node_id: Option<String>,
    pub api_message_id: Option<String>,
    pub role: NodeRole,
    pub model: Option<String>,
    pub timestamp: i64,
    pub content_blocks: Vec<ContentBlock>,
    pub outbound_state: OutboundState,
}

impl UirNode {
    pub fn new(
        node_id: impl Into<String>,
        session_id: impl Into<String>,
        parent_node_id: Option<String>,
        role: NodeRole,
        content_blocks: Vec<ContentBlock>,
    ) -> Self {
        Self {
            node_id: node_id.into(),
            session_id: session_id.into(),
            parent_node_id,
            logical_parent_node_id: None,
            api_message_id: None,
            role,
            model: None,
            timestamp: chrono::Utc::now().timestamp_millis(),
            content_blocks,
            outbound_state: OutboundState::Unmodified,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UirTelemetry {
    pub session_id: String,
    pub active_window_tokens: i64,
    pub cumulative_input_tokens: i64,
    pub cumulative_output_tokens: i64,
    pub cache_creation_tokens: i64,
    pub cache_read_tokens: i64,
    pub estimated_cost_usd: f64,
    pub health_status: HealthStatus,
}

impl UirTelemetry {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            active_window_tokens: 0,
            cumulative_input_tokens: 0,
            cumulative_output_tokens: 0,
            cache_creation_tokens: 0,
            cache_read_tokens: 0,
            estimated_cost_usd: 0.0,
            health_status: HealthStatus::Light,
        }
    }
}

fn calculate_hash<T: std::hash::Hash>(t: &T) -> u64 {
    use std::hash::Hasher;
    let mut s = std::collections::hash_map::DefaultHasher::new();
    t.hash(&mut s);
    s.finish()
}
