use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use futures::StreamExt;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;
use tracing::{info, warn};

use crate::error::{AppError, AppResult};
use crate::models::{AiPluginInstallStage, AiPluginState, AiPluginStatus};
#[cfg(target_os = "linux")]
use crate::services::openwrt::OpenWrtPackages;
use crate::VERSION;

pub const MIN_FREE_DISK_BYTES: u64 = 200 * 1024 * 1024;
const MAX_COMPRESSED_PLUGIN_BYTES: u64 = 160 * 1024 * 1024;
const MAX_DECOMPRESSED_PLUGIN_BYTES: u64 = 256 * 1024 * 1024;
const MAX_SHA256_SIDECAR_BYTES: usize = 4 * 1024;
const DEFAULT_RELEASE_DOWNLOAD_BASE: &str = "https://github.com/YUxiangLuo/miao/releases/download";

#[derive(Clone, Debug, Default)]
pub struct InstallProgress {
    pub active: bool,
    pub stage: AiPluginInstallStage,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub error_code: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
struct CachedBinaryProbe {
    len: u64,
    modified: Option<SystemTime>,
    version: Result<String, ProbeError>,
}

pub struct AiPluginManager {
    #[cfg(target_os = "linux")]
    openwrt: Option<OpenWrtPackages>,
    install_lock: tokio::sync::Mutex<()>,
    progress_tx: watch::Sender<InstallProgress>,
    probe_cache: Mutex<Option<CachedBinaryProbe>>,
    release_base_override: Mutex<Option<String>>,
    #[cfg(test)]
    free_disk_override: Mutex<Option<u64>>,
}

impl Default for AiPluginManager {
    fn default() -> Self {
        let (progress_tx, _) = watch::channel(InstallProgress::default());
        Self {
            #[cfg(target_os = "linux")]
            openwrt: OpenWrtPackages::detect(),
            install_lock: tokio::sync::Mutex::new(()),
            progress_tx,
            probe_cache: Mutex::new(None),
            release_base_override: Mutex::new(None),
            #[cfg(test)]
            free_disk_override: Mutex::new(None),
        }
    }
}

pub fn plugin_binary_file_name() -> &'static str {
    if cfg!(windows) {
        "harbor-ai.exe"
    } else {
        "harbor-ai"
    }
}

pub fn plugin_binary_path(plugin_dir: &Path) -> PathBuf {
    plugin_dir.join(plugin_binary_file_name())
}

pub fn detect_linux_libc_from_loaders(
    arch: &str,
    path_exists: impl Fn(&str) -> bool,
) -> &'static str {
    let glibc_loaders: &[&str] = match arch {
        "x86_64" => &[
            "/lib64/ld-linux-x86-64.so.2",
            "/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2",
            "/usr/lib64/ld-linux-x86-64.so.2",
        ],
        "aarch64" => &[
            "/lib/ld-linux-aarch64.so.1",
            "/lib/aarch64-linux-gnu/ld-linux-aarch64.so.1",
            "/usr/lib/ld-linux-aarch64.so.1",
        ],
        _ => &[],
    };
    if glibc_loaders.iter().any(|loader| path_exists(loader)) {
        "glibc"
    } else {
        "musl"
    }
}

pub fn detect_plugin_asset_name_for(
    os: &str,
    arch: &str,
    path_exists: impl Fn(&str) -> bool,
) -> Option<&'static str> {
    match (os, arch) {
        ("windows", "x86_64") => Some("harbor-ai-windows-amd64.exe.zst"),
        ("linux", "x86_64") => match detect_linux_libc_from_loaders(arch, path_exists) {
            "glibc" => Some("harbor-ai-linux-amd64-glibc.zst"),
            _ => Some("harbor-ai-linux-amd64-musl.zst"),
        },
        ("linux", "aarch64") => match detect_linux_libc_from_loaders(arch, path_exists) {
            "glibc" => Some("harbor-ai-linux-arm64-glibc.zst"),
            _ => Some("harbor-ai-linux-arm64-musl.zst"),
        },
        _ => None,
    }
}

pub fn detect_plugin_asset_name() -> Option<&'static str> {
    detect_plugin_asset_name_for(std::env::consts::OS, std::env::consts::ARCH, |p| {
        Path::new(p).exists()
    })
}

