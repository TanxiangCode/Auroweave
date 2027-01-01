/// IPC 命令 — 智能测速
/// 作者: TanXiang
use crate::core::clash_api::ClashApiClient;
use crate::error::{ApiResponse, AppError};
use crate::probe::scheduler::{ProbeOutcome, ProbePlane, ProbeScheduler};
use crate::speedtest::plane::ThroughputPlane;
use crate::speedtest::scheduler::SpeedTestScheduler;
use crate::speedtest::throughput::{
    run_single_throughput_test_with_options, DEFAULT_DOWNLOAD_STREAMS,
};
use crate::speedtest::ThroughputResult;
use log::info;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};

/// 批量延迟测试取消标志
static LATENCY_CANCELLED: AtomicBool = AtomicBool::new(false);
/// 批量延迟测试单飞互斥锁（防止多轮 318 节点批量测试并发重叠轰炸）
static LATENCY_BATCH_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> =
    std::sync::OnceLock::new();
/// 当前是否有批量延迟测试正在执行
static LATENCY_BATCH_RUNNING: AtomicBool = AtomicBool::new(false);

/// 查询当前是否有批量延迟测试正在运行
pub(crate) fn is_latency_batch_running() -> bool {
    LATENCY_BATCH_RUNNING.load(Ordering::Relaxed)
}

