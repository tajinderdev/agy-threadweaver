pub mod tools;

use serde::{Deserialize, Serialize};
use serde_json::json;
use tools::{get_available_tools, handle_tool_call};
use ucm_compressor::FtsRecallEngine;
use ucm_uir::UirStore;

pub const MCP_SERVER_NAME: &str = "ucm-mcp";
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

#[derive(Debug, Clone, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<serde_json::Value>,
    pub method: String,
    #[serde(default)]
    pub params: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

#[derive(Clone)]
pub struct McpServer {
    store: UirStore,
    recall: FtsRecallEngine,
}

impl McpServer {
    pub fn new(store: UirStore, recall: FtsRecallEngine) -> Self {
        Self { store, recall }
    }

    pub fn process_message(&self, input: &str) -> Option<String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return None;
        }

        let request: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(req) => req,
            Err(e) => {
                let err_resp = JsonRpcResponse {
                    jsonrpc: "2.0",
                    id: None,
                    result: None,
                    error: Some(JsonRpcError {
                        code: -32700,
                        message: format!("Parse error: {}", e),
                        data: None,
                    }),
                };
                return Some(serde_json::to_string(&err_resp).unwrap());
            }
        };

        let id = request.id.clone();
        let method = request.method.as_str();
        let params = request.params.unwrap_or(serde_json::Value::Null);

        let response = match method {
            "initialize" => JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: Some(json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "serverInfo": {
                        "name": MCP_SERVER_NAME,
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "capabilities": {
                        "tools": {
                            "listChanged": false
                        }
                    }
                })),
                error: None,
            },
            "notifications/initialized" => {
                // Notifications do not receive a response in JSON-RPC
                return None;
            }
            "ping" => JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: Some(json!({})),
                error: None,
            },
            "tools/list" => {
                let tool_defs = get_available_tools();
                let tools_json: Vec<serde_json::Value> = tool_defs
                    .into_iter()
                    .map(|t| {
                        json!({
                            "name": t.name,
                            "description": t.description,
                            "inputSchema": t.input_schema
                        })
                    })
                    .collect();

                JsonRpcResponse {
                    jsonrpc: "2.0",
                    id,
                    result: Some(json!({ "tools": tools_json })),
                    error: None,
                }
            }
            "tools/call" => {
                let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let arguments = params.get("arguments").unwrap_or(&serde_json::Value::Null);

                match handle_tool_call(&self.store, &self.recall, tool_name, arguments) {
                    Ok(result) => JsonRpcResponse {
                        jsonrpc: "2.0",
                        id,
                        result: Some(serde_json::to_value(result).unwrap()),
                        error: None,
                    },
                    Err(e) => JsonRpcResponse {
                        jsonrpc: "2.0",
                        id,
                        result: None,
                        error: Some(JsonRpcError {
                            code: -32602,
                            message: format!("Invalid params or execution error: {}", e),
                            data: None,
                        }),
                    },
                }
            }
            unknown => JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: None,
                error: Some(JsonRpcError {
                    code: -32601,
                    message: format!("Method not found: '{}'", unknown),
                    data: None,
                }),
            },
        };

        Some(serde_json::to_string(&response).unwrap())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mcp_server_protocol_lifecycle() {
        let store = UirStore::in_memory().unwrap();
        let recall = FtsRecallEngine::in_memory().unwrap();
        let server = McpServer::new(store, recall);

        // 1. Initialize
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {}
        })
        .to_string();

        let resp_str = server.process_message(&init_req).expect("must produce response");
        let resp: serde_json::Value = serde_json::from_str(&resp_str).unwrap();
        assert_eq!(resp["id"], 1);
        assert_eq!(resp["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(resp["result"]["serverInfo"]["name"], "ucm-mcp");

        // 2. Tools List
        let list_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        })
        .to_string();

        let list_resp_str = server.process_message(&list_req).unwrap();
        let list_resp: serde_json::Value = serde_json::from_str(&list_resp_str).unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 3);
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"ucm_recall"));
        assert!(names.contains(&"ucm_cross_agent_search"));
        assert!(names.contains(&"ucm_compress"));

        // 3. Tool Call: ucm_cross_agent_search
        let call_search = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "ucm_cross_agent_search",
                "arguments": {
                    "query": "connection pool"
                }
            }
        })
        .to_string();

        let call_resp_str = server.process_message(&call_search).unwrap();
        let call_resp: serde_json::Value = serde_json::from_str(&call_resp_str).unwrap();
        assert_eq!(call_resp["id"], 3);
        assert!(call_resp["result"]["content"][0]["text"].as_str().unwrap().contains("No matches found"));
    }
}
