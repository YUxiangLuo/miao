use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as JsonValue};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{broadcast, oneshot, Mutex};
use tokio::task::JoinHandle;
use tracing::{debug, info};

use super::{
    secret::{self, DEEPSEEK_API_BASE_URL},
    tools::{self, ToolExecutionError},
};
use crate::error::{AppError, AppResult};
use crate::models::{AiSessionState, ResolveAiApprovalRequest, SendAiMessageRequest};
use crate::state::AppState;

const DEFAULT_IDLE_TIMEOUT_MS: u64 = 300_000; // 5 minutes
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(8);
const INTERNAL_TOKEN_HEADER: &str = "x-harbor-ai-token";
const INTERNAL_APPROVED_HEADER: &str = "x-harbor-ai-approved";

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn generate_loopback_token() -> AppResult<String> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes)
        .map_err(|err| AppError::message(format!("Failed to generate random token: {err}")))?;
    Ok(hex::encode(bytes))
}

pub fn session_cache_path(db_path: &Path) -> PathBuf {
    db_path.with_file_name("ai-session-v2.json")
}

#[derive(Clone)]
struct CompanionEndpoint {
    ai_url: String,
    token: String,
}

struct RunningCompanion {
    retire_after_turn: bool,
    generation: u64,
    child: tokio::process::Child,
    endpoint: CompanionEndpoint,
    relay_task: JoinHandle<()>,
    stderr_task: JoinHandle<()>,
    idle_task: JoinHandle<()>,
}

struct LoopbackBridge {
    url: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
    server_task: JoinHandle<()>,
}

#[derive(Serialize)]
struct HandshakeInit<'a> {
    #[serde(rename = "harborUrl")]
    harbor_url: &'a str,
    token: &'a str,
    #[serde(rename = "apiKey")]
    api_key: &'a str,
    #[serde(rename = "apiBaseUrl")]
    api_base_url: &'a str,
    #[serde(rename = "dbPath")]
    db_path: String,
    #[serde(rename = "sessionCachePath")]
    session_cache_path: String,
}

#[derive(Deserialize)]
struct HandshakeReady {
    ready: bool,
    port: u16,
    version: String,
}

#[derive(Deserialize)]
struct InternalToolCallRequest {
    name: String,
    #[serde(default = "empty_json_object")]
    arguments: JsonValue,
}

fn empty_json_object() -> JsonValue {
    json!({})
}

pub struct AiSupervisor {
    process: Mutex<Option<RunningCompanion>>,
    loopback: Mutex<Option<LoopbackBridge>>,
    current_token: Arc<StdRwLock<Option<String>>>,
    events_tx: broadcast::Sender<String>,
    process_running: AtomicBool,
    active_turn: AtomicBool,
    in_flight_calls: AtomicUsize,
    last_activity_ms: AtomicU64,
    idle_timeout_ms: AtomicU64,
    generation_seq: AtomicU64,
    http_client: reqwest::Client,
    deepseek_base_url: std::sync::Mutex<String>,
}

impl Default for AiSupervisor {
    fn default() -> Self {
        let (events_tx, _) = broadcast::channel(256);
        let http_client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("loopback reqwest client");
        Self {
            process: Mutex::new(None),
            loopback: Mutex::new(None),
            current_token: Arc::new(StdRwLock::new(None)),
            events_tx,
            process_running: AtomicBool::new(false),
            active_turn: AtomicBool::new(false),
            in_flight_calls: AtomicUsize::new(0),
            last_activity_ms: AtomicU64::new(now_epoch_ms()),
            idle_timeout_ms: AtomicU64::new(DEFAULT_IDLE_TIMEOUT_MS),
            generation_seq: AtomicU64::new(0),
            http_client,
            deepseek_base_url: std::sync::Mutex::new(DEEPSEEK_API_BASE_URL.to_string()),
        }
    }
}

struct InFlightGuard<'a>(&'a AiSupervisor);

impl<'a> InFlightGuard<'a> {
    fn enter(sup: &'a AiSupervisor) -> Self {
        sup.in_flight_calls.fetch_add(1, Ordering::SeqCst);
        sup.touch();
        Self(sup)
    }
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.touch();
        self.0.in_flight_calls.fetch_sub(1, Ordering::SeqCst);
    }
}

