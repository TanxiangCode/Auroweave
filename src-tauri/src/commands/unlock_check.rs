/// IPC 命令 — AI 服务解锁检测（Gemini / Claude / ChatGPT）
/// 作者: TanXiang
///
/// 架构（plans/plan-R2-dual-plane-test-architecture.md Phase 2）：
/// - **主路径（轻平面）**：复用常驻探测面的专属端口。每节点一个入站、inbound
///   规则钉死到该节点出站——与延迟测量同一个进程、同一套路由，不额外拉进程、
///   不抢任何锁。解锁是连接密集（每服务一次跟随重定向的 HTTPS GET + 一次 ip-api
///   查询）而非带宽密集，归轻平面职责。
/// - **降级路径（selector 轮换）**：平面不可用、或节点不在订阅池内（自定义分组
///   显示名 / 已被订阅刷新移除）时，逐节点切主 selector 检测（v1 语义，串行，
///   由 rotation_lock 保证两个轮换不重叠）。
///
/// ip 层：ip-api 的 45 req/min 是**服务端按出口 IP 计的免费额度**，代码里没有
/// 客户端节流。实测 48 个可达节点只落在 11 个去重出口 IP 上（最热被 9 个节点
/// 共用），所以分散程度取决于订阅的去重出口数而非节点数；但批量耗时（355 节点
/// / 并发 8 ≈ 3.7 分钟）会把调用摊开，最热出口约 19 次/分、余量 2.4 倍。
/// 真正的边界是并发拉到 clamp 上限 16 时逼近额度。详见
/// `core::unlock_check::fetch_egress_info` 的注释。
/// 降级路径所有节点共用**用户当前出口 IP**，45/min 会变成硬瓶颈。429 时单发换
/// freeipapi 容错。
///
/// 挂起分两级（见 `probe::selector::Suspend`）：主路径只挡自动优选切换——
/// 用户出口没变，但解锁流量会抬高同进程其他节点的延迟样本，而 `best_of` 据此
/// 切换出口是不可逆动作；一旦进入 selector 轮换降级则升级为连健康守卫一起挡
/// （临时改了指向，守卫测的不再是用户真实路径）。主路径期间**故障转移照常工作**。
use crate::core::clash_api::ClashApiClient;
use crate::core::egress_rotation::rotation_lock;
use crate::probe::scheduler::{ProbePlane, ProbeScheduler};
use crate::core::unlock_check::{
    check_current_exit, UnlockCheckParams, UnlockCheckResult, UnlockService, UnlockStatus,
};
use crate::error::{ApiResponse, AppError};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::{Emitter, Manager};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc;
use log::{info, warn};

/// 批量解锁检测进度事件（与 speedtest-progress 同形态：result=None 表示开始、
/// Some 表示完成；终止事件 current_index == total 且 current_node 为空）
#[derive(Debug, Clone, serde::Serialize)]
pub struct UnlockBatchProgress {
    pub current_index: usize,
    pub total: usize,
    pub current_node: String,
    pub result: Option<UnlockCheckResult>,
}

pub struct UnlockCheckScheduler {
    cancel_tx: Arc<Mutex<Option<mpsc::Sender<()>>>>,
    running: Arc<std::sync::atomic::AtomicBool>,
}

