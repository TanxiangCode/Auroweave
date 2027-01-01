//! WebSocket 长连接质量诊断与本机连接时间线 IPC 命令

use crate::core::conn_timeline::{self, TimelineEvent};
use crate::error::ApiResponse;
use crate::probe::scheduler::{network_epoch, ProbePlane};
use crate::probe::ws_diag::{
    self, WsDiagMode, WsDiagReport, WsNodeDiagReport, WsProbeOutcome,
    LONG_KEEPALIVE_INTERVAL_SECS, QUICK_CONNECT_TIMEOUT_MS, QUICK_INTERACT_TIMEOUT_MS,
};
use serde::Deserialize;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tauri::Manager;
use tokio::sync::watch;

/// 进程级当前运行中的 WebSocket 诊断取消槽（每次新诊断自动取消旧诊断，取消时立即释放连接与并发许可）
use std::sync::atomic::{AtomicU64, Ordering};

static ACTIVE_CANCEL: OnceLock<Mutex<Option<(u64, watch::Sender<bool>)>>> = OnceLock::new();
static NEXT_DIAG_SESSION_ID: AtomicU64 = AtomicU64::new(1);

fn cancel_slot() -> &'static Mutex<Option<(u64, watch::Sender<bool>)>> {
    ACTIVE_CANCEL.get_or_init(|| Mutex::new(None))
}

fn begin_diag_session() -> (u64, watch::Receiver<bool>) {
    let session_id = NEXT_DIAG_SESSION_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = watch::channel(false);
    let mut slot = cancel_slot().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, prev)) = slot.replace((session_id, tx)) {
        let _ = prev.send(true);
    }
    (session_id, rx)
}

fn clear_diag_session(session_id: u64) {
    let mut slot = cancel_slot().lock().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|(id, _)| *id == session_id) {
        *slot = None;
    }
}

#[derive(Debug, Deserialize)]
pub struct WsDiagRequest {
    pub mode: WsDiagMode,
    pub target_url: Option<String>,
    pub group_tag: Option<String>,
    pub current_node: Option<String>,
    pub backup_node: Option<String>,
    /// 长连接观察时长（秒）：默认 90，可选 300
    pub duration_secs: Option<u64>,
    #[serde(default)]
    pub include_large_payload: bool,
}

/// 获取本机连接时间线（最近 minutes 分钟，默认 30 分钟，零公网流量）
#[tauri::command]
pub async fn diag_get_connection_timeline(
    minutes: Option<u32>,
) -> ApiResponse<Vec<TimelineEvent>> {
    let mins = minutes.unwrap_or(30).clamp(1, 30) as i64;
    ApiResponse::ok(conn_timeline::recent_events(mins * 60 * 1000))
}

/// 取消正在执行的 WebSocket 诊断（立即中断连接并释放并发许可）
#[tauri::command]
pub async fn diag_ws_cancel() -> ApiResponse<bool> {
    let mut slot = cancel_slot().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, tx)) = slot.take() {
        let _ = tx.send(true);
        return ApiResponse::ok(true);
    }
    ApiResponse::ok(false)
}

/// 导出脱敏后的 WebSocket 诊断报告 JSON（剥离分组明文、节点名与查询参数）
#[tauri::command]
pub async fn diag_ws_export_sanitized(report: WsDiagReport) -> ApiResponse<String> {
    match ws_diag::export_sanitized_report(&report) {
        Ok(json) => ApiResponse::ok(json),
        Err(e) => ApiResponse::err(e, 500),
    }
}