impl AiSupervisor {
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn set_idle_timeout(&self, duration: Duration) {
        self.idle_timeout_ms
            .store(duration.as_millis().max(20) as u64, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn set_deepseek_base_url(&self, url: impl Into<String>) {
        *self.deepseek_base_url.lock().unwrap() = url.into();
    }

    pub fn deepseek_base_url(&self) -> String {
        self.deepseek_base_url.lock().unwrap().clone()
    }

    pub fn touch(&self) {
        self.last_activity_ms
            .store(now_epoch_ms(), Ordering::Relaxed);
    }

    pub fn is_process_running(&self) -> bool {
        self.process_running.load(Ordering::Relaxed)
    }

    pub fn is_active_turn(&self) -> bool {
        self.active_turn.load(Ordering::Relaxed)
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<String> {
        self.events_tx.subscribe()
    }

    pub fn broadcast_event(&self, payload: &JsonValue) {
        let _ = self.events_tx.send(payload.to_string());
    }

    fn verify_token(&self, headers: &HeaderMap) -> bool {
        let Some(provided) = headers
            .get(INTERNAL_TOKEN_HEADER)
            .and_then(|value| value.to_str().ok())
        else {
            return false;
        };
        let guard = self.current_token.read().unwrap();
        let Some(expected) = guard.as_deref() else {
            return false;
        };
        constant_time_eq(provided.as_bytes(), expected.as_bytes())
    }

    async fn ensure_loopback_bridge(&self, state: &Arc<AppState>) -> Result<String, String> {
        let mut lock = self.loopback.lock().await;
        if let Some(existing) = &*lock {
            if !existing.server_task.is_finished() {
                return Ok(existing.url.clone());
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|err| format!("无法绑定内部 AI 回环端口: {err}"))?;
        let port = listener
            .local_addr()
            .map_err(|err| format!("无法读取内部回环地址: {err}"))?
            .port();
        let url = format!("http://127.0.0.1:{port}");

        let router = build_internal_tool_router(state.clone());
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await;
        });

        *lock = Some(LoopbackBridge {
            url: url.clone(),
            shutdown_tx: Some(shutdown_tx),
            server_task,
        });
        Ok(url)
    }

    #[cfg(test)]
    pub async fn ensure_loopback_for_test(&self, state: &Arc<AppState>, token: &str) -> String {
        *self.current_token.write().unwrap() = Some(token.to_string());
        self.ensure_loopback_bridge(state).await.unwrap()
    }

    pub async fn save_key(&self, path: &Path, key: &str) -> AppResult<String> {
        let mut slot = self.process.lock().await;
        let masked = secret::save_api_key(path, key).await?;
        if let Some(proc) = slot.as_mut() {
            // The handshake is the only way to supply a key. Let the current
            // turn finish, but do not admit another one on this process.
            proc.retire_after_turn = true;
            if !self.is_active_turn()
                && self
                    .fetch_companion_session(&proc.endpoint)
                    .await
                    .is_ok_and(|s| !s.running)
            {
                if let Some(proc) = slot.take() {
                    terminate_companion(self, proc).await;
                }
            }
        }
        Ok(masked)
    }

    pub async fn delete_key(&self, path: &Path) -> AppResult<()> {
        let mut slot = self.process.lock().await;
        secret::delete_api_key(path).await?;
        if let Some(proc) = slot.take() {
            terminate_companion(self, proc).await;
        }
        Ok(())
    }

    fn live_endpoint(&self, slot: &mut Option<RunningCompanion>) -> Option<CompanionEndpoint> {
        let proc = slot.as_mut()?;
        if matches!(proc.child.try_wait(), Ok(None)) {
            return Some(proc.endpoint.clone());
        }
        cleanup_dead_companion(self, slot.take());
        None
    }

    #[cfg(test)]
    async fn ensure_running(&self, state: &Arc<AppState>) -> Result<CompanionEndpoint, String> {
        let mut slot = self.process.lock().await;
        self.ensure_running_locked(state, &mut slot).await
    }

    // The caller retains the slot until the companion acknowledges the request.
    // A key change, clear, or idle timeout cannot intervene after admission.
    async fn ensure_running_locked(
        &self,
        state: &Arc<AppState>,
        slot: &mut Option<RunningCompanion>,
    ) -> Result<CompanionEndpoint, String> {
        if state.lifecycle.is_shutting_down() {
            return Err("服务正在关闭".to_string());
        }

        if let Some(endpoint) = self.live_endpoint(slot) {
            if !slot.as_ref().is_some_and(|proc| proc.retire_after_turn) {
                self.touch();
                return Ok(endpoint);
            }
            // Events can lag or reconnect. Confirm the boundary with the
            // companion before stopping it or accepting a new prompt.
            if self.fetch_companion_session(&endpoint).await?.running {
                return Err("密钥已更新，当前对话结束后可继续发送".to_string());
            }
            if let Some(proc) = slot.take() {
                terminate_companion(self, proc).await;
            }
        }

        let api_key = secret::load_api_key(&state.runtime_paths.ai_secret)
            .await
            .map_err(|err| format!("读取 DeepSeek API Key 失败: {err}"))?
            .ok_or_else(|| "尚未配置 DeepSeek API Key，请先在引导卡片或设置中填写".to_string())?;

        let binary_path = state
            .ai
            .plugin
            .ensure_executable_binary(&state.runtime_paths.ai_plugin_dir)
            .await?;

        if let Some(parent) = state.runtime_paths.ai_db.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|err| format!("创建 AI 数据目录失败: {err}"))?;
            }
        }

