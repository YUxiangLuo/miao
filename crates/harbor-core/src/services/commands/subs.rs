use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::{
    command_error, success, success_no_data, CommandErrorKind, CommandReply, CommandResult,
};
use crate::models::{
    DisabledNode, SetNodeDisabledRequest, SubBatchRequest, SubBatchResult, SubNodeInfo,
    SubNodesInfo, SubRequest, SubStatus, SubscriptionState, VergeImportItem, VergeImportResult,
};
use crate::services::config::{
    apply_disabled_nodes, collect_manual_outbounds, edit_subscriptions, read_sub_nodes_snapshot,
    refresh_subscriptions_foreground, subscription_source_id, ConfigMutationError, RuntimeUpdate,
    SubNodesReadModel,
};
use crate::services::subscription::is_informational_subscription_node;
use crate::services::verge;
use crate::state::AppState;
use crate::validation::Validator;

fn live_snapshot_nodes(
    snapshot: &SubNodesReadModel,
) -> impl Iterator<Item = (&str, &str, &serde_json::Value)> {
    snapshot
        .source_ids
        .iter()
        .zip(snapshot.node_names.iter())
        .enumerate()
        .filter_map(|(index, (source_id, name))| {
            let outbound = snapshot.outbounds.get(index)?;
            (!is_informational_subscription_node(name, outbound)).then_some((
                source_id.as_str(),
                name.as_str(),
                outbound,
            ))
        })
}

fn build_sub_node_info(name: &str, outbound: &serde_json::Value, disabled: bool) -> SubNodeInfo {
    let str_field = |key: &str| {
        outbound
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
    };
    SubNodeInfo {
        name: name.to_string(),
        server: str_field("server").to_string(),
        server_port: outbound
            .get("server_port")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_default() as u16,
        node_type: str_field("type").to_string(),
        disabled,
    }
}

pub async fn get_subs(state: Arc<AppState>) -> CommandReply<Vec<SubStatus>> {
    // 快照磁盘读先于一切锁：本入口是面板轮询热点，不把 IO 关进临界区
    let snapshot = read_sub_nodes_snapshot(&state).await;
    let config = state.config.read().await;
    let status_map = state.sub_status.lock().await;
    // disabled_count 用生效口径：只统计匹配当前快照节点的条目；
    // 失配条目（如机场的「剩余流量」信息节点改名后）不产生效果，不应计入

    let source_by_url: HashMap<&str, String> = config
        .subs
        .iter()
        .map(|url| (url.as_str(), subscription_source_id(url)))
        .collect();
    let mut disabled_counts: HashMap<&str, usize> = HashMap::new();
    for entry in &config.disabled_nodes {
        if source_by_url
            .get(entry.sub.as_str())
            .and_then(|source| snapshot.as_ref()?.live_names.get(source))
            .is_some_and(|names| names.contains(&entry.name))
        {
            *disabled_counts.entry(&entry.sub).or_default() += 1;
        }
    }
    let subs_with_status: Vec<SubStatus> = config
        .subs
        .iter()
        .map(|url| {
            let mut status = status_map.get(url).cloned().unwrap_or(SubStatus {
                url: url.clone(),
                success: false,
                node_count: 0,
                disabled_count: 0,
                state: SubscriptionState::Pending,
                failure_kind: None,
                error: None,
            });
            status.disabled_count = disabled_counts.get(url.as_str()).copied().unwrap_or(0);
            status
        })
        .collect();

    success("Subscriptions loaded", subs_with_status)
}

