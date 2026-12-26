//! End-to-end regression against the compiled, compressed companion. Only
//! loopback HTTP and a temporary profile are used, including the download.
use super::*;
use crate::models::{AccessPortConfig, AiPluginState, Config};
use crate::services::ai::plugin;
use crate::test_support::isolated_stopped_state;
use sha2::{Digest, Sha256};

const PASSWORD: &str = "fixture-only-credential";
const SUB_TOKEN: &str = "fixture-only-subscription";

async fn turn(state: &Arc<AppState>, thinking: bool, expected: &str) -> AiSessionState {
    let sup = &state.ai.supervisor;
    sup.send_message(
        state,
        SendAiMessageRequest {
            prompt: "check status".into(),
            thinking,
        },
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let session = sup.get_session(state).await.unwrap();
            if !session.running
                && session
                    .messages
                    .last()
                    .is_some_and(|m| m.content == expected)
            {
                break session;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("companion did not finish the simulated turn")
}

#[tokio::test]
#[ignore = "requires the native Zstd archive built by ./dev.sh check all"]
async fn compiled_companion_roundtrip() {
    let archive =
        PathBuf::from(std::env::var_os("HARBOR_AI_TEST_ARCHIVE").expect("missing test archive"));
    let bytes = bytes::Bytes::from(tokio::fs::read(archive).await.unwrap());
    let asset = plugin::detect_plugin_asset_name().unwrap();
    let path = format!("/v{}/{asset}", crate::VERSION);
    let checksum = format!("{}  {asset}\n", hex::encode(Sha256::digest(&bytes)));
    let requests = Arc::new(std::sync::Mutex::new(Vec::<JsonValue>::new()));
    let seen = requests.clone();
    let invalid_checksum = format!("{}  {asset}\n", "0".repeat(64));
    let app = Router::new()
        .route(&format!("/bad{path}"), get(|| async { "wrong package" }))
        .route(&format!("/bad{path}.sha256"), get(move || async move { invalid_checksum }))
        .route(&path, get(move || async move { bytes }))
        .route(&format!("{path}.sha256"), get(move || async move { checksum }))
        .route("/chat/completions", post(move |Json(body): Json<JsonValue>| async move {
            let index = {
                let mut captured = seen.lock().unwrap();
                let i = captured.len();
                captured.push(body);
                i
            };
            let tools = ["list_access_ports", "list_subscriptions"];
            let (delta, reason) = match tools.get(index) {
                Some(name) => (json!({"role":"assistant","tool_calls":[{"index":0,"id":format!("fixture_{index}"),
                    "type":"function","function":{"name":name, "arguments":"{}"}}]}), "tool_calls"),
                None => (json!({"role":"assistant","content":format!("answer-{index}")}), "stop"),
            };
            let chunk = json!({"id":format!("test-{index}"), "object":"chat.completion.chunk",
                "created":1700000000,"model":"deepseek-flash",
                "choices":[{"index":0,"delta":delta,"finish_reason":reason}]});
            ([(axum::http::header::CONTENT_TYPE, "text/event-stream")],format!("data: {chunk}\n\ndata: [DONE]\n\n"))
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (_root, state) = isolated_stopped_state(Config {
        subs: vec![format!("https://fixture.invalid/path?token={SUB_TOKEN}")],
        access_ports: vec![AccessPortConfig {
            revision: None,
            id: "fixture".into(),
            name: "Fixture".into(),
            port: 20101,
            outbound: "proxy".into(),
            username: Some("fixture-user".into()),
            password: Some(PASSWORD.into()),
        }],
        ..Default::default()
    });
    let paths = &state.runtime_paths;
    let ai = &state.ai;
    ai.plugin.set_test_overrides(Some(base.clone()), None);
    let installed = ai
        .plugin
        .install(&state.http_client, &paths.ai_plugin_dir)
        .await
        .unwrap();
    assert_eq!(installed.state, AiPluginState::Installed);
    // Failed updates must leave the installed executable usable.
    ai.plugin
        .set_test_overrides(Some(format!("{base}/bad")), None);
    let update = ai
        .plugin
        .install(&state.http_client, &paths.ai_plugin_dir)
        .await
        .unwrap_err();
    assert_eq!(update.0, "checksum_mismatch");
    ai.plugin.invalidate_probe_cache();
    let sup = &ai.supervisor;
    sup.set_deepseek_base_url(base);
    sup.set_idle_timeout(Duration::from_millis(1000));
    secret::save_api_key(&paths.ai_secret, "sk-only-for-local-fixture")
        .await
        .unwrap();
    let old = paths.ai_db.with_file_name("ai.sqlite");
    tokio::fs::write(&old, PASSWORD).await.unwrap();
    let old_snapshot = old.with_file_name("ai-session.json");
    tokio::fs::write(&old_snapshot, SUB_TOKEN).await.unwrap();
    assert_eq!(turn(&state, false, "answer-2").await.messages.len(), 2);
    tokio::time::timeout(Duration::from_secs(8), async {
        while sup.is_process_running() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("idle process was not reaped");
    assert!(sup.process.lock().await.is_none());
    assert!(sup.current_token.read().unwrap().is_none());
    // Simultaneous requests after hibernation must share one new generation.
    let (first, second) = tokio::join!(sup.ensure_running(&state), sup.ensure_running(&state));
    let endpoint = first.unwrap();
    assert!(endpoint.token == second.unwrap().token);
    assert_eq!(sup.generation_seq.load(Ordering::Relaxed), 2);
    assert_eq!(turn(&state, true, "answer-3").await.messages.len(), 4);
    for path in [
        &paths.ai_db,
        &paths.ai_db.with_extension("sqlite-wal"),
        &session_cache_path(&paths.ai_db),
    ] {
        if path.exists() {
            let file = tokio::fs::read(path).await.unwrap();
            for marker in [PASSWORD, SUB_TOKEN] {
                assert!(!file.windows(marker.len()).any(|w| w == marker.as_bytes()));
            }
        }
    }
    sup.clear_session(&state).await.unwrap();
    assert!(!sup.is_process_running());
    for suffix in ["sqlite", "sqlite-wal", "sqlite-shm"] {
        assert!(!paths.ai_db.with_extension(suffix).exists());
    }
    assert!(!session_cache_path(&paths.ai_db).exists());
    assert_eq!(tokio::fs::read_to_string(&old).await.unwrap(), PASSWORD);
    assert_eq!(
        tokio::fs::read_to_string(&old_snapshot).await.unwrap(),
        SUB_TOKEN
    );
    assert_eq!(turn(&state, false, "answer-4").await.messages.len(), 2);
    // The next wake starts before shutdown of the previous process completes.
    let (_, next) = tokio::join!(biased; sup.stop_companion(), sup.ensure_running(&state));
    let next = next.unwrap();
    assert!(sup.current_token.read().unwrap().as_ref() == Some(&next.token));
    assert_eq!(
        sup.fetch_companion_session(&next)
            .await
            .unwrap()
            .messages
            .len(),
        2
    );
    ai.shutdown().await;
    server.abort();
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 5);
    for (n, body) in requests.iter().enumerate() {
        assert_eq!(body["model"], "deepseek-flash");
        assert_eq!(
            body["thinking"]["type"],
            if n == 3 { "enabled" } else { "disabled" }
        );
        let raw = body.to_string();
        assert!(
            !raw.contains(PASSWORD) && !raw.contains(SUB_TOKEN) && !raw.contains("fixture-user")
        );
        let messages = body["messages"].as_array().unwrap();
        let history = messages
            .iter()
            .filter(|m| m["role"] == "tool")
            .map(|m| m["content"].to_string())
            .collect::<String>();
        assert_eq!(history.contains("has_auth"), (1..=3).contains(&n));
        assert_eq!(history.contains("subscription_id"), (2..=3).contains(&n));
    }
}

#[tokio::test]
async fn review_sse_fragmented_utf8() {
    review_check_sse(true).await;
}

#[tokio::test]
async fn review_control_sse_ends_on_character_boundary() {
    review_check_sse(false).await;
}

async fn review_check_sse(fragmented: bool) {
    let (_root, state) = isolated_stopped_state(Config::default());
    let app = Router::new().route(
        "/events",
        get(move || async move {
            let event = "data: {\"type\":\"turn_finished\",\"text\":\"完成\"}\n\n";
            let pos = event.find('完').unwrap() + usize::from(fragmented);
            let (a, b) = event.as_bytes().split_at(pos);
            let stream = futures::stream::iter([a, b]).then(|p| async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                Ok::<_, std::io::Error>(bytes::Bytes::copy_from_slice(p))
            });
            axum::body::Body::from_stream(stream)
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = CompanionEndpoint {
        ai_url: format!("http://{}", listener.local_addr().unwrap()),
        token: "fixture".into(),
    };
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut events = state.ai.supervisor.subscribe_events();
    state
        .ai
        .supervisor
        .active_turn
        .store(true, Ordering::Relaxed);
    tokio::time::timeout(
        Duration::from_secs(3),
        spawn_event_relay(state.clone(), endpoint, 0),
    )
    .await
    .unwrap()
    .unwrap();
    server.abort();
    let received: JsonValue = serde_json::from_str(&events.try_recv().unwrap()).unwrap();
    assert_eq!(received["text"], "完成");
    assert!(!state.ai.supervisor.is_active_turn());
}

#[test]
fn event_lines_accept_split_unicode_multiple_frames_and_recover_after_gaps() {
    let mut lines = EventLines::default();
    let data = ": ping\r\n\r\ndata: 中文🛳️\r\n\r\ndata: 结束\n\n";
    for size in [1, 2, 7, data.len()] {
        let mut delivered = Vec::new();
        for chunk in data.as_bytes().chunks(size) {
            assert!(!lines.push(chunk, |text| delivered.push(text.to_string())));
        }
        assert_eq!(delivered, ["中文🛳️", "结束"]);
    }
    assert!(lines.push(&vec![b'x'; MAX_EVENT_LINE + 1], |_| panic!()));
    let mut delivered = Vec::new();
    assert!(
        lines.push(b"data: ignore\ndata: \xff\ndata: ok\n", |text| delivered
            .push(text.to_string()))
    );
    assert_eq!(delivered, ["ok"]);
}

#[tokio::test]
async fn interrupted_relay_reconciles_running_state_from_session() {
    let app = Router::new().route(
        "/session",
        get(|| async { Json(AiSessionState::default()) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = CompanionEndpoint {
        ai_url: format!("http://{}", listener.local_addr().unwrap()),
        token: "fixture".into(),
    };
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let sup = AiSupervisor::default();
    let mut events = sup.subscribe_events();
    sup.active_turn.store(true, Ordering::Relaxed);
    sup.resync_relay(&endpoint).await;
    server.abort();
    assert!(!sup.is_active_turn());
    let event: JsonValue = serde_json::from_str(&events.try_recv().unwrap()).unwrap();
    assert_eq!(event["session"]["running"], false);
}

#[tokio::test]
#[ignore = "requires HARBOR_AI_TEST_ARCHIVE"]
async fn compiled_companion_roundtrip_review_key_rotation_at_turn_boundary() {
    let archive = PathBuf::from(std::env::var_os("HARBOR_AI_TEST_ARCHIVE").unwrap());
    let bytes = bytes::Bytes::from(tokio::fs::read(archive).await.unwrap());
    let asset = plugin::detect_plugin_asset_name().unwrap();
    let path = format!("/v{}/{asset}", crate::VERSION);
    let checksum = format!("{}  {asset}\n", hex::encode(Sha256::digest(&bytes)));
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = calls.clone();
    let barrier = Arc::new(tokio::sync::Notify::new());
    let wait = barrier.clone();
    let app=Router::new()
        .route(&path,get(move ||async move{bytes}))
        .route(&format!("{path}.sha256"),get(move ||async move{checksum}))
        .route("/chat/completions",post(move |headers: HeaderMap|async move {
            let uses_new = headers["authorization"]=="Bearer sk-fixture-second";
            assert!(uses_new || headers["authorization"]=="Bearer sk-fixture-first");
            let idx = {
                let mut log=seen.lock().unwrap();
                log.push(uses_new);
                log.len()
            };
            if idx==1 { wait.notified().await; }
            let chunk=json!({"id":format!("test-{idx}"),"object":"chat.completion.chunk","created":1700000000,
                "model":"deepseek-flash","choices":[{"index":0,"delta":{"role":"assistant","content":format!("answer-{idx}")},"finish_reason":"stop"}]});
            ([(axum::http::header::CONTENT_TYPE,"text/event-stream")],format!("data: {chunk}\n\ndata: [DONE]\n\n"))
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (_root, state) = isolated_stopped_state(Config::default());
    let ai = &state.ai;
    let sup = &ai.supervisor;
    ai.plugin.set_test_overrides(Some(base.clone()), None);
    ai.plugin
        .install(&state.http_client, &state.runtime_paths.ai_plugin_dir)
        .await
        .unwrap();
    sup.set_deepseek_base_url(base);
    secret::save_api_key(&state.runtime_paths.ai_secret, "sk-fixture-first")
        .await
        .unwrap();
    let copy = state.clone();
    let first = tokio::spawn(async move { turn(&copy, false, "answer-1").await });
    tokio::time::timeout(Duration::from_secs(9), async {
        while calls.lock().unwrap().is_empty() || !sup.is_active_turn() {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    let _ = crate::handlers::ai::save_ai_key(
        State(state.clone()),
        Json(crate::models::SaveAiKeyRequest {
            api_key: "sk-fixture-second".into(),
            verify: false,
        }),
    )
    .await
    .ok()
    .expect("local key save");
    let saved = secret::load_api_key(&state.runtime_paths.ai_secret)
        .await
        .unwrap()
        .as_deref()
        == Some("sk-fixture-second");
    let blocked = sup
        .send_message(
            &state,
            SendAiMessageRequest {
                prompt: "do not steer".into(),
                thinking: false,
            },
        )
        .await;
    assert!(blocked.is_err());
    assert_eq!(calls.lock().unwrap().len(), 1);
    barrier.notify_one();
    first.await.unwrap();
    turn(&state, false, "answer-2").await;
    sup.stop_companion().await;
    turn(&state, false, "answer-3").await;
    sup.delete_key(&state.runtime_paths.ai_secret)
        .await
        .unwrap();
    assert!(!sup.is_process_running());
    assert!(sup.ensure_running(&state).await.is_err());
    sup.shutdown().await;
    server.abort();
    let used = calls.lock().unwrap();
    assert!(saved);
    assert_eq!(*used, [false, true, true]);
}
