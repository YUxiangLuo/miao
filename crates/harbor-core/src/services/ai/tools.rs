use std::collections::{HashMap, HashSet};
use std::net::Ipv4Addr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::stream::{self, StreamExt};
use serde::Serialize;
use serde_json::{json, Value as JsonValue};

#[cfg(not(windows))]
use crate::models::VpsDeployRequest;
use crate::models::{
    AssignTerminalRequest, BatchNodeRequest, DeleteAccessPortRequest, DeleteNodeRequest,
    DeleteRuleRequest, DeleteTerminalRequest, LastProxy, MaxMultiplierRequest, NodeRequest,
    NodeSelectRequest, RouteMode, RouteModeRequest, RuleRequest, SaveAccessPortRequest,
    ScheduledRefreshRequest, SetNodeDisabledRequest, SubBatchRequest, SubRequest,
    UpsertTerminalRequest, DEFAULT_PORT,
};
use crate::services::{
    commands::{self, CommandReply, CommandResult},
    config::subscription_source_id,
    singbox::{kernel_status, CLASH_API_BASE},
    status::{runtime_config_status, runtime_warnings},
};
use crate::state::AppState;
use crate::validation::Validator;

const SELECTOR_TAG: &str = "proxy";
const DELAY_TIMEOUT_MS: u64 = 8000;
const DELAY_TEST_URL: &str = "https://www.gstatic.com/generate_204";
const DELAY_CONCURRENCY: usize = 6;
const DELAY_HTTP_TIMEOUT: Duration = Duration::from_millis(DELAY_TIMEOUT_MS + 2000);

pub const DESTRUCTIVE_TOOLS: &[&str] = &[
    "stop_service",
    "delete_subscription",
    "delete_node",
    "save_access_port",
    "delete_access_port",
    "delete_rule",
    "delete_terminal",
    "deploy_vps",
    "upgrade_harbor",
];

struct ToolSpec {
    validator: jsonschema::Validator,
    is_mutating: bool,
    requires_approval: bool,
}

static TOOL_SPECS: OnceLock<Result<HashMap<String, ToolSpec>, String>> = OnceLock::new();

#[derive(Debug)]
pub enum ToolExecutionError {
    UnknownTool(String),
    ApprovalRequired(String),
    InvalidArguments(String),
    ExecutionFailed(String),
    Unavailable,
}

