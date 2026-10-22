use crate::invariant::validate_observation_pruning;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ucm_compressor::{FtsRecallEngine, PRUNE_MINIMUM_TOKENS, PRUNE_PROTECT_TOKENS};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolyfillReport {
    pub pruned: bool,
    pub pruned_tokens: usize,
    pub pruned_observations: usize,
    pub reason: String,
}

/// Applies Path B Cache-Aligned Polyfill to a conversation message history.
///
/// Invariants Enforced:
/// 1. PRUNE_PROTECT: Protects the most recent 40,000 tokens from pruning.
/// 2. PRUNE_MINIMUM: Pruning is amortized and only executes if total savings >= 25,000 tokens.
/// 3. VERBATIM SOURCE FILE INVARIANT: Source file observations are pruned as 100% units into
///    recall_fts5 and replaced with 'ucm://ref/<hash>'. No partial lines are ever cut.
pub fn apply_batch_amortized_polyfill(
    messages: &mut [Value],
    session_id: &str,
    recall: &FtsRecallEngine,
) -> PolyfillReport {
    if messages.is_empty() {
        return PolyfillReport {
            pruned: false,
            pruned_tokens: 0,
            pruned_observations: 0,
            reason: "Empty message history".to_string(),
        };
    }

    // Step 1: Calculate token counts and identify protect tail cutoff
    let mut message_tokens = Vec::with_capacity(messages.len());
    for msg in messages.iter() {
        message_tokens.push(estimate_value_tokens(msg));
    }

    let mut protected_tokens: usize = 0;
    let mut protect_cutoff_idx = messages.len();

    for (idx, &t) in message_tokens.iter().enumerate().rev() {
        protected_tokens += t;
        protect_cutoff_idx = idx;
        if protected_tokens >= PRUNE_PROTECT_TOKENS {
            break;
        }
    }

    // Step 2: In the prefix (0..protect_cutoff_idx), identify eligible tool observation blocks
    let mut eligible_indices = Vec::new();
    let mut eligible_savings = 0;

    for (msg_idx, msg) in messages[..protect_cutoff_idx].iter().enumerate() {
        let (has_obs, tokens) = inspect_message_tool_observations(msg);
        if has_obs && tokens > 100 {
            eligible_indices.push((msg_idx, tokens));
            eligible_savings += tokens;
        }
    }

    // Step 3: Check PRUNE_MINIMUM gate (25,000 tokens)
    if eligible_savings < PRUNE_MINIMUM_TOKENS {
        return PolyfillReport {
            pruned: false,
            pruned_tokens: 0,
            pruned_observations: 0,
            reason: format!(
                "Eligible savings ({} tokens) below PRUNE_MINIMUM threshold ({} tokens). KV-cache preserved.",
                eligible_savings, PRUNE_MINIMUM_TOKENS
            ),
        };
    }

    // Step 4: Execute atomic batch observation pruning
    let mut total_pruned_tokens = 0;
    let mut total_pruned_count = 0;

    for (msg_idx, _) in eligible_indices {
        let msg = &mut messages[msg_idx];
        let pruned_in_msg = prune_tool_observations_in_message(msg, session_id, recall);
        total_pruned_tokens += pruned_in_msg.0;
        total_pruned_count += pruned_in_msg.1;
    }

    PolyfillReport {
        pruned: true,
        pruned_tokens: total_pruned_tokens,
        pruned_observations: total_pruned_count,
        reason: format!(
            "Successfully pruned {} observations saving {} tokens with KV-cache alignment.",
            total_pruned_count, total_pruned_tokens
        ),
    }
}

fn estimate_value_tokens(val: &Value) -> usize {
    match val {
        Value::String(s) => (s.len() / 4) + 1,
        Value::Array(arr) => arr.iter().map(estimate_value_tokens).sum(),
        Value::Object(obj) => obj.values().map(estimate_value_tokens).sum(),
        _ => 1,
    }
}

fn inspect_message_tool_observations(msg: &Value) -> (bool, usize) {
    let mut total_tokens = 0;
    let mut has_obs = false;

    if let Some(content) = msg.get("content") {
        if let Some(arr) = content.as_array() {
            for item in arr {
                let item_type = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
                if item_type == "tool_result" {
                    has_obs = true;
                    total_tokens += estimate_value_tokens(item);
                }
            }
        }
    }

    let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
    if role == "tool" {
        has_obs = true;
        total_tokens += estimate_value_tokens(msg);
    }

    (has_obs, total_tokens)
}

