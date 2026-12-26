use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use axum::{
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
    routing::get,
    Router,
};

use super::{
    binary_asset_and_digest, current_arch_asset_name, decide_pending_upgrade, get_version_info,
    get_version_info_with_endpoints, parse_redirect_tag, parse_semver_tag, parse_sha256_sidecar,
    probe_and_update_cache, release_is_newer_than_current, resolve_upgrade_asset,
    stdout_version_matches_release, version_info_from_release, PendingUpgradeAction,
    ReleaseEndpoints, UpgradePending,
};
use crate::models::{Config, GitHubAsset, GitHubRelease, VersionCheckStatus};
use crate::platform::upgrade_supported;
use crate::state::{CachedRelease, VersionCache};
use crate::test_support::app_state;

#[cfg(not(windows))]
use super::{
    current_version, mark_upgrade_healthy_at, upgrade_pending_path, upgrade_requires_rollback,
    write_upgrade_pending,
};

#[cfg(not(windows))]
#[test]
fn pending_upgrade_rolls_back_only_after_an_unhealthy_second_boot() {
    let dir = std::env::temp_dir().join(format!(
        "harbor-upgrade-marker-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let executable = dir.join("harbor");
    let backup = std::path::PathBuf::from(format!("{}.bak", executable.display()));
    std::fs::write(&executable, b"new").unwrap();
    std::fs::write(&backup, b"old").unwrap();
    write_upgrade_pending(
        &upgrade_pending_path(&executable),
        &UpgradePending {
            expected_version: current_version(),
            state: "installed".to_string(),
            boot_pid: None,
        },
    )
    .unwrap();

    assert!(!upgrade_requires_rollback(&executable).unwrap());
    let marker: UpgradePending =
        serde_json::from_slice(&std::fs::read(upgrade_pending_path(&executable)).unwrap()).unwrap();
    assert_eq!(marker.state, "booting");
    assert_eq!(marker.boot_pid, Some(std::process::id()));
    assert!(!upgrade_requires_rollback(&executable).unwrap());

    write_upgrade_pending(
        &upgrade_pending_path(&executable),
        &UpgradePending {
            boot_pid: Some(u32::MAX),
            ..marker
        },
    )
    .unwrap();
    assert!(upgrade_requires_rollback(&executable).unwrap());

    mark_upgrade_healthy_at(&executable);
    assert!(
        backup.exists(),
        "another boot cannot acknowledge the failed boot"
    );
    write_upgrade_pending(
        &upgrade_pending_path(&executable),
        &UpgradePending {
            expected_version: current_version(),
            state: "booting".to_string(),
            boot_pid: Some(std::process::id()),
        },
    )
    .unwrap();
    mark_upgrade_healthy_at(&executable);
    assert!(!backup.exists());
    assert!(!upgrade_pending_path(&executable).exists());
    assert!(executable.exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(not(windows))]
#[test]
fn health_confirmation_preserves_unowned_and_unbooted_upgrade_markers() {
    let root = tempfile::tempdir().unwrap();
    let executable = root.path().join("harbor");
    let backup = executable.with_extension("bak");
    let pending = upgrade_pending_path(&executable);
    std::fs::write(&backup, "previous executable").unwrap();
    let current = current_version();
    for (version, state, pid) in [
        (current.as_str(), "installed", None),
        (current.as_str(), "installed", Some(std::process::id())),
        ("v999.0.0", "booting", Some(std::process::id())),
        (current.as_str(), "booting", Some(u32::MAX)),
        (current.as_str(), "booting", None),
    ] {
        write_upgrade_pending(
            &pending,
            &UpgradePending {
                expected_version: version.to_string(),
                state: state.to_string(),
                boot_pid: pid,
            },
        )
        .unwrap();
        let before = std::fs::read(&pending).unwrap();
        mark_upgrade_healthy_at(&executable);
        assert_eq!(std::fs::read(&pending).unwrap(), before);
        assert!(backup.exists());
    }
    std::fs::write(&pending, "incomplete JSON").unwrap();
    mark_upgrade_healthy_at(&executable);
    assert!(pending.exists() && backup.exists());
}

#[test]
fn parse_semver_tag_accepts_prefixed_and_unprefixed() {
    assert!(parse_semver_tag("v1.2.3").is_some());
    assert!(parse_semver_tag("1.2.3").is_some());
}

#[test]
fn parse_semver_tag_rejects_invalid() {
    assert!(parse_semver_tag("v1.2").is_none());
    assert!(parse_semver_tag("not-a-version").is_none());
}

#[test]
fn release_is_newer_than_current_semver() {
    assert!(release_is_newer_than_current("v0.9.9", "v0.10.0"));
    assert!(release_is_newer_than_current("v1.2.9", "v1.3.0"));
    assert!(!release_is_newer_than_current("v1.0.0", "v1.0.0"));
    assert!(!release_is_newer_than_current("v2.0.0", "v1.9.9"));
}

#[test]
fn release_is_newer_than_current_pre_release() {
    assert!(release_is_newer_than_current("v1.0.0-beta", "v1.0.0"));
    assert!(!release_is_newer_than_current("v1.0.0", "v1.0.0-beta"));
}

#[test]
fn release_asset_requires_a_valid_github_sha256_digest() {
    let asset_name = "harbor-linux-amd64";
    let mut release: GitHubRelease = serde_json::from_value(serde_json::json!({
        "tag_name": "v99.0.0",
        "assets": [{"name": asset_name, "browser_download_url": "https://example.com/harbor", "size": 1}]
    })).unwrap();
    assert!(binary_asset_and_digest(&release, asset_name).is_err());
    for invalid in [
        "".to_string(),
        "sha256:abc".to_string(),
        format!("sha512:{}", "a".repeat(64)),
        format!("sha256:{}", "g".repeat(64)),
    ] {
        release.assets[0].digest = Some(invalid);
        assert!(binary_asset_and_digest(&release, asset_name).is_err());
    }
    release.assets[0].digest = Some(format!("sha256:{}", "AB".repeat(32)));
    let (asset, digest) = binary_asset_and_digest(&release, asset_name).unwrap();
    assert_eq!(asset.name, asset_name);
    assert_eq!(digest, "ab".repeat(32));
    assert!(binary_asset_and_digest(&release, "harbor-linux-arm64").is_err());
}

#[test]
fn stdout_version_matches_release_requires_harbor_and_tag_or_version() {
    assert!(stdout_version_matches_release(
        "harbor v0.12.2\n",
        "v0.12.2"
    ));
    assert!(stdout_version_matches_release(
        "harbor-cli v1.0.0\n",
        "v1.0.0"
    ));
    assert!(!stdout_version_matches_release("other v1.0.0\n", "v1.0.0"));
}

#[test]
fn current_arch_asset_name_matches_supported_targets() {
    if cfg!(windows) {
        assert_eq!(current_arch_asset_name(), None);
    } else if cfg!(target_arch = "x86_64") {
        assert_eq!(current_arch_asset_name(), Some("harbor-linux-amd64"));
    } else if cfg!(target_arch = "aarch64") {
        assert_eq!(current_arch_asset_name(), Some("harbor-linux-arm64"));
    } else {
        assert_eq!(current_arch_asset_name(), None);
    }
}

#[tokio::test]
async fn version_info_skips_github_when_kernel_is_down() {
    let info = get_version_info(&app_state(Config::default())).await;
    assert_eq!(info.upgrade_supported, upgrade_supported());
    assert!(!info.has_update);
    assert!(info.latest.is_none());
    assert!(info.download_url.is_none());
    assert_eq!(info.check_status, Some(VersionCheckStatus::Skipped));
    assert_eq!(info.stale, None);
}

#[test]
fn parse_redirect_tag_validates_origin_path_and_semver() {
    let prefix = "https://github.com/YUxiangLuo/miao/releases/";
    assert_eq!(
        parse_redirect_tag(
            "https://github.com/YUxiangLuo/miao/releases/tag/v0.56.0",
            prefix
        ),
        Some((
            "v0.56.0".to_string(),
            "https://github.com/YUxiangLuo/miao/releases/tag/v0.56.0".to_string()
        ))
    );
    assert_eq!(
        parse_redirect_tag("/YUxiangLuo/miao/releases/tag/v1.2.3", prefix),
        Some((
            "v1.2.3".to_string(),
            "https://github.com/YUxiangLuo/miao/releases/tag/v1.2.3".to_string()
        ))
    );
    for invalid in [
        "https://evil.example.com/YUxiangLuo/miao/releases/tag/v0.56.0",
        "http://github.com/YUxiangLuo/miao/releases/tag/v0.56.0",
        "https://github.com/YUxiangLuo/miao/releases/tag/v0.56.0?foo=1",
        "https://github.com/YUxiangLuo/miao/releases/tag/v0.56.0#top",
        "https://github.com/YUxiangLuo/miao/releases/tag/v0.56.0/extra",
        "https://github.com/YUxiangLuo/miao/releases/tag/not-semver",
        "https://github.com/YUxiangLuo/miao/releases",
        "",
    ] {
        assert_eq!(
            parse_redirect_tag(invalid, prefix),
            None,
            "should reject {invalid}"
        );
    }
}

#[test]
fn parse_sha256_sidecar_enforces_exact_format_and_filename() {
    let digest = "ab".repeat(32);
    let upper = "AB".repeat(32);
    assert_eq!(
        parse_sha256_sidecar(
            &format!("{digest}  harbor-linux-amd64\n"),
            "harbor-linux-amd64"
        )
        .unwrap(),
        digest
    );
    assert_eq!(
        parse_sha256_sidecar(
            &format!("{upper} *harbor-linux-amd64"),
            "harbor-linux-amd64"
        )
        .unwrap(),
        digest
    );
    assert_eq!(
        parse_sha256_sidecar(
            &format!("{digest}  ./harbor-linux-arm64"),
            "harbor-linux-arm64"
        )
        .unwrap(),
        digest
    );
    for bad in [
        "",
        &digest,
        &format!("{digest}  harbor-linux-arm64"),
        "short  harbor-linux-amd64",
        &format!("{}  harbor-linux-amd64", "g".repeat(64)),
        &format!("{digest}  harbor-linux-amd64 extra"),
        &format!("{digest}  harbor-linux-amd64\n{digest}  harbor-linux-arm64"),
    ] {
        assert!(
            parse_sha256_sidecar(bad, "harbor-linux-amd64").is_err(),
            "should reject sidecar: {bad:?}"
        );
    }
}

async fn spawn_mock_release_server(
    router: Router,
) -> (ReleaseEndpoints, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let base = format!("http://{addr}");
    let endpoints = ReleaseEndpoints {
        web_latest_url: format!("{base}/YUxiangLuo/miao/releases/latest"),
        web_releases_prefix: format!("{base}/YUxiangLuo/miao/releases/"),
        api_latest_url: format!("{base}/repos/YUxiangLuo/miao/releases/latest"),
        api_tag_prefix: format!("{base}/repos/YUxiangLuo/miao/releases/tags/"),
    };
    (endpoints, handle)
}

#[tokio::test]
async fn web_redirect_primary_detects_update_without_touching_api() {
    let web_hits = Arc::new(AtomicUsize::new(0));
    let api_hits = Arc::new(AtomicUsize::new(0));
    let web_hits_c = web_hits.clone();
    let api_hits_c = api_hits.clone();

    let app = Router::new()
        .route(
            "/YUxiangLuo/miao/releases/latest",
            get(move || {
                let hits = web_hits_c.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::FOUND,
                        [(header::LOCATION, "/YUxiangLuo/miao/releases/tag/v99.1.0")],
                    )
                }
            }),
        )
        .route(
            "/repos/YUxiangLuo/miao/releases/latest",
            get(move || {
                let hits = api_hits_c.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    StatusCode::FORBIDDEN
                }
            }),
        );
    let (endpoints, server) = spawn_mock_release_server(app).await;
    let state = app_state(Config::default());

    let info = get_version_info_with_endpoints(&state, true, &endpoints).await;
    assert_eq!(web_hits.load(Ordering::SeqCst), 1);
    assert_eq!(api_hits.load(Ordering::SeqCst), 0);
    assert_eq!(info.latest.as_deref(), Some("v99.1.0"));
    assert!(info.has_update);
    assert_eq!(info.check_status, Some(VersionCheckStatus::Ok));
    assert_eq!(info.stale, None);
    assert!(info.checked_at_unix.is_some());
    assert!(info.download_url.is_some());

    server.abort();
}