        let harbor_url = self.ensure_loopback_bridge(state).await?;
        let token = generate_loopback_token().map_err(|err| err.to_string())?;
        let mut cmd = tokio::process::Command::new(&binary_path);
        cmd.kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for proxy_var in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            cmd.env_remove(proxy_var);
        }
        #[cfg(windows)]
        {
            // CREATE_NO_WINDOW prevents console flashes on Windows GUI/service launches.
            cmd.creation_flags(0x0800_0000);
        }

        let mut child = cmd
            .spawn()
            .map_err(|err| format!("启动 harbor-ai 进程失败: {err}"))?;

        #[cfg(windows)]
        crate::services::singbox::assign_child_to_kernel_job(&child);

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "无法打开 harbor-ai 标准输入管道".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "无法打开 harbor-ai 标准输出管道".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "无法打开 harbor-ai 标准错误管道".to_string())?;

        let stderr_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            // Provider failures can echo user input. Drain pipes without logging text.
            while let Ok(Some(_)) = lines.next_line().await {}
        });

        let api_base_url = self.deepseek_base_url();
        let cache_file = session_cache_path(&state.runtime_paths.ai_db);
        let init_frame = HandshakeInit {
            harbor_url: &harbor_url,
            token: &token,
            api_key: &api_key,
            api_base_url: &api_base_url,
            db_path: state.runtime_paths.ai_db.to_string_lossy().into_owned(),
            session_cache_path: cache_file.to_string_lossy().into_owned(),
        };
        let mut init_bytes =
            serde_json::to_vec(&init_frame).map_err(|err| format!("编码启动握手失败: {err}"))?;
        init_bytes.push(b'\n');

        *self.current_token.write().unwrap() = Some(token.clone());
        let handshake_result: Result<HandshakeReady, String> = async {
            stdin
                .write_all(&init_bytes)
                .await
                .map_err(|err| format!("写入 harbor-ai 启动握手失败: {err}"))?;
            stdin
                .shutdown()
                .await
                .map_err(|err| format!("关闭 harbor-ai 握手输入失败: {err}"))?;
            drop(stdin);

            let mut reader = BufReader::new(stdout).lines();
            let line = tokio::time::timeout(HANDSHAKE_TIMEOUT, reader.next_line())
                .await
                .map_err(|_| "等待 harbor-ai 启动就绪超时".to_string())?
                .map_err(|err| format!("读取 harbor-ai 就绪回执失败: {err}"))?
                .ok_or_else(|| "harbor-ai 在完成启动握手前提前退出".to_string())?;

            let ready: HandshakeReady = serde_json::from_str(&line)
                .map_err(|err| format!("解析 harbor-ai 就绪回执失败: {err}"))?;
            if ready.version != crate::VERSION {
                return Err("伴生引擎版本与 Harbor 不匹配".into());
            }
            if !ready.ready || ready.port == 0 {
                return Err("harbor-ai 返回了无效的监听端口".to_string());
            }
            // Keep draining stdout in background so child stdout never blocks.
            tokio::spawn(async move { while let Ok(Some(_)) = reader.next_line().await {} });
            Ok(ready)
        }
        .await;

        let ready = match handshake_result {
            Ok(r) => r,
            Err(err) => {
                *self.current_token.write().unwrap() = None;
                let _ = child.start_kill();
                let _ = child.wait().await;
                stderr_task.abort();
                return Err(err);
            }
        };

        let ai_url = format!("http://127.0.0.1:{}", ready.port);
        let endpoint = CompanionEndpoint {
            ai_url: ai_url.clone(),
            token: token.clone(),
        };
        let generation = self.generation_seq.fetch_add(1, Ordering::Relaxed) + 1;
        self.process_running.store(true, Ordering::Relaxed);
        self.touch();
        self.broadcast_event(&json!({
            "type": "process_state",
            "running": true
        }));

        let relay_task = spawn_event_relay(state.clone(), endpoint.clone(), generation);
        let idle_task = spawn_idle_watchdog(state.clone(), generation);

        info!(
            port = ready.port,
            generation = generation,
            "Spawned on-demand harbor-ai companion process"
        );

        *slot = Some(RunningCompanion {
            retire_after_turn: false,
            generation,
            child,
            endpoint: endpoint.clone(),
            relay_task,
            stderr_task,
            idle_task,
        });
        Ok(endpoint)
    }

    pub async fn get_session(&self, state: &Arc<AppState>) -> Result<AiSessionState, String> {
        let mut slot = self.process.lock().await;
        if let Some(endpoint) = self.live_endpoint(&mut slot) {
            let _guard = InFlightGuard::enter(self);
            return self.fetch_companion_session(&endpoint).await;
        }

        let cache_file = session_cache_path(&state.runtime_paths.ai_db);
        if let Ok(bytes) = tokio::fs::read(&cache_file).await {
            if let Ok(mut cached) = serde_json::from_slice::<AiSessionState>(&bytes) {
                cached.running = false;
                return Ok(cached);
            }
        }

        // Only recover the current session format after a crash. Never open the
        // pre-redaction database or its projection, even to display history. Wake
        // harbor-ai once if credentials and binary are available so WAL recovers.
        if state.runtime_paths.ai_db.exists() {
            if let Ok(endpoint) = self.ensure_running_locked(state, &mut slot).await {
                let _guard = InFlightGuard::enter(self);
                return self.fetch_companion_session(&endpoint).await;
            }
        }

        Ok(AiSessionState::default())
    }

    async fn fetch_companion_session(
        &self,
        endpoint: &CompanionEndpoint,
    ) -> Result<AiSessionState, String> {
        let resp = self
            .http_client
            .get(format!("{}/session", endpoint.ai_url))
            .header(INTERNAL_TOKEN_HEADER, &endpoint.token)
            .send()
            .await
            .map_err(|err| format!("读取 AI 会话状态失败: {err}"))?;
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(extract_error_message(&text, "读取 AI 会话失败"));
        }
        let session = resp
            .json::<AiSessionState>()
            .await
            .map_err(|err| format!("解析 AI 会话状态失败: {err}"))?;
        self.active_turn.store(session.running, Ordering::Relaxed);
        Ok(session)
    }

    pub async fn send_message(
        &self,
        state: &Arc<AppState>,
        req: SendAiMessageRequest,
    ) -> Result<AiSessionState, String> {
        if req.prompt.trim().is_empty() {
            return Err("消息内容不能为空".to_string());
        }
        let mut slot = self.process.lock().await;
        let endpoint = self.ensure_running_locked(state, &mut slot).await?;
        let _guard = InFlightGuard::enter(self);
        self.active_turn.store(true, Ordering::Relaxed);

        let resp = self
            .http_client
            .post(format!("{}/messages", endpoint.ai_url))
            .header(INTERNAL_TOKEN_HEADER, &endpoint.token)
            .json(&req)
            .send()
            .await
            .map_err(|err| {
                self.active_turn.store(false, Ordering::Relaxed);
                format!("发送对话请求失败: {err}")
            })?;

        if !resp.status().is_success() {
            self.active_turn.store(false, Ordering::Relaxed);
            let text = resp.text().await.unwrap_or_default();
            return Err(extract_error_message(&text, "发起 AI 对话失败"));
        }
        let session = resp
            .json::<AiSessionState>()
            .await
            .map_err(|err| format!("解析 AI 会话响应失败: {err}"))?;
        self.active_turn.store(session.running, Ordering::Relaxed);
        Ok(session)
    }

    pub async fn resolve_approval(
        &self,
        state: &Arc<AppState>,
        req: ResolveAiApprovalRequest,
    ) -> Result<AiSessionState, String> {
        if req.approval_id.trim().is_empty() {
            return Err("approval_id 不能为空".to_string());
        }
        let mut slot = self.process.lock().await;
        let endpoint = self.ensure_running_locked(state, &mut slot).await?;
        let _guard = InFlightGuard::enter(self);
        if req.approved {
            self.active_turn.store(true, Ordering::Relaxed);
        }

        let resp = self
            .http_client
            .post(format!("{}/approvals", endpoint.ai_url))
            .header(INTERNAL_TOKEN_HEADER, &endpoint.token)
            .json(&req)
            .send()
            .await
            .map_err(|err| {
                self.active_turn.store(false, Ordering::Relaxed);
                format!("提交审批结果失败: {err}")
            })?;

        if !resp.status().is_success() {
            self.active_turn.store(false, Ordering::Relaxed);
            let text = resp.text().await.unwrap_or_default();
            return Err(extract_error_message(&text, "处理审批请求失败"));
        }
        let session = resp
            .json::<AiSessionState>()
            .await
            .map_err(|err| format!("解析审批后会话状态失败: {err}"))?;
        self.active_turn.store(session.running, Ordering::Relaxed);
        Ok(session)
    }

    pub async fn stop_turn(&self) -> Result<(), String> {
        let mut slot = self.process.lock().await;
        if let Some(endpoint) = self.live_endpoint(&mut slot) {
            let _guard = InFlightGuard::enter(self);
            let _ = self
                .http_client
                .post(format!("{}/stop", endpoint.ai_url))
                .header(INTERNAL_TOKEN_HEADER, &endpoint.token)
                .timeout(Duration::from_secs(5))
                .send()
                .await;
        }
        self.active_turn.store(false, Ordering::Relaxed);
        Ok(())
    }

    pub async fn clear_session(&self, state: &Arc<AppState>) -> Result<AiSessionState, String> {
        // Hold the process slot through shutdown and removal. A concurrent wake
        // must not recover an old WAL or recreate the projection mid-clear.
        let mut lock = self.process.lock().await;
        if let Some(proc) = lock.take() {
            terminate_companion(self, proc).await;
        }
        let db = &state.runtime_paths.ai_db;
        let wal = db.with_extension("sqlite-wal");
        let shm = db.with_extension("sqlite-shm");
        let cache = session_cache_path(db);
        for file in [db, &wal, &shm, &cache] {
            match tokio::fs::remove_file(file).await {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(format!("清理会话存储失败: {err}")),
            }
        }
        let empty = AiSessionState::default();
        self.broadcast_event(&json!({
            "type": "session_snapshot",
            "session": &empty
        }));
        Ok(empty)
    }

    pub async fn stop_companion(&self) {
        let mut lock = self.process.lock().await;
        if let Some(proc) = lock.take() {
            terminate_companion(self, proc).await;
        }
    }

    pub async fn shutdown(&self) {
        self.stop_companion().await;
        if let Some(mut bridge) = self.loopback.lock().await.take() {
            if let Some(tx) = bridge.shutdown_tx.take() {
                let _ = tx.send(());
            }
            let _ = tokio::time::timeout(Duration::from_secs(2), &mut bridge.server_task).await;
            bridge.server_task.abort();
        }
    }
}

