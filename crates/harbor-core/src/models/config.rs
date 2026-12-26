use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::multiplier::NodeMultiplier;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum RouteMode {
    #[default]
    Rule,
    Global,
}

impl RouteMode {
    fn serde_is_rule(mode: &Self) -> bool {
        matches!(mode, Self::Rule)
    }
}

impl<'de> Deserialize<'de> for RouteMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        // 配置文件容错：未知值当规则分流，避免手写 yaml 导致启动失败
        Ok(match raw.trim().to_ascii_lowercase().as_str() {
            "global" => Self::Global,
            _ => Self::Rule,
        })
    }
}

/// 节点池选择策略。运行值写易变层 `volatile.yaml`；
/// `config.yaml` 里的同名字段只是 volatile 缺失时的启动默认值。
/// `manual`：selector 全量节点；`fastest_*`：按地区筛进 urltest。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        type = "\"manual\" | \"fastest_hk\" | \"fastest_jp\" | \"fastest_tw\" | \"fastest_sg\" | \"fastest_us\""
    )
)]
pub enum NodeSelect {
    #[default]
    Manual,
    Fastest(Region),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum Region {
    Hk,
    Jp,
    Tw,
    Sg,
    Us,
}

impl NodeSelect {
    pub const fn is_manual(self) -> bool {
        matches!(self, Self::Manual)
    }

    fn serde_is_manual(select: &Self) -> bool {
        select.is_manual()
    }

    pub const fn region(self) -> Option<Region> {
        match self {
            Self::Manual => None,
            Self::Fastest(region) => Some(region),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Fastest(Region::Hk) => "fastest_hk",
            Self::Fastest(Region::Jp) => "fastest_jp",
            Self::Fastest(Region::Tw) => "fastest_tw",
            Self::Fastest(Region::Sg) => "fastest_sg",
            Self::Fastest(Region::Us) => "fastest_us",
        }
    }

    /// 面板/API 入参：只接受已知取值。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "manual" => Some(Self::Manual),
            "fastest_hk" => Some(Self::Fastest(Region::Hk)),
            "fastest_jp" => Some(Self::Fastest(Region::Jp)),
            "fastest_tw" => Some(Self::Fastest(Region::Tw)),
            "fastest_sg" => Some(Self::Fastest(Region::Sg)),
            "fastest_us" => Some(Self::Fastest(Region::Us)),
            _ => None,
        }
    }
}

impl Serialize for NodeSelect {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for NodeSelect {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        // 配置文件容错：未知值当手动，避免旧/手写 yaml 导致启动失败
        Ok(Self::parse(&raw).unwrap_or(Self::Manual))
    }
}

/// 定时刷新订阅的持久配置（稳定字段，随 `config.yaml` 保存）。
/// `times` 是每天的执行时刻 `"HH:MM"`，按运行主机的系统本地时区解释。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ScheduledRefresh {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub times: Vec<String>,
}

impl ScheduledRefresh {
    /// YAML 省略条件：未启用且没有时刻。
    pub fn is_default(&self) -> bool {
        !self.enabled && self.times.is_empty()
    }
}

/// 局域网办公工位档案（稳定层字段，随 `config.yaml` 持久化，修改不触发内核重载）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TerminalRecord {
    pub ip: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub department: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub note: Option<String>,
}

/// 多店铺/多应用局域网专属代理端口配置（HTTP + SOCKS5 mixed 入站）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AccessPortConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub revision: Option<String>,
    pub id: String,
    pub name: String,
    pub port: u16,
    pub outbound: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub password: Option<String>,
}

