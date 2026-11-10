/// 单节点吞吐量测速引擎 (HTTP/HTTPS 流式传输分块计时)
/// 作者: TanXiang
use super::ThroughputResult;
use crate::error::AppError;
use reqwest::Proxy;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::time::timeout;

/// 默认主下载测速源：微软 Azure 全球边缘 CDN（VS Code 安装包，全球 Anycast 高速边缘，无 CF 盾与限流）
pub const DEFAULT_SPEEDTEST_URL: &str =
    "https://vscode.download.prss.microsoft.com/dbazure/download/stable/fabdb6a30b49f79a7aba0f2ad9df9b399473380f/VSCodeUserSetup-x64-1.96.2.exe";
pub const DEFAULT_SPEED_URL: &str = DEFAULT_SPEEDTEST_URL;

/// 历史旧版默认测速源（GitHub ripgrep 发行包），用于向下兼容老配置自动升级
pub const OLD_RIPGREP_SPEED_URL: &str =
    "https://github.com/BurntSushi/ripgrep/releases/download/15.2.0/ripgrep-15.2.0-aarch64-apple-darwin.tar.gz";

/// 跨服务商候选回退下载源列表（彻底移除极易触发 429 限流的 proof.ovh.net，全部采用全球高质量 CDN 边缘大文件）
pub const FALLBACK_DOWNLOAD_URLS: &[&str] = &[
    DEFAULT_SPEEDTEST_URL,
    "https://mensura.cdn-apple.com/api/v1/gm/large",
    "https://speed.cloudflare.com/__down?bytes=100000000",
    "https://ash-speed.hetzner.com/100MB.bin",
    "https://cachefly.cachefly.net/100mb.test",
];
pub const DEFAULT_SPEED_URLS: &[&str] = FALLBACK_DOWNLOAD_URLS;

fn download_candidates(test_url: &str) -> Vec<String> {
    let trimmed = test_url.trim();
    // 兼容所有历史默认 URL：包含 ripgrep-15.2.0（无论是 darwin.tar.gz 还是 windows-msvc.zip）
    // 或者为上一版的 speed.cloudflare.com/__down，都自动升级为高质量候选列表（以 Apple CDN 为首选）
    let is_legacy_default = trimmed.is_empty()
        || trimmed.contains("ripgrep-15.2.0")
        || trimmed.contains("speed.cloudflare.com/__down");

    let primary = if is_legacy_default {
        DEFAULT_SPEED_URL
    } else {
        trimmed
    };
    let mut urls = vec![primary.to_string()];
    if DEFAULT_SPEED_URLS.contains(&primary) {
        for url in DEFAULT_SPEED_URLS {
            if *url != primary
                && !urls
                    .iter()
                    .any(|item: &String| item.as_str() == *url)
            {
                urls.push((*url).to_string());
            }
        }
    }
    urls
}

fn endpoint_label(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| "custom".to_string())
}

/// 测速客户端统一浏览器 User-Agent，避免无 UA 访问被 Cloudflare WAF / 边缘 CDN 拦截 403
const BROWSER_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/125.0.0.0 Safari/537.36";

/// 为针对 Cloudflare 的测速请求注入浏览器 Referer 与 Origin 头，消除 CF 盾与 403 风控
fn attach_request_headers(mut req: reqwest::RequestBuilder, url: &str) -> reqwest::RequestBuilder {
    if url.contains("speed.cloudflare.com") {
        req = req
            .header("Referer", "https://speed.cloudflare.com/")
            .header("Origin", "https://speed.cloudflare.com");
    }
    req
}

/// 吞吐测速前的连通性预检主目标：与轻平面默认延迟探测同源（gstatic 204）。
/// 「延迟都不通过」的节点在这里 3 秒内出局，不再进入 4 源 × 首包等待 +
/// 上传尝试的完整流程（死节点实测一轮最坏 ~31s，串行批量下线性放大）。
const CONNECTIVITY_PROBE_URL: &str = "http://www.gstatic.com/generate_204";
const CONNECTIVITY_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// 备用预检超时（对齐下载首包等待）
const CONNECTIVITY_FALLBACK_TIMEOUT: Duration = Duration::from_secs(4);

/// 单端点预检：能拿到有效 HTTP 状态码（204/200/重定向皆可）即视为可通行。
/// 注意排除 5xx 状态码：sing-box mixed 入站在远端代理不可达时，会直接由本地代理返回 502 Bad Gateway 或 504。
async fn endpoint_reachable(client: &reqwest::Client, url: &str) -> bool {
    let req = attach_request_headers(client.get(url), url);
    match req.send().await {
        Ok(resp) => {
            if resp.status().is_server_error() {
                log::debug!("[throughput] 连通性预检端点返回网关错误 {}: {}", url, resp.status());
                return false;
            }
            true
        }
        Err(e) => {
            log::debug!("[throughput] 连通性预检端点不可达 {}: {}", url, e);
            false
        }
    }
}