impl ToolExecutionError {
    pub fn message(&self) -> &str {
        match self {
            Self::Unavailable => "服务正在关闭或升级，未执行写入",
            Self::UnknownTool(m)
            | Self::ApprovalRequired(m)
            | Self::InvalidArguments(m)
            | Self::ExecutionFailed(m) => m,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ToolExecutionOutcome {
    pub is_mutating: bool,
    pub data: JsonValue,
}

fn specs() -> Result<&'static HashMap<String, ToolSpec>, String> {
    TOOL_SPECS
        .get_or_init(build_tool_specs)
        .as_ref()
        .map_err(Clone::clone)
}

fn build_tool_specs() -> Result<HashMap<String, ToolSpec>, String> {
    tools_catalog()
        .as_array()
        .expect("tools_catalog must return a JSON array")
        .iter()
        .map(|tool| {
            let name = tool["name"]
                .as_str()
                .expect("tool name must be a string")
                .to_string();
            let schema = &tool["inputSchema"];
            let is_mutating = tool["isMutating"].as_bool().unwrap_or(false);
            let requires_approval = tool["requiresApproval"].as_bool().unwrap_or(false);
            let validator = jsonschema::draft202012::options()
                .should_validate_formats(true)
                .build(schema)
                .map_err(|err| format!("Invalid input schema for tool `{name}`: {err}"))?;
            Ok((
                name,
                ToolSpec {
                    validator,
                    is_mutating,
                    requires_approval,
                },
            ))
        })
        .collect()
}

pub async fn execute_tool_call(
    state: &Arc<AppState>,
    name: &str,
    arguments: &JsonValue,
    human_approved: bool,
) -> Result<ToolExecutionOutcome, ToolExecutionError> {
    let map = specs().map_err(ToolExecutionError::ExecutionFailed)?;
    let spec = map
        .get(name)
        .ok_or_else(|| ToolExecutionError::UnknownTool(format!("未知工具: {name}")))?;

    if !arguments.is_object() {
        return Err(ToolExecutionError::InvalidArguments(
            "工具参数必须是 JSON 对象".to_string(),
        ));
    }

    if !spec.validator.is_valid(arguments) {
        // Validation errors can contain the rejected arguments verbatim.
        return Err(ToolExecutionError::InvalidArguments(
            "工具参数无效，请检查字段和类型".into(),
        ));
    }

    if spec.requires_approval && !human_approved {
        return Err(ToolExecutionError::ApprovalRequired(format!(
            "高危工具 `{name}` 需要用户在界面卡片中明确批准后才能执行"
        )));
    }

    // A tool call runs after the chat POST has returned. Admit and drain each
    // write independently even when the companion drops its response future.
    let result = if spec.is_mutating {
        let guard = state
            .begin_mutation()
            .ok_or(ToolExecutionError::Unavailable)?;
        let state = state.clone();
        let name = name.to_owned();
        let args = arguments.clone();
        tokio::spawn(async move { guard.scope(dispatch_tool(&state, &name, &args)).await })
            .await
            .map_err(|_| ToolExecutionError::ExecutionFailed("工具任务未完成".into()))?
    } else {
        dispatch_tool(state, name, arguments).await
    };
    // Business errors may embed provider URLs, credentials or entire configs.
    let data = result.map_err(|_| {
        ToolExecutionError::ExecutionFailed(
            "操作未完成，请检查参数、刷新当前状态或在本地面板查看详情".into(),
        )
    })?;

    Ok(ToolExecutionOutcome {
        is_mutating: spec.is_mutating,
        data,
    })
}

fn empty_schema() -> JsonValue {
    json!({ "type": "object", "properties": {}, "additionalProperties": false })
}

fn node_schema() -> JsonValue {
    json!({
        "type": "object",
        "properties": {
            "node_type": {
                "type": "string",
                "enum": ["hysteria2", "anytls", "ss", "socks", "vmess", "vless", "trojan", "tuic"],
                "default": "hysteria2",
                "description": "节点协议"
            },
            "tag": { "type": "string", "description": "唯一节点名称，1-64 个字符" },
            "server": { "type": "string", "description": "服务器域名、IPv4 或 IPv6" },
            "server_port": { "type": "integer", "minimum": 1, "maximum": 65535 },
            "username": { "type": "string", "description": "SOCKS5 用户名；与密码同时填写或同时留空" },
            "password": { "type": "string", "description": "hysteria2/anytls/ss/socks/trojan/tuic 的密码" },
            "uuid": { "type": "string", "description": "vmess/vless/tuic 的 UUID" },
            "alter_id": { "type": "integer", "minimum": 0, "maximum": 65535 },
            "sni": { "type": "string" },
            "cipher": { "type": "string", "description": "Shadowsocks method 或 VMess security" },
            "skip_cert_verify": { "type": "boolean", "default": false },
            "tls_enabled": { "type": "boolean" },
            "transport_type": { "type": "string", "enum": ["tcp", "ws", "http", "h2", "grpc"] },
            "transport_path": { "type": "string" },
            "transport_host": { "type": "string" },
            "grpc_service_name": { "type": "string" },
            "alpn": { "type": "array", "items": { "type": "string" } },
            "client_fingerprint": {
                "type": "string",
                "enum": ["chrome", "firefox", "edge", "safari", "360", "qq", "ios", "android", "random", "randomized"]
            },
            "reality_public_key": { "type": "string" },
            "reality_short_id": { "type": "string" },
            "flow": { "type": "string", "enum": ["xtls-rprx-vision"] },
            "packet_encoding": { "type": "string", "enum": ["packetaddr", "xudp"] },
            "tuic_congestion_control": { "type": "string", "enum": ["cubic", "new_reno", "bbr"] },
            "tuic_udp_relay_mode": { "type": "string", "enum": ["native", "quic"] },
            "tuic_zero_rtt": { "type": "boolean", "default": false },
            "obfs_type": { "type": "string", "enum": ["salamander", "gecko"] },
            "obfs_password": { "type": "string" },
            "detour": { "type": "string", "description": "可选前置中转节点 tag（用于链式落地 IP）" }
        },
        "required": ["tag", "server", "server_port"],
        "additionalProperties": false
    })
}

pub fn tools_catalog() -> JsonValue {
    let node = node_schema();
    json!([
        {
            "name": "get_status",
            "label": "读取运行状态",
            "description": "读取 Harbor 控制面与 sing-box 数据面的运行状态：是否运行、是否就绪、当前阶段、分流模式、优选策略、最高倍率、当前节点、节点数、运行时长和结构化告警。无副作用。",
            "inputSchema": empty_schema(),
            "isMutating": false,
            "requiresApproval": false
        },
        {
            "name": "get_version_info",
            "label": "检查系统版本",
            "description": "读取当前版本、GitHub 最新版本、检查状态、是否可更新及当前平台是否支持进程内升级。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "refresh": { "type": "boolean", "default": false, "description": "设为 true 时立即联网探测最新版本" }
                },
                "additionalProperties": false
            },
            "isMutating": false,
            "requiresApproval": false
        },
        {
            "name": "start_service",
            "label": "启动代理服务",
            "description": "启动已配置的 sing-box 透明代理数据面。",
            "inputSchema": empty_schema(),
            "isMutating": true,
            "requiresApproval": false
        },
        {
            "name": "stop_service",
            "label": "停止代理服务",
            "description": "停止 sing-box 透明代理数据面但保留配置。会中断代理连接，属于高危操作，调用时系统会自动弹出用户确认卡。",
            "inputSchema": empty_schema(),
            "isMutating": true,
            "requiresApproval": true
        },
        {
            "name": "list_subscriptions",
            "label": "查看订阅列表",
            "description": "列出订阅的 subscription_id、顺序、刷新状态、节点数和失败分类。",
            "inputSchema": empty_schema(),
            "isMutating": false,
            "requiresApproval": false
        },
        {
            "name": "add_subscriptions",
            "label": "添加远程订阅",
            "description": "按 scan_clash_verge 返回的 subscription_id 批量添加本机已配置的订阅。其他订阅请在本地面板录入。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "subscription_ids": {
                        "type": "array", "minItems": 1, "uniqueItems": true,
                        "items": { "type": "string", "pattern": "^[a-f0-9]{64}$" }
                    }
                },
                "required": ["subscription_ids"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": false
        },
        {
            "name": "delete_subscription",
            "label": "删除远程订阅",
            "description": "按 list_subscriptions 返回的 subscription_id 删除一条远程订阅。高危操作，系统会自动弹出确认卡。",
            "inputSchema": {
                "type": "object",
                "properties": { "subscription_id": { "type": "string", "minLength": 1 } },
                "required": ["subscription_id"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": true
        },
        {
            "name": "refresh_subscriptions",
            "label": "刷新全部订阅",
            "description": "立即联网拉取全部订阅并重建运行时配置；全部拉取失败时保留现有可用配置。",
            "inputSchema": empty_schema(),
            "isMutating": true,
            "requiresApproval": false
        },
        {
            "name": "scan_clash_verge",
            "label": "扫描本机 Clash Verge",
            "description": "只读扫描本机 clash-verge-rev 配置中的订阅列表并标记哪些已加入 Harbor。",
            "inputSchema": empty_schema(),
            "isMutating": false,
            "requiresApproval": false
        },
        {
            "name": "list_subscription_nodes",
            "label": "查看订阅节点明细",
            "description": "按 subscription_id 分组列出快照中的节点名称、协议及禁用状态。",
            "inputSchema": empty_schema(),
            "isMutating": false,
            "requiresApproval": false
        },
        {
            "name": "set_subscription_node_disabled",
            "label": "启用或禁用订阅节点",
            "description": "按 list_subscription_nodes 返回的 subscription_id 与节点名禁用或重新启用某个订阅节点。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "subscription_id": { "type": "string", "minLength": 1 },
                    "name": { "type": "string" },
                    "disabled": { "type": "boolean" }
                },
                "required": ["subscription_id", "name", "disabled"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": false
        },
        {
            "name": "list_nodes",
            "label": "查看可用节点池",
            "description": "列出当前平铺节点池（订阅节点 + 手动节点）的名称、协议、来源和当前选中项。",
            "inputSchema": empty_schema(),
            "isMutating": false,
            "requiresApproval": false
        },
        {
            "name": "list_manual_nodes",
            "label": "查看手动节点",
            "description": "列出所有手动添加的自建/独享节点（tag、服务器、端口、协议、前置跳板），不含密码。",
            "inputSchema": empty_schema(),
            "isMutating": false,
            "requiresApproval": false
        },
        {
            "name": "add_node",
            "label": "添加手动节点",
            "description": "添加一个结构化手动节点并自动校验热应用配置。",
            "inputSchema": node.clone(),
            "isMutating": true,
            "requiresApproval": false
        },
        {
            "name": "import_nodes",
            "label": "批量导入节点",
            "description": "单事务批量导入多个结构化手动节点，逐项返回成功与失败明细。",
            "inputSchema": {
                "type": "object",
                "properties": { "nodes": { "type": "array", "minItems": 1, "items": node } },
                "required": ["nodes"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": false
        },
        {
            "name": "delete_node",
            "label": "删除手动节点",
            "description": "按精确 tag 删除一个手动节点。高危操作，系统会自动弹出确认卡。",
            "inputSchema": {
                "type": "object",
                "properties": { "tag": { "type": "string" } },
                "required": ["tag"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": true
        },
        {
            "name": "switch_node",
            "label": "切换当前出口节点",
            "description": "在 manual 手动选择策略下立即切换当前默认代理出口节点（不重启内核）。若当前处于 fastest_* 自动优选模式，请先调 set_node_select 切回 manual 或直接切对应地区。",
            "inputSchema": {
                "type": "object",
                "properties": { "name": { "type": "string", "description": "来自 list_nodes 的精确节点名" } },
                "required": ["name"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": false
        },
        {
            "name": "set_node_select",
            "label": "设置节点优选策略",
            "description": "设置出口选择策略：manual 手动固定；fastest_hk/jp/tw/sg/us 在对应地区节点池中自动测速优选。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "select": {
                        "type": "string",
                        "enum": ["manual", "fastest_hk", "fastest_jp", "fastest_tw", "fastest_sg", "fastest_us"]
                    }
                },
                "required": ["select"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": false
        },
        {
            "name": "set_max_multiplier",
            "label": "设置节点倍率上限",
            "description": "设置自动优选时的节点最高倍率上限（如 \"1\"、\"2\"、\"6.5\"），传 null 表示不限倍率。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "max_multiplier": {
                        "type": ["string", "null"],
                        "pattern": "^[0-9]+(?:\\.[0-9]{1,3})?$"
                    }
                },
                "required": ["max_multiplier"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": false
        },
        {
            "name": "test_delay",
            "label": "测试节点延迟",
            "description": "测试单个节点或全部运行时节点的 HTTPS 延迟（毫秒，-1 表示超时不可达）。",
            "inputSchema": {
                "type": "object",
                "properties": { "name": { "type": "string", "description": "可选节点名；省略则并发测试全部节点" } },
                "additionalProperties": false
            },
            "isMutating": false,
            "requiresApproval": false
        },
        {
            "name": "set_route_mode",
            "label": "切换分流模式",
            "description": "切换分流模式：rule（国内与局域网直连 + 自定义规则 + 其余走代理）或 global（移除内置大陆分流，仅保留自定义规则与直连引导，其余全走代理）。",
            "inputSchema": {
                "type": "object",
                "properties": { "mode": { "type": "string", "enum": ["rule", "global"] } },
                "required": ["mode"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": false
        },
        {
            "name": "list_rules",
            "label": "查看自定义规则",
            "description": "列出所有自定义分流规则（index、条件、目标出口及是否因节点缺失处于熔断阻断态）。",
            "inputSchema": empty_schema(),
            "isMutating": false,
            "requiresApproval": false
        },
        {
            "name": "add_rule",
            "label": "添加自定义分流规则",
            "description": "添加一条自定义分流规则，target 可为 proxy、direct、reject 或具体节点 tag。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "field": {
                        "type": "string",
                        "enum": ["domain_suffix", "domain", "domain_keyword", "ip_cidr", "source_ip_cidr", "port", "port_range", "protocol", "process_name", "process_path"]
                    },
                    "value": { "type": "string" },
                    "target": { "type": "string" }
                },
                "required": ["field", "value", "target"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": false
        },
        {
            "name": "delete_rule",
            "label": "删除自定义规则",
            "description": "按 list_rules 返回的精确 index 与 rule_id 删除一条自定义规则。高危操作，系统会自动弹出确认卡。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "index": { "type": "integer", "minimum": 0 },
                    "rule_id": { "type": "string" }
                },
                "required": ["index", "rule_id"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": true
        },
        {
            "name": "get_traffic",
            "label": "读取纯代理实时流量",
            "description": "读取当前纯代理实时上传/下载速率、活跃代理连接数及本次运行累计代理上下行字节（已自动剔除直连与拦截流量）。",
            "inputSchema": empty_schema(),
            "isMutating": false,
            "requiresApproval": false
        },
        {
            "name": "list_connections",
            "label": "查看活跃连接",
            "description": "分页查看当前活跃连接的目标主机、端口、网络协议、出口节点链、命中规则及上下行字节。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "offset": { "type": "integer", "minimum": 0, "default": 0 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500, "default": 100 }
                },
                "additionalProperties": false
            },
            "isMutating": false,
            "requiresApproval": false
        },
        {
            "name": "test_connectivity",
            "label": "探测目标网址连通性",
            "description": "从 Harbor 主机向指定 http/https URL 发送 HEAD 连通性探测，返回耗时与 HTTP 状态码。",
            "inputSchema": {
                "type": "object",
                "properties": { "url": { "type": "string", "format": "uri" } },
                "required": ["url"],
                "additionalProperties": false
            },
            "isMutating": false,
            "requiresApproval": false
        },
        {
            "name": "get_scheduled_refresh",
            "label": "查看定时刷新设置",
            "description": "读取订阅每日定时刷新的开关状态、时刻列表、系统时区与下次执行时间。",
            "inputSchema": empty_schema(),
            "isMutating": false,
            "requiresApproval": false
        },
        {
            "name": "set_scheduled_refresh",
            "label": "修改定时刷新设置",
            "description": "更新订阅每日定时刷新开关与 HH:MM 时刻列表（按主机本地时区解释）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean" },
                    "times": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["enabled"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": false
        },
        {
            "name": "list_terminals",
            "label": "查看局域网设备与出口分配",
            "description": "列出局域网内已发现（DHCP 租约）或已备注的工位/终端设备（IP、名称、部门、备注、MAC、主机名）及其当前整机出口策略（pool 公共池 / direct 纯国内直连 / block_overseas 禁止出境 / dedicated 独享专线）。",
            "inputSchema": empty_schema(),
            "isMutating": false,
            "requiresApproval": false
        },
        {
            "name": "upsert_terminal",
            "label": "保存局域网设备档案",
            "description": "为指定局域网 IPv4 设备新建或更新工位名称、所属部门与备注说明（不重启内核）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "ip": { "type": "string", "description": "局域网 IPv4 地址，如 192.168.8.180" },
                    "name": { "type": "string", "description": "工位或设备名称，1-64 字符" },
                    "department": { "type": ["string", "null"], "description": "可选所属部门" },
                    "note": { "type": ["string", "null"], "description": "可选备注说明" }
                },
                "required": ["ip", "name"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": false
        },
        {
            "name": "assign_terminal",
            "label": "分配局域网设备出口策略",
            "description": "单事务原子切换某台局域网 IPv4 设备的整机路由出口策略：pool（走公共代理池）、direct（纯直连不出海）、block_overseas（阻断境外流量）、dedicated（锁定指定 target 独享节点）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "ip": { "type": "string", "description": "局域网 IPv4 地址" },
                    "mode": {
                        "type": "string",
                        "enum": ["pool", "direct", "block_overseas", "dedicated"]
                    },
                    "target": {
                        "type": ["string", "null"],
                        "description": "mode 为 dedicated 时必填的具体节点 tag"
                    }
                },
                "required": ["ip", "mode"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": false
        },
        {
            "name": "delete_terminal",
            "label": "删除局域网设备档案",
            "description": "删除指定局域网 IP 的已保存工位备注档案。高危操作，系统会自动弹出确认卡。",
            "inputSchema": {
                "type": "object",
                "properties": { "ip": { "type": "string" } },
                "required": ["ip"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": true
        },
        {
            "name": "list_access_ports",
            "label": "查看独立代理端口",
            "description": "列出所有多店铺/指纹浏览器专属局域网 Mixed 代理端口（HTTP + SOCKS5 同端口）：id、名称、监听端口、绑定出口节点、鉴权开关及是否处于防关联熔断阻断态。",
            "inputSchema": empty_schema(),
            "isMutating": false,
            "requiresApproval": false
        },
        {
            "name": "save_access_port",
            "label": "新建或修改独立代理端口",
            "description": "新建或更新一个绑定固定出口节点的局域网专属代理端口（供指纹浏览器或单应用配置）。若省略 port，系统会自动从 20101 起分配下一个空闲端口；编辑保留现有认证，新建默认无认证。需要配置账号密码时请引导用户在本地面板操作。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": ["string", "null"], "description": "更新已有端口时传其 id，新建时省略或传 null" },
                    "revision": { "type": ["string", "null"], "description": "更新时传 list_access_ports 返回的 revision，新建时省略" },
                    "name": { "type": "string", "description": "店铺或应用入口名称，1-64 字符" },
                    "port": { "type": ["integer", "null"], "minimum": 1024, "maximum": 65535, "description": "可选监听端口；省略则自动分配空闲端口（20101 起）" },
                    "outbound": { "type": "string", "description": "绑定的具体节点 tag、proxy 或 direct" }
                },
                "required": ["name", "outbound"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": true
        },
        {
            "name": "delete_access_port",
            "label": "删除独立代理端口",
            "description": "按 id 删除一个独立代理端口。高危操作，系统会自动弹出确认卡。",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string" }, "revision": { "type": "string" } },
                "required": ["id", "revision"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": true
        },
        {
            "name": "deploy_vps",
            "label": "一键部署远端 VPS",
            "description": "仅非 Windows 平台支持：通过 SSH 在远端 VPS 上自动部署 Hysteria2 节点并加入 Harbor。会修改远端服务器，高危操作，系统会自动弹出确认卡。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "ip": { "type": "string" },
                    "password": { "type": "string" }
                },
                "required": ["ip", "password"],
                "additionalProperties": false
            },
            "isMutating": true,
            "requiresApproval": true
        },
        {
            "name": "upgrade_harbor",
            "label": "在线升级 Harbor",
            "description": "仅 Linux/OpenWrt 支持：从 GitHub Release 下载校验最新版本并原地重启 Harbor。高危操作，系统会自动弹出确认卡。",
            "inputSchema": empty_schema(),
            "isMutating": true,
            "requiresApproval": true
        }
    ])
}

fn command_payload<T: Serialize>(result: CommandResult<T>) -> Result<JsonValue, String> {
    let reply = result.map_err(|error| error.to_string())?;
    Ok(json!({ "message": reply.message, "data": reply.data }))
}

fn response_data<T: Serialize>(response: CommandReply<T>) -> Result<JsonValue, String> {
    let data = response
        .data
        .ok_or_else(|| "读取接口未返回预期数据".to_string())?;
    serde_json::to_value(data).map_err(|err| format!("序列化响应失败: {err}"))
}

async fn clash_get(state: &Arc<AppState>, path: &str) -> Result<JsonValue, String> {
    let url = format!("{CLASH_API_BASE}{path}");
    let response = state
        .http_client
        .get(&url)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|err| format!("Clash API 请求失败: {err}"))?;
    response
        .json::<JsonValue>()
        .await
        .map_err(|err| format!("解析 Clash API 响应失败: {err}"))
}

async fn fetch_proxies(state: &Arc<AppState>) -> Result<JsonValue, String> {
    let payload = clash_get(state, "/proxies").await?;
    Ok(payload.get("proxies").cloned().unwrap_or(payload))
}

fn selector_view(proxies: &JsonValue) -> Option<(Vec<String>, Option<String>)> {
    let selector = proxies.get(SELECTOR_TAG)?;
    let all = selector
        .get("all")?
        .as_array()?
        .iter()
        .filter_map(|item| item.as_str().map(str::to_string))
        .collect();
    let now = selector
        .get("now")
        .and_then(JsonValue::as_str)
        .map(str::to_string);
    Some((all, now))
}

fn flat_node_pool(proxies: &JsonValue) -> Vec<String> {
    let Some(map) = proxies.as_object() else {
        return Vec::new();
    };
    let mut names: Vec<String> = map
        .iter()
        .filter(|(name, node)| {
            name.as_str() != SELECTOR_TAG
                && name.as_str() != "direct"
                && !matches!(
                    node.get("type").and_then(JsonValue::as_str),
                    Some("Selector") | Some("URLTest")
                )
        })
        .map(|(name, _)| name.clone())
        .collect();
    names.sort();
    names
}

/// AI output is persisted and sent to the provider. Never serialize an
/// AccessPortStatus or subscription command reply wholesale.
fn port_view(port: &crate::models::AccessPortStatus) -> JsonValue {
    json!({"id": port.id, "revision": port.revision, "name": port.name, "port": port.port, "outbound": port.outbound,
           "has_auth": port.has_auth, "blocked": port.blocked})
}

fn rule_id(raw: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(raw.as_bytes()))
}

async fn subscription_url(state: &AppState, args: &JsonValue) -> Result<String, String> {
    let id = args["subscription_id"].as_str().ok_or("需要订阅标识")?;
    state
        .config
        .read()
        .await
        .subs
        .iter()
        .find(|url| subscription_source_id(url) == id)
        .cloned()
        .ok_or_else(|| "订阅已变更，请重新查询".into())
}

fn resolve_import_ids(
    ids: &JsonValue,
    items: Vec<crate::models::VergeImportItem>,
) -> Result<Vec<String>, String> {
    let mut sources: HashMap<_, _> = items
        .into_iter()
        .map(|item| (subscription_source_id(&item.url), item.url))
        .collect();
    ids.as_array()
        .ok_or("需要订阅标识列表")?
        .iter()
        .map(|id| {
            id.as_str()
                .and_then(|key| sources.remove(key))
                .ok_or_else(|| "订阅已变更，请重新扫描".to_owned())
        })
        .collect()
}

async fn dispatch_tool(
    state: &Arc<AppState>,
    name: &str,
    args: &JsonValue,
) -> Result<JsonValue, String> {
    match name {
        "get_status" => tool_get_status(state).await,
        "get_version_info" => {
            let force_refresh = args
                .get("refresh")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            serde_json::to_value(
                crate::services::version::get_version_info_with_refresh(state, force_refresh).await,
            )
            .map_err(|err| format!("序列化版本信息失败: {err}"))
        }
        "start_service" => command_payload(commands::service::start_service(state.clone()).await),
        "stop_service" => command_payload(commands::service::stop_service(state.clone()).await),
        "list_subscriptions" => {
            let subscriptions: Vec<_> = commands::subs::get_subs(state.clone())
                .await
                .data
                .ok_or("缺少订阅状态")?
                .into_iter()
                .enumerate()
                .map(|(index, sub)| {
                    json!({
                        "subscription_id": subscription_source_id(&sub.url), "position": index + 1,
                        "success": sub.success, "state": sub.state, "node_count": sub.node_count,
                        "disabled_count": sub.disabled_count, "failure_kind": sub.failure_kind
                    })
                })
                .collect();
            Ok(json!({ "subscriptions": subscriptions }))
        }
        "add_subscriptions" => {
            let scan = commands::subs::get_verge_import(state.clone())
                .await
                .data
                .ok_or("缺少扫描结果")?;
            let urls = resolve_import_ids(&args["subscription_ids"], scan.items)?;
            command_payload(
                commands::subs::add_subs_batch(state.clone(), SubBatchRequest { urls }).await,
            )
        }
        "delete_subscription" => {
            let url = subscription_url(state, args).await?;
            command_payload(commands::subs::delete_sub(state.clone(), SubRequest { url }).await)
        }
        "refresh_subscriptions" => {
            let response = commands::subs::refresh_subs(state.clone())
                .await
                .map_err(|error| error.to_string())?;
            let r = response.data.ok_or("缺少刷新结果")?;
            Ok(
                json!({"refreshed": r.refreshed, "fetch_succeeded": r.fetch_succeeded, "report": r.report,
                      "runtime_updated": r.runtime_updated, "started": r.started, "reloaded": r.reloaded, "restarted": r.restarted}),
            )
        }
        "scan_clash_verge" => {
            let scan = commands::subs::get_verge_import(state.clone())
                .await
                .data
                .ok_or("缺少扫描结果")?;
            let items: Vec<_> = scan
                .items
                .iter()
                .enumerate()
                .map(|(i, item)| {
                    json!({
                        "subscription_id": subscription_source_id(&item.url), "position": i + 1,
                        "already_added": item.already_added
                    })
                })
                .collect();
            Ok(json!({"found": scan.found, "items": items}))
        }
        "list_subscription_nodes" => {
            let groups: Vec<_> = commands::subs::get_sub_nodes(state.clone())
                .await
                .data
                .ok_or("缺少订阅详情")?
                .into_iter()
                .map(|group| {
                    let nodes: Vec<_> = group.nodes.iter().map(|node| json!({
                        "name": node.name, "node_type": node.node_type, "disabled": node.disabled
                    })).collect();
                    json!({"subscription_id": subscription_source_id(&group.url), "nodes": nodes,
                           "stale_disabled": group.stale_disabled})
                })
                .collect();
            Ok(json!({ "subscriptions": groups }))
        }
        "set_subscription_node_disabled" => {
            let request = SetNodeDisabledRequest {
                sub: subscription_url(state, args).await?,
                name: args["name"].as_str().ok_or("需要节点名")?.to_owned(),
                disabled: args["disabled"].as_bool().ok_or("需要禁用状态")?,
            };
            command_payload(commands::subs::set_node_disabled(state.clone(), request).await)
        }
        "list_nodes" => tool_list_nodes(state).await,
        "list_manual_nodes" => {
            let nodes = response_data(commands::nodes::get_nodes(state.clone()).await)?;
            Ok(json!({ "nodes": nodes }))
        }
        "add_node" => {
            let request: NodeRequest = serde_json::from_value(args.clone())
                .map_err(|err| format!("Invalid params: {err}"))?;
            command_payload(commands::nodes::add_node(state.clone(), request).await)
        }
        "import_nodes" => {
            let request: BatchNodeRequest = serde_json::from_value(args.clone())
                .map_err(|err| format!("Invalid params: {err}"))?;
            if request.nodes.is_empty() {
                return Err("Invalid params: `nodes` 不能为空".to_string());
            }
            let reply = commands::nodes::import_nodes(state.clone(), request)
                .await
                .map_err(|err| err.to_string())?
                .data
                .ok_or("缺少导入结果")?;
            let failed: Vec<_> = reply
                .failed
                .iter()
                .map(|item| json!({"index": item.index}))
                .collect();
            Ok(json!({"data": {"added": reply.added, "failed": failed}}))
        }
        "delete_node" => {
            let tag = args
                .get("tag")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| "Invalid params: missing `tag`".to_string())?;
            command_payload(
                commands::nodes::delete_node(
                    state.clone(),
                    DeleteNodeRequest {
                        tag: tag.to_string(),
                    },
                )
                .await,
            )
        }
        "switch_node" => {
            let name = args
                .get("name")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| "Invalid params: missing `name`".to_string())?;
            let result = crate::services::proxy::switch_proxy(
                state,
                &LastProxy {
                    group: SELECTOR_TAG.to_string(),
                    name: name.to_string(),
                },
            )
            .await
            .map_err(|error| error.to_string())?;
            Ok(json!({
                "switched": name,
                "changed": result.changed,
                "persisted": result.persisted
            }))
        }
        "set_node_select" => {
            let select = args
                .get("select")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| "Invalid params: missing `select`".to_string())?;
            let response = commands::service::set_node_select(
                state.clone(),
                NodeSelectRequest {
                    node_select: select.to_string(),
                },
            )
            .await
            .map_err(|error| error.to_string())?;
            let result = response
                .data
                .as_ref()
                .ok_or_else(|| "读取接口未返回预期数据".to_string())?;
            let note = if result.fell_back_to_manual {
                crate::services::config::REGION_FALLBACK
            } else if result.changed {
                "已保存节点选择偏好"
            } else {
                "未变化"
            };
            let mut payload = response_data(response)?;
            payload["note"] = json!(note);
            Ok(payload)
        }
        "set_max_multiplier" => {
            let request: MaxMultiplierRequest = serde_json::from_value(args.clone())
                .map_err(|err| format!("Invalid params: {err}"))?;
            let response = commands::service::set_max_multiplier(state.clone(), request)
                .await
                .map_err(|error| error.to_string())?;
            let changed = response.data.as_ref().is_some_and(|data| data.changed);
            let mut payload = response_data(response)?;
            payload["note"] = json!(if changed {
                "已保存最高倍率偏好"
            } else {
                "未变化"
            });
            Ok(payload)
        }
        "test_delay" => tool_test_delay(state, args).await,
        "set_route_mode" => {
            let mode = args
                .get("mode")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| "Invalid params: missing `mode`".to_string())?;
            let route_mode = match mode {
                "rule" => RouteMode::Rule,
                "global" => RouteMode::Global,
                _ => return Err("Invalid params: `mode` 必须是 rule 或 global".to_string()),
            };
            let response =
                commands::service::set_route_mode(state.clone(), RouteModeRequest { route_mode })
                    .await
                    .map_err(|error| error.to_string())?;
            let changed = response.data.as_ref().is_some_and(|data| data.changed);
            let mut payload = response_data(response)?;
            payload["note"] = json!(if changed {
                "已更新分流模式"
            } else {
                "未变化"
            });
            Ok(payload)
        }
        "list_rules" => {
            let rules: Vec<_> = commands::rules::get_rules(state.clone())
                .await
                .data
                .ok_or("缺少规则")?
                .into_iter()
                .map(|rule| {
                    json!({
                        "index": rule.index, "rule_id": rule_id(&rule.raw), "field": rule.field,
                        "value": rule.value, "target": rule.target, "skipped": rule.skipped
                    })
                })
                .collect();
            Ok(json!({ "rules": rules }))
        }
        "add_rule" => {
            let request: RuleRequest = serde_json::from_value(args.clone())
                .map_err(|err| format!("Invalid params: {err}"))?;
            command_payload(commands::rules::add_rule(state.clone(), request).await)
        }
        "delete_rule" => {
            let index = serde_json::from_value::<usize>(args["index"].clone())
                .map_err(|_| "无效规则索引")?;
            let raw = state
                .config
                .read()
                .await
                .custom_rules
                .get(index)
                .filter(|raw| args["rule_id"] == rule_id(raw))
                .cloned()
                .ok_or("规则已变更")?;
            let request = DeleteRuleRequest { index, raw };
            command_payload(commands::rules::delete_rule(state.clone(), request).await)
        }
        "get_traffic" => tool_get_traffic(state).await,
        "list_connections" => tool_list_connections(state, args).await,
        "test_connectivity" => {
            let url = args
                .get("url")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| "Invalid params: missing `url`".to_string())?;
            Validator::subscription_url(url).map_err(|err| format!("Invalid params: {err}"))?;
            let response = commands::service::test_connectivity(
                state.clone(),
                commands::service::ConnectivityRequest {
                    url: url.to_string(),
                },
            )
            .await
            .data
            .ok_or_else(|| "读取接口未返回预期数据".to_string())?;
            Ok(json!({
                "success": response.success,
                "latency_ms": response.latency_ms,
                "http_status": response.http_status,
                "error_kind": response.error_kind,
                "note": "success 代表收到 HTTP 响应（含 4xx/5xx）"
            }))
        }
        "get_scheduled_refresh" => {
            response_data(commands::settings::get_scheduled_refresh(state.clone()).await)
        }
        "set_scheduled_refresh" => {
            let request: ScheduledRefreshRequest = serde_json::from_value(args.clone())
                .map_err(|err| format!("Invalid params: {err}"))?;
            command_payload(commands::settings::set_scheduled_refresh(state.clone(), request).await)
        }
        "list_terminals" => tool_list_terminals(state).await,
        "upsert_terminal" => {
            let request: UpsertTerminalRequest = serde_json::from_value(args.clone())
                .map_err(|err| format!("Invalid params: {err}"))?;
            commands::terminals::upsert_terminal(state.clone(), request)
                .await
                .map_err(|err| err.to_string())?;
            Ok(json!({"updated":true}))
        }
        "assign_terminal" => {
            let request: AssignTerminalRequest = serde_json::from_value(args.clone())
                .map_err(|err| format!("Invalid params: {err}"))?;
            command_payload(commands::terminals::assign_terminal(state.clone(), request).await)
        }
        "delete_terminal" => {
            let request: DeleteTerminalRequest = serde_json::from_value(args.clone())
                .map_err(|err| format!("Invalid params: {err}"))?;
            command_payload(commands::terminals::delete_terminal(state.clone(), request).await)
        }
        "list_access_ports" => {
            let ports: Vec<_> = commands::access_ports::get_access_ports(state.clone())
                .await
                .data
                .ok_or("缺少端口列表")?
                .iter()
                .map(port_view)
                .collect();
            Ok(json!({ "access_ports": ports }))
        }
        "save_access_port" => tool_save_access_port(state, args).await,
        "delete_access_port" => {
            let request: DeleteAccessPortRequest = serde_json::from_value(args.clone())
                .map_err(|err| format!("Invalid params: {err}"))?;
            command_payload(
                commands::access_ports::delete_access_port(state.clone(), request).await,
            )
        }
        "deploy_vps" => tool_deploy_vps(state, args).await,
        "upgrade_harbor" => tool_upgrade_harbor(state).await,
        other => Err(format!("Unknown tool: {other}")),
    }
}

