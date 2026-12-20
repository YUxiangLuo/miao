use std::collections::{HashMap, HashSet};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Notify};
use tokio::time::{Duration, Instant};
use tokio_tungstenite::{connect_async, tungstenite::Message as TungsteniteMessage};

use crate::services::singbox::CLASH_CONNECTIONS_WS;
use crate::state::{lifecycle::RuntimeLifecycle, AppState};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const UPSTREAM_SILENCE_TIMEOUT: Duration = Duration::from_secs(5);
const RECONNECT_DELAY: Duration = Duration::from_millis(300);

/// Pure-proxy real-time throughput and session totals broadcast to `/api/clash/traffic`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyTrafficSnapshot {
    pub up: u64,
    pub down: u64,
    pub up_total: u64,
    pub down_total: u64,
    #[serde(skip)]
    pub connected: bool,
    #[serde(skip)]
    pub seq: u64,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ClashConnectionsFrame {
    #[serde(default)]
    pub connections: Vec<ClashTrackedConnection>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct ClashTrackedConnection {
    pub id: String,
    #[serde(default)]
    pub upload: u64,
    #[serde(default)]
    pub download: u64,
    #[serde(default)]
    pub chains: Vec<String>,
    #[serde(default)]
    pub rule: String,
}

/// Match frontend `isDirectOutbound(connectionOutbound(conn))`: exclude direct
/// and rejected/blocked pseudo-outbounds so Overview reflects proxy traffic only.
pub(crate) fn is_proxy_outbound(chains: &[String], rule: &str) -> bool {
    let outbound = chains
        .first()
        .map(String::as_str)
        .filter(|item| !item.is_empty())
        .unwrap_or(if rule.is_empty() { "direct" } else { rule });
    !outbound.eq_ignore_ascii_case("direct")
        && !outbound.eq_ignore_ascii_case("reject")
        && !outbound.eq_ignore_ascii_case("block")
}

/// Deterministic per-connection delta tracker across kernel generations.
/// - Preserves `up_total` / `down_total` across hot-reloads or config restarts
///   (`generation` changes while `reset_epoch` stays constant).
/// - Clears totals only when `reset_epoch` advances (explicit service stop).
#[derive(Debug, Default)]
pub(crate) struct ProxyTrafficAccumulator {
    generation: Option<u64>,
    reset_epoch: u64,
    seen: HashMap<String, (u64, u64)>,
    last_tick_at: Option<Instant>,
    up_total: u64,
    down_total: u64,
}

impl ProxyTrafficAccumulator {
    pub(crate) fn sync_reset_epoch(&mut self, reset_epoch: u64) -> bool {
        if self.reset_epoch == reset_epoch {
            return false;
        }
        self.reset_epoch = reset_epoch;
        self.generation = None;
        self.seen.clear();
        self.last_tick_at = None;
        self.up_total = 0;
        self.down_total = 0;
        true
    }

    pub(crate) fn on_disconnect(&mut self) {
        self.last_tick_at = None;
    }

    pub(crate) fn ingest_frame(
        &mut self,
        generation: u64,
        reset_epoch: u64,
        now: Instant,
        connections: &[ClashTrackedConnection],
    ) -> (u64, u64, u64, u64) {
        self.sync_reset_epoch(reset_epoch);
        if self.generation != Some(generation) {
            self.generation = Some(generation);
            self.seen.clear();
            self.last_tick_at = None;
        }

        let mut next_seen = HashMap::new();
        let mut frame_ids = HashSet::new();
        let mut delta_up: u64 = 0;
        let mut delta_down: u64 = 0;

        for conn in connections {
            if conn.id.is_empty() || !frame_ids.insert(conn.id.as_str()) {
                continue;
            }
            if !is_proxy_outbound(&conn.chains, &conn.rule) {
                continue;
            }
            let (inc_up, inc_down) = match self.seen.get(&conn.id) {
                Some(&(prev_up, prev_down)) => (
                    conn.upload.saturating_sub(prev_up),
                    conn.download.saturating_sub(prev_down),
                ),
                None => (conn.upload, conn.download),
            };
            delta_up = delta_up.saturating_add(inc_up);
            delta_down = delta_down.saturating_add(inc_down);
            next_seen.insert(conn.id.clone(), (conn.upload, conn.download));
        }

        self.seen = next_seen;
        self.up_total = self.up_total.saturating_add(delta_up);
        self.down_total = self.down_total.saturating_add(delta_down);

        let (up_rate, down_rate) = match self.last_tick_at {
            None => {
                self.last_tick_at = Some(now);
                (0, 0)
            }
            Some(prev_at) => {
                let elapsed = now.saturating_duration_since(prev_at).as_secs_f64();
                self.last_tick_at = Some(now);
                let divisor = elapsed.max(1.0);
                let up = ((delta_up as f64) / divisor).round() as u64;
                let down = ((delta_down as f64) / divisor).round() as u64;
                (up, down)
            }
        };

        (up_rate, down_rate, self.up_total, self.down_total)
    }
}

pub struct ProxyTrafficHub {
    tx: watch::Sender<ProxyTrafficSnapshot>,
    wake: Notify,
    reset_epoch: AtomicU64,
    seq: AtomicU64,
}

impl Default for ProxyTrafficHub {
    fn default() -> Self {
        let (tx, _rx) = watch::channel(ProxyTrafficSnapshot::default());
        Self {
            tx,
            wake: Notify::new(),
            reset_epoch: AtomicU64::new(0),
            seq: AtomicU64::new(0),
        }
    }
}

impl ProxyTrafficHub {
    pub fn snapshot(&self) -> ProxyTrafficSnapshot {
        *self.tx.borrow()
    }

    pub fn subscribe(&self) -> watch::Receiver<ProxyTrafficSnapshot> {
        self.tx.subscribe()
    }

    pub fn notify(&self) {
        self.wake.notify_waiters();
    }

    pub(crate) fn reset_epoch(&self) -> u64 {
        self.reset_epoch.load(Ordering::Acquire)
    }

    pub fn publish(&self, up: u64, down: u64, up_total: u64, down_total: u64, connected: bool) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        self.tx.send_replace(ProxyTrafficSnapshot {
            up,
            down,
            up_total,
            down_total,
            connected,
            seq,
        });
    }

    /// Zero instantaneous rates when the kernel disconnects or reloads while
    /// preserving accumulated session totals.
    pub fn mark_disconnected(&self) {
        let current = *self.tx.borrow();
        if current.connected || current.up != 0 || current.down != 0 {
            self.publish(0, 0, current.up_total, current.down_total, false);
        }
        self.wake.notify_waiters();
    }

    /// Reset both instantaneous rates and session totals when the service stops.
    pub fn reset_session(&self) {
        self.reset_epoch.fetch_add(1, Ordering::AcqRel);
        self.publish(0, 0, 0, 0, false);
        self.wake.notify_waiters();
    }

    async fn wait_wake_or_shutdown(&self, lifecycle: &RuntimeLifecycle) {
        let notified = self.wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if lifecycle.is_shutting_down() {
            return;
        }
        tokio::select! {
            biased;
            _ = lifecycle.wait_for_shutdown() => {}
            _ = notified => {}
        }
    }
}