impl UnlockCheckScheduler {
    pub fn new() -> Self {
        Self {
            cancel_tx: Arc::new(Mutex::new(None)),
            running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// 当前是否有批量解锁检测正在运行
    pub fn is_running(&self) -> bool {
        self.running.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 批量解锁检测入口：优先 test-core 零打扰路径，失败降级 selector 轮换
    pub async fn run_batch(
        &self,
        app: tauri::AppHandle,
        group_tag: String,
        node_tags: Vec<String>,
        services: Vec<UnlockService>,
        with_ip: bool,
    ) -> tokio::task::JoinHandle<()> {
        // 与批量测速相同的互斥语义：两轮并发会互相污染
        self.cancel();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let (tx, mut rx) = mpsc::channel::<()>(1);
        *self.cancel_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);

        let settings = crate::commands::settings::settings_get_internal(&app);
        let params = UnlockCheckParams::from_settings(&settings);
        // 并发上限留在命令层（批内许可，尊重用户设置的 unlock_test_concurrency），
        // 但每个任务还要再取一道**探测面的进程预算**（见 unlock_one）：探测面是
        // 单个 sing-box 扛全量入站，后台 64 路之上再叠 16 路解锁，其他节点的延迟
        // 样本会一起被抬高。两级都要，顺序固定为批内 → 进程，不构成环形等待。
        let concurrency = (settings.unlock_test_concurrency as usize).clamp(2, 16);
        // services 为空 = 按设置的启用站点集测（默认全部六项）
        let services: Vec<UnlockService> = if services.is_empty() {
            crate::core::unlock_check::services_from_settings(&settings)
        } else {
            services
        };

        // 过滤公告/伪装节点（与延迟测速同款），过滤后再分批
        let node_tags: Vec<String> = node_tags
            .into_iter()
            .filter(|t| !crate::core::parser::is_announcement_or_fake_node(t, None, None))
            .collect();
        let total = node_tags.len();

        let clash_client = ClashApiClient::default();
        let mixed_port = crate::speedtest::get_mixed_port(&app);

        // ---- 轻平面（常驻探测面）句柄 ----
        //
        // 此前解锁自拉一个 test-core 装在吞吐段、并整批握全局锁，于是 389 节点
        // 串行吞吐批会把解锁批挡在后面 20-40 分钟。解锁是连接密集而非带宽密集
        // （每服务一次跟随重定向的 HTTPS GET + 一次 ip-api 查询），与延迟同属
        // 轻平面职责：同一个常驻实例、同一套 inbound→outbound 钉死路由。
        //
        // ip-api 的 45 req/min 是服务端按出口 IP 计的免费额度，而实测 48 个可达
        // 节点只落在 11 个去重出口 IP 上——分散程度取决于订阅的去重出口数，不是
        // 节点数。好在 45 是每分钟额度、批量耗时会摊开（详见 fetch_egress_info
        // 注释）。迁到轻平面不改变这一点：端口钉死路由不变，每节点仍走自己的出口。
        // 反过来，一旦降级走 selector 轮换，所有节点共用用户当前出口 IP，45/min 就是
        // 硬瓶颈（该路径逐节点串行，本身也慢）。
        //
        // 端口映射方式与旧路径不同：旧路径按「批内有效节点序号」位置算
        // （base + port_seq），轻平面按「全量节点枚举序」建表，必须按 tag 查。
        let scheduler = app
            .try_state::<std::sync::Arc<crate::probe::scheduler::ProbeScheduler>>()
            .map(|s| s.inner().clone());
        // 平面覆盖自愈：快照停在旧订阅时（排他切换等路径），先刷新再开批，
        // 避免整批零交集 → 全部降级 selector 串行（2026-10-23 实录 5.5 分钟）
        //
        // 准备阶段计时哨兵：批次启动后若长时间零进度事件，这两条 WARN 能直接
        // 区分是「探测面覆盖检查/刷新」还是「挡切换挂起等待」卡住（2026-12-10
        // 实录：358 节点批 5 分钟停留 0/total，无法事后定位，故埋点）
        let prep_t0 = std::time::Instant::now();
        let (plane, plane_ready) = match crate::probe::ensure_plane_covering(&app, &node_tags).await
        {
            Ok(p) => (p, true),
            Err(e) => {
                warn!("[unlock] 探测面不可用（整批降级 selector 轮换）: {}", e);
                (crate::probe::scheduler::ProbePlane::default(), false)
            }
        };
        if prep_t0.elapsed() >= std::time::Duration::from_secs(10) {
            warn!(
                "[unlock] 批准备·探测面覆盖检查耗时 {:?}（偏长，关注是否平面刷新）",
                prep_t0.elapsed()
            );
        }
        // 主路径只挡切换（守卫继续工作）；句柄 drop 即解除，早退/panic 都不漏放
        // 挡切换挂起计时：主路径只挡自动优选切换，句柄 drop 即解除
        let suspend_t0 = std::time::Instant::now();
        let switching_suspend = match &scheduler {
            Some(sch) => sch
                .acquire_suspend(crate::probe::selector::Suspend::Switching)
                .await,
            None => crate::probe::scheduler::SuspendHandle::unheld(),
        };
        drop(scheduler);
        if suspend_t0.elapsed() >= std::time::Duration::from_secs(10) {
            warn!(
                "[unlock] 批准备·挡切换挂起等待耗时 {:?}（偏长）",
                suspend_t0.elapsed()
            );
        }

        let running_flag = self.running.clone();
        running_flag.store(true, std::sync::atomic::Ordering::Relaxed);
        tokio::spawn(async move {
            struct ResetOnDrop(Arc<std::sync::atomic::AtomicBool>);
            impl Drop for ResetOnDrop {
                fn drop(&mut self) {
                    self.0.store(false, std::sync::atomic::Ordering::Relaxed);
                }
            }
            let _running_guard = ResetOnDrop(running_flag);
            let mut persist_batch: Vec<UnlockCheckResult> = Vec::with_capacity(total);
            let mut done_index: usize = 0;
            let mut cancelled = false;

            // 整批挂起自动切换与健康守卫，收尾时恢复（单一入口单一出口，
            // 主路径 / 降级路径 / 取消 / 空批全部覆盖）。两个理由：
            // 挂起两级：主路径由 run_batch 的 `switching_suspend`（只挡自动优选）
            // 负责，健康守卫继续工作——它测主实例真实路径，对平面噪声本就免疫，
            // 停摆它等于让故障转移消失 2-3 分钟。只有 selector 轮换降级才升级为
            // 连守卫一起挡（见 `run_selector_loop` 自己持有的 Full 句柄）。
            // 为什么主路径仍需挡切换：解锁流量灌在探测面进程里，会抬高**同进程
            // 其他节点**的延迟样本（抢的是这个 sing-box 的 CPU 与事件循环，不限于
            // 同节点），而 best_of 据此切换用户出口是不可逆动作。

            if plane_ready && total > 0 {
                let semaphore = Arc::new(tokio::sync::Semaphore::new(concurrency.max(1)));
                let cancelled_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let mut queue = node_tags.clone().into_iter();
                let mut join_set = tokio::task::JoinSet::new();
                // 有界派发：一次性 spawn 全部节点会让取消形同失效——任务瞬间全部
                // 通过取消检查，然后全堵在信号量上，标志置位后仍会逐个拿到许可跑完。
                let window = concurrency.saturating_mul(2);

                while join_set.len() < window {
                    let Some(tag) = queue.next() else { break };
                    join_set.spawn(unlock_one(
                        plane.clone(),
                        semaphore.clone(),
                        tag,
                        services.clone(),
                        with_ip,
                        params.clone(),
                        cancelled_flag.clone(),
                    ));
                }

                while let Some(joined) = join_set.join_next().await {
                    if rx.try_recv().is_ok() {
                        cancelled = true;
                        cancelled_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    if let Ok((_, Some(result))) = joined {
                        persist_batch.push(result.clone());
                        done_index += 1;
                        let _ = app.emit(
                            "unlock-check-progress",
                            UnlockBatchProgress {
                                current_index: done_index.min(total),
                                total,
                                current_node: result.node_tag.clone(),
                                result: Some(result),
                            },
                        );
                    }
                    if cancelled {
                        continue; // 不再补位，在飞任务自然收尾
                    }
                    if let Some(tag) = queue.next() {
                        join_set.spawn(unlock_one(
                            plane.clone(),
                            semaphore.clone(),
                            tag,
                            services.clone(),
                            with_ip,
                            params.clone(),
                            cancelled_flag.clone(),
                        ));
                    }
                }
            } else if total > 0 {
                warn!("[unlock] 轻平面不可用，整批降级 selector 轮换");
            }

            // ---- 降级路径：从尚未完成的节点起走 selector 轮换（v1 语义） ----
            if !cancelled {
                let remaining: Vec<String> = node_tags
                    .iter()
                    .filter(|t| !persist_batch.iter().any(|r| &r.node_tag == *t))
                    .cloned()
                    .collect();
                if !remaining.is_empty() {
                    warn!("[unlock] {} 个节点走 selector 轮换降级路径", remaining.len());
                    let legacy = run_selector_loop(
                        &app,
                        &clash_client,
                        &group_tag,
                        mixed_port,
                        remaining,
                        &services,
                        with_ip,
                        &params,
                        &mut rx,
                        total,
                        &mut done_index,
                        &mut persist_batch,
                    )
                    .await;
                    cancelled = cancelled || legacy;
                }
            }

            drop(switching_suspend);
            finish_batch(&app, persist_batch, total, cancelled).await;
        })
    }

    pub fn cancel(&self) {
        if if let Some(tx) = self.cancel_tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = tx.try_send(());
            true
        } else {
            false
        } {
            info!("已请求取消批量解锁检测");
        }
    }
}

/// 生成全 Failed 结果（节点消失/切组失败/探测异常的归属安全兜底）
fn failed_result(tag: &str, services: &[UnlockService]) -> UnlockCheckResult {
    let mut services_map = HashMap::new();
    for s in services {
        services_map.insert(s.as_str().to_string(), UnlockStatus::Failed);
    }
    UnlockCheckResult {
        node_tag: tag.to_string(),
        services: services_map,
        egress_ip: None,
        country_code: None,
        hosting: None,
        proxy_flag: None,
        isp: None,
        tested_at: chrono::Utc::now().timestamp_millis(),
    }
}

/// 单节点解锁检测（轻平面主路径的一轮任务）
///
/// 取并发许可 → 解析专属端口 → 检测。许可与解析同序，拿到的端口就是测量开始
/// 一刻的映射。
///
/// 返回 `None` = 本轮没测：节点不在平面端口映射里（订阅池外，交给 selector
/// 轮换降级），或批次已取消（整批终止，不再派发）。
async fn unlock_one(
    plane: ProbePlane,
    semaphore: Arc<tokio::sync::Semaphore>,
    tag: String,
    services: Vec<UnlockService>,
    with_ip: bool,
    params: UnlockCheckParams,
    cancelled: Arc<AtomicBool>,
) -> (String, Option<UnlockCheckResult>) {
    if cancelled.load(Ordering::Relaxed) {
        return (tag, None);
    }
    // 两级许可，顺序固定：**批内并发**（尊重用户设的 unlock_test_concurrency）
    // → **进程预算**（探测面是单个 sing-box 扛全量入站）。少了后一级，解锁的
    // 16 路会叠在后台探测的 64 路之上一起挤同一进程，其他节点的延迟样本被
    // 抬高——而样本是选点器的输入。两处都只按此顺序取，不构成环形等待。
    let Ok(_batch_permit) = semaphore.acquire_owned().await else {
        return (tag, None);
    };
    if cancelled.load(Ordering::Relaxed) {
        return (tag, None);
    }
    let Some(_budget) = plane.acquire_budget().await else {
        return (tag, None);
    };
    // 端口由平面按世代判据给出：检测失败且期间平面真重建过才按新映射重试一次。
    // 此前这里丢弃 epoch，订阅刷新/自愈重启落在某次检测中间，就会把好节点
    // 记成「三个服务全 Failed」并落库（红徽章挂在没问题的节点上）。
    let svc = services.clone();
    let prm = params.clone();
    let res = plane
        .with_node_port(&tag, move |port| {
            let svc = svc.clone();
            let prm = prm.clone();
            async move { check_current_exit(port, &svc, with_ip, &prm).await }
        })
        .await;
    match res {
        // 节点已不在映射里（订阅池外）：本轮没测，交给 selector 轮换降级
        None => (tag, None),
        Some(Ok(mut r)) => {
            r.node_tag = tag.clone();
            (tag, Some(r))
        }
        Some(Err(e)) => {
            warn!("[unlock] 轻平面节点 [{}] 检测失败: {}", tag, e);
            let failed = failed_result(&tag, &services);
            (tag, Some(failed))
        }
    }
}
/// selector 轮换降级路径（v1 语义原样保留：切组 → 检测 → 还原，批内串行）
///
/// 返回 true 表示中途取消。
async fn run_selector_loop(
    app: &tauri::AppHandle,
    clash_client: &ClashApiClient,
    group_tag: &str,
    mixed_port: u16,
    node_tags: Vec<String>,
    services: &[UnlockService],
    with_ip: bool,
    params: &UnlockCheckParams,
    rx: &mut mpsc::Receiver<()>,
    total: usize,
    done_index: &mut usize,
    persist_batch: &mut Vec<UnlockCheckResult>,
) -> bool {
    let _rotation = rotation_lock().lock().await;
    // 轮换改用户真实出口 → 连守卫一起挡（句柄 drop 即解除）
    let _full_suspend = crate::probe::full_suspend(app).await;
    let clash_client = &clash_client.rotation_client();
    let original_now: Option<String> = clash_client
        .get_proxies()
        .await
        .ok()
        .and_then(|json| {
            json.get("proxies")?
                .get(group_tag)?
                .get("now")?
                .as_str()
                .map(|s| s.to_string())
        })
        .filter(|s| !s.is_empty());

    for node_tag in node_tags {
        if rx.try_recv().is_ok() {
            warn!("[unlock] 降级路径已由用户取消");
            if let Some(orig) = &original_now {
                let _ = clash_client.select_node(group_tag, orig).await;
            }
            return true;
        }

        let _ = app.emit(
            "unlock-check-progress",
            UnlockBatchProgress {
                current_index: (*done_index + 1).min(total),
                total,
                current_node: node_tag.clone(),
                result: None,
            },
        );

        if clash_client.interrupted() {
            return true;
        }
        let result = match clash_client.select_node(group_tag, &node_tag).await {
            Ok(()) => match check_current_exit(mixed_port, services, with_ip, params).await {
                Ok(mut r) => {
                    r.node_tag = node_tag.clone();
                    r
                }
                Err(e) => {
                    warn!("[unlock] 降级路径节点 [{}] 检测失败: {}", node_tag, e);
                    failed_result(&node_tag, services)
                }
            },
            Err(e) => {
                warn!("[unlock] 降级路径切换节点 [{}] 失败: {}", node_tag, e);
                failed_result(&node_tag, services)
            }
        };

        let _ = app.emit(
            "unlock-check-progress",
            UnlockBatchProgress {
                current_index: (*done_index + 1).min(total),
                total,
                current_node: node_tag.clone(),
                result: Some(result.clone()),
            },
        );
        if clash_client.interrupted() {
            return true;
        }
        persist_batch.push(result);
        *done_index += 1;
    }

    if let Some(orig) = &original_now {
        crate::core::egress_rotation::restore_egress(clash_client, group_tag, orig, "批量解锁降级")
            .await;
    }
    false
}

/// 解锁结果落库后同步自定义解锁策略组（仅在包含 unlock 真实分组规则时校验重建 `config.json` 并重载内核）
async fn sync_after_unlock_update(app: &tauri::AppHandle, reason: &str) {
    let settings = crate::commands::settings::settings_get_internal(app);
    let has_unlock_real_group = settings.custom_group_rules.iter().any(|rule| {
        let enabled = rule.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
        let gtype = rule
            .get("group_type")
            .and_then(|v| v.as_str())
            .unwrap_or("virtual");
        enabled
            && gtype != "virtual"
            && crate::core::config_builder::rule_has_unlock_match(rule)
    });

    if has_unlock_real_group {
        let old_hash = crate::commands::settings::config_file_hash();
        if let Err(e) = crate::commands::settings::rebuild_config_from_settings(app) {
            warn!("[unlock] 解锁更新后同步 config.json 失败: {}", e);
        } else if crate::commands::settings::config_file_hash() != old_hash {
            let core_running = crate::commands::settings::core_query_running(app.clone())
                .await
                .data
                .unwrap_or(false);
            if core_running {
                if let Err(e) = crate::system::startup::apply_core_mode_with_fallback(app).await {
                    warn!("[unlock] 解锁分组变更重载内核失败: {}", e);
                }
            } else {
                crate::probe::spawn_pipeline_refresh(app);
            }
        }
    }

    let _ = app.emit("proxy-groups-updated", reason);
}

/// 批次收尾：等待攒批落库 → 按需同步解锁策略组 → 广播终止与策略组更新事件
async fn finish_batch(
    app: &tauri::AppHandle,
    persist_batch: Vec<UnlockCheckResult>,
    total: usize,
    cancelled: bool,
) {
    if !persist_batch.is_empty() {
        let _ = tokio::task::spawn_blocking(move || {
            crate::core::stats_db::add_unlock_records_batch(persist_batch);
        })
        .await;
    }
    sync_after_unlock_update(app, "unlock-batch").await;
    let _ = app.emit(
        "unlock-check-progress",
        UnlockBatchProgress {
            current_index: total,
            total,
            current_node: String::new(),
            result: None,
        },
    );
    info!(
        "批量解锁检测流程结束（{} 节点完成{}）",
        total,
        if cancelled { "，中途取消" } else { "" }
    );
}

/// 解析前端服务参数（容错：未知值直接拒绝，避免静默全测）
fn parse_services(raw: Vec<String>) -> Result<Vec<UnlockService>, AppError> {
    if raw.is_empty() {
        return Ok(vec![]); // 空 = 全测
    }
    let mut out = Vec::with_capacity(raw.len());
    for s in raw {
        match UnlockService::from_str_value(&s) {
            Some(v) => out.push(v),
            None => {
                return Err(AppError::Validation(format!("未知的检测服务: {}", s)));
            }
        }
    }
    Ok(out)
}

/// 单节点解锁检测（test-core 零打扰路径：节点在订阅池 → 专属端口检测；
/// 不在订阅池（自定义分组显示名等场景）→ 降级 selector 轮换语义）
#[tauri::command]
pub async fn unlock_check_single(
    app_handle: tauri::AppHandle,
    node_tag: String,
    services: Option<Vec<String>>,
    with_ip: Option<bool>,
) -> Result<ApiResponse<UnlockCheckResult>, AppError> {
    let node_tag = node_tag.trim().to_string();
    if node_tag.is_empty() {
        return Ok(ApiResponse::err(
            AppError::Validation("节点名称不能为空".to_string()),
            400,
        ));
    }
    let services = parse_services(services.unwrap_or_default())?;
    let settings = crate::commands::settings::settings_get_internal(&app_handle);
    let params = UnlockCheckParams::from_settings(&settings);
    let services: Vec<UnlockService> = if services.is_empty() {
        // 按设置的启用站点集测（默认全部六项）
        crate::core::unlock_check::services_from_settings(&settings)
    } else {
        services
    };
    let with_ip = with_ip.unwrap_or(true);

    // ---- 主路径：轻平面（常驻探测面）专属端口 ----
    //
    // 旧路径每次单点检测都要拉一个 test-core、持全局锁、错开 +1000 端口段——
    // 用户点一下可能要先等吞吐批让锁（最长 20-40 分钟）。现在常驻内核已在跑，
    // 取端口即测：零 spawn、零排队。
    //
    // 单点不与批量共用解锁信号量：那个上限是批量为「一轮 389 节点」设的，单点
    // 天然只有 1，多这一个会话对探测面无实质压力。
    if let Some(sch) = app_handle
        .try_state::<std::sync::Arc<ProbeScheduler>>()
        .map(|s| s.inner().clone())
    {
        if sch.ensure_plane().await.is_ok() {
            match sch.plane().resolve_port(&node_tag).await {
                Some((port, _epoch)) => {
                    let result = match check_current_exit(port, &services, with_ip, &params).await {
                        Ok(mut r) => {
                            r.node_tag = node_tag.clone();
                            r
                        }
                        Err(e) => {
                            warn!("[unlock] 单节点轻平面检测失败: {}", e);
                            failed_result(&node_tag, &services)
                        }
                    };
                    // 等待落库完成再同步自定义解锁策略组，保证读到的解锁状态是最新的
                    let rec = result.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        crate::core::stats_db::add_unlock_record(&rec);
                    })
                    .await;
                    sync_after_unlock_update(&app_handle, "unlock-single").await;
                    info!("[unlock] 单节点检测完成（轻平面）: [{}]", node_tag);
                    return Ok(ApiResponse::ok(result));
                }
                // 池外节点（自定义分组显示名 / 已被订阅刷新移除）：落到降级路径
                None => {}
            }
        } else {
            warn!("[unlock] 轻平面不可用，单节点降级 selector 路径");
        }
    }

