//! Resolve one launch's file ownership once, before reading or writing state.
//! SDK launches never inspect the host process's command-line arguments.
use std::path::{Path, PathBuf};

use crate::{
    error::{AppError, AppResult},
    paths::{self, ConfigPathResolution, ConfigPathSource, RuntimePaths},
    runtime::RuntimeOptions,
};

mod platform;
use platform::PreferenceStore;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProfileKind {
    Default,
    Named,
    Temporary,
}

pub(crate) struct ResolvedProfile {
    pub kind: ProfileKind,
    pub config: ConfigPathResolution,
    pub runtime: RuntimePaths,
    pub volatile: PathBuf,
    pub log: Option<PathBuf>,
    pub temporary: Option<tempfile::TempDir>,
    legacy_bindings: Option<PathBuf>,
}

/// Captured environment makes path policy testable without changing cwd,
/// process arguments, platform directories, or environment variables.
struct Environment {
    default_config: ConfigPathResolution,
    runtime_root: PathBuf,
    data_dir: PathBuf,
    unix_ai_plugin_dir: PathBuf,
    cwd: PathBuf,
    windows: bool,
    preferences: PreferenceStore,
}

impl Environment {
    fn current() -> AppResult<Self> {
        Ok(Self {
            default_config: paths::resolve_default_config_path(),
            runtime_root: crate::services::singbox::get_sing_box_home(),
            data_dir: paths::platform_data_dir(),
            unix_ai_plugin_dir: PathBuf::from(paths::UNIX_AI_PLUGIN_DIR),
            cwd: std::env::current_dir()?,
            windows: cfg!(windows),
            preferences: platform::preference_store(),
        })
    }
}

fn append_relative_tail(resolved: &mut PathBuf, tail: Vec<std::ffi::OsString>) {
    for component in tail.into_iter().rev() {
        if component == ".." {
            resolved.pop();
        } else if component != "." {
            resolved.push(component);
        }
    }
}

/// Resolve existing symlinks and relative aliases. For a new configuration,
/// resolve its nearest existing ancestor so its identity survives first save.
fn resolve_path(path: &Path, cwd: &Path) -> AppResult<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        cwd.join(path)
    };
    let mut ancestor = absolute.as_path();
    let mut tail = Vec::new();
    loop {
        match std::fs::canonicalize(ancestor) {
            Ok(mut resolved) => {
                // Only directories can own a missing path suffix.
                if !tail.is_empty() && !std::fs::metadata(&resolved)?.is_dir() {
                    return Err(AppError::message(
                        "Profile path ancestor is not a directory",
                    ));
                }
                append_relative_tail(&mut resolved, tail);
                return Ok(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let component = ancestor.components().next_back().ok_or_else(|| {
                    AppError::message("Configuration path has no existing ancestor")
                })?;
                tail.push(component.as_os_str().to_owned());
                ancestor = ancestor
                    .parent()
                    .ok_or_else(|| AppError::message("Invalid profile path"))?;
            }
            Err(error) => return Err(AppError::context("Failed to resolve profile path", error)),
        }
    }
}

/// An inaccessible *unselected* installed profile must never prevent a
/// temporary/explicit launch. Only resolve it for best-effort identity
/// comparison; its contents and legacy state are never imported.
fn classify_profile_kind(
    options: &RuntimeOptions,
    is_temporary: bool,
    config_path: &Path,
    env: &Environment,
) -> ProfileKind {
    if is_temporary {
        return ProfileKind::Temporary;
    }
    let matches_default = options.config_path.is_none()
        || config_path == env.default_config.path
        || resolve_path(&env.default_config.path, &env.cwd)
            .ok()
            .as_deref()
            == Some(config_path);
    if matches_default {
        ProfileKind::Default
    } else {
        ProfileKind::Named
    }
}

fn select_runtime_dir(
    options: &RuntimeOptions,
    kind: ProfileKind,
    profile_id: &str,
    env: &Environment,
) -> AppResult<PathBuf> {
    match &options.runtime_dir {
        Some(path) => resolve_path(path, &env.cwd),
        None if kind == ProfileKind::Named => {
            Ok(env.runtime_root.join("profiles").join(profile_id))
        }
        None => Ok(env.runtime_root.clone()),
    }
}

