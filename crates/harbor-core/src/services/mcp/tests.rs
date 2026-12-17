use super::{handle, MCP_PROTOCOL_VERSION};
use crate::models::Config;
use crate::test_support::app_state;
use serde_json::{json, Value as JsonValue};
use std::sync::Arc;

fn state(config: Config) -> Arc<crate::state::AppState> {
    let state = app_state(config);
    state
        .initializing
        .store(false, std::sync::atomic::Ordering::Relaxed);
    state
}

async fn call(state: &Arc<crate::state::AppState>, body: JsonValue) -> JsonValue {
    handle(state, body.to_string().as_bytes())
        .await
        .expect("request must produce a response")
}

fn initialize_request(version: &str) -> JsonValue {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": version,
            "capabilities": {},
            "clientInfo": { "name": "harbor-test", "version": "1.0" }
        }
    })
}

#[test]
fn flat_node_pool_covers_outbounds_beyond_group_members() {
    let proxies = json!({
        "proxy": { "type": "URLTest", "all": ["香港 01"], "now": "香港 01" },
        "direct": { "type": "Direct" },
        "香港 01": { "type": "Trojan" },
        "德国 01": { "type": "Vmess" },
        "手动A": { "type": "Hysteria2" }
    });

    let pool = super::flat_node_pool(&proxies);

    assert_eq!(pool, vec!["德国 01", "手动A", "香港 01"]);
}

#[tokio::test]
async fn parse_error_returns_32700() {
    let response = handle(&state(Config::default()), b"not json".as_slice())
        .await
        .unwrap();
    assert_eq!(response["error"]["code"], -32700);
    assert_eq!(response["id"], JsonValue::Null);
}

#[tokio::test]
async fn notification_gets_no_response() {
    let notification = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    assert!(handle(
        &state(Config::default()),
        notification.to_string().as_bytes()
    )
    .await
    .is_none());
}

#[tokio::test]
async fn batch_and_invalid_jsonrpc_are_rejected() {
    let state = state(Config::default());
    let batch = call(&state, json!([])).await;
    assert_eq!(batch["error"]["code"], -32600);

    let invalid_version = call(
        &state,
        json!({ "jsonrpc": "1.0", "id": 1, "method": "ping" }),
    )
    .await;
    assert_eq!(invalid_version["error"]["code"], -32600);
}

#[tokio::test]
async fn client_response_is_accepted_without_a_response() {
    let response = json!({ "jsonrpc": "2.0", "id": 1, "result": {} });
    assert!(
        handle(&state(Config::default()), response.to_string().as_bytes())
            .await
            .is_none()
    );
}

#[tokio::test]
async fn malformed_client_response_is_rejected() {
    for response in [
        json!({ "jsonrpc": "2.0", "id": 1, "result": 42 }),
        json!({ "jsonrpc": "2.0", "id": 1, "error": { "code": "bad" } }),
    ] {
        let response = call(&state(Config::default()), response).await;
        assert_eq!(response["error"]["code"], -32600);
        assert_eq!(response["id"], JsonValue::Null);
    }
}

#[tokio::test]
async fn numeric_request_id_is_preserved() {
    let response = call(
        &state(Config::default()),
        json!({ "jsonrpc": "2.0", "id": 1.5, "method": "ping" }),
    )
    .await;
    assert_eq!(response["id"], 1.5);
    assert!(response["result"].is_object());
}

#[tokio::test]
async fn unknown_method_returns_32601() {
    for method in ["resources/list", "server/discover"] {
        let response = call(
            &state(Config::default()),
            json!({ "jsonrpc": "2.0", "id": 1, "method": method }),
        )
        .await;
        assert_eq!(response["error"]["code"], -32601);
    }
}

#[tokio::test]
async fn initialize_negotiates_protocol_version_and_tools_capability() {
    let response = call(
        &state(Config::default()),
        initialize_request(MCP_PROTOCOL_VERSION),
    )
    .await;
    let result = &response["result"];
    assert_eq!(result["protocolVersion"], MCP_PROTOCOL_VERSION);
    assert_eq!(result["serverInfo"]["name"], "harbor");
    assert_eq!(result["capabilities"]["tools"]["listChanged"], false);
    // 调用者须知：流量可能经过本代理，破坏性操作不能自行确认
    let instructions = result["instructions"].as_str().unwrap();
    assert!(instructions.contains("流量很可能正经过它"));
    assert!(instructions.contains("绝不能自行把 confirm 设为 true"));
    assert!(instructions.contains("敏感信息"));
}

