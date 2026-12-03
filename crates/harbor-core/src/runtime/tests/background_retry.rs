use super::*;
use std::sync::{atomic::Ordering, Arc};

use crate::models::{Config, NodeSelect, Region, RuntimePhase};
use crate::services::{config::SUBS_RETRYING_SLOWLY, singbox};

// The test-only initial fetch has three requests, then four outer retries.
const FAST_REQUESTS: usize = 3 + crate::runtime::startup::STARTUP_BACKGROUND_FAST_RETRIES;

fn manual_config(subscription: String) -> Config {
    Config {
        subs: vec![subscription],
        nodes: vec![serde_json::json!({
            "type": "hysteria2",
            "tag": "manual-fallback",
            "server": "192.0.2.1",
            "server_port": 443,
            "password": "test"
        })
        .to_string()],
        node_select: NodeSelect::Fastest(Region::Jp),
        ..Config::default()
    }
}

async fn wait_for_slow_retry(state: &Arc<crate::state::AppState>) {
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if state.config_warning.lock().await.as_deref() == Some(SUBS_RETRYING_SLOWLY) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("a usable manual runtime must eventually stop fast startup retries");
}

#[tokio::test]
async fn ready_kernel_with_failed_foreground_refresh_still_needs_subscription_recovery() {
    let (subscription, _calls) = eventually_available_subscription_server(usize::MAX).await;
    let config = manual_config(subscription);
    let (state, root) = local_startup_test_state(config.clone(), "ready-with-failed-refresh").await;
    assert!(initialize_runtime_locked(&config, &state).await);
    assert!(
        !crate::services::config::refresh_subscriptions_foreground(&state)
            .await
            .unwrap()
            .fetch_succeeded
    );
    assert!(state.lifecycle.snapshot().ready);
    let outcome = crate::runtime::recover_data_plane_once(&state).await;
    singbox::stop_sing_internal(&state).await;
    let _ = tokio::fs::remove_dir_all(root).await;
    assert_eq!(outcome, crate::runtime::RecoveryOutcome::RetrySubscriptions);
}

#[tokio::test]
async fn local_kernel_recovery_keeps_retrying_failed_subscriptions() {
    local_recovery_keeps_retrying(true).await;
}

#[tokio::test]
async fn background_kernel_recovery_keeps_retrying_failed_subscriptions() {
    local_recovery_keeps_retrying(false).await;
}