/// Preference files (`.last_proxy`, `.node_select`, `.max_multiplier`) live:
/// - in `runtime_dir` when `runtime_dir` is explicitly overridden or on
///   OpenWrt/non-systemd hosts (`PreferenceStore::Runtime`, tmpfs flash safety);
/// - in `.harbor-profiles/<id>` alongside config for named profiles on systemd/Windows;
/// - in `data_dir` on Windows, or startup `cwd` (`/etc/harbor` under systemd unit)
///   on Linux, for the default profile.
fn select_preference_dir(
    has_runtime_override: bool,
    kind: ProfileKind,
    runtime_dir: &Path,
    persistent_dir: &Path,
    env: &Environment,
) -> PathBuf {
    match (has_runtime_override, env.preferences, kind) {
        (true, _, _) | (false, PreferenceStore::Runtime, _) => runtime_dir.to_path_buf(),
        (false, PreferenceStore::Working | PreferenceStore::Persistent, ProfileKind::Named) => {
            persistent_dir.to_path_buf()
        }
        (false, PreferenceStore::Working, ProfileKind::Default | ProfileKind::Temporary) => {
            env.cwd.clone()
        }
        (false, PreferenceStore::Persistent, ProfileKind::Default | ProfileKind::Temporary) => {
            env.data_dir.clone()
        }
    }
}

fn select_ai_paths(
    has_runtime_override: bool,
    kind: ProfileKind,
    config_path: &Path,
    runtime_dir: &Path,
    persistent_dir: &Path,
    env: &Environment,
) -> (PathBuf, PathBuf, PathBuf) {
    if has_runtime_override || kind == ProfileKind::Temporary {
        return (
            runtime_dir.join("ai"),
            runtime_dir.join("ai-secret.json"),
            runtime_dir.join("ai-v2.sqlite"),
        );
    }
    let ai_plugin_dir = if env.windows {
        env.data_dir.join("ai")
    } else {
        env.unix_ai_plugin_dir.clone()
    };
    match kind {
        ProfileKind::Named => (
            ai_plugin_dir,
            persistent_dir.join("ai-secret.json"),
            persistent_dir.join("ai-v2.sqlite"),
        ),
        ProfileKind::Default => {
            if env.windows {
                (
                    ai_plugin_dir,
                    env.data_dir.join("ai-secret.json"),
                    env.data_dir.join("ai-v2.sqlite"),
                )
            } else {
                let secret = config_path.with_file_name("ai-secret.json");
                let db = ai_plugin_dir.join("ai-v2.sqlite");
                (ai_plugin_dir, secret, db)
            }
        }
        ProfileKind::Temporary => unreachable!("temporary profiles handled above"),
    }
}

fn ensure_temporary_containment(
    owner: &tempfile::TempDir,
    config_path: &Path,
    runtime: &RuntimePaths,
    volatile: &Path,
    log: Option<&Path>,
) -> AppResult<()> {
    let root = std::fs::canonicalize(owner.path())?;
    let required_paths = [
        config_path,
        runtime.runtime_dir.as_path(),
        runtime.node_bindings.as_path(),
        runtime.last_proxy.as_path(),
        runtime.node_select_preference.as_path(),
        runtime.max_multiplier_preference.as_path(),
        runtime.ai_plugin_dir.as_path(),
        runtime.ai_secret.as_path(),
        runtime.ai_db.as_path(),
        volatile,
    ];
    let escaped = required_paths.iter().any(|path| !path.starts_with(&root))
        || log.is_some_and(|path| !path.starts_with(&root));
    if escaped {
        return Err(AppError::message(
            "Temporary profile paths must remain inside its directory",
        ));
    }
    Ok(())
}