/// 连通性预检（双端点）：gstatic 204 → 失败再试首个测速源的首包。
///
/// 只探 gstatic 会误杀「对端点有选择性」的边缘节点——实测（2026-10-24
/// 16:17）存在延迟批（gstatic 8s 超时）失败、但 20 分钟后经多源容错测出
/// 0.3~1.4MB/s 的节点：吞吐链路本就有 4 源轮换，预检也要给它第二条路，
/// 只有两个端点都不通才判死（与吞吐多源语义对齐）。
async fn connectivity_precheck(egress_port: u16, fallback_url: Option<&str>) -> bool {
    // 本地代理端口探活：如果本地 mixed 代理端口根本未处于监听状态（如服务未起或配置端口错误），
    // 立即判定预检失败，避免进入 reqwest 代理连接重试（Windows 下可能拖长至 4 秒以上）。
    let probe_addr = std::net::SocketAddr::from(([127, 0, 0, 1], egress_port));
    match tokio::time::timeout(
        Duration::from_millis(300),
        tokio::net::TcpStream::connect(probe_addr),
    )
    .await
    {
        Ok(Ok(_stream)) => {}
        _ => return false,
    }

    let Ok(proxy) = Proxy::all(format!("http://127.0.0.1:{}", egress_port)) else {
        return false;
    };
    let build = |timeout: Duration| {
        reqwest::Client::builder()
            .proxy(proxy.clone())
            .timeout(timeout)
            .user_agent(BROWSER_USER_AGENT)
            .build()
    };
    let Ok(primary) = build(CONNECTIVITY_PROBE_TIMEOUT) else {
        return false;
    };
    if endpoint_reachable(&primary, CONNECTIVITY_PROBE_URL).await {
        return true;
    }
    match fallback_url {
        Some(url) => {
            let Ok(fallback) = build(CONNECTIVITY_FALLBACK_TIMEOUT) else {
                return false;
            };
            endpoint_reachable(&fallback, url).await
        }
        None => false,
    }
}

/// 针对单个节点或当前代理，进行限定时长的下载与上传吞吐量测速
///
/// `egress_port`：流量出口的本地 mixed 端口——主实例（selector 已被调用方
/// 切到目标节点）或 test-core 专属端口（inbound 规则已钉死到目标节点）。
/// `test_url` 为用户设置的下载数据源（空串回退 GitHub 默认）；内置预设按不同
/// 服务商自动回退，自定义地址只使用用户填写值。上传仍沿用 Cloudflare /__up。
/// `parallel_updown`：上下行并行（O-6，settings.speedtest_parallel_updown；
/// test-core 专属端口下互不干扰；主 mixed 端口下会互相挤占带宽）。
/// `download_cap_mb`：单节点下载字节上限（MB，0=不限）——快节点按时长测
/// 会吃掉大量流量，流量敏感场景可设上限止盈，bps 按实际时长计算仍准确。
///
/// 先做 3 秒连通性预检：不通直接返回 0 结果（与真实 0 带宽同语义，日志区分），
/// 避免死节点把 4 个下载源的首包等待 + 上传尝试全部串行烧完。
pub async fn run_single_throughput_test_with_url(
    node_tag: &str,
    duration_secs: u64,
    egress_port: u16,
    test_url: &str,
    parallel_updown: bool,
    download_cap_mb: u64,
) -> Result<ThroughputResult, AppError> {
    let test_urls = download_candidates(test_url);

    // 随机起点轮换：批量下所有节点打散，避免全部集中轰同一个源（触发源端限流与偏差）。
    // 将预检备用源与后续下载首试源对齐，确保预检探通后直接从该源启动测速。
    let start_index = if test_urls.len() > 1 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as usize)
            .unwrap_or(0)
            % test_urls.len()
    } else {
        0
    };

    // 双端点连通性预检：不通直接返回 0 结果（与真实 0 带宽同语义，日志区分），
    // 避免死节点把 4 个下载源的首包等待 + 上传尝试全部串行烧完
    if !connectivity_precheck(egress_port, test_urls.get(start_index).map(String::as_str)).await {
        log::warn!(
            "[throughput] 节点 [{}] 连通性预检未通过（gstatic 与测速源首包均无响应），吞吐测试按 0 记录（不再轮询测速源）",
            node_tag
        );
        return Ok(ThroughputResult {
            download_bps: 0,
            upload_bps: 0,
            tested_at: chrono::Utc::now().timestamp_millis(),
        });
    }

    let cap_bytes: Option<u64> = if download_cap_mb > 0 {
        Some(download_cap_mb * 1024 * 1024)
    } else {
        None
    };

    let proxy_url = format!("http://127.0.0.1:{}", egress_port);
    let proxy = Proxy::all(&proxy_url)
        .map_err(|e| AppError::Network(format!("创建本地代理客户端失败: {}", e)))?;

    let client = reqwest::Client::builder()
        .proxy(proxy)
        .timeout(Duration::from_secs(duration_secs + 5))
        .user_agent(BROWSER_USER_AGENT)
        .build()
        .map_err(|e| AppError::Network(e.to_string()))?;

    if parallel_updown {
        // 上下行并行：互不等待，总耗时 ≈ max(下行, 上行)（test-core 专属端口
        // 下两路独立节点出站；主 mixed 端口下共享出口会互相挤占）
        let (dl, ul) = tokio::join!(
            async {
                measure_download_with_fallback(&client, duration_secs, &test_urls, start_index, cap_bytes).await
            },
            async {
                measure_upload(&client, duration_secs)
                    .await
                    .unwrap_or_else(|e| {
                        log::warn!("[throughput] 上传测速失败: {}", e);
                        0
                    })
            }
        );
        return Ok(ThroughputResult {
            download_bps: dl,
            upload_bps: ul,
            tested_at: chrono::Utc::now().timestamp_millis(),
        });
    }

    // 1. 下载测速（失败记日志，与真实 0 带宽区分）
    let download_bps =
        measure_download_with_fallback(&client, duration_secs, &test_urls, start_index, cap_bytes).await;

    // 2. 上传测速 (循环上传分块，计算真实平均吞吐率)
    let upload_bps = match measure_upload(&client, duration_secs).await {
        Ok(b) => b,
        Err(e) => {
            log::warn!("[throughput] 上传测速失败: {}", e);
            0
        }
    };

    Ok(ThroughputResult {
        download_bps,
        upload_bps,
        tested_at: chrono::Utc::now().timestamp_millis(),
    })
}