#[tokio::test]
async fn initialize_uses_latest_version_when_requested_version_is_unknown() {
    let response = call(&state(Config::default()), initialize_request("2099-01-01")).await;
    assert_eq!(response["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
}

#[tokio::test]
async fn initialize_requires_standard_client_fields() {
    let response = call(
        &state(Config::default()),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
    )
    .await;
    assert_eq!(response["error"]["code"], -32602);
}

#[tokio::test]
async fn tools_list_covers_panel_capabilities() {
    let response = call(
        &state(Config::default()),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
    )
    .await;
    let tools = response["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    let expected = [
        "get_status",
        "get_version_info",
        "start_service",
        "stop_service",
        "list_subscriptions",
        "add_subscriptions",
        "delete_subscription",
        "refresh_subscriptions",
        "scan_clash_verge",
        "list_subscription_nodes",
        "set_subscription_node_disabled",
        "list_nodes",
        "list_manual_nodes",
        "add_node",
        "import_nodes",
        "delete_node",
        "switch_node",
        "set_node_select",
        "set_max_multiplier",
        "test_delay",
        "set_route_mode",
        "list_rules",
        "add_rule",
        "delete_rule",
        "get_traffic",
        "list_connections",
        "test_connectivity",
        "set_mcp_enabled",
        "get_scheduled_refresh",
        "set_scheduled_refresh",
        "deploy_vps",
        "upgrade_harbor",
    ];
    assert_eq!(names, expected);

    for tool in tools {
        let description = tool["description"].as_str().unwrap();
        assert!(
            description.chars().count() >= 25,
            "description too short: {description}"
        );
        assert!(tool["inputSchema"].is_object());
        assert!(tool["annotations"]["readOnlyHint"].is_boolean());
        assert!(tool["annotations"]["destructiveHint"].is_boolean());
    }
    for name in [
        "stop_service",
        "delete_subscription",
        "delete_node",
        "delete_rule",
        "set_mcp_enabled",
        "deploy_vps",
        "upgrade_harbor",
    ] {
        let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
        assert!(tool["description"].as_str().unwrap().contains("确认"));
        assert_eq!(tool["inputSchema"]["properties"]["confirm"]["const"], true);
        assert_eq!(tool["annotations"]["destructiveHint"], true);
    }
    assert!(response["result"].get("ttlMs").is_none());
}

#[tokio::test]
async fn unknown_tool_returns_32602_style_error() {
    let response = call(
        &state(Config::default()),
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "explode", "arguments": {} },
        }),
    )
    .await;
    assert_eq!(response["error"]["code"], -32602);
    assert!(response["error"]["message"]
        .as_str()
        .unwrap()
        .contains("Unknown tool"));
}

#[tokio::test]
async fn malformed_tool_call_returns_protocol_error() {
    let response = call(
        &state(Config::default()),
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "get_status", "arguments": [] },
        }),
    )
    .await;
    assert_eq!(response["error"]["code"], -32602);
}

#[tokio::test]
async fn tool_arguments_are_validated_against_the_advertised_schema() {
    let state = state(Config::default());
    for (name, arguments, expected) in [
        ("test_delay", json!({"name": 123}), "string"),
        ("get_status", json!({"unexpected": true}), "unexpected"),
        ("get_version_info", json!({"refresh": "yes"}), "boolean"),
        ("list_connections", json!({"limit": 501}), "500"),
    ] {
        let response = call(
            &state,
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": name, "arguments": arguments },
            }),
        )
        .await;
        assert_eq!(response["result"]["isError"], true, "{response}");
        let message = response["result"]["content"][0]["text"].as_str().unwrap();
        assert!(message.contains("Invalid params"), "{message}");
        assert!(message.contains(expected), "{message}");
    }
}

#[tokio::test]
async fn get_version_info_reports_skipped_when_stopped_and_accepts_refresh_flag() {
    let state = state(Config::default());
    for arguments in [json!({}), json!({ "refresh": false })] {
        let response = call(
            &state,
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "get_version_info", "arguments": arguments },
            }),
        )
        .await;
        assert_eq!(response["result"]["isError"], false, "{response}");
        let structured = &response["result"]["structuredContent"];
        assert_eq!(structured["has_update"], false);
        assert_eq!(structured["check_status"], "skipped");
    }
}