/// 作用域结束时自动复位原子布尔标志（防提前返回或 panic 泄漏运行态）
struct AtomicFlagResetGuard(&'static AtomicBool);

impl Drop for AtomicFlagResetGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

/// 批量延迟测试实时进度事件负载
#[derive(Clone, serde::Serialize)]
pub struct LatencyProgressPayload {
    pub request_id: Option<u64>,
    pub current_index: usize,
    pub total: usize,
    pub current_node: String,
    pub delay: u16,
}

/// 取消当前正在进行的批量延迟测速
#[tauri::command]
pub async fn speedtest_cancel_latency() -> Result<ApiResponse<()>, AppError> {
    LATENCY_CANCELLED.store(true, Ordering::Relaxed);
    info!("[speedtest] 收到取消批量延迟测试指令");
    Ok(ApiResponse::ok(()))
}

/// 批量延迟测速初始并发窗口节点间错峰间隔（毫秒）
const LATENCY_INITIAL_STAGGER_MS: u64 = 100;
/// 批量延迟测速补位派发错峰间隔（毫秒），防止超时齐退后同时齐射下一波
const LATENCY_REFILL_STAGGER_MS: u64 = 50;
/// 首轮超时节点队尾低并发补测窗口大小
const LATENCY_RETRY_CONCURRENCY: usize = 3;
/// 首轮超时节点队尾低并发补测错峰间隔（毫秒）
const LATENCY_RETRY_STAGGER_MS: u64 = 150;

/// 通用有界错峰延迟测速执行波次（首轮与队尾低并发补测共用）
async fn dispatch_latency_wave<F>(
    plane: &ProbePlane,
    tags: Vec<String>,
    url: &str,
    timeout: Duration,
    reuse: bool,
    window: usize,
    initial_stagger_ms: u64,
    refill_stagger_ms: u64,
    batch: bool,
    retry: bool,
    version: (u64, u64),
    mut on_each: F,
) where
    F: FnMut(String, u16),
{
    let mut queue = tags.into_iter();
    let mut join_set = tokio::task::JoinSet::new();
    let mut in_flight = 0usize;
    let window = window.max(1);
    while in_flight < window {
        if batch && LATENCY_CANCELLED.load(Ordering::Relaxed) {
            break;
        }
        let Some(tag) = queue.next() else { break };
        if in_flight > 0 && initial_stagger_ms > 0 {
            tokio::time::sleep(Duration::from_millis(initial_stagger_ms)).await;
            if batch && LATENCY_CANCELLED.load(Ordering::Relaxed) {
                break;
            }
        }
        in_flight += 1;
        join_set.spawn(measure_tag(
            plane.clone(),
            tag,
            url.to_string(),
            timeout,
            reuse,
            batch,
            retry,
            version,
        ));
    }

    while let Some(joined) = join_set.join_next().await {
        if let Ok((tag, Some(delay))) = joined {
            on_each(tag, delay);
        }
        in_flight = in_flight.saturating_sub(1);
        if batch && LATENCY_CANCELLED.load(Ordering::Relaxed) {
            continue; // 取消后不再补位
        }
        if let Some(tag) = queue.next() {
            if refill_stagger_ms > 0 {
                tokio::time::sleep(Duration::from_millis(refill_stagger_ms)).await;
                if batch && LATENCY_CANCELLED.load(Ordering::Relaxed) {
                    continue;
                }
            }
            in_flight += 1;
            join_set.spawn(measure_tag(
                plane.clone(),
                tag,
                url.to_string(),
                timeout,
                reuse,
                batch,
                retry,
                version,
            ));
        }
    }
}

/// 触发批量延迟测试：全部经轻平面（常驻探测面）测量
///
/// 返回 HashMap<String, u16>：
/// - delay > 0：测速成功，值为延迟毫秒数
/// - delay = 0：测速失败（超时或不可达），前端可区分「已测试但失败」与「未测试」
///
/// **测量参数不由本函数提供**：URL / 超时 / 并发 / 是否复用预热连接全部取自平面
/// 配置。后台分层探测与本批必须同口径——否则两者是两种不同的测量，既无法
/// in-flight 合流，也会让 ProbeTable 收到不可比的样本（UI 显示的延迟排名与
/// 选点器使用的排名永久分裂）。
#[tauri::command]
pub async fn speedtest_run_latency(
    app_handle: AppHandle,
    probe: State<'_, Arc<ProbeScheduler>>,
    group_tag: String,
    node_tags: Vec<String>,
    request_id: Option<u64>,
) -> Result<ApiResponse<HashMap<String, u16>>, AppError> {
    run_latency_batch_internal(app_handle, probe.inner().clone(), group_tag, node_tags, false, request_id).await
}

/// 批量延迟测试内部共享入口（供 IPC 命令与订阅更新后置自动检测复用）
pub(crate) async fn run_latency_batch_internal(
    app_handle: AppHandle,
    probe: Arc<ProbeScheduler>,
    group_tag: String,
    node_tags: Vec<String>,
    skip_clash_group_filter: bool,
    request_id: Option<u64>,
) -> Result<ApiResponse<HashMap<String, u16>>, AppError> {
    log::info!(
        "触发 [{}] 分组共 {} 个节点的延迟测试（轻平面）",
        group_tag,
        node_tags.len()
    );

    // 先行过滤内置策略组/特殊出站与公告虚拟节点
    let node_tags: Vec<String> = node_tags
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|tag| !tag.is_empty() && !is_untestable_node(tag))
        .collect();

    // 空节点列表直接报错，避免启动"0 个节点"的空批次让前端误以为测试完成
    if node_tags.is_empty() {
        return Ok(ApiResponse::err(
            AppError::Validation("节点列表中不含可测试的真实物理节点".to_string()),
            400,
        ));
    }

    // 防御：剔除「策略组」tag。组不是可测延迟的真实出口，测它会得到组当前
    // 所选节点的延迟，并被当成该节点的结果写库——实测历史库中出现过
    // `auto` / `SG-auto` 两条组 tag 记录（stats.dat delay_ms=0），
    // 污染节点存活趋势并让后续统计失真。
    // 前端已按 type 过滤，这里是后端兜底（单节点测速入口无此前端过滤）。
    // 订阅更新后置自动检测已传入精确物理节点 tag，支持跳过 ClashAPI 策略组查询。
    let node_tags = if skip_clash_group_filter {
        node_tags
    } else {
        let clash_client = ClashApiClient::default();
        match filter_out_group_tags(&clash_client, node_tags).await {
            Ok(v) => v,
            Err(e) => {
                log::warn!("[speedtest] 读取策略组类型失败，跳过组 tag 过滤: {}", e);
                return Ok(ApiResponse::err(
                    AppError::Network(format!("无法校验节点列表（策略组类型读取失败）: {}", e)),
                    502,
                ));
            }
        }
    };
    if node_tags.is_empty() {
        return Ok(ApiResponse::err(
            AppError::Validation("节点列表中不含可测试的真实节点".to_string()),
            400,
        ));
    }

    // 按出口服务器轮转打散：机场同地区节点常连续排列且共用同一台中转，顺序
    // 派发会让并发窗口（最高 16）内挤满同服务器节点，齐射 TLS/QUIC 握手触发
    // 远端瞬时限流。订阅读取失败时安全退化为原序。
    let node_tags = if node_tags.len() > 1 {
        let server_map: HashMap<String, Option<String>> =
            crate::commands::subscription::collect_active_outbounds()
                .unwrap_or_default()
                .into_iter()
                .map(|n| (n.tag, n.server))
                .collect();
        crate::core::diversify::diversify_tags_by_server(&node_tags, &server_map)
    } else {
        node_tags
    };

    // 多节点批量延迟测试采用单飞互斥：若上一轮仍在运行，先通知其尽快取消并等待其释放锁，
    // 防止多轮全量测试并发重叠打爆节点；单点测试不抢批锁。
    let is_multi_batch = node_tags.len() > 1;
    let _batch_lock = if is_multi_batch {
        if LATENCY_BATCH_RUNNING.load(Ordering::Relaxed) {
            LATENCY_CANCELLED.store(true, Ordering::Relaxed);
        }
        Some(
            LATENCY_BATCH_LOCK
                .get_or_init(|| tokio::sync::Mutex::new(()))
                .lock()
                .await,
        )
    } else {
        None
    };
    let _running_guard = if is_multi_batch {
        LATENCY_BATCH_RUNNING.store(true, Ordering::Relaxed);
        Some(AtomicFlagResetGuard(&LATENCY_BATCH_RUNNING))
    } else {
        None
    };

    // 重置取消标志
    if is_multi_batch {
        LATENCY_CANCELLED.store(false, Ordering::Relaxed);
    }

    // 平面必须就绪且覆盖本批 tag：否则整批节点都拿不到端口，全部记失败。
    // 「就绪」只看进程活着，快照可能停在旧订阅（排他切换时内核未运行），
    // ensure_plane_covering 会在零交集时自动刷新探测管线重试一次。
    let plane = match crate::probe::ensure_plane_covering(&app_handle, &node_tags).await {
        Ok(p) => p,
        Err(e) => {
            log::warn!("[speedtest] 探测面未就绪，延迟测试中止: {}", e);
            emit_latency_terminal(&app_handle, node_tags.len(), request_id);
            return Ok(ApiResponse::err(
                AppError::Sidecar(format!("探测面未就绪，无法测延迟: {}", e)),
                503,
            ));
        }
    };

    let total = node_tags.len();
    let version = plane.version().await;
    let (url, timeout, reuse, concurrency) = {
        let c = probe.config().await;
        (
            c.url.clone(),
            Duration::from_millis(c.timeout_ms),
            c.persistent_reuse,
            c.concurrency.max(1),
        )
    };

    // **有界温和派发**，不是一次性 spawn 全部节点。
    //
    // 1. 一次性 spawn 会让取消形同失效；
    // 2. 机场同一地区的多个节点常 CNAME 到同一台共享中转机（如 10 个节点共用一个
    //    `*-sg2-arm1` 中转 IP），若短时间内齐射 TLS/QUIC 握手，会触发远端中转机
    //    瞬时限流/UDP 丢包，导致批量测速大面积超时而单点测速全通。
    // 因此将初始窗口错峰拉长至 100ms、补位错峰 50ms，并在首轮结束后对超时节点做
    // 低并发（3 并发、150ms 错峰）自动补测。
    let mut results = HashMap::new();
    let mut pending_records = Vec::new();
    let mut done_index = 0usize;
    let window = concurrency.min(16).max(1);
    dispatch_latency_wave(
        &plane,
        node_tags.clone(),
        &url,
        timeout,
        reuse,
        window,
        LATENCY_INITIAL_STAGGER_MS,
        LATENCY_REFILL_STAGGER_MS,
        is_multi_batch,
        false,
        version,
        |tag, delay| {
            record_latency_result(
                &app_handle,
                &mut done_index,
                request_id,
                total,
                &mut results,
                &mut pending_records,
                tag,
                delay,
            );
        },
    )
    .await;

    // 未派发、端口失效及旧世代的结果不参与补测、不落库。终止哨兵结束 UI 进度。
    if node_tags.len() > 1 && !LATENCY_CANCELLED.load(Ordering::Relaxed) {
        let retry_tags: Vec<String> = node_tags
            .iter()
            .filter(|tag| results.get(*tag) == Some(&0))
            .cloned()
            .collect();
        if !retry_tags.is_empty() {
            log::info!(
                "[speedtest] 批量延迟首轮有 {} 个超时节点，启动低并发补测（并发 {}，错峰 {}ms）",
                retry_tags.len(),
                LATENCY_RETRY_CONCURRENCY,
                LATENCY_RETRY_STAGGER_MS
            );
            let mut recovered_count = 0usize;
            dispatch_latency_wave(
                &plane,
                retry_tags,
                &url,
                timeout,
                reuse,
                LATENCY_RETRY_CONCURRENCY,
                LATENCY_RETRY_STAGGER_MS,
                LATENCY_RETRY_STAGGER_MS,
                true,
                true,
                version,
                |tag, delay| {
                    if delay > 0 {
                        recovered_count += 1;
                        results.insert(tag.clone(), delay);
                        if let Some(entry) = pending_records.iter_mut().find(|(t, _)| *t == tag) {
                            entry.1 = delay;
                        } else {
                            pending_records.push((tag.clone(), delay));
                        }
                        let _ = app_handle.emit(
                            "latency-test-progress",
                            LatencyProgressPayload {
                                request_id,
                                current_index: total,
                                total,
                                current_node: tag,
                                delay,
                            },
                        );
                    }
                },
            )
            .await;
            if recovered_count > 0 {
                log::info!("[speedtest] 队尾低并发补测救回 {} 个节点", recovered_count);
            }
        }
    }

    emit_latency_terminal(&app_handle, total, request_id);

    // 攒批写库：300 节点原逐条 fsync，合并为单事务（spawn_blocking 不阻塞 async worker）
    if plane.version().await != version {
        return Ok(ApiResponse::ok(HashMap::new()));
    }
    if !pending_records.is_empty() {
        let records: Vec<(String, u64, u64, Option<u64>)> = pending_records
            .into_iter()
            .map(|(tag, delay)| (tag, 0, 0, Some(delay as u64)))
            .collect();
        tokio::task::spawn_blocking(move || {
            crate::core::stats_db::add_speedtest_records_batch(records);
        });
    }

    // 探测面在物理测量完成时提交一次。批次收尾只保存展示记录。
    log::info!(
        "延迟测试完成: 成功 {} / 失败 {} / 总计 {}",
        results.values().filter(|&&d| d > 0).count(),
        results.values().filter(|&&d| d == 0).count(),
        results.len()
    );

    Ok(ApiResponse::ok(results))
}