/// Runtime-effective configuration.  This is deliberately separate from
/// [`StableConfig`]: `node_select` and `route_mode` may have been overlaid by
/// volatile preferences and must never overwrite their boot defaults in
/// `config.yaml` as a side effect of an unrelated save.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default)]
    pub subs: Vec<String>,
    #[serde(default)]
    pub nodes: Vec<String>,
    #[serde(default)]
    pub custom_rules: Vec<String>,
    /// 多店铺局域网专属端口入站配置（空列表省略以保持旧配置与缓存哈希兼容）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub access_ports: Vec<AccessPortConfig>,
    /// 节点选择策略：易变层字段——仍从 config.yaml 反序列化（向后兼容旧配置），
    /// 但不再写入稳定层；运行值落 volatile.yaml。
    #[serde(default, skip_serializing)]
    pub node_select: NodeSelect,
    /// 节点最高倍率：与 node_select 一样是易变运行偏好；None 表示不限。
    /// config.yaml 中的同名字段仅作为易变层缺失时的启动默认值。
    #[serde(default, skip_serializing)]
    pub max_multiplier: Option<NodeMultiplier>,
    /// 路由模式：易变层字段——config.yaml 里的值是启动默认值（volatile 缺失时生效），
    /// 运行值落 volatile.yaml，稳定层保存不再携带。
    #[serde(default, skip_serializing)]
    pub route_mode: RouteMode,
    /// 禁用的订阅节点：易变层字段——只从 volatile.yaml 读出，稳定层保存不携带。
    #[serde(default, skip_serializing)]
    pub disabled_nodes: Vec<DisabledNode>,
}

/// 一个被禁用的订阅节点。按「订阅 URL + 节点名」标识：同名节点在订阅内连坐禁用；
/// 订阅刷新后节点改名则旧条目失配自然失效（节点重新出现），不主动清理。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DisabledNode {
    /// 订阅 URL（与 config.subs 里的条目一致）
    pub sub: String,
    /// 节点名（订阅里的原始名称）
    pub name: String,
}

/// The exact semantic model persisted in `config.yaml`.
///
/// The YAML shape remains identical to older versions.  In particular the
/// optional `node_select` and `route_mode` keys continue to mean boot
/// defaults, used when the volatile layer is absent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StableConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default)]
    pub subs: Vec<String>,
    #[serde(default)]
    pub nodes: Vec<String>,
    #[serde(default)]
    pub custom_rules: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terminals: Vec<TerminalRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub access_ports: Vec<AccessPortConfig>,
    #[serde(default, skip_serializing_if = "ScheduledRefresh::is_default")]
    pub scheduled_refresh: ScheduledRefresh,
    #[serde(default, skip_serializing_if = "NodeSelect::serde_is_manual")]
    pub node_select: NodeSelect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_multiplier: Option<NodeMultiplier>,
    #[serde(default, skip_serializing_if = "RouteMode::serde_is_rule")]
    pub route_mode: RouteMode,
}

pub const DEFAULT_PORT: u16 = 6161;

/// 易变配置层：高频变更的运行选择（节点选择策略 / 路由模式）。
/// 与稳定层 config.yaml 分文件落盘：OpenWrt/Linux 写 tmpfs（系统重启即回默认），
/// 文件缺失/读不出/损坏等价于「无覆盖」，
/// 此时 config.yaml 里的同名字段（旧版遗留或手写的启动默认值）生效。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolatileConfig {
    #[serde(default, skip_serializing_if = "NodeSelect::serde_is_manual")]
    pub node_select: NodeSelect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_multiplier: Option<NodeMultiplier>,
    #[serde(default, skip_serializing_if = "RouteMode::serde_is_rule")]
    pub route_mode: RouteMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_nodes: Vec<DisabledNode>,
}

impl From<&Config> for VolatileConfig {
    fn from(config: &Config) -> Self {
        Self {
            node_select: config.node_select,
            max_multiplier: config.max_multiplier,
            route_mode: config.route_mode,
            disabled_nodes: config.disabled_nodes.clone(),
        }
    }
}

impl From<&Config> for StableConfig {
    fn from(config: &Config) -> Self {
        Self {
            port: config.port,
            subs: config.subs.clone(),
            nodes: config.nodes.clone(),
            custom_rules: config.custom_rules.clone(),
            terminals: Vec::new(),
            access_ports: config.access_ports.clone(),
            // 定时刷新与工位档案只存在于稳定层（没有易变覆盖）。
            scheduled_refresh: ScheduledRefresh::default(),
            node_select: config.node_select,
            max_multiplier: config.max_multiplier,
            route_mode: config.route_mode,
        }
    }
}