#[cfg_attr(test, allow(dead_code))]
pub fn spawn(state: Arc<AppState>) {
    spawn_with_url(state, CLASH_CONNECTIONS_WS.to_string());
}

pub(crate) fn spawn_with_url(state: Arc<AppState>, ws_url: String) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        run_collector(state, &ws_url).await;
    })
}

async fn run_collector(state: Arc<AppState>, ws_url: &str) {
    let mut acc = ProxyTrafficAccumulator::default();

    while !state.lifecycle.is_shutting_down() {
        let epoch = state.proxy_traffic.reset_epoch();
        acc.sync_reset_epoch(epoch);

        let snap = state.lifecycle.snapshot();
        if !snap.should_run {
            state.proxy_traffic.publish(0, 0, 0, 0, false);
            let notified = state.proxy_traffic.wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !state.lifecycle.snapshot().should_run && !state.lifecycle.is_shutting_down() {
                tokio::select! {
                    biased;
                    _ = state.lifecycle.wait_for_shutdown() => break,
                    _ = notified => {}
                }
            }
            continue;
        }

        if !snap.ready {
            acc.on_disconnect();
            state.proxy_traffic.mark_disconnected();
            let notified = state.proxy_traffic.wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !state.lifecycle.snapshot().ready && !state.lifecycle.is_shutting_down() {
                tokio::select! {
                    biased;
                    _ = state.lifecycle.wait_for_shutdown() => break,
                    _ = notified => {}
                }
            }
            continue;
        }

        let connected = tokio::select! {
            biased;
            _ = state.lifecycle.wait_for_shutdown() => break,
            res = tokio::time::timeout(CONNECT_TIMEOUT, connect_async(ws_url)) => res,
        };

        let Ok(Ok((mut ws_stream, _))) = connected else {
            acc.on_disconnect();
            state.proxy_traffic.mark_disconnected();
            sleep_interruptible(&state, RECONNECT_DELAY).await;
            continue;
        };

        let tracked_epoch = state.proxy_traffic.reset_epoch();
        let tracked_generation = snap.generation;

        loop {
            let wake_fut = state.proxy_traffic.wake.notified();
            tokio::pin!(wake_fut);
            wake_fut.as_mut().enable();

            let current = state.lifecycle.snapshot();
            if !current.should_run
                || !current.ready
                || current.generation != tracked_generation
                || state.proxy_traffic.reset_epoch() != tracked_epoch
            {
                break;
            }

            let next_msg = tokio::select! {
                biased;
                _ = state.lifecycle.wait_for_shutdown() => return,
                _ = wake_fut => {
                    let after = state.lifecycle.snapshot();
                    if !after.should_run
                        || !after.ready
                        || after.generation != tracked_generation
                        || state.proxy_traffic.reset_epoch() != tracked_epoch
                    {
                        break;
                    }
                    continue;
                }
                msg = tokio::time::timeout(UPSTREAM_SILENCE_TIMEOUT, ws_stream.next()) => msg,
            };

            let Ok(Some(Ok(message))) = next_msg else {
                break;
            };

            let frame_result = match message {
                TungsteniteMessage::Text(text) => {
                    serde_json::from_str::<ClashConnectionsFrame>(&text)
                }
                TungsteniteMessage::Binary(bytes) => {
                    serde_json::from_slice::<ClashConnectionsFrame>(&bytes)
                }
                TungsteniteMessage::Ping(payload) => {
                    if ws_stream
                        .send(TungsteniteMessage::Pong(payload))
                        .await
                        .is_err()
                    {
                        break;
                    }
                    continue;
                }
                TungsteniteMessage::Pong(_) | TungsteniteMessage::Frame(_) => continue,
                TungsteniteMessage::Close(_) => break,
            };

            let Ok(frame) = frame_result else {
                continue;
            };

            let live = state.lifecycle.snapshot();
            if !live.should_run || !live.ready {
                break;
            }
            let (up, down, up_total, down_total) = acc.ingest_frame(
                live.generation,
                state.proxy_traffic.reset_epoch(),
                Instant::now(),
                &frame.connections,
            );
            state
                .proxy_traffic
                .publish(up, down, up_total, down_total, true);
        }

        acc.on_disconnect();
        if !state.lifecycle.snapshot().should_run {
            let epoch = state.proxy_traffic.reset_epoch();
            acc.sync_reset_epoch(epoch);
            state.proxy_traffic.publish(0, 0, 0, 0, false);
        } else {
            state.proxy_traffic.mark_disconnected();
            sleep_interruptible(&state, RECONNECT_DELAY).await;
        }
    }

    state
        .proxy_traffic
        .wait_wake_or_shutdown(&state.lifecycle)
        .await;
}