    // ---- 降级：节点不在订阅池（selector 组内显示名/已删节点）走 v1 语义 ----
    check_single_via_selector(&app_handle, &node_tag, &services, with_ip, &params).await
}

/// 单节点 selector 轮换路径（v1 语义保留：切组 → 检测 → 还原）
async fn check_single_via_selector(
    app_handle: &tauri::AppHandle,
    node_tag: &str,
    services: &[UnlockService],
    with_ip: bool,
    params: &UnlockCheckParams,
) -> Result<ApiResponse<UnlockCheckResult>, AppError> {
    let _rotation = rotation_lock().lock().await;
    // 同 run_selector_loop：轮换期间连守卫一起挡。此处此前完全没有挂起——
    // 守卫会在被测节点上触发伪故障转移、选点器也会把被测节点切走。
    let _full_suspend = crate::probe::full_suspend(app_handle).await;
    let clash_client = ClashApiClient::default().rotation_client();
    let mixed_port = crate::speedtest::get_mixed_port(app_handle);

    let mut restored: Option<(String, String)> = None;
    if let Ok(proxies) = clash_client.get_proxies().await {
        if let Some(proxies) = proxies.get("proxies").and_then(|p| p.as_object()) {
            let group = proxies.iter().find(|(_, v)| {
                v.get("type").and_then(|t| t.as_str()) == Some("Selector")
                    && v.get("all").and_then(|a| a.as_array())
                        .map(|a| a.iter().any(|t| t.as_str() == Some(node_tag)))
                        .unwrap_or(false)
            });
            if let Some((g_tag, g_val)) = group {
                let original_now = g_val.get("now").and_then(|n| n.as_str()).unwrap_or("").to_string();
                if original_now != node_tag {
                    clash_client
                        .select_node(g_tag, node_tag)
                        .await
                        .map_err(|e| AppError::Network(format!("无法切换到目标节点进行检测: {}", e)))?;
                    restored = Some((g_tag.clone(), original_now));
                }
            } else {
                warn!("[unlock] 节点 [{}] 不在任何 Selector 组中，按当前出站检测", node_tag);
            }
        }
    }

    // 检测失败也必须先还原再返回：用 `?` 直接上抛会让 `restored` 随作用域
    // 析构，用户被留在被测节点上（历史缺陷，与吞吐单点路径同源）。
    let mut result = match check_current_exit(mixed_port, services, with_ip, params).await {
        Ok(r) => r,
        Err(e) => {
            if let Some((g_tag, original_now)) = restored {
                crate::core::egress_rotation::restore_egress(
                    &clash_client,
                    &g_tag,
                    &original_now,
                    "单点解锁（检测失败分支）",
                )
                .await;
            }
            return Err(e);
        }
    };
    if clash_client.interrupted() {
        return Ok(ApiResponse::err("出口选择已变化，检测结果已丢弃", 409));
    }
    result.node_tag = node_tag.to_string();

    // 等待落库完成
    let rec = result.clone();
    let _ = tokio::task::spawn_blocking(move || {
        crate::core::stats_db::add_unlock_record(&rec);
    })
    .await;

    if let Some((g_tag, original_now)) = restored {
        crate::core::egress_rotation::restore_egress(
            &clash_client,
            &g_tag,
            &original_now,
            "单点解锁",
        )
        .await;
    }

    sync_after_unlock_update(&app_handle, "unlock-single").await;
    info!("[unlock] 单节点检测完成（selector 路径）: [{}]", node_tag);
    Ok(ApiResponse::ok(result))
}

