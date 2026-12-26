#[cfg(not(windows))]
use std::fs;
#[cfg(not(windows))]
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[cfg(not(windows))]
use futures::StreamExt;
#[cfg(not(windows))]
use sha2::{Digest, Sha256};
#[cfg(not(windows))]
use tokio::io::AsyncWriteExt;
use tokio::time::{sleep, Duration};
#[cfg(not(windows))]
use tracing::info;
use tracing::{error, warn};

#[cfg(any(not(windows), test))]
use crate::error::AppError;
use crate::error::AppResult;
#[cfg(any(not(windows), test))]
use crate::models::GitHubAsset;
use crate::models::{GitHubRelease, VersionCheckStatus, VersionInfo};
#[cfg(not(windows))]
use crate::services::singbox::is_sing_box_running;
use crate::services::singbox::kernel_status;
#[cfg(not(windows))]
use crate::services::singbox::{start_sing_internal, stop_sing_internal};
#[cfg(not(windows))]
use crate::state::UpgradeQuiescence;
use crate::state::{AppState, CachedRelease, VersionCache};
use crate::VERSION;

const CACHE_TTL: Duration = Duration::from_secs(600);
const GITHUB_RELEASES_PREFIX: &str = "https://github.com/YUxiangLuo/miao/releases/";
const GITHUB_WEB_LATEST_URL: &str = "https://github.com/YUxiangLuo/miao/releases/latest";
const GITHUB_API_LATEST_URL: &str = "https://api.github.com/repos/YUxiangLuo/miao/releases/latest";
#[cfg(any(not(windows), test))]
const GITHUB_API_TAG_PREFIX: &str = "https://api.github.com/repos/YUxiangLuo/miao/releases/tags/";
const WEB_PROBE_MAX_ATTEMPTS: u32 = 2;
#[cfg(not(test))]
const PROBE_RETRY_DELAY: Duration = Duration::from_millis(300);
#[cfg(test)]
const PROBE_RETRY_DELAY: Duration = Duration::from_millis(10);
#[cfg(any(not(windows), test))]
const MAX_SHA256_SIDECAR_BYTES: usize = 4 * 1024;
#[cfg(not(windows))]
const MAX_UPGRADE_BINARY_BYTES: u64 = 128 * 1024 * 1024;
#[cfg(not(windows))]
const DOWNLOAD_MAX_ATTEMPTS: u32 = 3;
#[cfg(not(windows))]
const DOWNLOAD_RETRY_BASE_MS: u64 = 500;
#[cfg(not(windows))]
const HANDOFF_RESPONSE_FLUSH_DELAY: Duration = Duration::from_millis(500);

#[cfg(any(not(windows), test))]
const MARKER_STATE_INSTALLED: &str = "installed";
#[cfg(any(not(windows), test))]
const MARKER_STATE_BOOTING: &str = "booting";
#[cfg(any(not(windows), test))]
const MARKER_STATE_UNTRACKED: &str = "untracked";

#[cfg(any(not(windows), test))]
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct UpgradePending {
    expected_version: String,
    state: String,
    #[serde(default)]
    boot_pid: Option<u32>,
}

#[cfg(not(windows))]
struct UpgradePaths {
    current_exe: PathBuf,
    staged: PathBuf,
    backup: PathBuf,
    pending: PathBuf,
}

#[cfg(not(windows))]
impl UpgradePaths {
    fn for_exe(current_exe: &Path) -> Self {
        let display = current_exe.display();
        Self {
            current_exe: current_exe.to_path_buf(),
            staged: PathBuf::from(format!("{display}.new")),
            backup: PathBuf::from(format!("{display}.bak")),
            pending: PathBuf::from(format!("{display}.upgrade-pending.json")),
        }
    }
}

#[cfg(any(not(windows), test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingUpgradeAction {
    /// An older installer left a backup of unknown provenance. Never execute
    /// it automatically. Only the owner of a healthy boot may retire it.
    ObserveUntracked { pid: u32 },
    /// First boot of the expected upgraded binary: record `booting` + current PID.
    TransitionToBooting { pid: u32 },
    /// Concurrent CLI launch while `boot_pid` is alive, or no backup to restore.
    KeepBootingWindow,
    /// Version mismatch or crashed `booting` process with retained `.bak`.
    RollbackToBackup,
}

#[cfg(any(not(windows), test))]
fn decide_pending_upgrade(
    marker: Option<&UpgradePending>,
    current_ver: &str,
    current_pid: u32,
    backup_exists: bool,
    is_pid_alive: impl FnOnce(u32) -> bool,
) -> PendingUpgradeAction {
    let Some(marker) = marker.filter(|m| m.state != MARKER_STATE_UNTRACKED) else {
        return if backup_exists && !marker.and_then(|m| m.boot_pid).is_some_and(is_pid_alive) {
            PendingUpgradeAction::ObserveUntracked { pid: current_pid }
        } else {
            PendingUpgradeAction::KeepBootingWindow
        };
    };
    if parse_semver_tag(&marker.expected_version) != parse_semver_tag(current_ver) {
        // The activated executable is not the release recorded by the
        // installer. Do not grant it a health window; restore the retained
        // binary immediately when possible.
        return if backup_exists {
            PendingUpgradeAction::RollbackToBackup
        } else {
            PendingUpgradeAction::KeepBootingWindow
        };
    }
    match marker.state.as_str() {
        MARKER_STATE_INSTALLED => PendingUpgradeAction::TransitionToBooting { pid: current_pid },
        MARKER_STATE_BOOTING => {
            // Linux CLI allows multiple panel processes. A concurrent launch is
            // not evidence that the first upgraded process crashed.
            if marker.boot_pid.is_some_and(is_pid_alive) || !backup_exists {
                PendingUpgradeAction::KeepBootingWindow
            } else {
                PendingUpgradeAction::RollbackToBackup
            }
        }
        _ => PendingUpgradeAction::KeepBootingWindow,
    }
}

#[cfg(not(windows))]
fn marker_belongs_to_current_boot(
    marker: &UpgradePending,
    current_ver: &str,
    current_pid: u32,
) -> bool {
    matches!(
        marker.state.as_str(),
        MARKER_STATE_BOOTING | MARKER_STATE_UNTRACKED
    ) && marker.boot_pid == Some(current_pid)
        && parse_semver_tag(&marker.expected_version) == parse_semver_tag(current_ver)
}

#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    use nix::{errno::Errno, sys::signal, unistd::Pid};

    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    match signal::kill(Pid::from_raw(pid as i32), None) {
        Ok(()) | Err(Errno::EPERM) => true,
        Err(_) => false,
    }
}

