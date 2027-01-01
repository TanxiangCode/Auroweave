//! 本机连接时间线与本地操作归因（内存 30 分钟短期摘要，零公网流量）
//!
//! 记录换网/唤醒、内核实例变更、分组切换、按组/按节点连接清理及 WebSocket 诊断事件，
//! 供 WebSocket 长连接诊断在出现 1006 / 中途断线时核对是否由本机操作或实例重启引起。

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// 默认保留窗口：30 分钟
pub const DEFAULT_RETENTION_MS: i64 = 30 * 60 * 1000;
/// 内存上限：防止高频事件无限增长
const MAX_TIMELINE_EVENTS: usize = 512;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TimelineEventKind {
    KernelLifecycle,
    NetworkChange,
    GroupSwitch,
    ConnectionCleanup,
    WsDiagRun,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimelineEvent {
    pub id: u64,
    pub timestamp_ms: i64,
    pub kernel_instance: u64,
    pub kind: TimelineEventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_connection_ids: Vec<String>,
    pub detail: String,
}

struct TimelineState {
    events: VecDeque<TimelineEvent>,
}

static TIMELINE: OnceLock<Mutex<TimelineState>> = OnceLock::new();
static NEXT_EVENT_ID: AtomicU64 = AtomicU64::new(1);
static KERNEL_INSTANCE: AtomicU64 = AtomicU64::new(1);

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn store() -> &'static Mutex<TimelineState> {
    TIMELINE.get_or_init(|| {
        Mutex::new(TimelineState {
            events: VecDeque::with_capacity(64),
        })
    })
}

pub fn current_kernel_instance() -> u64 {
    KERNEL_INSTANCE.load(Ordering::Acquire)
}

fn push_event_at(mut event: TimelineEvent, retention_ms: i64) {
    let mut state = store().lock().unwrap_or_else(|e| e.into_inner());
    let cutoff = event.timestamp_ms.saturating_sub(retention_ms);
    while let Some(front) = state.events.front() {
        if front.timestamp_ms < cutoff || state.events.len() >= MAX_TIMELINE_EVENTS {
            state.events.pop_front();
        } else {
            break;
        }
    }
    if event.id == 0 {
        event.id = NEXT_EVENT_ID.fetch_add(1, Ordering::Relaxed);
    }
    state.events.push_back(event);
}

fn push_event(event: TimelineEvent) {
    push_event_at(event, DEFAULT_RETENTION_MS);
}

/// 内核实例发生变更（重启/重载/端口重建）时递增实例代次并记录
pub fn record_kernel_instance_change(reason: &str) -> u64 {
    let next = KERNEL_INSTANCE.fetch_add(1, Ordering::AcqRel) + 1;
    push_event(TimelineEvent {
        id: 0,
        timestamp_ms: now_ms(),
        kernel_instance: next,
        kind: TimelineEventKind::KernelLifecycle,
        group_tag: None,
        from_node: None,
        to_node: None,
        cleanup_policy: None,
        affected_connection_ids: Vec::new(),
        detail: format!("内核实例切换至 #{next}（{reason}）"),
    });
    next
}

/// 记录网络路由变化或设备休眠唤醒
pub fn record_network_change(epoch: u64, detail: &str) {
    push_event(TimelineEvent {
        id: 0,
        timestamp_ms: now_ms(),
        kernel_instance: current_kernel_instance(),
        kind: TimelineEventKind::NetworkChange,
        group_tag: None,
        from_node: None,
        to_node: None,
        cleanup_policy: None,
        affected_connection_ids: Vec::new(),
        detail: format!("网络代次 #{epoch}：{detail}"),
    });
}

/// 记录策略组切换
pub fn record_group_switch(group_tag: &str, from_node: &str, to_node: &str, cleanup_policy: &str) {
    push_event(TimelineEvent {
        id: 0,
        timestamp_ms: now_ms(),
        kernel_instance: current_kernel_instance(),
        kind: TimelineEventKind::GroupSwitch,
        group_tag: Some(group_tag.to_string()),
        from_node: Some(from_node.to_string()),
        to_node: Some(to_node.to_string()),
        cleanup_policy: Some(cleanup_policy.to_string()),
        affected_connection_ids: Vec::new(),
        detail: format!("分组 [{group_tag}] 切换出口：{from_node} → {to_node}（清理策略：{cleanup_policy}）"),
    });
}