/// 只约束「等到响应头」这一步的时长。
///
/// 到本地 mixed 端口的 TCP 连接是瞬成的，卡住的一定是节点出站，所以首包超时
/// 可以远小于 client 的整体 timeout（duration+5）。死节点原先每个下载源都要
/// 白等满 8s、上传再等 8s，一轮 4 源实测 31s/节点；批量并发 1 时按订阅规模线性放大。
fn header_wait(duration_secs: u64) -> Duration {
    Duration::from_secs(duration_secs + 1)
}

async fn measure_download_with_fallback(
    client: &reqwest::Client,
    duration_secs: u64,
    test_urls: &[String],
    start_index: usize,
    cap_bytes: Option<u64>,
) -> u64 {
    for k in 0..test_urls.len() {
        let url = &test_urls[(start_index + k) % test_urls.len()];
        match measure_download(client, duration_secs, url, cap_bytes).await {
            Ok(bps) if bps > 0 => {
                if k > 0 {
                    log::info!(
                        "[throughput] 首选测速源不可用，已切换备用源: {}",
                        endpoint_label(url)
                    );
                }
                return bps;
            }
            Ok(_) => log::warn!(
                "[throughput] 下载测速源未返回数据: {}",
                endpoint_label(url)
            ),
            Err(e) => log::warn!(
                "[throughput] 下载测速源不可用 [{}]: {}",
                endpoint_label(url),
                e
            ),
        }
    }
    log::warn!("[throughput] 所有下载测速源均不可用");
    0
}

/// 并发下载流数量：4 条并发 HTTP 流，克服长 RTT 跨国代理下的单流 TCP/QUIC 拥塞窗口瓶颈
const DOWNLOAD_STREAMS: usize = 4;