fn legacy_bindings_source(config_path: &Path, target_bindings: &Path) -> Option<PathBuf> {
    let legacy = config_path.with_extension("node-bindings.json");
    (!paths::is_standard_config(config_path) && legacy != target_bindings).then_some(legacy)
}

impl ResolvedProfile {
    pub fn resolve(
        options: &RuntimeOptions,
        temporary: Option<tempfile::TempDir>,
    ) -> AppResult<Self> {
        Self::resolve_in(options, temporary, &Environment::current()?)
    }

    fn resolve_in(
        options: &RuntimeOptions,
        temporary: Option<tempfile::TempDir>,
        env: &Environment,
    ) -> AppResult<Self> {
        let config_path = resolve_path(
            options
                .config_path
                .as_deref()
                .unwrap_or(&env.default_config.path),
            &env.cwd,
        )?;
        let kind = classify_profile_kind(options, temporary.is_some(), &config_path, env);
        let id = paths::profile_id(&config_path);
        let persistent = paths::profile_state_dir(&config_path);
        let runtime_dir = select_runtime_dir(options, kind, &id, env)?;
        let overridden = options.runtime_dir.is_some();
        let preference_dir =
            select_preference_dir(overridden, kind, &runtime_dir, &persistent, env);
        let volatile = match &options.volatile_path {
            Some(path) => resolve_path(path, &env.cwd)?,
            None if overridden || !env.windows => runtime_dir.join("volatile.yaml"),
            None if kind == ProfileKind::Named => persistent.join("volatile.yaml"),
            None => env.data_dir.join("volatile.yaml"),
        };
        let log = match &options.log_path {
            Some(path) => Some(resolve_path(path, &env.cwd)?),
            None if env.windows && overridden => Some(runtime_dir.join("harbor.log")),
            // The installed Windows desktop's log is process-scoped (tray "open log").
            None if env.windows => Some(env.data_dir.join("harbor.log")),
            // 在 OpenWrt / 非 systemd 环境（无 journald 托管）下，CLI 常驻默认将日志写入
            // tmpfs 运行目录并启用体积封顶轮转，既保留排障现场又避免写穿闪存或无限膨胀。
            None if env.preferences == PreferenceStore::Runtime && options.install_tracing => {
                Some(runtime_dir.join("harbor.log"))
            }
            None => None,
        };
        let (ai_plugin_dir, ai_secret, ai_db) = select_ai_paths(
            overridden,
            kind,
            &config_path,
            &runtime_dir,
            &persistent,
            env,
        );
        let runtime = RuntimePaths::new(runtime_dir, &config_path)
            .with_preferences(
                preference_dir.join(".last_proxy"),
                preference_dir.join(".node_select"),
                preference_dir.join(".max_multiplier"),
            )
            .with_ai_paths(ai_plugin_dir, ai_secret, ai_db);
        if let Some(owner) = &temporary {
            ensure_temporary_containment(owner, &config_path, &runtime, &volatile, log.as_deref())?;
        }
        let legacy_bindings = legacy_bindings_source(&config_path, &runtime.node_bindings);
        let source = if options.config_path.is_some() {
            ConfigPathSource::Explicit
        } else {
            env.default_config.source.clone()
        };
        Ok(Self {
            kind,
            config: ConfigPathResolution {
                path: config_path,
                source,
            },
            runtime,
            volatile,
            log,
            temporary,
            legacy_bindings,
        })
    }

    /// Only old per-config tag bindings are attributable enough to migrate.
    /// Never import shared preferences/volatile/cache into a named profile.
    /// Leave the old file intact; subsequent writes belong to the new path.
    pub async fn migrate_bindings(&self) -> AppResult<()> {
        let Some(legacy) = &self.legacy_bindings else {
            return Ok(());
        };
        match tokio::fs::metadata(&self.runtime.node_bindings).await {
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        match tokio::fs::read(legacy).await {
            Ok(bytes) => {
                crate::services::config::write_file_atomic(&self.runtime.node_bindings, &bytes)
                    .await
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(AppError::context(
                "Failed to migrate profile node bindings",
                error,
            )),
        }
    }
}

#[cfg(test)]
mod tests;