async fn tool_get_status(state: &Arc<AppState>) -> Result<JsonValue, String> {
    let kernel = kernel_status(state).await;
    let config = runtime_config_status(state).await;
    let warnings = runtime_warnings(state).await;
    let warnings: Vec<_> = warnings
        .iter()
        .map(|w| json!({"code": w.code, "severity": w.severity}))
        .collect();

    let mut current_node = JsonValue::Null;
    let mut node_count = config.manual_node_count;
    if kernel.running && kernel.ready {
        if let Ok(proxies) = fetch_proxies(state).await {
            let pool = flat_node_pool(&proxies);
            if !pool.is_empty() {
                node_count = pool.len();
            }
            if let Some((_, now)) = selector_view(&proxies) {
                current_node = now.map(JsonValue::from).unwrap_or(JsonValue::Null);
            }
        }
    }

    Ok(json!({
        "running": kernel.running,
        "ready": kernel.ready,
        "phase": kernel.phase,
        "subscription_refresh": state.subscription_refresh.snapshot(),
        "initializing": state.initializing.load(Ordering::Relaxed),
        "route_mode": config.route_mode,
        "node_select": config.node_select,
        "requested_node_select": config.requested_node_select,
        "max_multiplier": config.max_multiplier.map(|value| value.as_config_value()),
        "multiplier_options": config
            .multiplier_options
            .into_iter()
            .map(|value| value.as_config_value())
            .collect::<Vec<_>>(),
        "platform": if cfg!(windows) { "windows" } else { "linux" },
        "vps_supported": crate::platform::vps_supported(),
        "upgrade_supported": crate::platform::upgrade_supported(),
        "current_node": current_node,
        "node_count": node_count,
        "uptime_secs": kernel.uptime_secs,
        "warnings": warnings,
    }))
}