#[tokio::test]
async fn get_status_works_when_stopped_without_network() {
    let selected = crate::models::NodeMultiplier::parse("2.5").unwrap();
    let state = state(Config {
        max_multiplier: Some(selected),
        route_mode: crate::models::RouteMode::Global,
        mcp: true,
        nodes: vec![
            json!({"tag": "manual-a"}).to_string(),
            json!({"tag": "manual-b"}).to_string(),
        ],
        ..Config::default()
    });
    *state.node_select_preference.write().await =
        crate::models::NodeSelect::Fastest(crate::models::Region::Jp);
    *state.available_multipliers.write().await = vec![
        crate::models::NodeMultiplier::ONE,
        crate::models::NodeMultiplier::parse("6.5").unwrap(),
    ];
    let response = call(
        &state,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "get_status", "arguments": {} },
        }),
    )
    .await;
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    let payload: JsonValue = serde_json::from_str(text).unwrap();
    assert_eq!(response["result"]["isError"], false);
    assert_eq!(response["result"]["structuredContent"], payload);
    assert_eq!(payload["running"], false);
    assert_eq!(payload["ready"], false);
    assert_eq!(payload["route_mode"], "global");
    assert_eq!(payload["node_select"], "manual");
    assert_eq!(payload["requested_node_select"], "fastest_jp");
    assert_eq!(payload["max_multiplier"], "2.5");
    assert_eq!(payload["multiplier_options"], json!(["1", "2.5", "6.5"]));
    assert_eq!(payload["mcp"], true);
    assert_eq!(payload["node_count"], 2);
    let rest = crate::services::commands::service::get_status(state.clone()).await;
    let rest = serde_json::to_value(rest.data.unwrap()).unwrap();
    for field in [
        "running",
        "ready",
        "route_mode",
        "node_select",
        "requested_node_select",
        "max_multiplier",
        "multiplier_options",
        "mcp",
    ] {
        assert_eq!(rest[field], payload[field], "status field {field}");
    }
    assert_eq!(
        state.available_multipliers.read().await.len(),
        2,
        "including the current cap in the response must not modify the node-derived options"
    );
    assert_eq!(
        payload["upgrade_supported"],
        crate::platform::upgrade_supported()
    );
    assert_eq!(payload["vps_supported"], crate::platform::vps_supported());
    assert!(payload["current_node"].is_null());
}

#[cfg(windows)]
#[tokio::test]
async fn windows_rejects_vps_and_in_process_upgrade_via_mcp() {
    let state = state(Config::default());
    let vps = call(
        &state,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "deploy_vps",
                "arguments": { "ip": "203.0.113.10", "password": "secret", "confirm": true }
            },
        }),
    )
    .await;
    assert_eq!(vps["result"]["isError"], true);
    assert!(vps["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("不支持"));

    let upgrade = call(
        &state,
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {
                "name": "upgrade_harbor",
                "arguments": { "confirm": true }
            },
        }),
    )
    .await;
    assert_eq!(upgrade["result"]["isError"], true);
    assert!(upgrade["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Windows"));
}

#[tokio::test]
async fn list_nodes_falls_back_to_manual_nodes_when_stopped() {
    let config = Config {
            nodes: vec![
                r#"{"type":"hysteria2","tag":"手动节点A","server":"a.example.com","server_port":443,"password":"secret","tls":{"enabled":true}}"#.to_string(),
            ],
            ..Default::default()
        };
    let response = call(
        &state(config),
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "list_nodes", "arguments": {} },
        }),
    )
    .await;
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    let payload: JsonValue = serde_json::from_str(text).unwrap();
    assert_eq!(payload["running"], false);
    let nodes = payload["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["name"], "手动节点A");
    assert_eq!(nodes[0]["source"], "manual");
    assert_eq!(nodes[0]["is_current"], false);
}

#[tokio::test]
async fn switch_node_rejects_fastest_mode() {
    let config = Config {
        node_select: crate::models::NodeSelect::Fastest(crate::models::Region::Hk),
        ..Default::default()
    };
    let response = call(
        &state(config),
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "switch_node", "arguments": { "name": "香港-01" } },
        }),
    )
    .await;
    assert_eq!(response["result"]["isError"], true);
    assert!(response["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("最快模式"));
}

#[tokio::test]
async fn switch_node_requires_running_service() {
    let response = call(
        &state(Config::default()),
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "switch_node", "arguments": { "name": "任意节点" } },
        }),
    )
    .await;
    assert_eq!(response["result"]["isError"], true);
    assert!(response["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("服务未运行"));
}

#[tokio::test]
async fn switch_node_validates_arguments() {
    let response = call(
        &state(Config::default()),
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "switch_node", "arguments": {} },
        }),
    )
    .await;
    assert_eq!(response["result"]["isError"], true);
    assert!(response["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("required"));
}

#[tokio::test]
async fn set_route_mode_validates_mode() {
    let response = call(
        &state(Config::default()),
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "set_route_mode", "arguments": { "mode": "moon" } },
        }),
    )
    .await;
    assert_eq!(response["result"]["isError"], true);
    assert!(response["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("not one of"));
}

#[tokio::test]
async fn set_node_select_validates_select_value() {
    let response = call(
        &state(Config::default()),
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "set_node_select", "arguments": { "select": "fastest_kr" } },
        }),
    )
    .await;
    assert_eq!(response["result"]["isError"], true);
    assert!(response["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("manual"));
}

#[tokio::test]
async fn set_max_multiplier_validates_value() {
    let response = call(
        &state(Config::default()),
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "set_max_multiplier", "arguments": { "max_multiplier": "free" } },
        }),
    )
    .await;
    assert_eq!(response["result"]["isError"], true);
    assert!(response["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("does not match"));
}

#[tokio::test]
async fn set_max_multiplier_is_idempotent_without_touching_runtime() {
    let response = call(
        &state(Config::default()),
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "set_max_multiplier", "arguments": { "max_multiplier": null } },
        }),
    )
    .await;
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    let payload: JsonValue = serde_json::from_str(text).unwrap();
    assert_eq!(payload["max_multiplier"], JsonValue::Null);
    assert_eq!(payload["changed"], false);
    assert_eq!(payload["note"], "未变化");
}