/// 订阅详情弹窗的数据源：按订阅分组列出节点（含禁用标记）。
/// 纯读路径：数据来自 sub-nodes.json 快照，零网络；快照缺失的订阅返回空列表。
pub async fn get_sub_nodes(state: Arc<AppState>) -> CommandReply<Vec<SubNodesInfo>> {
    let config = state.config.read().await;
    let snapshot = read_sub_nodes_snapshot(&state).await;

    let disabled_keys: HashSet<(String, &str)> = config
        .disabled_nodes
        .iter()
        .map(|entry| (subscription_source_id(&entry.sub), entry.name.as_str()))
        .collect();

    let groups = config
        .subs
        .iter()
        .map(|url| {
            let source_id = subscription_source_id(url);
            let nodes: Vec<SubNodeInfo> = snapshot
                .as_ref()
                .map(|snap| {
                    live_snapshot_nodes(snap)
                        .filter(|(entry_source, _, _)| *entry_source == source_id)
                        .map(|(_, name, outbound)| {
                            let is_disabled = disabled_keys.contains(&(source_id.clone(), name));
                            build_sub_node_info(name, outbound, is_disabled)
                        })
                        .collect()
                })
                .unwrap_or_default();
            // 失配的禁用条目：存在禁用记录但当前快照里已没有同名节点
            let stale_disabled = config
                .disabled_nodes
                .iter()
                .filter(|entry| subscription_source_id(&entry.sub) == source_id)
                .filter(|entry| !nodes.iter().any(|node| node.name == entry.name))
                .map(|entry| entry.name.clone())
                .collect();
            SubNodesInfo {
                url: url.clone(),
                nodes,
                stale_disabled,
            }
        })
        .collect();

    success("Subscription nodes loaded", groups)
}

/// The node snapshot and the disabled set must come from the same transaction.
/// Re-enabling a renamed or removed node may still clear a stale entry.
pub async fn set_node_disabled(state: Arc<AppState>, req: SetNodeDisabledRequest) -> CommandResult {
    super::ensure_initialized(&state)?;

    let result = apply_disabled_nodes(&state, async |config| {
        if !config.subs.contains(&req.sub) {
            return Err("订阅不存在".to_string());
        }
        let target = DisabledNode {
            sub: req.sub.clone(),
            name: req.name.clone(),
        };
        if !req.disabled {
            config.disabled_nodes.retain(|entry| entry != &target);
            return Ok(());
        }
        let snapshot = read_sub_nodes_snapshot(&state)
            .await
            .filter(|snapshot| snapshot.matches_subs(&config.subs))
            .ok_or_else(|| "订阅节点尚未获取，无法设置禁用".to_string())?;
        let source_id = subscription_source_id(&req.sub);
        if !snapshot
            .live_names
            .get(&source_id)
            .is_some_and(|names| names.contains(&req.name))
        {
            return Err("订阅中不存在该节点".to_string());
        }
        if !config.disabled_nodes.contains(&target) {
            config.disabled_nodes.push(target);
        }
        let disabled: HashSet<_> = config
            .disabled_nodes
            .iter()
            .map(|entry| (subscription_source_id(&entry.sub), entry.name.as_str()))
            .collect();
        let has_subscription_node = live_snapshot_nodes(&snapshot)
            .any(|(source, name, _)| !disabled.contains(&(source.to_owned(), name)));
        if !has_subscription_node && collect_manual_outbounds(config).0.is_empty() {
            return Err("不能禁用全部节点".to_string());
        }
        Ok(())
    })
    .await;

    match result {
        Ok(update) => {
            let message = match (update.updated(), req.disabled) {
                (true, true) => "节点已禁用",
                (true, false) => "节点已启用",
                (false, _) => "节点状态未变化",
            };
            Ok(success_no_data(message))
        }
        Err(error) => Err(subscription_error(error, CommandErrorKind::InvalidInput)),
    }
}

pub async fn add_sub(state: Arc<AppState>, req: SubRequest) -> CommandResult {
    super::ensure_initialized(&state)?;

    if let Err(e) = Validator::subscription_url(&req.url) {
        return Err(command_error(CommandErrorKind::InvalidInput, e));
    }

    edit_subscriptions(&state, |subs| {
        if subs.contains(&req.url) {
            return Err("Subscription already exists".to_string());
        }
        subs.push(req.url);
        Ok(())
    })
    .await
    .map_err(|error| subscription_error(error, CommandErrorKind::InvalidInput))?;
    Ok(success_no_data("Subscription added"))
}

/// 扫描本机 clash-verge-rev 的订阅（只读）。未安装/无 remote 订阅时 found=false。
pub async fn get_verge_import(state: Arc<AppState>) -> CommandReply<VergeImportResult> {
    let subs = verge::scan().await.unwrap_or_default();
    let config = state.config.read().await;
    let items: Vec<VergeImportItem> = subs
        .into_iter()
        .map(|sub| VergeImportItem {
            already_added: config.subs.contains(&sub.url),
            name: sub.name,
            url: sub.url,
        })
        .collect();
    success(
        "Clash Verge subscriptions scanned",
        VergeImportResult {
            found: !items.is_empty(),
            items,
        },
    )
}