async fn measure_download(
    client: &reqwest::Client,
    duration_secs: u64,
    test_url: &str,
    cap_bytes: Option<u64>,
) -> Result<u64, AppError> {
    let wait = header_wait(duration_secs);
    let duration = Duration::from_secs(duration_secs);

    let transfer_start = Arc::new(std::sync::OnceLock::<Instant>::new());
    let downloaded_bytes = Arc::new(AtomicU64::new(0));
    let stop_flag = Arc::new(AtomicBool::new(false));

    let (first_header_tx, mut first_header_rx) = tokio::sync::mpsc::channel::<()>(1);
    let first_error = Arc::new(std::sync::Mutex::new(None::<AppError>));

    let mut join_set = tokio::task::JoinSet::new();

    for stream_idx in 0..DOWNLOAD_STREAMS {
        let client = client.clone();
        let test_url = test_url.to_string();
        let transfer_start = Arc::clone(&transfer_start);
        let downloaded_bytes = Arc::clone(&downloaded_bytes);
        let stop_flag = Arc::clone(&stop_flag);
        let first_header_tx = first_header_tx.clone();
        let first_error = Arc::clone(&first_error);

        join_set.spawn(async move {
            let req = attach_request_headers(client.get(&test_url), &test_url);
            let res = match timeout(wait, req.send()).await {
                Ok(Ok(r)) => r,
                Ok(Err(e)) => {
                    let mut guard = first_error.lock().unwrap();
                    if guard.is_none() {
                        *guard = Some(AppError::Network(format!("下载测速请求失败: {}", e)));
                    }
                    return;
                }
                Err(_) => {
                    let mut guard = first_error.lock().unwrap();
                    if guard.is_none() {
                        *guard = Some(AppError::Network(format!(
                            "下载测速首包超过 {}s 未返回",
                            wait.as_secs()
                        )));
                    }
                    return;
                }
            };

            let status = res.status();
            if !status.is_success() {
                let mut guard = first_error.lock().unwrap();
                if guard.is_none() {
                    *guard = Some(AppError::Network(format!(
                        "下载测速返回非成功状态: {}",
                        status
                    )));
                }
                return;
            }

            // 首条流收到 2xx 响应头时正式启动传输计时（排除请求建连耗时）并通知主协程
            transfer_start.get_or_init(Instant::now);
            let _ = first_header_tx.try_send(());

            let mut response = res;
            while !stop_flag.load(Ordering::Relaxed) {
                if let Some(start) = transfer_start.get() {
                    if start.elapsed() >= duration {
                        break;
                    }
                }
                match response.chunk().await {
                    Ok(Some(chunk)) => {
                        let len = chunk.len() as u64;
                        let total = downloaded_bytes.fetch_add(len, Ordering::Relaxed) + len;
                        if let Some(cap) = cap_bytes {
                            if total >= cap {
                                stop_flag.store(true, Ordering::Relaxed);
                                break;
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        // 若整体传输已超时或已达上限被主动叫停，连接断开属正常现象，不打干扰日志
                        if !stop_flag.load(Ordering::Relaxed) {
                            if let Some(start) = transfer_start.get() {
                                if start.elapsed() < duration {
                                    log::debug!("[throughput] 下载流 #{} 读取中断: {}", stream_idx, e);
                                }
                            }
                        }
                        break;
                    }
                }
            }
        });
    }

    drop(first_header_tx);

    // 阶段 1：等待至少有一条流收到响应头
    let has_started = match timeout(wait + Duration::from_millis(500), first_header_rx.recv()).await {
        Ok(Some(())) => true,
        _ => transfer_start.get().is_some(),
    };

    if !has_started {
        // 所有流均未能在 wait 内收到响应头，等待 worker 退出并提取错误
        join_set.abort_all();
        let err = first_error
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| AppError::Network(format!("下载测速首包超过 {}s 未返回", wait.as_secs())));
        return Err(err);
    }

    // 阶段 2：已收到首包，维持传输直至 duration_secs 到期或达到容量上限
    let deadline = Instant::now() + duration + Duration::from_millis(500);
    while Instant::now() < deadline && !stop_flag.load(Ordering::Relaxed) {
        if join_set.is_empty() {
            break;
        }
        if let Some(start) = transfer_start.get() {
            if start.elapsed() >= duration {
                break;
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(50)) => {}
            _ = join_set.join_next() => {}
        }
    }

    stop_flag.store(true, Ordering::Relaxed);
    join_set.abort_all();

    let total_bytes = downloaded_bytes.load(Ordering::Relaxed);
    let elapsed = transfer_start
        .get()
        .map(|s| s.elapsed().as_secs_f64())
        .unwrap_or(0.0);

    if elapsed > 0.1 && total_bytes > 0 {
        Ok((total_bytes as f64 / elapsed) as u64)
    } else {
        Err(AppError::Network("下载测速未收到有效数据".to_string()))
    }
}


/// 上传测速端点：Apple 为首选主力（全球边缘 CDN Anycast，无 403 盾），Cloudflare 与 httpbin 兜底。
const UPLOAD_URLS: [&str; 3] = [
    "https://mensura.cdn-apple.com/api/v1/gm/slurp",
    "https://speed.cloudflare.com/__up",
    "https://httpbin.org/post",
];

/// 单端点上传尝试的结局（换源决策的依据）
enum UploadAttempt {
    /// 测出有效上行（bps）
    Measured(u64),
    /// 出口不可达（首包超时）——换源也无用，别再白等一个 wait
    Unreachable,
    /// 端点拒绝（连接成功但状态码非 2xx，如 CF 风控 403）或连接级失败——
    /// 出口是活的，换备用源可能有用
    Rejected(String),
}

/// 上传测速：主端点失败（封禁/连接失败）时换备用源，出口不可达（首包
/// 超时）则不换——给死节点省一个 wait 的首包预算。
async fn measure_upload(client: &reqwest::Client, duration_secs: u64) -> Result<u64, AppError> {
    for (index, url) in UPLOAD_URLS.iter().enumerate() {
        match upload_via(client, duration_secs, url).await {
            UploadAttempt::Measured(bps) => {
                if index > 0 {
                    log::info!(
                        "[throughput] 主上传源不可用，已切换备用源: {}",
                        endpoint_label(url)
                    );
                }
                return Ok(bps);
            }
            UploadAttempt::Unreachable => {
                log::warn!(
                    "[throughput] 上传测速源不可达（首包超时），不再换源: {}",
                    endpoint_label(url)
                );
                return Ok(0);
            }
            UploadAttempt::Rejected(reason) => {
                log::warn!(
                    "[throughput] 上传测速源被拒 [{}]: {}",
                    endpoint_label(url),
                    reason
                );
                // 继续循环：换备用源
            }
        }
    }
    Ok(0)
}

/// 上传测速初始块大小（32KB）：在 25 KB/s 极慢节点上仅需 1.2s 即可完成往返，避免 1MB 导致超时归零
const UPLOAD_INITIAL_CHUNK_SIZE: usize = 32 * 1024;
/// 上传测速最大单块大小（1MB）：高速节点上扩容后跑满带宽
const UPLOAD_MAX_CHUNK_SIZE: usize = 1024 * 1024;
/// 上传并发 Worker 数量：3 路并发消除 RTT 停等空窗
const UPLOAD_WORKERS: usize = 3;

/// 静态零字节内存池：最大 1MB，按需切片，完全避免循环中的堆内存分配与拷贝
static ZERO_PAYLOAD: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();

fn get_zero_payload(size: usize) -> &'static [u8] {
    let pool = ZERO_PAYLOAD.get_or_init(|| vec![0u8; UPLOAD_MAX_CHUNK_SIZE]);
    let len = size.min(UPLOAD_MAX_CHUNK_SIZE);
    &pool[..len]
}