impl StableConfig {
    /// Merge the optional volatile preferences into a runtime view.
    pub fn effective(&self, volatile: Option<VolatileConfig>) -> Config {
        let mut config = Config {
            port: self.port,
            subs: self.subs.clone(),
            nodes: self.nodes.clone(),
            custom_rules: self.custom_rules.clone(),
            access_ports: self.access_ports.clone(),
            node_select: self.node_select,
            max_multiplier: self.max_multiplier,
            route_mode: self.route_mode,
            disabled_nodes: Vec::new(),
        };
        if let Some(volatile) = volatile {
            config.node_select = volatile.node_select;
            config.max_multiplier = volatile.max_multiplier;
            config.route_mode = volatile.route_mode;
            config.disabled_nodes = volatile.disabled_nodes;
        }
        config
    }

    /// Apply low-frequency fields from the effective configuration while
    /// retaining the boot defaults that came from `config.yaml`.
    /// `scheduled_refresh` 与 `terminals` 没有易变覆盖，直接保留稳定层现值。
    pub fn with_stable_fields_from(&self, config: &Config) -> Self {
        Self {
            port: config.port,
            subs: config.subs.clone(),
            nodes: config.nodes.clone(),
            custom_rules: config.custom_rules.clone(),
            terminals: self.terminals.clone(),
            access_ports: config.access_ports.clone(),
            scheduled_refresh: self.scheduled_refresh.clone(),
            node_select: self.node_select,
            max_multiplier: self.max_multiplier,
            route_mode: self.route_mode,
        }
    }

    /// 替换定时刷新设置，其余稳定字段不变。
    pub fn with_scheduled_refresh(&self, scheduled_refresh: ScheduledRefresh) -> Self {
        Self {
            scheduled_refresh,
            ..self.clone()
        }
    }

    /// 替换工位档案备注，其余稳定字段不变。
    pub fn with_terminals(&self, terminals: Vec<TerminalRecord>) -> Self {
        Self {
            terminals,
            ..self.clone()
        }
    }
}

