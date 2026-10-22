pub mod anthropic;
pub mod invariant;
pub mod openai;
pub mod polyfill;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse,
    },
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio_stream::StreamExt;
use ucm_compressor::FtsRecallEngine;
use ucm_uir::{
    ContentBlock, HealthStatus, OutboundState, UirNode, UirSession, UirStore, UirTelemetry,
};

pub const DEFAULT_PROXY_PORT: u16 = 43110;

pub fn default_proxy_addr() -> std::net::SocketAddr {
    std::net::SocketAddr::from(([127, 0, 0, 1], DEFAULT_PROXY_PORT))
}

#[derive(Clone)]
pub struct ProxyState {
    pub store: UirStore,
    pub recall: FtsRecallEngine,
}

pub fn create_proxy_router(store: UirStore, recall: FtsRecallEngine) -> Router {
    let state = Arc::new(ProxyState { store, recall });

    Router::new()
        .route("/health", get(health_handler))
        .route("/status", get(status_handler))
        .route("/v1/messages", post(anthropic_messages_handler))
        .route("/v1/anthropic/messages", post(anthropic_messages_handler))
        .route("/v1/chat/completions", post(openai_completions_handler))
        // Sessions & Context Surgery API
        .route("/v1/sessions", get(list_sessions_handler).post(create_session_handler))
        .route("/v1/sessions/:session_id", get(get_session_handler))
        .route("/v1/sessions/:session_id/trail", get(get_session_trail_handler))
        .route(
            "/v1/sessions/:session_id/nodes",
            get(get_session_nodes_handler).post(insert_nodes_handler),
        )
        .route("/v1/surgery/mask", post(surgery_mask_handler))
        .route("/v1/surgery/edit", post(surgery_edit_handler))
        .route("/v1/surgery/rewind", post(surgery_rewind_handler))
        // Real-time Telemetry & Health Badging
        .route("/v1/telemetry", get(telemetry_summary_handler))
        .route(
            "/v1/telemetry/:session_id",
            get(session_telemetry_handler).post(update_session_telemetry_handler),
        )
        .route("/v1/telemetry/sse", get(sse_telemetry_handler))
        .with_state(state)
}

async fn health_handler() -> impl IntoResponse {
    Json(json!({
        "status": "healthy",
        "service": "ucm-proxy",
        "version": env!("CARGO_PKG_VERSION")
    }))
}

async fn status_handler(State(state): State<Arc<ProxyState>>) -> impl IntoResponse {
    let db_ok = state.store.check_health().is_ok();
    Json(json!({
        "running": true,
        "pid": std::process::id(),
        "database_healthy": db_ok,
        "port": DEFAULT_PROXY_PORT,
        "version": env!("CARGO_PKG_VERSION")
    }))
}

async fn anthropic_messages_handler(
    State(state): State<Arc<ProxyState>>,
    Json(mut payload): Json<Value>,
) -> Result<Json<Value>, (StatusCode, String)> {
    // Determine whether to apply Path A (Native Context Management) or Path B (Polyfill)
    let is_anthropic_native = payload
        .get("model")
        .and_then(|m| m.as_str())
        .map(|m| m.contains("claude"))
        .unwrap_or(true);

    if is_anthropic_native {
        // Path A: Server-side context_management injection
        anthropic::inject_native_context_management(&mut payload);
        Ok(Json(json!({
            "status": "injected_path_a",
            "payload": payload
        })))
    } else {
        // Path B: Gateway polyfill
        if let Some(messages) = payload.get_mut("messages").and_then(|m| m.as_array_mut()) {
            let session_id = "proxy_session_default";
            let report = polyfill::apply_batch_amortized_polyfill(messages, session_id, &state.recall);
            Ok(Json(json!({
                "status": "applied_path_b",
                "report": report,
                "payload": payload
            })))
        } else {
            Ok(Json(payload))
        }
    }
}