/// 根据单次请求耗时自适应动态调整分块大小（32KB -> 64KB -> 128KB -> ... -> 1MB）
fn adjust_chunk_size(current: &AtomicUsize, elapsed: Duration) {
    let cur = current.load(Ordering::Relaxed);
    if elapsed < Duration::from_millis(200) {
        let next = (cur * 2).min(UPLOAD_MAX_CHUNK_SIZE);
        let _ = current.compare_exchange(cur, next, Ordering::Relaxed, Ordering::Relaxed);
    } else if elapsed > Duration::from_millis(1500) {
        let next = (cur / 2).max(UPLOAD_INITIAL_CHUNK_SIZE);
        let _ = current.compare_exchange(cur, next, Ordering::Relaxed, Ordering::Relaxed);
    }
}

/// 单端点自适应并发上传测速（自适应分片 + 多路并发 Worker + 严格阶段 Deadline）
async fn upload_via(
    client: &reqwest::Client,
    duration_secs: u64,
    url: &str,
) -> UploadAttempt {
    let start = Instant::now();
    let duration = Duration::from_secs(duration_secs);
    let deadline = start + duration;
    let wait = header_wait(duration_secs);

    let uploaded_bytes = Arc::new(AtomicU64::new(0));
    let chunk_size = Arc::new(AtomicUsize::new(UPLOAD_INITIAL_CHUNK_SIZE));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let first_rejection = Arc::new(std::sync::Mutex::new(None::<UploadAttempt>));
    let has_success = Arc::new(AtomicBool::new(false));

    let mut join_set = tokio::task::JoinSet::new();

    for _ in 0..UPLOAD_WORKERS {
        let client = client.clone();
        let url = url.to_string();
        let uploaded_bytes = Arc::clone(&uploaded_bytes);
        let chunk_size = Arc::clone(&chunk_size);
        let stop_flag = Arc::clone(&stop_flag);
        let first_rejection = Arc::clone(&first_rejection);
        let has_success = Arc::clone(&has_success);

        join_set.spawn(async move {
            while Instant::now() < deadline && !stop_flag.load(Ordering::Relaxed) {
                let now = Instant::now();
                let remaining = deadline.saturating_duration_since(now);
                if remaining.is_zero() {
                    break;
                }

                // 单次请求超时约束：若为首包/慢节点受 wait 与 4s 约束；后续传输受剩余窗口与 4s 约束
                let sub_timeout = if !has_success.load(Ordering::Relaxed) {
                    wait.min(Duration::from_secs(4))
                } else {
                    remaining.saturating_add(Duration::from_millis(500)).min(Duration::from_secs(4))
                };

                let cur_size = chunk_size.load(Ordering::Relaxed);
                let payload = get_zero_payload(cur_size);
                let chunk_start = Instant::now();

                let req = attach_request_headers(client.post(&url).body(payload), &url);
                let res = match timeout(sub_timeout, req.send()).await {
                    Ok(r) => r,
                    Err(_) => {
                        // 子请求超时
                        if !has_success.load(Ordering::Relaxed) {
                            let mut guard = first_rejection.lock().unwrap();
                            if guard.is_none() {
                                *guard = Some(UploadAttempt::Unreachable);
                            }
                            stop_flag.store(true, Ordering::Relaxed);
                        }
                        break;
                    }
                };

                match res {
                    Ok(resp) => {
                        if resp.status().is_success() {
                            has_success.store(true, Ordering::Relaxed);
                            uploaded_bytes.fetch_add(cur_size as u64, Ordering::Relaxed);
                            adjust_chunk_size(&chunk_size, chunk_start.elapsed());
                        } else {
                            // 状态码非 2xx（如 403 Forbidden 风控）
                            let status = resp.status();
                            let mut guard = first_rejection.lock().unwrap();
                            if guard.is_none() {
                                *guard = Some(UploadAttempt::Rejected(format!("HTTP {}", status)));
                            }
                            stop_flag.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                    Err(e) => {
                        // 网络连接级错误
                        let mut guard = first_rejection.lock().unwrap();
                        if guard.is_none() {
                            *guard = Some(UploadAttempt::Rejected(format!("网络错误: {}", e)));
                        }
                        stop_flag.store(true, Ordering::Relaxed);
                        break;
                    }
                }
            }
        });
    }

    // 等待所有 worker 退出或截止时间到达后截断
    let monitor_timeout = duration + Duration::from_secs(1);
    while Instant::now() < start + monitor_timeout {
        if join_set.is_empty() {
            break;
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(50)) => {
                if Instant::now() >= deadline && has_success.load(Ordering::Relaxed) {
                    stop_flag.store(true, Ordering::Relaxed);
                }
            }
            _ = join_set.join_next() => {}
        }
    }

    stop_flag.store(true, Ordering::Relaxed);
    join_set.abort_all();

    // 若未曾有任何分块成功上传，且记录了拒绝或超时原因，优先返回该原因（用于换源或报错区分）
    if !has_success.load(Ordering::Relaxed) {
        if let Some(rejection) = first_rejection.lock().unwrap().take() {
            return rejection;
        }
    }

    let total = uploaded_bytes.load(Ordering::Relaxed);
    let elapsed = start.elapsed().as_secs_f64();
    if elapsed > 0.1 && total > 0 {
        UploadAttempt::Measured((total as f64 / elapsed) as u64)
    } else {
        UploadAttempt::Unreachable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_download_adds_cross_provider_fallbacks() {
        let urls = download_candidates(DEFAULT_SPEED_URL);
        assert_eq!(urls[0], DEFAULT_SPEED_URL);
        assert_eq!(urls.len(), DEFAULT_SPEED_URLS.len());
        assert!(urls.iter().any(|url| url == "https://ash-speed.hetzner.com/100MB.bin"));
    }

    #[test]
    fn custom_download_source_is_respected_without_overriding() {
        let urls = download_candidates("https://example.com/speed.bin");
        assert_eq!(urls, vec!["https://example.com/speed.bin"]);
    }

    /// 只 accept、永不回话的本地出站端口——模拟「节点黑洞式失联」：连接建得起来，
    /// 响应头永远等不到。
    async fn black_hole_egress() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    // 必须把连接留住：stream 一 drop 对端就收到 EOF，reqwest 会
                    // 立刻报错，那就测成「连接被拒」而不是「首包超时」了
                    Ok((stream, _)) => {
                        tokio::spawn(async move {
                            let _held = stream;
                            loop {
                                tokio::time::sleep(Duration::from_secs(3600)).await;
                            }
                        });
                    }
                    Err(_) => break,
                }
            }
        });
        port
    }

    #[tokio::test]
    async fn unreachable_egress_fails_at_header_wait_not_client_timeout() {
        // 死节点上每个备用源都要白等满 client 的 duration+5 秒整体超时（3s 测速
        // 即 8s/源），一轮 4 源实测 31s/节点。首包超时单独收在 duration+1 之后，
        // 单次探测必须远早于 8s 返回。
        let port = black_hole_egress().await;
        let client = reqwest::Client::builder()
            .proxy(Proxy::all(format!("http://127.0.0.1:{}", port)).unwrap())
            .timeout(Duration::from_secs(3 + 5))
            .build()
            .unwrap();

        let started = Instant::now();
        let err = measure_download(&client, 3, "https://example.com/10MB.bin", None)
            .await
            .expect_err("黑洞出站不该测出带宽");
        let took = started.elapsed();

        assert!(
            took < Duration::from_secs(6),
            "首包超时未生效，单源耗时 {:?}",
            took
        );
        assert!(
            err.to_string().contains("首包"),
            "失败原因应写明是首包超时: {}",
            err
        );
    }

    #[tokio::test]
    #[ignore = "requires Sparkle proxy on 127.0.0.1:7890 and network access"]
    async fn live_default_download_source_returns_data() {
        let result = run_single_throughput_test_with_url(
            "live-smoke",
            2,
            7890,
            DEFAULT_SPEED_URL,
            false,
            0,
        )
        .await
        .unwrap();
        println!(
            "live download: {:.2} MiB/s",
            result.download_bps as f64 / 1024.0 / 1024.0
        );
        assert!(result.download_bps > 0);
    }

    /// 死出口（连接直接被拒）必须秒败于预检，不再进入下载/上传流程
    #[tokio::test]
    async fn dead_egress_short_circuits_at_precheck() {
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let started = Instant::now();
        let r = run_single_throughput_test_with_url("死节点", 3, closed, "", false, 0)
            .await
            .unwrap();
        assert_eq!((r.download_bps, r.upload_bps), (0, 0));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "连接拒绝应秒败，实际 {:?}",
            started.elapsed()
        );
    }

    /// 黑洞出口（连得上、永不回话）：双端点预检 3s + 4s 后出局，
    /// 不再把 4 个测速源的首包等待 + 上传尝试全部烧完
    #[tokio::test]
    async fn black_hole_egress_exits_after_dual_precheck() {
        let port = black_hole_egress().await;
        let started = Instant::now();
        let r = run_single_throughput_test_with_url("黑洞节点", 3, port, "", false, 0)
            .await
            .unwrap();
        assert_eq!((r.download_bps, r.upload_bps), (0, 0));
        let took = started.elapsed();
        assert!(
            took >= Duration::from_secs(6) && took < Duration::from_secs(10),
            "双端点预检应约 3+4 秒后出局，实际 {:?}",
            took
        );
    }

    /// 本地 HTTP 出站：对任意 POST 一律 403（模拟 CF 对机房 IP 的风控拒绝）。
    /// 先排空请求体再回 403：reqwest 上传期间服务端若提前断开，
    /// send() 会报「error sending request」而不是收到 403（测试抖动根因）。
    async fn rejecting_egress() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            loop {
                if let Ok((mut stream, _)) = listener.accept().await {
                    tokio::spawn(async move {
                        let mut data = Vec::with_capacity(64 * 1024);
                        let mut buf = [0u8; 8192];
                        let mut body_start = None;
                        let mut content_length = None;
                        loop {
                            match stream.read(&mut buf).await {
                                Ok(0) => break,
                                Ok(n) => {
                                    data.extend_from_slice(&buf[..n]);
                                    if body_start.is_none() {
                                        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                                            body_start = Some(pos + 4);
                                            if let Ok(headers) = std::str::from_utf8(&data[..pos]) {
                                                for line in headers.lines() {
                                                    if line.to_ascii_lowercase().starts_with("content-length:") {
                                                        if let Some(val) = line.split(':').nth(1) {
                                                            content_length = val.trim().parse::<usize>().ok();
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if let (Some(start), Some(len)) = (body_start, content_length) {
                                        if data.len() >= start + len {
                                            break;
                                        }
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        let _ = stream
                            .write_all(
                                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                    });
                }
            }
        });
        port
    }

    #[tokio::test]
    async fn upload_attempt_unreachable_when_egress_black_holes() {
        // 黑洞出站（连得上、永不回话）：结局必须是 Unreachable——首包超时
        // 说明节点出口不可达，换备用源也只是再等一个 wait。
        let port = black_hole_egress().await;
        let client = reqwest::Client::builder()
            .proxy(Proxy::all(format!("http://127.0.0.1:{}", port)).unwrap())
            .build()
            .unwrap();

        let started = Instant::now();
        let outcome = upload_via(&client, 1, "https://example.com/__up").await;
        assert!(
            matches!(outcome, UploadAttempt::Unreachable),
            "黑洞出站应判 Unreachable"
        );
        // duration=1 → wait=2s，必须远早于整体超时返回
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "Unreachable 判定应在首包超时后尽快返回，实际 {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn upload_attempt_rejected_carries_status_code() {
        // 403 拒绝（连接成功、端点封禁）：结局必须是 Rejected 且带真实状态码。
        // 2026-10-20 实录：CF __up 对机房 IP 100% 失败而 upload 恒显示 0，
        // 统一文案吃掉状态码是排查卡死的直接原因。Rejected 才会触发换源。
        let port = rejecting_egress().await;
        let client = reqwest::Client::builder()
            .proxy(Proxy::all(format!("http://127.0.0.1:{}", port)).unwrap())
            .build()
            .unwrap();

        let outcome = upload_via(&client, 2, "http://127.0.0.1:9/__up").await;
        match outcome {
            UploadAttempt::Rejected(reason) => {
                assert!(
                    reason.contains("403"),
                    "拒绝原因必须带真实状态码，实际: {}",
                    reason
                );
            }
            _ => panic!("403 拒绝应判 Rejected（换源依据），实际不是"),
        }
    }

    #[test]
    fn upload_fallback_chain_covers_cloudflare_rejection() {
        // 备选链必须包含 Apple 上行接口、CF 与 httpbin
        assert_eq!(UPLOAD_URLS[0], "https://mensura.cdn-apple.com/api/v1/gm/slurp");
        assert_eq!(UPLOAD_URLS[1], "https://speed.cloudflare.com/__up");
        assert_eq!(UPLOAD_URLS[2], "https://httpbin.org/post");
        assert_eq!(UPLOAD_URLS.len(), 3);
    }

    /// 模拟 sing-box 本地 mixed 代理在出站节点握手/建连失败时返回 502 Bad Gateway：
    /// 预检必须排除 5xx 状态码，不得误判为连通。
    async fn bad_gateway_egress() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            loop {
                match listener.accept().await {
                    Ok((mut stream, _)) => {
                        tokio::spawn(async move {
                            let mut buf = [0u8; 1024];
                            let _ = stream.read(&mut buf).await;
                            let resp = "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(resp.as_bytes()).await;
                        });
                    }
                    Err(_) => break,
                }
            }
        });
        port
    }

    #[tokio::test]
    async fn bad_gateway_egress_short_circuits_at_precheck() {
        let port = bad_gateway_egress().await;
        let started = Instant::now();
        let r = run_single_throughput_test_with_url("502节点", 3, port, "", false, 0)
            .await
            .unwrap();
        assert_eq!((r.download_bps, r.upload_bps), (0, 0));
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "502 出口应被连通性预检快速拦截，实际耗时 {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn legacy_source_auto_upgrades_to_apple_cdn() {
        // 传入历史版本 ripgrep 链接（darwin 或 windows）或旧版 cloudflare __down，自动无缝升级为 Apple CDN 主源
        for legacy in [
            OLD_RIPGREP_SPEED_URL,
            "https://github.com/BurntSushi/ripgrep/releases/download/15.2.0/ripgrep-15.2.0-x86_64-pc-windows-msvc.zip",
            "https://speed.cloudflare.com/__down?bytes=100000000",
            "https://speed.cloudflare.com/__down?bytes=25000000",
        ] {
            let urls = download_candidates(legacy);
            assert_eq!(urls[0], DEFAULT_SPEEDTEST_URL);
            assert_eq!(urls.len(), FALLBACK_DOWNLOAD_URLS.len());
            assert!(urls.iter().any(|u| u == "https://cachefly.cachefly.net/100mb.test"));
        }
    }

    #[test]
    fn adaptive_chunk_size_scales_up_and_down() {
        let size = AtomicUsize::new(UPLOAD_INITIAL_CHUNK_SIZE);

        // 耗时 < 200ms：快速扩容
        adjust_chunk_size(&size, Duration::from_millis(50));
        assert_eq!(size.load(Ordering::Relaxed), 64 * 1024);

        adjust_chunk_size(&size, Duration::from_millis(50));
        assert_eq!(size.load(Ordering::Relaxed), 128 * 1024);

        // 持续扩容不超过最大 1MB 上限
        for _ in 0..10 {
            adjust_chunk_size(&size, Duration::from_millis(10));
        }
        assert_eq!(size.load(Ordering::Relaxed), UPLOAD_MAX_CHUNK_SIZE);

        // 耗时 > 1500ms：触发降容保护
        adjust_chunk_size(&size, Duration::from_millis(2000));
        assert_eq!(size.load(Ordering::Relaxed), 512 * 1024);

        // 持续降容不低于最小 32KB
        for _ in 0..10 {
            adjust_chunk_size(&size, Duration::from_millis(2000));
        }
        assert_eq!(size.load(Ordering::Relaxed), UPLOAD_INITIAL_CHUNK_SIZE);
    }
}
