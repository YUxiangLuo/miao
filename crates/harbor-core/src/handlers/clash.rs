use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        OriginalUri, State,
    },
    http::{header, HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
};
use tokio::time::Duration;
use tracing::warn;

use crate::services::singbox::CLASH_API_BASE;
use crate::state::AppState;

fn clash_target_url(uri: &axum::http::Uri) -> String {
    let path_and_query = uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");
    let suffix = path_and_query
        .strip_prefix("/api/clash")
        .unwrap_or(path_and_query);
    let suffix = if suffix.is_empty() { "/" } else { suffix };
    format!("{CLASH_API_BASE}{suffix}")
}

pub async fn proxy_clash_http(
    State(state): State<Arc<AppState>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let target = clash_target_url(&uri);
    let reqwest_method = match reqwest::Method::from_bytes(method.as_str().as_bytes()) {
        Ok(method) => method,
        Err(_) => return StatusCode::METHOD_NOT_ALLOWED.into_response(),
    };

    let mut request = state
        .http_client
        .request(reqwest_method, target)
        .timeout(Duration::from_secs(10));

    if let Some(content_type) = headers.get(header::CONTENT_TYPE) {
        request = request.header(header::CONTENT_TYPE.as_str(), content_type);
    }
    if !body.is_empty() {
        request = request.body(body);
    }

    match request.send().await {
        Ok(response) => {
            let status =
                StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let content_type = response.headers().get(header::CONTENT_TYPE).cloned();
            match response.bytes().await {
                Ok(bytes) => {
                    let mut builder = Response::builder().status(status);
                    if let Some(content_type) = content_type {
                        builder = builder.header(header::CONTENT_TYPE, content_type);
                    }
                    builder
                        .body(axum::body::Body::from(bytes))
                        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
                }
                Err(err) => {
                    warn!(error = %err, "Failed to read Clash API response");
                    StatusCode::BAD_GATEWAY.into_response()
                }
            }
        }
        Err(err) => {
            warn!(error = %err, "Failed to proxy Clash API request");
            StatusCode::BAD_GATEWAY.into_response()
        }
    }
}

pub async fn proxy_clash_traffic(
    State(state): State<Arc<AppState>>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| stream_proxy_traffic(state, socket))
}

const INITIAL_TRAFFIC_WAIT: Duration = Duration::from_secs(2);

async fn stream_proxy_traffic(state: Arc<AppState>, mut socket: WebSocket) {
    if !state.lifecycle.snapshot().ready {
        return;
    }

    let mut rx = state.proxy_traffic.subscribe();
    if !rx.borrow().connected {
        let ready_and_connected = tokio::time::timeout(INITIAL_TRAFFIC_WAIT, async {
            loop {
                if !state.lifecycle.snapshot().ready {
                    return false;
                }
                if rx.borrow().connected {
                    return true;
                }
                if rx.changed().await.is_err() {
                    return false;
                }
            }
        })
        .await;
        if !matches!(ready_and_connected, Ok(true)) {
            return;
        }
    }

    {
        let initial = *rx.borrow_and_update();
        if !initial.connected || !state.lifecycle.snapshot().ready {
            return;
        }
        if let Ok(payload) = serde_json::to_string(&initial) {
            if socket.send(Message::Text(payload.into())).await.is_err() {
                return;
            }
        }
    }

    loop {
        tokio::select! {
            biased;
            _ = state.lifecycle.wait_for_shutdown() => break,
            changed = rx.changed() => {
                if changed.is_err() {
                    break;
                }
                let snap = *rx.borrow_and_update();
                if !snap.connected || !state.lifecycle.snapshot().ready {
                    break;
                }
                let Ok(payload) = serde_json::to_string(&snap) else {
                    continue;
                };
                if socket.send(Message::Text(payload.into())).await.is_err() {
                    break;
                }
            }
            client_msg = socket.recv() => {
                match client_msg {
                    Some(Ok(Message::Ping(bytes))) => {
                        if socket.send(Message::Pong(bytes)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        let _ = socket.send(Message::Close(None)).await;
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::clash_target_url;
    use futures::StreamExt;
    use std::time::Duration;
    use tokio_tungstenite::{connect_async, tungstenite::Message as TungsteniteMessage};

    #[test]
    fn clash_target_url_preserves_path_and_query() {
        let uri = "/api/clash/proxies/node%201/delay?timeout=3000&url=http://example.com"
            .parse()
            .unwrap();

        assert_eq!(
            clash_target_url(&uri),
            format!(
                "{}/proxies/node%201/delay?timeout=3000&url=http://example.com",
                crate::services::singbox::CLASH_API_BASE
            )
        );
    }

    #[tokio::test]
    async fn proxy_clash_traffic_streams_pure_proxy_rates_and_totals() {
        let state = crate::test_support::app_state(crate::models::Config::default());
        state
            .initializing
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let gen = state
            .lifecycle
            .begin(crate::state::lifecycle::KernelOperation::Start);
        state
            .lifecycle
            .finish(gen, crate::models::RuntimePhase::Ready);
        state.proxy_traffic.publish(512, 4096, 10240, 81920, true);

        let app = crate::router::build_router(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let (mut ws, _) = connect_async(format!("ws://{addr}/api/clash/traffic"))
            .await
            .unwrap();

        let first = tokio::time::timeout(Duration::from_secs(1), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let TungsteniteMessage::Text(text) = first else {
            panic!("expected text frame");
        };
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            parsed,
            serde_json::json!({
                "up": 512,
                "down": 4096,
                "upTotal": 10240,
                "downTotal": 81920,
            })
        );

        state.proxy_traffic.publish(0, 2048, 10240, 83968, true);
        let second = tokio::time::timeout(Duration::from_secs(1), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let TungsteniteMessage::Text(text2) = second else {
            panic!("expected second text frame");
        };
        let parsed2: serde_json::Value = serde_json::from_str(&text2).unwrap();
        assert_eq!(
            parsed2,
            serde_json::json!({
                "up": 0,
                "down": 2048,
                "upTotal": 10240,
                "downTotal": 83968,
            })
        );

        state.proxy_traffic.mark_disconnected();
        let closed = tokio::time::timeout(Duration::from_secs(1), ws.next())
            .await
            .unwrap();
        assert!(matches!(
            closed,
            None | Some(Ok(TungsteniteMessage::Close(_))) | Some(Err(_))
        ));

        server.abort();
    }
}