#[tokio::test]
async fn api_fallback_supports_etag_304_and_rate_limit_preserves_stale_cache() {
    let api_calls = Arc::new(AtomicUsize::new(0));
    let mode = Arc::new(AtomicUsize::new(0)); // 0=200+etag, 1=304, 2=403 rate limit
    let api_calls_c = api_calls.clone();
    let mode_c = mode.clone();

    let app = Router::new()
        .route(
            "/YUxiangLuo/miao/releases/latest",
            get(|| async { StatusCode::BAD_GATEWAY }),
        )
        .route(
            "/repos/YUxiangLuo/miao/releases/latest",
            get(move |headers: HeaderMap| {
                let calls = api_calls_c.clone();
                let mode = mode_c.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    match mode.load(Ordering::SeqCst) {
                        0 => {
                            let mut resp_headers = HeaderMap::new();
                            resp_headers.insert(header::ETAG, HeaderValue::from_static("W/\"tag-99\""));
                            (
                                StatusCode::OK,
                                resp_headers,
                                serde_json::json!({
                                    "tag_name": "v99.2.0",
                                    "html_url": "https://github.com/YUxiangLuo/miao/releases/tag/v99.2.0",
                                    "assets": []
                                })
                                .to_string(),
                            )
                                .into_response()
                        }
                        1 => {
                            assert_eq!(
                                headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()),
                                Some("W/\"tag-99\"")
                            );
                            StatusCode::NOT_MODIFIED.into_response()
                        }
                        _ => {
                            let mut resp_headers = HeaderMap::new();
                            resp_headers.insert(
                                header::HeaderName::from_static("x-ratelimit-remaining"),
                                HeaderValue::from_static("0"),
                            );
                            (
                                StatusCode::FORBIDDEN,
                                resp_headers,
                                r#"{"message":"API rate limit exceeded"}"#,
                            )
                                .into_response()
                        }
                    }
                }
            }),
        );

    let (endpoints, server) = spawn_mock_release_server(app).await;
    let state = app_state(Config::default());

    let first = get_version_info_with_endpoints(&state, true, &endpoints).await;
    assert_eq!(first.latest.as_deref(), Some("v99.2.0"));
    assert!(first.has_update);
    assert_eq!(first.check_status, Some(VersionCheckStatus::Ok));
    assert_eq!(first.stale, None);

    // 304 Not Modified reuses cached release cleanly.
    mode.store(1, Ordering::SeqCst);
    let second = get_version_info_with_endpoints(&state, true, &endpoints).await;
    assert_eq!(second.latest.as_deref(), Some("v99.2.0"));
    assert!(second.has_update);
    assert_eq!(second.check_status, Some(VersionCheckStatus::Ok));
    assert_eq!(second.stale, None);

    // 403 rate limit must NOT erase the previously detected update.
    mode.store(2, Ordering::SeqCst);
    let third = get_version_info_with_endpoints(&state, true, &endpoints).await;
    assert_eq!(third.latest.as_deref(), Some("v99.2.0"));
    assert!(third.has_update);
    assert_eq!(third.stale, Some(true));
    assert_eq!(third.check_status, Some(VersionCheckStatus::RateLimited));
    assert!(third.check_error.is_some());

    // Passive skip while kernel is down still preserves cached release as stale.
    let passive = get_version_info_with_endpoints(&state, false, &endpoints).await;
    assert_eq!(passive.latest.as_deref(), Some("v99.2.0"));
    assert!(passive.has_update);
    assert_eq!(passive.stale, Some(true));
    assert_eq!(passive.check_status, Some(VersionCheckStatus::Skipped));

    assert_eq!(api_calls.load(Ordering::SeqCst), 3);
    server.abort();
}

