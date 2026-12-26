use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    Json,
};
use futures::{stream, StreamExt};
use serde_json::json;

use crate::models::{
    AiPluginStatus, AiSessionState, AiStatusResponse, ApiResponse, ResolveAiApprovalRequest,
    SaveAiKeyRequest, SaveAiKeyResponse, SendAiMessageRequest,
};
use crate::responses::{status_error, success, success_no_data, HandlerResult};
use crate::services::ai::secret;
use crate::state::AppState;

pub async fn get_ai_status(
    State(state): State<Arc<AppState>>,
) -> Json<ApiResponse<AiStatusResponse>> {
    let key = secret::key_status(&state.runtime_paths.ai_secret).await;
    let plugin = state
        .ai
        .plugin
        .status(&state.runtime_paths.ai_plugin_dir)
        .await;
    let process_running = state.ai.supervisor.is_process_running();
    let active_turn = state.ai.supervisor.is_active_turn();

    success(
        "AI status loaded",
        AiStatusResponse {
            key,
            plugin,
            process_running,
            active_turn,
        },
    )
}

pub async fn save_ai_key(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SaveAiKeyRequest>,
) -> HandlerResult<SaveAiKeyResponse> {
    let normalized = secret::validate_api_key_format(&req.api_key)
        .map_err(|msg| status_error(StatusCode::BAD_REQUEST, msg))?;

    if req.verify {
        let base_url = state.ai.supervisor.deepseek_base_url();
        secret::verify_deepseek_key(&state.http_client, &normalized, &base_url)
            .await
            .map_err(|msg| status_error(StatusCode::BAD_REQUEST, msg))?;
    }

    let masked_key = secret::save_api_key(&state.runtime_paths.ai_secret, &normalized)
        .await
        .map_err(|err| status_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;

    if !state.ai.supervisor.is_active_turn() {
        state.ai.supervisor.stop_companion().await;
    }

    Ok(success(
        "DeepSeek API Key 已安全保存",
        SaveAiKeyResponse {
            configured: true,
            masked_key,
            verified: req.verify,
        },
    ))
}

pub async fn delete_ai_key(State(state): State<Arc<AppState>>) -> HandlerResult {
    state.ai.supervisor.stop_companion().await;
    secret::delete_api_key(&state.runtime_paths.ai_secret)
        .await
        .map_err(|err| status_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    Ok(success_no_data("DeepSeek API Key 已清除"))
}

pub async fn install_ai_plugin(
    State(state): State<Arc<AppState>>,
) -> HandlerResult<AiPluginStatus> {
    state.ai.supervisor.stop_companion().await;
    let status = state
        .ai
        .plugin
        .install(&state.http_client, &state.runtime_paths.ai_plugin_dir)
        .await
        .map_err(|(code, msg)| {
            let http_status = match code.as_str() {
                "insufficient_disk_space" | "unsupported_platform" => StatusCode::BAD_REQUEST,
                "release_not_found" => StatusCode::NOT_FOUND,
                "network_error" => StatusCode::BAD_GATEWAY,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            status_error(http_status, msg)
        })?;
    Ok(success("AI 伴生引擎安装完成", status))
}

pub async fn uninstall_ai_plugin(
    State(state): State<Arc<AppState>>,
) -> HandlerResult<AiPluginStatus> {
    state.ai.supervisor.stop_companion().await;
    let status = state
        .ai
        .plugin
        .uninstall(&state.runtime_paths.ai_plugin_dir)
        .await
        .map_err(|err| status_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    Ok(success("AI 伴生引擎已卸载", status))
}

pub async fn get_ai_session(State(state): State<Arc<AppState>>) -> HandlerResult<AiSessionState> {
    let session = state
        .ai
        .supervisor
        .get_session(&state)
        .await
        .map_err(|msg| status_error(StatusCode::BAD_GATEWAY, msg))?;
    Ok(success("AI session loaded", session))
}

pub async fn send_ai_message(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SendAiMessageRequest>,
) -> HandlerResult<AiSessionState> {
    let session = state
        .ai
        .supervisor
        .send_message(&state, req)
        .await
        .map_err(|msg| status_error(StatusCode::BAD_REQUEST, msg))?;
    Ok(success("Message accepted", session))
}

pub async fn resolve_ai_approval(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ResolveAiApprovalRequest>,
) -> HandlerResult<AiSessionState> {
    let session = state
        .ai
        .supervisor
        .resolve_approval(&state, req)
        .await
        .map_err(|msg| status_error(StatusCode::BAD_REQUEST, msg))?;
    Ok(success("Approval processed", session))
}

pub async fn stop_ai_turn(State(state): State<Arc<AppState>>) -> HandlerResult {
    state
        .ai
        .supervisor
        .stop_turn()
        .await
        .map_err(|msg| status_error(StatusCode::INTERNAL_SERVER_ERROR, msg))?;
    Ok(success_no_data("已请求停止当前回合"))
}

pub async fn clear_ai_session(State(state): State<Arc<AppState>>) -> HandlerResult<AiSessionState> {
    let session = state
        .ai
        .supervisor
        .clear_session(&state)
        .await
        .map_err(|msg| status_error(StatusCode::INTERNAL_SERVER_ERROR, msg))?;
    Ok(success("对话已清空", session))
}

pub async fn stream_ai_events(State(state): State<Arc<AppState>>) -> Response {
    let rx = state.ai.supervisor.subscribe_events();
    let initial = json!({
        "type": "connected",
        "process_running": state.ai.supervisor.is_process_running(),
        "active_turn": state.ai.supervisor.is_active_turn(),
    })
    .to_string();

    let event_stream = stream::unfold(
        (Some(initial), rx),
        |(mut pending_initial, mut receiver)| async move {
            if let Some(first) = pending_initial.take() {
                return Some((
                    Ok::<Event, Infallible>(Event::default().data(first)),
                    (None, receiver),
                ));
            }
            match receiver.recv().await {
                Ok(payload) => Some((
                    Ok::<Event, Infallible>(Event::default().data(payload)),
                    (None, receiver),
                )),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    let resync = json!({
                        "type": "resync_required",
                        "skipped": skipped,
                    })
                    .to_string();
                    Some((
                        Ok::<Event, Infallible>(Event::default().data(resync)),
                        (None, receiver),
                    ))
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => None,
            }
        },
    );

    // Graceful HTTP shutdown waits for response bodies too. Do not keep the
    // server alive waiting for another broadcast from a stopped companion.
    let event_stream = event_stream.take_until(async move {
        state.lifecycle.wait_for_shutdown().await;
    });
    let sse = Sse::new(event_stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive"),
    );
    (
        [
            (header::CACHE_CONTROL, "no-cache"),
            (header::HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        sse,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use serde_json::json;
    use tower::ServiceExt;

    use crate::{
        models::Config,
        router::build_router,
        test_support::{empty_request, isolated_stopped_state, json_request, response_json},
    };

    #[tokio::test]
    async fn ai_status_key_and_session_routes_operate_hermetically() {
        let (_root, state) = isolated_stopped_state(Config::default());
        state
            .initializing
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let app = build_router(state.clone());

        // 1. Initial status: key not configured, plugin not installed, process idle
        let resp = app
            .clone()
            .oneshot(empty_request("GET", "/api/ai/status"))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let status_json = response_json(resp).await;
        assert_eq!(status_json["data"]["key"]["configured"], false);
        assert_eq!(status_json["data"]["plugin"]["state"], "not_installed");
        assert_eq!(status_json["data"]["process_running"], false);

        // 2. Save DeepSeek API key without network probe
        let resp = app
            .clone()
            .oneshot(json_request(
                "POST",
                "/api/ai/key",
                json!({ "api_key": "sk-deepseek-test-123456", "verify": false }),
            ))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let key_json = response_json(resp).await;
        assert_eq!(key_json["data"]["configured"], true);
        assert_eq!(key_json["data"]["masked_key"], "sk-****3456");

        // 3. Session returns default single continuous session without spawning companion
        let resp = app
            .clone()
            .oneshot(empty_request("GET", "/api/ai/session"))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let session_json = response_json(resp).await;
        assert_eq!(session_json["data"]["session_id"], "default");
        assert_eq!(session_json["data"]["messages"], json!([]));

        // 4. Verify=true probes configured DeepSeek base URL
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mock = tokio::spawn(async move {
            let router = axum::Router::new().route(
                "/models",
                axum::routing::get(|| async {
                    axum::Json(json!({"data":[{"id":"deepseek-flash"}]}))
                }),
            );
            axum::serve(listener, router).await.unwrap();
        });
        state
            .ai
            .supervisor
            .set_deepseek_base_url(format!("http://{addr}"));
        let verified_resp = app
            .clone()
            .oneshot(json_request(
                "POST",
                "/api/ai/key",
                json!({ "api_key": "sk-deepseek-verified-9999", "verify": true }),
            ))
            .await
            .unwrap();
        assert_eq!(verified_resp.status(), StatusCode::OK);
        mock.abort();

        // 5. Delete API key
        let resp = app
            .clone()
            .oneshot(empty_request("DELETE", "/api/ai/key"))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(!state.runtime_paths.ai_secret.exists());
    }
}
