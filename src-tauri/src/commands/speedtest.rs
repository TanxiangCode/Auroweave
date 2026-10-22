/// IPC 命令 — 智能测速
/// 作者: TanXiang
use crate::core::clash_api::ClashApiClient;
use crate::error::{ApiResponse, AppError};
use crate::probe::scheduler::{ProbeOutcome, ProbePlane, ProbeScheduler};
use crate::speedtest::plane::ThroughputPlane;
use crate::speedtest::scheduler::SpeedTestScheduler;
use crate::speedtest::throughput::run_single_throughput_test_with_url;
use crate::speedtest::ThroughputResult;
use log::info;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};

/// 批量延迟测试取消标志
static LATENCY_CANCELLED: AtomicBool = AtomicBool::new(false);

/// 批量延迟测试实时进度事件负载
#[derive(Clone, serde::Serialize)]
pub struct LatencyProgressPayload {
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
) -> Result<ApiResponse<HashMap<String, u16>>, AppError> {
    log::info!(
        "触发 [{}] 分组共 {} 个节点的延迟测试（轻平面）",
        group_tag,
        node_tags.len()
    );

    // 空节点列表直接报错，避免启动"0 个节点"的空批次让前端误以为测试完成
    if node_tags.is_empty() {
        return Ok(ApiResponse::err(
            AppError::Validation("节点列表为空，无需执行延迟测试".to_string()),
            400,
        ));
    }

    let clash_client = Arc::new(ClashApiClient::default());

    // 防御：剔除「策略组」tag。组不是可测延迟的真实出口，测它会得到组当前
    // 所选节点的延迟，并被当成该节点的结果写库——实测历史库中出现过
    // `auto` / `SG-auto` 两条组 tag 记录（stats.dat delay_ms=0），
    // 污染节点存活趋势并让后续统计失真。
    // 前端已按 type 过滤，这里是后端兜底（单节点测速入口无此前端过滤）。
    let node_tags = match filter_out_group_tags(&clash_client, node_tags).await {
        Ok(v) => v,
        Err(e) => {
            log::warn!("[speedtest] 读取策略组类型失败，跳过组 tag 过滤: {}", e);
            return Ok(ApiResponse::err(
                AppError::Network(format!("无法校验节点列表（策略组类型读取失败）: {}", e)),
                502,
            ));
        }
    };
    if node_tags.is_empty() {
        return Ok(ApiResponse::err(
            AppError::Validation("节点列表中不含可测试的真实节点".to_string()),
            400,
        ));
    }

    // 重置取消标志
    LATENCY_CANCELLED.store(false, Ordering::Relaxed);

    // 测速前轻量刷新本地系统 DNS 缓存（环境自洁，杜绝旧客户端 Fake-IP 残留导致 15 秒假死）
    // 走 spawn_blocking：其内部是 Command::output() 同步等子进程退出，直接在 async
    // 命令里调用会占住一个 tokio worker。await 保住「刷新先于探测发出」的顺序。
    let _ = tokio::task::spawn_blocking(crate::system::sysproxy::flush_system_dns_cache).await;

    // 平面必须就绪：否则整批节点都拿不到端口，全部记失败
    if let Err(e) = probe.ensure_plane().await {
        emit_latency_terminal(&app_handle, node_tags.len());
        return Ok(ApiResponse::err(
            AppError::Sidecar(format!("探测面未就绪，无法测延迟: {}", e)),
            503,
        ));
    }

    let total = node_tags.len();
    let (url, timeout, reuse, concurrency) = {
        let c = probe.config().await;
        (
            c.url.clone(),
            Duration::from_millis(c.timeout_ms),
            c.persistent_reuse,
            c.concurrency.max(1),
        )
    };
    let plane = probe.plane();

    // **有界派发**，不是一次性 spawn 全部节点。
    //
    // 一次性 spawn 会让取消形同失效：389 个任务瞬间全部通过取消检查、然后全堵在
    // 平面的并发信号量里排队，取消标志置位后它们仍会逐个拿到许可把测量跑完。
    // 现在同时存活的派发任务不超过 `concurrency * 2`，每完成一个才补一个，补位
    // 前检查取消——取消后在飞的自然收尾，未派发的直接记 0（下方补位循环）。
    let mut queue = node_tags.clone().into_iter();
    let mut join_set = tokio::task::JoinSet::new();
    let mut in_flight = 0usize;
    let window = concurrency.saturating_mul(2);
    while in_flight < window {
        let Some(tag) = queue.next() else { break };
        in_flight += 1;
        join_set.spawn(measure_tag(
            plane.clone(),
            tag,
            url.clone(),
            timeout,
            reuse,
        ));
    }

    let mut results = HashMap::new();
    let mut pending_records = Vec::new();
    let mut done_index = 0usize;
    while let Some(joined) = join_set.join_next().await {
        if let Ok((tag, delay)) = joined {
            record_latency_result(
                &app_handle,
                &mut done_index,
                total,
                &mut results,
                &mut pending_records,
                tag,
                delay,
            );
        }
        in_flight = in_flight.saturating_sub(1);
        if LATENCY_CANCELLED.load(Ordering::Relaxed) {
            continue; // 取消后不再补位
        }
        if let Some(tag) = queue.next() {
            in_flight += 1;
            join_set.spawn(measure_tag(
                plane.clone(),
                tag,
                url.clone(),
                timeout,
                reuse,
            ));
        }
    }

    // 取消后未派发的节点、以及任务 panic 等异常未覆盖的节点，一律补 0，
    // 保证进度事件数与 total 一致。与测速/解锁统一使用空节点终止哨兵：前端
    // 不能只依赖 invoke Promise 的 finally——大批量任务若前端保护性超时，
    // 迟到的进度事件仍会到达，必须有后端权威终止事件收尾。
    for tag in &node_tags {
        if !results.contains_key(tag) {
            record_latency_result(
                &app_handle,
                &mut done_index,
                total,
                &mut results,
                &mut pending_records,
                tag.clone(),
                0,
            );
        }
    }
    emit_latency_terminal(&app_handle, total);

    // 攒批写库：300 节点原逐条 fsync，合并为单事务（spawn_blocking 不阻塞 async worker）
    if !pending_records.is_empty() {
        let records: Vec<(String, u64, u64, Option<u64>)> = pending_records
            .into_iter()
            .map(|(tag, delay)| (tag, 0, 0, Some(delay as u64)))
            .collect();
        tokio::task::spawn_blocking(move || {
            crate::core::stats_db::add_speedtest_records_batch(records);
        });
    }

    // 回灌探测表。手动批与后台探测现在同口径，回灌不会给表引入第二种样本。
    // 失败用 record_manual_failure（不增 fail_streak、不进退避）：一次失败不
    // 代表节点真死，指数退避会让健康节点长期缺席自动切换的候选池。退避是
    // 后台探测的职责——它按 FailureClass 分类决定。
    //
    // 合流场景下同一次测量会被写两遍（后台那一遍带退避语义）：record_success
    // 多推一个样本，32 窗口取中位数下影响可忽略。
    {
        let table = probe.table();
        let mut t = table.write().await;
        let now = chrono::Utc::now().timestamp_millis();
        for (tag, delay) in &results {
            if let Some(n) = t.get_mut(tag) {
                if *delay > 0 {
                    n.record_success(*delay, now);
                } else {
                    n.record_manual_failure(now);
                }
            }
        }
    }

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
) -> (String, u16) {
    if LATENCY_CANCELLED.load(Ordering::Relaxed) {
        return (tag, 0);
    }
    let delay = match plane.measure_node(&tag, &url, timeout, reuse).await {
        Some(ProbeOutcome::Success(rtt)) => rtt,
        _ => 0,
    };
    (tag, delay)
}