/// 记录按组/按节点连接清理及命中的连接 ID
pub fn record_connection_cleanup(
    group_tag: &str,
    from_node: &str,
    cleanup_policy: &str,
    affected_ids: Vec<String>,
    detail: String,
) {
    let truncated_ids: Vec<String> = affected_ids.into_iter().take(64).collect();
    push_event(TimelineEvent {
        id: 0,
        timestamp_ms: now_ms(),
        kernel_instance: current_kernel_instance(),
        kind: TimelineEventKind::ConnectionCleanup,
        group_tag: Some(group_tag.to_string()),
        from_node: Some(from_node.to_string()),
        to_node: None,
        cleanup_policy: Some(cleanup_policy.to_string()),
        affected_connection_ids: truncated_ids,
        detail,
    });
}

/// 记录一次 WebSocket 诊断执行摘要
pub fn record_ws_diag_run(group_tag: Option<&str>, node_tag: &str, detail: String) {
    push_event(TimelineEvent {
        id: 0,
        timestamp_ms: now_ms(),
        kernel_instance: current_kernel_instance(),
        kind: TimelineEventKind::WsDiagRun,
        group_tag: group_tag.map(str::to_string),
        from_node: Some(node_tag.to_string()),
        to_node: None,
        cleanup_policy: None,
        affected_connection_ids: Vec::new(),
        detail,
    });
}

/// 查询最近 `window_ms` 内的时间线事件（按时间倒序，最新在前）
pub fn recent_events(window_ms: i64) -> Vec<TimelineEvent> {
    let now = now_ms();
    let cutoff = now.saturating_sub(window_ms.max(1_000));
    let mut state = store().lock().unwrap_or_else(|e| e.into_inner());
    let expire_cutoff = now.saturating_sub(DEFAULT_RETENTION_MS);
    while let Some(front) = state.events.front() {
        if front.timestamp_ms < expire_cutoff {
            state.events.pop_front();
        } else {
            break;
        }
    }
    state
        .events
        .iter()
        .rev()
        .filter(|e| e.timestamp_ms >= cutoff)
        .cloned()
        .collect()
}

/// 查询指定时间区间 `[since_ms, until_ms]` 内的时间线事件（按时间升序）
pub fn events_in_range(since_ms: i64, until_ms: i64) -> Vec<TimelineEvent> {
    let state = store().lock().unwrap_or_else(|e| e.into_inner());
    state
        .events
        .iter()
        .filter(|e| e.timestamp_ms >= since_ms && e.timestamp_ms <= until_ms)
        .cloned()
        .collect()
}

/// 从 Clash API `/connections` 的 `chains` 字段提取 `(leaf_node, group_tag)`
///
/// sing-box 1.14 实际返回顺序为 `[叶节点, 分组, ...]`，前端旧逻辑取最后一项会拿到顶层分组而非叶节点。
/// 当 `chains` 为空时返回 `(None, None)`；单元素时仅能确定出站标签，分组保持 `None`。
pub fn resolve_chain_leaf_and_group(chains: &[String]) -> (Option<String>, Option<String>) {
    let cleaned: Vec<&str> = chains
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    match cleaned.as_slice() {
        [] => (None, None),
        [only] => (Some((*only).to_string()), None),
        [leaf, rest @ ..] => {
            let group = rest.first().map(|s| (*s).to_string());
            (Some((*leaf).to_string()), group)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_chain_distinguishes_leaf_and_group() {
        let chains = vec![
            "JP-Tokyo-01".to_string(),
            "custom-新加坡".to_string(),
            "proxy".to_string(),
        ];
        assert_eq!(
            resolve_chain_leaf_and_group(&chains),
            (
                Some("JP-Tokyo-01".to_string()),
                Some("custom-新加坡".to_string())
            )
        );
        assert_eq!(
            resolve_chain_leaf_and_group(&["direct".to_string()]),
            (Some("direct".to_string()), None)
        );
        assert_eq!(resolve_chain_leaf_and_group(&[]), (None, None));
    }

    #[test]
    fn timeline_records_and_queries_events() {
        let start = now_ms();
        record_group_switch("custom-新加坡", "SG-A", "SG-B", "Idle");
        record_connection_cleanup(
            "custom-新加坡",
            "SG-A",
            "Idle",
            vec!["conn-1".to_string(), "conn-2".to_string()],
            "切断 2 条空闲连接".to_string(),
        );
        let end = now_ms() + 1000;
        let items = events_in_range(start - 1000, end);
        assert!(items.iter().any(|e| {
            e.kind == TimelineEventKind::GroupSwitch
                && e.from_node.as_deref() == Some("SG-A")
                && e.to_node.as_deref() == Some("SG-B")
        }));
        assert!(items.iter().any(|e| {
            e.kind == TimelineEventKind::ConnectionCleanup
                && e.affected_connection_ids.contains(&"conn-1".to_string())
        }));
    }
}