#[cfg(all(not(windows), not(unix)))]
fn process_is_alive(_pid: u32) -> bool {
    false
}

#[cfg(all(test, not(windows)))]
fn upgrade_pending_path(current_exe: &Path) -> PathBuf {
    UpgradePaths::for_exe(current_exe).pending
}

#[cfg(not(windows))]
fn write_upgrade_pending(path: &Path, pending: &UpgradePending) -> AppResult<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    std::io::Write::write_all(&mut temp, &serde_json::to_vec(pending)?)?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .map_err(|e| AppError::context("Failed to activate upgrade marker", e.error))?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

// Serialize the short on-disk transitions across CLI processes. The directory
// inode stays the same when the executable and marker are atomically replaced.
#[cfg(not(windows))]
fn lock_upgrade_directory(paths: &UpgradePaths) -> AppResult<fs::File> {
    let dir = fs::File::open(paths.current_exe.parent().unwrap_or_else(|| Path::new(".")))?;
    dir.lock()?;
    Ok(dir)
}

#[cfg(not(windows))]
fn restore_upgrade_backup(paths: &UpgradePaths, dir: &fs::File) -> AppResult<()> {
    // Never move the live path out of the way, even during rollback.
    fs::rename(&paths.backup, &paths.current_exe)
        .map_err(|e| AppError::context("Failed to restore previous binary", e))?;
    dir.sync_all()?;
    let _ = fs::remove_file(&paths.pending);
    Ok(())
}

/// Reconcile a previous self-upgrade before normal startup. The first boot of
/// the new binary moves `installed` to `booting`; a second boot before embedded
/// extraction and the expected data plane become healthy rolls back to the
/// retained executable.
#[cfg(not(windows))]
fn upgrade_requires_rollback(current_exe: &Path) -> AppResult<bool> {
    let paths = UpgradePaths::for_exe(current_exe);
    let pending = match fs::read(&paths.pending) {
        Ok(bytes) => Some(serde_json::from_slice::<UpgradePending>(&bytes)?),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(AppError::context("Failed to read upgrade marker", err)),
    };
    // A hard link still pointing to the live inode means publication never
    // happened. Removing that extra name cannot lose the old executable.
    #[cfg(unix)]
    if let (Ok(current), Ok(backup)) = (
        fs::metadata(current_exe),
        fs::symlink_metadata(&paths.backup),
    ) {
        use std::os::unix::fs::MetadataExt;
        if current.dev() == backup.dev() && current.ino() == backup.ino() {
            fs::remove_file(&paths.backup)?;
            let _ = fs::remove_file(&paths.pending);
            let _ = fs::remove_file(&paths.staged);
            return Ok(false);
        }
    }
    let backup_exists = paths.backup.try_exists()?;
    if !backup_exists
        && pending.as_ref().is_some_and(|marker| {
            matches!(
                marker.state.as_str(),
                MARKER_STATE_INSTALLED | MARKER_STATE_BOOTING | MARKER_STATE_UNTRACKED
            ) && !marker.boot_pid.is_some_and(process_is_alive)
        })
    {
        // A completed rollback or a previous health acknowledgement can be
        // interrupted between consuming the backup and retiring its journal.
        fs::remove_file(&paths.pending)?;
        return Ok(false);
    }
    let action = decide_pending_upgrade(
        pending.as_ref(),
        &current_version(),
        std::process::id(),
        backup_exists,
        process_is_alive,
    );
    match action {
        PendingUpgradeAction::ObserveUntracked { pid } => {
            write_upgrade_pending(
                &paths.pending,
                &UpgradePending {
                    expected_version: current_version(),
                    state: MARKER_STATE_UNTRACKED.to_owned(),
                    boot_pid: Some(pid),
                },
            )?;
            Ok(false)
        }
        PendingUpgradeAction::TransitionToBooting { pid } => {
            let mut updated = pending.expect("installed marker exists");
            updated.state = MARKER_STATE_BOOTING.to_string();
            updated.boot_pid = Some(pid);
            write_upgrade_pending(&paths.pending, &updated)?;
            Ok(false)
        }
        PendingUpgradeAction::KeepBootingWindow => Ok(false),
        PendingUpgradeAction::RollbackToBackup => Ok(true),
    }
}

#[cfg(not(windows))]
pub fn reconcile_pending_upgrade() -> AppResult<()> {
    let current_exe = std::env::current_exe()?;
    let paths = UpgradePaths::for_exe(&current_exe);
    if !paths.pending.try_exists()? && !paths.backup.try_exists()? {
        return Ok(());
    }
    let dir = lock_upgrade_directory(&paths)?;
    if !upgrade_requires_rollback(&current_exe)? {
        return Ok(());
    }
    restore_upgrade_backup(&paths, &dir)?;
    drop(dir);
    let args: Vec<String> = std::env::args().collect();
    let err = exec_replace(std::process::Command::new(&paths.current_exe).args(&args[1..]));
    Err(AppError::message(format!(
        "Failed to exec restored binary: {err}"
    )))
}

#[cfg(windows)]
pub fn reconcile_pending_upgrade() -> AppResult<()> {
    Ok(())
}

#[cfg(not(windows))]
pub fn mark_upgrade_healthy() {
    let Ok(current_exe) = std::env::current_exe() else {
        return;
    };
    mark_upgrade_healthy_at(&current_exe);
}

#[cfg(windows)]
pub fn mark_upgrade_healthy() {}

#[cfg(not(windows))]
fn mark_upgrade_healthy_at(current_exe: &Path) {
    let paths = UpgradePaths::for_exe(current_exe);
    if !paths.pending.exists() {
        return;
    }
    let Ok(dir) = lock_upgrade_directory(&paths) else {
        return;
    };
    let Ok(bytes) = fs::read(&paths.pending) else {
        return;
    };
    let Ok(marker) = serde_json::from_slice::<UpgradePending>(&bytes) else {
        return;
    };
    // A delayed health observer must never acknowledge another boot or an
    // upgrade that this process has just installed but has not exec'd yet.
    if !marker_belongs_to_current_boot(&marker, &current_version(), std::process::id()) {
        return;
    }
    // Make the acknowledgement durable first. A leftover untracked backup is
    // harmless, while an old booting marker could trigger a spurious rollback.
    if let Err(err) = fs::remove_file(&paths.pending).and_then(|()| dir.sync_all()) {
        warn!(%err, "Could not persist upgrade health confirmation");
        return;
    }
    let _ = fs::remove_file(paths.backup);
}

