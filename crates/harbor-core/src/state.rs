use arc_swap::ArcSwap;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{Mutex, Notify, RwLock};

use crate::models::{
    Config, GitHubRelease, NodeMultiplier, NodeSelect, StableConfig, SubStatus, SubscriptionState,
};
use crate::paths::RuntimePaths;

pub mod lifecycle;
mod mutations;
mod recovery;
mod subscriptions;
#[cfg(not(windows))]
pub(crate) use mutations::UpgradeQuiescence;
use subscriptions::SubscriptionRefresh;

/// 应用状态容器 - 包含所有运行时状态
/// 通过依赖注入传递，避免全局静态变量
pub struct AppState {
    /// Effective runtime configuration. `node_select` may be `manual` after a
    /// region temporarily has no usable nodes.
    pub config: RwLock<Config>,
    /// Strategy explicitly requested by the user or configured as the boot
    /// default. Generation paths overlay this onto the effective config so a
    /// temporary regional fallback can recover without restarting Harbor.
    pub node_select_preference: RwLock<NodeSelect>,
    /// 用户明确选择的最高倍率；None 表示不限。持久化策略与 node_select 相同。
    pub max_multiplier_preference: RwLock<Option<NodeMultiplier>>,
    /// Stable YAML model kept separately so volatile preferences never erase
    /// boot defaults during an unrelated configuration save.
    pub stable_config: RwLock<StableConfig>,
    pub config_path: PathBuf,
    /// 易变层配置（node_select/route_mode）的落盘位置，与 config_path 分层。
    pub volatile_path: PathBuf,
    pub runtime_paths: RuntimePaths,
    pub config_update: Arc<Mutex<()>>,
    /// Serialize each VPS's remote provisioning through local config commit.
    #[cfg(not(windows))]
    pub vps_deployments: Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>,
    pub sing_process: Mutex<Option<SingBoxProcess>>,
    pub lifecycle: lifecycle::RuntimeLifecycle,
    pub proxy_selection_generation: AtomicU64,
    /// Every foreground subscription fetch advances this generation. Startup
    /// background/recovery fetches capture it before leaving the config lock
    /// and must discard their result when a newer user operation supersedes it.
    pub sub_refresh_generation: AtomicU64,
    pub sub_refresh_cancel: Notify,
    /// 定时刷新配置/开关变化或服务关闭时唤醒调度循环重算（见 `runtime::scheduler`）。
    pub scheduled_refresh_wake: Notify,
    pub proxy_traffic: crate::services::proxy_traffic::ProxyTrafficHub,
    pub ai: crate::services::ai::AiRuntime,
    pub subscription_refresh: SubscriptionRefresh,
    pub(crate) subscription_recovery: recovery::SubscriptionRecovery,
    /// Latest foreground refresh generation that accepted a subscription
    /// response (including an empty list) and committed it. A foreground request can complete using only
    /// manual nodes after its subscription fetch failed; that must not cancel
    /// startup's network-recovery loop.
    pub sub_refresh_success_generation: AtomicU64,
    pub sub_status: Mutex<HashMap<String, SubStatus>>,
    pub sub_nodes_cache: RwLock<Option<Arc<crate::services::config::SubNodesReadModel>>>,
    pub data_revision: AtomicU64,
    pub config_warning: Mutex<Option<String>>,
    /// 最近一次生成配置时因出口节点不存在而改为阻断的规则；沿用历史字段名。
    pub skipped_rules: Mutex<Vec<SkippedRule>>,
    /// 最近一次生成配置时因绑定出口（或前置中转）不可用而进入防关联熔断阻断态的专属端口。
    pub blocked_access_ports: Mutex<Vec<BlockedAccessPort>>,
    /// 最近一次成功生成配置时，从完整节点池识别出的倍率选项。
    pub available_multipliers: RwLock<Vec<NodeMultiplier>>,
    pub initializing: AtomicBool,
    pub http_client: reqwest::Client,
    /// 版本探测专用客户端（无空闲连接复用、带连接超时），避免 TUN 重建或节点切换后命中陈旧半开连接。
    pub version_redirect_client: reqwest::Client,
    pub version_api_client: reqwest::Client,
    pub version_fetch_lock: Mutex<()>,
    pub version_cache: ArcSwap<VersionCache>, // 使用 ArcSwap 实现无锁读取
    #[cfg(not(windows))]
    pub upgrading: AtomicBool, // 防止并发升级
    // Last field: every request/background task holding Arc<AppState> also
    // keeps the temporary files alive. Caller-supplied directories are unowned.
    _temporary_profile: Option<tempfile::TempDir>,
}

