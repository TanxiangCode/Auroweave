/// 单节点吞吐量测速引擎 (HTTP/HTTPS 流式传输分块计时)
/// 作者: TanXiang
use super::ThroughputResult;
use crate::error::AppError;
use reqwest::Proxy;
use std::time::{Duration, Instant};
use tokio::time::timeout;

const LEGACY_DEFAULT_SPEED_URL: &str =
    "https://speed.cloudflare.com/__down?bytes=25000000";
const DEFAULT_SPEED_URL: &str = "https://github.com/BurntSushi/ripgrep/releases/download/15.2.0/ripgrep-15.2.0-aarch64-apple-darwin.tar.gz";
const DEFAULT_SPEED_URLS: &[&str] = &[
    DEFAULT_SPEED_URL,
    "https://ash-speed.hetzner.com/100MB.bin",
    "https://proof.ovh.net/files/10Mb.dat",
    LEGACY_DEFAULT_SPEED_URL,
];

fn download_candidates(test_url: &str) -> Vec<String> {
    let primary = if test_url.trim().is_empty() {
        DEFAULT_SPEED_URL
    } else {
        test_url.trim()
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
    match client.get(url).send().await {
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
    let Ok(proxy) = Proxy::all(format!("http://127.0.0.1:{}", egress_port)) else {
        return false;
    };
    let build = |timeout: Duration| {
        reqwest::Client::builder()
            .proxy(proxy.clone())
            .timeout(timeout)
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

async fn measure_download(
    client: &reqwest::Client,
    duration_secs: u64,
    test_url: &str,
    cap_bytes: Option<u64>,
) -> Result<u64, AppError> {
    let wait = header_wait(duration_secs);
    let mut response = match timeout(wait, client.get(test_url).send()).await {
        Ok(r) => r.map_err(|e| AppError::Network(format!("下载测速请求失败: {}", e)))?,
        Err(_) => {
            return Err(AppError::Network(format!(
                "下载测速首包超过 {}s 未返回",
                wait.as_secs()
            )))
        }
    };

    let status = response.status();
    if !status.is_success() {
        return Err(AppError::Network(format!(
            "下载测速返回非成功状态: {}",
            status
        )));
    }

    // 传输计时从**首包到达**起算，不含请求/建连耗时。
    // 历史缺陷：计时器在发起请求前就开始走，首包等待（慢节点可达 4-6s）
    // 全数计入分母——首包 4s + 传输 1s 传 100KB 的真实 100KB/s 被报成
    // 20KB/s，用户看到"全部只有几 KB"（2026-10-16 实录：SKYLUMO 订阅
    // 首包 0.6~6s，无一节点幸免）。
    let transfer_start = Instant::now();
    let duration = Duration::from_secs(duration_secs);
    let mut downloaded_bytes: u64 = 0;
    let transfer_result = timeout(duration + Duration::from_millis(500), async {
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    downloaded_bytes += chunk.len() as u64;
                    // 字节上限（0=不限）：快节点 3 秒能吃 40MB+，流量敏感的
                    // 用户可设上限止盈；到限即停，bps 按实际时长计算仍准确
                    if let Some(cap) = cap_bytes {
                        if downloaded_bytes >= cap {
                            break;
                        }
                    }
                    if transfer_start.elapsed() >= duration {
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => return Err(e),
            }
        }
        Ok::<(), reqwest::Error>(())
    })
    .await;

    if let Err(e) = transfer_result {
        if downloaded_bytes == 0 {
            return Err(AppError::Network(format!("下载测速传输失败: {}", e)));
        }
    }
    let elapsed = transfer_start.elapsed().as_secs_f64();
    if elapsed > 0.1 && downloaded_bytes > 0 {
        Ok((downloaded_bytes as f64 / elapsed) as u64)
    } else {
        Err(AppError::Network("下载测速未收到有效数据".to_string()))
    }
}


/// 上传测速端点：Cloudflare 为主，httpbin 兜底。
///
/// 背景（2026-10-20 实录）：`speed.cloudflare.com/__up` 在所有节点出口
/// （机场机房 IP）100% 连接级失败——stats.dat 近 24h 753 条测速记录
/// `upload_bps` 全为 0，而直连同一端点 200 正常。CF 对机房 IP 的风控
/// 与机场封堵两种形态都会让上行恒显示 0。httpbin.org/post 经节点出口
/// 实测 200 可达，作为兜底至少能测出真实上行。
const UPLOAD_URLS: [&str; 2] = [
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

/// 单端点循环上传（分块计时）。返回语义见 `UploadAttempt`。
async fn upload_via(
    client: &reqwest::Client,
    duration_secs: u64,
    url: &str,
) -> UploadAttempt {
    let start = Instant::now();
    let duration = Duration::from_secs(duration_secs);
    let mut uploaded_bytes: u64 = 0;

    // 使用 1MB 的块进行循环上传。
    // reqwest::Body 会夺取所有权，因此用全局静态切片构造，避免每轮 clone 分配 1MB，
    // 也避免历史实现的 Box::leak 在批量测速（每节点一次调用）中累积泄漏。
    static PAYLOAD: std::sync::OnceLock<&'static [u8]> = std::sync::OnceLock::new();
    let payload: &'static [u8] = *PAYLOAD.get_or_init(|| {
        Box::leak(vec![0u8; 1024 * 1024].into_boxed_slice())
    });

    let wait = header_wait(duration_secs);
    while start.elapsed() < duration {
        let res = match timeout(
            wait,
            client
                .post(url)
                .body(reqwest::Body::from(payload))
                .send(),
        )
        .await
        {
            Ok(r) => r,
            Err(_) => {
                log::warn!("[throughput] 上传测速首包超时（区别于真实 0 带宽）");
                return UploadAttempt::Unreachable;
            }
        };

        match res {
            Ok(r) => {
                if r.status().is_success() {
                    uploaded_bytes += payload.len() as u64;
                } else {
                    // 连接成功但被拒（如 CF 对机房 IP 的风控）：出口是活的，
                    // 换源可能有用。带真实状态码——此前统一文案吃掉线索。
                    return UploadAttempt::Rejected(format!("HTTP {}", r.status()));
                }
            }
            Err(e) => {
                // 网络错误带真实原因：此前统一文案让「机房 IP 被 CF 风控」
                // 与「机场封端口」无法区分，排查全靠猜。
                return UploadAttempt::Rejected(format!("网络错误: {}", e));
            }
        }
    }

    let elapsed = start.elapsed().as_secs_f64();
    if elapsed > 0.1 && uploaded_bytes > 0 {
        UploadAttempt::Measured((uploaded_bytes as f64 / elapsed) as u64)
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
    /// 先排空请求体再回 403：reqwest 上传 1MB body 期间服务端若提前断开，
    /// send() 会报「error sending request」而不是收到 403（测试抖动根因）。
    async fn rejecting_egress() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            loop {
                if let Ok((mut stream, _)) = listener.accept().await {
                    tokio::spawn(async move {
                        // 排空 body（上传块正好 1MB）再响应：reqwest 上传期间
                        // 服务端若提前断开，send() 会报「error sending request」
                        // 而不是收到 403。排空上限必须等于 body 大小——上限大于
                        // body 时 read 会阻塞等不存在的后续字节，服务端永远不应答。
                        let mut drained = 0usize;
                        let mut buf = [0u8; 8192];
                        while drained < 1024 * 1024 {
                            match stream.read(&mut buf).await {
                                Ok(0) => break,
                                Ok(n) => drained += n,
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
        // 备选链必须包含 httpbin：CF __up 被机房 IP 风控时至少能测出真实上行
        assert_eq!(UPLOAD_URLS[0], "https://speed.cloudflare.com/__up");
        assert_eq!(UPLOAD_URLS[1], "https://httpbin.org/post");
        assert_eq!(UPLOAD_URLS.len(), 2);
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
}