/// 流式下载到临时文件并增量 SHA256；成功时文件已关闭且校验通过。
#[cfg(not(windows))]
async fn download_binary_streaming_once(
    client: &reqwest::Client,
    url: &str,
    expected_size: u64,
    expected_hex: &str,
    temp_path: &Path,
) -> AppResult<()> {
    let response = client
        .get(url)
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(|e| AppError::context("Download request failed", e))?
        .error_for_status()
        .map_err(|e| AppError::context("Download HTTP error", e))?;

    let expected_size = if expected_size > 0 {
        expected_size
    } else {
        response.content_length().unwrap_or(0)
    };
    if expected_size > MAX_UPGRADE_BINARY_BYTES {
        return Err(AppError::message(format!(
            "Release binary size ({expected_size} bytes) exceeds safety limit ({MAX_UPGRADE_BINARY_BYTES} bytes)"
        )));
    }
    if expected_size == 0 {
        warn!("Asset size is unknown; size validation will rely on safety cap and SHA256");
    }

    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(temp_path)
        .await
        .map_err(|e| AppError::context("Failed to create temp file", e))?;

    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_logged_percent = 0u8;
    let mut stream = response.bytes_stream();

    while let Some(chunk_result) = stream.next().await {
        let chunk: bytes::Bytes =
            chunk_result.map_err(|e| AppError::context("Download stream error", e))?;
        let n = chunk.len() as u64;
        if downloaded + n > MAX_UPGRADE_BINARY_BYTES {
            let _ = tokio::fs::remove_file(temp_path).await;
            return Err(AppError::message(format!(
                "Download exceeds safety limit ({MAX_UPGRADE_BINARY_BYTES} bytes)"
            )));
        }
        if expected_size > 0 && downloaded + n > expected_size {
            let _ = tokio::fs::remove_file(temp_path).await;
            return Err(AppError::message(format!(
                "Download exceeds expected size ({expected_size} bytes)"
            )));
        }
        hasher.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|e| AppError::context("Failed to write temp file", e))?;
        downloaded += n;

        if expected_size > 0 {
            let percent = ((downloaded as f64 / expected_size as f64) * 100.0) as u8;
            if percent >= last_logged_percent + 10 {
                info!(
                    percent = percent,
                    downloaded = downloaded,
                    total = expected_size,
                    "Download progress"
                );
                last_logged_percent = percent;
            }
        }
    }

    file.shutdown()
        .await
        .map_err(|e| AppError::context("Failed to finalize temp file", e))?;
    drop(file);

    if expected_size > 0 && downloaded != expected_size {
        let _ = tokio::fs::remove_file(temp_path).await;
        return Err(AppError::message(format!(
            "Downloaded file size mismatch: expected {} bytes, got {} bytes",
            expected_size, downloaded
        )));
    }

    let actual_hex = hex::encode(hasher.finalize());
    if actual_hex != expected_hex {
        let _ = tokio::fs::remove_file(temp_path).await;
        return Err(AppError::message(format!(
            "SHA256 mismatch: expected {expected_hex} (from GitHub release metadata), got {actual_hex}"
        )));
    }

    info!(
        sha256 = %actual_hex,
        bytes = downloaded,
        "Downloaded binary SHA256 matches release checksum"
    );
    Ok(())
}