impl AppState {
    pub(crate) fn with_profile(
        stable: StableConfig,
        config: Config,
        profile: crate::profile::ResolvedProfile,
    ) -> Result<Self, reqwest::Error> {
        let mut state = Self::with_config_layers(
            stable,
            config,
            profile.config.path,
            profile.volatile,
            profile.runtime,
        )?;
        state._temporary_profile = profile.temporary;
        Ok(state)
    }

    /// 创建新的应用状态实例
    #[cfg(test)]
    pub fn new(config: Config) -> Result<Self, reqwest::Error> {
        Self::with_config_path(
            config,
            PathBuf::from("config.yaml"),
            PathBuf::from("volatile.yaml"),
        )
    }

    #[cfg(test)]
    pub fn with_config_path(
        config: Config,
        config_path: PathBuf,
        volatile_path: PathBuf,
    ) -> Result<Self, reqwest::Error> {
        let runtime_dir = std::env::temp_dir().join(format!(
            "harbor-appstate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let runtime_paths = RuntimePaths::new(runtime_dir, &config_path);
        Self::with_config_layers(
            StableConfig::from(&config),
            config,
            config_path,
            volatile_path,
            runtime_paths,
        )
    }

    pub fn with_config_layers(
        stable_config: StableConfig,
        config: Config,
        config_path: PathBuf,
        volatile_path: PathBuf,
        runtime_paths: RuntimePaths,
    ) -> Result<Self, reqwest::Error> {
        let node_select_preference = config.node_select;
        let max_multiplier_preference = config.max_multiplier;
        // reqwest 默认会读 HTTP_PROXY/HTTPS_PROXY 等环境变量代理。本进程自己
        // 就是代理：订阅拉取、Clash API（127.0.0.1）都不该被 root 环境里的
        // 代理变量劫持，显式禁用。
        let http_client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .no_proxy()
            .build()?;
        let version_redirect_client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(4))
            .timeout(std::time::Duration::from_secs(6))
            .pool_max_idle_per_host(0)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()?;
        let version_api_client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(4))
            .timeout(std::time::Duration::from_secs(8))
            .pool_max_idle_per_host(0)
            .no_proxy()
            .build()?;

        Ok(Self {
            config: RwLock::new(config),
            node_select_preference: RwLock::new(node_select_preference),
            max_multiplier_preference: RwLock::new(max_multiplier_preference),
            stable_config: RwLock::new(stable_config),
            config_path,
            volatile_path,
            runtime_paths,
            config_update: Arc::new(Mutex::new(())),
            #[cfg(not(windows))]
            vps_deployments: Mutex::new(HashMap::new()),
            sing_process: Mutex::new(None),
            lifecycle: lifecycle::RuntimeLifecycle::default(),
            proxy_selection_generation: AtomicU64::new(0),
            sub_refresh_generation: AtomicU64::new(0),
            sub_refresh_cancel: Notify::new(),
            scheduled_refresh_wake: Notify::new(),
            proxy_traffic: crate::services::proxy_traffic::ProxyTrafficHub::default(),
            ai: crate::services::ai::AiRuntime::default(),
            subscription_refresh: SubscriptionRefresh::default(),
            subscription_recovery: recovery::SubscriptionRecovery::default(),
            sub_refresh_success_generation: AtomicU64::new(0),
            sub_status: Mutex::new(HashMap::new()),
            sub_nodes_cache: RwLock::new(None),
            data_revision: AtomicU64::new(1),
            config_warning: Mutex::new(None),
            skipped_rules: Mutex::new(Vec::new()),
            blocked_access_ports: Mutex::new(Vec::new()),
            available_multipliers: RwLock::new(Vec::new()),
            initializing: AtomicBool::new(true),
            http_client,
            version_redirect_client,
            version_api_client,
            version_fetch_lock: Mutex::new(()),
            version_cache: ArcSwap::new(Arc::new(VersionCache::default())),
            #[cfg(not(windows))]
            upgrading: AtomicBool::new(false),
            _temporary_profile: None,
        })
    }