/// 批量解锁检测（串行调度）
#[tauri::command]
pub async fn unlock_check_batch(
    app_handle: tauri::AppHandle,
    scheduler: tauri::State<'_, Arc<UnlockCheckScheduler>>,
    group_tag: String,
    node_tags: Vec<String>,
    services: Option<Vec<String>>,
    with_ip: Option<bool>,
) -> Result<ApiResponse<()>, AppError> {
    if node_tags.is_empty() {
        return Ok(ApiResponse::err(
            AppError::Validation("节点列表为空，无法启动批量解锁检测".to_string()),
            400,
        ));
    }
    let services = parse_services(services.unwrap_or_default())?;
    let with_ip = with_ip.unwrap_or(true);
    info!(
        "启动批量解锁检测队列，分组: {}, 节点数: {}, IP 层: {}",
        group_tag,
        node_tags.len(),
        with_ip
    );
    let _ = scheduler
        .run_batch(app_handle, group_tag, node_tags, services, with_ip)
        .await;
    Ok(ApiResponse::ok(()))
}

/// 取消批量解锁检测
#[tauri::command]
pub async fn unlock_check_cancel(
    scheduler: tauri::State<'_, Arc<UnlockCheckScheduler>>,
) -> Result<ApiResponse<()>, AppError> {
    info!("取消正在运行的批量解锁检测任务");
    scheduler.cancel();
    Ok(ApiResponse::ok(()))
}

