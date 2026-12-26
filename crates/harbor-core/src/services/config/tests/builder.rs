use super::*;

#[test]
fn missing_detours_exclude_dependants_and_restore_when_the_upstream_returns() {
    let config = Config {
        node_select: NodeSelect::Fastest(Region::Jp),
        custom_rules: vec![r#"{"domain":"account.example","outbound":"日本-leaf"}"#.into()],
        ..Config::default()
    };
    // Reverse dependency order ensures exclusion propagates beyond one pass.
    let nodes = vec![
        json!({"type":"socks", "tag":"日本-leaf", "detour":"日本-middle"}),
        json!({"type":"socks", "tag":"日本-middle", "detour":"upstream"}),
        json!({"type":"socks", "tag":"美国-independent", "detour":"direct"}),
    ];
    for restored in [false, true] {
        let mut outbounds = nodes.clone();
        if restored {
            outbounds.push(json!({"type":"socks", "tag":"upstream"}));
        }
        let names = outbounds
            .iter()
            .map(|node| node["tag"].as_str().unwrap().to_string())
            .collect();
        let (built, warnings, selection) =
            build_sing_box_config(&config, names, outbounds, vec![], vec![]).unwrap();
        let tags: Vec<_> = built["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|node| node["tag"].as_str())
            .collect();
        assert_eq!(tags.contains(&"日本-leaf"), restored);
        assert_eq!(tags.contains(&"日本-middle"), restored);
        assert!(tags.contains(&"美国-independent"));
        assert_eq!(warnings.is_empty(), restored);
        assert_eq!(
            selection,
            if restored {
                config.node_select
            } else {
                NodeSelect::Manual
            }
        );
        assert_eq!(
            built["outbounds"][0]["outbounds"],
            if restored {
                json!(["日本-leaf", "日本-middle"])
            } else {
                json!(["美国-independent"])
            }
        );
        for section in ["route", "dns"] {
            let rule = built[section]["rules"]
                .as_array()
                .unwrap()
                .iter()
                .find(|rule| rule["domain"] == "account.example")
                .unwrap();
            assert_eq!(rule["action"] == "reject", !restored);
        }
    }
    let broken = nodes[..2].to_vec();
    assert!(build_sing_box_config(
        &config,
        vec!["日本-leaf".into(), "日本-middle".into()],
        broken,
        vec![],
        vec![],
    )
    .unwrap_err()
    .is_no_usable_nodes());
}

#[test]
fn subscription_bootstrap_survives_a_dead_default_without_overriding_custom_rules() {
    for route_mode in [RouteMode::Rule, RouteMode::Global] {
        let config = Config {
            route_mode,
            subs: vec![
                "https://SUB.example:8443/path?token=secret".into(),
                "http://sub.example/another".into(),
                "http://198.51.100.9/sub".into(),
                "https://[2001:db8::1]/sub".into(),
                "https://pinned.example/sub".into(),
                "https://blocked.example/sub".into(),
                "not a URL".into(),
            ],
            custom_rules: vec![
                r#"{"domain":"pinned.example","outbound":"manual"}"#.into(),
                r#"{"domain":"blocked.example","outbound":"gone"}"#.into(),
            ],
            ..Default::default()
        };
        let (built, _, _) = build_sing_box_config(
            &config,
            vec!["manual".into()],
            vec![json!({"type":"trojan", "tag":"manual", "server":"192.0.2.1", "server_port":9, "password":"fixture"})],
            vec![],
            vec![],
        ).unwrap();
        assert_eq!(built["route"]["final"], "proxy");
        let rules = built["route"]["rules"].as_array().unwrap();
        let custom_start = if route_mode == RouteMode::Rule { 5 } else { 2 };
        assert_eq!(rules[custom_start]["outbound"], "manual");
        assert_eq!(rules[custom_start + 1]["action"], "reject");
        assert_eq!(
            rules[custom_start + 2],
            json!({
                "domain":["api.deepseek.com", "blocked.example", "pinned.example", "sub.example"], "ip_cidr":["198.51.100.9/32", "2001:db8::1/128"],
                "action":"route", "outbound":"direct"
            })
        );
        let dns = built["dns"]["rules"].as_array().unwrap();
        let custom_dns_start = usize::from(route_mode == RouteMode::Rule);
        assert_eq!(dns[custom_dns_start]["domain"], "pinned.example");
        assert_eq!(dns[custom_dns_start + 1]["action"], "reject");
        assert_eq!(
            dns[custom_dns_start + 2],
            json!({"domain":["api.deepseek.com", "blocked.example", "pinned.example", "sub.example"], "action":"route", "server":"local"})
        );
        assert!(!built.to_string().contains("token=secret"));
    }
}

#[test]
fn ai_bootstrap_direct_rule_survives_global_mode_and_respects_custom_rule_override() {
    for route_mode in [RouteMode::Rule, RouteMode::Global] {
        let config = Config {
            route_mode,
            custom_rules: vec![
                r#"{"domain":"api.deepseek.com","action":"route","outbound":"manual"}"#.into(),
            ],
            ..Default::default()
        };
        let (built, _, _) = build_sing_box_config(
            &config,
            vec!["manual".into()],
            vec![json!({"type":"trojan", "tag":"manual", "server":"192.0.2.1", "server_port":443, "password":"fixture"})],
            vec![],
            vec![],
        )
        .unwrap();

        let rules = built["route"]["rules"].as_array().unwrap();
        let custom_idx = rules
            .iter()
            .position(|rule| rule["domain"] == "api.deepseek.com" && rule["outbound"] == "manual")
            .expect("explicit custom rule for api.deepseek.com must be present");
        let bootstrap_idx = rules
            .iter()
            .position(|rule| {
                rule["domain"] == json!(["api.deepseek.com"]) && rule["outbound"] == "direct"
            })
            .expect("built-in bootstrap direct rule for api.deepseek.com must be present");
        assert!(
            custom_idx < bootstrap_idx,
            "explicit user custom rule must precede built-in bootstrap fallback"
        );

        let dns_rules = built["dns"]["rules"].as_array().unwrap();
        let custom_dns_idx = dns_rules
            .iter()
            .position(|rule| {
                rule["domain"] == "api.deepseek.com" && rule["server"] == "custom-node-dns:manual"
            })
            .expect("explicit custom DNS rule must be present");
        let bootstrap_dns_idx = dns_rules
            .iter()
            .position(|rule| {
                rule["domain"] == json!(["api.deepseek.com"]) && rule["server"] == "local"
            })
            .expect("built-in bootstrap local DNS rule must be present");
        assert!(custom_dns_idx < bootstrap_dns_idx);
    }
}

#[test]
fn build_sing_box_config_renames_duplicate_outbound_tags() {
    let config = Config {
        port: None,
        subs: vec![],
        nodes: vec![],
        custom_rules: vec![],
        route_mode: Default::default(),
        node_select: Default::default(),
        max_multiplier: None,
        disabled_nodes: Default::default(),
        ..Default::default()
    };

    let my_outbounds = vec![json!({
        "type": "hysteria2",
        "tag": "dup",
        "server": "manual.example.com",
        "server_port": 443,
        "password": "manual-secret"
    })];
    let final_outbounds = vec![
        json!({
            "type": "hysteria2",
            "tag": "dup",
            "server": "sub1.example.com",
            "server_port": 443,
            "password": "sub-secret-1"
        }),
        json!({
            "type": "shadowsocks",
            "tag": "dup",
            "server": "sub2.example.com",
            "server_port": 8388,
            "method": "2022-blake3-aes-128-gcm",
            "password": "sub-secret-2"
        }),
    ];

    let (built, _skipped, _) = build_sing_box_config(
        &config,
        vec!["dup".to_string()],
        my_outbounds,
        vec!["dup".to_string(), "dup".to_string()],
        final_outbounds,
    )
    .unwrap();

    let selector = built["outbounds"][0]["outbounds"].as_array().unwrap();
    let selector_tags: Vec<_> = selector
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    assert_eq!(selector_tags, vec!["dup", "dup (2)", "dup (3)"]);

    let all_outbounds = built["outbounds"].as_array().unwrap();
    assert_eq!(all_outbounds[2]["tag"], "dup");
    assert_eq!(all_outbounds[3]["tag"], "dup (2)");
    assert_eq!(all_outbounds[4]["tag"], "dup (3)");
}

#[test]
fn build_sing_box_config_renames_tags_reserved_by_template() {
    let config = Config {
        port: None,
        subs: vec![],
        nodes: vec![],
        custom_rules: vec![],
        route_mode: Default::default(),
        node_select: Default::default(),
        max_multiplier: None,
        disabled_nodes: Default::default(),
        ..Default::default()
    };

    let my_outbounds = vec![
        json!({
            "type": "hysteria2",
            "tag": "proxy",
            "server": "proxy.example.com",
            "server_port": 443,
            "password": "proxy-secret"
        }),
        json!({
            "type": "hysteria2",
            "tag": "direct",
            "server": "direct.example.com",
            "server_port": 443,
            "password": "direct-secret"
        }),
    ];

    let (built, _skipped, _) = build_sing_box_config(
        &config,
        vec!["proxy".to_string(), "direct".to_string()],
        my_outbounds,
        vec![],
        vec![],
    )
    .unwrap();

    let selector = built["outbounds"][0]["outbounds"].as_array().unwrap();
    let selector_tags: Vec<_> = selector
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    assert_eq!(selector_tags, vec!["proxy (2)", "direct (2)"]);

    let all_outbounds = built["outbounds"].as_array().unwrap();
    assert_eq!(all_outbounds[0]["tag"], "proxy");
    assert_eq!(all_outbounds[1]["tag"], "direct");
    assert_eq!(all_outbounds[2]["tag"], "proxy (2)");
    assert_eq!(all_outbounds[3]["tag"], "direct (2)");
}

#[test]
fn build_sing_box_config_errors_when_no_nodes_available() {
    let config = Config {
        port: None,
        subs: vec![],
        nodes: vec![],
        custom_rules: vec![],
        route_mode: Default::default(),
        node_select: Default::default(),
        max_multiplier: None,
        disabled_nodes: Default::default(),
        ..Default::default()
    };

    let err = build_sing_box_config(&config, vec![], vec![], vec![], vec![]).unwrap_err();

    assert!(err.is_no_usable_nodes());
    assert!(err
        .to_string()
        .contains("No usable nodes available after parsing and filtering"));
}

#[test]
fn collect_manual_outbounds_handles_empty_nodes() {
    let config = Config {
        port: None,
        subs: vec![],
        nodes: vec![],
        custom_rules: vec![],
        route_mode: Default::default(),
        node_select: Default::default(),
        max_multiplier: None,
        disabled_nodes: Default::default(),
        ..Default::default()
    };

    let (outbounds, names) = collect_manual_outbounds(&config);

    assert!(outbounds.is_empty());
    assert!(names.is_empty());
}

#[test]
fn collect_manual_outbounds_handles_all_invalid_nodes() {
    let config = Config {
        port: None,
        subs: vec![],
        nodes: vec![
            "not-json".to_string(),
            r#"{}"#.to_string(),                   // Valid JSON but no tag
            r#"{"type":"hysteria2"}"#.to_string(), // Valid JSON but no tag
        ],
        custom_rules: vec![],
        route_mode: Default::default(),
        node_select: Default::default(),
        max_multiplier: None,
        disabled_nodes: Default::default(),
        ..Default::default()
    };

    let (outbounds, names) = collect_manual_outbounds(&config);

    // All nodes fail validation (missing required fields)
    assert!(outbounds.is_empty());
    assert!(names.is_empty());
}

#[test]
fn build_sing_box_config_preserves_node_order() {
    let config = Config {
        port: None,
        subs: vec![],
        nodes: vec![],
        custom_rules: vec![],
        route_mode: Default::default(),
        node_select: Default::default(),
        max_multiplier: None,
        disabled_nodes: Default::default(),
        ..Default::default()
    };

    let my_outbounds = vec![
        json!({"type": "hysteria2", "tag": "node-1", "server": "s1.example.com", "server_port": 443, "password": "p1"}),
        json!({"type": "hysteria2", "tag": "node-2", "server": "s2.example.com", "server_port": 443, "password": "p2"}),
        json!({"type": "hysteria2", "tag": "node-3", "server": "s3.example.com", "server_port": 443, "password": "p3"}),
    ];

    let (built, _skipped, _) = build_sing_box_config(
        &config,
        vec![
            "node-1".to_string(),
            "node-2".to_string(),
            "node-3".to_string(),
        ],
        my_outbounds,
        vec![],
        vec![],
    )
    .unwrap();

    let selector = built["outbounds"][0]["outbounds"].as_array().unwrap();
    assert_eq!(selector.len(), 3);
    assert_eq!(selector[0], "node-1");
    assert_eq!(selector[1], "node-2");
    assert_eq!(selector[2], "node-3");
}

#[test]
fn build_sing_box_config_handles_no_custom_rules() {
    let config = Config {
        port: None,
        subs: vec![],
        nodes: vec![],
        custom_rules: vec![],
        route_mode: Default::default(),
        node_select: Default::default(),
        max_multiplier: None,
        disabled_nodes: Default::default(),
        ..Default::default()
    };

    let my_outbounds = vec![json!({
        "type": "hysteria2",
        "tag": "manual-a",
        "server": "manual.example.com",
        "server_port": 443,
        "password": "secret"
    })];

    let (built, _skipped, _) = build_sing_box_config(
        &config,
        vec!["manual-a".to_string()],
        my_outbounds,
        vec![],
        vec![],
    )
    .unwrap();

    let rules = built["route"]["rules"].as_array().unwrap();
    // Should have the 5 default direct-split rules plus the built-in AI bootstrap direct rule.
    assert_eq!(rules.len(), 6);
    assert_eq!(
        rules[5],
        json!({"domain":["api.deepseek.com"], "action":"route", "outbound":"direct"})
    );
}

#[test]
fn build_sing_box_config_splits_direct_route_rules() {
    let config = Config {
        port: None,
        subs: vec![],
        nodes: vec![],
        custom_rules: vec![],
        route_mode: Default::default(),
        node_select: Default::default(),
        max_multiplier: None,
        disabled_nodes: Default::default(),
        ..Default::default()
    };

    let my_outbounds = vec![json!({
        "type": "hysteria2",
        "tag": "manual-a",
        "server": "manual.example.com",
        "server_port": 443,
        "password": "secret"
    })];

    let (built, _skipped, _) = build_sing_box_config(
        &config,
        vec!["manual-a".to_string()],
        my_outbounds,
        vec![],
        vec![],
    )
    .unwrap();

    let rules = built["route"]["rules"].as_array().unwrap();

    assert_eq!(rules[2]["ip_is_private"], true);
    assert_eq!(rules[2]["outbound"], "direct");
    assert!(rules[2].get("rule_set").is_none());

    assert_eq!(rules[3]["rule_set"], json!(["chinasite"]));
    assert_eq!(rules[3]["outbound"], "direct");
    assert!(rules[3].get("ip_is_private").is_none());

    assert_eq!(rules[4]["rule_set"], json!(["chinaip"]));
    assert_eq!(rules[4]["outbound"], "direct");
    assert!(rules[4].get("ip_is_private").is_none());

    let dns_rules = built["dns"]["rules"].as_array().unwrap();
    assert_eq!(dns_rules.len(), 2);
    assert_eq!(dns_rules[0]["rule_set"], json!(["chinasite"]));
    assert_eq!(dns_rules[0]["server"], "local");
    assert_eq!(
        dns_rules[1],
        json!({"domain":["api.deepseek.com"], "action":"route", "server":"local"})
    );

    assert_eq!(built["dns"]["disable_cache"], false);
    assert_eq!(built["dns"]["reverse_mapping"], true);
    assert_eq!(built["dns"]["cache_capacity"], 4096);
    assert_eq!(built["dns"]["optimistic"]["enabled"], true);
    assert_eq!(built["dns"]["optimistic"]["timeout"], "8h");

    let dns_servers = built["dns"]["servers"].as_array().unwrap();
    let cfdns = dns_servers
        .iter()
        .find(|server| server["tag"] == "cfdns")
        .unwrap();
    assert_eq!(cfdns["type"], "https");
    assert_eq!(cfdns["server"], "1.1.1.1");
    assert_eq!(cfdns["detour"], "proxy");

    let local = dns_servers
        .iter()
        .find(|server| server["tag"] == "local")
        .unwrap();
    assert_eq!(local["type"], "udp");
    assert_eq!(local["server"], "223.5.5.5");
    assert!(local.get("detour").is_none());

    assert!(dns_servers
        .iter()
        .all(|server| server["type"] != "fakeip" && server["tag"] != "fakeip"));

    assert_eq!(built["experimental"]["cache_file"]["enabled"], true);
    assert_eq!(built["experimental"]["cache_file"]["path"], "cache.db");
    assert_eq!(built["experimental"]["cache_file"]["store_dns"], true);
}

#[test]
fn build_sing_box_config_binds_clash_api_to_localhost() {
    let config = Config {
        port: None,
        subs: vec![],
        nodes: vec![],
        custom_rules: vec![],
        route_mode: Default::default(),
        node_select: Default::default(),
        max_multiplier: None,
        disabled_nodes: Default::default(),
        ..Default::default()
    };

    let (built, _skipped, _) = build_sing_box_config(
        &config,
        vec!["manual-a".to_string()],
        vec![json!({
            "type": "hysteria2",
            "tag": "manual-a",
            "server": "manual.example.com",
            "server_port": 443,
            "password": "secret"
        })],
        vec![],
        vec![],
    )
    .unwrap();

    assert_eq!(
        built["experimental"]["clash_api"]["external_controller"],
        crate::services::singbox::CLASH_API_HOST
    );
}

#[test]
fn build_sing_box_config_ignores_all_invalid_custom_rules() {
    let config = Config {
        port: None,
        subs: vec![],
        nodes: vec![],
        custom_rules: vec![
            "not-json".to_string(),
            "{invalid".to_string(),
            "".to_string(),
        ],
        route_mode: Default::default(),
        node_select: Default::default(),
        max_multiplier: None,
        disabled_nodes: Default::default(),
        ..Default::default()
    };

    let my_outbounds = vec![json!({
        "type": "hysteria2",
        "tag": "manual-a",
        "server": "manual.example.com",
        "server_port": 443,
        "password": "secret"
    })];

    let (built, _skipped, _) = build_sing_box_config(
        &config,
        vec!["manual-a".to_string()],
        my_outbounds,
        vec![],
        vec![],
    )
    .unwrap();

    let rules = built["route"]["rules"].as_array().unwrap();
    // Should have only the default direct-split rules plus the built-in AI bootstrap direct rule.
    assert_eq!(rules.len(), 6);
}

#[test]
fn build_sing_box_config_wires_access_ports_and_fails_closed_on_missing_or_broken_detour() {
    use crate::models::AccessPortConfig;
    use crate::services::config::builder::blocked_access_ports_for_runtime;

    let config = Config {
        access_ports: vec![
            AccessPortConfig {
                revision: None,
                id: "shop-us".to_string(),
                name: "Amazon US Store 1".to_string(),
                port: 20101,
                outbound: "us-static".to_string(),
                username: Some("store1".to_string()),
                password: Some("secret-1".to_string()),
            },
            AccessPortConfig {
                revision: None,
                id: "shop-broken-chain".to_string(),
                name: "TikTok UK Store".to_string(),
                port: 20102,
                outbound: "uk-static-broken".to_string(),
                username: None,
                password: None,
            },
            AccessPortConfig {
                revision: None,
                id: "shop-missing".to_string(),
                name: "Shopify EU Store".to_string(),
                port: 20103,
                outbound: "deleted-node".to_string(),
                username: None,
                password: None,
            },
        ],
        custom_rules: vec![
            r#"{"source_ip_cidr":"192.168.8.180/32","action":"route","outbound":"direct"}"#
                .to_string(),
        ],
        ..Default::default()
    };

    let my_names = vec![
        "hk-relay".to_string(),
        "us-static".to_string(),
        "uk-static-broken".to_string(),
    ];
    let my_outbounds = vec![
        json!({
            "type": "hysteria2",
            "tag": "hk-relay",
            "server": "hk.example.com",
            "server_port": 443,
            "password": "secret"
        }),
        json!({
            "type": "socks",
            "tag": "us-static",
            "server": "198.51.100.10",
            "server_port": 1080,
            "version": "5",
            "detour": "hk-relay"
        }),
        json!({
            "type": "socks",
            "tag": "uk-static-broken",
            "server": "198.51.100.20",
            "server_port": 1080,
            "version": "5",
            "detour": "missing-relay"
        }),
    ];

    let (built, _skipped, _) =
        build_sing_box_config(&config, my_names, my_outbounds, vec![], vec![]).unwrap();

    // 1. Mixed inbounds emitted after tun-in with optional auth
    let inbounds = built["inbounds"].as_array().unwrap();
    assert_eq!(inbounds.len(), 4);
    assert_eq!(inbounds[1]["type"], "mixed");
    assert_eq!(inbounds[1]["tag"], "access-port:shop-us");
    assert_eq!(inbounds[1]["listen_port"], 20101);
    assert_eq!(inbounds[1]["users"][0]["username"], "store1");
    assert_eq!(inbounds[2]["tag"], "access-port:shop-broken-chain");
    assert!(inbounds[2].get("users").is_none());

    // 2. Route rules place access ports ahead of chinasite/chinaip and source_ip_cidr,
    // and rewrite broken detour / missing outbound ports to action: "reject"
    let route_rules = built["route"]["rules"].as_array().unwrap();
    assert_eq!(
        route_rules[3],
        json!({"inbound": ["access-port:shop-us"], "action": "route", "outbound": "us-static"})
    );
    assert_eq!(
        route_rules[4],
        json!({"inbound": ["access-port:shop-broken-chain"], "action": "reject"})
    );
    assert_eq!(
        route_rules[5],
        json!({"inbound": ["access-port:shop-missing"], "action": "reject"})
    );

    // 3. DNS rules mirror access ports at index 0 ahead of chinasite
    let dns_rules = built["dns"]["rules"].as_array().unwrap();
    assert_eq!(
        dns_rules[0],
        json!({"inbound": ["access-port:shop-us"], "action": "route", "server": "custom-node-dns:us-static"})
    );
    assert_eq!(
        dns_rules[1],
        json!({"inbound": ["access-port:shop-broken-chain"], "action": "reject"})
    );
    assert_eq!(
        dns_rules[2],
        json!({"inbound": ["access-port:shop-missing"], "action": "reject"})
    );

    // 4. Runtime blocked diagnostics report both broken-detour and deleted-node ports
    let blocked = blocked_access_ports_for_runtime(&config.access_ports, &built);
    let blocked_ids: Vec<&str> = blocked.iter().map(|b| b.id.as_str()).collect();
    assert_eq!(blocked_ids, vec!["shop-broken-chain", "shop-missing"]);
}