    pub fn next_sub_refresh(&self) -> u64 {
        let generation = self.sub_refresh_generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.subscription_refresh.reset(generation);
        self.sub_refresh_cancel.notify_waiters();
        generation
    }

    /// Generation 0 is the uninitialized value of `sub_refresh_success_generation`
    /// before any foreground refresh runs (`next_sub_refresh` starts at 1).
    pub(crate) fn foreground_sub_refresh_succeeded(&self, generation: u64) -> bool {
        generation != 0 && self.sub_refresh_success_generation.load(Ordering::Relaxed) == generation
    }

    /// True once either background recovery or a foreground transaction has
    /// accepted and committed an authoritative subscription response for `generation`.
    pub(crate) fn sub_recovery_satisfied(&self, generation: u64) -> bool {
        self.subscription_recovery.is_complete(generation)
            || self.foreground_sub_refresh_succeeded(generation)
    }

    /// Call under config_update after retiring a fetch generation, before a
    /// replacement fetch can begin. Local edits may not fetch again at all.
    pub(crate) async fn settle_cancelled_sub_statuses(&self) {
        let mut changed = false;
        for status in self.sub_status.lock().await.values_mut() {
            if status.state == SubscriptionState::Refreshing {
                status.state = settled_cancelled_sub_state(status);
                changed = true;
            }
        }
        if changed {
            self.data_revision.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub async fn config_with_preferences(&self) -> Config {
        let node_select = *self.node_select_preference.read().await;
        let max_multiplier = *self.max_multiplier_preference.read().await;
        let mut config = self.config.read().await.clone();
        config.node_select = node_select;
        config.max_multiplier = max_multiplier;
        config
    }

    pub async fn overlay_preferences(&self, config: &Config) -> Config {
        let mut config = config.clone();
        config.node_select = *self.node_select_preference.read().await;
        config.max_multiplier = *self.max_multiplier_preference.read().await;
        config
    }
}

fn settled_cancelled_sub_state(status: &SubStatus) -> SubscriptionState {
    if status.success {
        SubscriptionState::Ready
    } else if status.failure_kind.is_some() || status.error.is_some() {
        SubscriptionState::Failed
    } else {
        SubscriptionState::Pending
    }
}

/// 因出口节点不存在而在生成配置时改为阻断的规则；沿用历史类型名。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedRule {
    /// 配置文件中的规则原文,用于与规则列表条目对应
    pub raw: String,
    /// 人类可读的失效描述,用于状态告警
    pub description: String,
}

/// 因绑定专线（或其前置跳板）不可用而自动改写为阻断态的多店铺专属端口。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockedAccessPort {
    pub id: String,
    pub name: String,
    pub port: u16,
    pub outbound: String,
}

pub struct SingBoxProcess {
    /// The last configuration this child acknowledged and passed readiness probes with.
    pub(crate) confirmed_config_sha256: Option<String>,
    pub child: tokio::process::Child,
    pub started_at: Instant,
}

/// 最近一次成功探测到的 Release 元数据
#[derive(Clone, Debug)]
pub struct CachedRelease {
    pub tag_name: String,
    pub html_url: String,
    pub api_release: Option<GitHubRelease>,
    pub etag: Option<String>,
}