pub fn available_disk_bytes(target_dir: &Path) -> AppResult<u64> {
    let existing = target_dir
        .ancestors()
        .find(|p| !p.as_os_str().is_empty() && p.exists())
        .unwrap_or_else(|| Path::new("."));

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

        let wide: Vec<u16> = existing
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut free_available: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free_available,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(AppError::context(
                "Failed to query Windows disk free space",
                std::io::Error::last_os_error(),
            ));
        }
        Ok(free_available)
    }

    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let c_path = CString::new(existing.as_os_str().as_bytes())
            .map_err(|_| AppError::message("Plugin directory path contains interior NUL byte"))?;
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
        if rc != 0 {
            return Err(AppError::context(
                "Failed to query Unix filesystem free space",
                std::io::Error::last_os_error(),
            ));
        }
        let block_size = if stat.f_frsize > 0 {
            stat.f_frsize as u64
        } else {
            stat.f_bsize as u64
        };
        #[allow(clippy::unnecessary_cast)]
        let avail_blocks = stat.f_bavail as u64;
        Ok(avail_blocks.saturating_mul(block_size))
    }
}

fn parse_sha256_sidecar(body: &str, asset_name: &str) -> AppResult<String> {
    let mut lines = body.lines().map(str::trim).filter(|line| !line.is_empty());
    let Some(line) = lines.next() else {
        return Err(AppError::message("校验文件为空"));
    };
    if lines.next().is_some() {
        return Err(AppError::message("校验文件格式错误（包含多行）"));
    }
    let mut parts = line.split_whitespace();
    let Some(hex_digest) = parts.next() else {
        return Err(AppError::message("校验文件缺少哈希值"));
    };
    let Some(raw_name) = parts.next() else {
        return Err(AppError::message("校验文件缺少文件名"));
    };
    if parts.next().is_some() {
        return Err(AppError::message("校验文件包含多余字段"));
    }
    let without_star = raw_name.strip_prefix('*').unwrap_or(raw_name);
    let normalized_name = without_star.strip_prefix("./").unwrap_or(without_star);
    if normalized_name != asset_name {
        return Err(AppError::message(format!(
            "校验文件名不匹配：期望 {asset_name}，实际 {raw_name}"
        )));
    }
    if hex_digest.len() != 64 || !hex_digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::message("SHA-256 摘要格式无效"));
    }
    Ok(hex_digest.to_ascii_lowercase())
}

fn parse_harbor_ai_version_stdout(stdout: &str) -> Result<String, String> {
    let first_line = stdout.lines().next().unwrap_or("").trim();
    if first_line.is_empty() {
        return Err("harbor-ai --version 未输出任何版本信息".to_string());
    }
    let lower = first_line.to_ascii_lowercase();
    if !lower.contains("harbor-ai") {
        return Err(format!("非法的伴生二进制输出: {first_line}"));
    }
    let token = first_line
        .split_whitespace()
        .last()
        .unwrap_or(first_line)
        .trim_start_matches('v')
        .to_string();
    if token.is_empty() {
        return Err(format!("无法解析伴生引擎版本号: {first_line}"));
    }
    Ok(token)
}

#[derive(Clone, Debug)]
enum ProbeError {
    MissingLibstdcpp,
    Other(String),
}

impl ProbeError {
    fn message(self) -> String {
        match self {
            Self::MissingLibstdcpp => "AI 引擎缺少 C++ 运行库 libstdc++.so.6，请安装后重试（OpenWrt：libstdcpp6，Alpine：libstdc++）".to_string(),
            Self::Other(message) => message,
        }
    }
}