#[tokio::test]
async fn singleflight_coalesces_concurrent_cold_probes() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_c = hits.clone();
    let app = Router::new().route(
        "/YUxiangLuo/miao/releases/latest",
        get(move || {
            let hits = hits_c.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, "/YUxiangLuo/miao/releases/tag/v99.3.0")],
                )
            }
        }),
    );
    let (endpoints, server) = spawn_mock_release_server(app).await;
    let state = app_state(Config::default());

    let mut tasks = Vec::new();
    for _ in 0..5 {
        let s = state.clone();
        let ep = endpoints.clone();
        tasks.push(tokio::spawn(async move {
            probe_and_update_cache(&s, &ep, false).await
        }));
    }
    for task in tasks {
        let (cached, _) = task.await.unwrap().unwrap();
        assert_eq!(cached.tag_name, "v99.3.0");
    }
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn resolve_upgrade_asset_falls_back_to_sidecar_sha256_when_api_rate_limited() {
    let expected_hex = "cd".repeat(32);
    let sidecar_body = format!("{expected_hex}  harbor-linux-amd64\n");
    let sidecar_hits = Arc::new(AtomicUsize::new(0));
    let sidecar_hits_c = sidecar_hits.clone();

    let app = Router::new()
        .route(
            "/repos/YUxiangLuo/miao/releases/tags/v99.4.0",
            get(|| async {
                let mut headers = HeaderMap::new();
                headers.insert(
                    header::HeaderName::from_static("x-ratelimit-remaining"),
                    HeaderValue::from_static("0"),
                );
                (StatusCode::FORBIDDEN, headers, "API rate limit exceeded")
            }),
        )
        .route(
            "/YUxiangLuo/miao/releases/download/v99.4.0/harbor-linux-amd64.sha256",
            get(move || {
                let hits = sidecar_hits_c.clone();
                let body = sidecar_body.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, body)
                }
            }),
        );
    let (endpoints, server) = spawn_mock_release_server(app).await;
    let state = app_state(Config::default());
    let cached = CachedRelease {
        tag_name: "v99.4.0".to_string(),
        html_url: format!("{}tag/v99.4.0", endpoints.web_releases_prefix),
        api_release: None,
        etag: None,
    };

    let spec = resolve_upgrade_asset(
        &state.version_api_client,
        &endpoints,
        &cached,
        "harbor-linux-amd64",
    )
    .await
    .unwrap();
    assert_eq!(sidecar_hits.load(Ordering::SeqCst), 1);
    assert_eq!(spec.expected_hex, expected_hex);
    assert_eq!(spec.expected_size, 0);
    assert_eq!(
        spec.url,
        format!(
            "{}download/v99.4.0/harbor-linux-amd64",
            endpoints.web_releases_prefix
        )
    );
    server.abort();
}

