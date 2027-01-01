/// 串行批量测速调度器
/// 作者: TanXiang
///
/// 双路径（plans/plan-R2-dual-plane-test-architecture.md Phase 3）：
/// - 主路径 **重平面**（`super::plane::ThroughputPlane`）：常驻（空闲回收）专属
///   内核，每节点一个钉死端口，按 tag 查；selector/用户流量零打扰。并发受
///   settings.speedtest_test_concurrency 控制（默认 1 = 串行，并发会互相抢带宽
///   致数值失真——这里保留上限 4 只作用户显式选择，不是提速手段）
/// - 降级路径：重平面不可用或节点已不在映射里，走 v1 selector 轮换
///
/// 串行语义：`ThroughputPlane::acquire()` 的时隙锁，**按并发块获取/释放**。
/// 锁序固定为 rotation_lock → plane 时隙，两处降级路径同序，不构成环形等待。
use super::{
    record_valid_result, throughput::{run_single_throughput_test_with_options, DEFAULT_DOWNLOAD_STREAMS},
    BatchProgress, ThroughputResult,
};
use crate::core::clash_api::ClashApiClient;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::{Emitter, Manager};
use tokio::sync::mpsc;
use log::{info, warn};

/// 批量吞吐测速块内多路并发节点之间的启动错峰（毫秒）
const THROUGHPUT_INTRA_CHUNK_STAGGER_MS: u64 = 200;
/// 批量吞吐测速相邻节点/批次之间的冷却间隔（毫秒），便于连接排空并削平握手尖峰
const THROUGHPUT_INTER_CHUNK_COOLDOWN_MS: u64 = 150;
/// 队尾低并发补测：首轮 0 读数节点的复测并发
const THROUGHPUT_RETRY_CONCURRENCY: usize = 2;
/// 队尾补测单节点下载流数（低并发环境无需多流拉满，能救回瞬时失败即可）
const THROUGHPUT_RETRY_STREAMS: usize = 2;
/// 队尾补测节点间启动错峰（毫秒）
const THROUGHPUT_RETRY_STAGGER_MS: u64 = 200;
/// 批量并发的下载流总预算：节点级并发 × 每节点流数不得超过此值
/// （实测并发 4 × 4 流 = 16 路齐射时机场出口与测速源被打满，首包超时大面积归零）
const THROUGHPUT_BATCH_STREAM_BUDGET: usize = 8;

/// 按节点级并发换算每节点下载流数。
///
/// 串行（并发 1）沿用单节点默认流数；并发 N 路时单节点压到 预算/N 条并保底
/// 2 条（2 条已足够克服单流拥塞窗口爬坡，再少就测不出真实带宽）。用户显式
/// 设置的节点并发不被静默降级，压力由每节点流数分摊。
fn batch_download_streams(concurrency: usize) -> usize {
    if concurrency <= 1 {
        return DEFAULT_DOWNLOAD_STREAMS;
    }
    (THROUGHPUT_BATCH_STREAM_BUDGET / concurrency).clamp(2, DEFAULT_DOWNLOAD_STREAMS)
}

/// 取消信号闩锁：mpsc 消息是一次性消耗品，`try_recv`/`recv` 取走后通道就空了。
/// 多层嵌套循环（并发块 → 块内节点 → 队尾补测）各自探测时，先探测到的层级会
/// 把信号取走，后探测的层级再 `try_recv` 只会得到 `Empty` 而误判「未取消」——
/// 于是补测照跑、剩余块照派发，取消形同失效。因此所有探测统一折进调用方持有
/// 的 bool，后续只看该标志（`recv` 分支同样只置标志，不靠再次探测）。
fn poll_cancel(rx: &mut mpsc::Receiver<()>, cancelled: &mut bool) -> bool {
    if !*cancelled && rx.try_recv().is_ok() {
        *cancelled = true;
    }
    *cancelled
}

pub struct SpeedTestScheduler {
    cancel_tx: Arc<Mutex<Option<mpsc::Sender<()>>>>,
    results_cache: Arc<Mutex<HashMap<String, ThroughputResult>>>,
    running: Arc<std::sync::atomic::AtomicBool>,
}