fn extract_error_message(body: &str, fallback: &str) -> String {
    if let Ok(val) = serde_json::from_str::<JsonValue>(body) {
        if let Some(msg) = val
            .get("error")
            .or_else(|| val.get("message"))
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
        {
            return msg.to_string();
        }
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.chars().take(240).collect()
    }
}

fn cleanup_dead_companion(sup: &AiSupervisor, dead: Option<RunningCompanion>) {
    if let Some(proc) = dead {
        proc.relay_task.abort();
        proc.stderr_task.abort();
        proc.idle_task.abort();
    }
    *sup.current_token.write().unwrap() = None;
    sup.process_running.store(false, Ordering::Relaxed);
    sup.active_turn.store(false, Ordering::Relaxed);
    sup.broadcast_event(&json!({
        "type": "process_state",
        "running": false
    }));
}

async fn terminate_companion(sup: &AiSupervisor, mut proc: RunningCompanion) {
    // The idle watchdog is also a termination caller. Cancelling it here
    // would interrupt its own cleanup at the first await.
    if tokio::task::try_id() != Some(proc.idle_task.id()) {
        proc.idle_task.abort();
    }
    proc.relay_task.abort();
    let _ = (&mut proc.relay_task).await;

    let _ = sup
        .http_client
        .post(format!("{}/shutdown", proc.endpoint.ai_url))
        .header(INTERNAL_TOKEN_HEADER, &proc.endpoint.token)
        .timeout(Duration::from_millis(500))
        .send()
        .await;

    #[cfg(unix)]
    if let Some(pid) = proc.child.id() {
        use nix::sys::signal::{kill, Signal};
        use nix::unistd::Pid;
        let _ = kill(Pid::from_raw(pid as i32), Signal::SIGTERM);
    }

    if tokio::time::timeout(Duration::from_millis(1500), proc.child.wait())
        .await
        .is_err()
    {
        let _ = proc.child.start_kill();
        let _ = proc.child.wait().await;
    }

    proc.stderr_task.abort();
    *sup.current_token.write().unwrap() = None;
    sup.process_running.store(false, Ordering::Relaxed);
    sup.active_turn.store(false, Ordering::Relaxed);
    sup.broadcast_event(&json!({
        "type": "process_state",
        "running": false
    }));
}