#[tokio::test]
async fn resolve_upgrade_asset_prefers_api_digest_when_available() {
    let api_hex = "ef".repeat(32);
    let sidecar_hits = Arc::new(AtomicUsize::new(0));
    let sidecar_hits_c = sidecar_hits.clone();
    let api_payload = serde_json::json!({
        "tag_name": "v99.5.0",
        "assets": [{
            "name": "harbor-linux-amd64",
            "browser_download_url": "https://example.com/harbor-linux-amd64",
            "size": 12345,
            "digest": format!("sha256:{api_hex}")
        }]
    })
    .to_string();

    let app = Router::new()
        .route(
            "/repos/YUxiangLuo/miao/releases/tags/v99.5.0",
            get(move || {
                let body = api_payload.clone();
                async move { (StatusCode::OK, body) }
            }),
        )
        .route(
            "/YUxiangLuo/miao/releases/download/v99.5.0/harbor-linux-amd64.sha256",
            get(move || {
                let hits = sidecar_hits_c.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    StatusCode::INTERNAL_SERVER_ERROR
                }
            }),
        );
    let (endpoints, server) = spawn_mock_release_server(app).await;
    let state = app_state(Config::default());
    state.version_cache.store(Arc::new(VersionCache::default()));
    let cached = CachedRelease {
        tag_name: "v99.5.0".to_string(),
        html_url: format!("{}tag/v99.5.0", endpoints.web_releases_prefix),
        api_release: None,
        etag: None,
    };

    let spec = resolve_upgrade_asset(
        &state.version_api_client,
        &endpoints,
        &cached,
        "harbor-linux-amd64",
    )
    .await
    .unwrap();
    assert_eq!(sidecar_hits.load(Ordering::SeqCst), 0);
    assert_eq!(spec.expected_hex, api_hex);
    assert_eq!(spec.expected_size, 12345);
    assert_eq!(spec.url, "https://example.com/harbor-linux-amd64");
    server.abort();
}