#[cfg(not(windows))]
async fn download_binary_streaming_retried(
    client: &reqwest::Client,
    url: &str,
    expected_size: u64,
    expected_hex: &str,
    temp_path: &Path,
) -> AppResult<()> {
    let mut last_err: Option<AppError> = None;
    for attempt in 0..DOWNLOAD_MAX_ATTEMPTS {
        if attempt > 0 {
            let _ = tokio::fs::remove_file(temp_path).await;
            sleep(Duration::from_millis(
                DOWNLOAD_RETRY_BASE_MS * (1 << (attempt - 1)),
            ))
            .await;
            warn!(
                attempt = attempt + 1,
                max = DOWNLOAD_MAX_ATTEMPTS,
                "retrying binary download"
            );
        }
        match download_binary_streaming_once(client, url, expected_size, expected_hex, temp_path)
            .await
        {
            Ok(()) => return Ok(()),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.expect("binary download retry loop"))
}

#[derive(Clone, Debug)]
struct ReleaseEndpoints {
    web_latest_url: String,
    web_releases_prefix: String,
    api_latest_url: String,
    #[cfg(any(not(windows), test))]
    api_tag_prefix: String,
}

impl ReleaseEndpoints {
    fn github() -> Self {
        Self {
            web_latest_url: GITHUB_WEB_LATEST_URL.to_string(),
            web_releases_prefix: GITHUB_RELEASES_PREFIX.to_string(),
            api_latest_url: GITHUB_API_LATEST_URL.to_string(),
            #[cfg(any(not(windows), test))]
            api_tag_prefix: GITHUB_API_TAG_PREFIX.to_string(),
        }
    }
}

#[derive(Clone, Debug)]
struct VersionProbeError {
    status: VersionCheckStatus,
    message: String,
}

impl VersionProbeError {
    fn new(status: VersionCheckStatus, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

enum ApiFetchOutcome {
    Fresh(CachedRelease),
    NotModified,
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn header_str<'a>(headers: &'a reqwest::header::HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn is_github_rate_limited(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    body_snippet: &str,
) -> bool {
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return true;
    }
    if status != reqwest::StatusCode::FORBIDDEN {
        return false;
    }
    header_str(headers, "x-ratelimit-remaining")
        .map(str::trim)
        .is_some_and(|remaining| remaining == "0")
        || header_str(headers, "retry-after").is_some()
        || body_snippet.to_ascii_lowercase().contains("rate limit")
}

/// 解析 `releases/latest` 的 302 `Location` 重定向，仅接受同源且路径为
/// `<releases_prefix>tag/<semver>` 的目标，防止外部跳转或路径注入。
fn parse_redirect_tag(location: &str, releases_prefix: &str) -> Option<(String, String)> {
    let base = url::Url::parse(releases_prefix).ok()?;
    let resolved = base.join(location.trim()).ok()?;
    if resolved.scheme() != base.scheme()
        || resolved.host_str() != base.host_str()
        || resolved.port_or_known_default() != base.port_or_known_default()
        || resolved.query().is_some()
        || resolved.fragment().is_some()
    {
        return None;
    }
    let tag_prefix = format!("{releases_prefix}tag/");
    let tag = resolved.as_str().strip_prefix(&tag_prefix)?;
    if tag.is_empty() || tag.contains('/') || parse_semver_tag(tag).is_none() {
        return None;
    }
    Some((tag.to_string(), resolved.to_string()))
}

async fn probe_latest_tag_via_redirect(
    client: &reqwest::Client,
    endpoints: &ReleaseEndpoints,
) -> Result<(String, String), VersionProbeError> {
    let mut last_error =
        VersionProbeError::new(VersionCheckStatus::NetworkError, "GitHub 发布页探测失败");

    for attempt in 0..WEB_PROBE_MAX_ATTEMPTS {
        if attempt > 0 {
            sleep(PROBE_RETRY_DELAY).await;
        }
        let response = match client
            .head(&endpoints.web_latest_url)
            .header("User-Agent", "harbor")
            .send()
            .await
        {
            Ok(resp) if resp.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED => {
                match client
                    .get(&endpoints.web_latest_url)
                    .header("User-Agent", "harbor")
                    .send()
                    .await
                {
                    Ok(get_resp) => get_resp,
                    Err(err) => {
                        last_error = classify_reqwest_error("连接 GitHub 发布页失败", err);
                        continue;
                    }
                }
            }
            Ok(resp) => resp,
            Err(err) => {
                last_error = classify_reqwest_error("连接 GitHub 发布页失败", err);
                continue;
            }
        };

        let status = response.status();
        if status.is_redirection() {
            let location = header_str(response.headers(), "location").unwrap_or("");
            return parse_redirect_tag(location, &endpoints.web_releases_prefix).ok_or_else(|| {
                VersionProbeError::new(
                    VersionCheckStatus::NetworkError,
                    format!("GitHub 发布页重定向地址无效: {location}"),
                )
            });
        }
        if is_github_rate_limited(status, response.headers(), "") {
            return Err(VersionProbeError::new(
                VersionCheckStatus::RateLimited,
                format!("GitHub 发布页请求受限 (HTTP {})", status.as_u16()),
            ));
        }
        last_error = VersionProbeError::new(
            VersionCheckStatus::NetworkError,
            format!("GitHub 发布页返回异常状态 (HTTP {})", status.as_u16()),
        );
        if !status.is_server_error() {
            break;
        }
    }

    Err(last_error)
}

fn classify_reqwest_error(prefix: &str, err: reqwest::Error) -> VersionProbeError {
    if err.is_timeout() {
        VersionProbeError::new(VersionCheckStatus::Timeout, format!("{prefix}: 请求超时"))
    } else {
        VersionProbeError::new(VersionCheckStatus::NetworkError, format!("{prefix}: {err}"))
    }
}

async fn fetch_release_via_api(
    client: &reqwest::Client,
    endpoints: &ReleaseEndpoints,
    previous: Option<&CachedRelease>,
) -> Result<ApiFetchOutcome, VersionProbeError> {
    let mut request = client
        .get(&endpoints.api_latest_url)
        .header("User-Agent", "harbor")
        .header("Accept", "application/vnd.github+json");
    if let Some(etag) = previous.and_then(|cached| cached.etag.as_deref()) {
        request = request.header("If-None-Match", etag);
    }

    let response = request
        .send()
        .await
        .map_err(|err| classify_reqwest_error("请求 GitHub API 失败", err))?;

    let status = response.status();
    if status == reqwest::StatusCode::NOT_MODIFIED && previous.is_some() {
        return Ok(ApiFetchOutcome::NotModified);
    }

    let headers = response.headers().clone();
    let etag = header_str(&headers, "etag").map(str::to_string);
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        let snippet: String = body.chars().take(240).collect();
        if is_github_rate_limited(status, &headers, &snippet) {
            let remaining = header_str(&headers, "x-ratelimit-remaining").unwrap_or("unknown");
            let reset = header_str(&headers, "x-ratelimit-reset").unwrap_or("unknown");
            warn!(
                status = status.as_u16(),
                ratelimit_remaining = remaining,
                ratelimit_reset = reset,
                "GitHub API rate limit exceeded during version check"
            );
            return Err(VersionProbeError::new(
                VersionCheckStatus::RateLimited,
                format!("GitHub API 限流 (HTTP {})", status.as_u16()),
            ));
        }
        return Err(VersionProbeError::new(
            VersionCheckStatus::NetworkError,
            format!("GitHub API 返回异常状态 (HTTP {})", status.as_u16()),
        ));
    }

    let release = response.json::<GitHubRelease>().await.map_err(|err| {
        VersionProbeError::new(
            VersionCheckStatus::NetworkError,
            format!("解析 GitHub API 响应失败: {err}"),
        )
    })?;
    let html_url = release_page_url(&release, &endpoints.web_releases_prefix);
    Ok(ApiFetchOutcome::Fresh(CachedRelease {
        tag_name: release.tag_name.clone(),
        html_url,
        api_release: Some(release),
        etag,
    }))
}

fn choose_probe_error(
    web_err: &VersionProbeError,
    api_err: &VersionProbeError,
) -> VersionProbeError {
    if api_err.status == VersionCheckStatus::RateLimited {
        return api_err.clone();
    }
    if web_err.status == VersionCheckStatus::Timeout
        && api_err.status == VersionCheckStatus::Timeout
    {
        return web_err.clone();
    }
    if api_err.status == VersionCheckStatus::Timeout
        || web_err.status == VersionCheckStatus::Timeout
    {
        return VersionProbeError::new(
            VersionCheckStatus::Timeout,
            format!("{}；降级校验失败：{}", web_err.message, api_err.message),
        );
    }
    VersionProbeError::new(
        api_err.status,
        format!("{}；降级校验失败：{}", web_err.message, api_err.message),
    )
}

async fn probe_and_update_cache(
    state: &Arc<AppState>,
    endpoints: &ReleaseEndpoints,
    force_refresh: bool,
) -> Result<(CachedRelease, u64), VersionProbeError> {
    let _singleflight = state.version_fetch_lock.lock().await;

    if !force_refresh {
        let cache = state.version_cache.load();
        if let (Some(release), Some(fetched_at)) = (&cache.release, cache.fetched_at) {
            if fetched_at.elapsed() < CACHE_TTL {
                return Ok((
                    release.clone(),
                    cache.checked_at_unix.unwrap_or_else(now_unix_secs),
                ));
            }
        }
    }

    let previous_cache = state.version_cache.load();
    let previous_release = previous_cache.release.as_ref();

    let result =
        match probe_latest_tag_via_redirect(&state.version_redirect_client, endpoints).await {
            Ok((tag_name, html_url)) => {
                // 保留同一 tag 已有的 API 元数据与 ETag，减少后续在线升级对 API 的额外请求。
                let (api_release, etag) = match previous_release {
                    Some(prev) if prev.tag_name == tag_name => {
                        (prev.api_release.clone(), prev.etag.clone())
                    }
                    _ => (None, None),
                };
                Ok(CachedRelease {
                    tag_name,
                    html_url,
                    api_release,
                    etag,
                })
            }
            Err(web_err) => {
                warn!(
                    status = ?web_err.status,
                    error = %web_err.message,
                    "GitHub web redirect version check failed; falling back to REST API"
                );
                match fetch_release_via_api(&state.version_api_client, endpoints, previous_release)
                    .await
                {
                    Ok(ApiFetchOutcome::Fresh(cached)) => Ok(cached),
                    Ok(ApiFetchOutcome::NotModified) => Ok(previous_release
                        .expect("304 Not Modified only returned when previous cache exists")
                        .clone()),
                    Err(api_err) => Err(choose_probe_error(&web_err, &api_err)),
                }
            }
        };

    match result {
        Ok(release) => {
            let checked_at = now_unix_secs();
            state.version_cache.store(Arc::new(VersionCache {
                release: Some(release.clone()),
                fetched_at: Some(Instant::now()),
                checked_at_unix: Some(checked_at),
            }));
            Ok((release, checked_at))
        }
        Err(err) => {
            warn!(
                status = ?err.status,
                error = %err.message,
                "Failed to fetch latest release from GitHub"
            );
            // 保留历史已知版本与时间戳，防止已检出的更新提示凭空消失。
            Err(err)
        }
    }
}

#[cfg(test)]
pub async fn get_version_info(state: &Arc<AppState>) -> VersionInfo {
    get_version_info_with_refresh(state, false).await
}

pub async fn get_version_info_with_refresh(
    state: &Arc<AppState>,
    force_refresh: bool,
) -> VersionInfo {
    let endpoints = ReleaseEndpoints::github();
    get_version_info_with_endpoints(state, force_refresh, &endpoints).await
}

async fn get_version_info_with_endpoints(
    state: &Arc<AppState>,
    force_refresh: bool,
    endpoints: &ReleaseEndpoints,
) -> VersionInfo {
    let current = current_version();
    let upgrade_supported = crate::platform::upgrade_supported();

    // Skip passive GitHub probes until the data plane is actually ready
    // (running alone is too early: TUN/DNS/route may still be activating).
    // Explicit manual checks (`force_refresh`) still attempt the lookup.
    if !force_refresh && !kernel_status(state).await.ready {
        let cache = state.version_cache.load();
        return project_cached_or_empty(
            current,
            &cache,
            VersionCheckStatus::Skipped,
            None,
            &endpoints.web_releases_prefix,
            upgrade_supported,
        );
    }

    if !force_refresh {
        let cache = state.version_cache.load();
        if let (Some(release), Some(fetched_at)) = (&cache.release, cache.fetched_at) {
            if fetched_at.elapsed() < CACHE_TTL {
                return version_info_from_cached(
                    current,
                    release,
                    &endpoints.web_releases_prefix,
                    upgrade_supported,
                    VersionCheckStatus::Ok,
                    None,
                    cache.checked_at_unix,
                    false,
                );
            }
        }
    }

    match probe_and_update_cache(state, endpoints, force_refresh).await {
        Ok((release, checked_at)) => version_info_from_cached(
            current,
            &release,
            &endpoints.web_releases_prefix,
            upgrade_supported,
            VersionCheckStatus::Ok,
            None,
            Some(checked_at),
            false,
        ),
        Err(err) => {
            let cache = state.version_cache.load();
            project_cached_or_empty(
                current,
                &cache,
                err.status,
                Some(err.message),
                &endpoints.web_releases_prefix,
                upgrade_supported,
            )
        }
    }
}

fn release_page_url(release: &GitHubRelease, releases_prefix: &str) -> String {
    if let Some(url) = release.html_url.as_deref() {
        if url.starts_with(releases_prefix) {
            return url.to_string();
        }
    }
    format!("{releases_prefix}tag/{}", release.tag_name.trim())
}

fn canonical_asset_download_url(releases_prefix: &str, tag: &str, asset_name: &str) -> String {
    format!("{releases_prefix}download/{}/{asset_name}", tag.trim())
}

fn project_cached_or_empty(
    current: String,
    cache: &VersionCache,
    status: VersionCheckStatus,
    error: Option<String>,
    releases_prefix: &str,
    upgrade_supported: bool,
) -> VersionInfo {
    if let Some(release) = &cache.release {
        return version_info_from_cached(
            current,
            release,
            releases_prefix,
            upgrade_supported,
            status,
            error,
            cache.checked_at_unix,
            true,
        );
    }
    version_info_without_release(current, status, error, upgrade_supported)
}

#[allow(clippy::too_many_arguments)]
fn version_info_from_cached(
    current: String,
    cached: &CachedRelease,
    releases_prefix: &str,
    upgrade_supported: bool,
    check_status: VersionCheckStatus,
    check_error: Option<String>,
    checked_at_unix: Option<u64>,
    stale: bool,
) -> VersionInfo {
    let latest = cached.tag_name.clone();
    let has_update = release_is_newer_than_current(&current, &latest);
    let download_url = if upgrade_supported {
        current_arch_asset_name().and_then(|asset_name| {
            if let Some(api_release) = &cached.api_release {
                api_release
                    .assets
                    .iter()
                    .find(|asset| asset.name == asset_name)
                    .map(|asset| asset.browser_download_url.clone())
            } else {
                Some(canonical_asset_download_url(
                    releases_prefix,
                    &latest,
                    asset_name,
                ))
            }
        })
    } else {
        Some(cached.html_url.clone())
    };

    VersionInfo {
        current,
        latest: Some(latest),
        has_update,
        download_url,
        upgrade_supported,
        check_status: Some(check_status),
        check_error,
        checked_at_unix,
        stale: stale.then_some(true),
    }
}

#[cfg(test)]
fn version_info_from_release(
    current: String,
    release: &GitHubRelease,
    upgrade_supported: bool,
) -> VersionInfo {
    let cached = CachedRelease {
        tag_name: release.tag_name.clone(),
        html_url: release_page_url(release, GITHUB_RELEASES_PREFIX),
        api_release: Some(release.clone()),
        etag: None,
    };
    version_info_from_cached(
        current,
        &cached,
        GITHUB_RELEASES_PREFIX,
        upgrade_supported,
        VersionCheckStatus::Ok,
        None,
        None,
        false,
    )
}

#[cfg(not(windows))]
fn get_temp_binary_path() -> String {
    let pid = std::process::id();
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    std::env::temp_dir()
        .join(format!("harbor-new-{pid}-{timestamp}"))
        .to_string_lossy()
        .into_owned()
}

#[cfg(any(not(windows), test))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct UpgradeDownloadSpec {
    url: String,
    expected_size: u64,
    expected_hex: String,
    digest_source: &'static str,
}

#[cfg(any(not(windows), test))]
fn parse_sha256_sidecar(body: &str, asset_name: &str) -> AppResult<String> {
    let mut lines = body.lines().map(str::trim).filter(|line| !line.is_empty());
    let Some(line) = lines.next() else {
        return Err(AppError::message("SHA256 checksum file is empty"));
    };
    if lines.next().is_some() {
        return Err(AppError::message(
            "SHA256 checksum file must contain a single entry",
        ));
    }
    let mut parts = line.split_whitespace();
    let Some(hex) = parts.next() else {
        return Err(AppError::message("SHA256 checksum entry is missing digest"));
    };
    let Some(raw_name) = parts.next() else {
        return Err(AppError::message(
            "SHA256 checksum entry is missing asset filename",
        ));
    };
    if parts.next().is_some() {
        return Err(AppError::message(
            "SHA256 checksum entry contains unexpected trailing tokens",
        ));
    }
    let without_star = raw_name.strip_prefix('*').unwrap_or(raw_name);
    let normalized_name = without_star.strip_prefix("./").unwrap_or(without_star);
    if normalized_name != asset_name {
        return Err(AppError::message(format!(
            "SHA256 checksum filename mismatch: expected {asset_name}, got {raw_name}"
        )));
    }
    if hex.len() != 64 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(AppError::message(
            "SHA256 checksum entry is not a valid 64-char hex digest",
        ));
    }
    Ok(hex.to_ascii_lowercase())
}