/// 剔除列表中的「策略组」tag，只保留真实节点
///
/// 组（selector / urltest / fallback）不是可测延迟的出口：对它取 delay 得到的是
/// **组当前所选节点**的延迟，写库后会被当成该节点自己的结果。实测历史库中因此
/// 出现过 `auto` / `SG-auto` 两条组 tag 记录（delay_ms=0）。
///
/// 内核不可达时返回 Err，由调用方决定策略（当前实现选择明确失败而非静默放行，
/// 因为放行等于把「未知是否为组」当作「是节点」处理，正是本函数要防的事）。
async fn filter_out_group_tags(
    client: &ClashApiClient,
    tags: Vec<String>,
) -> Result<Vec<String>, AppError> {
    let json = client.get_proxies().await?;
    let proxies = json
        .get("proxies")
        .and_then(|p| p.as_object())
        .ok_or_else(|| AppError::Network("ClashAPI /proxies 响应缺少 proxies 字段".into()))?;

    // 读不到类型的 tag 一律剔除：宁可少测，也不能把组当节点测
    let mut kept = Vec::with_capacity(tags.len());
    let mut dropped = Vec::new();
    for tag in tags {
        match proxies.get(&tag).and_then(|v| v.get("type")).and_then(|t| t.as_str()) {
            Some(t) if is_group_type(t) => dropped.push(tag),
            Some(_) => kept.push(tag),
            None => dropped.push(tag),
        }
    }
    if !dropped.is_empty() {
        log::info!(
            "[speedtest] 剔除 {} 个非节点 tag（策略组或已下线）: {:?}",
            dropped.len(),
            &dropped[..dropped.len().min(5)]
        );
    }
    Ok(kept)
}