#[tokio::test]
async fn set_node_select_is_idempotent_without_touching_runtime() {
    // 默认 manual，请求 manual：未变化直接返回，不起内核不写盘
    let response = call(
        &state(Config::default()),
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "set_node_select", "arguments": { "select": "manual" } },
        }),
    )
    .await;
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    let payload: JsonValue = serde_json::from_str(text).unwrap();
    assert_eq!(payload["node_select"], "manual");
    assert_eq!(payload["changed"], false);
    assert_eq!(payload["note"], "未变化");
}

#[tokio::test]
async fn set_route_mode_is_idempotent_without_touching_runtime() {
    let response = call(
        &state(Config::default()),
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "set_route_mode", "arguments": { "mode": "rule" } },
        }),
    )
    .await;
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    let payload: JsonValue = serde_json::from_str(text).unwrap();
    assert_eq!(payload["route_mode"], "rule");
    assert_eq!(payload["changed"], false);
    assert_eq!(payload["note"], "未变化");
    assert_eq!(payload["runtime_updated"], false);
}

#[tokio::test]
async fn refresh_subscriptions_requires_subs() {
    // 无订阅：在进管线前报错（不触网不起内核）
    let response = call(
        &state(Config::default()),
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "refresh_subscriptions", "arguments": {} },
        }),
    )
    .await;
    assert_eq!(response["result"]["isError"], true);
    assert!(response["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("没有配置订阅"));
}

#[tokio::test]
async fn list_rules_returns_structured_entries() {
    let config = Config {
        custom_rules: vec![
            r#"{"process_name":"curl","action":"route","outbound":"direct"}"#.to_string(),
        ],
        ..Default::default()
    };
    let response = call(
        &state(config),
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "list_rules", "arguments": {} },
        }),
    )
    .await;
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    let payload: JsonValue = serde_json::from_str(text).unwrap();
    let rules = payload["rules"].as_array().unwrap();
    assert_eq!(rules[0]["field"], "process_name");
    assert_eq!(rules[0]["value"], "curl");
    assert_eq!(rules[0]["target"], "direct");
    assert_eq!(rules[0]["skipped"], false);
}

#[tokio::test]
async fn list_subscriptions_matches_panel_data() {
    let config = Config {
        subs: vec!["https://example.com/sub?token=secret".to_string()],
        ..Default::default()
    };
    let response = call(
        &state(config),
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "list_subscriptions", "arguments": {} },
        }),
    )
    .await;
    let payload: JsonValue =
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        payload["subscriptions"][0]["url"],
        "https://example.com/sub?token=secret"
    );
    assert_eq!(payload["subscriptions"][0]["state"], "pending");
}

#[tokio::test]
async fn list_subscription_nodes_matches_panel_data() {
    let mut config = Config {
        subs: vec!["https://example.com/sub".to_string()],
        ..Default::default()
    };
    config.disabled_nodes = vec![crate::models::DisabledNode {
        sub: "https://example.com/sub".to_string(),
        name: "node-1".to_string(),
    }];
    let state = state(config);
    let snapshot = crate::services::config::SubNodesSnapshot {
        version: 1,
        subs: vec!["https://example.com/sub".to_string()],
        node_names: vec!["node-1".to_string(), "node-2".to_string()],
        outbounds: vec![
            serde_json::json!({"type":"trojan","server":"a.example.com","server_port":443}),
            serde_json::json!({"type":"vless","server":"b.example.com","server_port":8443}),
        ],
        source_ids: vec![
            crate::services::config::subscription_source_id("https://example.com/sub"),
            crate::services::config::subscription_source_id("https://example.com/sub"),
        ],
    };
    crate::services::config::save_sub_nodes_snapshot(&state, &snapshot)
        .await
        .unwrap();

    let response = call(
        &state,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "list_subscription_nodes", "arguments": {} },
        }),
    )
    .await;
    let payload: JsonValue =
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let nodes = &payload["subscriptions"][0]["nodes"];
    assert_eq!(nodes[0]["name"], "node-1");
    assert_eq!(nodes[0]["disabled"], true);
    assert_eq!(nodes[1]["disabled"], false);
    assert_eq!(nodes[1]["server"], "b.example.com");
}