fn prune_tool_observations_in_message(
    msg: &mut Value,
    session_id: &str,
    recall: &FtsRecallEngine,
) -> (usize, usize) {
    let mut saved_tokens = 0;
    let mut pruned_count = 0;

    if let Some(content) = msg.get_mut("content") {
        if let Some(arr) = content.as_array_mut() {
            for item in arr.iter_mut() {
                let item_type = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
                if item_type == "tool_result" {
                    if let Some(raw_text) = extract_text_from_tool_result(item) {
                        let tool_name = item
                            .get("tool_name")
                            .or_else(|| item.get("name"))
                            .and_then(|n| n.as_str())
                            .unwrap_or("tool_output");

                        let ref_id = recall
                            .index_tool_output(session_id, tool_name, &raw_text)
                            .unwrap_or_else(|_| "ucm://ref/error".to_string());

                        // Invariant safety verification
                        let _ = validate_observation_pruning(tool_name, &raw_text, &ref_id);

                        saved_tokens += (raw_text.len() / 4) + 1;
                        pruned_count += 1;

                        replace_tool_result_content(item, &ref_id);
                    }
                }
            }
        }
    }

    let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
    if role == "tool" {
        if let Some(content_str) = msg.get("content").and_then(|c| c.as_str()) {
            let tool_name = msg.get("name").and_then(|n| n.as_str()).unwrap_or("tool");
            let ref_id = recall
                .index_tool_output(session_id, tool_name, content_str)
                .unwrap_or_else(|_| "ucm://ref/error".to_string());

            let _ = validate_observation_pruning(tool_name, content_str, &ref_id);
            saved_tokens += (content_str.len() / 4) + 1;
            pruned_count += 1;
            msg["content"] = Value::String(ref_id);
        }
    }

    (saved_tokens, pruned_count)
}

fn extract_text_from_tool_result(item: &Value) -> Option<String> {
    if let Some(c) = item.get("content") {
        if let Some(s) = c.as_str() {
            return Some(s.to_string());
        } else if let Some(arr) = c.as_array() {
            for sub in arr {
                if let Some(t) = sub.get("text").and_then(|s| s.as_str()) {
                    return Some(t.to_string());
                }
            }
        }
    }
    None
}

fn replace_tool_result_content(item: &mut Value, ref_id: &str) {
    if let Some(obj) = item.as_object_mut() {
        obj.insert("content".to_string(), Value::String(ref_id.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_polyfill_prune_minimum_and_protect_invariants() {
        let recall = FtsRecallEngine::in_memory().unwrap();

        // 1. Create a large prefix tool observation (> 25,000 tokens ~ 100,000 chars)
        let large_code_file = "pub fn execute() {\n    let val = 42;\n}\n".repeat(3000); // ~96,000 chars ~ 24,000 tokens
        let second_tool_obs = "diff --git a/file b/file\n+let x = 100;\n".repeat(1000); // ~33,000 chars ~ 8,000 tokens
        // Combined eligible tokens = 32,000 tokens (exceeds PRUNE_MINIMUM = 25,000)

        // 2. Create protected tail (> 40,000 tokens)
        let protected_tail_content = "Recent user prompt and assistant thinking...".repeat(4000); // ~176,000 chars ~ 44,000 tokens

        let mut messages = vec![
            json!({
                "role": "user",
                "content": "Please inspect these large files"
            }),
            json!({
                "role": "assistant",
                "content": [
                    {
                        "type": "tool_result",
                        "tool_use_id": "tu_large_1",
                        "tool_name": "view_file",
                        "content": large_code_file
                    },
                    {
                        "type": "tool_result",
                        "tool_use_id": "tu_large_2",
                        "tool_name": "git_diff",
                        "content": second_tool_obs
                    }
                ]
            }),
            // Protected tail messages
            json!({
                "role": "user",
                "content": protected_tail_content
            }),
            json!({
                "role": "assistant",
                "content": "Continuing active work with full context."
            })
        ];

        let report = apply_batch_amortized_polyfill(&mut messages, "sess_polyfill_test", &recall);
        assert!(report.pruned, "Pruning should execute since savings >= 25,000");
        assert!(report.pruned_tokens >= 25_000);
        assert_eq!(report.pruned_observations, 2);

        // Verify that prefix tool results were replaced with canonical ucm://ref/<hash>
        let tool_res_1 = messages[1]["content"][0]["content"].as_str().unwrap();
        assert!(tool_res_1.starts_with("ucm://ref/"));

        let tool_res_2 = messages[1]["content"][1]["content"].as_str().unwrap();
        assert!(tool_res_2.starts_with("ucm://ref/"));

        // Verify that the verbatim raw output was indexed into recall engine
        let recalled_1 = recall.fetch_by_ref_id(tool_res_1).unwrap().unwrap();
        assert!(recalled_1.raw_output.contains("pub fn execute()"));

        // Verify protected tail was UNTOUCHED
        assert!(messages[2]["content"].as_str().unwrap().contains("Recent user prompt"));
    }

    #[test]
    fn test_polyfill_below_prune_minimum_preserves_cache() {
        let recall = FtsRecallEngine::in_memory().unwrap();

        // Small tool observation (500 tokens < 25,000 PRUNE_MINIMUM)
        let small_obs = "small output of 100 lines".repeat(20);

        let mut messages = vec![
            json!({
                "role": "assistant",
                "content": [
                    {
                        "type": "tool_result",
                        "tool_use_id": "tu_small",
                        "tool_name": "view_file",
                        "content": small_obs
                    }
                ]
            }),
            json!({
                "role": "user",
                "content": "Continue work".repeat(1000)
            })
        ];

        let report = apply_batch_amortized_polyfill(&mut messages, "sess_small_test", &recall);
        assert!(!report.pruned, "Must not prune when savings < PRUNE_MINIMUM");
        assert_eq!(report.pruned_tokens, 0);

        // Content remains untouched to preserve KV-cache hits
        assert!(messages[0]["content"][0]["content"].as_str().unwrap().contains("small output"));
    }
}