/// sing-box ClashAPI 报告的策略组类型（不是可测延迟的真实出口）
fn is_group_type(t: &str) -> bool {
    matches!(
        t.to_ascii_lowercase().as_str(),
        "selector" | "urltest" | "fallback" | "loadbalance"
            | "direct" | "block" | "reject" | "dns"
    )
}

/// 判断是否为内置策略组或特殊出站名称（如 auto、balance、proxy、GLOBAL、DIRECT、REJECT 等）
pub fn is_builtin_or_special_group(tag: &str) -> bool {
    let lower = tag.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "auto"
            | "balance"
            | "loadbalance"
            | "load-balance"
            | "fallback"
            | "urltest"
            | "url-test"
            | "selector"
            | "select"
            | "proxy"
            | "proxies"
            | "global"
            | "direct"
            | "reject"
            | "block"
            | "dns"
            | "compatible"
            | "default"
    ) || lower.ends_with("-auto")
        || lower.ends_with("-fallback")
        || lower.ends_with("-balance")
        || lower.starts_with("custom-")
}

/// 判断节点是否为订阅服务商注入的虚假信息/公告节点（例如剩余流量、到期时间、官网地址等）
pub fn is_announcement_or_fake_node(tag: &str) -> bool {
    let s = tag.trim();
    if s.is_empty() {
        return true;
    }
    const FAKE_KEYWORDS: &[&str] = &[
        "官网",
        "网址",
        "地址",
        "到期",
        "剩余",
        "流量",
        "距离下次重置",
        "重置",
        "套餐",
        "通知",
        "公告",
        "更新",
        "发布",
        "客服",
        "群组",
        "频道",
        "永久有效",
        "expire",
        "traffic",
        "reset",
        "website",
        "notice",
    ];
    let lower = s.to_ascii_lowercase();
    for kw in FAKE_KEYWORDS {
        if lower.contains(kw) {
            return true;
        }
    }
    false
}

/// 综合判断：是否为不可测速的虚拟/策略组/公告节点
pub(crate) fn is_untestable_node(tag: &str) -> bool {
    is_builtin_or_special_group(tag) || is_announcement_or_fake_node(tag)
}