#[test]
fn version_info_reports_release_page_url_when_upgrade_unsupported() {
    let release = GitHubRelease {
        tag_name: "v99.0.0".to_string(),
        html_url: Some("https://github.com/YUxiangLuo/miao/releases/tag/v99.0.0".to_string()),
        assets: vec![GitHubAsset {
            name: "harbor-windows-amd64-setup.exe".to_string(),
            browser_download_url: "https://example.com/setup.exe".to_string(),
            size: 1,
            digest: None,
        }],
    };
    let info = version_info_from_release("v0.31.0".to_string(), &release, false);
    assert!(!info.upgrade_supported);
    assert!(info.has_update);
    assert_eq!(info.latest.as_deref(), Some("v99.0.0"));
    assert_eq!(
        info.download_url.as_deref(),
        Some("https://github.com/YUxiangLuo/miao/releases/tag/v99.0.0")
    );

    // Untrusted html_url falls back to canonical repository release tag page.
    let untrusted = GitHubRelease {
        tag_name: "v99.0.1".to_string(),
        html_url: Some("https://evil.example.com/releases/tag/v99.0.1".to_string()),
        assets: vec![],
    };
    let safe_info = version_info_from_release("v0.31.0".to_string(), &untrusted, false);
    assert_eq!(
        safe_info.download_url.as_deref(),
        Some("https://github.com/YUxiangLuo/miao/releases/tag/v99.0.1")
    );
}