async fn local_recovery_keeps_retrying(initial_failure: bool) {
    let (subscription, calls) = eventually_available_subscription_server(usize::MAX).await;
    let config = manual_config(subscription);
    let (state, root) = local_startup_test_state(config.clone(), "recovery-retry-boundary").await;
    if initial_failure {
        let script = crate::test_support::FAKE_KERNEL.replace(
            "harbor_ack() {",
            "if [ ! -e first-run-failed ]; then touch first-run-failed; exit 1; fi\nharbor_ack() {",
        );
        tokio::fs::write(state.runtime_paths.runtime_dir.join("sing-box"), script)
            .await
            .unwrap();
    } else {
        assert!(initialize_runtime_locked(&config, &state).await);
        singbox::stop_sing_internal(&state).await; // keep intent; force the background activation branch
    }
    let initializing = state.clone();
    let task = tokio::spawn(async move {
        if initial_failure {
            crate::runtime::startup::initialize_runtime(config, initializing, false).await;
        } else {
            crate::runtime::startup::refresh_subscriptions_in_background(&config, &initializing)
                .await;
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(4), async {
        while !state.lifecycle.snapshot().ready {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let recovered_at = calls.load(Ordering::Relaxed);
    // Once the data plane is ready, fast startup retries (20/40/80/80 ms) may
    // already have transitioned into SUBS_SLOW_RETRY_INTERVAL (500 ms in tests)
    // before `recovered_at` is sampled. Wait past the slow-retry interval so CI
    // scheduling jitter cannot report a false timeout.
    let later_calls = tokio::time::timeout(std::time::Duration::from_secs(4), async {
        loop {
            let current = calls.load(Ordering::Relaxed);
            if current > recovered_at || task.is_finished() {
                break current;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| calls.load(Ordering::Relaxed));
    let recovery_ended = task.is_finished();
    state.lifecycle.shutdown();
    state.next_sub_refresh();
    singbox::stop_sing_internal(&state).await;
    task.abort();
    let _ = task.await;
    let _ = tokio::fs::remove_dir_all(root).await;
    assert!(
        later_calls > recovered_at,
        "local data-plane recovery must not terminate subscription recovery"
    );
    assert!(!recovery_ended);
}

#[tokio::test]
async fn exhausted_startup_retries_preserve_manual_runtime_and_later_recover_quietly() {
    use axum::{http::StatusCode, routing::get, Router};

    let (requests, mut received) = tokio::sync::mpsc::unbounded_channel();
    let release = Arc::new(tokio::sync::Notify::new());
    let first_release = Arc::new(tokio::sync::Notify::new());
    let first_request_release = first_release.clone();
    let release_request = release.clone();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let request_calls = calls.clone();
    let app = Router::new().route(
        "/sub",
        get(move || {
            let release = release_request.clone();
            let first_release = first_request_release.clone();
            let requests = requests.clone();
            let calls = request_calls.clone();
            async move {
                let attempt = calls.fetch_add(1, Ordering::Relaxed) + 1;
                requests.send(attempt).unwrap();
                if attempt == 1 {
                    first_release.notified().await;
                }
                // Hold low-frequency requests so the test can inspect phase
                // while HTTP is in flight, rather than missing a brief flicker.
                if attempt > FAST_REQUESTS {
                    release.notified().await;
                }
                if attempt <= FAST_REQUESTS + 1 {
                    (StatusCode::SERVICE_UNAVAILABLE, "offline")
                } else {
                    (StatusCode::OK, "proxies:\n  - name: 日本-recovered\n    type: hysteria2\n    server: 127.0.0.1\n    port: 443\n    password: test\n")
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = manual_config(format!("http://{}/sub", listener.local_addr().unwrap()));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (state, root) = local_startup_test_state(config.clone(), "bounded-background").await;
    assert!(initialize_runtime_locked(&config, &state).await);
    let pid = singbox::kernel_status(&state).await.pid;
    let old_bytes = tokio::fs::read(&state.runtime_paths.active_config)
        .await
        .unwrap();
    let background_state = state.clone();
    let background = tokio::spawn(async move {
        super::super::refresh_subscriptions_in_background(&config, &background_state).await;
    });

    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(2), received.recv())
            .await
            .unwrap(),
        Some(1)
    );
    assert_eq!(
        state.lifecycle.snapshot().phase,
        RuntimePhase::Ready,
        "even the first fetch must not borrow the proxy phase"
    );
    assert_eq!(
        state.subscription_refresh.snapshot().phase,
        crate::models::SubscriptionRefreshPhase::Fetching
    );
    first_release.notify_one();

    wait_for_slow_retry(&state).await;
    assert_eq!(
        state.subscription_refresh.snapshot().phase,
        crate::models::SubscriptionRefreshPhase::Waiting
    );
    assert_eq!(calls.load(Ordering::Relaxed), FAST_REQUESTS);
    assert!(state.lifecycle.snapshot().ready);
    assert_eq!(state.lifecycle.snapshot().phase, RuntimePhase::Ready);
    assert_eq!(state.config.read().await.node_select, NodeSelect::Manual);
    assert_eq!(
        *state.node_select_preference.read().await,
        NodeSelect::Fastest(Region::Jp)
    );

    // Observe two slow retries: one failing, then one successful. Both must
    // remain Ready while fetching, and a failed fetch must not touch the PID
    // or runtime bytes.
    for target in [FAST_REQUESTS + 1, FAST_REQUESTS + 2] {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while received.recv().await.unwrap() != target {}
        })
        .await
        .expect("low-frequency recovery should still happen");
        assert_eq!(state.lifecycle.snapshot().phase, RuntimePhase::Ready);
        assert_eq!(
            state.config_warning.lock().await.as_deref(),
            Some(SUBS_RETRYING_SLOWLY)
        );
        assert_eq!(singbox::kernel_status(&state).await.pid, pid);
        assert_eq!(
            tokio::fs::read(&state.runtime_paths.active_config)
                .await
                .unwrap(),
            old_bytes
        );
        release.notify_one();
    }

    tokio::time::timeout(std::time::Duration::from_secs(2), background)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), FAST_REQUESTS + 2);
    assert_eq!(
        state.subscription_refresh.snapshot().phase,
        crate::models::SubscriptionRefreshPhase::Completed
    );
    assert_eq!(state.lifecycle.snapshot().phase, RuntimePhase::Ready);
    assert!(state.config_warning.lock().await.is_none());
    assert_eq!(
        state.config.read().await.node_select,
        NodeSelect::Fastest(Region::Jp)
    );
    assert!(state.runtime_paths.sub_nodes_snapshot.exists());
    singbox::stop_sing_internal(&state).await;
    server.abort();
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn stopping_service_interrupts_the_slow_retry_wait() {
    let (subscription, calls) = eventually_available_subscription_server(usize::MAX).await;
    let config = manual_config(subscription);
    let (state, root) = local_startup_test_state(config.clone(), "stop-slow-retry").await;
    assert!(initialize_runtime_locked(&config, &state).await);
    let background_state = state.clone();
    let background = tokio::spawn(async move {
        super::super::refresh_subscriptions_in_background(&config, &background_state).await;
    });
    wait_for_slow_retry(&state).await;
    assert_eq!(calls.load(Ordering::Relaxed), FAST_REQUESTS);

    assert!(
        crate::handlers::service::stop_service(axum::extract::State(state.clone()))
            .await
            .is_ok()
    );
    tokio::time::timeout(std::time::Duration::from_millis(200), background)
        .await
        .expect("stop must not wait for the low-frequency retry timer")
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), FAST_REQUESTS);
    assert_eq!(state.lifecycle.snapshot().phase, RuntimePhase::Stopped);
    assert_eq!(
        state.subscription_refresh.snapshot(),
        crate::models::SubscriptionRefreshStatus::default()
    );
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn recovery_ownership_and_queued_handoffs_do_not_block_upgrade_drain() {
    let (subscription, calls) = eventually_available_subscription_server(usize::MAX).await;
    let config = manual_config(subscription);
    let (state, root) = local_startup_test_state(config.clone(), "upgrade-slow-recovery").await;
    assert!(initialize_runtime_locked(&config, &state).await);
    let background_state = state.clone();
    let background = tokio::spawn(async move {
        crate::runtime::startup::refresh_subscriptions_with_slow_retry_interval(
            &config,
            &background_state,
            std::time::Duration::from_secs(60),
        )
        .await;
    });
    wait_for_slow_retry(&state).await;
    let queued_state = state.clone();
    let queued = tokio::spawn(async move {
        crate::runtime::retry_recovered_subscriptions(&queued_state).await;
    });
    let quiescence = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        state.quiesce_for_upgrade(),
    )
    .await
    .expect("sleeping/queued recovery owners are not active writes")
    .unwrap();
    assert!(!background.is_finished() && !queued.is_finished());
    drop(quiescence);
    assert!(
        crate::services::commands::service::stop_service(state.clone())
            .await
            .is_ok()
    );
    tokio::time::timeout(std::time::Duration::from_secs(1), background)
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), queued)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), FAST_REQUESTS);
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn changing_subscriptions_cancels_the_old_slow_retry_task() {
    let (subscription, calls) = eventually_available_subscription_server(usize::MAX).await;
    let config = manual_config(subscription);
    let (state, root) = local_startup_test_state(config.clone(), "edit-slow-retry").await;
    assert!(initialize_runtime_locked(&config, &state).await);
    let background_state = state.clone();
    let background = tokio::spawn(async move {
        super::super::refresh_subscriptions_in_background(&config, &background_state).await;
    });
    wait_for_slow_retry(&state).await;
    {
        // Model a committed subscription edit without initiating another fetch.
        let _guard = state.config_update.lock().await;
        state.config.write().await.subs.clear();
        state.next_sub_refresh();
    }
    tokio::time::timeout(std::time::Duration::from_millis(200), background)
        .await
        .expect("editing subscriptions must interrupt the long wait")
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), FAST_REQUESTS);
    assert!(state.lifecycle.snapshot().ready);
    singbox::stop_sing_internal(&state).await;
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn foreground_success_during_slow_wait_prevents_another_background_request() {
    let (subscription, calls) = eventually_available_subscription_server(FAST_REQUESTS).await;
    let config = manual_config(subscription);
    let (state, root) = local_startup_test_state(config.clone(), "foreground-slow-retry").await;
    assert!(initialize_runtime_locked(&config, &state).await);
    let background_state = state.clone();
    let background = tokio::spawn(async move {
        super::super::refresh_subscriptions_in_background(&config, &background_state).await;
    });
    wait_for_slow_retry(&state).await;

    let outcome = crate::services::config::refresh_subscriptions_foreground(&state)
        .await
        .unwrap();
    assert!(outcome.fetch_succeeded);
    tokio::time::timeout(std::time::Duration::from_secs(2), background)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), FAST_REQUESTS + 1);
    assert!(state.config_warning.lock().await.is_none());
    assert_eq!(state.lifecycle.snapshot().phase, RuntimePhase::Ready);
    singbox::stop_sing_internal(&state).await;
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn failed_foreground_refresh_does_not_reset_the_fast_retry_budget() {
    let (subscription, calls) = eventually_available_subscription_server(usize::MAX).await;
    let config = manual_config(subscription);
    let (state, root) = local_startup_test_state(config.clone(), "foreground-failed-slow").await;
    assert!(initialize_runtime_locked(&config, &state).await);
    let background_state = state.clone();
    let background = tokio::spawn(async move {
        // Keep the normal slow retry outside the observation window. The
        // default 500 ms test interval can expire during foreground I/O on CI.
        crate::runtime::startup::refresh_subscriptions_with_slow_retry_interval(
            &config,
            &background_state,
            std::time::Duration::from_secs(60),
        )
        .await;
    });
    wait_for_slow_retry(&state).await;
    let outcome = crate::services::config::refresh_subscriptions_foreground(&state)
        .await
        .unwrap();
    assert!(!outcome.fetch_succeeded);
    let restored_wait = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let status = state.subscription_refresh.snapshot();
            if status.phase == crate::models::SubscriptionRefreshPhase::Waiting {
                break status;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("a foreground failure must restore the original background wait projection");
    assert!(
        restored_wait
            .retry_in_secs
            .is_some_and(|remaining| remaining > 30),
        "the resumed background task must keep its slow retry deadline: {restored_wait:?}"
    );
    assert_eq!(
        calls.load(Ordering::Relaxed),
        FAST_REQUESTS + 1,
        "a foreground failure must not restart rapid background polling"
    );

    assert!(
        crate::handlers::service::stop_service(axum::extract::State(state.clone()))
            .await
            .is_ok()
    );
    tokio::time::timeout(std::time::Duration::from_millis(200), background)
        .await
        .unwrap()
        .unwrap();
    let _ = tokio::fs::remove_dir_all(root).await;
}