/// 版本信息缓存
#[derive(Clone, Default)]
pub struct VersionCache {
    pub release: Option<CachedRelease>,
    pub fetched_at: Option<Instant>,
    pub checked_at_unix: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shutdown_waits_for_all_registered_mutations_and_closes_admission() {
        let (_root, state) = crate::test_support::isolated_stopped_state(Config::default());
        let first = state.begin_mutation().unwrap();
        let second = state.begin_mutation().unwrap();
        state.lifecycle.shutdown();
        assert!(state.begin_mutation().is_none());
        let draining = state.clone();
        let mut wait = tokio::spawn(async move { draining.lifecycle.wait_for_mutations().await });
        drop(first);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), &mut wait)
                .await
                .is_err()
        );
        drop(second);
        tokio::time::timeout(std::time::Duration::from_secs(1), wait)
            .await
            .unwrap()
            .unwrap();
        assert!(state.begin_mutation().is_none());
    }

    #[test]
    fn app_state_new_creates_valid_instance() {
        let config = Config {
            port: Some(8080),
            subs: vec!["https://example.com/sub".to_string()],
            nodes: vec![],
            custom_rules: vec![],
            route_mode: Default::default(),
            node_select: Default::default(),
            max_multiplier: None,
            disabled_nodes: Default::default(),
            ..Default::default()
        };

        let state = AppState::new(config.clone()).unwrap();

        // 验证状态正确初始化
        assert!(state
            .initializing
            .load(std::sync::atomic::Ordering::Relaxed));
        assert!(state.lifecycle.snapshot().should_run);

        // 验证配置被正确存储
        let locked_config = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(async { state.config.read().await.clone() });
        assert_eq!(locked_config.port, Some(8080));
        assert_eq!(locked_config.subs.len(), 1);
        assert_eq!(state.config_path, PathBuf::from("config.yaml"));
    }

    #[test]
    fn version_cache_starts_empty() {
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

        let state = AppState::new(config).unwrap();
        let cache = state.version_cache.load();

        assert!(cache.release.is_none());
        assert!(cache.fetched_at.is_none());
    }

    #[test]
    fn cancelled_refreshing_sub_status_converges_to_prior_outcome() {
        let base = SubStatus {
            url: "https://example.com/sub".to_string(),
            success: false,
            node_count: 0,
            disabled_count: 0,
            state: SubscriptionState::Refreshing,
            failure_kind: None,
            error: None,
        };
        assert_eq!(
            settled_cancelled_sub_state(&base),
            SubscriptionState::Pending
        );
        assert_eq!(
            settled_cancelled_sub_state(&SubStatus {
                success: true,
                ..base.clone()
            }),
            SubscriptionState::Ready
        );
        assert_eq!(
            settled_cancelled_sub_state(&SubStatus {
                failure_kind: Some(crate::models::SubscriptionFailureKind::Timeout),
                ..base.clone()
            }),
            SubscriptionState::Failed
        );
        assert_eq!(
            settled_cancelled_sub_state(&SubStatus {
                error: Some("boom".to_string()),
                ..base
            }),
            SubscriptionState::Failed
        );
    }

    #[test]
    fn sub_recovery_satisfaction_distinguishes_boot_generation_zero_from_foreground_commits() {
        let state = AppState::new(Config::default()).unwrap();
        assert!(!state.foreground_sub_refresh_succeeded(0));
        assert!(!state.sub_recovery_satisfied(0));

        state.subscription_recovery.complete(0);
        assert!(state.sub_recovery_satisfied(0));

        let g1 = state.next_sub_refresh();
        assert_eq!(g1, 1);
        assert!(!state.sub_recovery_satisfied(g1));
        state
            .sub_refresh_success_generation
            .store(g1, Ordering::Relaxed);
        assert!(state.foreground_sub_refresh_succeeded(g1));
        assert!(state.sub_recovery_satisfied(g1));

        state.subscription_recovery.invalidate();
        assert!(
            state.sub_recovery_satisfied(g1),
            "foreground commit marker remains authoritative until a new generation starts"
        );
    }
}