// The companion emits one JSON object per data line. HTTP chunks may split
// anywhere, including in the middle of a code point or a CRLF delimiter.
const MAX_EVENT_LINE: usize = 8 * 1024 * 1024;

#[derive(Default)]
struct EventLines {
    pending: Vec<u8>,
    discarding: bool,
}

impl EventLines {
    fn push(&mut self, chunk: &[u8], mut deliver: impl FnMut(&str)) -> bool {
        let mut gap = false;
        for part in chunk.split_inclusive(|byte| *byte == b'\n') {
            if !self.discarding {
                if part.len() > MAX_EVENT_LINE - self.pending.len() {
                    self.discarding = true;
                    gap = true;
                } else {
                    self.pending.extend_from_slice(part);
                }
            }
            if !part.ends_with(b"\n") {
                continue;
            }
            if !self.discarding {
                match std::str::from_utf8(&self.pending) {
                    Ok(line) => {
                        if let Some(data) = line
                            .strip_prefix("data:")
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            deliver(data);
                        }
                    }
                    Err(_) => gap = true,
                }
            }
            self.pending.clear();
            self.discarding = false;
        }
        gap
    }
}

impl AiSupervisor {
    fn relay_event(&self, data: &str) {
        let Ok(parsed) = serde_json::from_str::<JsonValue>(data) else {
            self.broadcast_event(&json!({"type":"resync_required"}));
            return;
        };
        let running = match parsed.get("type").and_then(JsonValue::as_str) {
            Some("turn_started") => Some(true),
            Some("turn_finished" | "turn_parked" | "turn_failed" | "turn_stopped") => Some(false),
            Some("session_snapshot") => parsed
                .pointer("/session/running")
                .and_then(JsonValue::as_bool),
            _ => None,
        };
        if let Some(running) = running {
            self.active_turn.store(running, Ordering::Relaxed);
        }
        self.touch();
        let _ = self.events_tx.send(data.to_string());
    }