/// 批量添加订阅：与逐条调 add_sub 不同，全部 URL 在一次配置事务内提交，
/// 只触发一次生成/校验/热重载。已存在或批内重复的跳过并计数。
pub async fn add_subs_batch(
    state: Arc<AppState>,
    req: SubBatchRequest,
) -> CommandResult<SubBatchResult> {
    super::ensure_initialized(&state)?;

    let mut urls: Vec<String> = Vec::with_capacity(req.urls.len());
    for raw in &req.urls {
        let url = raw.trim().to_string();
        if let Err(e) = Validator::subscription_url(&url) {
            return Err(command_error(CommandErrorKind::InvalidInput, e));
        }
        if !urls.contains(&url) {
            urls.push(url);
        }
    }

    let (result, _, _) = edit_subscriptions(&state, |subs| {
        let mut added = 0;
        let mut skipped = 0;
        for url in urls {
            if subs.contains(&url) {
                skipped += 1;
            } else {
                subs.push(url);
                added += 1;
            }
        }
        Ok(SubBatchResult { added, skipped })
    })
    .await
    .map_err(|error| subscription_error(error, CommandErrorKind::InvalidInput))?;
    Ok(success(
        if result.added == 0 {
            "No new subscriptions to add"
        } else {
            "Subscriptions added"
        },
        result,
    ))
}

pub async fn delete_sub(state: Arc<AppState>, req: SubRequest) -> CommandResult {
    super::ensure_initialized(&state)?;

    edit_subscriptions(&state, |subs| {
        let previous = subs.len();
        subs.retain(|url| url != &req.url);
        if previous == subs.len() {
            return Err("Subscription not found".to_string());
        }
        Ok(())
    })
    .await
    .map_err(|error| subscription_error(error, CommandErrorKind::NotFound))?;
    Ok(success_no_data("Subscription deleted"))
}

#[derive(Debug, serde::Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SubscriptionRefreshResult {
    /// Compatibility alias for existing MCP consumers. It now carries the
    /// truthful fetch result instead of being unconditionally true.
    pub refreshed: bool,
    pub fetch_succeeded: bool,
    pub report: crate::models::SubscriptionFetchReport,
    pub runtime_updated: bool,
    pub started: bool,
    pub reloaded: bool,
    pub restarted: bool,
    pub warning: Option<String>,
}

pub async fn refresh_subs(state: Arc<AppState>) -> CommandResult<SubscriptionRefreshResult> {
    super::ensure_initialized(&state)?;
    if state.config.read().await.subs.is_empty() {
        return Err(command_error(
            CommandErrorKind::InvalidInput,
            "没有配置订阅，无可刷新",
        ));
    }

    let outcome = refresh_subscriptions_foreground(&state)
        .await
        .map_err(|error| subscription_error(error, CommandErrorKind::InvalidInput))?;
    let update = outcome.runtime_update;
    let warning = state.config_warning.lock().await.clone();
    let message = match (outcome.fetch_succeeded, update.updated()) {
        (true, true) => "Subscriptions fetched and runtime updated",
        (true, false) => "Subscriptions fetched",
        (false, true) => "Subscription fetch failed; activated local fallback",
        (false, false) => "Subscription fetch failed; runtime not updated",
    };
    Ok(success(
        message,
        SubscriptionRefreshResult {
            refreshed: outcome.fetch_succeeded,
            fetch_succeeded: outcome.fetch_succeeded,
            report: outcome.report,
            runtime_updated: update.updated(),
            started: update == RuntimeUpdate::Started,
            reloaded: update == RuntimeUpdate::Reloaded,
            restarted: update == RuntimeUpdate::Restarted,
            warning,
        },
    ))
}

fn subscription_error(
    error: ConfigMutationError,
    rejected: CommandErrorKind,
) -> super::CommandError {
    let status = match &error {
        ConfigMutationError::Rejected(_) => rejected,
        ConfigMutationError::Superseded => CommandErrorKind::Conflict,
        ConfigMutationError::Apply(_) => CommandErrorKind::Internal,
    };
    command_error(status, error)
}