/// 经由 ProbePlane 独立节点端口执行单节点快速检查（自动校验网络代次与端口世代，绝不污染选路样本）
async fn probe_node_quick_via_plane(
    plane: &Arc<ProbePlane>,
    role: &str,
    group_tag: Option<&str>,
    node_tag: &str,
    url: &url::Url,
    include_large: bool,
    cancel_rx: watch::Receiver<bool>,
) -> WsNodeDiagReport {
    let diag_permit = match ws_diag::diag_semaphore().acquire_owned().await {
        Ok(p) => p,
        Err(_) => {
            return WsNodeDiagReport {
                role: role.to_string(),
                node_tag: node_tag.to_string(),
                group_tag: group_tag.map(str::to_string),
                quick: Some(WsProbeOutcome::invalid("诊断并发控制器不可用")),
                long_conn: None,
            };
        }
    };
    let Some(_plane_permit) = plane.acquire_budget().await else {
        drop(diag_permit);
        return WsNodeDiagReport {
            role: role.to_string(),
            node_tag: node_tag.to_string(),
            group_tag: group_tag.map(str::to_string),
            quick: Some(WsProbeOutcome::invalid("探测面并发预算不可用")),
            long_conn: None,
        };
    };

    let net_before = network_epoch();
    let Some((port, epoch_before)) = plane.resolve_port(node_tag).await else {
        return WsNodeDiagReport {
            role: role.to_string(),
            node_tag: node_tag.to_string(),
            group_tag: group_tag.map(str::to_string),
            quick: Some(WsProbeOutcome::invalid(
                "节点未在独立探测面端口映射中就绪（请确认已启动内核且订阅已加载）",
            )),
            long_conn: None,
        };
    };

    let mut outcome = ws_diag::run_quick_probe(
        Some(port),
        url,
        Duration::from_millis(QUICK_CONNECT_TIMEOUT_MS),
        Duration::from_millis(QUICK_INTERACT_TIMEOUT_MS),
        include_large,
        cancel_rx,
    )
    .await;

    // 测量后核对网络代次与端口世代：变化则标为无效，不归因给节点
    let net_after = network_epoch();
    let epoch_after = plane.epoch();
    if outcome.status != "cancelled" {
        if net_after != net_before {
            outcome.status = "invalid".to_string();
            outcome.invalid_reason = Some("诊断期间本机网络路由发生变化，本轮结果作废".to_string());
        } else if epoch_after != epoch_before {
            outcome.status = "invalid".to_string();
            outcome.invalid_reason = Some("诊断期间探测面端口映射已重建，本轮结果作废".to_string());
        }
    }

    drop(diag_permit);
    WsNodeDiagReport {
        role: role.to_string(),
        node_tag: node_tag.to_string(),
        group_tag: group_tag.map(str::to_string),
        quick: Some(outcome),
        long_conn: None,
    }
}