/// 每节点最近一次解锁检测结果（应用启动/视图激活时回填 store）
#[tauri::command]
pub async fn unlock_check_get_latest(
) -> Result<ApiResponse<Vec<crate::core::stats_db::UnlockRecord>>, AppError> {
    match crate::core::stats_db::get_latest_unlock_per_node() {
        Ok(records) => Ok(ApiResponse::ok(records)),
        Err(e) => Ok(ApiResponse::err(format!("查询解锁检测历史失败: {}", e), 500)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn services() -> Vec<UnlockService> {
        vec![UnlockService::Chatgpt]
    }

    #[tokio::test]
    async fn unlock_one_skips_nodes_without_a_pinned_port() {
        // 池外节点必须回到 selector 降级路径，而不是随便打到一个端口上
        let plane = ProbePlane::default();
        let (tag, res) = unlock_one(
            plane,
            Arc::new(tokio::sync::Semaphore::new(2)),
            "池外节点".to_string(),
            services(),
            false,
            UnlockCheckParams::default(),
            Arc::new(AtomicBool::new(false)),
        )
        .await;
        assert_eq!(tag, "池外节点");
        assert!(res.is_none(), "无专属端口时不得发起检测");
    }

    #[tokio::test]
    async fn unlock_one_drops_queued_work_when_cancelled() {
        // 有界派发的取消语义依赖这里：等待并发许可期间被取消，任务不得继续检测。
        // 端口指向一个已封闭的端口——若取消检查失效，会拿到 Some(失败结果)。
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let plane = ProbePlane::default();
        let mut ports = std::collections::HashMap::new();
        ports.insert("节点A".to_string(), closed);
        plane.set_ports(ports).await;

        let sem = Arc::new(tokio::sync::Semaphore::new(1));
        // 占满预算，让任务阻塞在 acquire_owned 上
        let blocker = sem.clone().acquire_owned().await.unwrap();
        let flag = Arc::new(AtomicBool::new(false));

        let waiter = {
            let (plane, sem, flag) = (plane.clone(), sem.clone(), flag.clone());
            tokio::spawn(async move {
                unlock_one(
                    plane,
                    sem,
                    "节点A".to_string(),
                    services(),
                    false,
                    UnlockCheckParams::default(),
                    flag,
                )
                .await
            })
        };

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        flag.store(true, Ordering::Relaxed);
        drop(blocker); // 放行：任务此刻被唤醒，但取消标志已置位

        let (_, res) = waiter.await.unwrap();
        assert!(res.is_none(), "取消后不得再发起检测");
    }

    #[tokio::test]
    async fn rotation_lock_is_exclusive() {
        // 两个 selector 轮换并发会互相踩用户出口，且各自的「还原原选择」互相
        // 覆盖——最后还原的那个赢，用户可能被留在被测节点上。
        let held = rotation_lock().lock().await;
        assert!(
            rotation_lock().try_lock().is_err(),
            "轮换期间不得有第二个轮换进入"
        );
        drop(held);
        assert!(rotation_lock().try_lock().is_ok());
    }
}