async fn tool_list_nodes(state: &Arc<AppState>) -> Result<JsonValue, String> {
    let config = state.config.read().await.clone();
    let mut manual_types = HashMap::new();
    for raw in &config.nodes {
        if let Ok(node) = serde_json::from_str::<JsonValue>(raw) {
            if let (Some(tag), node_type) = (
                node.get("tag").and_then(JsonValue::as_str),
                node.get("type").and_then(JsonValue::as_str),
            ) {
                manual_types.insert(tag.to_string(), node_type.unwrap_or("unknown").to_string());
            }
        }
    }

    let kernel = kernel_status(state).await;
    if kernel.ready {
        if let Ok(proxies) = fetch_proxies(state).await {
            let pool = flat_node_pool(&proxies);
            if !pool.is_empty() {
                let now = selector_view(&proxies).and_then(|(_, now)| now);
                let nodes: Vec<JsonValue> = pool
                    .iter()
                    .map(|name| {
                        let node_type = proxies
                            .get(name)
                            .and_then(|node| node.get("type"))
                            .and_then(JsonValue::as_str)
                            .unwrap_or("unknown");
                        json!({
                            "name": name,
                            "type": manual_types.get(name).map(String::as_str).unwrap_or(node_type),
                            "source": if manual_types.contains_key(name) { "manual" } else { "subscription" },
                            "is_current": now.as_deref() == Some(name.as_str()),
                        })
                    })
                    .collect();
                return Ok(json!({ "running": true, "ready": true, "nodes": nodes }));
            }
        }
    }

    let nodes: Vec<JsonValue> = manual_types
        .iter()
        .map(|(tag, node_type)| {
            json!({
                "name": tag,
                "type": node_type,
                "source": "manual",
                "is_current": false,
            })
        })
        .collect();
    Ok(json!({
        "running": kernel.running,
        "ready": kernel.ready,
        "nodes": nodes,
        "note": "代理数据面尚未就绪，仅列出手动节点；订阅节点需就绪后可见"
    }))
}