#[tokio::test]
async fn set_subscription_node_disabled_validates_params() {
    let state = state(Config::default());
    // 缺 disabled 字段 → 参数错误
    let response = call(
            &state,
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "set_subscription_node_disabled", "arguments": { "sub": "https://example.com/sub", "name": "n" } },
            }),
        )
        .await;
    let text = response["error"]["message"]
        .as_str()
        .unwrap_or("")
        .to_string()
        + response["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("");
    assert!(text.contains("Invalid params"), "unexpected: {text}");

    // 订阅不存在 → handler 校验错误
    let response = call(
            &state,
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "set_subscription_node_disabled", "arguments": { "sub": "https://example.com/nope", "name": "n", "disabled": true } },
            }),
        )
        .await;
    let text = response["error"]["message"]
        .as_str()
        .unwrap_or("")
        .to_string()
        + response["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("");
    assert!(text.contains("订阅不存在"), "unexpected: {text}");
}

#[tokio::test]
async fn list_manual_nodes_matches_panel_data_without_secrets() {
    let config = Config {
            nodes: vec![
                r#"{"type":"hysteria2","tag":"手动A","server":"a.example.com","server_port":443,"password":"secret","tls":{"enabled":true,"server_name":"sni.example.com"}}"#.to_string(),
            ],
            ..Default::default()
        };
    let response = call(
        &state(config),
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "list_manual_nodes", "arguments": {} },
        }),
    )
    .await;
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    let payload: JsonValue = serde_json::from_str(text).unwrap();
    assert_eq!(payload["nodes"][0]["tag"], "手动A");
    assert_eq!(payload["nodes"][0]["server"], "a.example.com");
    assert_eq!(payload["nodes"][0]["sni"], "sni.example.com");
    assert!(!text.contains("secret"));
}

#[tokio::test]
async fn destructive_tools_require_explicit_confirmation_before_side_effects() {
    let state = state(Config::default());
    assert!(state.lifecycle.snapshot().should_run);
    for name in ["stop_service", "set_mcp_enabled", "upgrade_harbor"] {
        let response = call(
            &state,
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": name, "arguments": {} },
            }),
        )
        .await;
        assert_eq!(response["result"]["isError"], true, "tool {name}");
        assert!(response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("明确确认"));
    }
    assert!(state.lifecycle.snapshot().should_run);
    assert!(!state.config.read().await.mcp);
}

#[tokio::test]
async fn add_subscriptions_reuses_panel_validation_without_network() {
    let state = state(Config::default());
    let response = call(
        &state,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "add_subscriptions",
                "arguments": { "urls": ["ftp://example.com/not-supported"] }
            },
        }),
    )
    .await;
    assert_eq!(response["result"]["isError"], true);
    assert!(state.config.read().await.subs.is_empty());
}

#[tokio::test]
async fn add_node_reuses_panel_protocol_validation() {
    let state = state(Config::default());
    let response = call(
        &state,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "add_node",
                "arguments": {
                    "node_type": "hysteria2",
                    "tag": "missing-password",
                    "server": "example.com",
                    "server_port": 443
                }
            },
        }),
    )
    .await;
    assert_eq!(response["result"]["isError"], true);
    assert!(response["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("密码"));
    assert!(state.config.read().await.nodes.is_empty());
}

#[test]
fn connection_pagination_validates_bounds() {
    assert_eq!(
        super::pagination_value(&json!({}), "limit", 100, 1, Some(500)).unwrap(),
        100
    );
    assert_eq!(
        super::pagination_value(&json!({ "limit": 500 }), "limit", 100, 1, Some(500)).unwrap(),
        500
    );
    assert!(super::pagination_value(&json!({ "limit": 0 }), "limit", 100, 1, Some(500)).is_err());
    assert!(super::pagination_value(&json!({ "limit": 501 }), "limit", 100, 1, Some(500)).is_err());
}