async fn probe_binary_version(binary_path: &Path) -> Result<String, ProbeError> {
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new(binary_path)
            .kill_on_drop(true)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .output(),
    )
    .await
    .map_err(|_| ProbeError::Other("执行 harbor-ai --version 超时".to_string()))?
    .map_err(|err| ProbeError::Other(format!("无法执行伴生二进制: {err}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        // musl can emit hundreds of relocation errors after the original failure.
        if stderr.lines().any(|line| {
            line.starts_with(
                "Error loading shared library libstdc++.so.6: No such file or directory",
            )
        }) {
            return Err(ProbeError::MissingLibstdcpp);
        }
        let detail: String = stderr.trim().chars().take(240).collect();
        return Err(ProbeError::Other(format!(
            "harbor-ai --version 退出码异常 ({}): {detail}",
            output.status
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_harbor_ai_version_stdout(&stdout).map_err(ProbeError::Other)
}

fn decompress_zstd_to_file(compressed_path: &Path, staged_path: &Path) -> AppResult<u64> {
    let input = std::fs::File::open(compressed_path)
        .map_err(|e| AppError::context("Failed to open downloaded .zst archive", e))?;
    let mut decoder = ruzstd::decoding::StreamingDecoder::new(input)
        .map_err(|e| AppError::message(format!("Zstd 解压初始化失败: {e}")))?;
    let mut output = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(staged_path)
        .map_err(|e| AppError::context("Failed to create staged plugin binary", e))?;

    let mut total: u64 = 0;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = decoder
            .read(&mut buf)
            .map_err(|e| AppError::message(format!("Zstd 流式解压失败: {e}")))?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read as u64);
        if total > MAX_DECOMPRESSED_PLUGIN_BYTES {
            return Err(AppError::message("解压后的二进制体积超出安全上限"));
        }
        std::io::Write::write_all(&mut output, &buf[..read])
            .map_err(|e| AppError::context("Failed to write decompressed plugin bytes", e))?;
    }
    output
        .sync_all()
        .map_err(|e| AppError::context("Failed to sync staged plugin binary", e))?;
    Ok(total)
}

impl AiPluginManager {
    async fn probe_staged_version(&self, binary_path: &Path) -> Result<String, String> {
        let result = probe_binary_version(binary_path).await;
        // Only an explicit online install may change system packages.
        #[cfg(target_os = "linux")]
        if let (Err(ProbeError::MissingLibstdcpp), Some(packages)) = (&result, &self.openwrt) {
            packages.ensure(&["libstdcpp6"]).await.map_err(|err| {
                format!("AI 引擎缺少 libstdc++.so.6，{err}。请检查 OpenWrt 软件源并手动安装 libstdcpp6 后重试")
            })?;
            return probe_binary_version(binary_path)
                .await
                .map_err(ProbeError::message);
        }
        result.map_err(ProbeError::message)
    }

    #[cfg(test)]
    pub fn set_test_overrides(&self, release_base: Option<String>, free_disk_bytes: Option<u64>) {
        *self.release_base_override.lock().unwrap() = release_base;
        *self.free_disk_override.lock().unwrap() = free_disk_bytes;
    }

    pub fn invalidate_probe_cache(&self) {
        *self.probe_cache.lock().unwrap() = None;
    }

    fn effective_free_disk_bytes(&self, plugin_dir: &Path) -> Option<u64> {
        #[cfg(test)]
        if let Some(bytes) = *self.free_disk_override.lock().unwrap() {
            return Some(bytes);
        }
        available_disk_bytes(plugin_dir).ok()
    }

    fn release_base_url(&self) -> String {
        self.release_base_override
            .lock()
            .unwrap()
            .clone()
            .or_else(|| std::env::var("HARBOR_AI_RELEASE_BASE_URL").ok())
            .unwrap_or_else(|| DEFAULT_RELEASE_DOWNLOAD_BASE.to_string())
    }

    pub async fn status(&self, plugin_dir: &Path) -> AiPluginStatus {
        let asset_name = detect_plugin_asset_name().map(str::to_string);
        let binary = plugin_binary_path(plugin_dir);
        let binary_path = binary.to_string_lossy().into_owned();
        let expected_version = VERSION.to_string();
        let free_disk_bytes = self.effective_free_disk_bytes(plugin_dir);
        let disk_space_ok = free_disk_bytes.is_none_or(|free| free >= MIN_FREE_DISK_BYTES);
        let progress = self.progress_tx.borrow().clone();

        if progress.active {
            return AiPluginStatus {
                state: AiPluginState::Installing,
                asset_name,
                binary_path,
                expected_version,
                installed_version: None,
                binary_size_bytes: None,
                free_disk_bytes,
                min_free_disk_bytes: MIN_FREE_DISK_BYTES,
                disk_space_ok,
                install_stage: progress.stage,
                downloaded_bytes: progress.downloaded_bytes,
                total_bytes: progress.total_bytes,
                error_code: None,
                error: None,
            };
        }

        if let Ok(meta) = tokio::fs::metadata(&binary).await {
            if meta.is_file() {
                let len = meta.len();
                let modified = meta.modified().ok();
                let cached = self
                    .probe_cache
                    .lock()
                    .unwrap()
                    .as_ref()
                    .filter(|c| c.len == len && c.modified == modified)
                    .map(|c| c.version.clone());

                let probe_result = match cached {
                    Some(res) => res,
                    None => {
                        let res = probe_binary_version(&binary).await;
                        // Installing the missing library does not change the binary's mtime.
                        if !matches!(res, Err(ProbeError::MissingLibstdcpp)) {
                            *self.probe_cache.lock().unwrap() = Some(CachedBinaryProbe {
                                len,
                                modified,
                                version: res.clone(),
                            });
                        }
                        res
                    }
                };

                return match probe_result {
                    Ok(ver) => {
                        let state = if ver == expected_version {
                            AiPluginState::Installed
                        } else {
                            AiPluginState::Outdated
                        };
                        AiPluginStatus {
                            state,
                            asset_name,
                            binary_path,
                            expected_version,
                            installed_version: Some(ver),
                            binary_size_bytes: Some(len),
                            free_disk_bytes,
                            min_free_disk_bytes: MIN_FREE_DISK_BYTES,
                            disk_space_ok,
                            install_stage: AiPluginInstallStage::Ready,
                            downloaded_bytes: 0,
                            total_bytes: None,
                            error_code: None,
                            error: None,
                        }
                    }
                    Err(err) => AiPluginStatus {
                        state: AiPluginState::Error,
                        asset_name,
                        binary_path,
                        expected_version,
                        installed_version: None,
                        binary_size_bytes: Some(len),
                        free_disk_bytes,
                        min_free_disk_bytes: MIN_FREE_DISK_BYTES,
                        disk_space_ok,
                        install_stage: AiPluginInstallStage::Failed,
                        downloaded_bytes: 0,
                        total_bytes: None,
                        error_code: Some("verify_failed".to_string()),
                        error: Some(err.message()),
                    },
                };
            }
        }

        if asset_name.is_none() {
            return AiPluginStatus {
                state: AiPluginState::UnsupportedPlatform,
                asset_name: None,
                binary_path,
                expected_version,
                installed_version: None,
                binary_size_bytes: None,
                free_disk_bytes,
                min_free_disk_bytes: MIN_FREE_DISK_BYTES,
                disk_space_ok,
                install_stage: AiPluginInstallStage::Idle,
                downloaded_bytes: 0,
                total_bytes: None,
                error_code: Some("unsupported_platform".to_string()),
                error: Some("当前系统架构暂未提供预编译 AI 引擎插件".to_string()),
            };
        }

        if progress.stage == AiPluginInstallStage::Failed {
            return AiPluginStatus {
                state: AiPluginState::Error,
                asset_name,
                binary_path,
                expected_version,
                installed_version: None,
                binary_size_bytes: None,
                free_disk_bytes,
                min_free_disk_bytes: MIN_FREE_DISK_BYTES,
                disk_space_ok,
                install_stage: AiPluginInstallStage::Failed,
                downloaded_bytes: progress.downloaded_bytes,
                total_bytes: progress.total_bytes,
                error_code: progress.error_code,
                error: progress.error,
            };
        }

        AiPluginStatus {
            state: AiPluginState::NotInstalled,
            asset_name,
            binary_path,
            expected_version,
            installed_version: None,
            binary_size_bytes: None,
            free_disk_bytes,
            min_free_disk_bytes: MIN_FREE_DISK_BYTES,
            disk_space_ok,
            install_stage: AiPluginInstallStage::Idle,
            downloaded_bytes: 0,
            total_bytes: None,
            error_code: if disk_space_ok {
                None
            } else {
                Some("insufficient_disk_space".to_string())
            },
            error: if disk_space_ok {
                None
            } else {
                Some("目标分区剩余空间不足 200 MB，已拦截在线下载以保护闪存".to_string())
            },
        }
    }

    /// Offline installations must also speak the current tool and session protocol.
    pub async fn ensure_executable_binary(&self, plugin_dir: &Path) -> Result<PathBuf, String> {
        let status = self.status(plugin_dir).await;
        match status.state {
            AiPluginState::Installed => Ok(plugin_binary_path(plugin_dir)),
            AiPluginState::Outdated => Err(format!("请更新 AI 引擎至 v{VERSION} 后再使用")),
            AiPluginState::Installing => Err("AI 引擎正在下载安装中，请稍候".to_string()),
            AiPluginState::Error => Err(status
                .error
                .unwrap_or_else(|| "AI 引擎二进制不可用，请重新安装".to_string())),
            AiPluginState::UnsupportedPlatform => {
                Err("当前平台暂不支持内置 AI 伴生引擎".to_string())
            }
            AiPluginState::NotInstalled => {
                Err("尚未安装 harbor-ai 伴生引擎，请先点击下载启用或手动放置二进制".to_string())
            }
        }
    }

    pub async fn install(
        &self,
        client: &reqwest::Client,
        plugin_dir: &Path,
    ) -> Result<AiPluginStatus, (String, String)> {
        let _guard = self.install_lock.lock().await;
        let Some(asset_name) = detect_plugin_asset_name() else {
            return Err((
                "unsupported_platform".to_string(),
                "当前系统架构暂未提供预编译 AI 引擎插件".to_string(),
            ));
        };

        self.progress_tx.send_replace(InstallProgress {
            active: true,
            stage: AiPluginInstallStage::CheckingSpace,
            downloaded_bytes: 0,
            total_bytes: None,
            error_code: None,
            error: None,
        });

        if let Some(free) = self.effective_free_disk_bytes(plugin_dir) {
            if free < MIN_FREE_DISK_BYTES {
                let msg = format!(
                    "目标分区剩余可用空间仅 {:.1} MB，小于安全阈值 200 MB，已拒绝下载",
                    free as f64 / (1024.0 * 1024.0)
                );
                self.record_failure("insufficient_disk_space", &msg);
                return Err(("insufficient_disk_space".to_string(), msg));
            }
        }

        if let Err(err) = tokio::fs::create_dir_all(plugin_dir).await {
            let msg = format!("无法创建插件目录 {}: {err}", plugin_dir.display());
            self.record_failure("io_error", &msg);
            return Err(("io_error".to_string(), msg));
        }

        let tag = format!("v{VERSION}");
        let base = self.release_base_url();
        let base_trimmed = base.trim_end_matches('/');
        let archive_url = format!("{base_trimmed}/{tag}/{asset_name}");
        let sha256_url = format!("{archive_url}.sha256");

        self.progress_tx.send_replace(InstallProgress {
            active: true,
            stage: AiPluginInstallStage::ResolvingRelease,
            downloaded_bytes: 0,
            total_bytes: None,
            error_code: None,
            error: None,
        });

        let expected_sha256 = match self
            .fetch_sidecar_sha256(client, &sha256_url, asset_name)
            .await
        {
            Ok(hex) => hex,
            Err((code, msg)) => {
                self.record_failure(&code, &msg);
                return Err((code, msg));
            }
        };

        let pid = std::process::id();
        let compressed_tmp = plugin_dir.join(format!(".{asset_name}.part.{pid}"));
        let staged_tmp = plugin_dir.join(format!(".staged.{pid}.{}", plugin_binary_file_name()));

        let install_res = self
            .download_decompress_and_activate(
                client,
                &archive_url,
                &expected_sha256,
                &compressed_tmp,
                &staged_tmp,
                &plugin_binary_path(plugin_dir),
            )
            .await;

        let _ = tokio::fs::remove_file(&compressed_tmp).await;
        let _ = tokio::fs::remove_file(&staged_tmp).await;

        match install_res {
            Ok(()) => {
                self.invalidate_probe_cache();
                self.progress_tx.send_replace(InstallProgress {
                    active: false,
                    stage: AiPluginInstallStage::Ready,
                    downloaded_bytes: 0,
                    total_bytes: None,
                    error_code: None,
                    error: None,
                });
                Ok(self.status(plugin_dir).await)
            }
            Err((code, msg)) => {
                self.record_failure(&code, &msg);
                Err((code, msg))
            }
        }
    }

    pub async fn uninstall(&self, plugin_dir: &Path) -> AppResult<AiPluginStatus> {
        let _guard = self.install_lock.lock().await;
        let binary = plugin_binary_path(plugin_dir);
        match tokio::fs::remove_file(&binary).await {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(AppError::context("卸载 harbor-ai 插件二进制失败", err));
            }
        }
        self.invalidate_probe_cache();
        self.progress_tx.send_replace(InstallProgress::default());
        Ok(self.status(plugin_dir).await)
    }

    fn record_failure(&self, code: &str, message: &str) {
        warn!(
            code = code,
            error = message,
            "AI companion plugin installation failed"
        );
        let prev = self.progress_tx.borrow().clone();
        self.progress_tx.send_replace(InstallProgress {
            active: false,
            stage: AiPluginInstallStage::Failed,
            downloaded_bytes: prev.downloaded_bytes,
            total_bytes: prev.total_bytes,
            error_code: Some(code.to_string()),
            error: Some(message.to_string()),
        });
    }

    async fn fetch_sidecar_sha256(
        &self,
        client: &reqwest::Client,
        sha256_url: &str,
        asset_name: &str,
    ) -> Result<String, (String, String)> {
        let resp = client
            .get(sha256_url)
            .header("User-Agent", "harbor")
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|err| {
                (
                    "network_error".to_string(),
                    format!("获取 Release 校验文件失败: {err}"),
                )
            })?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Err((
                "release_not_found".to_string(),
                format!("当前版本 v{VERSION} 尚未发布预编译插件包 ({asset_name})，也可将本地构建的二进制放入插件目录"),
            ));
        }
        if !resp.status().is_success() {
            return Err((
                "network_error".to_string(),
                format!("获取校验文件返回 HTTP {}", resp.status().as_u16()),
            ));
        }
        let bytes = resp.bytes().await.map_err(|err| {
            (
                "network_error".to_string(),
                format!("读取校验文件失败: {err}"),
            )
        })?;
        if bytes.len() > MAX_SHA256_SIDECAR_BYTES {
            return Err((
                "checksum_mismatch".to_string(),
                "校验文件体积异常".to_string(),
            ));
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| {
            (
                "checksum_mismatch".to_string(),
                "校验文件不是有效的 UTF-8 文本".to_string(),
            )
        })?;
        parse_sha256_sidecar(text, asset_name)
            .map_err(|err| ("checksum_mismatch".to_string(), err.to_string()))
    }

    async fn download_decompress_and_activate(
        &self,
        client: &reqwest::Client,
        archive_url: &str,
        expected_sha256: &str,
        compressed_tmp: &Path,
        staged_tmp: &Path,
        final_binary: &Path,
    ) -> Result<(), (String, String)> {
        let resp = client
            .get(archive_url)
            .header("User-Agent", "harbor")
            .timeout(Duration::from_secs(300))
            .send()
            .await
            .map_err(|err| {
                (
                    "network_error".to_string(),
                    format!("下载插件压缩包失败: {err}"),
                )
            })?;
        if !resp.status().is_success() {
            return Err((
                "network_error".to_string(),
                format!("下载插件压缩包返回 HTTP {}", resp.status().as_u16()),
            ));
        }

        let total_bytes = resp.content_length();
        if total_bytes.is_some_and(|len| len > MAX_COMPRESSED_PLUGIN_BYTES) {
            return Err((
                "size_exceeded".to_string(),
                "远端插件包体积超出安全上限".to_string(),
            ));
        }

        self.progress_tx.send_replace(InstallProgress {
            active: true,
            stage: AiPluginInstallStage::Downloading,
            downloaded_bytes: 0,
            total_bytes,
            error_code: None,
            error: None,
        });

        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(compressed_tmp)
            .await
            .map_err(|err| {
                (
                    "io_error".to_string(),
                    format!("创建临时下载文件失败: {err}"),
                )
            })?;

        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res
                .map_err(|err| ("network_error".to_string(), format!("下载流中断: {err}")))?;
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            if downloaded > MAX_COMPRESSED_PLUGIN_BYTES {
                return Err((
                    "size_exceeded".to_string(),
                    "下载体积超出安全上限".to_string(),
                ));
            }
            hasher.update(&chunk);
            file.write_all(&chunk)
                .await
                .map_err(|err| ("io_error".to_string(), format!("写入下载文件失败: {err}")))?;
            self.progress_tx.send_replace(InstallProgress {
                active: true,
                stage: AiPluginInstallStage::Downloading,
                downloaded_bytes: downloaded,
                total_bytes,
                error_code: None,
                error: None,
            });
        }
        file.shutdown().await.map_err(|err| {
            (
                "io_error".to_string(),
                format!("刷新临时下载文件失败: {err}"),
            )
        })?;
        drop(file);

        let actual_sha256 = hex::encode(hasher.finalize());
        if actual_sha256 != expected_sha256 {
            return Err((
                "checksum_mismatch".to_string(),
                format!("SHA-256 校验失败：期望 {expected_sha256}，实际 {actual_sha256}"),
            ));
        }

        self.progress_tx.send_replace(InstallProgress {
            active: true,
            stage: AiPluginInstallStage::Decompressing,
            downloaded_bytes: downloaded,
            total_bytes,
            error_code: None,
            error: None,
        });

        let compressed_owned = compressed_tmp.to_path_buf();
        let staged_owned = staged_tmp.to_path_buf();
        let decompressed_bytes = tokio::task::spawn_blocking(move || {
            decompress_zstd_to_file(&compressed_owned, &staged_owned)
        })
        .await
        .map_err(|err| {
            (
                "decompress_failed".to_string(),
                format!("解压任务异常: {err}"),
            )
        })?
        .map_err(|err| ("decompress_failed".to_string(), err.to_string()))?;

        crate::services::singbox::set_executable(staged_tmp)
            .map_err(|err| ("io_error".to_string(), format!("设置可执行权限失败: {err}")))?;

        self.progress_tx.send_replace(InstallProgress {
            active: true,
            stage: AiPluginInstallStage::Verifying,
            downloaded_bytes: downloaded,
            total_bytes,
            error_code: None,
            error: None,
        });

        let probed_ver = self
            .probe_staged_version(staged_tmp)
            .await
            .map_err(|err| ("verify_failed".to_string(), err))?;

        if probed_ver != VERSION {
            return Err((
                "verify_failed".to_string(),
                format!("AI 引擎版本不符，预期 v{VERSION}，实际 v{probed_ver}"),
            ));
        }
        tokio::fs::rename(staged_tmp, final_binary)
            .await
            .map_err(|err| ("io_error".to_string(), format!("激活插件二进制失败: {err}")))?;

        info!(
            version = %probed_ver,
            compressed_bytes = downloaded,
            decompressed_bytes = decompressed_bytes,
            path = %final_binary.display(),
            "Installed harbor-ai companion binary"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_libc_detection_prefers_glibc_when_present_and_falls_back_to_musl() {
        assert_eq!(
            detect_linux_libc_from_loaders("x86_64", |p| p == "/lib64/ld-linux-x86-64.so.2"),
            "glibc"
        );
        assert_eq!(
            detect_linux_libc_from_loaders("x86_64", |p| {
                p == "/lib64/ld-linux-x86-64.so.2" || p == "/lib/ld-musl-x86_64.so.1"
            }),
            "glibc"
        );
        assert_eq!(
            detect_linux_libc_from_loaders("x86_64", |p| p == "/lib/ld-musl-x86_64.so.1"),
            "musl"
        );
        assert_eq!(
            detect_linux_libc_from_loaders("aarch64", |p| p == "/lib/ld-linux-aarch64.so.1"),
            "glibc"
        );
        assert_eq!(detect_linux_libc_from_loaders("aarch64", |_| false), "musl");
    }

    #[test]
    fn maps_platform_targets_to_canonical_zstd_asset_names() {
        assert_eq!(
            detect_plugin_asset_name_for("windows", "x86_64", |_| false),
            Some("harbor-ai-windows-amd64.exe.zst")
        );
        assert_eq!(
            detect_plugin_asset_name_for("linux", "x86_64", |p| {
                p == "/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2"
            }),
            Some("harbor-ai-linux-amd64-glibc.zst")
        );
        assert_eq!(
            detect_plugin_asset_name_for("linux", "x86_64", |_| false),
            Some("harbor-ai-linux-amd64-musl.zst")
        );
        assert_eq!(
            detect_plugin_asset_name_for("linux", "aarch64", |p| {
                p == "/lib/ld-linux-aarch64.so.1"
            }),
            Some("harbor-ai-linux-arm64-glibc.zst")
        );
        assert_eq!(
            detect_plugin_asset_name_for("linux", "aarch64", |_| false),
            Some("harbor-ai-linux-arm64-musl.zst")
        );
        assert_eq!(
            detect_plugin_asset_name_for("macos", "aarch64", |_| false),
            None
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn missing_cpp_runtime_is_actionable_and_rechecked_after_manual_install() {
        let dir = tempfile::tempdir().unwrap();
        let binary = plugin_binary_path(dir.path());
        let script = format!(
            r#"#!/bin/sh
if [ ! -f "$0.runtime" ]; then
    echo 'Error loading shared library libstdc++.so.6: No such file or directory (needed by harbor-ai)' >&2
    echo 'Error relocating harbor-ai: __cxa_thread_atexit: symbol not found' >&2
    exit 127
fi
echo 'harbor-ai v{VERSION}'
"#
        );
        std::fs::write(&binary, script).unwrap();
        crate::services::singbox::set_executable(&binary).unwrap();
        let mgr = AiPluginManager::default();
        let status = mgr.status(dir.path()).await;
        assert_eq!(status.state, AiPluginState::Error);
        let msg = status.error.unwrap();
        assert!(msg.contains("libstdc++.so.6") && msg.contains("libstdcpp6"));
        assert!(!msg.contains("Error relocating"));
        std::fs::write(binary.with_extension("runtime"), b"").unwrap();
        assert_eq!(mgr.status(dir.path()).await.state, AiPluginState::Installed);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn unrelated_loader_errors_are_bounded_and_do_not_trigger_package_install() {
        let dir = tempfile::tempdir().unwrap();
        let binary = plugin_binary_path(dir.path());
        let detail =
            "Error relocating harbor-ai: __cxa_thread_atexit: symbol not found\n".repeat(100);
        std::fs::write(
            &binary,
            format!("#!/bin/sh\necho '{detail}' >&2\nexit 127\n"),
        )
        .unwrap();
        crate::services::singbox::set_executable(&binary).unwrap();
        let msg = AiPluginManager::default()
            .probe_staged_version(&binary)
            .await
            .unwrap_err();
        assert!(msg.contains("__cxa_thread_atexit"));
        assert!(msg.chars().count() < 320);
    }

    #[cfg(target_os = "linux")]
    async fn serve_test_archive(binary: &[u8]) -> (String, tokio::task::JoinHandle<()>) {
        use axum::{routing::get, Router};
        use ruzstd::encoding::{compress_to_vec, CompressionLevel};

        let archive = compress_to_vec(binary, CompressionLevel::Uncompressed);
        let asset = detect_plugin_asset_name().unwrap();
        let path = format!("/v{VERSION}/{asset}");
        let checksum = format!("{}  {asset}\n", hex::encode(Sha256::digest(&archive)));
        let app = Router::new()
            .route(&path, get(move || async move { archive }))
            .route(
                &format!("{path}.sha256"),
                get(move || async move { checksum }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, server)
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn openwrt_installs_missing_runtime_and_recovers_from_package_errors() {
        let script = format!(
            r#"#!/bin/sh
if [ ! -f "${{0%/*}}/../runtime" ]; then
    echo 'Error loading shared library libstdc++.so.6: No such file or directory' >&2
    exit 127
fi
echo 'harbor-ai v{VERSION}'
"#
        );
        let (base, server) = serve_test_archive(script.as_bytes()).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for (name, query, action) in [
            ("opkg", "status libstdcpp6", "install libstdcpp6"),
            ("apk", "info -e libstdcpp6", "add libstdcpp6"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("ai");
            std::fs::create_dir(&dir).unwrap();
            let binary = plugin_binary_path(&dir);
            let original = "#!/bin/sh\necho 'harbor-ai v0.0.1'\n";
            std::fs::write(&binary, original).unwrap();
            crate::services::singbox::set_executable(&binary).unwrap();
            let pm = root.path().join(name);
            std::fs::write(
                &pm,
                r#"#!/bin/sh
cd "${0%/*}" || exit 1
echo "$*" >> calls
case "$1" in
    status|info) exit 1 ;;
    update) exit 0 ;;
    install|add)
        if [ -f retry ]; then
            touch runtime
        elif [ "$1" = install ]; then
            trap '' TERM
            sleep 30 &
            echo "$$ $!" > pids
            wait
        else
            exit 3
        fi ;;
    *) exit 4 ;;
esac
"#,
            )
            .unwrap();
            crate::services::singbox::set_executable(&pm).unwrap();
            let mgr = AiPluginManager {
                openwrt: Some(OpenWrtPackages {
                    search_dirs: vec![root.path().to_path_buf()],
                    command_timeout: Duration::from_millis(500),
                }),
                ..Default::default()
            };
            mgr.set_test_overrides(Some(base.clone()), Some(MIN_FREE_DISK_BYTES * 2));
            let (code, msg) =
                tokio::time::timeout(Duration::from_secs(6), mgr.install(&client, &dir))
                    .await
                    .unwrap()
                    .unwrap_err();
            assert_eq!(code, "verify_failed");
            assert!(msg.contains(action), "{msg}");
            if name == "opkg" {
                assert!(msg.contains("超时"));
                let pids = std::fs::read_to_string(root.path().join("pids")).unwrap();
                let (parent, helper) = pids.trim().split_once(' ').unwrap();
                assert!(!Path::new(&format!("/proc/{parent}")).exists());
                // The helper may exit a little after its parent, and container
                // PID 1 may not have reaped it yet.
                tokio::time::timeout(Duration::from_secs(1), async {
                    while let Ok(stat) = std::fs::read_to_string(format!("/proc/{helper}/stat")) {
                        if stat.contains(") Z ") {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("package helper still running");
            } else {
                assert!(msg.contains("执行失败"));
            }
            assert!(!mgr.progress_tx.borrow().active);
            assert_eq!(std::fs::read_to_string(&binary).unwrap(), original);
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
            assert!(mgr.install_lock.try_lock().is_ok());

            std::fs::write(root.path().join("retry"), b"").unwrap();
            let status = mgr.install(&client, &dir).await.unwrap();
            assert_eq!(status.state, AiPluginState::Installed);
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
            assert_eq!(
                std::fs::read_to_string(root.path().join("calls")).unwrap(),
                format!("{query}\nupdate\n{action}\n").repeat(2)
            );
        }
        server.abort();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn rejects_wrong_version_before_replacement_and_on_offline_launch() {
        let old = b"#!/bin/sh\necho 'harbor-ai v0.0.1'\n";
        let (base, server) = serve_test_archive(old).await;
        let dir = tempfile::tempdir().unwrap();
        let binary = plugin_binary_path(dir.path());
        let original = format!("#!/bin/sh\necho 'harbor-ai v{VERSION}'\n");
        std::fs::write(&binary, &original).unwrap();
        crate::services::singbox::set_executable(&binary).unwrap();
        let mgr = AiPluginManager::default();
        mgr.set_test_overrides(Some(base), Some(MIN_FREE_DISK_BYTES * 2));
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let error = mgr.install(&client, dir.path()).await.unwrap_err();
        server.abort();
        assert_eq!(error.0, "verify_failed");
        assert_eq!(std::fs::read_to_string(&binary).unwrap(), original);
        assert_eq!(
            mgr.ensure_executable_binary(dir.path()).await.unwrap(),
            binary
        );
        std::fs::write(&binary, old).unwrap();
        mgr.invalidate_probe_cache();
        assert_eq!(mgr.status(dir.path()).await.state, AiPluginState::Outdated);
        assert!(mgr.ensure_executable_binary(dir.path()).await.is_err());
    }

    #[tokio::test]
    async fn rejects_online_install_when_free_disk_space_is_below_200_mib() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = AiPluginManager::default();
        mgr.set_test_overrides(
            Some("http://127.0.0.1:9".to_string()),
            Some(120 * 1024 * 1024),
        );

        let status_before = mgr.status(dir.path()).await;
        assert!(!status_before.disk_space_ok);
        assert_eq!(
            status_before.error_code.as_deref(),
            Some("insufficient_disk_space")
        );

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let err = mgr.install(&client, dir.path()).await.unwrap_err();
        assert_eq!(err.0, "insufficient_disk_space");
    }

    #[test]
    fn available_disk_bytes_reports_non_zero_for_tempdir() {
        let dir = tempfile::tempdir().unwrap();
        let missing_child = dir.path().join("not-created-yet").join("ai");
        let free = available_disk_bytes(&missing_child).unwrap();
        assert!(free > 0);
    }
}