async fn tool_test_delay(state: &Arc<AppState>, args: &JsonValue) -> Result<JsonValue, String> {
    if !kernel_status(state).await.ready {
        return Err("代理数据面尚未就绪，无法测速".to_string());
    }

    if let Some(name) = args.get("name").and_then(JsonValue::as_str) {
        let delay = fetch_delay(state, name).await;
        return Ok(json!({
            "delays": { name: delay },
            "note": "延迟单位毫秒；-1 表示超时或失败"
        }));
    }

    let proxies = fetch_proxies(state).await?;
    let all = flat_node_pool(&proxies);
    if all.is_empty() {
        return Err("节点池为空".to_string());
    }

    let results: Vec<(String, i64)> = stream::iter(all)
        .map(|name| async move {
            let delay = fetch_delay(state, &name).await;
            (name, delay)
        })
        .buffer_unordered(DELAY_CONCURRENCY)
        .collect()
        .await;

    let delays: serde_json::Map<String, JsonValue> = results
        .into_iter()
        .map(|(name, delay)| (name, json!(delay)))
        .collect();
    Ok(json!({
        "delays": JsonValue::Object(delays),
        "note": "延迟单位毫秒；-1 表示超时或失败"
    }))
}

async fn fetch_delay(state: &Arc<AppState>, name: &str) -> i64 {
    let url = format!(
        "{CLASH_API_BASE}/proxies/{}/delay?timeout={DELAY_TIMEOUT_MS}&url={DELAY_TEST_URL}",
        urlencoding::encode(name),
    );
    let response = state
        .http_client
        .get(&url)
        .timeout(DELAY_HTTP_TIMEOUT)
        .send()
        .await;
    match response {
        Ok(res) if res.status().is_success() => res
            .json::<JsonValue>()
            .await
            .ok()
            .and_then(|payload| payload.get("delay").and_then(JsonValue::as_i64))
            .filter(|delay| *delay > 0)
            .unwrap_or(-1),
        _ => -1,
    }
}