impl SpeedTestScheduler {
    pub fn new() -> Self {
        Self {
            cancel_tx: Arc::new(Mutex::new(None)),
            results_cache: Arc::new(Mutex::new(HashMap::new())),
            running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// 当前是否有批量吞吐测速正在运行
    pub fn is_running(&self) -> bool {
        self.running.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 批量测速入口：重平面零打扰路径，失败降级 selector 轮换
    pub async fn run_batch(
        &self,
        app: tauri::AppHandle,
        group_tag: String,
        node_tags: Vec<String>,
    ) -> tokio::task::JoinHandle<()> {
        // 取消上一轮任务，避免两轮并发互相污染
        self.cancel();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let (tx, mut rx) = mpsc::channel::<()>(1);
        *self.cancel_tx.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);

        let cache = self.results_cache.clone();
        let clash_client = ClashApiClient::default();
        let mixed_port = super::get_mixed_port(&app);
        // 用户设置的测速数据源（设置页 speed_test_url；空串回退内置 Cloudflare）
        let settings = crate::commands::settings::settings_get_internal(&app);
        let test_url = settings.speed_test_url.clone();
        let port_base = settings.test_core_port_base;
        // 吞吐并发默认 1（串行）：并发抢带宽数值失真；上限 4 防误配拖垮全批
        let concurrency = (settings.speedtest_test_concurrency.max(1) as usize).min(4);
        // 批量并发的总下载流预算：节点级并发 × 每节点流数不得超过预算
        // （实测并发 4 × 4 流 = 16 路齐射时首包超时大面积归零，串行则几乎全通）。
        let batch_streams = batch_download_streams(concurrency);
        // 是否包含上传测速（默认关，仅测下行）
        let include_upload = settings.speedtest_include_upload;
        // 上下行并行测速（O-6，默认关保精度）
        let parallel_updown = settings.speedtest_parallel_updown;
        // 单节点下载字节上限（0=不限）
        let download_cap_mb = settings.speedtest_download_mb_cap as u64;
        let plane: Arc<super::plane::ThroughputPlane> = app
            .state::<Arc<super::plane::ThroughputPlane>>()
            .inner()
            .clone();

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
            let total = node_tags.len();
            let mut cancelled = false;
            let mut done_index: usize = 0;
            // 本批真正处理过的节点。降级路径的「还差谁」必须按这个集合算，不能按
            // `results_cache` 的键——那是跨批次常驻的，上一批测过的节点这一批即使
            // 已从平面消失，也会被当成"已测"而跳过降级（用户看到的就是上批的旧数）。
            let mut batch_done: std::collections::HashSet<String> =
                std::collections::HashSet::with_capacity(total);
            // 首轮 0 读数节点（并发互抢失败候选），主路径结束后低并发复测一轮
            let mut zero_reading_tags: Vec<String> = Vec::new();

            // ---- 主路径：重平面（N 入站/N 出站逐条钉死，按 tag 查端口）----
            //
            // 旧实现自拉 test-core、并整批持有全局锁：389 节点串行 ≈ 20-40 分钟，
            // 期间的单点测速与新批次只能干等。现在实例常驻（空闲回收），
            // 互斥改为**按并发块获取/释放**。
            let pool = crate::commands::subscription::collect_active_outbounds()
                .unwrap_or_default();
            let valid_nodes: Vec<crate::core::parser::ParsedOutbound> = pool
                .iter()
                .filter(|n| crate::core::parser::is_valid_proxy_node(n))
                .cloned()
                .collect();
            let plane_ready = plane.ensure_ready(&valid_nodes, port_base).await.is_ok();
            if !plane_ready && total > 0 {
                warn!("[speedtest] 重平面拉起失败，批量测速降级 selector 轮换");
            }

            if plane_ready {
                // 重平面使用独立 sing-box（41040+），不改动用户主出口；仅持 Switching 挂起
                // 挡住常规优选波动，保留健康守卫的紧急故障转移，避免 30 分钟批量测速期间
                // 主出口节点死亡后一直卡死无法切走（结束/取消退出作用域自动解除）。
                let _suspend = crate::probe::switching_suspend(&app).await;
                // 按出口服务器轮转打散：订阅内同地区节点常连续排列且共用同一中转，
                // 顺序切块会让一个并发块整块撞同一台机器（互抢带宽/远端限流，实测
                // 并发 4 大面积失败而串行全通）。打散后任意并发窗口内同服务器最少化。
                let server_map: HashMap<String, Option<String>> = valid_nodes
                    .iter()
                    .map(|n| (n.tag.clone(), n.server.clone()))
                    .collect();
                let node_tags =
                    crate::core::diversify::diversify_tags_by_server(&node_tags, &server_map);
                // 一次锁住 concurrency 个节点、测完即放手。整批握锁会把后来的
                // 单点测速挡 20-40 分钟；逐节点握锁又会让用户显式设置的 2-4 路
                // 并发被静默降级成串行。
                for (chunk_idx, chunk) in node_tags.chunks(concurrency).enumerate() {
                    if poll_cancel(&mut rx, &mut cancelled) {
                        break;
                    }
                    if chunk_idx > 0 {
                        tokio::select! {
                            _ = rx.recv() => {
                                cancelled = true;
                                break;
                            }
                            _ = tokio::time::sleep(std::time::Duration::from_millis(THROUGHPUT_INTER_CHUNK_COOLDOWN_MS)) => {}
                        }
                    }
                    let _slot = plane.acquire().await;
                    let mut join_set = tokio::task::JoinSet::new();
                    for (in_chunk_idx, tag) in chunk.iter().enumerate() {
                        if in_chunk_idx > 0 {
                            tokio::select! {
                                _ = rx.recv() => {
                                    cancelled = true;
                                    break;
                                }
                                _ = tokio::time::sleep(std::time::Duration::from_millis(THROUGHPUT_INTRA_CHUNK_STAGGER_MS)) => {}
                            }
                        }
                        let tag = tag.clone();
                        let plane = plane.clone();
                        let test_url = test_url.clone();
                        join_set.spawn(async move {
                            // 端口在测量期间因平面重建而失效时，由
                            // measure_on_fresh_port 按新映射重试一次（世代没变
                            // 的失败不重试——那是节点自己的失败）
                            let t2 = tag.clone();
                            let u2 = test_url.clone();
                            let r = plane
                                .measure_on_fresh_port(&tag, move |port| {
                                    let t = t2.clone();
                                    let u = u2.clone();
                                    async move {
                                        run_single_throughput_test_with_options(
                                            &t,
                                            3,
                                            port,
                                            &u,
                                            parallel_updown,
                                            download_cap_mb,
                                            include_upload,
                                            batch_streams,
                                        )
                                        .await
                                    }
                                })
                                .await;
                            match r {
                                None => {
                                    // 不在平面映射里（订阅刚刷新、节点已消失）：交给降级
                                    warn!("[speedtest] 节点 [{}] 不在重平面端口映射（刷新后消失）", tag);
                                    (tag, NodeOutcome::Vanished)
                                }
                                Some(Ok(res)) => (tag, NodeOutcome::Measured(res)),
                                Some(Err(e)) => {
                                    warn!("[speedtest] 节点 [{}] 测速失败: {}", tag, e);
                                    (tag, NodeOutcome::Failed)
                                }
                            }
                        });
                    }
                    while let Some(joined) = join_set.join_next().await {
                        // 取消后不再等待剩余块，但本块已派发节点的结果仍要回收（
                        // 它们已经测完了，丢掉会白白浪费样本）
                        poll_cancel(&mut rx, &mut cancelled);
                        if let Ok((tag, outcome)) = joined {
                            let res = match outcome {
                                NodeOutcome::Measured(res) => {
                                    done_index += 1;
                                    batch_done.insert(tag.clone());
                                    if res.download_bps == 0 && res.upload_bps == 0 {
                                        // 首轮 0 读数：并发互抢/瞬时抖动的高发区，
                                        // 队尾统一低并发复测一轮（见下方补测）
                                        zero_reading_tags.push(tag.clone());
                                    }
                                    cache
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .insert(tag.clone(), res.clone());
                                    let _ = app.emit(
                                        "speedtest-progress",
                                        BatchProgress {
                                            current_index: done_index.min(total),
                                            total,
                                            current_node: tag.clone(),
                                            result: Some(res.clone()),
                                        },
                                    );
                                    // 全 0 读数不写历史库、不推探测权重（判据与
                                    // selector 路径、单点命令共用 speedtest::record_valid_result）
                                    record_valid_result(&app, &tag, &res);
                                    continue;
                                }
                                // 失败：缓存里仍以 0 值充当「测过但失败」标记（前端
                                // 排序依赖它），但**不写历史库**——历史库里一条
                                // 0 bps 会被当成该节点真实的下行速率，污染吞吐曲线
                                // 与「按速度」排序，而它其实是"没测出来"
                                NodeOutcome::Failed => {
                                    done_index += 1;
                                    batch_done.insert(tag.clone());
                                    zero_result()
                                }
                                NodeOutcome::Vanished => continue,
                            };
                            cache
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(tag.clone(), res.clone());
                            let _ = app.emit(
                                "speedtest-progress",
                                BatchProgress {
                                    current_index: done_index.min(total),
                                    total,
                                    current_node: tag.clone(),
                                    result: Some(res),
                                },
                            );
                        }
                    }
                    // _slot 随本轮迭代结束 drop → 放行排队的单点测速
                    if cancelled {
                        break;
                    }
                }

                // ---- 队尾低并发补测：首轮 0 读数节点以 2 并发复测一轮 ----
                //
                // 语义对齐批量延迟的队尾补测：0 读数里混着「并发互抢/瞬时抖动」
                // 与「真死」两类，只有让它们到低并发环境重跑一次才能区分。补测
                // 成功才覆盖缓存里的 0 值并补写历史库与探测权重；仍失败保留 0
                // （前端「已测但失败」标记，不污染历史）。
                if !zero_reading_tags.is_empty() && !cancelled {
                    info!(
                        "[speedtest] 首轮 {} 个节点 0 读数，启动低并发补测（并发 {}）",
                        zero_reading_tags.len(),
                        THROUGHPUT_RETRY_CONCURRENCY
                    );
                    let mut recovered = 0usize;
                    for (retry_idx, retry_chunk) in zero_reading_tags
                        .chunks(THROUGHPUT_RETRY_CONCURRENCY)
                        .enumerate()
                    {
                        // 只读闩锁：上一轮 select! 分支可能已取走取消信号，
                        // 此时再 try_recv 只会得到 Empty，补测就会带着取消继续跑
                        if poll_cancel(&mut rx, &mut cancelled) {
                            break;
                        }
                        if retry_idx > 0 {
                            tokio::select! {
                                _ = rx.recv() => {
                                    cancelled = true;
                                    break;
                                }
                                _ = tokio::time::sleep(std::time::Duration::from_millis(THROUGHPUT_INTER_CHUNK_COOLDOWN_MS)) => {}
                            }
                        }
                        let _slot = plane.acquire().await;
                        let mut retry_set = tokio::task::JoinSet::new();
                        for (in_retry_idx, tag) in retry_chunk.iter().enumerate() {
                            if in_retry_idx > 0 {
                                tokio::select! {
                                    _ = rx.recv() => {
                                        cancelled = true;
                                        break;
                                    }
                                    _ = tokio::time::sleep(std::time::Duration::from_millis(THROUGHPUT_RETRY_STAGGER_MS)) => {}
                                }
                            }
                            let tag = tag.clone();
                            let plane = plane.clone();
                            let test_url = test_url.clone();
                            retry_set.spawn(async move {
                                let t2 = tag.clone();
                                let u2 = test_url.clone();
                                let r = plane
                                    .measure_on_fresh_port(&tag, move |port| {
                                        let t = t2.clone();
                                        let u = u2.clone();
                                        async move {
                                            run_single_throughput_test_with_options(
                                                &t,
                                                3,
                                                port,
                                                &u,
                                                parallel_updown,
                                                download_cap_mb,
                                                include_upload,
                                                THROUGHPUT_RETRY_STREAMS,
                                            )
                                            .await
                                        }
                                    })
                                    .await;
                                (tag, r)
                            });
                        }
                        while let Some(joined) = retry_set.join_next().await {
                            // 取消后立即收尾：不再等待剩余补测节点，也不再往回写
                            if poll_cancel(&mut rx, &mut cancelled) {
                                break;
                            }
                            if let Ok((tag, r)) = joined {
                                let Some(Ok(res)) = r else { continue };
                                if !super::is_valid_throughput(&res) {
                                    continue;
                                }
                                recovered += 1;
                                cache
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .insert(tag.clone(), res.clone());
                                // 补测成功才覆盖 0 值并补写历史库/探测权重（判据同主路径）
                                record_valid_result(&app, &tag, &res);
                                let _ = app.emit(
                                    "speedtest-progress",
                                    BatchProgress {
                                        // 补测发生在 done_index 已达 total 之后：沿用
                                        // total + 带节点的事件，靠 current_node 非空与
                                        // 终止哨兵区分（与延迟批补测事件同构）
                                        current_index: total,
                                        total,
                                        current_node: tag,
                                        result: Some(res),
                                    },
                                );
                            }
                        }
                        // 取消后不再开下一块（内层 break 只能退出当前块）
                        if cancelled {
                            break;
                        }
                    }
                    if recovered > 0 {
                        info!("[speedtest] 队尾低并发补测救回 {} 个节点", recovered);
                    }
                }
            }

            // ---- 降级/收尾：未完成节点走 selector 轮换（v1 语义） ----
            if !cancelled {
                let remaining: Vec<String> = node_tags
                    .iter()
                    .filter(|t| !batch_done.contains(*t))
                    .cloned()
                    .collect();
                if !remaining.is_empty() {
                    warn!("[speedtest] {} 个节点走 selector 轮换路径", remaining.len());
                    run_selector_loop(
                        &app,
                        &clash_client,
                        &group_tag,
                        mixed_port,
                        &test_url,
                        remaining,
                        &mut rx,
                        total,
                        &mut done_index,
                        &cache,
                        parallel_updown,
                        download_cap_mb,
                        include_upload,
                        &plane,
                    )
                    .await;
                }
            }

            // 终止事件：无论正常结束还是取消，均以 current_index == total 通知前端复位状态
            let _ = app.emit(
                "speedtest-progress",
                BatchProgress {
                    current_index: total,
                    total,
                    current_node: String::new(),
                    result: None,
                },
            );

            info!("批量测速流程结束");
        })
    }

