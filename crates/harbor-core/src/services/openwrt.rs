use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use nix::sys::signal::{killpg, Signal};
use nix::unistd::Pid;
use tokio::io::AsyncReadExt;
use tokio::time::timeout;
use tracing::{info, warn};

use crate::error::{AppError, AppResult};

enum PkgManager {
    Apk(PathBuf),
    Opkg(PathBuf),
}

impl PkgManager {
    fn detect_in_dirs(dirs: &[PathBuf]) -> Option<Self> {
        find_command(dirs, "apk")
            .map(Self::Apk)
            .or_else(|| find_command(dirs, "opkg").map(Self::Opkg))
    }

    fn name(&self) -> &str {
        match self {
            Self::Apk(_) => "apk",
            Self::Opkg(_) => "opkg",
        }
    }

    fn command_path(&self) -> &Path {
        match self {
            Self::Apk(path) | Self::Opkg(path) => path.as_path(),
        }
    }

    async fn run(
        &self,
        args: &[&str],
        limit: Duration,
        query: bool,
    ) -> AppResult<(ExitStatus, Vec<u8>)> {
        let label = format!("{} {}", self.name(), args.join(" "));
        let mut command = tokio::process::Command::new(self.command_path());
        command
            .args(args)
            .stdin(Stdio::null())
            .process_group(0)
            .kill_on_drop(true);
        if query {
            command.stdout(Stdio::piped()).stderr(Stdio::null());
        }
        let mut child = command
            .spawn()
            .map_err(|err| AppError::context(format!("无法启动 {label}"), err))?;
        let mut stdout = Vec::new();
        let result = timeout(limit, async {
            if let Some(mut pipe) = child.stdout.take() {
                pipe.read_to_end(&mut stdout).await?;
            }
            child.wait().await
        })
        .await;
        match result {
            Ok(status) => Ok((
                status.map_err(|err| AppError::context(format!("执行 {label} 失败"), err))?,
                stdout,
            )),
            Err(_) => {
                // Download helpers can outlive the package manager. Keep the leader
                // unreaped until the group has been signalled to avoid PID reuse.
                if let Some(id) = child.id() {
                    let group = Pid::from_raw(id as i32);
                    let _ = killpg(group, Signal::SIGTERM);
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let _ = killpg(group, Signal::SIGKILL);
                }
                if !matches!(
                    timeout(Duration::from_secs(2), child.wait()).await,
                    Ok(Ok(_))
                ) {
                    warn!(command = %label, "Could not reap timed out package manager");
                }
                Err(AppError::message(format!("执行 {label} 超时")))
            }
        }
    }

    async fn is_installed(&self, pkg: &str, limit: Duration) -> AppResult<bool> {
        let args: &[&str] = match self {
            Self::Apk(_) => &["info", "-e", pkg],
            Self::Opkg(_) => &["status", pkg],
        };
        let (status, output) = self
            .run(args, limit.min(Duration::from_secs(5)), true)
            .await?;
        match self {
            Self::Apk(_) => Ok(status.success()),
            Self::Opkg(_) => {
                let stdout = String::from_utf8_lossy(&output);
                Ok(stdout.lines().any(|line| {
                    line.starts_with("Status:")
                        && line.split_whitespace().last() == Some("installed")
                }))
            }
        }
    }

    async fn update_index(&self, limit: Duration) -> AppResult<()> {
        info!("Running '{} update'...", self.name());
        let (status, _) = self.run(&["update"], limit, false).await?;
        if !status.success() {
            warn!(
                "'{} update' failed, trying installation with the cached index",
                self.name()
            );
        }
        Ok(())
    }

    async fn install(&self, pkg: &str, limit: Duration) -> AppResult<()> {
        info!("Installing {} via {}...", pkg, self.name());
        let action = match self {
            Self::Apk(_) => "add",
            Self::Opkg(_) => "install",
        };
        let (status, _) = self.run(&[action, pkg], limit, false).await?;
        if !status.success() {
            return Err(AppError::message(format!(
                "{} {action} {pkg} 执行失败（{status}）",
                self.name()
            )));
        }
        Ok(())
    }
}