#[cfg(any(not(windows), test))]
async fn fetch_release_by_tag_via_api(
    client: &reqwest::Client,
    endpoints: &ReleaseEndpoints,
    tag: &str,
) -> Result<GitHubRelease, VersionProbeError> {
    let url = format!("{}{}", endpoints.api_tag_prefix, tag.trim());
    let response = client
        .get(&url)
        .header("User-Agent", "harbor")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|err| classify_reqwest_error("请求 GitHub Release 元数据失败", err))?;

    let status = response.status();
    let headers = response.headers().clone();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        let snippet: String = body.chars().take(240).collect();
        if is_github_rate_limited(status, &headers, &snippet) {
            return Err(VersionProbeError::new(
                VersionCheckStatus::RateLimited,
                format!("GitHub API 限流 (HTTP {})", status.as_u16()),
            ));
        }
        return Err(VersionProbeError::new(
            VersionCheckStatus::NetworkError,
            format!("GitHub API 返回异常状态 (HTTP {})", status.as_u16()),
        ));
    }

    response.json::<GitHubRelease>().await.map_err(|err| {
        VersionProbeError::new(
            VersionCheckStatus::NetworkError,
            format!("解析 GitHub Release 元数据失败: {err}"),
        )
    })
}

#[cfg(any(not(windows), test))]
async fn fetch_sha256_sidecar_for_tag(
    client: &reqwest::Client,
    endpoints: &ReleaseEndpoints,
    tag: &str,
    asset_name: &str,
) -> AppResult<UpgradeDownloadSpec> {
    let sidecar_name = format!("{asset_name}.sha256");
    let sidecar_url =
        canonical_asset_download_url(&endpoints.web_releases_prefix, tag, &sidecar_name);
    let response = client
        .get(&sidecar_url)
        .header("User-Agent", "harbor")
        .send()
        .await
        .map_err(|e| AppError::context("Failed to fetch release SHA256 file", e))?
        .error_for_status()
        .map_err(|e| AppError::context("Release SHA256 file HTTP error", e))?;

    if response
        .content_length()
        .is_some_and(|len| len > MAX_SHA256_SIDECAR_BYTES as u64)
    {
        return Err(AppError::message(
            "Release SHA256 file exceeds safety size limit",
        ));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| AppError::context("Failed to read release SHA256 file", e))?;
    if bytes.len() > MAX_SHA256_SIDECAR_BYTES {
        return Err(AppError::message(
            "Release SHA256 file exceeds safety size limit",
        ));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| AppError::message(format!("Release SHA256 file is not valid UTF-8: {e}")))?;
    let expected_hex = parse_sha256_sidecar(text, asset_name)?;
    Ok(UpgradeDownloadSpec {
        url: canonical_asset_download_url(&endpoints.web_releases_prefix, tag, asset_name),
        expected_size: 0,
        expected_hex,
        digest_source: "release .sha256 sidecar",
    })
}