    /// 取消当前正在运行的批量测速
    pub fn cancel(&self) {
        if let Some(tx) = self
            .cancel_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = tx.try_send(());
        }
    }

    /// 获取缓存结果
    pub fn get_results(&self) -> HashMap<String, ThroughputResult> {
        self.results_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// 测速失败的零值结果（保持 tested_at 真实，前端据此区分「已测但失败」）
fn zero_result() -> ThroughputResult {
    ThroughputResult {
        network: crate::probe::scheduler::network_epoch(),
        download_bps: 0,
        upload_bps: 0,
        tested_at: chrono::Utc::now().timestamp_millis(),
    }
}

/// 批量测速里单个节点的结局（三态，不能压成两态）
enum NodeOutcome {
    /// 测到了（含"确实 0 带宽"这种真读数）→ 进缓存、进历史库
    Measured(ThroughputResult),
    /// 测不出来 → 进缓存（0 值是前端的「测过但失败」标记），**不进历史库**
    Failed,
    /// 节点已不在平面映射里，本轮压根没测 → 交给 selector 轮换降级
    Vanished,
}

/// selector 轮换降级路径（v1 语义：切组 → 测速 → 还原）
///
/// 轮换期间挂起 AutoSelector 与健康守卫（`set_probe_suspended`）：否则
/// 自动优选会在驻留期过后把正在测的节点切回最优（3 秒测速实际走的是别的
/// 节点，结果张冠李戴），守卫每秒测轮换中的坏节点还会触发伪故障转移。
async fn run_selector_loop(
    app: &tauri::AppHandle,
    clash_client: &ClashApiClient,
    group_tag: &str,
    mixed_port: u16,
    test_url: &str,
    node_tags: Vec<String>,
    rx: &mut mpsc::Receiver<()>,
    total: usize,
    done_index: &mut usize,
    cache: &Arc<Mutex<HashMap<String, ThroughputResult>>>,
    parallel_updown: bool,
    download_cap_mb: u64,
    include_upload: bool,
    plane: &Arc<super::plane::ThroughputPlane>,
) {
    // 锁序固定：先出口轮换互斥，再按需取重平面时隙（见 run_selector_loop 内）。
    // 另一个方向（先时隙后轮换）会构成环形等待，吞吐/解锁两处降级必须同序。
    let _rotation = crate::core::egress_rotation::rotation_lock().lock().await;

    // 挂起自动切换与守卫（测速结束/取消后必须恢复）
    // Full 挂起句柄：随本函数作用域 drop 自动解除（布尔接口需要每个 return 路径
    // 都记得写回 false，这里没有那种路径）
    let _suspend = crate::probe::full_suspend(app).await;
    let clash_client = &clash_client.rotation_client();
    let original_now: Option<String> = clash_client.get_proxies().await.ok().and_then(|json| {
        json.get("proxies")?
            .get(&group_tag)?
            .get("now")?
            .as_str()
            .map(|s| s.to_string())
    });
    let original_now = original_now.filter(|s| !s.is_empty());

    for (idx, node_tag) in node_tags.into_iter().enumerate() {
        if rx.try_recv().is_ok() {
            warn!("批量测速已由用户取消");
            break;
        }
        if idx > 0 {
            tokio::select! {
                _ = rx.recv() => {
                    warn!("批量测速已由用户取消");
                    break;
                }
                _ = tokio::time::sleep(std::time::Duration::from_millis(THROUGHPUT_INTER_CHUNK_COOLDOWN_MS)) => {}
            }
        }

        // 1. 切换选择器节点。失败时跳过该节点（记录 0 结果），
        //    避免把当前节点（上一个节点）的测速结果错误归属到目标节点名下
        if let Err(e) = clash_client.select_node(group_tag, &node_tag).await {
            if clash_client.interrupted() {
                break;
            }
            warn!("[speedtest] 切换节点 [{}] 失败，跳过测速: {}", node_tag, e);
            let res = zero_result();
            cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(node_tag.clone(), res.clone());
            *done_index += 1;
            let _ = app.emit(
                "speedtest-progress",
                BatchProgress {
                    current_index: (*done_index).min(total),
                    total,
                    current_node: node_tag,
                    result: Some(res),
                },
            );
            continue;
        }

        // 2. 测量 3 秒速度（用户设置的测速 URL，经主 mixed 端口）。
        // 降级路径打满的是**用户真实出口**，与平面测速同属重流量，并发即两边
        // 数字一起失真——所以每节点也要占一个重平面时隙。
        let res = {
            let _slot = plane.acquire().await;
            run_single_throughput_test_with_options(
                &node_tag,
                3,
                mixed_port,
                test_url,
                parallel_updown,
                download_cap_mb,
                include_upload,
                DEFAULT_DOWNLOAD_STREAMS,
            )
            .await
            .unwrap_or_else(|_| zero_result())
        };

        if clash_client.interrupted() {
            break;
        }
        // 3. 更新缓存 + 仅对有效测速落库与联动探测表测速权重
        cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(node_tag.clone(), res.clone());
        record_valid_result(app, &node_tag, &res);
        *done_index += 1;

        let _ = app.emit(
            "speedtest-progress",
            BatchProgress {
                current_index: (*done_index).min(total),
                total,
                current_node: node_tag,
                result: Some(res),
            },
        );
    }

    // 还原用户原选中节点（重试一次 + 两次失败显式告警，判据见 egress_rotation：
    // 这条曾在吞吐/解锁三处各写一遍，修一处漏两处）
    if let Some(orig) = &original_now {
        crate::core::egress_rotation::restore_egress(
            clash_client,
            group_tag,
            orig,
            "批量测速",
        )
        .await;
    }
    // _suspend 与 _rotation 在此随作用域 drop：优选与守卫同时复位
}

impl Default for SpeedTestScheduler {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_batch_keeps_single_node_stream_budget() {
        // 并发 1 = 串行：单节点独占出口，沿用默认 4 条流
        assert_eq!(batch_download_streams(1), DEFAULT_DOWNLOAD_STREAMS);
        assert_eq!(batch_download_streams(0), DEFAULT_DOWNLOAD_STREAMS);
    }

    #[test]
    fn concurrent_batch_splits_stream_budget_without_under_two() {
        // 2 路并发：8/2=4；3 路：8/3=2；4 路：8/4=2（保底 2 条，不再往下压）
        assert_eq!(batch_download_streams(2), 4);
        assert_eq!(batch_download_streams(3), 2);
        assert_eq!(batch_download_streams(4), 2);
        for concurrency in 1..=4usize {
            assert!(
                concurrency * batch_download_streams(concurrency) <= THROUGHPUT_BATCH_STREAM_BUDGET,
                "节点并发 {concurrency} 时总流数超出预算"
            );
        }
        // 极端误配（并发远大于预算）也只压到 2 条，不归零
        assert_eq!(batch_download_streams(32), 2);
    }

    #[test]
    fn cancel_latch_keeps_cancelled_after_message_is_consumed() {
        // 回归：mpsc 的取消消息是一次性消耗品。旧实现在块循环里 try_recv 取走后
        // 未置标志的层级（如队尾补测）再探测只会得到 Empty，误判「未取消」
        // 继续跑完整个补测队列。闩锁必须让后续探测同样返回已取消。
        let (tx, mut rx) = mpsc::channel::<()>(1);
        let mut cancelled = false;

        assert!(!poll_cancel(&mut rx, &mut cancelled));
        tx.try_send(()).expect("取消信号应入队");
        assert!(poll_cancel(&mut rx, &mut cancelled));
        assert!(cancelled);
        // 第二次探测时通道已空，仍须保持取消
        assert!(poll_cancel(&mut rx, &mut cancelled));
        assert!(cancelled);
    }
}