fn command_search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();

    for path in ["/sbin", "/usr/sbin", "/bin", "/usr/bin"] {
        let path = PathBuf::from(path);
        if !dirs.iter().any(|existing| existing == &path) {
            dirs.push(path);
        }
    }

    dirs
}

fn find_command(dirs: &[PathBuf], command: &str) -> Option<PathBuf> {
    dirs.iter()
        .map(|dir| dir.join(command))
        .find(|path| path.exists())
}

async fn ensure_tun_device_available() -> AppResult<()> {
    let tun_device = PathBuf::from("/dev/net/tun");
    if tun_device.exists() {
        return Ok(());
    }

    let Some(modprobe) = find_command(&command_search_dirs(), "modprobe") else {
        return Err(AppError::message(
            "/dev/net/tun is missing and modprobe was not found; install/load kmod-tun manually",
        ));
    };

    info!("/dev/net/tun is missing, trying to load tun module...");
    let status = tokio::process::Command::new(&modprobe)
        .arg("tun")
        .status()
        .await
        .map_err(|e| AppError::context("Failed to run modprobe tun", e))?;

    if !status.success() {
        return Err(AppError::message(format!(
            "modprobe tun failed with status {status}; /dev/net/tun is still unavailable"
        )));
    }

    if !tun_device.exists() {
        return Err(AppError::message(
            "modprobe tun succeeded but /dev/net/tun is still missing",
        ));
    }

    Ok(())
}

pub async fn check_and_install_openwrt_dependencies() -> AppResult<()> {
    let Some(packages) = OpenWrtPackages::detect() else {
        return Ok(());
    };
    packages.ensure(&["kmod-tun", "kmod-nft-queue"]).await?;
    ensure_tun_device_available().await
}

pub(super) struct OpenWrtPackages {
    pub(super) search_dirs: Vec<PathBuf>,
    pub(super) command_timeout: Duration,
}

impl OpenWrtPackages {
    pub(super) fn detect() -> Option<Self> {
        Path::new("/etc/openwrt_release").exists().then(|| Self {
            search_dirs: command_search_dirs(),
            command_timeout: Duration::from_secs(60),
        })
    }

    pub(super) async fn ensure(&self, required: &[&str]) -> AppResult<()> {
        let pm = PkgManager::detect_in_dirs(&self.search_dirs)
            .ok_or_else(|| AppError::message("OpenWrt 未找到 apk 或 opkg"))?;
        let mut missing = Vec::new();
        for &pkg in required {
            if !pm.is_installed(pkg, self.command_timeout).await? {
                missing.push(pkg);
            }
        }
        if !missing.is_empty() {
            pm.update_index(self.command_timeout).await?;
            for pkg in missing {
                pm.install(pkg, self.command_timeout).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::PkgManager;

    fn temp_command_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("harbor-openwrt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(path: &Path) {
        std::fs::write(path, b"").unwrap();
    }

    #[test]
    fn detects_apk_from_bin_style_dir() {
        let dir = temp_command_dir("apk-bin");
        touch(&dir.join("apk"));

        let pm = PkgManager::detect_in_dirs(std::slice::from_ref(&dir)).unwrap();

        assert!(matches!(pm, PkgManager::Apk(_)));
        assert_eq!(pm.command_path(), dir.join("apk").as_path());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn prefers_apk_when_both_package_managers_exist() {
        let dir = temp_command_dir("apk-opkg");
        touch(&dir.join("apk"));
        touch(&dir.join("opkg"));

        let pm = PkgManager::detect_in_dirs(std::slice::from_ref(&dir)).unwrap();

        assert!(matches!(pm, PkgManager::Apk(_)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn detects_opkg_when_apk_is_missing() {
        let dir = temp_command_dir("opkg");
        touch(&dir.join("opkg"));

        let pm = PkgManager::detect_in_dirs(std::slice::from_ref(&dir)).unwrap();

        assert!(matches!(pm, PkgManager::Opkg(_)));
        assert_eq!(pm.command_path(), dir.join("opkg").as_path());
        let _ = std::fs::remove_dir_all(dir);
    }
}