async fn sleep_interruptible(state: &AppState, duration: Duration) {
    let notified = state.proxy_traffic.wake.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    tokio::select! {
        biased;
        _ = state.lifecycle.wait_for_shutdown() => {}
        _ = notified => {}
        _ = tokio::time::sleep(duration) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::ws::{Message, WebSocketUpgrade},
        routing::get,
        Router,
    };

    fn conn(id: &str, outbound: &str, up: u64, down: u64) -> ClashTrackedConnection {
        ClashTrackedConnection {
            id: id.to_string(),
            upload: up,
            download: down,
            chains: vec![outbound.to_string()],
            rule: String::new(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn accumulator_excludes_direct_preserves_totals_across_reload_and_resets_on_stop() {
        let mut acc = ProxyTrafficAccumulator::default();
        let t0 = Instant::now();

        // Handshake frame on generation 1: direct traffic is completely ignored;
        // initial proxy bytes count toward session totals without spiking rate.
        let r0 = acc.ingest_frame(
            1,
            0,
            t0,
            &[
                conn("direct-bili", "direct", 5_000_000, 80_000_000),
                conn("reject-1", "REJECT", 1_000, 2_000),
                conn("proxy-1", "🇯🇵 东京 01", 500, 2_000),
            ],
        );
        assert_eq!(r0, (0, 0, 500, 2_000));

        // 1s later: direct downloads another 100 MB (must remain 0 in proxy stats),
        // proxy-1 advances, and a new proxy-2 opens.
        let t1 = t0 + Duration::from_secs(1);
        let r1 = acc.ingest_frame(
            1,
            0,
            t1,
            &[
                conn("direct-bili", "direct", 10_000_000, 180_000_000),
                conn("proxy-1", "🇯🇵 东京 01", 1_500, 12_000),
                conn("proxy-2", "us-static", 300, 4_000),
            ],
        );
        assert_eq!(r1, (1_300, 14_000, 1_800, 16_000));

        // Hot-reload to generation 2 (reset_epoch unchanged = 0):
        // old connections close, new UUIDs start at 0, totals MUST be preserved!
        let t2 = t1 + Duration::from_secs(1);
        let r2 = acc.ingest_frame(2, 0, t2, &[conn("proxy-gen2", "🇭🇰 香港 01", 200, 1_000)]);
        assert_eq!(r2, (0, 0, 2_000, 17_000));

        let t3 = t2 + Duration::from_secs(1);
        let r3 = acc.ingest_frame(2, 0, t3, &[conn("proxy-gen2", "🇭🇰 香港 01", 1_200, 9_000)]);
        assert_eq!(r3, (1_000, 8_000, 3_000, 25_000));

        // Explicit service stop increments reset_epoch -> totals reset to 0.
        let t4 = t3 + Duration::from_secs(1);
        let r4 = acc.ingest_frame(
            3,
            1,
            t4,
            &[conn("proxy-after-stop", "🇭🇰 香港 01", 100, 400)],
        );
        assert_eq!(r4, (0, 0, 100, 400));
    }

    #[tokio::test]
    async fn collector_streams_pure_proxy_frames_and_clears_on_stop() {
        let app = Router::new().route(
            "/connections",
            get(|ws: WebSocketUpgrade| async move {
                ws.on_upgrade(|mut socket| async move {
                    let frame1 = serde_json::json!({
                        "uploadTotal": 999999,
                        "downloadTotal": 999999,
                        "connections": [
                            {"id": "d1", "upload": 50000, "download": 900000, "chains": ["direct"]},
                            {"id": "p1", "upload": 100, "download": 1000, "chains": ["hk-01", "proxy"]}
                        ]
                    });
                    let _ = socket.send(Message::Text(frame1.to_string().into())).await;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    let frame2 = serde_json::json!({
                        "uploadTotal": 1999999,
                        "downloadTotal": 1999999,
                        "connections": [
                            {"id": "d1", "upload": 100000, "download": 1900000, "chains": ["direct"]},
                            {"id": "p1", "upload": 1100, "download": 5000, "chains": ["hk-01", "proxy"]}
                        ]
                    });
                    let _ = socket.send(Message::Text(frame2.to_string().into())).await;
                    tokio::time::sleep(Duration::from_secs(5)).await;
                })
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let state = crate::test_support::app_state(crate::models::Config::default());
        let gen = state
            .lifecycle
            .begin(crate::state::lifecycle::KernelOperation::Start);
        state
            .lifecycle
            .finish(gen, crate::models::RuntimePhase::Ready);

        let mut rx = state.proxy_traffic.subscribe();
        let collector = spawn_with_url(state.clone(), format!("ws://{addr}/connections"));

        // Wait for second tick
        tokio::time::timeout(Duration::from_secs(2), async {
            while rx.borrow().down_total < 5000 {
                rx.changed().await.unwrap();
            }
        })
        .await
        .unwrap();

        let snap = *rx.borrow();
        assert!(snap.connected);
        assert_eq!(snap.up, 1000);
        assert_eq!(snap.down, 4000);
        assert_eq!(snap.up_total, 1100);
        assert_eq!(snap.down_total, 5000);

        // Stop service -> totals reset to zero
        state.lifecycle.request_running(false);
        let stop_gen = state
            .lifecycle
            .begin(crate::state::lifecycle::KernelOperation::Stop);
        state
            .lifecycle
            .finish(stop_gen, crate::models::RuntimePhase::Stopped);
        state.proxy_traffic.reset_session();

        let after_stop = *rx.borrow();
        assert!(!after_stop.connected);
        assert_eq!(after_stop.up, 0);
        assert_eq!(after_stop.down, 0);
        assert_eq!(after_stop.up_total, 0);
        assert_eq!(after_stop.down_total, 0);

        state.lifecycle.shutdown();
        state.proxy_traffic.notify();
        let _ = tokio::time::timeout(Duration::from_secs(1), collector).await;
        server.abort();
    }
}