/// 优先使用 GitHub API 返回的 `assets[].digest` 与精确体积；当共享代理出口触发
/// GitHub API `403/429` 限流（或 API 不可达）时，回退至同一锁定 tag 下的官方
/// `<asset>.sha256` 校验文件，仍强制全量 SHA256 与 `--version` 校验。
#[cfg(any(not(windows), test))]
async fn resolve_upgrade_asset(
    client: &reqwest::Client,
    endpoints: &ReleaseEndpoints,
    cached: &CachedRelease,
    asset_name: &str,
) -> AppResult<UpgradeDownloadSpec> {
    if let Some(release) = &cached.api_release {
        if release.tag_name == cached.tag_name {
            let (binary, expected_hex) = binary_asset_and_digest(release, asset_name)?;
            return Ok(UpgradeDownloadSpec {
                url: binary.browser_download_url.clone(),
                expected_size: binary.size,
                expected_hex,
                digest_source: "GitHub release API metadata",
            });
        }
    }

    match fetch_release_by_tag_via_api(client, endpoints, &cached.tag_name).await {
        Ok(release) if release.tag_name == cached.tag_name => {
            let (binary, expected_hex) = binary_asset_and_digest(&release, asset_name)?;
            Ok(UpgradeDownloadSpec {
                url: binary.browser_download_url.clone(),
                expected_size: binary.size,
                expected_hex,
                digest_source: "GitHub release API metadata",
            })
        }
        Ok(release) => Err(AppError::message(format!(
            "GitHub API tag mismatch: expected {}, got {}",
            cached.tag_name, release.tag_name
        ))),
        Err(api_err) => {
            warn!(
                tag = %cached.tag_name,
                status = ?api_err.status,
                error = %api_err.message,
                "GitHub API metadata unavailable during upgrade; falling back to pinned .sha256 checksum file"
            );
            fetch_sha256_sidecar_for_tag(client, endpoints, &cached.tag_name, asset_name)
                .await
                .map_err(|sidecar_err| {
                    AppError::message(format!(
                        "{}; fallback checksum failed: {sidecar_err}",
                        api_err.message
                    ))
                })
        }
    }
}

