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
