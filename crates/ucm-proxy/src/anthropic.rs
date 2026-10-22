use serde_json::{json, Value};

pub const CONTEXT_MANAGEMENT_BETA: &str = "context-management-2025-06-27";

/// Injects Path A Anthropic server-side context management into the request payload.
/// Enforces Cache Protection Invariant:
/// - Injects `betas: ["context-management-2025-06-27"]`
/// - Injects `clear_thinking_20251015` (with `keep: "all"`) BEFORE `clear_tool_uses_20250919`
pub fn inject_native_context_management(payload: &mut Value) {
    if !payload.is_object() {
        return;
    }

    let obj = payload.as_object_mut().unwrap();

    // 1. Inject or merge betas
    if let Some(betas_val) = obj.get_mut("betas") {
        if let Some(betas_arr) = betas_val.as_array_mut() {
            let has_beta = betas_arr
                .iter()
                .any(|b| b.as_str() == Some(CONTEXT_MANAGEMENT_BETA));
            if !has_beta {
                betas_arr.push(json!(CONTEXT_MANAGEMENT_BETA));
            }
        }
    } else {
        obj.insert("betas".to_string(), json!([CONTEXT_MANAGEMENT_BETA]));
    }

    // 2. Inject context_management edits in strict cache-aligned order
    let context_management = json!({
        "edits": [
            {
                "type": "clear_thinking_20251015",
                "keep": "all"
            },
            {
                "type": "clear_tool_uses_20250919"
            }
        ]
    });

    obj.insert("context_management".to_string(), context_management);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_anthropic_path_a_injection() {
        let mut request = json!({
            "model": "claude-3-5-sonnet-20241022",
            "max_tokens": 8192,
            "messages": [
                { "role": "user", "content": "Hello" }
            ]
        });

        inject_native_context_management(&mut request);

        // Verify betas
        let betas = request["betas"].as_array().expect("betas must be array");
        assert!(betas.contains(&json!("context-management-2025-06-27")));

        // Verify edits order
        let edits = request["context_management"]["edits"]
            .as_array()
            .expect("edits must be array");
        assert_eq!(edits.len(), 2);
        assert_eq!(edits[0]["type"], "clear_thinking_20251015");
        assert_eq!(edits[0]["keep"], "all");
        assert_eq!(edits[1]["type"], "clear_tool_uses_20250919");
    }

    #[test]
    fn test_anthropic_betas_deduplication() {
        let mut request = json!({
            "betas": ["prompt-caching-2024-07-31", "context-management-2025-06-27"],
            "messages": []
        });

        inject_native_context_management(&mut request);

        let betas = request["betas"].as_array().unwrap();
        // Should not duplicate context-management-2025-06-27
        let count = betas
            .iter()
            .filter(|b| b.as_str() == Some("context-management-2025-06-27"))
            .count();
        assert_eq!(count, 1);
        assert_eq!(betas.len(), 2);
    }
}