async fn openai_completions_handler(
    State(state): State<Arc<ProxyState>>,
    Json(mut payload): Json<Value>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let session_id = "proxy_openai_default";
    let report = openai::transform_openai_payload(&mut payload, session_id, &state.recall);

    Ok(Json(json!({
        "status": "applied_path_b_openai",
        "report": report,
        "payload": payload
    })))
}

// ==================== Context Surgery & Sessions API Handlers ====================

#[derive(Debug, Deserialize)]
pub struct ListSessionsQuery {
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub cwd_hash: Option<String>,
}

async fn list_sessions_handler(
    State(state): State<Arc<ProxyState>>,
    Query(query): Query<ListSessionsQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let limit = query.limit.unwrap_or(50);
    let offset = query.offset.unwrap_or(0);

    let sessions = if let Some(hash) = &query.cwd_hash {
        state
            .store
            .list_sessions_by_cwd_hash(hash)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    } else {
        state
            .store
            .list_sessions(limit, offset)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    };

    let mut sessions_with_meta = Vec::new();
    for s in sessions {
        let telemetry = state.store.get_telemetry(&s.session_id).ok().flatten();
        sessions_with_meta.push(json!({
            "session": s,
            "telemetry": telemetry
        }));
    }

    Ok(Json(json!({ "sessions": sessions_with_meta })))
}

async fn create_session_handler(
    State(state): State<Arc<ProxyState>>,
    Json(session): Json<UirSession>,
) -> Result<Json<Value>, (StatusCode, String)> {
    state
        .store
        .upsert_session(&session)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "success": true,
        "session_id": session.session_id
    })))
}

async fn get_session_handler(
    State(state): State<Arc<ProxyState>>,
    Path(session_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let session = state
        .store
        .get_session(&session_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Session not found".to_string()))?;

    let telemetry = state.store.get_telemetry(&session_id).ok().flatten();
    let nodes = state.store.get_session_nodes(&session_id).unwrap_or_default();

    Ok(Json(json!({
        "session": session,
        "telemetry": telemetry,
        "node_count": nodes.len()
    })))
}

async fn get_session_trail_handler(
    State(state): State<Arc<ProxyState>>,
    Path(session_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let trail = state
        .store
        .get_active_thread(&session_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "session_id": session_id,
        "trail": trail,
        "count": trail.len()
    })))
}

async fn get_session_nodes_handler(
    State(state): State<Arc<ProxyState>>,
    Path(session_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let nodes = state
        .store
        .get_session_nodes(&session_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "session_id": session_id,
        "nodes": nodes,
        "count": nodes.len()
    })))
}

async fn insert_nodes_handler(
    State(state): State<Arc<ProxyState>>,
    Path(session_id): Path<String>,
    Json(nodes): Json<Vec<UirNode>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let count = nodes.len();
    state
        .store
        .insert_nodes_batch(&nodes)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "success": true,
        "session_id": session_id,
        "inserted_count": count
    })))
}

#[derive(Debug, Deserialize)]
pub struct MaskRequest {
    pub node_id: String,
    pub masked: bool,
}

async fn surgery_mask_handler(
    State(state): State<Arc<ProxyState>>,
    Json(req): Json<MaskRequest>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let outbound = if req.masked {
        OutboundState::Masked
    } else {
        OutboundState::Unmodified
    };

    state
        .store
        .update_node_outbound_state(&req.node_id, outbound)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "success": true,
        "node_id": req.node_id,
        "outbound_state": outbound.as_str()
    })))
}

#[derive(Debug, Deserialize)]
pub struct EditRequest {
    pub node_id: String,
    pub text: Option<String>,
    pub content_blocks: Option<Vec<ContentBlock>>,
}