    async fn resync_relay(&self, endpoint: &CompanionEndpoint) {
        match tokio::time::timeout(
            Duration::from_secs(2),
            self.fetch_companion_session(endpoint),
        )
        .await
        {
            Ok(Ok(session)) => {
                self.broadcast_event(&json!({"type":"session_snapshot", "session": session}))
            }
            _ => self.broadcast_event(&json!({"type":"resync_required"})),
        }
    }
}

fn spawn_event_relay(
    state: Arc<AppState>,
    endpoint: CompanionEndpoint,
    generation: u64,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let sup = &state.ai.supervisor;
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(Duration::from_secs(45))
            .build()
            .expect("loopback SSE client");
        let mut delay = Duration::from_millis(250);
        loop {
            let response = client
                .get(format!("{}/events", endpoint.ai_url))
                .header(INTERNAL_TOKEN_HEADER, &endpoint.token)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status);
            match response {
                Ok(resp) => {
                    let mut lines = EventLines::default();
                    let mut stream = resp.bytes_stream();
                    while let Some(Ok(chunk)) = stream.next().await {
                        // Order SSE updates after command acknowledgements and
                        // never publish a retired child's buffered events.
                        let _slot = sup.process.lock().await;
                        if sup.generation_seq.load(Ordering::Relaxed) != generation {
                            return;
                        }
                        if lines.push(&chunk, |data| sup.relay_event(data)) {
                            sup.resync_relay(&endpoint).await;
                        }
                        delay = Duration::from_millis(250);
                    }
                }
                Err(err) => debug!(%err, generation, "harbor-ai SSE connection failed"),
            }
            {
                let mut slot = sup.process.lock().await;
                if !slot
                    .as_ref()
                    .is_some_and(|proc| proc.generation == generation)
                    || sup.live_endpoint(&mut slot).is_none()
                    || state.lifecycle.is_shutting_down()
                {
                    return;
                }
                // An incomplete stream can hide the final event. Reconcile
                // immediately, then reconnect for the companion's next snapshot.
                sup.resync_relay(&endpoint).await;
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(5));
        }
    })
}