async fn tool_get_traffic(state: &Arc<AppState>) -> Result<JsonValue, String> {
    let kernel = kernel_status(state).await;
    let frame = state.proxy_traffic.snapshot();
    Ok(json!({
        "running": kernel.running,
        "ready": kernel.ready,
        "connected": frame.connected,
        "up": frame.up,
        "down": frame.down,
        "total_up": frame.up_total,
        "total_down": frame.down_total,
        "rate_unit": "bytes_per_second",
        "total_unit": "bytes",
        "scope": "proxy_only_excluding_direct_and_reject"
    }))
}

fn pagination_value(
    args: &JsonValue,
    key: &str,
    default: usize,
    min: usize,
    max: Option<usize>,
) -> Result<usize, String> {
    let Some(value) = args.get(key) else {
        return Ok(default);
    };
    let raw = value
        .as_u64()
        .ok_or_else(|| format!("Invalid params: `{key}` 必须是非负整数"))?;
    let value =
        usize::try_from(raw).map_err(|_| format!("Invalid params: `{key}` 超出支持范围"))?;
    if value < min || max.is_some_and(|max| value > max) {
        return Err(match max {
            Some(max) => format!("Invalid params: `{key}` 必须在 {min}..={max} 范围内"),
            None => format!("Invalid params: `{key}` 不能小于 {min}"),
        });
    }
    Ok(value)
}