#[cfg(any(not(windows), test))]
fn binary_asset_and_digest<'a>(
    release: &'a GitHubRelease,
    asset_name: &str,
) -> AppResult<(&'a GitHubAsset, String)> {
    let binary = release
        .assets
        .iter()
        .find(|a| a.name == asset_name)
        .ok_or_else(|| AppError::message("No binary found for current architecture"))?;
    let hex = binary
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .filter(|hex| hex.len() == 64 && hex.bytes().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| {
            AppError::message("Release asset is missing a valid GitHub SHA256 digest")
        })?;
    Ok((binary, hex.to_ascii_lowercase()))
}

/// 将 `v1.2.3` / `1.2.3` 解析为 semver；解析失败返回 `None`。
fn parse_semver_tag(tag: &str) -> Option<semver::Version> {
    let s = tag.strip_prefix('v').unwrap_or(tag);
    semver::Version::parse(s).ok()
}

/// 当前运行版本字符串（如 `v0.12.2`）与 Release `tag_name` 比较。
fn release_is_newer_than_current(current: &str, release_tag: &str) -> bool {
    match (parse_semver_tag(current), parse_semver_tag(release_tag)) {
        (Some(c), Some(r)) => r > c,
        (None, _) => {
            error!(
                current = %current,
                "Current version is not valid semver; cannot compare for updates"
            );
            false
        }
        (_, None) => {
            warn!(
                tag = %release_tag,
                "Release tag is not valid semver; treating as no update"
            );
            false
        }
    }
}

/// 对已通过 SHA256 校验的临时文件 chmod 并执行 `--version` 核对。
#[cfg(not(windows))]
async fn verify_temp_binary_executable(temp_path: &Path, tag_name: &str) -> AppResult<()> {
    set_executable(temp_path).map_err(|e| AppError::context("Failed to chmod temp binary", e))?;

    let output = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(temp_path)
            .arg("--version")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| AppError::message("New binary --version timed out"))?
    .map_err(|e| AppError::context("Failed to run new binary --version", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::message(format!(
            "New binary --version exited with {}: {}",
            output.status,
            stderr.trim()
        )));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    if !stdout_version_matches_release(&stdout, tag_name) {
        return Err(AppError::message(format!(
            "New binary --version output does not match release {}: {}",
            tag_name,
            stdout.trim()
        )));
    }
    Ok(())
}

#[cfg(any(not(windows), test))]
fn stdout_version_matches_release(stdout: &str, tag_name: &str) -> bool {
    let mut fields = stdout.split_whitespace();
    let (Some("harbor" | "harbor-cli"), Some(version), None) =
        (fields.next(), fields.next(), fields.next())
    else {
        return false;
    };
    parse_semver_tag(tag_name.trim())
        .is_some_and(|expected| parse_semver_tag(version) == Some(expected))
}

#[cfg(not(windows))]
struct UpgradeGuard(Arc<AppState>);

#[cfg(not(windows))]
impl Drop for UpgradeGuard {
    fn drop(&mut self) {
        self.0.upgrading.store(false, Ordering::SeqCst);
    }
}

#[cfg(not(windows))]
async fn stage_verified_binary(temp_path: &Path, staged_path: &Path) -> AppResult<()> {
    let _ = fs::remove_file(staged_path);
    fs::copy(temp_path, staged_path)
        .map_err(|e| AppError::context("Failed to stage new binary", e))?;
    set_executable(staged_path)
        .map_err(|e| AppError::context("Failed to set staged binary permissions", e))?;
    fs::File::open(staged_path)
        .and_then(|file| file.sync_all())
        .map_err(|e| AppError::context("Failed to sync staged binary", e))?;
    let _ = tokio::fs::remove_file(temp_path).await;
    Ok(())
}

#[cfg(not(windows))]
fn install_staged_upgrade(paths: &UpgradePaths, expected_version: &str) -> AppResult<()> {
    let dir = lock_upgrade_directory(paths)?;
    if paths.backup.try_exists()? || paths.pending.try_exists()? {
        return Err(AppError::message(
            "A previous upgrade is still pending; restart harbor before upgrading again",
        ));
    }
    // Keep the entry point live. Syncing the marker also persists the backup
    // directory entry before the only rename that changes the executable.
    fs::hard_link(&paths.current_exe, &paths.backup)
        .map_err(|e| AppError::context("Failed to retain current binary", e))?;
    if let Err(err) = write_upgrade_pending(
        &paths.pending,
        &UpgradePending {
            expected_version: expected_version.to_string(),
            state: MARKER_STATE_INSTALLED.to_string(),
            boot_pid: None,
        },
    ) {
        let _ = fs::remove_file(&paths.pending);
        let _ = fs::remove_file(&paths.backup);
        return Err(err);
    }
    if let Err(err) = fs::rename(&paths.staged, &paths.current_exe) {
        let _ = fs::remove_file(&paths.pending);
        let _ = fs::remove_file(&paths.backup);
        return Err(AppError::context("Failed to activate new binary", err));
    }
    // After publication the new entry is live. Never report an ordinary
    // install failure and resume under a different on-disk binary.
    if let Err(err) = dir.sync_all() {
        warn!(%err, "Upgrade published but directory sync failed; retaining recovery marker");
    }
    Ok(())
}

#[cfg(not(windows))]
async fn recover_after_failed_install(
    state: &Arc<AppState>,
    staged_path: &Path,
    was_running: bool,
    install_err: AppError,
) -> AppError {
    let _ = fs::remove_file(staged_path);
    if was_running {
        if let Err(restart_err) = start_sing_internal(state).await {
            return AppError::message(format!(
                "{install_err}. Previous sing-box restart failed: {restart_err}"
            ));
        }
    }
    install_err
}