/// 单节点延迟测量任务
///
/// 并发预算由平面持有（与后台探测共用同一个信号量），本批不再另设：两个独立
/// 信号量会叠加到 2× 并发，在同一个 sing-box 进程里互相抬高分子，而后台样本
/// 正是选点器的输入。
async fn measure_tag(
    plane: ProbePlane,
    tag: String,
    url: String,
    timeout: Duration,
    reuse: bool,
    batch: bool,
    retry: bool,
    version: (u64, u64),
) -> (String, Option<u16>) {
    let cancelled = || batch && LATENCY_CANCELLED.load(Ordering::Relaxed);
    if cancelled() || plane.version().await != version {
        return (tag, None);
    }
    let measurement = async {
        let started = std::time::Instant::now();
        let mut result = plane
            .measure_attempt(&tag, &url, timeout, reuse, retry)
            .await;
        if matches!(result, Some(ProbeOutcome::Failure(_)))
            && !cancelled()
            && started.elapsed() + Duration::from_millis(400) < timeout
        {
            tokio::time::sleep(Duration::from_millis(180)).await;
            if !cancelled() && plane.version().await == version {
                result = plane
                    .measure_attempt(&tag, &url, timeout, reuse, true)
                    .await;
            }
        }
        result
    };
    let result = tokio::select! {
        biased;
        _=async{while !cancelled(){tokio::time::sleep(Duration::from_millis(25)).await;}},if batch=>None,
        r=measurement=>r,
    };
    if cancelled() || plane.version().await != version {
        return (tag, None);
    }
    (
        tag,
        result.map(|r| match r {
            ProbeOutcome::Success(rtt) => rtt,
            ProbeOutcome::Failure(_) => 0,
        }),
    )
}

fn emit_latency_terminal(app: &AppHandle, total: usize, request_id: Option<u64>) {
    if let Err(e) = app.emit(
        "latency-test-progress",
        LatencyProgressPayload {
            request_id,
            current_index: total,
            total,
            current_node: String::new(),
            delay: 0,
        },
    ) {
        log::warn!("[speedtest] 发送延迟测试终止事件失败: {}", e);
    }
}

fn record_latency_result(
    app: &AppHandle,
    done_index: &mut usize,
    request_id: Option<u64>,
    total: usize,
    results: &mut HashMap<String, u16>,
    pending: &mut Vec<(String, u16)>,
    tag: String,
    delay: u16,
) {
    *done_index += 1;
    let _ = app.emit(
        "latency-test-progress",
        LatencyProgressPayload {
            request_id,
            current_index: (*done_index).min(total),
            total,
            current_node: tag.clone(),
            delay,
        },
    );
    results.insert(tag.clone(), delay);
    pending.push((tag, delay));
}

/// 仅持久化与联动有效的吞吐测速结果（判据与批量路径共用 `speedtest::is_valid_throughput`）。
///
/// 单点命令要 await 写库：旧实现是同步落库，前端拿到测速结果后若立即读
/// 「每节点最新速度」，记录必须已经在库里（同步→异步不能变成可见性回退）。
async fn record_valid_throughput(
    app_handle: &tauri::AppHandle,
    node_tag: &str,
    res: &ThroughputResult,
) {
    if let Some(write) = crate::speedtest::record_valid_result(app_handle, node_tag, res) {
        let _ = write.await;
    }
}