#[cfg(test)]
impl Config {
    /// 用易变层覆盖出运行时合并视图：volatile > config.yaml > 默认。
    /// `None`（易变文件缺失/损坏）时保留 config.yaml 的解析结果。
    pub fn overlay(mut self, volatile: Option<VolatileConfig>) -> Self {
        if let Some(volatile) = volatile {
            self.node_select = volatile.node_select;
            self.max_multiplier = volatile.max_multiplier;
            self.route_mode = volatile.route_mode;
            self.disabled_nodes = volatile.disabled_nodes;
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::Config;

    #[test]
    fn config_ignores_legacy_vps_ip_field() {
        // vps_ip 已废弃:旧配置仍能解析,再次保存时会被丢弃
        let yaml = r#"
port: 6161
vps_ip: 203.0.113.10
subs: []
nodes: []
"#;
        let config: Config = yaml_serde::from_str(yaml).unwrap();
        let out = yaml_serde::to_string(&config).unwrap();
        assert!(!out.contains("vps_ip"));
    }

    #[test]
    fn config_omits_global_route_mode() {
        let config = Config {
            port: None,
            subs: vec![],
            nodes: vec![],
            custom_rules: vec![],
            route_mode: super::RouteMode::Global,
            node_select: Default::default(),
            max_multiplier: None,
            disabled_nodes: Default::default(),
            ..Default::default()
        };

        let yaml = yaml_serde::to_string(&config).unwrap();

        assert!(!yaml.contains("route_mode"));
    }

    #[test]
    fn config_omits_default_rule_route_mode() {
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

        let yaml = yaml_serde::to_string(&config).unwrap();

        assert!(!yaml.contains("route_mode"));
    }

    #[test]
    fn config_reads_route_mode_as_boot_default() {
        // config.yaml 的 route_mode 是启动默认值（volatile 缺失时生效）
        let yaml = r#"
port: 6161
route_mode: global
subs: []
nodes: []
custom_rules: []
"#;
        let config: Config = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(config.route_mode, super::RouteMode::Global);

        // 未知值回落规则分流，不让手写 yaml 启动失败
        let config: Config = yaml_serde::from_str("route_mode: definitely-not-valid").unwrap();
        assert_eq!(config.route_mode, super::RouteMode::Rule);
    }

    #[test]
    fn config_omits_default_manual_node_select() {
        let config = Config::default();
        let yaml = yaml_serde::to_string(&config).unwrap();
        assert!(!yaml.contains("node_select"));
    }

    #[test]
    fn config_reads_legacy_node_select_without_persisting() {
        // 旧配置里的 node_select 仍能读出（作为 volatile 缺失时的回落）
        let yaml = r#"
port: 6161
node_select: fastest_hk
subs: []
nodes: []
"#;
        let loaded: Config = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(
            loaded.node_select,
            super::NodeSelect::Fastest(super::Region::Hk)
        );

        // 但稳定层保存不再携带 node_select（已迁入易变层）
        let out = yaml_serde::to_string(&loaded).unwrap();
        assert!(!out.contains("node_select"));
    }

    #[test]
    fn config_unknown_node_select_falls_back_to_manual() {
        let yaml = r#"
port: 6161
node_select: fastest_kr
subs: []
nodes: []
"#;
        let config: Config = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(config.node_select, super::NodeSelect::Manual);
    }

    #[test]
    fn volatile_config_carries_disabled_nodes() {
        use super::{DisabledNode, VolatileConfig};

        let volatile = VolatileConfig {
            disabled_nodes: vec![DisabledNode {
                sub: "https://example.com/sub".to_string(),
                name: "香港 01".to_string(),
            }],
            ..VolatileConfig::default()
        };
        let yaml = yaml_serde::to_string(&volatile).unwrap();
        assert!(yaml.contains("disabled_nodes"));
        let parsed: VolatileConfig = yaml_serde::from_str(&yaml).unwrap();
        assert_eq!(parsed, volatile);

        // 空列表不落盘，保持 volatile.yaml 干净
        let empty = VolatileConfig::default();
        let yaml = yaml_serde::to_string(&empty).unwrap();
        assert!(!yaml.contains("disabled_nodes"));
        // 旧版 volatile.yaml 没有该字段也能解析
        let legacy: VolatileConfig = yaml_serde::from_str("route_mode: global").unwrap();
        assert!(legacy.disabled_nodes.is_empty());
    }

    #[test]
    fn effective_merges_disabled_nodes_from_volatile() {
        use super::{DisabledNode, StableConfig, VolatileConfig};

        let stable: StableConfig = yaml_serde::from_str("subs: []\nnodes: []\n").unwrap();
        let disabled = vec![DisabledNode {
            sub: "https://example.com/sub".to_string(),
            name: "node-1".to_string(),
        }];
        let merged = stable.effective(Some(VolatileConfig {
            disabled_nodes: disabled.clone(),
            ..VolatileConfig::default()
        }));
        assert_eq!(merged.disabled_nodes, disabled);

        // volatile 缺失时没有禁用（稳定层不携带该字段）
        let merged = stable.effective(None);
        assert!(merged.disabled_nodes.is_empty());
    }

    #[test]
    fn config_does_not_persist_disabled_nodes_to_stable_layer() {
        let config = Config {
            disabled_nodes: vec![super::DisabledNode {
                sub: "https://example.com/sub".to_string(),
                name: "node-1".to_string(),
            }],
            ..Config::default()
        };
        let yaml = yaml_serde::to_string(&config).unwrap();
        assert!(!yaml.contains("disabled_nodes"));
    }

    #[test]
    fn volatile_config_roundtrip() {
        use super::{NodeSelect, Region, RouteMode, VolatileConfig};
        use crate::models::NodeMultiplier;

        let volatile = VolatileConfig {
            node_select: NodeSelect::Fastest(Region::Jp),
            max_multiplier: NodeMultiplier::parse("2.5"),
            route_mode: RouteMode::Global,
            ..VolatileConfig::default()
        };
        let yaml = yaml_serde::to_string(&volatile).unwrap();
        assert!(yaml.contains("node_select: fastest_jp"));
        assert!(yaml.contains("max_multiplier"));
        assert!(yaml.contains("2.5"));
        assert!(yaml.contains("route_mode: global"));

        let loaded: VolatileConfig = yaml_serde::from_str(&yaml).unwrap();
        assert_eq!(loaded, volatile);
    }

    #[test]
    fn volatile_config_omits_defaults() {
        use super::VolatileConfig;

        let yaml = yaml_serde::to_string(&VolatileConfig::default()).unwrap();
        assert!(!yaml.contains("node_select"));
        assert!(!yaml.contains("route_mode"));

        // 全默认（含空文件 `{}`）也能正常解析
        let loaded: VolatileConfig = yaml_serde::from_str("{}").unwrap();
        assert_eq!(loaded, VolatileConfig::default());
    }

    #[test]
    fn overlay_applies_volatile_over_yaml() {
        use super::{Config, NodeSelect, Region, RouteMode, VolatileConfig};

        let yaml_config = Config {
            node_select: NodeSelect::Fastest(Region::Hk),
            route_mode: RouteMode::Global,
            ..Config::default()
        };

        // volatile 显式值覆盖 yaml
        let merged = yaml_config.clone().overlay(Some(VolatileConfig {
            node_select: NodeSelect::Manual,
            route_mode: RouteMode::Rule,
            ..VolatileConfig::default()
        }));
        assert_eq!(merged.node_select, NodeSelect::Manual);
        assert_eq!(merged.route_mode, RouteMode::Rule);

        // volatile 全默认也是显式覆盖（用户切回了 manual/rule）
        let merged = yaml_config.clone().overlay(Some(VolatileConfig::default()));
        assert_eq!(merged.node_select, NodeSelect::Manual);
        assert_eq!(merged.route_mode, RouteMode::Rule);

        // volatile 文件缺失（None）时保留 yaml 值（旧版配置兼容）
        let merged = yaml_config.overlay(None);
        assert_eq!(merged.node_select, NodeSelect::Fastest(Region::Hk));
        assert_eq!(merged.route_mode, RouteMode::Global);
    }

    #[test]
    fn stable_config_preserves_boot_defaults_when_effective_preferences_change() {
        use super::{NodeSelect, Region, RouteMode, StableConfig, VolatileConfig};
        use crate::models::NodeMultiplier;

        let stable: StableConfig = yaml_serde::from_str(
            "route_mode: global\nnode_select: fastest_hk\nmax_multiplier: 6.5\nsubs: []\nnodes: []\n",
        )
        .unwrap();
        let effective = stable.effective(Some(VolatileConfig {
            node_select: NodeSelect::Manual,
            max_multiplier: NodeMultiplier::parse("2.5"),
            route_mode: RouteMode::Rule,
            ..VolatileConfig::default()
        }));
        let mut changed = effective;
        changed.subs.push("https://example.com/sub".to_string());
        let saved = stable.with_stable_fields_from(&changed);
        let yaml = yaml_serde::to_string(&saved).unwrap();

        assert!(yaml.contains("route_mode: global"));
        assert!(yaml.contains("node_select: fastest_hk"));
        assert!(yaml.contains("max_multiplier"));
        assert!(yaml.contains("6.5"));
        assert!(yaml.contains("https://example.com/sub"));
        assert_eq!(saved.node_select, NodeSelect::Fastest(Region::Hk));
        assert_eq!(saved.max_multiplier, NodeMultiplier::parse("6.5"));
    }

    #[test]
    fn config_ignores_legacy_mcp_field_and_strips_it_on_save() {
        use super::StableConfig;

        let yaml = r#"
port: 6161
mcp: true
subs:
  - https://example.com/sub
nodes: []
"#;
        let config: Config = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(config.port, Some(6161));
        assert_eq!(config.subs, vec!["https://example.com/sub"]);
        assert!(!yaml_serde::to_string(&config).unwrap().contains("mcp"));

        let stable: StableConfig = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(stable.port, Some(6161));
        assert!(!yaml_serde::to_string(&stable).unwrap().contains("mcp"));
    }
}