fn emit_latency_terminal(app: &AppHandle, total: usize) {
    if let Err(e) = app.emit(
        "latency-test-progress",
        LatencyProgressPayload {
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
            current_index: (*done_index).min(total),
            total,
            current_node: tag.clone(),
            delay,
        },
    );
    results.insert(tag.clone(), delay);
    pending.push((tag, delay));
}

/// 测速的 selector 降级路径会临时切换主实例出站组——期间必须挂起
/// AutoSelector 与健康守卫：否则自动优选会把正在测的节点切走（测速结果
/// 张冠李戴），守卫还会对临时切换的坏节点触发伪故障转移。
pub(crate) async fn set_probe_suspended(app: &AppHandle, on: bool) {
    if let Some(sch) = app
        .try_state::<std::sync::Arc<crate::probe::scheduler::ProbeScheduler>>()
        .map(|s| s.inner().clone())
    {
        sch.set_suspended(on).await;
    }
}

/// 单节点吞吐量测速（test-core 零打扰路径；订阅池未命中降级 selector 切换）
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
    info!("开始对节点 [{}] 运行单体吞吐量测速...", node_tag);
    let mixed_port = crate::speedtest::get_mixed_port(&app_handle);
    // 用户选择的下载数据源（设置页 speed_test_url；支持预设回退与自定义地址）
    let settings = crate::commands::settings::settings_get_internal(&app_handle);
    let test_url = settings.speed_test_url.clone();
    let parallel_updown = settings.speedtest_parallel_updown;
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
    if in_pool {
        if plane
            .ensure_ready(&valid_nodes, settings.test_core_port_base)
            .await
            .is_ok()
        {
            if let Some((port, _epoch)) = plane.resolve(&node_tag).await {
                // 单点用 5 秒探测时长（批量 3 秒）：单点更看重读数稳定而非总耗时
                let result = plane
                    .with_slot(|| {
                        run_single_throughput_test_with_url(
                            &node_tag,
                            5,
                            port,
                            &test_url,
                            parallel_updown,
                        )
                    })
                    .await;
                match result {
                    Ok(res) => {
                        crate::core::stats_db::add_speedtest_record(
                            &node_tag,
                            res.download_bps,
                            res.upload_bps,
                            None,
                        );
                        info!("[speedtest] 单节点测速完成（重平面）: [{}]", node_tag);
                        return Ok(ApiResponse::ok(res));
                    }
                    Err(e) => return Ok(ApiResponse::err(format!("单节点测速失败: {}", e), 500)),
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
    // 全程挂起自动切换/守卫：测速结束（含提前失败）必须恢复。
    // 锁序固定：先出口轮换互斥，再取重平面时隙（与批量降级路径同序，不成环）。
    // 降级测的是用户真实出口，与平面测速同属重流量，并发即两边数字一起失真。
    let _rotation = crate::core::egress_rotation::rotation_lock().lock().await;
    set_probe_suspended(&app_handle, true).await;
    let client = ClashApiClient::default();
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
                        set_probe_suspended(&app_handle, false).await;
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
            run_single_throughput_test_with_url(&node_tag, 5, mixed_port, &test_url, parallel_updown)
        })
        .await;

    // 持久化单节点测速历史
    if let Ok(ref res) = result {
        crate::core::stats_db::add_speedtest_record(&node_tag, res.download_bps, res.upload_bps, None);
    }

    // 还原用户原选中节点（失败重试一次：停留在被测节点比还原失败更糟）
    if let Some((g_tag, original_now)) = restored {
        if !original_now.is_empty() {
            if let Err(e) = client.select_node(&g_tag, &original_now).await {
                log::warn!("[speedtest] 还原节点选择失败（重试一次）: {}", e);
                tokio::time::sleep(Duration::from_millis(500)).await;
                if let Err(e2) = client.select_node(&g_tag, &original_now).await {
                    log::error!("[speedtest] 还原节点选择两次失败，用户可能停留在被测节点: {}", e2);
                }
            }
        }
    }
    set_probe_suspended(&app_handle, false).await;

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
    // 空节点列表直接报错，避免启动空批次（调度器会立刻"完成"让前端误判成功）
    if node_tags.is_empty() {
        return Ok(ApiResponse::err(
            AppError::Validation("节点列表为空，无法启动批量测速".to_string()),
            400,
        ));
    }
    info!("启动批量测速队列，分组: {}, 节点数量: {}", group_tag, node_tags.len());
    scheduler.run_batch(app_handle, group_tag, node_tags).await;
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

    use super::*;

}