#[test]
fn version_info_includes_linux_asset_url_when_upgrade_supported() {
    let release = GitHubRelease {
        tag_name: "v99.0.0".to_string(),
        html_url: Some("https://github.com/YUxiangLuo/miao/releases/tag/v99.0.0".to_string()),
        assets: vec![GitHubAsset {
            name: "harbor-linux-amd64".to_string(),
            browser_download_url: "https://example.com/harbor".to_string(),
            size: 1,
            digest: None,
        }],
    };
    let info = version_info_from_release("v0.31.0".to_string(), &release, true);
    assert!(info.upgrade_supported);
    assert!(info.has_update);
    if cfg!(all(not(windows), target_arch = "x86_64")) {
        assert_eq!(
            info.download_url.as_deref(),
            Some("https://example.com/harbor")
        );
    }
}

#[test]
fn decide_pending_upgrade_covers_all_marker_and_backup_combinations() {
    assert_eq!(
        decide_pending_upgrade(None, "v1.0.0", 42, true, |_| false),
        PendingUpgradeAction::ObserveUntracked { pid: 42 }
    );
    let installed = UpgradePending {
        expected_version: "1.0.0".to_string(),
        state: "installed".to_string(),
        boot_pid: None,
    };
    assert_eq!(
        decide_pending_upgrade(Some(&installed), "v1.0.0", 42, true, |_| false),
        PendingUpgradeAction::TransitionToBooting { pid: 42 }
    );
    assert_eq!(
        decide_pending_upgrade(Some(&installed), "v0.9.0", 42, true, |_| false),
        PendingUpgradeAction::RollbackToBackup
    );
    assert_eq!(
        decide_pending_upgrade(Some(&installed), "v0.9.0", 42, false, |_| false),
        PendingUpgradeAction::KeepBootingWindow
    );

    let booting = UpgradePending {
        expected_version: "v1.0.0".to_string(),
        state: "booting".to_string(),
        boot_pid: Some(100),
    };
    assert_eq!(
        decide_pending_upgrade(Some(&booting), "v1.0.0", 200, true, |pid| pid == 100),
        PendingUpgradeAction::KeepBootingWindow,
        "concurrent CLI launch while primary boot_pid lives must not roll back"
    );
    assert_eq!(
        decide_pending_upgrade(Some(&booting), "v1.0.0", 200, true, |_| false),
        PendingUpgradeAction::RollbackToBackup
    );
    assert_eq!(
        decide_pending_upgrade(Some(&booting), "v1.0.0", 200, false, |_| false),
        PendingUpgradeAction::KeepBootingWindow
    );
}