fn spawn_idle_watchdog(state: Arc<AppState>, generation: u64) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let timeout_ms = state.ai.supervisor.idle_timeout_ms.load(Ordering::Relaxed);
            let poll_ms = (timeout_ms / 4).clamp(25, 5_000);
            tokio::time::sleep(Duration::from_millis(poll_ms)).await;

            if state.ai.supervisor.is_active_turn()
                || state.ai.supervisor.in_flight_calls.load(Ordering::SeqCst) > 0
            {
                state.ai.supervisor.touch();
                continue;
            }

            let elapsed = now_epoch_ms()
                .saturating_sub(state.ai.supervisor.last_activity_ms.load(Ordering::Relaxed));
            if elapsed < timeout_ms {
                continue;
            }

            // Serialize termination with the next wake. The previous
            // generation must finish clearing its token before a new handshake.
            let sup = &state.ai.supervisor;
            let mut slot = sup.process.lock().await;
            if !slot.as_ref().is_some_and(|p| p.generation == generation) {
                break;
            }
            if sup.is_active_turn()
                || sup.in_flight_calls.load(Ordering::SeqCst) > 0
                || now_epoch_ms().saturating_sub(sup.last_activity_ms.load(Ordering::Relaxed))
                    < timeout_ms
            {
                continue;
            }
            if let Some(proc) = slot.take() {
                info!(
                    generation,
                    idle_ms = elapsed,
                    "Hibernating idle harbor-ai companion process"
                );
                terminate_companion(sup, proc).await;
            }
            break;
        }
    })
}

fn build_internal_tool_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/internal/tools", get(internal_list_tools))
        .route("/internal/tools/call", post(internal_call_tool))
        .with_state(state)
}

async fn internal_list_tools(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !state.ai.supervisor.verify_token(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Unauthorized internal AI token" })),
        )
            .into_response();
    }
    state.ai.supervisor.touch();
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "tools": tools::tools_catalog(),
            "destructive_tools": tools::DESTRUCTIVE_TOOLS,
        })),
    )
        .into_response()
}