async fn tool_list_connections(
    state: &Arc<AppState>,
    args: &JsonValue,
) -> Result<JsonValue, String> {
    if !kernel_status(state).await.ready {
        return Err("代理数据面尚未就绪，无可用活动连接".to_string());
    }
    let payload = clash_get(state, "/connections").await?;
    let connections = payload
        .get("connections")
        .and_then(JsonValue::as_array)
        .cloned()
        .unwrap_or_default();

    let offset = pagination_value(args, "offset", 0, 0, None)?;
    let limit = pagination_value(args, "limit", 100, 1, Some(500))?;
    let total_count = connections.len();
    let projected: Vec<JsonValue> = connections
        .iter()
        .skip(offset)
        .take(limit)
        .map(|connection| {
            let metadata = connection.get("metadata").cloned().unwrap_or(json!({}));
            let host = metadata
                .get("host")
                .and_then(JsonValue::as_str)
                .filter(|h| !h.is_empty())
                .or_else(|| metadata.get("destinationIP").and_then(JsonValue::as_str))
                .unwrap_or("");
            let chains = connection
                .get("chains")
                .and_then(JsonValue::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str())
                        .collect::<Vec<_>>()
                        .join(" → ")
                })
                .unwrap_or_default();
            let rule = match (
                connection.get("rule").and_then(JsonValue::as_str),
                connection.get("rulePayload").and_then(JsonValue::as_str),
            ) {
                (Some(r), Some(p)) => format!("{r} {p}"),
                (Some(r), None) => r.to_string(),
                _ => String::new(),
            };
            json!({
                "host": host,
                "port": metadata.get("destinationPort").cloned().unwrap_or(JsonValue::Null),
                "network": metadata.get("network").cloned().unwrap_or(JsonValue::Null),
                "outbound": chains,
                "rule": rule,
                "download": connection.get("download").cloned().unwrap_or(json!(0)),
                "upload": connection.get("upload").cloned().unwrap_or(json!(0)),
            })
        })
        .collect();

    Ok(json!({
        "download_total": payload.get("downloadTotal").cloned().unwrap_or(json!(0)),
        "upload_total": payload.get("uploadTotal").cloned().unwrap_or(json!(0)),
        "total_count": total_count,
        "offset": offset,
        "limit": limit,
        "count": projected.len(),
        "connections": projected,
        "next_offset": if offset.saturating_add(limit) < total_count {
            json!(offset.saturating_add(limit))
        } else {
            JsonValue::Null
        }
    }))
}

async fn tool_list_terminals(state: &Arc<AppState>) -> Result<JsonValue, String> {
    let summaries = commands::terminals::get_terminals(state.clone())
        .await
        .data
        .unwrap_or_default();
    let custom_rules = state.config.read().await.custom_rules.clone();

    let mut assignments: HashMap<Ipv4Addr, (&'static str, Option<String>)> = HashMap::new();
    for raw in &custom_rules {
        let Some(ipv4) = commands::terminals::extract_single_source_ipv4_rule(raw) else {
            continue;
        };
        if assignments.contains_key(&ipv4) {
            continue;
        }
        if let Ok(parsed) = serde_json::from_str::<JsonValue>(raw) {
            if parsed.get("action").and_then(JsonValue::as_str) == Some("reject") {
                assignments.insert(ipv4, ("block_overseas", None));
            } else if let Some(outbound) = parsed.get("outbound").and_then(JsonValue::as_str) {
                if outbound == "direct" {
                    assignments.insert(ipv4, ("direct", None));
                } else if outbound == "proxy" {
                    assignments.insert(ipv4, ("pool", None));
                } else {
                    assignments.insert(ipv4, ("dedicated", Some(outbound.to_string())));
                }
            }
        }
    }

    let items: Vec<JsonValue> = summaries
        .into_iter()
        .map(|t| {
            let (mode, target) =
                t.ip.parse::<Ipv4Addr>()
                    .ok()
                    .and_then(|ip| assignments.get(&ip).cloned())
                    .unwrap_or(("pool", None));
            json!({
                "ip": t.ip,
                "name": t.name,
                "department": t.department,
                "routing_mode": mode,
                "routing_target": target,
            })
        })
        .collect();

    Ok(json!({ "terminals": items }))
}

fn pick_next_free_access_port(used: &HashSet<u16>, panel_port: u16) -> Result<u16, String> {
    for candidate in 20101u16..=59999u16 {
        if candidate == panel_port || candidate == 6262 || used.contains(&candidate) {
            continue;
        }
        if std::net::TcpListener::bind(("127.0.0.1", candidate)).is_ok() {
            return Ok(candidate);
        }
    }
    Err("未找到可用空闲端口，请显式指定端口号".to_string())
}

async fn tool_save_access_port(
    state: &Arc<AppState>,
    args: &JsonValue,
) -> Result<JsonValue, String> {
    let id = args
        .get("id")
        .and_then(JsonValue::as_str)
        .map(str::to_string);
    let name = args
        .get("name")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "Invalid params: missing `name`".to_string())?
        .to_string();
    let outbound = args
        .get("outbound")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "Invalid params: missing `outbound`".to_string())?
        .to_string();
    let revision = args
        .get("revision")
        .and_then(JsonValue::as_str)
        .map(str::to_owned);
    if id.is_some() && revision.is_none() {
        return Err("编辑前请先查询端口并提供 revision".to_string());
    }
    let explicit_port = match args.get("port") {
        None | Some(JsonValue::Null) => None,
        Some(v) => {
            let p = v
                .as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .ok_or_else(|| "Invalid params: `port` 必须是 1024..=65535 的整数".to_string())?;
            Some(p)
        }
    };

    let port = match explicit_port {
        Some(p) => p,
        None => {
            let cfg = state.config.read().await;
            if let Some(existing_id) = id.as_deref() {
                if let Some(found) = cfg.access_ports.iter().find(|ap| ap.id == existing_id) {
                    found.port
                } else {
                    let used: HashSet<u16> = cfg.access_ports.iter().map(|ap| ap.port).collect();
                    pick_next_free_access_port(&used, cfg.port.unwrap_or(DEFAULT_PORT))?
                }
            } else {
                let used: HashSet<u16> = cfg.access_ports.iter().map(|ap| ap.port).collect();
                pick_next_free_access_port(&used, cfg.port.unwrap_or(DEFAULT_PORT))?
            }
        }
    };

    let saved = commands::access_ports::save_from_assistant(
        state.clone(),
        SaveAccessPortRequest {
            revision,
            id,
            name,
            port,
            outbound,
            username: None,
            password: None,
        },
    )
    .await
    .map_err(|err| err.to_string())?
    .data
    .ok_or("缺少端口状态")?;
    Ok(json!({"data": port_view(&saved)}))
}

async fn tool_deploy_vps(state: &Arc<AppState>, args: &JsonValue) -> Result<JsonValue, String> {
    let ip = args
        .get("ip")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "Invalid params: missing `ip`".to_string())?;
    let password = args
        .get("password")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "Invalid params: missing `password`".to_string())?;

    #[cfg(not(windows))]
    {
        command_payload(
            commands::vps::deploy_vps(
                state.clone(),
                VpsDeployRequest {
                    ip: ip.to_string(),
                    password: password.to_string(),
                },
            )
            .await,
        )
    }

    #[cfg(windows)]
    {
        let _ = (state, ip, password);
        Err("当前平台不支持 VPS 一键部署".to_string())
    }
}