/// 单节点吞吐量测速（重平面零打扰路径；订阅池未命中降级 selector 切换）
#[tauri::command]
pub async fn speedtest_run_single(
    app_handle: tauri::AppHandle,
    node_tag: String,
) -> Result<ApiResponse<ThroughputResult>, AppError> {
    let node_tag = node_tag.trim().to_string();
    if node_tag.is_empty() {
        return Ok(ApiResponse::err(
            AppError::Validation("节点名称不能为空".to_string()),
            400,
        ));
    }
    if is_untestable_node(&node_tag) {
        log::warn!("[speedtest] 拒绝为策略组/公告节点执行单点测速: [{}]", node_tag);
        return Ok(ApiResponse::err(
            AppError::Validation(format!("节点 [{}] 为策略组或公告节点，无法执行测速", node_tag)),
            400,
        ));
    }
    info!("开始对节点 [{}] 运行单体吞吐量测速...", node_tag);
    let mixed_port = crate::speedtest::get_mixed_port(&app_handle);
    // 用户选择的下载数据源（设置页 speed_test_url；支持预设回退与自定义地址）
    let settings = crate::commands::settings::settings_get_internal(&app_handle);
    let test_url = settings.speed_test_url.clone();
    let include_upload = settings.speedtest_include_upload;
    let parallel_updown = settings.speedtest_parallel_updown;
    let download_cap_mb = settings.speedtest_download_mb_cap as u64;
    // ---- 主路径：重平面（常驻专属内核，按 tag 取端口）----
    //
    // 旧路径每次单点测速都要拉一个 test-core、持全局锁、错开 +1000 端口段——
    // 用户点一下可能要先等批量测速让锁（最长 20-40 分钟）。现在实例常驻，取
    // 端口即测；互斥只占一个时隙，排队上限是一个并发块的测速时间。
    //
    // 单点也装**全池**（不是只装被测那一个）：实例常驻且与批量共用同一份端口
    // 映射，改成按需小子集只会让单点↔批量交替时指纹反复变化、每次重启。实测
    // 355 节点池冷启动：装全池 148~176ms、装 1 节点 123~236ms——耗时由就绪探测
    // 轮询主导，与入站数量无关，改了不省时间（TD-10 取证 2026-10-22）。
    let plane: Arc<ThroughputPlane> = app_handle
        .state::<Arc<ThroughputPlane>>()
        .inner()
        .clone();
    let pool = crate::commands::subscription::collect_active_outbounds().unwrap_or_default();
    let valid_nodes: Vec<crate::core::parser::ParsedOutbound> = pool
        .iter()
        .filter(|n| crate::core::parser::is_valid_proxy_node(n))
        .cloned()
        .collect();
    let in_pool = valid_nodes.iter().any(|n| n.tag == node_tag);
    if !in_pool {
        log::warn!("[speedtest] 节点 [{}] 不在当前有效代理节点列表中，拒绝执行测速", node_tag);
        return Ok(ApiResponse::err(
            AppError::Validation(format!("节点 [{}] 不在当前有效代理节点列表中，无法执行测速", node_tag)),
            400,
        ));
    }
    if in_pool {
        if plane
            .ensure_ready(&valid_nodes, settings.test_core_port_base)
            .await
            .is_ok()
        {
            // 单点用 5 秒探测时长（批量 3 秒）：单点更看重读数稳定而非总耗时。
            // 测速打满宽带可能挤占主实例探活，用 full_suspend 防止健康守卫误判切换。
            // resolve 必须在**拿到时隙之后**由平面内部完成：先取端口再排队等时隙
            // 的话，排队那几秒里平面可能已重建，打出去的就是旧端口。
            let _suspend = crate::probe::full_suspend(&app_handle).await;
            let key = node_tag.clone();
            let url_owned = test_url.clone();
            let result = plane
                .measure_in_slot(&node_tag, move |port| {
                    let tag = key.clone();
                    let url = url_owned.clone();
                    async move {
                        run_single_throughput_test_with_options(
                            &tag,
                            5,
                            port,
                            &url,
                            parallel_updown,
                            download_cap_mb,
                            include_upload,
                            DEFAULT_DOWNLOAD_STREAMS,
                        )
                        .await
                    }
                })
                .await;
            match result {
                Some(Ok(res)) => {
                    record_valid_throughput(&app_handle, &node_tag, &res).await;
                    info!("[speedtest] 单节点测速完成（重平面）: [{}]", node_tag);
                    return Ok(ApiResponse::ok(res));
                }
                Some(Err(e)) => {
                    return Ok(ApiResponse::err(format!("单节点测速失败: {}", e), 500))
                }
                // 节点已不在映射里（订阅刚刷新）：不是节点坏了，落降级路径
                None => {
                    log::warn!("[speedtest] 节点 [{}] 已不在重平面映射，降级 selector 路径", node_tag);
                }
            }
        } else {
            log::warn!("[speedtest] 重平面拉起失败，单节点测速降级 selector 路径");
        }
    }

    // ---- 降级路径：selector 临时切换（v1 语义） ----
    // 吞吐测速经本地 mixed 端口发起，流量走 selector 当前选中节点。
    // 单节点测速必须先把所在 selector 组切换到目标节点，否则测的是
    // 用户当前选中的其他节点（历史缺陷：测速结果张冠李戴）。
    // 挂起用 RAII 句柄：这条路径上有两个提前 return，布尔接口要求每个都记得写回
    // false，漏一次就等于优选与守卫永久停摆。
    // 锁序固定：先出口轮换互斥，再取重平面时隙（与批量降级路径同序，不成环）。
    // 降级测的是用户真实出口，与平面测速同属重流量，并发即两边数字一起失真。
    let _rotation = crate::core::egress_rotation::rotation_lock().lock().await;
    let _suspend = crate::probe::full_suspend(&app_handle).await;
    let client = ClashApiClient::default().rotation_client();
    let mut restored: Option<(String, String)> = None; // (group_tag, original_now)
    if let Ok(proxies) = client.get_proxies().await {
        if let Some(proxies) = proxies.get("proxies").and_then(|p| p.as_object()) {
            let group = proxies.iter().find(|(_, v)| {
                v.get("type").and_then(|t| t.as_str()) == Some("Selector")
                    && v.get("all").and_then(|a| a.as_array())
                        .map(|a| a.iter().any(|t| t.as_str() == Some(node_tag.as_str())))
                        .unwrap_or(false)
            });
            if let Some((g_tag, g_val)) = group {
                let original_now = g_val.get("now").and_then(|n| n.as_str()).unwrap_or("").to_string();
                if original_now != node_tag {
                    if let Err(e) = client.select_node(g_tag, &node_tag).await {
                        return Ok(ApiResponse::err(format!("无法切换到目标节点进行测速: {}", e), 500));
                    }
                    restored = Some((g_tag.clone(), original_now));
                    info!("单节点测速: [{}] 临时切换 selector [{}]（结束后还原）", node_tag, g_tag);
                }
            } else {
                log::warn!("[speedtest] 节点 [{}] 不在任何 Selector 组中，按当前出站测速", node_tag);
            }
        }
    }

    // 降级测的是用户真实出口，同样必须占重平面时隙（经 with_slot，漏一行
    // 编译器不会报）；批量测速在飞时这里就排队。
    let result = plane
        .with_slot(|| {
            run_single_throughput_test_with_options(
                &node_tag,
                5,
                mixed_port,
                &test_url,
                parallel_updown,
                download_cap_mb,
                include_upload,
                DEFAULT_DOWNLOAD_STREAMS,
            )
        })
        .await;

    if client.interrupted() {
        return Ok(ApiResponse::err("出口选择已变化，测速结果已丢弃", 409));
    }
    // 持久化有效单节点测速历史（0 bps 失败不写库、不覆盖已有高速权重）
    if let Ok(ref res) = result {
        record_valid_throughput(&app_handle, &node_tag, res).await;
    }

    // 还原用户原选中节点（重试一次 + 两次失败显式告警，判据见 egress_rotation）
    if let Some((g_tag, original_now)) = restored {
        crate::core::egress_rotation::restore_egress(
            &client,
            &g_tag,
            &original_now,
            "单点测速",
        )
        .await;
    }
    // 挂起句柄 _suspend 与轮换锁 _rotation 随本函数作用域 drop，顺序与获取相反

    match result {
        Ok(res) => Ok(ApiResponse::ok(res)),
        Err(e) => Ok(ApiResponse::err(format!("单节点测速失败: {}", e), 500)),
    }
}