#[test]
fn review_version_output_requires_exact_version() {
    for actual in [
        "harbor v0.58.10",
        "harbor v0.58.1-rc.1",
        "harbor v0.58.1 (extra)",
        "harbor v0.58.1\nwarning",
        "other-harbor v0.58.1",
    ] {
        assert!(
            !stdout_version_matches_release(actual, "v0.58.1"),
            "{actual}"
        );
    }
    assert!(stdout_version_matches_release(
        "harbor 0.58.1-rc.1\n",
        "v0.58.1-rc.1"
    ));
    assert!(!stdout_version_matches_release("harbor invalid", "invalid"));
}

#[cfg(not(windows))]
#[test]
fn review_backup_after_interrupted_install() {
    let root = tempfile::tempdir().unwrap();
    let paths = super::UpgradePaths::for_exe(&root.path().join("harbor"));
    std::fs::write(&paths.current_exe, b"candidate").unwrap();
    std::fs::write(&paths.backup, b"previous").unwrap();
    // Older releases could publish the executable before creating a marker.
    assert!(!upgrade_requires_rollback(&paths.current_exe).unwrap());
    assert_eq!(std::fs::read(&paths.backup).unwrap(), b"previous");
    let mut marker: UpgradePending =
        serde_json::from_slice(&std::fs::read(&paths.pending).unwrap()).unwrap();
    marker.boot_pid = Some(u32::MAX);
    write_upgrade_pending(&paths.pending, &marker).unwrap();
    assert!(!upgrade_requires_rollback(&paths.current_exe).unwrap());
    assert!(paths.backup.exists());
    mark_upgrade_healthy_at(&paths.current_exe);
    assert!(!paths.backup.exists() && !paths.pending.exists());
}