async fn internal_call_tool(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<InternalToolCallRequest>,
) -> Response {
    if !state.ai.supervisor.verify_token(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Unauthorized internal AI token" })),
        )
            .into_response();
    }
    state.ai.supervisor.touch();
    let human_approved = headers
        .get(INTERNAL_APPROVED_HEADER)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == "true");

    match tools::execute_tool_call(&state, &req.name, &req.arguments, human_approved).await {
        Ok(outcome) => {
            let revision = state.data_revision.load(Ordering::Relaxed);
            if outcome.is_mutating {
                state.ai.supervisor.broadcast_event(&json!({
                    "type": "harbor_mutated",
                    "tool": req.name,
                    "data_revision": revision,
                }));
            }
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "is_mutating": outcome.is_mutating,
                    "data_revision": revision,
                    "data": outcome.data,
                })),
            )
                .into_response()
        }
        Err(err) => {
            let status = match err {
                ToolExecutionError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
                ToolExecutionError::ApprovalRequired(_) => StatusCode::FORBIDDEN,
                ToolExecutionError::UnknownTool(_) => StatusCode::NOT_FOUND,
                ToolExecutionError::InvalidArguments(_) => StatusCode::BAD_REQUEST,
                ToolExecutionError::ExecutionFailed(_) => StatusCode::OK,
            };
            (
                status,
                Json(json!({
                    "ok": false,
                    "error": err.message(),
                })),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod companion_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Config;
    use crate::test_support::isolated_stopped_state;

    #[test]
    fn constant_time_token_equality_rejects_mismatched_lengths_and_bytes() {
        assert!(constant_time_eq(b"abcdef", b"abcdef"));
        assert!(!constant_time_eq(b"abcdef", b"abcdeg"));
        assert!(!constant_time_eq(b"abcdef", b"abcde"));
    }

    #[tokio::test]
    async fn internal_loopback_bridge_enforces_token_and_destructive_approval_headers() {
        let (_root, state) = isolated_stopped_state(Config::default());
        state.initializing.store(false, Ordering::Relaxed);
        let url = state
            .ai
            .supervisor
            .ensure_loopback_for_test(&state, "secret-token-123")
            .await;

        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // Missing or invalid token -> 401
        let unauth = client
            .get(format!("{url}/internal/tools"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let wrong_token = client
            .post(format!("{url}/internal/tools/call"))
            .header("X-Harbor-Ai-Token", "wrong-token")
            .json(&json!({"name": "get_status", "arguments": {}}))
            .send()
            .await
            .unwrap();
        assert_eq!(wrong_token.status(), StatusCode::UNAUTHORIZED);

        // Valid token + read-only tool -> 200
        let status_res = client
            .post(format!("{url}/internal/tools/call"))
            .header("X-Harbor-Ai-Token", "secret-token-123")
            .json(&json!({"name": "get_status", "arguments": {}}))
            .send()
            .await
            .unwrap();
        assert_eq!(status_res.status(), StatusCode::OK);
        let body: JsonValue = status_res.json().await.unwrap();
        assert_eq!(body["ok"], true);
        assert!(body["data"].get("mcp").is_none());

        // Destructive L3 tool without X-Harbor-Ai-Approved: true -> 403 Forbidden
        let unapproved = client
            .post(format!("{url}/internal/tools/call"))
            .header("X-Harbor-Ai-Token", "secret-token-123")
            .json(&json!({"name": "stop_service", "arguments": {}}))
            .send()
            .await
            .unwrap();
        assert_eq!(unapproved.status(), StatusCode::FORBIDDEN);

        // Destructive L3 tool WITH X-Harbor-Ai-Approved: true -> 200 OK
        let approved = client
            .post(format!("{url}/internal/tools/call"))
            .header("X-Harbor-Ai-Token", "secret-token-123")
            .header("X-Harbor-Ai-Approved", "true")
            .json(&json!({"name": "stop_service", "arguments": {}}))
            .send()
            .await
            .unwrap();
        assert_eq!(approved.status(), StatusCode::OK);
        let approved_body: JsonValue = approved.json().await.unwrap();
        assert_eq!(approved_body["ok"], true);

        state.ai.supervisor.shutdown().await;
    }

    #[tokio::test]
    async fn hibernated_session_reads_projection_and_clears_without_spawning() {
        let (_root, state) = isolated_stopped_state(Config::default());
        let legacy = state.runtime_paths.ai_db.with_file_name("ai.sqlite");
        let old_snapshot = legacy.with_file_name("ai-session.json");
        tokio::fs::create_dir_all(legacy.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(&legacy, b"old private history")
            .await
            .unwrap();
        tokio::fs::write(
            &old_snapshot,
            br#"{"session_id":"legacy","messages":[],"running":false}"#,
        )
        .await
        .unwrap();
        assert_ne!(legacy, state.runtime_paths.ai_db);
        let empty = state.ai.supervisor.get_session(&state).await.unwrap();
        assert_eq!(empty.session_id, "default");
        assert!(empty.messages.is_empty());
        assert!(!state.ai.supervisor.is_process_running());

        // Write a cached session projection on disk and verify zero-spawn read
        let cache_file = session_cache_path(&state.runtime_paths.ai_db);
        tokio::fs::create_dir_all(cache_file.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(
            &cache_file,
            serde_json::to_vec(&json!({
                "session_id": "default",
                "running": true,
                "messages": [{
                    "id": "m1",
                    "role": "user",
                    "content": "检查当前代理状态",
                    "thinking_enabled": false,
                    "tool_calls": [],
                    "created_at_ms": 1000
                }]
            }))
            .unwrap(),
        )
        .await
        .unwrap();

        let loaded = state.ai.supervisor.get_session(&state).await.unwrap();
        assert!(
            !loaded.running,
            "hibernated projection must force running=false"
        );
        assert_eq!(loaded.messages.len(), 1);
        assert_eq!(loaded.messages[0].content, "检查当前代理状态");
        assert!(!state.ai.supervisor.is_process_running());

        let cleared = state.ai.supervisor.clear_session(&state).await.unwrap();
        assert!(cleared.messages.is_empty());
        assert!(!cache_file.exists());
        assert!(legacy.exists() && old_snapshot.exists());
    }
}