/// 批量测速（串行调度）
#[tauri::command]
pub async fn speedtest_run_batch(
    app_handle: AppHandle,
    scheduler: State<'_, Arc<SpeedTestScheduler>>,
    group_tag: String,
    node_tags: Vec<String>,
) -> Result<ApiResponse<()>, AppError> {
    // 过滤非物理/策略组/公告虚拟节点
    let node_tags: Vec<String> = node_tags
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|tag| !tag.is_empty() && !is_untestable_node(tag))
        .collect();

    // 空节点列表直接报错，避免启动空批次（调度器会立刻"完成"让前端误判成功）
    if node_tags.is_empty() {
        return Ok(ApiResponse::err(
            AppError::Validation("节点列表中不含可测试的真实物理节点".to_string()),
            400,
        ));
    }
    info!("启动批量测速队列，分组: {}, 过滤后有效物理节点数量: {}", group_tag, node_tags.len());
    let _ = scheduler.run_batch(app_handle, group_tag, node_tags).await;
    Ok(ApiResponse::ok(()))
}

/// 取消批量测速
#[tauri::command]
pub async fn speedtest_cancel_batch(
    scheduler: State<'_, Arc<SpeedTestScheduler>>,
) -> Result<ApiResponse<()>, AppError> {
    info!("取消正在运行的批量测速任务");
    scheduler.cancel();
    Ok(ApiResponse::ok(()))
}

/// 获取已缓存的测速结果
#[tauri::command]
pub async fn speedtest_get_results(
    scheduler: State<'_, Arc<SpeedTestScheduler>>,
) -> Result<ApiResponse<HashMap<String, ThroughputResult>>, AppError> {
    // 内存缓存是本会话最新值；启动/重启时再用 SQLite 最近记录补齐。
    let mut results = scheduler.get_results();
    match crate::core::stats_db::get_latest_speedtest_per_node() {
        Ok(persisted) => {
            for (tag, record) in persisted {
                results.entry(tag).or_insert_with(|| ThroughputResult {
                    network: crate::probe::scheduler::network_epoch(),
                    download_bps: record.download_bps,
                    upload_bps: record.upload_bps,
                    tested_at: record.tested_at,
                });
            }
        }
        Err(e) => log::warn!("[speedtest] 读取持久化测速结果失败: {}", e),
    }
    Ok(ApiResponse::ok(results))
}

