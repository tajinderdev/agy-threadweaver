use crate::polyfill::{apply_batch_amortized_polyfill, PolyfillReport};
use serde_json::Value;
use ucm_compressor::FtsRecallEngine;

/// Transforms an inbound OpenAI Chat Completions payload using Path B Cache-Aligned Polyfill
pub fn transform_openai_payload(
    payload: &mut Value,
    session_id: &str,
    recall: &FtsRecallEngine,
) -> PolyfillReport {
    if let Some(messages) = payload.get_mut("messages").and_then(|m| m.as_array_mut()) {
        apply_batch_amortized_polyfill(messages, session_id, recall)
    } else {
        PolyfillReport {
            pruned: false,
            pruned_tokens: 0,
            pruned_observations: 0,
            reason: "No messages array in OpenAI payload".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_transform_openai_payload() {
        let recall = FtsRecallEngine::in_memory().unwrap();
        let mut req = json!({
            "model": "gpt-4o",
            "messages": [
                { "role": "user", "content": "Hello" }
            ]
        });

        let report = transform_openai_payload(&mut req, "test_openai_sess", &recall);
        assert!(!report.pruned);
    }
}