async fn tool_upgrade_harbor(state: &Arc<AppState>) -> Result<JsonValue, String> {
    #[cfg(not(windows))]
    {
        let result = crate::services::version::upgrade_binary(state)
            .await
            .map_err(|err| format!("升级失败: {err}"))?;
        Ok(if result == "Already up to date" {
            json!({ "upgraded": false, "message": result })
        } else {
            json!({
                "upgraded": true,
                "version": result,
                "note": "新版本已安装，Harbor 即将重启切换"
            })
        })
    }

    #[cfg(windows)]
    {
        let _ = state;
        Err("Windows 不支持进程内升级，请下载安装包退出后覆盖安装".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Config;
    use crate::test_support::isolated_stopped_state;

    #[tokio::test]
    async fn private_fields_stay_local_and_port_edits_preserve_credentials() {
        let config = Config {
            subs: vec!["https://fixture.invalid/path?token=sub-canary".into()],
            access_ports: vec![crate::models::AccessPortConfig {
                revision: None,
                id: "entry".into(),
                name: "A".into(),
                port: 21001,
                outbound: "proxy".into(),
                username: Some("private-user".into()),
                password: Some("private-password".into()),
            }],
            ..Default::default()
        };
        let (_root, state) = isolated_stopped_state(config);
        let subs = execute_tool_call(&state, "list_subscriptions", &json!({}), false)
            .await
            .unwrap();
        let item = &subs.data["subscriptions"][0];
        assert_eq!(item["position"], 1);
        let id = item["subscription_id"].as_str().unwrap();
        assert_eq!(
            subscription_url(&state, item).await.unwrap(),
            state.config.read().await.subs[0]
        );
        assert!(!subs.data.to_string().contains("fixture.invalid"));
        let nodes = execute_tool_call(&state, "list_subscription_nodes", &json!({}), false)
            .await
            .unwrap();
        assert!(!nodes.data.to_string().contains("sub-canary"));
        assert_eq!(nodes.data["subscriptions"][0]["subscription_id"], id);
        let listed = execute_tool_call(&state, "list_access_ports", &json!({}), false)
            .await
            .unwrap();
        let args = json!({"id":"entry","revision":listed.data["access_ports"][0]["revision"],"name":"renamed","outbound":"proxy"});
        let saved = execute_tool_call(&state, "save_access_port", &args, true)
            .await
            .unwrap();
        for info in [&listed.data["access_ports"][0], &saved.data["data"]] {
            assert_eq!(info["has_auth"], true);
            assert!(info.get("username").is_none() && info.get("password").is_none());
            assert!(!info.to_string().contains("private-"));
        }
        let entry = state.config.read().await.access_ports[0].clone();
        assert_eq!(entry.name, "renamed");
        assert_eq!(entry.port, 21001);
        assert_eq!(entry.username.as_deref(), Some("private-user"));
        assert_eq!(entry.password.as_deref(), Some("private-password"));
        let mut bad = args;
        bad["password"] = json!("private-password");
        let error = execute_tool_call(&state, "save_access_port", &bad, true)
            .await
            .unwrap_err();
        assert!(!error.message().contains("private-password"));
        assert!(matches!(error, ToolExecutionError::InvalidArguments(_)));
    }

    #[test]
    fn local_import_requires_current_ids_and_never_accepts_urls() {
        let url = "https://fixture.invalid/?token=local-only";
        let item = || crate::models::VergeImportItem {
            name: None,
            url: url.into(),
            already_added: false,
        };
        let id = subscription_source_id(url);
        let schema = &specs().unwrap()["add_subscriptions"].validator;
        assert!(!schema.is_valid(&json!({"urls": [url]})));
        assert!(schema.is_valid(&json!({"subscription_ids": [id]})));
        assert_eq!(
            resolve_import_ids(&json!([id]), vec![item()]).unwrap(),
            vec![url]
        );
        assert!(resolve_import_ids(&json!([id, "stale"]), vec![item()]).is_err());
    }

    #[tokio::test]
    async fn accepted_tool_write_finishes_once_after_callback_disconnects() {
        let (_root, state) = isolated_stopped_state(Config::default());
        let revision = state.data_revision.load(Ordering::Relaxed);
        let transaction = state.config_update.lock().await;
        let args = json!({"enabled":true, "times":["04:32"]});
        let mut callback = Box::pin(execute_tool_call(
            &state,
            "set_scheduled_refresh",
            &args,
            false,
        ));
        assert!(futures::poll!(&mut callback).is_pending());
        drop(callback);
        state.lifecycle.shutdown();
        assert!(futures::poll!(Box::pin(state.lifecycle.wait_for_mutations())).is_pending());
        drop(transaction);
        tokio::time::timeout(Duration::from_secs(3), state.lifecycle.wait_for_mutations())
            .await
            .unwrap();
        assert!(state.stable_config.read().await.scheduled_refresh.enabled);
        assert!(state.config_path.exists());
        assert_eq!(state.data_revision.load(Ordering::Relaxed), revision + 1);
    }

    #[tokio::test]
    async fn ai_and_panel_writes_share_shutdown_and_upgrade_admission() {
        use tower::ServiceExt;
        for closing in [true, false] {
            let (_root, state) = isolated_stopped_state(Config::default());
            let _pause = if closing {
                state.lifecycle.shutdown();
                None
            } else {
                Some(state.quiesce_for_upgrade().await.unwrap())
            };
            let schedule = json!({"enabled":true, "times":["04:32"]});
            let revision = state.data_revision.load(Ordering::Relaxed);
            let reply = crate::router::build_router(state.clone())
                .oneshot(crate::test_support::json_request(
                    "POST",
                    "/api/scheduled-refresh",
                    schedule.clone(),
                ))
                .await
                .unwrap();
            assert_eq!(reply.status(), 503);
            let outcome =
                execute_tool_call(&state, "set_scheduled_refresh", &schedule, false).await;
            assert!(matches!(outcome, Err(ToolExecutionError::Unavailable)));
            assert!(!state.config_path.exists());
            assert_eq!(state.data_revision.load(Ordering::Relaxed), revision);
            assert!(
                execute_tool_call(&state, "get_scheduled_refresh", &json!({}), false)
                    .await
                    .is_ok()
            );
        }
    }

    #[test]
    fn tool_catalog_schemas_compile_and_approval_gates_match() {
        let map = specs().expect("all tool JSON schemas must compile");
        assert!(map.len() >= 38);
        let mut destructive: Vec<&str> = map
            .iter()
            .filter(|(_, s)| s.requires_approval)
            .map(|(k, _)| k.as_str())
            .collect();
        destructive.sort_unstable();
        let mut expected = DESTRUCTIVE_TOOLS.to_vec();
        expected.sort_unstable();
        assert_eq!(destructive, expected);
    }

    #[tokio::test]
    async fn destructive_tools_reject_unapproved_execution_and_pure_proxy_traffic_reads_hub() {
        let (_root, state) = isolated_stopped_state(Config::default());
        state.initializing.store(false, Ordering::Relaxed);

        for tool_name in DESTRUCTIVE_TOOLS {
            let args = match *tool_name {
                "delete_subscription" => json!({"subscription_id": "test-id"}),
                "delete_node" => json!({"tag": "node-1"}),
                "save_access_port" => json!({"name":"entry","outbound":"proxy"}),
                "delete_access_port" => json!({"id": "ap-20101", "revision":"ap-20101"}),
                "delete_rule" => json!({"index": 0, "rule_id": "test"}),
                "delete_terminal" => json!({"ip": "192.168.1.20"}),
                "deploy_vps" => json!({"ip": "203.0.113.10", "password": "pw"}),
                _ => json!({}),
            };
            let err = execute_tool_call(&state, tool_name, &args, false)
                .await
                .unwrap_err();
            assert!(
                matches!(err, ToolExecutionError::ApprovalRequired(_)),
                "tool {tool_name} must require explicit human approval"
            );
        }

        state
            .proxy_traffic
            .publish(1024, 4096, 10_000, 80_000, true);
        let traffic = execute_tool_call(&state, "get_traffic", &json!({}), false)
            .await
            .unwrap();
        assert!(!traffic.is_mutating);
        assert_eq!(traffic.data["up"], 1024);
        assert_eq!(traffic.data["down"], 4096);
        assert_eq!(traffic.data["total_down"], 80_000);
        assert_eq!(traffic.data["connected"], true);

        // Terminal tools work without human approval for upsert, require approval for delete
        let saved = execute_tool_call(
            &state,
            "upsert_terminal",
            &json!({"ip": "192.168.8.88", "name": "设计部主机", "department": "设计部"}),
            false,
        )
        .await
        .unwrap();
        assert!(saved.is_mutating);

        let listed = execute_tool_call(&state, "list_terminals", &json!({}), false)
            .await
            .unwrap();
        assert_eq!(listed.data["terminals"][0]["name"], "设计部主机");
        assert_eq!(listed.data["terminals"][0]["routing_mode"], "pool");

        let deleted = execute_tool_call(
            &state,
            "delete_terminal",
            &json!({"ip": "192.168.8.88"}),
            true,
        )
        .await
        .unwrap();
        assert!(deleted.is_mutating);
    }
}