#[cfg(unix)]
#[test]
fn upgrade_interrupted_before_atomic_publish_preserves_the_live_path() {
    use std::fs;
    for marker_written in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let paths = super::UpgradePaths::for_exe(&root.path().join("harbor"));
        fs::write(&paths.current_exe, b"previous").unwrap();
        fs::write(&paths.staged, b"candidate").unwrap();
        fs::hard_link(&paths.current_exe, &paths.backup).unwrap();
        if marker_written {
            write_upgrade_pending(
                &paths.pending,
                &UpgradePending {
                    expected_version: "v99.0.0".into(),
                    state: super::MARKER_STATE_INSTALLED.into(),
                    boot_pid: None,
                },
            )
            .unwrap();
        }
        assert!(!upgrade_requires_rollback(&paths.current_exe).unwrap());
        assert_eq!(fs::read(&paths.current_exe).unwrap(), b"previous");
        assert!(!paths.pending.exists() && !paths.backup.exists() && !paths.staged.exists());
    }
}

#[cfg(unix)]
#[test]
fn upgrade_publish_and_rollback_failures_keep_a_reachable_executable() {
    use std::fs;
    let root = tempfile::tempdir().unwrap();
    let mut paths = super::UpgradePaths::for_exe(&root.path().join("harbor"));
    fs::write(&paths.current_exe, b"previous").unwrap();
    // A marker cannot be created in a missing directory.
    let pending = paths.pending.clone();
    paths.pending = root.path().join("missing/marker");
    fs::write(&paths.staged, b"candidate").unwrap();
    assert!(super::install_staged_upgrade(&paths, &current_version()).is_err());
    assert_eq!(fs::read(&paths.current_exe).unwrap(), b"previous");
    assert!(!paths.backup.exists() && paths.staged.exists());
    // Publication fails after the marker is durable.
    paths.pending = pending;
    fs::remove_file(&paths.staged).unwrap();
    assert!(super::install_staged_upgrade(&paths, &current_version()).is_err());
    assert_eq!(fs::read(&paths.current_exe).unwrap(), b"previous");
    assert!(!paths.pending.exists() && !paths.backup.exists());

    fs::write(&paths.staged, b"candidate").unwrap();
    super::install_staged_upgrade(&paths, &current_version()).unwrap();
    assert_eq!(fs::read(&paths.current_exe).unwrap(), b"candidate");
    assert_eq!(fs::read(&paths.backup).unwrap(), b"previous");
    assert!(!upgrade_requires_rollback(&paths.current_exe).unwrap());
    let dir = super::lock_upgrade_directory(&paths).unwrap();
    let backup = paths.backup.clone();
    paths.backup = root.path().join("missing/backup");
    assert!(super::restore_upgrade_backup(&paths, &dir).is_err());
    assert_eq!(fs::read(&paths.current_exe).unwrap(), b"candidate");
    assert!(paths.pending.exists());
    paths.backup = backup;
    super::restore_upgrade_backup(&paths, &dir).unwrap();
    assert_eq!(fs::read(&paths.current_exe).unwrap(), b"previous");
    assert!(!paths.pending.exists() && !paths.backup.exists());
}

#[cfg(unix)]
#[test]
fn rollback_interrupted_after_rename_allows_future_installation() {
    let root = tempfile::tempdir().unwrap();
    let paths = super::UpgradePaths::for_exe(&root.path().join("harbor"));
    std::fs::write(&paths.current_exe, b"restored").unwrap();
    write_upgrade_pending(
        &paths.pending,
        &UpgradePending {
            expected_version: "v99.0.0".into(),
            state: super::MARKER_STATE_BOOTING.into(),
            boot_pid: Some(u32::MAX),
        },
    )
    .unwrap();
    assert!(!upgrade_requires_rollback(&paths.current_exe).unwrap());
    assert!(!paths.pending.exists());
    std::fs::write(&paths.staged, b"next").unwrap();
    super::install_staged_upgrade(&paths, &current_version()).unwrap();
    assert_eq!(std::fs::read(&paths.backup).unwrap(), b"restored");
}