async fn surgery_edit_handler(
    State(state): State<Arc<ProxyState>>,
    Json(req): Json<EditRequest>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let blocks = if let Some(b) = req.content_blocks {
        b
    } else if let Some(t) = req.text {
        vec![ContentBlock::text(t)]
    } else {
        return Err((StatusCode::BAD_REQUEST, "Missing text or content_blocks".to_string()));
    };

    state
        .store
        .update_node_content_blocks(&req.node_id, &blocks)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    state
        .store
        .update_node_outbound_state(&req.node_id, OutboundState::Edited)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "success": true,
        "node_id": req.node_id,
        "outbound_state": "EDITED",
        "content_blocks": blocks
    })))
}

#[derive(Debug, Deserialize)]
pub struct RewindRequest {
    pub session_id: String,
    pub node_id: String,
}

async fn surgery_rewind_handler(
    State(state): State<Arc<ProxyState>>,
    Json(req): Json<RewindRequest>,
) -> Result<Json<Value>, (StatusCode, String)> {
    state
        .store
        .update_active_head(&req.session_id, &req.node_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "success": true,
        "session_id": req.session_id,
        "active_head_node_id": req.node_id
    })))
}

// ==================== Telemetry Handlers ====================

async fn telemetry_summary_handler(
    State(state): State<Arc<ProxyState>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let sessions = state
        .store
        .list_sessions(20, 0)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut summary = Vec::new();
    for s in sessions {
        let tel = state.store.get_telemetry(&s.session_id).ok().flatten();
        summary.push(json!({
            "session_id": s.session_id,
            "title": s.title,
            "agent_backend": s.agent_backend,
            "telemetry": tel
        }));
    }

    Ok(Json(json!({ "telemetry_summary": summary })))
}

async fn session_telemetry_handler(
    State(state): State<Arc<ProxyState>>,
    Path(session_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    if let Ok(Some(tel)) = state.store.get_telemetry(&session_id) {
        return Ok(Json(json!({ "telemetry": tel })));
    }

    // Dynamic fallback: estimate tokens from session nodes
    let nodes = state.store.get_session_nodes(&session_id).unwrap_or_default();
    let mut total_chars = 0;
    for n in &nodes {
        for b in &n.content_blocks {
            match b {
                ContentBlock::Text { text } => total_chars += text.len(),
                ContentBlock::ToolResult { content, .. } => total_chars += content.len(),
                ContentBlock::ToolUse { input, .. } => total_chars += input.to_string().len(),
                _ => total_chars += 50,
            }
        }
    }

    let approx_tokens = (total_chars / 4) as i64;
    let health = if approx_tokens < 30_000 {
        HealthStatus::Light
    } else if approx_tokens < 80_000 {
        HealthStatus::Moderate
    } else {
        HealthStatus::Heavy
    };

    let tel = UirTelemetry {
        session_id: session_id.clone(),
        active_window_tokens: approx_tokens,
        cumulative_input_tokens: approx_tokens,
        cumulative_output_tokens: (approx_tokens / 5).max(10),
        cache_creation_tokens: 0,
        cache_read_tokens: 0,
        estimated_cost_usd: (approx_tokens as f64) * 0.000003,
        health_status: health,
    };

    Ok(Json(json!({ "telemetry": tel })))
}

async fn update_session_telemetry_handler(
    State(state): State<Arc<ProxyState>>,
    Path(session_id): Path<String>,
    Json(mut telemetry): Json<UirTelemetry>,
) -> Result<Json<Value>, (StatusCode, String)> {
    telemetry.session_id = session_id;
    state
        .store
        .upsert_telemetry(&telemetry)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "success": true,
        "telemetry": telemetry
    })))
}