#[cfg(not(windows))]
async fn run_delayed_upgrade_handoff(
    guard: UpgradeGuard,
    quiescence: UpgradeQuiescence,
    lifecycle_guard: tokio::sync::OwnedMutexGuard<()>,
    paths: UpgradePaths,
) {
    let state = guard.0.clone();
    let _guard = guard;
    let _quiescence = quiescence;
    let _lifecycle_guard = lifecycle_guard;
    sleep(HANDOFF_RESPONSE_FLUSH_DELAY).await;
    state.ai.shutdown().await;

    // 内嵌文件的刷新由新进程启动时的 extract_sing_box 无条件重释放保证,此处无需清理
    let args: Vec<String> = std::env::args().collect();
    let result = state.lifecycle.with_upgrade_handoff(|| {
        exec_replace(std::process::Command::new(&paths.current_exe).args(&args[1..]))
    });
    let Some(err) = result else {
        // Shutdown won after installation but before exec. Do not replace
        // its process out from under it; restore the on-disk old executable.
        if let Err(err) =
            lock_upgrade_directory(&paths).and_then(|dir| restore_upgrade_backup(&paths, &dir))
        {
            error!(%err, "Failed to restore cancelled upgrade backup");
        }
        info!("Upgrade handoff cancelled by shutdown");
        return;
    };

    error!("Failed to exec new binary: {}", err);
    error!("Attempting to restore from backup...");

    if lock_upgrade_directory(&paths)
        .and_then(|dir| restore_upgrade_backup(&paths, &dir))
        .is_ok()
    {
        error!("Restored from backup, restarting with old version...");
        if state
            .lifecycle
            .with_upgrade_handoff(|| {
                exec_replace(std::process::Command::new(&paths.current_exe).args(&args[1..]))
            })
            .is_none()
        {
            info!("Restored upgrade backup; shutdown cancelled fallback exec");
            return;
        }
    }
    let diag = format!(
        "harbor upgrade failure: exec and backup restore both failed.\nbinary: {:?}\nbackup: {}\n",
        paths.current_exe,
        paths.backup.display()
    );
    let _ = std::fs::write(upgrade_failure_log_path(), &diag);
    error!(
        "Diagnostics written to {}",
        upgrade_failure_log_path().display()
    );
    error!("Failed to restore from backup, manual intervention required");
    std::process::exit(1);
}

#[cfg(not(windows))]
pub async fn upgrade_binary(state: &Arc<AppState>) -> AppResult<String> {
    if state
        .upgrading
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(AppError::message("Upgrade already in progress"));
    }
    let guard = UpgradeGuard(state.clone());

    let endpoints = ReleaseEndpoints::github();
    let (cached_release, _) = probe_and_update_cache(state, &endpoints, true)
        .await
        .map_err(|err| AppError::message(err.message))?;
    let current = current_version();
    if !release_is_newer_than_current(&current, &cached_release.tag_name) {
        return Ok("Already up to date".to_string());
    }

    let asset_name =
        current_arch_asset_name().ok_or_else(|| AppError::message("Unsupported architecture"))?;
    let download_spec = resolve_upgrade_asset(
        &state.version_api_client,
        &endpoints,
        &cached_release,
        asset_name,
    )
    .await?;

    let temp_path_buf = get_temp_binary_path();
    let temp_path = Path::new(&temp_path_buf);

    info!(
        from_version = %current,
        to_version = %cached_release.tag_name,
        binary_url = %download_spec.url,
        size_bytes = download_spec.expected_size,
        digest_source = download_spec.digest_source,
        "starting upgrade download"
    );

    download_binary_streaming_retried(
        &state.http_client,
        &download_spec.url,
        download_spec.expected_size,
        &download_spec.expected_hex,
        temp_path,
    )
    .await?;

    if let Err(err) = verify_temp_binary_executable(temp_path, &cached_release.tag_name).await {
        let _ = tokio::fs::remove_file(temp_path).await;
        return Err(err);
    }

    let paths = UpgradePaths::for_exe(&std::env::current_exe()?);
    // The staged name is shared by all CLI profiles. Reserve it before
    // touching a file another verified installer could still publish.
    let staging_owner = fs::File::open(&paths.current_exe)?;
    if let Err(err) = staging_owner.try_lock() {
        let _ = tokio::fs::remove_file(temp_path).await;
        return Err(AppError::context(
            "Could not reserve the upgrade staging path",
            std::io::Error::from(err),
        ));
    }
    if let Err(err) = stage_verified_binary(temp_path, &paths.staged).await {
        let _ = fs::remove_file(&paths.staged);
        let _ = tokio::fs::remove_file(temp_path).await;
        return Err(err);
    }

    // Close admission and drain all OTHER accepted writes before taking the
    // transaction lock. The shared request lease survives into delayed exec,
    // so shutdown still waits for this handoff without making us await ourselves.
    let quiescence = match state.quiesce_for_upgrade().await {
        Ok(quiescence) => quiescence,
        Err(err) => {
            let _ = fs::remove_file(&paths.staged);
            return Err(err);
        }
    };
    let lifecycle_guard = state.config_update.clone().lock_owned().await;
    if state.lifecycle.is_shutting_down() {
        let _ = fs::remove_file(&paths.staged);
        return Err(AppError::message("Upgrade cancelled by shutdown"));
    }
    state.next_sub_refresh();
    let was_running = is_sing_box_running(state).await;

    info!("Stopping sing-box before upgrade...");
    stop_sing_internal(state).await;

    if let Err(install_err) = install_staged_upgrade(&paths, &cached_release.tag_name) {
        return Err(
            recover_after_failed_install(state, &paths.staged, was_running, install_err).await,
        );
    }

    drop(staging_owner);
    info!(
        from_version = %current,
        to_version = %cached_release.tag_name,
        "upgrade binary installed; restarting process"
    );

    let new_version = cached_release.tag_name.clone();
    tokio::spawn(run_delayed_upgrade_handoff(
        guard,
        quiescence,
        lifecycle_guard,
        paths,
    ));

    Ok(new_version)
}

#[cfg(not(windows))]
fn set_executable(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(not(windows))]
fn exec_replace(command: &mut std::process::Command) -> std::io::Error {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.exec()
    }
    #[cfg(not(unix))]
    {
        match command.spawn() {
            Ok(_) => std::io::Error::other("spawned replacement process"),
            Err(err) => err,
        }
    }
}

#[cfg(not(windows))]
fn upgrade_failure_log_path() -> std::path::PathBuf {
    #[cfg(unix)]
    {
        std::path::PathBuf::from("/tmp/harbor-upgrade-failure.log")
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir().join("harbor-upgrade-failure.log")
    }
}

fn current_version() -> String {
    format!("v{}", VERSION)
}

fn current_arch_asset_name() -> Option<&'static str> {
    if cfg!(windows) {
        return None;
    }

    if cfg!(target_arch = "x86_64") {
        Some("harbor-linux-amd64")
    } else if cfg!(target_arch = "aarch64") {
        Some("harbor-linux-arm64")
    } else {
        None
    }
}

fn version_info_without_release(
    current: String,
    check_status: VersionCheckStatus,
    check_error: Option<String>,
    upgrade_supported: bool,
) -> VersionInfo {
    VersionInfo {
        current,
        latest: None,
        has_update: false,
        download_url: None,
        upgrade_supported,
        check_status: Some(check_status),
        check_error,
        checked_at_unix: None,
        stale: None,
    }
}

#[cfg(test)]
mod tests;