/// 获取探测表中已缓存的延迟结果快照（与 speedtest_get_results 对称）
#[tauri::command]
pub async fn speedtest_get_latency_results(
    probe: State<'_, Arc<ProbeScheduler>>,
) -> Result<ApiResponse<HashMap<String, u32>>, AppError> {
    let snapshot = probe.table().read().await.latency_snapshot();
    Ok(ApiResponse::ok(snapshot))
}

/// 查询节点测速历史（SQLite 持久化，时间倒序）
#[tauri::command]
pub async fn speedtest_get_history(
    node_tag: String,
    limit: Option<u32>,
) -> Result<ApiResponse<Vec<crate::core::stats_db::SpeedtestRecord>>, AppError> {
    let limit = limit.unwrap_or(20);
    match crate::core::stats_db::get_speedtest_history(&node_tag, limit) {
        Ok(records) => Ok(ApiResponse::ok(records)),
        Err(e) => Ok(ApiResponse::err(format!("查询测速历史失败: {}", e), 500)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancel_after_ten_keeps_remaining_ninety_healthy() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                    .await;
            }
        });
        let probe = crate::probe::ProbeScheduler::default();
        let plane = probe.plane();
        let names: Vec<_> = (0..100).map(|i| format!("node-{i}")).collect();
        let table = probe.table();
        {
            let mut t = table.write().await;
            t.reset_to(&names, 1);
            for tag in &names {
                t.get_mut(tag).unwrap().record_success(88, 2);
            }
        }
        plane
            .set_ports(names.iter().map(|n| (n.clone(), port)).collect())
            .await;
        LATENCY_CANCELLED.store(false, Ordering::SeqCst);
        let mut done = 0;
        dispatch_latency_wave(
            &plane,
            names.clone(),
            "http://example.test/generate_204",
            Duration::from_secs(1),
            false,
            1,
            0,
            0,
            true,
            false,
            plane.version().await,
            |_, delay| {
                assert!(delay > 0);
                done += 1;
                if done == 10 {
                    LATENCY_CANCELLED.store(true, Ordering::SeqCst);
                }
            },
        )
        .await;
        LATENCY_CANCELLED.store(false, Ordering::SeqCst);
        server.abort();
        assert_eq!(done, 10);
        let t = table.read().await;
        for name in &names[10..] {
            let n = t.get(name).unwrap();
            assert_eq!(
                (
                    n.last_ok_at,
                    n.rtt_ms,
                    n.last_failed_at,
                    n.evidence.measurement
                ),
                (Some(2), Some(88), None, 0)
            );
        }
    }

    #[test]
    fn group_type_detection_covers_all_sing_box_group_kinds() {
        // 策略组一律不可测延迟：对它取 delay 得到的是「组当前所选节点」的延迟，
        // 写库后会被当成该节点的结果（实测历史库出现过 auto / SG-auto 两条）
        for t in ["Selector", "URLTest", "Fallback", "LoadBalance", "Direct", "Block", "Reject", "DNS"] {
            assert!(is_group_type(t), "{} 应被识别为组", t);
        }
        // 真实节点类型不得被误判为组
        for t in ["AnyTLS", "Hysteria2", "Shadowsocks", "Trojan", "VMess", "VLESS", "TUIC"] {
            assert!(!is_group_type(t), "{} 是真实节点，不应被剔除", t);
        }
        // 大小写不敏感（ClashAPI 返回大小写不统一）
        assert!(is_group_type("selector") && is_group_type("URLTEST"));
    }

    #[test]
    fn untestable_node_filters_special_groups_and_announcements() {
        for group in ["auto", "balance", "SG-auto", "HK-fallback", "custom-Gemini可用", "GLOBAL", "DIRECT", "REJECT", "PROXY"] {
            assert!(is_builtin_or_special_group(group), "{} 应被识别为特殊组", group);
            assert!(is_untestable_node(group), "{} 应被识别为不可测节点", group);
        }
        for fake in [
            "认准官网地址：abc.com",
            "套餐到期：2026-12-31",
            "剩余流量：100GB",
            "通知：近期节点维护",
            "发布页",
            "官方客服",
            "永久有效",
        ] {
            assert!(is_announcement_or_fake_node(fake), "{} 应被识别为虚假/公告节点", fake);
            assert!(is_untestable_node(fake), "{} 应被识别为不可测节点", fake);
        }
        for real in ["香港 01 [Hysteria2]", "日本 02 [AnyTLS]", "新加坡 03 [Shadowsocks]", "美国 04 [VLESS]"] {
            assert!(!is_builtin_or_special_group(real), "{} 是真实节点", real);
            assert!(!is_announcement_or_fake_node(real), "{} 是真实节点", real);
            assert!(!is_untestable_node(real), "{} 不应被过滤", real);
        }
    }
}