async fn sse_telemetry_handler(
    State(state): State<Arc<ProxyState>>,
) -> Sse<impl tokio_stream::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let interval = tokio::time::interval(Duration::from_secs(2));
    let stream = tokio_stream::wrappers::IntervalStream::new(interval).map(move |_| {
        let sessions = state.store.list_sessions(10, 0).unwrap_or_default();
        let mut list = Vec::new();
        for s in &sessions {
            let tel = state.store.get_telemetry(&s.session_id).ok().flatten();
            list.push(json!({
                "session_id": s.session_id,
                "title": s.title,
                "active_head": s.active_head_node_id,
                "telemetry": tel,
            }));
        }

        let now_millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        let data = json!({
            "timestamp": now_millis,
            "sessions": list
        })
        .to_string();

        Ok(Event::default().event("telemetry").data(data))
    });

    Sse::new(stream).keep_alive(KeepAlive::default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;
    use ucm_uir::NodeRole;

    #[tokio::test]
    async fn test_proxy_gateway_routes() {
        let store = UirStore::in_memory().unwrap();
        let recall = FtsRecallEngine::in_memory().unwrap();
        let app = create_proxy_router(store, recall);

        // 1. Health route
        let req = Request::builder()
            .uri("/health")
            .body(Body::empty())
            .unwrap();

        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 2. Anthropic Path A injection route
        let payload = json!({
            "model": "claude-3-5-sonnet-20241022",
            "messages": [
                { "role": "user", "content": "Hello" }
            ]
        });

        let req = Request::builder()
            .method("POST")
            .uri("/v1/messages")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&payload).unwrap()))
            .unwrap();

        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_context_surgery_api_routes() {
        let store = UirStore::in_memory().unwrap();
        let recall = FtsRecallEngine::in_memory().unwrap();

        // Seed a test session
        let sess = UirSession::new("test_sess_s4", "native_s4", "antigravity", "adapter_v1", "/workspace");
        store.upsert_session(&sess).unwrap();

        let n1 = UirNode::new(
            "node_1",
            "test_sess_s4",
            None,
            NodeRole::User,
            vec![ContentBlock::text("Initial user prompt")],
        );
        let n2 = UirNode::new(
            "node_2",
            "test_sess_s4",
            Some("node_1".to_string()),
            NodeRole::Assistant,
            vec![ContentBlock::text("Agent initial response")],
        );
        store.insert_nodes_batch(&[n1, n2]).unwrap();
        store.update_active_head("test_sess_s4", "node_2").unwrap();

        let app = create_proxy_router(store.clone(), recall);

        // 1. Get session trail
        let req = Request::builder()
            .uri("/v1/sessions/test_sess_s4/trail")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 2. Surgery: Mask node_1
        let mask_payload = json!({ "node_id": "node_1", "masked": true });
        let req = Request::builder()
            .method("POST")
            .uri("/v1/surgery/mask")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&mask_payload).unwrap()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let node = store.get_node("node_1").unwrap().unwrap();
        assert_eq!(node.outbound_state, OutboundState::Masked);

        // 3. Surgery: Edit node_2 prompt
        let edit_payload = json!({ "node_id": "node_2", "text": "Edited surgical prompt" });
        let req = Request::builder()
            .method("POST")
            .uri("/v1/surgery/edit")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&edit_payload).unwrap()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let edited_node = store.get_node("node_2").unwrap().unwrap();
        assert_eq!(edited_node.outbound_state, OutboundState::Edited);
        match &edited_node.content_blocks[0] {
            ContentBlock::Text { text } => assert_eq!(text, "Edited surgical prompt"),
            _ => panic!("Expected Text block"),
        }

        // 4. Surgery: Rewind active head to node_1
        let rewind_payload = json!({ "session_id": "test_sess_s4", "node_id": "node_1" });
        let req = Request::builder()
            .method("POST")
            .uri("/v1/surgery/rewind")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&rewind_payload).unwrap()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let refreshed_sess = store.get_session("test_sess_s4").unwrap().unwrap();
        assert_eq!(refreshed_sess.active_head_node_id.as_deref(), Some("node_1"));

        // 5. Telemetry endpoint
        let req = Request::builder()
            .uri("/v1/telemetry/test_sess_s4")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
}