/// 运行 WebSocket 长连接质量诊断（支持 SelfTest / Quick / Long）
#[tauri::command]
pub async fn diag_ws_run(
    app_handle: tauri::AppHandle,
    request: WsDiagRequest,
) -> ApiResponse<WsDiagReport> {
    let (session_id, cancel_rx) = begin_diag_session();

    if request.mode == WsDiagMode::SelfTest {
        let res = ws_diag::run_local_self_test(cancel_rx).await;
        clear_diag_session(session_id);
        return match res {
            Ok(report) => {
                conn_timeline::record_ws_diag_run(None, "本地协议自检", report.verdict_summary.clone());
                ApiResponse::ok(report)
            }
            Err(e) => ApiResponse::err(e, 500),
        };
    }

    // 优先使用请求中的受控地址，否则读取 settings 中已保存的受控地址
    let raw_url = request
        .target_url
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            crate::commands::settings::settings_get_internal(&app_handle)
                .ws_diag_target_url
                .filter(|s| !s.trim().is_empty())
        });

    let Some(raw_url) = raw_url else {
        clear_diag_session(session_id);
        return ApiResponse::err(
            "未配置受控 WSS 探测服务地址。请先填写自建受控 WSS 地址，或点击「本地协议自检」验证本机协议栈。",
            400,
        );
    };

    let url = match ws_diag::validate_target_url(&raw_url, false) {
        Ok(u) => u,
        Err(e) => {
            clear_diag_session(session_id);
            return ApiResponse::err(e, 400);
        }
    };

    let Some(plane) = app_handle.try_state::<Arc<ProbePlane>>().map(|s| s.inner().clone()) else {
        clear_diag_session(session_id);
        return ApiResponse::err(
            "独立探测面尚未初始化，请先启动代理内核后再执行节点 WebSocket 诊断",
            400,
        );
    };

    let started_at_ms = chrono::Utc::now().timestamp_millis();
    let group_tag = request.group_tag.clone().filter(|s| !s.trim().is_empty());
    let current_node = match request.current_node.clone().filter(|s| !s.trim().is_empty()) {
        Some(n) => n,
        None => {
            clear_diag_session(session_id);
            return ApiResponse::err("请指定要诊断的当前出口节点", 400);
        }
    };
    let backup_node = request
        .backup_node
        .clone()
        .filter(|s| !s.trim().is_empty() && s != &current_node);

    let nodes = match request.mode {
        WsDiagMode::Quick => {
            if let Some(bak) = backup_node {
                let (cur_rep, bak_rep) = tokio::join!(
                    probe_node_quick_via_plane(
                        &plane,
                        "current",
                        group_tag.as_deref(),
                        &current_node,
                        &url,
                        request.include_large_payload,
                        cancel_rx.clone(),
                    ),
                    probe_node_quick_via_plane(
                        &plane,
                        "backup",
                        group_tag.as_deref(),
                        &bak,
                        &url,
                        request.include_large_payload,
                        cancel_rx.clone(),
                    )
                );
                vec![cur_rep, bak_rep]
            } else {
                vec![
                    probe_node_quick_via_plane(
                        &plane,
                        "current",
                        group_tag.as_deref(),
                        &current_node,
                        &url,
                        request.include_large_payload,
                        cancel_rx.clone(),
                    )
                    .await,
                ]
            }
        }
        WsDiagMode::Long => {
            let duration_secs = request.duration_secs.unwrap_or(90).clamp(15, 300);
            let diag_permit = match ws_diag::diag_semaphore().acquire_owned().await {
                Ok(p) => p,
                Err(_) => {
                    clear_diag_session(session_id);
                    return ApiResponse::err("诊断并发控制器不可用", 500);
                }
            };
            let Some(_plane_permit) = plane.acquire_budget().await else {
                drop(diag_permit);
                clear_diag_session(session_id);
                return ApiResponse::err("探测面并发预算不可用", 500);
            };
            let net_before = network_epoch();
            let Some((port, epoch_before)) = plane.resolve_port(&current_node).await else {
                drop(diag_permit);
                clear_diag_session(session_id);
                return ApiResponse::err("节点未在独立探测面端口映射中就绪", 400);
            };

            let mut long_res = ws_diag::run_long_conn_probe(
                Some(port),
                &url,
                Duration::from_secs(duration_secs),
                Duration::from_secs(LONG_KEEPALIVE_INTERVAL_SECS),
                request.include_large_payload,
                cancel_rx.clone(),
            )
            .await;

            if long_res.status != "cancelled"
                && (network_epoch() != net_before || plane.epoch() != epoch_before)
            {
                long_res.status = "invalid".to_string();
            }
            drop(diag_permit);

            vec![WsNodeDiagReport {
                role: "current".to_string(),
                node_tag: current_node.clone(),
                group_tag: group_tag.clone(),
                quick: None,
                long_conn: Some(long_res),
            }]
        }
        WsDiagMode::SelfTest => unreachable!(),
    };

    clear_diag_session(session_id);
    let finished_at_ms = chrono::Utc::now().timestamp_millis();
    let timeline_events = conn_timeline::events_in_range(started_at_ms - 5_000, finished_at_ms);
    let (can_connect, can_interact, can_reuse, diagnosis, verdict_summary) =
        ws_diag::evaluate_diagnosis(&nodes, &timeline_events);

    conn_timeline::record_ws_diag_run(
        group_tag.as_deref(),
        &current_node,
        format!("{:?}：{}", request.mode, verdict_summary),
    );

    ApiResponse::ok(WsDiagReport {
        id: uuid::Uuid::new_v4().to_string(),
        started_at_ms,
        finished_at_ms,
        mode: request.mode,
        group_tag,
        target_host: ws_diag::sanitized_target_host(&url),
        can_connect,
        can_interact,
        can_reuse,
        nodes,
        timeline_events,
        diagnosis,
        verdict_summary,
    })
}
