/// IPC 命令 — 订阅管理
/// 作者: TanXiang
///
/// 订阅信息持久化到 config_dir/subscriptions.json
/// 流程: 导入 → 拉取 → 解析 → 生成config.json → 拉起/热重载 → 持久化订阅元数据
use crate::core::clash_api::{ClashApiClient, ProxyActivity};
use crate::core::config_builder::{
    ConfigBuilder, RULE_SET_URL_GEOIP_CN, RULE_SET_URL_GEOSITE_CN,
};
use crate::core::parser::{parse_subscription_content, SubscriptionFormat};
use crate::core::sidecar::SidecarManager;
use crate::error::{ApiResponse, AppError};
use serde::{Deserialize, Serialize};
use std::fs;
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct SubscriptionUserInfo {
    pub upload_bytes: u64,
    pub download_bytes: u64,
    pub total_bytes: u64,
    pub expire_timestamp: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct SubscriptionFilterRule {
    pub include_pattern: Option<String>,
    pub exclude_pattern: Option<String>,
    pub rename_pattern: Option<String>,
    pub rename_replace: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct Subscription {
    pub id: String,
    pub name: String,
    pub url: String,
    pub format: String,
    #[serde(default = "default_source_type")]
    pub source_type: String, // "remote" | "local_file" | "clipboard"
    pub local_file_path: Option<String>,
    pub user_agent: Option<String>,
    pub auto_update_interval_hours: Option<u32>,
    /// 分钟级自动更新周期（可选；0=关闭，5~10080=有效分钟数）。
    /// 未设置时回退兼容 `auto_update_interval_hours * 60`。
    #[serde(default)]
    pub auto_update_interval_minutes: Option<u32>,
    pub last_updated: Option<i64>,
    pub node_count: Option<u32>,
    #[serde(default)]
    pub is_active: bool,
    pub user_info: Option<SubscriptionUserInfo>,
    pub filter_rule: Option<SubscriptionFilterRule>,
    /// 本订阅是否参与「自动整理地区分组」
    ///
    /// 导入时取导入弹窗勾选；「配置订阅属性」可改。配置生成的地区组开关取
    /// **所有活跃订阅该字段的并集**（任一开启即生成 {region}-auto 组），
    /// 改动后触发从节点池重建（2026-10-17：取代设置页全局开关语义）。
    #[serde(default = "default_auto_group")]
    pub auto_group: bool,
    /// 节点域名解析失败达到阈值时是否自动刷新本订阅（仅远程订阅生效）
    #[serde(default)]
    pub auto_update_on_dns_fail: bool,
    /// 订阅更新且节点域名变化后自动跑一次延迟测试
    #[serde(default)]
    pub auto_test_latency_on_update: bool,
    /// 订阅更新且节点域名变化后自动跑一次吞吐测速
    #[serde(default)]
    pub auto_test_speed_on_update: bool,
    /// 订阅更新且节点域名变化后自动跑一次解锁测试
    #[serde(default)]
    pub auto_test_unlock_on_update: bool,
}

/// 订阅自动更新最小/最大分钟数（5 分钟 ~ 7 天）
pub const MIN_AUTO_UPDATE_MINUTES: u32 = 5;
pub const MAX_AUTO_UPDATE_MINUTES: u32 = 10_080;
/// 后台自动更新轮询节拍（60 秒，消除旧 30 分钟大步长盲区与休眠恢复迟滞）
const AUTO_UPDATE_POLL_SECS: u64 = 60;
/// 触发容差窗口（30 秒）：避免因上次刷新收尾耗时几秒写盘，下周期差几秒错失轮询而多等一拍
const AUTO_UPDATE_DUE_TOLERANCE_MS: i64 = 30_000;
/// 到期/流量告警节流间隔（30 分钟）
const SUBSCRIPTION_ALERT_INTERVAL_MS: i64 = 1_800_000;
/// 节点域名解析失败巡检周期（5 分钟）
const DNS_FAIL_CHECK_INTERVAL_MS: i64 = 5 * 60 * 1000;
/// 单订阅触发域名失效自动刷新后的冷却时间（30 分钟，防止持续异常时高频刷接口）
const DNS_FAIL_REFRESH_COOLDOWN_MS: i64 = 30 * 60 * 1000;
/// 单订阅单次最多均匀抽检的唯一域名数量
const DNS_FAIL_SAMPLE_LIMIT: usize = 12;
/// 单次节点域名解析超时（秒）
const DNS_LOOKUP_TIMEOUT_SECS: u64 = 3;
/// 触发自动刷新所需的最小失败唯一域名数量与最低失败占比（%）
const DNS_FAIL_MIN_COUNT: usize = 3;
const DNS_FAIL_MIN_RATIO_PCT: usize = 30;

/// 计算订阅的有效自动更新周期（毫秒）；0 或未启用返回 None
pub fn effective_auto_update_interval_ms(sub: &Subscription) -> Option<i64> {
    if let Some(mins) = sub.auto_update_interval_minutes {
        return if mins == 0 {
            None
        } else {
            Some((mins.clamp(MIN_AUTO_UPDATE_MINUTES, MAX_AUTO_UPDATE_MINUTES) as i64) * 60 * 1000)
        };
    }
    match sub.auto_update_interval_hours {
        Some(h) if h > 0 => {
            let mins = h.saturating_mul(60).clamp(MIN_AUTO_UPDATE_MINUTES, MAX_AUTO_UPDATE_MINUTES);
            Some((mins as i64) * 60 * 1000)
        }
        _ => None,
    }
}

/// 判断订阅在当前时刻是否应当触发后台自动更新，返回 `Some(interval_ms)` 表示到期应更新。
/// 仅对处于激活状态（`is_active == true`）的远程订阅，或源文件已变更的激活本地文件订阅生效，
/// 避免未启用的离线/内网备用订阅在后台反复重连报错。
pub fn should_auto_update_subscription(
    sub: &Subscription,
    now_ms: i64,
    retry_after_ms: Option<i64>,
) -> Option<i64> {
    if !sub.is_active {
        return None;
    }
    let interval_ms = effective_auto_update_interval_ms(sub)?;
    let is_remote = sub.source_type == "remote";
    let is_local_modified =
        sub.source_type == "local_file" && is_local_file_modified_since(sub);
    if !is_remote && !is_local_modified {
        return None;
    }
    if let Some(next_retry_at) = retry_after_ms {
        if now_ms < next_retry_at {
            return None;
        }
    }
    let last_up = sub.last_updated.unwrap_or(0);
    // 若上次刷新收尾写盘发生在 tick 后数秒，加入 30s 容差避免每周期多顺延一拍
    let due_threshold = interval_ms.saturating_sub(AUTO_UPDATE_DUE_TOLERANCE_MS);
    if now_ms - last_up < due_threshold {
        return None;
    }
    Some(interval_ms)
}

/// 统一规范化 `(minutes, hours)` 写入值：优先消费 `minutes`，仅传 `hours` 时同步写入兼容字段
fn normalize_interval_fields(
    minutes: Option<u32>,
    hours: Option<u32>,
) -> Option<(Option<u32>, Option<u32>)> {
    if let Some(m) = minutes {
        if m == 0 {
            return Some((Some(0), Some(0)));
        }
        let clamped = m.clamp(MIN_AUTO_UPDATE_MINUTES, MAX_AUTO_UPDATE_MINUTES);
        let compat_hours = if clamped % 60 == 0 {
            Some(clamped / 60)
        } else {
            None
        };
        return Some((Some(clamped), compat_hours));
    }
    if let Some(h) = hours {
        if h == 0 {
            return Some((Some(0), Some(0)));
        }
        let mins = h
            .saturating_mul(60)
            .clamp(MIN_AUTO_UPDATE_MINUTES, MAX_AUTO_UPDATE_MINUTES);
        return Some((Some(mins), Some(mins / 60)));
    }
    None
}

/// 失败后的阶梯退避时长（毫秒）：3 分钟 → 10 分钟 → 30 分钟 → 60 分钟 → 120 分钟
fn next_retry_backoff_ms(consecutive_fails: u32) -> i64 {
    match consecutive_fails {
        0 | 1 => 180_000,
        2 => 600_000,
        3 => 1_800_000,
        4 => 3_600_000,
        _ => 7_200_000,
    }
}

/// 本地文件订阅源文件是否在 `last_updated` 之后被外部修改过
fn is_local_file_modified_since(sub: &Subscription) -> bool {
    let path_str = sub
        .local_file_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(path) = path_str.map(std::path::Path::new) else {
        return false;
    };
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    let Ok(dur) = modified.duration_since(std::time::UNIX_EPOCH) else {
        return false;
    };
    (dur.as_millis() as i64) > sub.last_updated.unwrap_or(0)
}

fn default_auto_group() -> bool {
    true
}

fn default_source_type() -> String {
    "remote".to_string()
}

/// 获取订阅持久化文件路径
fn get_subscriptions_path() -> std::path::PathBuf {
    crate::get_config_dir().join("subscriptions.json")
}

/// 校验订阅 ID 必须是合法 UUID，防止拼入文件路径造成路径遍历
fn validate_subscription_id(id: &str) -> Result<(), AppError> {
    if uuid::Uuid::parse_str(id).is_ok() {
        Ok(())
    } else {
        Err(AppError::Validation(format!("非法的订阅 ID: {}", id)))
    }
}

/// 订阅 URL 脱敏：只保留 scheme://host/ 部分，路径与 query 替换为 ***，
/// 防止含 token 的完整 URL 泄漏进日志
fn sanitize_subscription_url(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(parsed) => {
            let host_str = parsed.host_str().unwrap_or("");
            if host_str.is_empty() {
                // 无法解析出 host（如 clipboard://local）时整串返回前缀
                format!("{}***", url.split("://").next().unwrap_or("invalid"))
            } else {
                format!("{}://{}/***", parsed.scheme(), host_str)
            }
        }
        Err(_) => "***".to_string(),
    }
}

/// 从磁盘读取所有已保存的订阅（读侧不加持久化锁：只读单文件 JSON，容忍瞬间值）
/// pub：system::subscription_alert 告警轮询需要读取订阅 userinfo
pub fn load_subscriptions() -> Vec<Subscription> {
    let path = get_subscriptions_path();
    if !path.exists() {
        return Vec::new();
    }
    match crate::fs_utils::read_to_string_strip_bom(&path) {
        Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// 将订阅列表写入磁盘（同步辅助函数：lock → 原子写入全程持锁，
/// 串行化所有读-改-写事务，防止前端并发保存与自动更新调度器互相覆盖）
pub(crate) fn save_subscriptions(subs: &[Subscription]) -> Result<(), AppError> {
    let path = get_subscriptions_path();
    let _guard = crate::fs_utils::acquire_persist_lock();
    crate::fs_utils::atomic_write_json(&path, &subs.to_vec())
        .map_err(|e| AppError::Io(format!("写入订阅列表失败: {}", e)))
}

/// 解析 HTTP 响应头中的 Subscription-Userinfo
/// 格式示例: upload=1073741824; download=10737418240; total=107374182400; expire=1735689600
fn parse_subscription_userinfo(header_val: &str) -> Option<SubscriptionUserInfo> {
    let mut upload = 0u64;
    let mut download = 0u64;
    let mut total = 0u64;
    let mut expire = None;

    for part in header_val.split(';') {
        let part = part.trim();
        if let Some((k, v)) = part.split_once('=') {
            let k = k.trim().to_lowercase();
            let v = v.trim();
            match k.as_str() {
                "upload" => upload = v.parse().unwrap_or(0),
                "download" => download = v.parse().unwrap_or(0),
                "total" => total = v.parse().unwrap_or(0),
                "expire" => expire = v.parse().ok(),
                _ => {}
            }
        }
    }

    if total > 0 || upload > 0 || download > 0 || expire.is_some() {
        Some(SubscriptionUserInfo {
            upload_bytes: upload,
            download_bytes: download,
            total_bytes: total,
            expire_timestamp: expire,
        })
    } else {
        None
    }
}

/// 获取原始订阅数据文件路径
fn get_raw_subscription_path(id: &str) -> std::path::PathBuf {
    let dir = crate::get_config_dir().join("subscriptions_raw");
    let _ = fs::create_dir_all(&dir);
    dir.join(format!("{}.txt", id))
}

/// 保存原始订阅文本
fn save_raw_subscription(id: &str, content: &str) {
    let path = get_raw_subscription_path(id);
    let _ = fs::write(&path, content);
}

/// 读取已持久化的原始订阅文本
fn load_raw_subscription(id: &str) -> Option<String> {
    let path = get_raw_subscription_path(id);
    fs::read_to_string(&path).ok()
}

pub const DEFAULT_SUBSCRIPTION_UA: &str = "ClashMeta;sing-box;Auroweave/1.0";

/// 判断订阅来源是否为本地文件（不走 HTTP 拉取）
fn is_local_file_source(sub: &Subscription) -> bool {
    if sub.source_type == "local_file" {
        return true;
    }
    let url = sub.url.trim();
    url.starts_with("file://")
        || (!url.is_empty()
            && !url.starts_with("http://")
            && !url.starts_with("https://")
            && std::path::Path::new(url).exists())
}

/// 读取本地文件订阅内容
fn read_local_subscription_file(sub: &Subscription) -> Result<String, AppError> {
    // 优先 local_file_path 字段，其次解析 url（支持 file:// 前缀与裸路径）
    let path_str = sub
        .local_file_path
        .clone()
        .or_else(|| {
            let url = sub.url.trim();
            if url.starts_with("file://") {
                Some(url.trim_start_matches("file://").to_string())
            } else if !url.starts_with("http://") && !url.starts_with("https://") && !url.is_empty()
            {
                Some(url.to_string())
            } else {
                None
            }
        })
        .ok_or_else(|| AppError::Subscription("本地文件订阅缺少关联的绝对文件路径，无法自动刷新。请重新导入该文件".to_string()))?;

    let path = std::path::Path::new(&path_str);
    // 安全校验：严禁使用相对路径在当前工作目录下相对查找，杜绝越权或读错无关同名文件
    if !path.is_absolute() {
        return Err(AppError::Subscription(format!(
            "本地文件订阅缺少绝对路径（当前路径: {}），无法自动刷新。请重新选择文件导入",
            path_str
        )));
    }

    if !path.exists() {
        return Err(AppError::Subscription(format!(
            "本地订阅文件不存在或已被移动: {:?}",
            path
        )));
    }

    fs::read_to_string(path)
        .map_err(|e| AppError::Io(format!("读取本地订阅文件 {:?} 失败: {}", path, e)))
}

/// 读取当前配置中的 mixed_port（若内核未配置则默认 8890）
fn get_configured_mixed_port() -> u16 {
    let config_path = crate::get_config_dir().join("config.json");
    if let Ok(content) = fs::read_to_string(&config_path) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&content) {
            if let Some(inbounds) = val.get("inbounds").and_then(|i| i.as_array()) {
                for ib in inbounds {
                    if ib.get("type").and_then(|t| t.as_str()) == Some("mixed") {
                        if let Some(p) = ib.get("listen_port").and_then(|p| p.as_u64()) {
                            return p as u16;
                        }
                    }
                }
            }
        }
    }
    8890
}

/// 提取客户端构造。
/// - `no_proxy=true`：显式禁用一切代理（含 http_proxy 环境变量与系统代理），直连目标。
/// - `no_proxy=false`：若内核正在运行，显式将本地 mixed 代理注入 reqwest，确保在 TUN 模式下流量确实经由当前代理节点抓取。
fn build_fetch_client(ua: &str, no_proxy: bool) -> Result<reqwest::Client, reqwest::Error> {
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(ua);
    if no_proxy {
        builder = builder.no_proxy();
    } else {
        let mixed_port = get_configured_mixed_port();
        if let Ok(proxy) = reqwest::Proxy::all(format!("http://127.0.0.1:{}", mixed_port)) {
            builder = builder.proxy(proxy);
        }
    }
    builder.build()
}

/// 展开错误的完整 source 链（reqwest 的 Display 会把 send 失败折叠成
/// "error sending request"，真正的根因——Connection refused / No route
/// to host / timeout——只在 source 链里）。
fn error_chain(e: &dyn std::error::Error) -> String {
    let mut chain = format!("{}", e);
    let mut src = e.source();
    while let Some(s) = src {
        chain.push_str(&format!(" ← {}", s));
        src = s.source();
    }
    chain
}

/// 内网订阅源报 "No route to host" 时给出可执行的下一步。
///
/// macOS 的「本地网络」隐私门在拒绝 App 访问局域网时，把 connect()
/// 合成为 EHOSTUNREACH（os error 65），措辞像在说路由不通，会把人支去
/// 排查路由器/订阅服务器。判据：同机 shell 的 curl 能拿到 200，只有
/// App 进程稳定 65。
fn lan_denied_hint(chain: &str) -> Option<&'static str> {
    chain.contains("No route to host").then(|| {
        "系统拒绝本应用访问局域网（并非路由不通）。macOS 请在「系统设置 → 隐私与 \
         安全性 → 本地网络」中允许 Auroweave；若开关已打开仍失败，是授权绑不上当前 \
         二进制——adhoc 签名每次构建换 cdhash，需用稳定签名身份重新构建"
    })
}

/// 订阅 URL 是否为内网/本网段地址（回环 + RFC1918 + 链路本地 + ULA）。
///
/// 内网订阅源（NAS / 路由器 / 自建订阅管理器）必须跳过一切代理：
/// 代理（系统代理/环境变量代理/机场节点）到不了用户局域网。2026-10-21
/// 实录：10.10.55.2:8299 的抓取被代理以 502 "No route to host" 挡回，
/// dev/shell 启动的应用继承 http_proxy 环境变量后必现。
///
/// 跳代理只是必要条件，不是充分条件：macOS 15+ 另有一道「本地网络」
/// 隐私门，被拒时 connect() 直接返回 EHOSTUNREACH，而同机 curl 照常
/// 200。识别与提示见 [`lan_denied_hint`]。
///
/// 只判 IP 字面量：域名是否指向内网 IP 无法在不解析的情况下可靠判断
/// （解析本身可能被代理污染），保守放过走公网路径。
fn is_private_network_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    // host_str 对 IPv6 字面量带方括号（如 [fd00::1]），剥离后再 parse
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let Ok(ip) = host.parse::<std::net::IpAddr>() else {
        return false;
    };
    match ip {
        std::net::IpAddr::V4(v4) => {
            v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified()
        }
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || (v6.segments()[0] & 0xfe00) == 0xfc00 // fc00::/7 ULA
                || (v6.segments()[0] & 0xffc0) == 0xfe80 // fe80::/10 链路本地
        }
    }
}

/// 一次订阅下载的格式、节点、流量信息和原文。
type FetchedSubscription = (
    SubscriptionFormat,
    Vec<crate::core::parser::ParsedOutbound>,
    Option<SubscriptionUserInfo>,
    String,
);

async fn fetch_and_parse(
    url: &str,
    custom_ua: Option<&str>,
) -> Result<FetchedSubscription, AppError> {
    let ua = custom_ua.unwrap_or(DEFAULT_SUBSCRIPTION_UA);

    // 内网订阅源（NAS / 路由器 / 自建订阅管理器）跳过一切代理直连。
    //
    // 2026-10-21 实录：用户 LAN 订阅源 http://10.10.55.2:8299/... 刷新
    // 全部失败，日志（修复前）零线索。补日志后复现：HTTP 502
    // "upstream connect failed: No route to host"——请求被代理挡回。
    // reqwest 默认客户端会读取 http_proxy 环境变量，dev/shell 启动的
    // 应用（以及设了系统级代理的机器）会把本应直达局域网的请求送进
    // 代理，而代理到不了用户内网。同机直连是否可达还要过 macOS「本地网络」
    // 隐私门这一关，见下方 lan_denied_hint。
    //
    // 公网源保持原策略：先经系统/环境代理（应用自身接管系统代理后即
    // 本机 mixed 端口；机场全死的场景下代理抓取必败，2026-10-20 实录）
    // 失败回退直连一次。
    let resp = if is_private_network_url(url) {
        log::info!(
            "[subscription] 内网订阅源，跳过代理直连抓取: {}",
            sanitize_subscription_url(url)
        );
        let direct = build_fetch_client(ua, true)
            .map_err(|e| AppError::Network(format!("创建网络客户端失败: {}", e)))?;
        match direct.get(url).send().await {
            Ok(r) => r,
            Err(e) => {
                let chain = error_chain(&e);
                log::error!(
                    "[subscription] 内网订阅源直连失败: {} ({})",
                    chain,
                    sanitize_subscription_url(url)
                );
                let hint = lan_denied_hint(&chain)
                    .map(|h| format!(" —— {}", h))
                    .unwrap_or_default();
                return Err(AppError::Network(format!(
                    "拉取订阅失败: {}{}",
                    chain, hint
                )));
            }
        }
    } else {
        let client = build_fetch_client(ua, false)
            .map_err(|e| AppError::Network(format!("创建网络客户端失败: {}", e)))?;
        match client.get(url).send().await {
            Ok(r) => r,
            Err(e) => {
                let chain = error_chain(&e);
                log::warn!(
                    "[subscription] 经代理抓取失败（{}），回退直连重试: {}",
                    chain,
                    sanitize_subscription_url(url)
                );
                let direct = build_fetch_client(ua, true)
                    .map_err(|e2| AppError::Network(format!("创建网络客户端失败: {}", e2)))?;
                match direct.get(url).send().await {
                    Ok(r) => {
                        log::info!(
                            "[subscription] 经代理抓取失败，回退直连重试成功: {}",
                            sanitize_subscription_url(url)
                        );
                        r
                    }
                    Err(e2) => {
                        let chain2 = error_chain(&e2);
                        log::error!(
                            "[subscription] 订阅拉取失败（经代理: {}；直连重试: {}）: {}",
                            chain,
                            chain2,
                            sanitize_subscription_url(url)
                        );
                        return Err(AppError::Network(format!(
                            "拉取订阅失败: {}（直连亦失败: {}）",
                            chain, chain2
                        )));
                    }
                }
            }
        }
    };

    // 非 2xx 响应：订阅源返回错误页（token 失效/路径变更/服务端异常）。
    // 状态码与正文前缀必须落日志——HTML 错误页与「格式解析失败」在旧实现
    // 里同形（都走进 parse 分支、都不打日志），是 10-21 排查卡死的直接原因。
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let preview: String = body.chars().take(120).collect();
        log::error!(
            "[subscription] 订阅源返回非成功状态: HTTP {} ({})，正文前缀: {:?}",
            status.as_u16(),
            sanitize_subscription_url(url),
            preview
        );
        return Err(AppError::Network(format!(
            "订阅源返回 HTTP {}（非成功响应，已保留原配置）",
            status.as_u16()
        )));
    }

    let user_info = resp
        .headers()
        .get("subscription-userinfo")
        .or_else(|| resp.headers().get("Subscription-Userinfo"))
        .and_then(|h| h.to_str().ok())
        .and_then(parse_subscription_userinfo);

    let content = resp
        .text()
        .await
        .map_err(|e| {
            log::error!(
                "[subscription] 读取订阅响应失败: {} ({})",
                e,
                sanitize_subscription_url(url)
            );
            AppError::Network(format!("读取订阅响应失败: {}", e))
        })?;

    let (format, outbounds) = parse_subscription_content(&content).map_err(|e| {
        // 解析失败同样落日志：字节数 + 内容前缀用于分辨「错误页」（HTML/JSON
        // 报错）与「格式漂移」（订阅结构变更），前缀截断防日志刷屏
        let preview: String = content.chars().take(80).collect();
        log::error!(
            "[subscription] 订阅内容解析失败: {}（{} 字节，前缀: {:?}）: {}",
            e,
            content.len(),
            preview,
            sanitize_subscription_url(url)
        );
        e
    })?;
    log::info!(
        "[subscription] 抓取成功: {}（{} 字节，{} 节点）",
        sanitize_subscription_url(url),
        content.len(),
        outbounds.len()
    );
    Ok((format, outbounds, user_info, content))
}

/// 聚合所有 is_active 订阅的出站节点（含当前操作订阅）
///
/// 背景：此前每次导入/刷新/切换只传单个订阅的节点给 build_and_apply_config，
/// 生成 config.json 时会覆盖掉其他活跃订阅的节点，导致"单订阅覆盖"问题。
///
/// 聚合规则：
/// 1. 遍历所有 is_active 订阅，各自读取本地 raw 缓存并解析
/// 2. 应用各订阅自身的过滤/重命名规则（filter_rule）
/// 3. 单个订阅解析失败仅 log::warn 跳过，不让坏订阅拖垮整体
/// 4. tag 冲突时追加订阅名后缀去重（sing-box 要求 outbound tag 唯一）
/// 5. 至少聚合出一个节点，否则返回错误
/// 聚合全部活跃订阅的节点出站（test-core 检测/测速也经此取全量节点池）
pub fn collect_active_outbounds() -> Result<Vec<crate::core::parser::ParsedOutbound>, AppError> {
    collect_active_outbounds_with_sub_tags(None).map(|(outbounds, _)| outbounds)
}

/// 聚合全部活跃订阅的节点出站，并可选收集指定订阅去重后的有效物理节点 tag
fn collect_active_outbounds_with_sub_tags(
    target_sub_id: Option<&str>,
) -> Result<(Vec<crate::core::parser::ParsedOutbound>, Vec<String>), AppError> {
    collect_with_sources(target_sub_id, &mut std::collections::HashMap::new())
}

pub(crate) fn collect_with_sources(
    target_sub_id: Option<&str>,
    sources: &mut std::collections::HashMap<String, String>,
) -> Result<(Vec<crate::core::parser::ParsedOutbound>, Vec<String>), AppError> {
    let subs = load_subscriptions();
    let mut outbounds: Vec<crate::core::parser::ParsedOutbound> = Vec::new();
    let mut sub_tags: Vec<String> = Vec::new();
    let mut seen_tags: std::collections::HashSet<String> = std::collections::HashSet::new();

    for sub in subs.iter().filter(|s| s.is_active) {
        let is_target = target_sub_id == Some(sub.id.as_str());
        let raw = match load_raw_subscription(&sub.id) {
            Some(c) => c,
            None => {
                log::warn!(
                    "[subscription] 活跃订阅 {} 无本地缓存，跳过聚合（URL: {}）",
                    sub.name,
                    sanitize_subscription_url(&sub.url)
                );
                continue;
            }
        };

        match parse_subscription_content(&raw) {
            Ok((_, sub_outbounds)) => {
                let filtered = apply_filter_rules(sub_outbounds, sub.filter_rule.as_ref());
                for mut node in filtered {
                    let original_tag = node.tag.clone();
                    // tag 去重：冲突时追加订阅名后缀
                    if !seen_tags.insert(node.tag.clone()) {
                        node.tag = format!("{} [{}]", original_tag, sub.name);
                        // 极端情况下后缀仍冲突则再加序号
                        let mut idx = 2u32;
                        while !seen_tags.insert(node.tag.clone()) {
                            node.tag = format!("{} [{}]-{}", original_tag, sub.name, idx);
                            idx += 1;
                        }
                        log::info!(
                            "[subscription] 节点 [{}] 与已有出站重名，重命名为 [{}]",
                            original_tag,
                            node.tag
                        );
                    }
                    if is_target
                        && crate::core::parser::is_valid_proxy_node(&node)
                        && !crate::commands::speedtest::is_untestable_node(&node.tag)
                    {
                        sub_tags.push(node.tag.clone());
                    }
                    sources.insert(node.tag.clone(), sub.id.clone());
                    outbounds.push(node);
                }
            }
            Err(e) => {
                // 单个坏订阅不拖垮整体：跳过并告警
                log::warn!(
                    "[subscription] 活跃订阅 {} 解析失败，已跳过聚合: {}",
                    sub.name,
                    e
                );
            }
        }
    }

    if outbounds.is_empty() {
        return Err(AppError::Config(
            "没有任何活跃订阅可用（缓存缺失或全部解析失败）".to_string(),
        ));
    }
    Ok((outbounds, sub_tags))
}

/// 下载 rule-set .srs 文件到本地缓存目录
///
/// 缓存自愈策略：
/// - force=false：已存在且大小 > 100 字节 → 直接使用（正常 .srs 不会小于 100 字节，避免半截损坏缓存被永久复用）
/// - 已存在但过小/缺失/force=true → 下载到 .tmp 临时文件，成功后再 rename 原子替换
/// - 下载失败 → 返回 None（配置降级为无 rule-set），损坏的旧缓存保留待下次自愈
async fn download_rule_set(
    config_dir: &std::path::Path,
    name: &str,
    url: &str,
    force: bool,
) -> Option<String> {
    let local_path = config_dir.join(format!("{}.srs", name));

    // 缓存有效且非强制刷新则直接使用（基本大小校验，防半截文件永久复用）
    if !force {
        if let Ok(meta) = std::fs::metadata(&local_path) {
            if meta.len() > 100 {
                return Some(local_path.to_string_lossy().to_string());
            }
            log::warn!(
                "[subscription] rule-set {} 缓存疑似损坏 ({} 字节)，重新下载",
                name,
                meta.len()
            );
        }
    }

    log::info!("[subscription] 下载 rule-set: {} from {}", name, url);

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .ok()?;

    match client.get(url).send().await {
        Ok(resp) => {
            if !resp.status().is_success() {
                log::warn!("[subscription] 下载 {} 失败: HTTP {}", name, resp.status());
                return None;
            }
            match resp.bytes().await {
                Ok(bytes) if bytes.len() > 100 => {
                    // 先写 .tmp 再 rename，下载失败/中断不会破坏现有缓存文件
                    let tmp_path = config_dir.join(format!("{}.srs.tmp", name));
                    if let Err(e) = std::fs::write(&tmp_path, &bytes) {
                        log::warn!("[subscription] 写入 {} 临时文件失败: {}", name, e);
                        return None;
                    }
                    if let Err(e) = std::fs::rename(&tmp_path, &local_path) {
                        log::warn!("[subscription] 替换 {} 缓存失败: {}", name, e);
                        let _ = std::fs::remove_file(&tmp_path);
                        return None;
                    }
                    log::info!(
                        "[subscription] rule-set {} 下载成功 ({} bytes)",
                        name,
                        bytes.len()
                    );
                    Some(local_path.to_string_lossy().to_string())
                }
                Ok(_) => {
                    log::warn!("[subscription] 下载 {} 返回内容过小，疑似无效文件", name);
                    None
                }
                Err(e) => {
                    log::warn!("[subscription] 读取 {} 下载数据失败: {}", name, e);
                    None
                }
            }
        }
        Err(e) => {
            log::warn!(
                "[subscription] 下载 {} 网络错误: {}（将使用无 rule-set 降级配置）",
                name,
                e
            );
            None
        }
    }
}

/// 手动强制更新 geosite-cn / geoip-cn 规则集（绕过缓存下载最新 .srs），
/// 成功后重建 config.json 让新规则集立即生效。
/// 返回 (geosite_ok, geoip_ok, geosite_size, geoip_size)
#[tauri::command]
pub async fn ruleset_force_update(app_handle: AppHandle) -> ApiResponse<(bool, bool, u64, u64)> {
    let config_dir = crate::get_config_dir();
    let _ = fs::create_dir_all(&config_dir);

    let geosite = download_rule_set(
        &config_dir,
        "geosite-cn",
        RULE_SET_URL_GEOSITE_CN,
        true,
    )
    .await;
    let geoip = download_rule_set(
        &config_dir,
        "geoip-cn",
        RULE_SET_URL_GEOIP_CN,
        true,
    )
    .await;

    let geosite_ok = geosite.is_some();
    let geoip_ok = geoip.is_some();
    let size = |p: &Option<String>| {
        p.as_ref()
            .and_then(|s| std::fs::metadata(s).ok())
            .map(|m| m.len())
            .unwrap_or(0)
    };
    let geosite_size = size(&geosite);
    let geoip_size = size(&geoip);

    if !geosite_ok || !geoip_ok {
        log::warn!(
            "[subscription] 规则集更新不完整: geosite={} geoip={}（旧缓存仍有效）",
            geosite_ok,
            geoip_ok
        );
    }

    // 两个都成功或至少一个成功时重建配置（失败的规则集返回 None 会降级为无该规则——
    // 与激活订阅路径同语义；部分失败时仍重建，用刚下载成功的那个）
    if geosite_ok || geoip_ok {
        if let Err(e) = crate::commands::settings::rebuild_config_from_settings(&app_handle) {
            log::warn!("[subscription] 规则集更新后重建配置失败: {}", e);
        }
    }

    ApiResponse::ok((geosite_ok, geoip_ok, geosite_size, geoip_size))
}

/// 查询本地规则集缓存状态（文件大小 + 修改时间，供前端展示）
#[derive(Debug, Serialize)]
pub struct RuleSetStatus {
    pub geosite_exists: bool,
    pub geosite_size: u64,
    pub geosite_modified: Option<i64>,
    pub geoip_exists: bool,
    pub geoip_size: u64,
    pub geoip_modified: Option<i64>,
}

#[tauri::command]
pub async fn ruleset_get_status() -> ApiResponse<RuleSetStatus> {
    let config_dir = crate::get_config_dir();
    let stat = |name: &str| -> (bool, u64, Option<i64>) {
        let path = config_dir.join(format!("{}.srs", name));
        match std::fs::metadata(&path) {
            Ok(m) => (
                true,
                m.len(),
                m.modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64),
            ),
            Err(_) => (false, 0, None),
        }
    };
    let (g_exists, g_size, g_mtime) = stat("geosite-cn");
    let (i_exists, i_size, i_mtime) = stat("geoip-cn");
    ApiResponse::ok(RuleSetStatus {
        geosite_exists: g_exists,
        geosite_size: g_size,
        geosite_modified: g_mtime,
        geoip_exists: i_exists,
        geoip_size: i_size,
        geoip_modified: i_mtime,
    })
}

/// 地区分组生成开关：所有**活跃**订阅 `auto_group` 的并集（任一开启即生成）
///
/// 单一真相源——导入/属性修改/刷新/切换聚合后的重建全部用它，避免
/// 「设置全局开关」与「读既有配置」两套语义打架。无活跃订阅时返回 true
/// （空池本就不会触发构建，仅作防御性兑底）。
fn effective_auto_group() -> bool {
    load_subscriptions()
        .iter()
        .filter(|s| s.is_active)
        .any(|s| s.auto_group)
}

/// 内部核心函数：根据 outbounds 生成 config.json 并热重载/拉起 sing-box
///
/// `auto_group`：本次生成是否带 {region}-auto 地区优选组。由调用方决定——
/// 导入路径传导入弹窗的勾选（设置仅是其默认值）；刷新/切换聚合/自定义组
/// 等非导入路径传 [`current_config_has_region_groups`]（保留现有结构，
/// 不读设置——否则 auto_group_on_import 又变回全局开关）。
async fn build_and_apply_config(
    app_handle: &AppHandle,
    outbounds: Vec<crate::core::parser::ParsedOutbound>,
    _sidecar_manager: &SidecarManager,
) -> Result<u32, AppError> {
    if outbounds.is_empty() {
        return Err(AppError::Config(
            "解析出的节点为空，无法生成配置".to_string(),
        ));
    }

    let node_count = outbounds.len() as u32;

    let config_dir = crate::get_config_dir();
    let _ = fs::create_dir_all(&config_dir);

    // 尝试下载 rule-set .srs 文件到本地（直连，不经代理）。
    // 并发执行：两个远程源各自独立超时，串行会把冷缓存场景的耗时放大到
    // 2×timeout（jsdelivr 不可达时约 20s）——订阅操作"非常慢"的元凶之一。
    let (geosite_cn_path, geoip_cn_path) = tokio::join!(
        download_rule_set(
            &config_dir,
            "geosite-cn",
            RULE_SET_URL_GEOSITE_CN,
            false,
        ),
        download_rule_set(
            &config_dir,
            "geoip-cn",
            RULE_SET_URL_GEOIP_CN,
            false,
        ),
    );

    let settings = crate::commands::settings::settings_get_internal(app_handle);
    let (mixed_port, clash_api_port) = crate::speedtest::get_configured_ports(app_handle);
    // unlock 匹配数据源：节点最近一次解锁检测结果（复用共享加载函数）
    let unlock_state = crate::core::config_builder::load_unlock_state_map();
    let config_builder = ConfigBuilder::new(outbounds)
        .with_ports(mixed_port, clash_api_port)
        .with_allow_lan(settings.allow_lan)
        .with_local_rule_sets(geosite_cn_path, geoip_cn_path)
        .with_custom_groups(settings.custom_group_rules.clone())
        .with_unlock_state(unlock_state)
        .with_auto_group(effective_auto_group())
        .with_region_exclusions(settings.region_group_exclusions.clone())
        .with_dns(
            settings.dns_remote_doh.clone(),
            settings.dns_timeout_secs,
            settings.dns_optimistic_cache,
            settings.dns_smart_routing_v2,
        )
        .with_bootstrap_doh(settings.dns_bootstrap_doh.clone())
        .with_bootstrap_backup_doh(settings.dns_bootstrap_backup_doh.clone());
    let config_json = config_builder.build()?;

    let config_path = config_dir.join("config.json");
    let _apply = crate::system::startup::APPLY.lock().await;
    let backup_path = config_dir.join("config.backup.json");

    // 读取写盘前的既有最终配置字节（已包含 rebuild_config_from_settings 叠加项），
    // 用于运行态判定新配置是否与当前生效配置完全一致。
    let previous_config_bytes = if config_path.exists() {
        Some(fs::read(&config_path).map_err(|e| AppError::Io(format!("读取旧配置失败: {e}")))?)
    } else {
        None
    };
    let core_running = crate::commands::settings::core_query_running(app_handle.clone())
        .await
        .data
        .ok_or_else(|| AppError::Sidecar("内核状态未知，原配置未变更".into()))?;

    // 备份当前配置文件
    if let Some(previous) = previous_config_bytes.as_ref() {
        crate::fs_utils::atomic_write(&backup_path, previous)
            .map_err(|e| AppError::Io(format!("备份旧配置失败: {e}")))?;
    }

    // 原子写（tmp+rename）+ 序列化失败即报错：旧实现直接 fs::write 覆盖主
    // config.json 且 unwrap_or_default()——写一半崩溃会留下截断文件，
    // 序列化失败会写入 "null"，两者都会让下次内核启动拒载。
    let serialized = serde_json::to_string_pretty(&config_json)
        .map_err(|e| AppError::Config(format!("序列化 config.json 失败: {}", e)))?;
    crate::fs_utils::atomic_write(&config_path, serialized.as_bytes())
        .map_err(|e| AppError::Io(format!("保存 config.json 失败: {}", e)))?;

    // 让新 config.json 生效：仅当内核确实在运行时才需要重启应用新配置
    // （sing-box 1.14 无运行时重载 API，运行态必须重启；未运行态配置已落盘，
    // 内核下次启动自然生效，订阅操作不应依赖也无法触发内核启动）。
    //
    // 旧行为在此处无条件调用 apply_core_mode_with_fallback，带来三个问题：
    // 1. 直连模式（代理未启动）走 finalize_direct_release，其系统代理关闭一旦
    //    失败（无 TCC 授权 / 第三方代理占用）即返回 Err，整个订阅操作被回滚
    //    ——"未启动就添加失败"；
    // 2. 该失败路径还会 spawn_core_only 把内核拉起来——"必须启动 sing-box
    //    才能操作"的观感来源；
    // 3. 运行态每次操作都 stop+start+3s API 等待+系统代理往返，叠加冷缓存
    //    rule-set 下载，整体表现为"非常慢"。
    let restore = || -> Result<(), AppError> {
        if let Some(previous) = previous_config_bytes.as_ref() {
            crate::fs_utils::atomic_write(&config_path, previous)
                .map_err(|e| AppError::Io(format!("旧配置写回失败: {e}")))
        } else {
            std::fs::remove_file(&config_path)
                .map_err(|e| AppError::Io(format!("撤销首次配置失败: {e}")))
        }
    };
    let prepare = async {
        crate::commands::settings::rebuild_config_from_settings(app_handle)?;
        let bytes = fs::read(&config_path).map_err(|e| AppError::Io(e.to_string()))?;
        let bin = crate::core::sidecar::SidecarManager::resolve_binary_path()?;
        core_readiness::validate(&bin, &bytes)
            .await
            .map_err(AppError::Config)?;
        Ok::<_, AppError>(bytes)
    }
    .await;
    let bytes = match prepare {
        Ok(v) => v,
        Err(e) => {
            restore().map_err(|r| AppError::Config(format!("配置失败 ({e})，回滚失败 ({r})")))?;
            return Err(e);
        }
    };
    if !core_running {
        log::info!(
            "[subscription] 内核未运行，新配置已写入 config.json（{} 个节点），将在内核下次启动时生效",
            node_count
        );
        // 探测面（轻平面）独立于主内核：自有 test-core 进程，内核停着也要刷新。
        // 此前这里早退不投递 ensure_pipeline，订阅切换后平面留旧快照，内核下次
        // 拉起即 tag 零交集——批量测延迟/解锁整批秒败（2026-10-23 17:47 实录：
        // 排他切换 367→82，三次批量 0/82，解锁批降级串行 5.5 分钟）。
        crate::probe::spawn_pipeline_refresh(app_handle);
        let _ = app_handle.emit("proxy-groups-updated", "config-rebuilt");
        return Ok(node_count);
    }

    // 运行态先将设置覆写落盘得到最终 config.json，再与修改前内容对比：
    // 若订阅更新后节点与规则完全未变，跳过内核与 TUN 重启，避免每小时闪断。
    if previous_config_bytes.as_ref() == Some(&bytes) {
        let _ = app_handle.emit("proxy-groups-updated", "config-unchanged");
        return Ok(node_count);
    }
    let clash_client = ClashApiClient::default();
    if let Err(e) = crate::system::startup::apply_locked(app_handle).await {
        restore().map_err(|r| AppError::Sidecar(format!("启动失败 ({e})，回滚失败 ({r})")))?;
        if previous_config_bytes.is_none() {
            return Err(AppError::Sidecar(format!("启动失败 ({e})，无旧配置")));
        }
        return Err(AppError::Sidecar(
            match crate::system::startup::apply_locked(app_handle).await {
                Ok(()) => format!("新配置启动失败 ({e})，旧配置已恢复并通过就绪检查"),
                Err(r) => format!("新配置启动失败 ({e})，恢复旧配置也失败 ({r})"),
            },
        ));
    }
    let mut api_ready = false;
    for i in 0..10 {
        tokio::time::sleep(tokio::time::Duration::from_millis(300)).await;
        if clash_client.get_proxies().await.is_ok() {
            api_ready = true;
            log::info!("[subscription] ClashAPI 已就绪 (等待 {}ms)", (i + 1) * 300);
            break;
        }
    }
    if !api_ready {
        log::warn!("[subscription] ClashAPI 在 3 秒内未就绪，后续代理列表可能暂时为空");
    }

    // 节点表刷新：探测面消费生成时刻的订阅快照。
    //
    // 这里**不再**逐组触发 URLTest 测速。旧实现对每个「尚无 now」的 urltest 组
    // 串行发一次组级测速（每组 10s 超时上限），实测 8 组串行耗时 23s
    // （auroweave.log 07:11:29→07:11:52），而这些组互为子集、测的又是同一批
    // 节点，纯属重复劳动；更糟的是它阻塞在「网络已重载、组还没选出节点」的
    // 窗口里，正是用户感知「恢复网络很慢」的那段。
    //
    // 现在改为：ensure_pipeline（幂等）——refresh 补表 + 按需补建选点器/
    // 调度循环/健康守卫。启动时探测面 refresh 失败的场景由这里兜底补齐，
    // 自动切换不再整场静默失效。
    //
    // 投递不依赖 api_ready：apply_core_mode_with_fallback 内部在内核拉起后已统一
    // 触发 spawn_pipeline_refresh，此处不再重复投递，避免产生双重刷新日志。
    log::info!("[subscription] 订阅刷新完成，节点集已就绪");

    // 广播策略组变更事件（前端实时同步自定义真实组与虚拟组列表）
    let _ = app_handle.emit("proxy-groups-updated", "config-rebuilt");

    // 系统代理同步由 apply_core_mode_with_fallback 按当前模式统一处理
    // （走到这里的内核必然在运行），不再在此重复 networksetup 往返

    Ok(node_count)
}

/// 导入订阅并生成/热重载/拉起 sing-box，同时将其设为活跃订阅
#[tauri::command]
pub async fn subscription_import(
    app_handle: AppHandle,
    name: String,
    url: String,
    auto_group: bool,
    sidecar_manager: State<'_, Arc<SidecarManager>>,
) -> Result<ApiResponse<Subscription>, AppError> {
    log::info!(
        "[subscription] 开始导入订阅: {} (URL: {})",
        name,
        sanitize_subscription_url(&url)
    );

    // 0. 重复检测：如果 URL 已存在则提示已存在
    let existing = load_subscriptions();
    if let Some(existing_sub) = existing.iter().find(|s| s.url == url) {
        log::warn!(
            "[subscription] 订阅 URL 已存在: {} (ID: {})",
            existing_sub.name,
            existing_sub.id
        );
        return Ok(ApiResponse::err(
            format!(
                "订阅「{}」已存在，请勿重复导入；如需更新请使用刷新功能",
                existing_sub.name
            ),
            409,
        ));
    }

    // 1+2. 拉取并解析
    let (format, outbounds, user_info, raw_text) = match fetch_and_parse(&url, None).await {
        Ok(res) => res,
        Err(e) => {
            log::error!("[subscription] 拉取/解析订阅失败: {}", e);
            return Ok(ApiResponse::err(e, 400));
        }
    };

    let format_str = match format {
        SubscriptionFormat::SingboxJson => "singbox",
        SubscriptionFormat::ClashYaml => "clash",
        SubscriptionFormat::Base64Uri => "v2ray",
        SubscriptionFormat::Unknown => "unknown",
    }
    .to_string();

    log::info!(
        "[subscription] 订阅解析成功，格式: {}, 节点数: {}",
        format_str,
        outbounds.len()
    );

    // 3+4+5. 生成配置并应用
    // 是否加入聚合由设置 import_auto_aggregate 决定（默认 false = 导入后备用，
    // 不下场参与节点聚合）。注意：聚合读取的是各订阅的 raw 缓存，新订阅的 raw
    // 在 build 之前先落盘；即使本订阅不加入，已有活跃订阅的聚合也要重建
    // （导入动作本身不改变其他订阅的聚合结果，无需重建——见下方分支）。
    let auto_aggregate =
        crate::commands::settings::settings_get_internal(&app_handle).import_auto_aggregate;
    let has_other_active = existing.iter().any(|s| s.is_active);
    let sub = Subscription {
        id: uuid::Uuid::new_v4().to_string(),
        name: name.clone(),
        url: url.clone(),
        format: format_str.clone(),
        source_type: "remote".to_string(),
        local_file_path: None,
        user_agent: None,
        auto_update_interval_hours: Some(12),
        auto_update_interval_minutes: Some(720),
        last_updated: Some(chrono::Utc::now().timestamp_millis()),
        node_count: Some(outbounds.len() as u32),
        is_active: auto_aggregate,
        user_info,
        filter_rule: None,
        // 导入弹窗勾选落为订阅属性（配置订阅属性可改；重建取活跃订阅并集）
        auto_group,
        auto_update_on_dns_fail: false,
        auto_test_latency_on_update: false,
        auto_test_speed_on_update: false,
        auto_test_unlock_on_update: false,
    };
    save_raw_subscription(&sub.id, &raw_text);
    {
        // 事务内：追加新订阅，其他订阅的活跃状态不动
        // （多订阅语义：导入不下线已有聚合，与 activate/refresh 一致）
        let mut all_subs = existing.clone();
        all_subs.push(sub.clone());
        // 先持久化一次聚合所需的活跃状态（含新订阅 raw 已落盘）
        if let Err(e) = save_subscriptions(&all_subs) {
            log::warn!("[subscription] 预写订阅列表失败: {}", e);
        }
    }

    // 仅当新订阅加入聚合、或已有其他活跃订阅时，才需要重建配置：
    // - 加入聚合：新订阅节点进入配置；
    // - 有其他活跃订阅：聚合结果不变（本订阅未加入），配置无需重建；
    // - 两者皆无（默认不聚合且无活跃订阅）：保持现有 config.json 不动，
    //   用户点「加入聚合」时再生效——导入本身不依赖内核是否运行。
    if auto_aggregate {
        // 聚合所有活跃订阅（含刚导入的）节点生成配置
        let aggregated = match collect_active_outbounds() {
            Ok(nodes) => nodes,
            Err(e) => {
                log::error!("[subscription] 聚合活跃订阅失败: {}", e);
                let mut rollback_subs = existing.clone();
                rollback_subs.retain(|item| item.id != sub.id);
                let _ = save_subscriptions(&rollback_subs);
                let _ = fs::remove_file(get_raw_subscription_path(&sub.id));
                return Ok(ApiResponse::err(e, 500));
            }
        };
        // 聚合节点已生成并写入 config.json（返回值仅作日志参考，订阅自身
        // 节点数见下方持久化）；地区组开关取活跃订阅 auto_group 并集，
        // 本订阅的字段来自导入弹窗勾选
        if let Err(e) = build_and_apply_config(&app_handle, aggregated, sidecar_manager.inner())
            .await
        {
            log::error!("[subscription] 应用配置失败: {}", e);
            let mut rollback_subs = existing.clone();
            rollback_subs.retain(|item| item.id != sub.id);
            let _ = save_subscriptions(&rollback_subs);
            let _ = fs::remove_file(get_raw_subscription_path(&sub.id));
            return Ok(ApiResponse::err(e, 500));
        }
    } else {
        log::info!(
            "[subscription] 新订阅未加入聚合（备用态），config.json 保持现状；当前有其他活跃订阅: {}",
            has_other_active
        );
    }

    // 6. 持久化：node_count 记录本订阅自身节点数。
    // 历史缺陷：此处曾写入 build_and_apply_config 返回的聚合总数，导致新卡片
    // 显示所有活跃订阅的节点量总和（用户观感："SKYLUMO 卡片节点数变成了新订阅
    // 的数量"）；刷新/切换路径同病，均已改为自身过滤后的节点数。
    let own_node_count = outbounds.len() as u32;
    let mut all_subs = existing;
    let mut final_sub = sub;
    final_sub.node_count = Some(own_node_count);
    all_subs.push(final_sub.clone());
    if let Err(e) = save_subscriptions(&all_subs) {
        log::error!("[subscription] 持久化订阅列表失败: {}", e);
        return Ok(ApiResponse::err(
            format!("订阅已生效但持久化失败: {}", e),
            500,
        ));
    }

    Ok(ApiResponse::ok(final_sub))
}

/// 从当前聚合节点池全量重建 config.json（供订阅属性变更等触发结构重生用）
///
/// 与 `rebuild_config_from_settings` 的区别：后者只把设置覆写到**既有**
/// config.json（端口/DNS/TUN），不重建分组结构；auto_group 并集等影响
/// ConfigBuilder **生成结构**的字段变更必须走本函数从订阅池重新生成。
/// 无聚合节点时静默跳过（不视为错误）。
pub(crate) async fn rebuild_pool_config(app_handle: &AppHandle) -> Result<(), AppError> {
    let aggregated = match collect_active_outbounds() {
        Ok(nodes) => nodes,
        Err(e) => {
            log::info!("[subscription] 无聚合节点可用，跳过结构重建: {}", e);
            return Ok(());
        }
    };
    if aggregated.is_empty() {
        log::info!("[subscription] 无聚合节点可用，跳过结构重建");
        return Ok(());
    }
    let sm = app_handle
        .state::<Arc<SidecarManager>>()
        .inner()
        .clone();
    build_and_apply_config(app_handle, aggregated, &sm).await?;
    Ok(())
}

/// 应用「已删除的地区分组」列表：落盘 settings + 从节点池重建配置
///
/// 前端侧栏删除地区组 / 自定义区域管理恢复时调用。单一命令保证
/// 「写入排除列表」与「结构重建」原子（旧模式前端异步写 settings 与
/// 重建存在竞态，组不出现）。
#[tauri::command]
pub async fn region_exclusions_apply(
    app_handle: AppHandle,
    exclusions: Vec<String>,
) -> ApiResponse<()> {
    if let Err(e) = crate::commands::settings::update_settings_internal(
        &app_handle,
        serde_json::json!({ "region_group_exclusions": exclusions }),
    ) {
        return ApiResponse::err(format!("保存地区分组排除列表失败: {}", e), 500);
    }
    log::info!("[subscription] 地区分组排除列表已更新（{} 项），从节点池重建", exclusions.len());
    if let Err(e) = rebuild_pool_config(&app_handle).await {
        return ApiResponse::err(format!("重建配置失败: {}", e), 500);
    }
    ApiResponse::ok(())
}

/// 应用「节点聚合」（balance）负载均衡设置：落盘 settings + 就地热更新管理器
///
/// 前端 GroupEditModal 的开关/间隔变更调用。轮换语义详见
/// probe::load_balance 模块文档（应用侧 round-robin，非按请求分发）。
#[tauri::command]
pub async fn load_balance_apply(
    app_handle: AppHandle,
    enabled: bool,
    interval_secs: u32,
) -> ApiResponse<()> {
    let interval = interval_secs.clamp(10, 600);
    if let Err(e) = crate::commands::settings::update_settings_internal(
        &app_handle,
        serde_json::json!({
            "load_balance_enabled": enabled,
            "load_balance_interval_secs": interval
        }),
    ) {
        return ApiResponse::err(format!("保存负载均衡设置失败: {}", e), 500);
    }
    if let Some(slot) = app_handle.try_state::<crate::probe::LbSlot>() {
        if let Some(mgr) = slot.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            mgr.update_config(enabled, (interval as i64) * 1000);
        }
    }
    ApiResponse::ok(())
}

/// 获取所有已保存订阅（从 subscriptions.json 读取）
///
/// 附带 node_count 自愈：该字段曾被写入"聚合总数"（导入/刷新/切换路径的历史
/// 缺陷），导致卡片显示其他订阅的节点量。有 raw 缓存的订阅按自身解析结果
/// （含过滤规则）重算；无缓存的保留原值（下次刷新/切换时自然修正）。
/// 仅修正内存返回值，不在此读路径落盘。
#[tauri::command]
pub async fn subscription_get_all() -> ApiResponse<Vec<Subscription>> {
    let mut subs = load_subscriptions();
    for sub in subs.iter_mut() {
        let Some(raw) = load_raw_subscription(&sub.id) else {
            continue;
        };
        if let Ok((_, nodes)) = parse_subscription_content(&raw) {
            let own_count = apply_filter_rules(nodes, sub.filter_rule.as_ref()).len() as u32;
            if sub.node_count != Some(own_count) {
                log::info!(
                    "[subscription] 自愈订阅 {} 的节点数: {:?} -> {}",
                    sub.name,
                    sub.node_count,
                    own_count
                );
                sub.node_count = Some(own_count);
            }
        }
    }
    ApiResponse::ok(subs)
}

/// 订阅池删空/删减或过滤规则变更后同步重建 `config.json`（零节点时重置为 minimal 配置并刷新探测面）
async fn sync_config_after_subscription_pool_change(app_handle: &AppHandle, event_reason: &str) {
    match collect_active_outbounds() {
        Ok(nodes) if !nodes.is_empty() => {
            let sm = SidecarManager::new();
            if let Err(e) = build_and_apply_config(app_handle, nodes, &sm).await {
                log::warn!("[subscription] 订阅池变更后重建配置失败: {}", e);
            }
            return;
        }
        _ => {}
    }

    let (mixed_port, clash_api_port) = crate::speedtest::get_configured_ports(app_handle);
    let minimal =
        crate::core::config_builder::generate_minimal_config(mixed_port, clash_api_port);
    let config_path = crate::get_config_dir().join("config.json");
    if let Ok(text) = serde_json::to_string_pretty(&minimal) {
        let _ = fs::write(&config_path, text);
    }
    let _ = crate::commands::settings::rebuild_config_from_settings(app_handle);

    let core_running = crate::commands::settings::core_query_running(app_handle.clone())
        .await
        .data
        .unwrap_or(false);
    if core_running {
        if let Err(e) = crate::system::startup::apply_core_mode_with_fallback(app_handle).await {
            log::warn!("[subscription] 无活跃订阅重置配置重载内核失败: {}", e);
        }
    } else {
        crate::probe::spawn_pipeline_refresh(app_handle);
    }
    let _ = app_handle.emit("proxy-groups-updated", event_reason);
}

/// 删除订阅（从 subscriptions.json 中移除对应记录）
///
/// 联动清理该订阅节点的解锁/测速历史（plan-O O-3）：节点随订阅消失后
/// 其历史记录成为孤儿数据（按 tag 查询永远查不到消费者）。
#[tauri::command]
pub async fn subscription_delete(app_handle: AppHandle, id: String) -> ApiResponse<()> {
    if let Err(e) = validate_subscription_id(&id) {
        return ApiResponse::err(e, 400);
    }
    log::info!("[subscription] 删除订阅: {}", id);
    let mut all_subs = load_subscriptions();
    let before_len = all_subs.len();
    let was_active = all_subs.iter().any(|s| s.id == id && s.is_active);
    all_subs.retain(|s| s.id != id);
    if all_subs.len() < before_len {
        // 删除前快照该订阅的节点 tag（raw 缓存仍在，可解析出 tag 列表）
        let deleted_tags: Vec<String> = load_raw_subscription(&id)
            .and_then(|raw| parse_subscription_content(&raw).ok())
            .map(|(_, nodes)| nodes.into_iter().map(|n| n.tag).collect())
            .unwrap_or_default();
        let _ = fs::remove_file(get_raw_subscription_path(&id));
        if let Err(e) = save_subscriptions(&all_subs) {
            return ApiResponse::err(format!("删除订阅失败: {}", e), 500);
        }
        if !deleted_tags.is_empty() {
            crate::core::stats_db::delete_history_by_tags(&deleted_tags);
            log::info!(
                "[subscription] 已联动清理订阅 {} 的 {} 个节点历史记录",
                id,
                deleted_tags.len()
            );
        }
        if was_active {
            sync_config_after_subscription_pool_change(&app_handle, "subscription-deleted").await;
        }
        log::info!("[subscription] 订阅 {} 已删除", id);
    }
    ApiResponse::ok(())
}

/// 批量删除所有订阅（清空订阅列表；同 subscription_delete 联动清理全部历史）
#[tauri::command]
pub async fn subscription_delete_all(app_handle: AppHandle) -> ApiResponse<()> {
    log::info!("[subscription] 删除所有订阅");

    // 删除前快照全部节点 tag（跨订阅含去重后缀的最终 tag）
    let all_tags: Vec<String> = collect_active_outbounds()
        .unwrap_or_default()
        .into_iter()
        .map(|n| n.tag)
        .collect();

    let raw_dir = crate::get_config_dir().join("subscriptions_raw");
    let _ = fs::remove_dir_all(&raw_dir);

    if !get_subscriptions_path().exists() {
        if !all_tags.is_empty() {
            crate::core::stats_db::delete_history_by_tags(&all_tags);
        }
        sync_config_after_subscription_pool_change(&app_handle, "subscriptions-cleared").await;
        return ApiResponse::ok(());
    }

    if let Err(e) = fs::remove_file(get_subscriptions_path()) {
        return ApiResponse::err(format!("清空订阅列表失败: {}", e), 500);
    }

    if !all_tags.is_empty() {
        crate::core::stats_db::delete_history_by_tags(&all_tags);
        log::info!(
            "[subscription] 已联动清理 {} 个节点的历史记录",
            all_tags.len()
        );
    }

    sync_config_after_subscription_pool_change(&app_handle, "subscriptions-cleared").await;
    log::info!("[subscription] 所有订阅已清空");
    ApiResponse::ok(())
}

/// 定时刷新只在内存中暂存已下载的轮换，应用前不改写磁盘或更新上次成功时间。
struct DeferredRotation {
    subscription: Subscription,
    fetched_at: i64,
    raw_text: String,
    user_info: Option<SubscriptionUserInfo>,
    activity: ProxyActivity,
}

impl DeferredRotation {
    fn still_current(&self, sub: &Subscription, now: i64) -> bool {
        &self.subscription == sub
            && sub.is_active
            && effective_auto_update_interval_ms(sub)
                .is_some_and(|interval| (0..interval).contains(&(now - self.fetched_at)))
    }
}

/// 最多等待十分钟或订阅周期的四分之一，向下取整至轮询节拍。
fn rotation_can_wait(age_ms: i64, interval_ms: i64) -> bool {
    const MAX_WAIT_MS: i64 = 10 * 60_000;
    let tick = AUTO_UPDATE_POLL_SECS as i64 * 1000;
    let budget = (interval_ms / 4).min(MAX_WAIT_MS) / tick * tick;
    (0..budget).contains(&age_ms)
}

/// 严格比较每个节点。仅泛解析域名首段批量变化时才允许短暂推迟，
/// IP、端口、认证、协议参数、成员或次序发生变化均按正常流程立即应用。
fn only_wildcard_prefixes_rotated(
    old: &[crate::core::parser::ParsedOutbound],
    new: &[crate::core::parser::ParsedOutbound],
) -> bool {
    if old.len() != new.len() {
        return false;
    }
    let DomainChangeCheck::NeedsWildcardIpCheck(parents) =
        compare_node_domains_sync(Some(old), new)
    else {
        return false;
    };
    old.iter().zip(new).all(|(a, b)| {
        if a.tag != b.tag || a.r#type != b.r#type || a.server_port != b.server_port {
            return false;
        }
        if a.server == b.server {
            return a.raw_json == b.raw_json;
        }
        let (Some((_, left)), Some((_, right))) = (
            a.server.as_deref().and_then(split_host_parent),
            b.server.as_deref().and_then(split_host_parent),
        ) else {
            return false;
        };
        if left != right || !parents.iter().any(|(parent, _, _)| parent == left) {
            return false;
        }
        let (Some(before), Some(after)) = (a.raw_json.as_object(), b.raw_json.as_object()) else {
            return false;
        };
        before.len() == after.len()
            && before.get("server").and_then(|v| v.as_str()) == a.server.as_deref()
            && after.get("server").and_then(|v| v.as_str()) == b.server.as_deref()
            && before.iter().all(|(k, v)| k == "server" || after.get(k) == Some(v))
    })
}

/// 刷新订阅（重新拉取 URL 并更新节点）
#[tauri::command]
pub async fn subscription_refresh(
    app_handle: AppHandle,
    id: String,
    sidecar_manager: State<'_, Arc<SidecarManager>>,
) -> Result<ApiResponse<Subscription>, AppError> {
    refresh_subscription_inner(app_handle, id, sidecar_manager, None).await
}

/// 手动刷新、域名故障恢复直接执行。只有定时刷新会传入等待空闲的任务表。
async fn refresh_subscription_inner(
    app_handle: AppHandle,
    id: String,
    sidecar_manager: State<'_, Arc<SidecarManager>>,
    mut pending: Option<&mut std::collections::HashMap<String, DeferredRotation>>,
) -> Result<ApiResponse<Subscription>, AppError> {
    if let Err(e) = validate_subscription_id(&id) {
        return Ok(ApiResponse::err(e, 400));
    }
    log::info!("[subscription] 刷新订阅: {}", id);

    let mut all_subs = load_subscriptions();
    let sub = match all_subs.iter().find(|s| s.id == id) {
        Some(s) => s.clone(),
        None => return Ok(ApiResponse::err("找不到对应的订阅记录", 404)),
    };

    let scheduled = pending.is_some() && sub.source_type == "remote";
    let now = chrono::Utc::now().timestamp_millis();
    if scheduled && should_auto_update_subscription(&sub, now, None).is_none() {
        return Ok(ApiResponse::ok(sub));
    }
    let queued = pending.as_mut().and_then(|map| map.remove(&id));
    let mut previous_activity = None;
    let mut fetched_at = now;
    // 订阅被修改、手动刷新或停用后，不得再应用先前下载的内容。
    let (format, outbounds, user_info, raw_text) = if let Some(job) =
        queued.filter(|job| job.still_current(&sub, now))
    {
        previous_activity = Some(job.activity);
        fetched_at = job.fetched_at;
        let (format, nodes) = parse_subscription_content(&job.raw_text)?;
        (format, nodes, job.user_info, job.raw_text)
    } else if is_local_file_source(&sub) {
        let content = match read_local_subscription_file(&sub) {
            Ok(c) => c,
            Err(e) => {
                log::error!("[subscription] 读取本地订阅文件失败: {}", e);
                return Ok(ApiResponse::err(e, 400));
            }
        };
        match parse_subscription_content(&content) {
            Ok((format, outbounds)) => (format, outbounds, None, content),
            Err(e) => {
                log::error!("[subscription] 解析本地订阅失败: {}", e);
                return Ok(ApiResponse::err(e, 400));
            }
        }
    } else {
        match fetch_and_parse(&sub.url, sub.user_agent.as_deref()).await {
            Ok(res) => res,
            Err(e) => return Ok(ApiResponse::err(e, 400)),
        }
    };

    // 必须在覆写 raw 缓存之前读取旧节点快照，用于更新后比对节点域名是否变化
    let old_own_outbounds = load_raw_subscription(&id)
        .and_then(|old_raw| parse_subscription_content(&old_raw).ok())
        .map(|(_, parsed)| apply_filter_rules(parsed, sub.filter_rule.as_ref()));

    let format_str = match format {
        SubscriptionFormat::SingboxJson => "singbox",
        SubscriptionFormat::ClashYaml => "clash",
        SubscriptionFormat::Base64Uri => "v2ray",
        SubscriptionFormat::Unknown => "unknown",
    }
    .to_string();

    // 当前订阅的过滤结果用于本订阅的 node_count 统计（自身节点数，
    // 而非聚合总数）；实际配置使用所有活跃订阅的聚合结果
    let own_outbounds = apply_filter_rules(outbounds, sub.filter_rule.as_ref());
    if let Some(queue) = pending.filter(|_| scheduled) {
        let interval_ms = effective_auto_update_interval_ms(&sub).unwrap_or_default();
        if sub.is_active
            && format_str == sub.format
            && rotation_can_wait(now - fetched_at, interval_ms)
            && old_own_outbounds.as_deref().is_some_and(|old| {
                only_wildcard_prefixes_rotated(old, &own_outbounds)
            })
        {
            let client = ClashApiClient::default();
            if let Ok(Ok(snapshot)) =
                tokio::time::timeout(Duration::from_millis(800), client.get_connections()).await
            {
                let activity = ProxyActivity::from_snapshot(&snapshot);
                if activity.busy_since(previous_activity.as_ref()) {
                    if previous_activity.is_none() {
                        log::info!("[auto_updater] 仅节点域名随机前缀轮换，等待代理传输空闲再应用");
                    }
                    // 暂存原文，下次用原始解析结果重新过滤，不能对过滤后的节点二次改名。
                    queue.insert(
                        id,
                        DeferredRotation {
                            subscription: sub.clone(),
                            fetched_at,
                            raw_text,
                            user_info,
                            activity,
                        },
                    );
                    return Ok(ApiResponse::ok(sub));
                }
            }
        }
        all_subs = load_subscriptions();
        if !all_subs.iter().any(|current| current == &sub) {
            log::info!("[auto_updater] 下载期间订阅已变更，放弃本次旧结果");
            return Ok(ApiResponse::ok(sub));
        }
        if previous_activity.is_some() {
            log::info!(
                "[auto_updater] 结束等待，准备应用已缓存的域名轮换（已等待 {} 秒）",
                (now - fetched_at) / 1000
            );
        }
    }
    save_raw_subscription(&id, &raw_text);

    // 刷新只影响本订阅的活跃状态，不动其他订阅（多订阅聚合语义）：
    // 被刷新的订阅保持其原有 is_active 值
    for s in all_subs.iter_mut() {
        if s.id == id {
            s.last_updated = Some(chrono::Utc::now().timestamp_millis());
            s.format = format_str.clone();
            if user_info.is_some() {
                s.user_info = user_info.clone();
            }
        }
    }
    if let Err(e) = save_subscriptions(&all_subs) {
        log::warn!("[subscription] 预写订阅列表失败: {}", e);
    }

    // 刷新不改变聚合状态：默认不聚合（import_auto_aggregate=false）后
    // "全部备用"是常见态，旧逻辑在无活跃订阅时自动置活本订阅，会把用户
    // 刻意备用的订阅强行拉进节点池。
    // - 本订阅活跃：重建聚合配置（下方流程）；
    // - 本订阅备用：仅更新内容缓存与元数据，config.json 不动。
    let sub_active_tags = if sub.is_active {
        let (aggregated, tags) = match collect_active_outbounds_with_sub_tags(Some(&id)) {
            Ok(a) => a,
            Err(e) => {
                log::error!("[subscription] 聚合活跃订阅失败: {}", e);
                return Ok(ApiResponse::err(e, 500));
            }
        };
        // 聚合节点已生成并写入 config.json（返回值仅作日志参考）；
        // 刷新不改变分组结构：地区组开关取活跃订阅 auto_group 并集
        if let Err(e) = build_and_apply_config(&app_handle, aggregated, sidecar_manager.inner())
            .await
        {
            return Ok(ApiResponse::err(e, 500));
        }
        tags
    } else {
        log::info!(
            "[subscription] 订阅 {} 为备用态，刷新仅更新内容缓存，不重建配置",
            id
        );
        Vec::new()
    };

    for s in all_subs.iter_mut() {
        if s.id == id {
            s.last_updated = Some(chrono::Utc::now().timestamp_millis());
            // node_count = 本订阅自身过滤后的节点数（历史缺陷：曾写聚合总数，
            // 卡片会显示其他订阅的节点量）
            s.node_count = Some(own_outbounds.len() as u32);
            s.format = format_str.clone();
            if user_info.is_some() {
                s.user_info = user_info.clone();
            }
        }
    }
    if let Err(e) = save_subscriptions(&all_subs) {
        log::error!("[subscription] 刷新后持久化订阅列表失败: {}", e);
        return Ok(ApiResponse::err(
            format!("订阅已刷新但持久化失败: {}", e),
            500,
        ));
    }

    let updated = all_subs.iter().find(|s| s.id == id).cloned().unwrap_or(sub);
    let _ = app_handle.emit("subscriptions-updated", &id);

    let now_ms = chrono::Utc::now().timestamp_millis();
    // 任一路径成功刷新后同步记入域名失效冷却，防止刚更新完数分钟内又被 DNS 巡检重复触发刷新
    set_cooldown(&DNS_FAIL_COOLDOWN, &id, now_ms + DNS_FAIL_REFRESH_COOLDOWN_MS);

    // 活跃订阅更新后，若开启了任一自动检测开关且节点域名或入口 IP 发生变化，则异步串行执行对应检测；
    // 若仅泛解析随机前缀轮换且父域/端口/入口 IP 均未变化则跳过，避免高频重复检测。
    let has_any_post_test = updated.auto_test_latency_on_update
        || updated.auto_test_unlock_on_update
        || updated.auto_test_speed_on_update;
    if updated.is_active && has_any_post_test {
        if has_node_domains_or_ips_changed(old_own_outbounds.as_deref(), &own_outbounds).await {
            if !sub_active_tags.is_empty() {
                if is_in_cooldown(&POST_UPDATE_TEST_COOLDOWN, &id, now_ms) {
                    log::info!(
                        "[subscription] 订阅 {} 处于更新后自动检测冷却窗口（30 分钟），跳过本次检测",
                        updated.name
                    );
                } else {
                    set_cooldown(
                        &POST_UPDATE_TEST_COOLDOWN,
                        &id,
                        now_ms + POST_UPDATE_TEST_COOLDOWN_MS,
                    );
                    spawn_post_update_auto_tests(app_handle.clone(), updated.clone(), sub_active_tags);
                }
            }
        } else {
            log::info!(
                "[subscription] 订阅 {} 更新后节点域名/入口 IP 未变化，跳过自动检测",
                updated.name
            );
        }
    }

    Ok(ApiResponse::ok(updated))
}

/// 切换订阅聚合开关 — 多订阅同时启用语义
///
/// - 目标订阅未激活：重新拉取并加入聚合（其他活跃订阅保留）
/// - 目标订阅已激活：从聚合中移除（toggle）。移除后若无任何活跃订阅，
///   拉取结果仍落盘缓存但返回提示，不再切换到其他订阅
///
/// `exclusive = true` 时为排他切换（订阅中心「仅用这个」按钮）：
/// 目标订阅置活、其余订阅全部移出聚合，节点池只含目标订阅——
/// 单订阅用户的"切换到某个订阅"一键操作；目标已是唯一活跃订阅时
/// 为空操作（幂等成功，不拉取不重建）。
#[tauri::command]
pub async fn subscription_activate(
    app_handle: AppHandle,
    id: String,
    exclusive: bool,
    sidecar_manager: State<'_, Arc<SidecarManager>>,
) -> Result<ApiResponse<Subscription>, AppError> {
    if let Err(e) = validate_subscription_id(&id) {
        return Ok(ApiResponse::err(e, 400));
    }
    log::info!(
        "[subscription] 切换订阅聚合开关: {} (exclusive={})",
        id,
        exclusive
    );

    let mut all_subs = load_subscriptions();
    let sub = match all_subs.iter().find(|s| s.id == id) {
        Some(s) => s.clone(),
        None => return Ok(ApiResponse::err("找不到对应的订阅记录", 404)),
    };

    // 排他切换的空操作短路：目标已是唯一活跃订阅，无需拉取与重建
    if exclusive && sub.is_active && all_subs.iter().filter(|s| s.is_active).count() <= 1 {
        log::info!("[subscription] 目标已是唯一活跃订阅，排他切换为空操作: {}", id);
        return Ok(ApiResponse::ok(sub));
    }

    // toggle：当前已激活 → 本次操作为移除聚合。
    // 排他模式不走 toggle-off：目标活跃时其余移出即可（见下方置位逻辑）
    let toggling_off = !exclusive && sub.is_active;

    if toggling_off {
        // 移除聚合：仅翻转状态，无需拉取
        for s in all_subs.iter_mut() {
            if s.id == id {
                s.is_active = false;
                s.last_updated = Some(chrono::Utc::now().timestamp_millis());
            }
        }

        // 仍有其他活跃订阅 → 重建聚合配置；全部移除 → 保留旧配置不动
        // （无法生成无节点配置，sing-box 会拒载空 outbounds）
        if all_subs.iter().any(|s| s.is_active) {
            if let Err(e) = save_subscriptions(&all_subs) {
                log::warn!("[subscription] 预写订阅列表失败: {}", e);
            }
            let aggregated = match collect_active_outbounds() {
                Ok(a) => a,
                Err(e) => {
                    log::error!("[subscription] 聚合活跃订阅失败: {}", e);
                    return Ok(ApiResponse::err(e, 500));
                }
            };
            if let Err(e) = build_and_apply_config(&app_handle, aggregated, sidecar_manager.inner())
                .await
            {
                return Ok(ApiResponse::err(e, 500));
            }
        }

        if let Err(e) = save_subscriptions(&all_subs) {
            log::error!("[subscription] 移除聚合后持久化失败: {}", e);
            return Ok(ApiResponse::err(
                format!("已移除聚合但持久化失败: {}", e),
                500,
            ));
        }
        let updated = all_subs.iter().find(|s| s.id == id).cloned().unwrap_or(sub);
        return Ok(ApiResponse::ok(updated));
    }

    // ---- 加入聚合 / 排他切换公共路径：取订阅内容 ----
    // 优先用本地 raw 缓存（导入/刷新时已落盘）：切换聚合是**状态操作**，
    // 不应每次都用网络拉取拖慢交互（旧实现每次切换都请求一次订阅，
    // 慢节点上用户看到刷新按钮旋转数秒）。仅缓存缺失/解析失败时才回退
    // 网络拉取；内容更新由显式「刷新」负责。本地文件源直读文件。
    let (format, outbounds, user_info, raw_text) = if is_local_file_source(&sub) {
        let content = match read_local_subscription_file(&sub) {
            Ok(c) => c,
            Err(e) => {
                log::error!("[subscription] 读取本地订阅文件失败: {}", e);
                return Ok(ApiResponse::err(e, 400));
            }
        };
        match parse_subscription_content(&content) {
            Ok((format, outbounds)) => (format, outbounds, None, content),
            Err(e) => {
                log::error!("[subscription] 解析本地订阅失败: {}", e);
                return Ok(ApiResponse::err(e, 400));
            }
        }
    } else if let Some(cached) = load_raw_subscription(&id) {
        match parse_subscription_content(&cached) {
            Ok((format, outbounds)) => {
                log::info!(
                    "[subscription] 切换订阅使用本地缓存（{} 字符），不发起网络请求",
                    cached.len()
                );
                (format, outbounds, None, cached)
            }
            Err(e) => {
                // 缓存损坏：回退网络拉取自救
                log::warn!("[subscription] 本地缓存解析失败（{}），回退网络拉取", e);
                match fetch_and_parse(&sub.url, sub.user_agent.as_deref()).await {
                    Ok(res) => res,
                    Err(e) => {
                        log::error!("[subscription] 切换订阅拉取失败: {}", e);
                        return Ok(ApiResponse::err(e, 400));
                    }
                }
            }
        }
    } else {
        log::info!("[subscription] 无本地缓存，切换订阅走网络拉取");
        match fetch_and_parse(&sub.url, sub.user_agent.as_deref()).await {
            Ok(res) => res,
            Err(e) => {
                log::error!("[subscription] 切换订阅拉取失败: {}", e);
                return Ok(ApiResponse::err(e, 400));
            }
        }
    };

    save_raw_subscription(&id, &raw_text);

    let format_str = match format {
        SubscriptionFormat::SingboxJson => "singbox",
        SubscriptionFormat::ClashYaml => "clash",
        SubscriptionFormat::Base64Uri => "v2ray",
        SubscriptionFormat::Unknown => "unknown",
    }
    .to_string();

    // 拉取结果用于本订阅自身 node_count 统计；配置使用所有活跃订阅聚合结果
    let own_outbounds = apply_filter_rules(outbounds, sub.filter_rule.as_ref());

    // 置位：加入聚合 = 仅翻转目标订阅（其他活跃订阅保留）；
    // 排他切换 = 目标置活且其余全部移出（节点池只含目标订阅）
    for s in all_subs.iter_mut() {
        if exclusive {
            s.is_active = s.id == id;
        } else if s.id == id {
            s.is_active = true;
        }
    }
    if let Err(e) = save_subscriptions(&all_subs) {
        log::warn!("[subscription] 预写订阅列表失败: {}", e);
    }

    let aggregated = match collect_active_outbounds() {
        Ok(a) => a,
        Err(e) => {
            log::error!("[subscription] 聚合活跃订阅失败: {}", e);
            return Ok(ApiResponse::err(e, 500));
        }
    };
    // 聚合节点已生成并写入 config.json（返回值仅作日志参考）；
    // 切换聚合不改变分组结构：地区组开关取活跃订阅 auto_group 并集
    if let Err(e) = build_and_apply_config(&app_handle, aggregated, sidecar_manager.inner()).await {
        log::error!("[subscription] 切换订阅应用配置失败: {}", e);
        return Ok(ApiResponse::err(e, 500));
    }

    for s in all_subs.iter_mut() {
        if s.id == id {
            s.is_active = true;
            s.last_updated = Some(chrono::Utc::now().timestamp_millis());
            // node_count = 本订阅自身过滤后的节点数（历史缺陷：曾写聚合总数，
            // "加入聚合"后卡片会显示所有活跃订阅的节点量总和）
            s.node_count = Some(own_outbounds.len() as u32);
            s.format = format_str.clone();
            if user_info.is_some() {
                s.user_info = user_info.clone();
            }
        }
    }
    if let Err(e) = save_subscriptions(&all_subs) {
        log::error!("[subscription] 切换后持久化订阅列表失败: {}", e);
        return Ok(ApiResponse::err(
            format!("订阅已切换但持久化失败: {}", e),
            500,
        ));
    }

    let updated = all_subs.iter().find(|s| s.id == id).cloned().unwrap_or(sub);
    let _ = app_handle.emit("subscriptions-updated", &id);
    Ok(ApiResponse::ok(updated))
}

/// 直接从纯文本内容或本地文件导入
#[tauri::command]
pub async fn subscription_import_content(
    app_handle: AppHandle,
    name: String,
    content: String,
    source_type: String,
    file_path: Option<String>,
    auto_group: bool,
    sidecar_manager: State<'_, Arc<SidecarManager>>,
) -> Result<ApiResponse<Subscription>, AppError> {
    log::info!(
        "[subscription] 导入自定义文本/文件: {} ({})",
        name,
        source_type
    );

    let (format, outbounds) = match parse_subscription_content(&content) {
        Ok(res) => res,
        Err(e) => {
            log::error!("[subscription] 解析文本内容失败: {}", e);
            return Ok(ApiResponse::err(e, 400));
        }
    };

    let format_str = match format {
        SubscriptionFormat::SingboxJson => "singbox",
        SubscriptionFormat::ClashYaml => "clash",
        SubscriptionFormat::Base64Uri => "v2ray",
        SubscriptionFormat::Unknown => "unknown",
    }
    .to_string();

    // 是否加入聚合由设置 import_auto_aggregate 决定（与 URL 导入同语义：
    // 默认 false = 导入后备用，不下场参与节点聚合）
    let existing = load_subscriptions();
    let auto_aggregate =
        crate::commands::settings::settings_get_internal(&app_handle).import_auto_aggregate;
    let has_other_active = existing.iter().any(|s| s.is_active);

    // 先构造订阅记录并落盘 raw 缓存
    let sub = Subscription {
        id: uuid::Uuid::new_v4().to_string(),
        name: name.clone(),
        url: file_path
            .clone()
            .unwrap_or_else(|| {
                if source_type == "local_file" {
                    "local://file".to_string()
                } else {
                    "clipboard://local".to_string()
                }
            }),
        format: format_str.clone(),
        source_type: source_type.clone(),
        local_file_path: file_path.clone(),
        user_agent: None,
        auto_update_interval_hours: None,
        auto_update_interval_minutes: None,
        last_updated: Some(chrono::Utc::now().timestamp_millis()),
        node_count: Some(outbounds.len() as u32),
        is_active: auto_aggregate,
        user_info: None,
        filter_rule: None,
        // 导入弹窗勾选落为订阅属性（配置订阅属性可改；重建取活跃订阅并集）
        auto_group,
        auto_update_on_dns_fail: false,
        auto_test_latency_on_update: false,
        auto_test_speed_on_update: false,
        auto_test_unlock_on_update: false,
    };

    // 预写订阅列表（其他订阅的活跃状态不动，多订阅聚合语义）
    let mut all_subs = existing.clone();
    all_subs.push(sub.clone());
    save_raw_subscription(&sub.id, &content);
    if let Err(e) = save_subscriptions(&all_subs) {
        log::warn!("[subscription] 预写订阅列表失败: {}", e);
    }

    // 仅当新订阅加入聚合时才需要重建配置；未加入时 config.json 保持现状
    // （导入动作本身不改变其他订阅的聚合结果，无需重建）
    if auto_aggregate {
        // 聚合所有活跃订阅（含刚导入的本地/剪贴板订阅）
        let aggregated = match collect_active_outbounds() {
            Ok(a) => a,
            Err(e) => {
                log::error!("[subscription] 聚合活跃订阅失败: {}", e);
                let mut rollback_subs = existing.clone();
                rollback_subs.retain(|item| item.id != sub.id);
                let _ = save_subscriptions(&rollback_subs);
                let _ = fs::remove_file(get_raw_subscription_path(&sub.id));
                return Ok(ApiResponse::err(e, 500));
            }
        };
        // 聚合节点已生成并写入 config.json（返回值仅作日志参考）；
        // 地区组开关取活跃订阅 auto_group 并集，本订阅的字段来自导入弹窗勾选
        if let Err(e) = build_and_apply_config(&app_handle, aggregated, sidecar_manager.inner())
            .await
        {
            log::error!("[subscription] 应用配置失败: {}", e);
            let mut rollback_subs = existing.clone();
            rollback_subs.retain(|item| item.id != sub.id);
            let _ = save_subscriptions(&rollback_subs);
            let _ = fs::remove_file(get_raw_subscription_path(&sub.id));
            return Ok(ApiResponse::err(e, 500));
        }
    } else {
        log::info!(
            "[subscription] 新订阅未加入聚合（备用态），config.json 保持现状；当前有其他活跃订阅: {}",
            has_other_active
        );
    }

    // 持久化最终订阅列表（node_count = 本订阅自身节点数，非聚合总数）。
    // 必须基于 existing 快照追加：预写已把新订阅落盘，若此处再
    // load_subscriptions() 会拿到含新订阅的列表、重复 push 出同一 id 的
    // 两条记录（前端 v-for 键重复、卡片显示两份）。
    let mut all_subs = existing;
    let mut final_sub = sub;
    final_sub.node_count = Some(outbounds.len() as u32);
    all_subs.push(final_sub.clone());
    if let Err(e) = save_subscriptions(&all_subs) {
        log::error!("[subscription] 持久化订阅列表失败: {}", e);
        return Ok(ApiResponse::err(
            format!("订阅已生效但持久化失败: {}", e),
            500,
        ));
    }

    Ok(ApiResponse::ok(final_sub))
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SubscriptionInspectData {
    pub id: String,
    pub name: String,
    pub format: String,
    pub node_count: usize,
    /// 清洗前原始文本（Base64 订阅已解码为明文 URI 列表，供直接阅读）
    pub raw_content: String,
    /// 解码前的原始缓存文本（仅当 raw_content 经 Base64 解码时提供，供对照/复制原始数据）
    pub raw_content_original: Option<String>,
    /// 清洗解析后的出站节点列表
    pub parsed_nodes: Vec<crate::core::parser::ParsedOutbound>,
    /// 该订阅生效后的 sing-box 完整运行时配置 JSON
    pub final_config_json: String,
}

/// 原始数据明文化：Base64 (v2ray) 订阅解码为可读的 URI 列表再返回，
/// 否则详情界面"清洗前原始数据"整屏都是 base64 乱码；解码失败时保持原文兜底。
/// 返回 (展示用文本, 解码前的原始缓存文本 Option)
fn decode_raw_for_display(raw: &str, fmt: SubscriptionFormat) -> (String, Option<String>) {
    match fmt {
        SubscriptionFormat::Base64Uri => {
            match crate::core::parser::v2ray::flexible_base64_decode(raw.trim()) {
                Some(decoded) if decoded.contains("://") && decoded != raw => {
                    (decoded, Some(raw.to_string()))
                }
                _ => (raw.to_string(), None),
            }
        }
        _ => (raw.to_string(), None),
    }
}

/// 检查订阅详情：包含清洗前原始数据、清洗后节点与最终配置预览（支持全平台查看）
#[tauri::command]
pub async fn subscription_inspect(
    app_handle: AppHandle,
    id: String,
) -> Result<ApiResponse<SubscriptionInspectData>, AppError> {
    if let Err(e) = validate_subscription_id(&id) {
        return Ok(ApiResponse::err(e, 400));
    }
    let all_subs = load_subscriptions();
    let sub = match all_subs.iter().find(|s| s.id == id) {
        Some(s) => s.clone(),
        None => return Ok(ApiResponse::err("找不到对应的订阅记录", 404)),
    };

    let raw_content_cached = load_raw_subscription(&id).unwrap_or_else(|| {
        if sub.source_type == "remote" {
            format!("# 暂无本地原始数据缓存\n# 订阅 URL: {}", sub.url)
        } else {
            "# 本地/剪贴板导入数据".to_string()
        }
    });

    let (fmt, outbounds) = parse_subscription_content(&raw_content_cached)
        .unwrap_or((SubscriptionFormat::Unknown, Vec::new()));

    let (raw_content, raw_content_original) = decode_raw_for_display(&raw_content_cached, fmt);

    let filtered_outbounds = apply_filter_rules(outbounds, sub.filter_rule.as_ref());
    let node_count = filtered_outbounds.len();

    let settings = crate::commands::settings::settings_get_internal(&app_handle);
    let (mixed_port, clash_api_port) = crate::speedtest::get_configured_ports(&app_handle);
    // 预览应尽量反映当前真正会生成配置的聚合节点，而不是孤立单订阅节点。
    let preview_outbounds = crate::commands::subscription::collect_active_outbounds()
        .unwrap_or_else(|_| filtered_outbounds.clone());
    let unlock_state = crate::core::config_builder::load_unlock_state_map();
    let config_dir = crate::get_config_dir();
    let geosite_path = config_dir.join("geosite-cn.srs");
    let geoip_path = config_dir.join("geoip-cn.srs");
    let config_builder = ConfigBuilder::new(preview_outbounds)
        .with_ports(mixed_port, clash_api_port)
        .with_allow_lan(settings.allow_lan)
        .with_local_rule_sets(
            geosite_path.exists().then(|| geosite_path.to_string_lossy().to_string()),
            geoip_path.exists().then(|| geoip_path.to_string_lossy().to_string()),
        )
        .with_custom_groups(settings.custom_group_rules.clone())
        .with_unlock_state(unlock_state)
        .with_dns(
            settings.dns_remote_doh.clone(),
            settings.dns_timeout_secs,
            settings.dns_optimistic_cache,
            settings.dns_smart_routing_v2,
        )
        .with_dns_mode(settings.dns_mode.clone())
        .with_bootstrap_doh(settings.dns_bootstrap_doh.clone())
        .with_bootstrap_backup_doh(settings.dns_bootstrap_backup_doh.clone());
    let final_config = config_builder.build().unwrap_or_default();
    let final_config_json = serde_json::to_string_pretty(&final_config).unwrap_or_default();

    Ok(ApiResponse::ok(SubscriptionInspectData {
        id: sub.id,
        name: sub.name,
        format: sub.format,
        node_count,
        raw_content,
        raw_content_original,
        parsed_nodes: filtered_outbounds,
        final_config_json,
    }))
}

/// 修改订阅基础属性（别名、URL、自定义 UA、自动更新周期）
#[tauri::command]
pub async fn subscription_update_meta(
    app_handle: AppHandle,
    id: String,
    name: Option<String>,
    url: Option<String>,
    user_agent: Option<String>,
    auto_update_interval_hours: Option<u32>,
    auto_update_interval_minutes: Option<u32>,
    filter_rule: Option<SubscriptionFilterRule>,
    // 「自动整理地区分组」开关：None = 未携带不改；变更后触发节点池重建
    auto_group: Option<bool>,
    auto_update_on_dns_fail: Option<bool>,
    auto_test_latency_on_update: Option<bool>,
    auto_test_speed_on_update: Option<bool>,
    auto_test_unlock_on_update: Option<bool>,
) -> ApiResponse<Subscription> {
    if let Err(e) = validate_subscription_id(&id) {
        return ApiResponse::err(e, 400);
    }
    let mut all_subs = load_subscriptions();
    let mut updated_sub = None;
    let mut auto_group_changed = false;
    let mut filter_changed = false;

    if let Some(s) = all_subs.iter_mut().find(|s| s.id == id) {
        if let Some(n) = name {
            s.name = n;
        }
        if let Some(u) = url {
            s.url = u;
        }
        // 仅在前端显式传值时更新，避免未携带字段被误置为 None（与 name/url 行为一致）
        if let Some(ua) = user_agent {
            s.user_agent = Some(ua);
        }
        if let Some((mins, compat_hours)) =
            normalize_interval_fields(auto_update_interval_minutes, auto_update_interval_hours)
        {
            s.auto_update_interval_minutes = mins;
            s.auto_update_interval_hours = compat_hours;
        }
        if let Some(new_rule) = filter_rule {
            if s.filter_rule.as_ref() != Some(&new_rule) {
                filter_changed = true;
                if let Some(raw) = load_raw_subscription(&s.id) {
                    if let Ok((_, nodes)) = parse_subscription_content(&raw) {
                        s.node_count =
                            Some(apply_filter_rules(nodes, Some(&new_rule)).len() as u32);
                    }
                }
            }
            s.filter_rule = Some(new_rule);
        }
        if let Some(ag) = auto_group {
            if s.auto_group != ag {
                s.auto_group = ag;
                auto_group_changed = true;
            }
        }
        if let Some(v) = auto_update_on_dns_fail {
            s.auto_update_on_dns_fail = v;
        }
        if let Some(v) = auto_test_latency_on_update {
            s.auto_test_latency_on_update = v;
        }
        if let Some(v) = auto_test_speed_on_update {
            s.auto_test_speed_on_update = v;
        }
        if let Some(v) = auto_test_unlock_on_update {
            s.auto_test_unlock_on_update = v;
        }
        updated_sub = Some(s.clone());
    }

    if let Some(sub) = updated_sub {
        if let Err(e) = save_subscriptions(&all_subs) {
            return ApiResponse::err(format!("保存订阅属性失败: {}", e), 500);
        }
        // 地区分组开关或活跃订阅过滤/重命名规则变化 → 从节点池后台异步重建（含 custom-* 自定义组更新）
        if auto_group_changed || (filter_changed && sub.is_active) {
            log::info!(
                "[subscription] 订阅 {} 配置属性变更（auto_group_changed={}, filter_changed={}），从节点池异步重建",
                sub.name,
                auto_group_changed,
                filter_changed
            );
            let handle = app_handle.clone();
            tauri::async_runtime::spawn(async move {
                sync_config_after_subscription_pool_change(&handle, "subscription-meta-updated")
                    .await;
            });
        }
        ApiResponse::ok(sub)
    } else {
        ApiResponse::err("找不到对应订阅", 404)
    }
}

/// 自定义分组规则变更后调用：从订阅 raw 缓存重建节点列表 → 生成配置
/// （含 selector/urltest/balance 真实自定义组）→ 内核按新配置重启。
/// 不拉取远程订阅，仅本地重建。
/// rules 由前端显式传入（当前生效的规则数组）：先同步落盘 settings 再重建，
/// 消除「前端异步写 settings 与内核重建」的竞态（旧实现曾导致组不出现）。
#[tauri::command]
pub async fn custom_groups_apply(
    app_handle: AppHandle,
    rules: Option<Vec<serde_json::Value>>,
) -> ApiResponse<u32> {
    if let Some(rules) = &rules {
        if let Err(e) = crate::commands::settings::update_settings_internal(
            &app_handle,
            serde_json::json!({ "custom_group_rules": rules }),
        ) {
            return ApiResponse::err(format!("规则落盘失败: {}", e), 500);
        }
    }
    let aggregated = match collect_active_outbounds() {
        Ok(a) => a,
        Err(e) => return ApiResponse::err(e, 500),
    };
    if aggregated.is_empty() {
        return ApiResponse::err("当前无活跃订阅节点，无法生成配置".to_string(), 400);
    }
    let sidecar_manager = crate::core::sidecar::SidecarManager::new();
    match build_and_apply_config(&app_handle, aggregated, &sidecar_manager).await {
        Ok(n) => ApiResponse::ok(n),
        Err(e) => ApiResponse::err(e, 500),
    }
}

/// 对节点列表应用过滤与重命名清洗规则
pub fn apply_filter_rules(
    mut outbounds: Vec<crate::core::parser::ParsedOutbound>,
    rule: Option<&SubscriptionFilterRule>,
) -> Vec<crate::core::parser::ParsedOutbound> {
    let rule = match rule {
        Some(r) => r,
        None => return outbounds,
    };

    // 1. 排除规则 (例如 官网|重置|流量|客服)
    if let Some(ref exc) = rule.exclude_pattern {
        if !exc.trim().is_empty() {
            if let Ok(re) = regex::Regex::new(exc.trim()) {
                outbounds.retain(|node| !re.is_match(&node.tag));
            }
        }
    }

    // 2. 包含规则 (例如 香港|日本|新加坡|美国)
    if let Some(ref inc) = rule.include_pattern {
        if !inc.trim().is_empty() {
            if let Ok(re) = regex::Regex::new(inc.trim()) {
                outbounds.retain(|node| re.is_match(&node.tag));
            }
        }
    }

    // 3. 正则重命名规则
    if let (Some(ref pat), Some(ref rep)) = (&rule.rename_pattern, &rule.rename_replace) {
        if !pat.trim().is_empty() {
            if let Ok(re) = regex::Regex::new(pat.trim()) {
                for node in outbounds.iter_mut() {
                    node.tag = re.replace_all(&node.tag, rep.as_str()).to_string();
                }
            }
        }
    }

    outbounds
}

/// 单订阅更新后置自动检测冷却时间（30 分钟，防止高频刷新反复全量测速）
const POST_UPDATE_TEST_COOLDOWN_MS: i64 = 30 * 60 * 1000;
/// 订阅更新后置自动检测冷却记录（sub_id -> until_ms）
static POST_UPDATE_TEST_COOLDOWN: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, i64>>,
> = std::sync::OnceLock::new();
/// 域名失效自动刷新冷却记录（sub_id -> until_ms），定时/手动刷新同步写入以防短时重复刷新
static DNS_FAIL_COOLDOWN: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, i64>>,
> = std::sync::OnceLock::new();

fn is_in_cooldown(
    map: &std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, i64>>>,
    sub_id: &str,
    now_ms: i64,
) -> bool {
    let lock = map.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    guard.get(sub_id).is_some_and(|&until| now_ms < until)
}

fn set_cooldown(
    map: &std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, i64>>>,
    sub_id: &str,
    until_ms: i64,
) {
    let lock = map.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    guard.insert(sub_id.to_string(), until_ms);
}

/// 检查当前是否有任意批量检测（延迟 / 解锁 / 测速）正在执行
fn is_any_batch_test_running(app_handle: &AppHandle) -> bool {
    if crate::commands::speedtest::is_latency_batch_running() {
        return true;
    }
    if app_handle
        .try_state::<Arc<crate::commands::unlock_check::UnlockCheckScheduler>>()
        .is_some_and(|s| s.is_running())
    {
        return true;
    }
    if app_handle
        .try_state::<Arc<crate::speedtest::scheduler::SpeedTestScheduler>>()
        .is_some_and(|s| s.is_running())
    {
        return true;
    }
    false
}

/// 判断子域首级标签是否为高熵随机字符串（如 `015n3sqqe`、`3ebh6bwue`），
/// 要求长度 >= 6、全为 ASCII 字母数字且同时包含字母与数字，避免误伤 `hk1`/`relay01` 等常规命名。
fn is_random_subdomain_label(label: &str) -> bool {
    label.len() >= 6
        && label.bytes().all(|b| b.is_ascii_alphanumeric())
        && label.bytes().any(|b| b.is_ascii_alphabetic())
        && label.bytes().any(|b| b.is_ascii_digit())
}

/// 拆分至少三级域名的首级标签与父域名（跳过 IP 字面量）
fn split_host_parent(host: &str) -> Option<(&str, &str)> {
    if host.parse::<std::net::IpAddr>().is_ok() {
        return None;
    }
    let (first, parent) = host.split_once('.')?;
    if first.is_empty() || !parent.contains('.') {
        return None;
    }
    Some((first, parent))
}

/// 提取有效物理代理节点的 (server, server_port) 集合（小写去重）
fn extract_node_endpoints(
    outbounds: &[crate::core::parser::ParsedOutbound],
) -> std::collections::BTreeSet<(String, Option<u16>)> {
    let mut endpoints = std::collections::BTreeSet::new();
    for node in outbounds {
        if !crate::core::parser::is_valid_proxy_node(node)
            || crate::core::parser::is_announcement_or_fake_node(
                &node.tag,
                node.server.as_deref(),
                node.server_port,
            )
        {
            continue;
        }
        let Some(raw_server) = node.server.as_deref() else {
            continue;
        };
        let host = raw_server.trim().to_ascii_lowercase();
        if !host.is_empty() {
            endpoints.insert((host, node.server_port));
        }
    }
    endpoints
}

/// 提取有效物理代理节点的 server 集合（小写去重），用于判断订阅更新后节点域名是否变化
pub fn extract_node_server_set(
    outbounds: &[crate::core::parser::ParsedOutbound],
) -> std::collections::BTreeSet<String> {
    extract_node_endpoints(outbounds)
        .into_iter()
        .map(|(host, _)| host)
        .collect()
}

/// 识别新旧节点集合中符合「泛解析随机前缀」特征的父域名：
/// 同一父域下新旧均至少有 3 个子域、首级标签完全无交集（整批轮换），
/// 且新旧首级标签中随机字符串占比均 >= 80%。
fn detect_wildcard_random_parents(
    old_hosts: &std::collections::BTreeSet<String>,
    new_hosts: &std::collections::BTreeSet<String>,
) -> std::collections::BTreeSet<String> {
    use std::collections::{BTreeMap, BTreeSet};

    let mut old_by_parent: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut new_by_parent: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();

    for h in old_hosts {
        if let Some((first, parent)) = split_host_parent(h) {
            old_by_parent.entry(parent).or_default().insert(first);
        }
    }
    for h in new_hosts {
        if let Some((first, parent)) = split_host_parent(h) {
            new_by_parent.entry(parent).or_default().insert(first);
        }
    }

    let mut wildcard_parents = BTreeSet::new();
    for (parent, new_labels) in &new_by_parent {
        let Some(old_labels) = old_by_parent.get(parent) else {
            continue;
        };
        if old_labels.len() < 3 || new_labels.len() < 3 || !old_labels.is_disjoint(new_labels) {
            continue;
        }
        let old_rand = old_labels
            .iter()
            .filter(|l| is_random_subdomain_label(l))
            .count();
        let new_rand = new_labels
            .iter()
            .filter(|l| is_random_subdomain_label(l))
            .count();
        if old_rand.saturating_mul(5) >= old_labels.len().saturating_mul(4)
            && new_rand.saturating_mul(5) >= new_labels.len().saturating_mul(4)
        {
            wildcard_parents.insert((*parent).to_string());
        }
    }
    wildcard_parents
}

#[derive(Debug, PartialEq, Eq)]
enum DomainChangeCheck {
    Unchanged,
    Changed,
    /// 泛解析父域与端口未变，需对每个泛解析父域多样本比对新旧前缀的解析 IP
    /// （parent, old_fqdns, new_fqdns）：每侧取至多 [`WILDCARD_IP_SAMPLE_COUNT`] 个
    /// 不同随机前缀样本。单样本比对会被 DNS 轮询抖动误伤（见下方异步比对处注释）。
    NeedsWildcardIpCheck(Vec<(String, Vec<String>, Vec<String>)>),
}

/// 泛解析 IP 抽样比对的每侧样本数上限
///
/// 为什么不能只取一个样本：泛解析（如 `szf-node.552213.xyz` 下 318 个随机前缀）
/// 通常共享同一组入口 IP，但单次 A 记录查询可能只返回轮询池中的部分地址；
/// 恰好转进不同分片的两个样本会「完全无交集」，把正常轮换误判成「入口已切换」，
/// 进而触发 318 节点全量延迟/解锁/吞吐三连测（2026-12-07 实录）。取 3 个样本
/// 后只要任一对新旧样本存在共享 IP 即认定同一入口，抗抖动能力显著提升。
const WILDCARD_IP_SAMPLE_COUNT: usize = 3;

/// 同步比对订阅更新前后节点端点变化（支持识别泛解析随机前缀并输出待验 IP 样本）
fn compare_node_domains_sync(
    old_outbounds: Option<&[crate::core::parser::ParsedOutbound]>,
    new_outbounds: &[crate::core::parser::ParsedOutbound],
) -> DomainChangeCheck {
    let new_endpoints = extract_node_endpoints(new_outbounds);
    if new_endpoints.is_empty() {
        return DomainChangeCheck::Unchanged;
    }
    let Some(old) = old_outbounds else {
        return DomainChangeCheck::Changed;
    };
    let old_endpoints = extract_node_endpoints(old);
    if old_endpoints == new_endpoints {
        return DomainChangeCheck::Unchanged;
    }

    let old_hosts: std::collections::BTreeSet<String> =
        old_endpoints.iter().map(|(h, _)| h.clone()).collect();
    let new_hosts: std::collections::BTreeSet<String> =
        new_endpoints.iter().map(|(h, _)| h.clone()).collect();
    let wildcard_parents = detect_wildcard_random_parents(&old_hosts, &new_hosts);
    if wildcard_parents.is_empty() {
        return DomainChangeCheck::Changed;
    }

    let normalize = |endpoints: &std::collections::BTreeSet<(String, Option<u16>)>| {
        endpoints
            .iter()
            .map(|(h, port)| {
                if let Some((_, parent)) = split_host_parent(h) {
                    if wildcard_parents.contains(parent) {
                        return (format!("*.{}", parent), *port);
                    }
                }
                (h.clone(), *port)
            })
            .collect::<std::collections::BTreeSet<_>>()
    };

    if normalize(&old_endpoints) != normalize(&new_endpoints) {
        return DomainChangeCheck::Changed;
    }

    let mut samples = Vec::with_capacity(wildcard_parents.len());
    for parent in wildcard_parents {
        // 确定性取前 K 个（BTreeSet 字典序）：同一次更新多次运行取到同一批样本，
        // 避免随机抽样导致日志不可复现
        let old_samples: Vec<String> = old_hosts
            .iter()
            .filter(|h| split_host_parent(h).is_some_and(|(_, p)| p == parent))
            .take(WILDCARD_IP_SAMPLE_COUNT)
            .cloned()
            .collect();
        let new_samples: Vec<String> = new_hosts
            .iter()
            .filter(|h| split_host_parent(h).is_some_and(|(_, p)| p == parent))
            .take(WILDCARD_IP_SAMPLE_COUNT)
            .cloned()
            .collect();
        if !old_samples.is_empty() && !new_samples.is_empty() {
            samples.push((parent, old_samples, new_samples));
        }
    }
    if samples.is_empty() {
        DomainChangeCheck::Unchanged
    } else {
        DomainChangeCheck::NeedsWildcardIpCheck(samples)
    }
}

/// 异步解析单个域名对应的全部 IP 地址集合（带超时控制）
async fn resolve_domain_ips(domain: &str) -> std::collections::BTreeSet<std::net::IpAddr> {
    let mut ips = std::collections::BTreeSet::new();
    if let Ok(Ok(addrs)) = tokio::time::timeout(
        tokio::time::Duration::from_secs(DNS_LOOKUP_TIMEOUT_SECS),
        tokio::net::lookup_host((domain, 443)),
    )
    .await
    {
        for addr in addrs {
            ips.insert(addr.ip());
        }
    }
    ips
}

/// 并发解析多个域名的 IP 集合（保持输入顺序；panic 的解析任务回退空集合）
async fn resolve_many_domain_ips(
    domains: &[String],
) -> Vec<std::collections::BTreeSet<std::net::IpAddr>> {
    let mut join_set = tokio::task::JoinSet::new();
    for d in domains {
        let d = d.clone();
        join_set.spawn(async move { resolve_domain_ips(&d).await });
    }
    let mut out = Vec::with_capacity(domains.len());
    while let Some(joined) = join_set.join_next().await {
        out.push(joined.unwrap_or_default());
    }
    out
}

/// 判断订阅更新前后有效节点的服务器域名/地址集合是否发生变化（纯字符串与泛解析同步判定）
pub fn has_node_domains_changed(
    old_outbounds: Option<&[crate::core::parser::ParsedOutbound]>,
    new_outbounds: &[crate::core::parser::ParsedOutbound],
) -> bool {
    matches!(
        compare_node_domains_sync(old_outbounds, new_outbounds),
        DomainChangeCheck::Changed
    )
}

/// 判断订阅更新前后节点域名或泛解析入口 IP 是否发生实质变化
pub async fn has_node_domains_or_ips_changed(
    old_outbounds: Option<&[crate::core::parser::ParsedOutbound]>,
    new_outbounds: &[crate::core::parser::ParsedOutbound],
) -> bool {
    match compare_node_domains_sync(old_outbounds, new_outbounds) {
        DomainChangeCheck::Unchanged => false,
        DomainChangeCheck::Changed => true,
        DomainChangeCheck::NeedsWildcardIpCheck(samples) => {
            for (parent, old_fqdns, new_fqdns) in samples {
                let (old_sets, new_sets) = tokio::join!(
                    resolve_many_domain_ips(&old_fqdns),
                    resolve_many_domain_ips(&new_fqdns),
                );
                // 任一侧全部样本都解析失败：没有可比对的证据，保守按未变更处理
                // （与旧版「空集合不判变」语义一致，宁可漏判也不错判）
                if old_sets.iter().all(std::collections::BTreeSet::is_empty)
                    || new_sets.iter().all(std::collections::BTreeSet::is_empty)
                {
                    log::warn!(
                        "[subscription] 泛解析父域 {} 样本解析全部失败（old={:?} new={:?}），跳过本轮 IP 比对",
                        parent, old_fqdns, new_fqdns
                    );
                    continue;
                }
                // 抗抖动核心：多样本中只要任一新旧样本对存在共享 IP，
                // 即认定入口未切换；全部非空样本对都无交集才判变更
                let shared = old_sets.iter().any(|o| {
                    !o.is_empty()
                        && new_sets
                            .iter()
                            .any(|n| !n.is_empty() && !o.is_disjoint(n))
                });
                if !shared {
                    let old_summary = old_sets
                        .iter()
                        .map(|s| format!("[{}", s.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")) + "]")
                        .collect::<Vec<_>>()
                        .join(" ");
                    let new_summary = new_sets
                        .iter()
                        .map(|s| format!("[{}", s.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")) + "]")
                        .collect::<Vec<_>>()
                        .join(" ");
                    log::info!(
                        "[subscription] 泛解析父域 {} 多样本入口 IP 均无交集（{}: {} -> {}: {}），判定为节点已变更",
                        parent,
                        old_fqdns.join(","),
                        old_summary,
                        new_fqdns.join(","),
                        new_summary
                    );
                    return true;
                }
            }
            false
        }
    }
}

/// 订阅更新后置自动检测代数哨兵（新批次自动替代未开始的旧阶段，避免并发争抢）
static POST_UPDATE_TEST_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 异步串行执行订阅更新后置自动检测（延迟 → 解锁 → 测速）
fn spawn_post_update_auto_tests(
    app_handle: AppHandle,
    sub: Subscription,
    target_tags: Vec<String>,
) {
    let gen = POST_UPDATE_TEST_GEN
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        .wrapping_add(1);
    let is_stale = move || {
        POST_UPDATE_TEST_GEN.load(std::sync::atomic::Ordering::SeqCst) != gen
    };

    tauri::async_runtime::spawn(async move {
        log::info!(
            "[subscription] 订阅 {} 节点域名已变化，触发更新后自动检测（节点数: {}, 延迟={}, 解锁={}, 测速={}）",
            sub.name,
            target_tags.len(),
            sub.auto_test_latency_on_update,
            sub.auto_test_unlock_on_update,
            sub.auto_test_speed_on_update
        );

        // 1. 延迟测试（轻平面）
        if sub.auto_test_latency_on_update && !is_stale() {
            if let Some(probe) = app_handle.try_state::<Arc<crate::probe::scheduler::ProbeScheduler>>() {
                let res = crate::commands::speedtest::run_latency_batch_internal(
                    app_handle.clone(),
                    probe.inner().clone(),
                    "proxy".to_string(),
                    target_tags.clone(),
                    true,
                    None,
                )
                .await;
                if let Err(e) = res {
                    log::warn!("[subscription] 更新后自动延迟测试异常: {}", e);
                }
            }
        }

        // 2. 解锁测试（轻平面）
        if sub.auto_test_unlock_on_update && !is_stale() {
            if let Some(unlock_scheduler) =
                app_handle.try_state::<Arc<crate::commands::unlock_check::UnlockCheckScheduler>>()
            {
                let handle = unlock_scheduler
                    .run_batch(
                        app_handle.clone(),
                        "proxy".to_string(),
                        target_tags.clone(),
                        Vec::new(),
                        true,
                    )
                    .await;
                let _ = handle.await;
            }
        }

        // 3. 吞吐测速（重平面，最后执行以免占用宽带干扰延迟与解锁）
        if sub.auto_test_speed_on_update && !is_stale() {
            if let Some(speedtest_scheduler) =
                app_handle.try_state::<Arc<crate::speedtest::scheduler::SpeedTestScheduler>>()
            {
                let handle = speedtest_scheduler
                    .run_batch(app_handle.clone(), "proxy".to_string(), target_tags.clone())
                    .await;
                let _ = handle.await;
            }
        }
    });
}

/// 从订阅节点列表提取待抽检的唯一域名（过滤 IP 字面量与空串，转小写去重后按步长均匀采样）
pub fn extract_unique_node_domains(
    outbounds: &[crate::core::parser::ParsedOutbound],
    limit: usize,
) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut domains = Vec::new();
    for node in outbounds {
        let Some(raw_server) = node.server.as_deref() else {
            continue;
        };
        let host = raw_server.trim().to_ascii_lowercase();
        if host.is_empty() || host.parse::<std::net::IpAddr>().is_ok() {
            continue;
        }
        if seen.insert(host.clone()) {
            domains.push(host);
        }
    }
    if limit > 0 && domains.len() > limit {
        // 均匀抽样覆盖各地区节点，避免只测前几个节点造成误判
        let total = domains.len();
        (0..limit)
            .map(|i| domains[i * total / limit].clone())
            .collect()
    } else {
        domains
    }
}

/// 判断节点域名解析失败数量是否达到自动更新订阅阈值
pub fn should_trigger_dns_fail_refresh(failed: usize, total_checked: usize) -> bool {
    if total_checked == 0 {
        return false;
    }
    if total_checked < DNS_FAIL_MIN_COUNT {
        return failed == total_checked;
    }
    failed >= DNS_FAIL_MIN_COUNT && failed.saturating_mul(100) >= total_checked.saturating_mul(DNS_FAIL_MIN_RATIO_PCT)
}

/// 异步校验单个域名是否可解析（带超时控制）
async fn resolve_domain_ok(domain: &str) -> bool {
    match tokio::time::timeout(
        tokio::time::Duration::from_secs(DNS_LOOKUP_TIMEOUT_SECS),
        tokio::net::lookup_host((domain, 443)),
    )
    .await
    {
        Ok(Ok(mut addrs)) => addrs.next().is_some(),
        _ => false,
    }
}

/// 基线域名连通性校验：排除本机断网或本机 DNS 服务异常导致的误触发
async fn is_local_dns_healthy() -> bool {
    for baseline in ["dns.alidns.com", "www.baidu.com"] {
        if resolve_domain_ok(baseline).await {
            return true;
        }
    }
    false
}

/// 巡检活跃远程订阅的节点域名解析健康度，达到阈值且本机 DNS 正常时自动刷新对应订阅
async fn check_dns_fail_and_auto_refresh(
    app_handle: &AppHandle,
    subs: &[Subscription],
    now_ms: i64,
) {
    if is_any_batch_test_running(app_handle) {
        log::debug!("[auto_updater] 批量检测任务正在运行，跳过本轮域名失效巡检");
        return;
    }
    if !subs.iter().any(|s| {
        s.is_active
            && s.auto_update_on_dns_fail
            && s.source_type == "remote"
            && !s.url.trim().is_empty()
    }) {
        return;
    }
    let Some(sidecar_mgr) = app_handle.try_state::<Arc<SidecarManager>>() else {
        return;
    };

    // 本轮巡检懒加载一次基线网络状态，避免每个订阅重复探测
    let mut local_dns_ok: Option<bool> = None;

    for sub in subs {
        if !sub.is_active
            || !sub.auto_update_on_dns_fail
            || sub.source_type != "remote"
            || sub.url.trim().is_empty()
        {
            continue;
        }
        if is_in_cooldown(&DNS_FAIL_COOLDOWN, &sub.id, now_ms) {
            continue;
        }
        let Some(raw) = load_raw_subscription(&sub.id) else {
            continue;
        };
        let Ok((_, parsed)) = parse_subscription_content(&raw) else {
            continue;
        };
        let filtered = apply_filter_rules(parsed, sub.filter_rule.as_ref());
        let domains = extract_unique_node_domains(&filtered, DNS_FAIL_SAMPLE_LIMIT);
        if domains.is_empty() {
            continue;
        }

        // 分块 4 并发解析，兼顾巡检速度与系统 DNS 负载
        let mut failed = 0usize;
        for chunk in domains.chunks(4) {
            let mut set = tokio::task::JoinSet::new();
            for domain in chunk {
                let d = domain.clone();
                set.spawn(async move { resolve_domain_ok(&d).await });
            }
            while let Some(res) = set.join_next().await {
                if !matches!(res, Ok(true)) {
                    failed += 1;
                }
            }
        }

        if !should_trigger_dns_fail_refresh(failed, domains.len()) {
            continue;
        }

        let healthy = match local_dns_ok {
            Some(v) => v,
            None => {
                let v = is_local_dns_healthy().await;
                local_dns_ok = Some(v);
                v
            }
        };
        if !healthy {
            log::warn!(
                "[auto_updater] 订阅 {} 节点域名解析失败 ({}/{})，但本机基线 DNS 不可用，跳过自动刷新",
                sub.name,
                failed,
                domains.len()
            );
            return;
        }

        log::warn!(
            "[auto_updater] 订阅 {} 节点域名解析失败达到阈值 ({}/{})，触发自动刷新订阅...",
            sub.name,
            failed,
            domains.len()
        );
        set_cooldown(&DNS_FAIL_COOLDOWN, &sub.id, now_ms + DNS_FAIL_REFRESH_COOLDOWN_MS);
        match subscription_refresh(app_handle.clone(), sub.id.clone(), sidecar_mgr.clone()).await {
            Ok(resp) if resp.success => {
                log::info!("[auto_updater] 订阅 {} 因域名解析失败自动刷新成功", sub.name);
            }
            Ok(resp) => {
                log::warn!(
                    "[auto_updater] 订阅 {} 因域名解析失败自动刷新失败: {}",
                    sub.name,
                    resp.error.as_deref().unwrap_or("未知错误")
                );
            }
            Err(e) => {
                log::warn!(
                    "[auto_updater] 订阅 {} 因域名解析失败自动刷新异常: {}",
                    sub.name,
                    e
                );
            }
        }
    }
}

/// 启动后台订阅自动静默更新调度器
/// 分流规则集（geosite-cn.srs / geoip-cn.srs）后台自动更新周期：24 小时
const RULESET_AUTO_UPDATE_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;
/// 规则集文件 mtime 巡检节拍：10 分钟（仅本地 metadata 检查，零网络开销）
const RULESET_CHECK_INTERVAL_MS: i64 = 10 * 60 * 1000;
/// 规则集下载失败后的初始退避：30 分钟（指数退避，上限 6 小时）
const RULESET_RETRY_BASE_MS: i64 = 30 * 60 * 1000;
const RULESET_RETRY_MAX_MS: i64 = 6 * 60 * 60 * 1000;

/// 判断本地规则集文件是否已过期或缺失
fn is_ruleset_stale(mtime_ms: Option<i64>, now_ms: i64) -> bool {
    match mtime_ms {
        Some(ts) => now_ms.saturating_sub(ts) >= RULESET_AUTO_UPDATE_INTERVAL_MS,
        None => true,
    }
}

fn read_file_mtime_ms(path: &std::path::Path) -> Option<i64> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() <= 100 {
        return None;
    }
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
}

/// 按需补齐自定义 `rule_set` 规则所需的本地 `.srs` 缓存文件（存放于 `config/rulesets/`）。
/// 单个规则集拉取失败不会中断整体流程，返回本次新下载成功的数量。
pub async fn ensure_custom_rule_sets_downloaded(
    rules: &[crate::commands::routing::CustomRuleItem],
) -> usize {
    let config_dir = crate::get_config_dir();
    let rulesets_dir = config_dir.join("rulesets");
    let mut seen = std::collections::HashSet::new();
    let mut downloaded = 0usize;

    for cr in rules {
        if !cr.enabled || cr.rule_type != "rule_set" {
            continue;
        }
        let payloads = crate::commands::routing::parse_custom_rule_payloads(&cr.rule_type, &cr.payload);
        for item in payloads {
            let Some(resolved) =
                crate::core::config_builder::resolve_custom_rule_set_entry(&item, &config_dir)
            else {
                continue;
            };
            if !seen.insert(resolved.file_stem.clone()) {
                continue;
            }
            if resolved.local_path.exists() {
                continue;
            }
            let _ = fs::create_dir_all(&rulesets_dir);
            if download_rule_set(&rulesets_dir, &resolved.file_stem, &resolved.url, false)
                .await
                .is_some()
            {
                downloaded += 1;
            }
        }
    }
    downloaded
}

/// 巡检并后台自动更新超过 24 小时未更新的内置规则集（geosite-cn / geoip-cn）及自定义 SRS 规则集
///
/// 原因：sing-box remote rule_set 的后台更新仅写入 cache.db，不会回写 initial_path，
/// 且内核重启或主节点故障会导致 24h 计时重置或下载失败。由应用层每 24h 原子更新
/// 磁盘上的 .srs 并重建配置，既保证规则集持续最新，也让界面展示的更新时间准确同步。
async fn check_and_auto_update_rulesets(
    app_handle: &AppHandle,
    now_ms: i64,
    retry_after: &mut i64,
    fail_count: &mut u32,
) {
    if now_ms < *retry_after {
        return;
    }
    let config_dir = crate::get_config_dir();
    let geosite_stale = is_ruleset_stale(
        read_file_mtime_ms(&config_dir.join("geosite-cn.srs")),
        now_ms,
    );
    let geoip_stale = is_ruleset_stale(
        read_file_mtime_ms(&config_dir.join("geoip-cn.srs")),
        now_ms,
    );

    let custom_rules = crate::commands::routing::load_custom_rules_internal();
    let mut stale_custom_rulesets = Vec::new();
    let mut seen_custom = std::collections::HashSet::new();
    for cr in &custom_rules {
        if !cr.enabled || cr.rule_type != "rule_set" {
            continue;
        }
        for item in crate::commands::routing::parse_custom_rule_payloads(&cr.rule_type, &cr.payload) {
            let Some(resolved) =
                crate::core::config_builder::resolve_custom_rule_set_entry(&item, &config_dir)
            else {
                continue;
            };
            if !seen_custom.insert(resolved.file_stem.clone()) {
                continue;
            }
            if is_ruleset_stale(read_file_mtime_ms(&resolved.local_path), now_ms) {
                stale_custom_rulesets.push(resolved);
            }
        }
    }

    if !geosite_stale && !geoip_stale && stale_custom_rulesets.is_empty() {
        return;
    }

    let _ = fs::create_dir_all(&config_dir);
    log::info!(
        "[auto_updater] 分流规则集已超过 24h 未更新（geosite_stale={}, geoip_stale={}, custom_stale={}），开始后台更新...",
        geosite_stale,
        geoip_stale,
        stale_custom_rulesets.len()
    );

    let geosite_ok = if geosite_stale {
        download_rule_set(&config_dir, "geosite-cn", RULE_SET_URL_GEOSITE_CN, true)
            .await
            .is_some()
    } else {
        true
    };
    let geoip_ok = if geoip_stale {
        download_rule_set(&config_dir, "geoip-cn", RULE_SET_URL_GEOIP_CN, true)
            .await
            .is_some()
    } else {
        true
    };

    let mut custom_all_ok = true;
    let mut custom_any_updated = false;
    if !stale_custom_rulesets.is_empty() {
        let rulesets_dir = config_dir.join("rulesets");
        let _ = fs::create_dir_all(&rulesets_dir);
        for rs in &stale_custom_rulesets {
            if download_rule_set(&rulesets_dir, &rs.file_stem, &rs.url, true)
                .await
                .is_some()
            {
                custom_any_updated = true;
            } else {
                custom_all_ok = false;
            }
        }
    }

    let any_updated = (geosite_stale && geosite_ok) || (geoip_stale && geoip_ok) || custom_any_updated;
    if any_updated {
        if let Err(e) = crate::commands::settings::rebuild_config_from_settings(app_handle) {
            log::warn!("[auto_updater] 规则集自动更新后重建配置失败: {}", e);
        }
    }

    if geosite_ok && geoip_ok && custom_all_ok {
        *fail_count = 0;
        *retry_after = 0;
        log::info!("[auto_updater] 分流规则集后台自动更新完成");
    } else {
        *fail_count = fail_count.saturating_add(1);
        let shift = (*fail_count - 1).min(4);
        let backoff = (RULESET_RETRY_BASE_MS.saturating_mul(1_i64 << shift)).min(RULESET_RETRY_MAX_MS);
        *retry_after = now_ms + backoff;
        log::warn!(
            "[auto_updater] 分流规则集自动更新不完整（geosite_ok={}, geoip_ok={}, custom_all_ok={}，第 {} 次），将在 {} 分钟后重试",
            geosite_ok,
            geoip_ok,
            custom_all_ok,
            *fail_count,
            backoff / 60_000
        );
    }
}

/// 同拍附带订阅到期/流量告警检查（30 分钟节流，内部去重持久化不重复轰炸）
/// 及分流规则集 24 小时后台自动更新
pub fn start_auto_update_scheduler(app_handle: AppHandle) {
    tauri::async_runtime::spawn(async move {
        // 启动后 2 分钟做首次告警与规则集陈旧度检查（避开启动高峰，给订阅/代理加载留时间）
        tokio::time::sleep(tokio::time::Duration::from_secs(120)).await;
        crate::system::subscription_alert::check_subscription_alerts();

        // 60 秒轮询节拍 + Skip 策略：既支持分钟级订阅更新周期（如 15/30 分钟），
        // 也能在电脑睡眠恢复后 ≤ 60s 内补触发已到期更新，且不补发积压脉冲
        let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(AUTO_UPDATE_POLL_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let mut retry_backoff: std::collections::HashMap<String, (u32, i64)> =
            std::collections::HashMap::new();
        let mut pending = std::collections::HashMap::<String, DeferredRotation>::new();
        let mut last_alert_check_ms = chrono::Utc::now().timestamp_millis();
        let mut last_dns_check_ms = last_alert_check_ms;
        // 设为 0 让首个 tick 立即检查一次规则集是否超过 24h 未更新
        let mut last_ruleset_check_ms: i64 = 0;
        let mut ruleset_retry_after: i64 = 0;
        let mut ruleset_fail_count: u32 = 0;

        loop {
            interval.tick().await;
            let subs = load_subscriptions();
            let now_ms = chrono::Utc::now().timestamp_millis();
            pending.retain(|id, job| {
                subs.iter().any(|sub| &sub.id == id && job.still_current(sub, now_ms))
            });

            for sub in &subs {
                let retry_after = retry_backoff.get(&sub.id).map(|&(_, ts)| ts);
                let Some(interval_ms) = should_auto_update_subscription(sub, now_ms, retry_after) else {
                    continue;
                };

                if !pending.contains_key(&sub.id) {
                    log::info!(
                        "[auto_updater] 订阅 {} 到达静默更新周期 ({} 分钟)，开始后台更新...",
                        sub.name, interval_ms / 60_000
                    );
                }
                let app_clone = app_handle.clone();
                let sub_id = sub.id.clone();
                if let Some(sidecar_mgr) = app_handle.try_state::<Arc<SidecarManager>>() {
                    match refresh_subscription_inner(
                        app_clone, sub_id.clone(), sidecar_mgr, Some(&mut pending),
                    ).await {
                        Ok(resp) if resp.success => {
                            retry_backoff.remove(&sub_id);
                        }
                        Ok(resp) => {
                            let err_msg = resp.error.unwrap_or_else(|| "未知错误".to_string());
                            let fails = retry_backoff
                                .get(&sub_id)
                                .map(|(c, _)| c.saturating_add(1))
                                .unwrap_or(1);
                            let wait_ms = next_retry_backoff_ms(fails);
                            log::warn!(
                                "[auto_updater] 订阅 {} 后台更新失败（第 {} 次），将在 {} 分钟后重试: {}",
                                sub.name,
                                fails,
                                wait_ms / 60_000,
                                err_msg
                            );
                            retry_backoff.insert(sub_id, (fails, now_ms + wait_ms));
                        }
                        Err(e) => {
                            let fails = retry_backoff
                                .get(&sub_id)
                                .map(|(c, _)| c.saturating_add(1))
                                .unwrap_or(1);
                            let wait_ms = next_retry_backoff_ms(fails);
                            log::warn!(
                                "[auto_updater] 订阅 {} 后台更新异常（第 {} 次），将在 {} 分钟后重试: {}",
                                sub.name,
                                fails,
                                wait_ms / 60_000,
                                e
                            );
                            retry_backoff.insert(sub_id, (fails, now_ms + wait_ms));
                        }
                    }
                }
            }

            if now_ms - last_dns_check_ms >= DNS_FAIL_CHECK_INTERVAL_MS {
                last_dns_check_ms = now_ms;
                check_dns_fail_and_auto_refresh(&app_handle, &subs, now_ms).await;
            }

            if now_ms - last_ruleset_check_ms >= RULESET_CHECK_INTERVAL_MS {
                last_ruleset_check_ms = now_ms;
                check_and_auto_update_rulesets(
                    &app_handle,
                    now_ms,
                    &mut ruleset_retry_after,
                    &mut ruleset_fail_count,
                )
                .await;
            }

            if now_ms - last_alert_check_ms >= SUBSCRIPTION_ALERT_INTERVAL_MS {
                last_alert_check_ms = now_ms;
                crate::system::subscription_alert::check_subscription_alerts();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_network_url_detection_covers_lan_and_loopback() {
        // 2026-10-21 实录的相关回归：内网订阅源必须被识别为私网、
        // 跳过一切代理（实测被代理以 502 No route to host 挡回）。
        // 私网：10/8、172.16/12、192.168/16、127/8、169.254/16、fc00::/7、fe80::/10
        assert!(is_private_network_url("http://10.10.55.2:8299/api/file"));
        assert!(is_private_network_url("http://192.168.1.1:8080/sub"));
        assert!(is_private_network_url("http://172.16.0.9/sub"));
        assert!(is_private_network_url("http://127.0.0.1:9090/sub"));
        assert!(is_private_network_url("http://[fd00::1]:8080/sub"));
        assert!(is_private_network_url("http://[fe80::1]/sub"));
        // 公网 IP 与域名一律走公网路径（域名不解析，保守放过）
        assert!(!is_private_network_url("https://sub.example.com/api"));
        assert!(!is_private_network_url("https://8.8.8.8/sub"));
        // 172.32.x 不在 172.16/12 内
        assert!(!is_private_network_url("http://172.32.0.1/sub"));
        // 非法 URL 不 panic
        assert!(!is_private_network_url("not a url"));
    }

    /// 本地 HTTP 订阅源：对任意请求返回固定订阅内容（sing-box JSON 数组）
    async fn spawn_local_sub_source(body: &'static str) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            loop {
                if let Ok((mut stream, _)) = listener.accept().await {
                    tokio::spawn(async move {
                        let mut buf = [0u8; 1024];
                        let _ = stream.read(&mut buf).await;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            }
        });
        port
    }

    #[tokio::test]
    async fn fetch_and_parse_private_url_bypasses_proxy() {
        // 2026-10-21 实录的端到端回归：内网订阅源（本地 HTTP 服务模拟）必须
        // 跳过一切代理直连。本测试进程继承沙箱/CI 的 http_proxy 环境变量——
        // 旧实现会把请求送进代理（实测 502 "No route to host" 挡回），
        // 新实现（is_private_network_url → no_proxy 直连）成功。
        const BODY: &str = r#"[{"type":"shadowsocks","tag":"e2e-lan-node-1","server":"10.1.1.1","server_port":8388,"method":"aes-128-gcm","password":"fixture"},{"type":"shadowsocks","tag":"e2e-lan-node-2","server":"10.1.1.2","server_port":8389,"method":"aes-128-gcm","password":"fixture"}]"#;
        let port = spawn_local_sub_source(BODY).await;
        let url = format!("http://127.0.0.1:{}/AJgmd8/api/file/singbox-1.14", port);

        let (format, outbounds, _user_info, raw) = fetch_and_parse(&url, None)
            .await
            .expect("内网订阅源直连抓取必须成功（不应被代理挡回）");
        assert_eq!(format, SubscriptionFormat::SingboxJson);
        assert_eq!(outbounds.len(), 2, "应解析出 2 个节点");
        assert_eq!(outbounds[0].tag, "e2e-lan-node-1");
        assert_eq!(raw.len(), BODY.len(), "原文应完整回传");
    }

    /// Base64 订阅的原始数据应解码为明文 URI 列表，并保留原始缓存供对照
    #[test]
    fn test_decode_raw_for_display_base64_subscription() {
        use base64::engine::general_purpose::STANDARD;
        use base64::Engine;
        let plain = "vmess://AAAA\ntrojan://BBBB";
        let b64 = STANDARD.encode(plain);
        let (display, original) = decode_raw_for_display(&b64, SubscriptionFormat::Base64Uri);
        assert_eq!(display, plain);
        assert_eq!(original.as_deref(), Some(b64.as_str()));
    }

    /// 非 Base64 格式（Clash/singbox/明文 URI）应原样返回，不产生 original
    #[test]
    fn test_decode_raw_for_display_plain_content_untouched() {
        let plain = "vmess://AAAA\ntrojan://BBBB";
        let (display, original) = decode_raw_for_display(plain, SubscriptionFormat::Base64Uri);
        assert_eq!(display, plain);
        assert!(original.is_none());

        let yaml = "proxies:\n  - name: a";
        let (display, original) = decode_raw_for_display(yaml, SubscriptionFormat::ClashYaml);
        assert_eq!(display, yaml);
        assert!(original.is_none());
    }

    /// Base64 解码失败或解码结果不像 URI 列表时应保持原文兜底
    #[test]
    fn test_decode_raw_for_display_decode_failure_fallback() {
        let garbage = "this is not base64 !!";
        let (display, original) = decode_raw_for_display(garbage, SubscriptionFormat::Base64Uri);
        assert_eq!(display, garbage);
        assert!(original.is_none());
    }

    /// 本地订阅刷新：必须拒绝相对路径，防止读错同名文件
    #[test]
    fn test_read_local_subscription_file_security() {
        let mut sub = Subscription {
            id: "test-sub".to_string(),
            name: "本地文件".to_string(),
            url: "local://file".to_string(),
            format: "clash".to_string(),
            source_type: "local_file".to_string(),
            local_file_path: Some("relative_file.yaml".to_string()),
            user_agent: None,
            auto_update_interval_hours: None,
            auto_update_interval_minutes: None,
            last_updated: None,
            node_count: None,
            is_active: false,
            user_info: None,
            filter_rule: None,
            auto_group: false,
            auto_update_on_dns_fail: false,
            auto_test_latency_on_update: false,
            auto_test_speed_on_update: false,
            auto_test_unlock_on_update: false,
        };

        // 相对路径应当直接被安全拦截
        let err = read_local_subscription_file(&sub).unwrap_err();
        assert!(err.to_string().contains("缺少绝对路径"));

        // 不存在的绝对路径应当提示不存在。
        // 注意：路径必须按平台构造——Windows 上 `/nonexistent/...` 不带盘符，
        // `Path::is_absolute()` 会判为相对路径，断言会死在「缺少绝对路径」分支
        // 而不是「不存在」分支（历史用例只在 Unix 成立，Windows 上一直红）。
        let missing_absolute = if cfg!(windows) {
            r"C:\auroweave-test\nonexistent\sub.yaml".to_string()
        } else {
            "/nonexistent/path/to/sub.yaml".to_string()
        };
        assert!(std::path::Path::new(&missing_absolute).is_absolute());
        sub.local_file_path = Some(missing_absolute);
        let err2 = read_local_subscription_file(&sub).unwrap_err();
        assert!(err2.to_string().contains("不存在"));
    }

    fn scheduled_subscription() -> Subscription {
        Subscription {
            id: "test-sub".to_string(),
            name: "测试".to_string(),
            url: "https://example.com".to_string(),
            format: "v2ray".to_string(),
            source_type: "remote".to_string(),
            local_file_path: None,
            user_agent: None,
            auto_update_interval_hours: Some(12),
            auto_update_interval_minutes: None,
            last_updated: None,
            node_count: None,
            is_active: true,
            user_info: None,
            filter_rule: None,
            auto_group: true,
            auto_update_on_dns_fail: false,
            auto_test_latency_on_update: false,
            auto_test_speed_on_update: false,
            auto_test_unlock_on_update: false,
        }
    }

    #[test]
    fn scheduled_rotation_expires_and_cannot_overwrite_manual_changes() {
        let mut sub = scheduled_subscription();
        let job = DeferredRotation {
            subscription: sub.clone(),
            fetched_at: 1000,
            raw_text: String::new(),
            user_info: None,
            activity: ProxyActivity::default(),
        };
        assert!(job.still_current(&sub, 61_000));
        assert!(!job.still_current(&sub, 999));
        assert!(!job.still_current(&sub, 1000 + 12 * 3600 * 1000));
        sub.last_updated = Some(5000);
        assert!(!job.still_current(&sub, 61_000));
        sub.last_updated = None;
        sub.is_active = false;
        assert!(!job.still_current(&sub, 61_000));
        assert!(rotation_can_wait(9 * 60_000, 120 * 60_000));
        assert!(!rotation_can_wait(10 * 60_000, 120 * 60_000));
        assert!(rotation_can_wait(0, 5 * 60_000));
        assert!(!rotation_can_wait(60_000, 5 * 60_000));
    }

    #[test]
    fn defer_only_a_pure_batch_rotation_and_never_an_endpoint_or_protocol_edit() {
        let nodes = |prefix: &str| {
            let values: Vec<_> = (0..318)
                .map(|i| {
                    let parent = match i {
                        0..=2 => "small",
                        3..=11 => "middle",
                        _ => "large",
                    };
                    serde_json::json!({
                        "tag": format!("node-{i}"),
                        "type": if i % 2 == 0 { "anytls" } else { "hysteria2" },
                        "password": "fixture",
                        "server": format!("{prefix}{i:05}.{parent}.pool.test"),
                        "server_port": 443
                    })
                })
                .collect();
            parse_subscription_content(&serde_json::to_string(&values).unwrap())
                .unwrap().1
        };
        let old = nodes("alpha");
        let mut new = nodes("bravo");
        assert!(only_wildcard_prefixes_rotated(&old, &new));
        assert!(!only_wildcard_prefixes_rotated(&old, &old));
        assert!(!only_wildcard_prefixes_rotated(&old, &new[1..]));
        new.swap(1, 2);
        assert!(!only_wildcard_prefixes_rotated(&old, &new));
        new.swap(1, 2);
        new[0].raw_json["password"] = serde_json::json!("updated");
        assert!(!only_wildcard_prefixes_rotated(&old, &new));
        new[0].raw_json["password"] = serde_json::json!("fixture");
        new[0].raw_json["tls"] = serde_json::json!({"enabled":true});
        assert!(!only_wildcard_prefixes_rotated(&old, &new));
        new[0].raw_json.as_object_mut().unwrap().remove("tls");
        new[0].server_port = Some(80);
        assert!(!only_wildcard_prefixes_rotated(&old, &new));
        new[0].server_port = Some(443);
        new[0].server = Some("bravo00000.other.test".into());
        assert!(!only_wildcard_prefixes_rotated(&old, &new));
    }

    #[test]
    fn effective_interval_prefers_minutes_and_falls_back_to_legacy_hours() {
        let mut sub = scheduled_subscription();

        // 未填 minutes 时回退兼容 hours=12 -> 720 分钟
        assert_eq!(effective_auto_update_interval_ms(&sub), Some(12 * 3600 * 1000));

        // 填入分钟级 30 分钟后优先生效
        sub.auto_update_interval_minutes = Some(30);
        assert_eq!(effective_auto_update_interval_ms(&sub), Some(30 * 60 * 1000));

        // 显式置 0 关闭优先于 legacy hours
        sub.auto_update_interval_minutes = Some(0);
        assert_eq!(effective_auto_update_interval_ms(&sub), None);

        // 规范化（分钟优先、整小时同步 compat hours、非整小时置 hours=None）
        assert_eq!(normalize_interval_fields(Some(0), None), Some((Some(0), Some(0))));
        assert_eq!(normalize_interval_fields(Some(30), None), Some((Some(30), None)));
        assert_eq!(normalize_interval_fields(Some(120), None), Some((Some(120), Some(2))));
        assert_eq!(normalize_interval_fields(None, Some(6)), Some((Some(360), Some(6))));

        // 失败退避阶梯递增至上限 2h
        assert_eq!(next_retry_backoff_ms(1), 180_000);
        assert_eq!(next_retry_backoff_ms(2), 600_000);
        assert_eq!(next_retry_backoff_ms(3), 1_800_000);
        assert_eq!(next_retry_backoff_ms(4), 3_600_000);
        assert_eq!(next_retry_backoff_ms(8), 7_200_000);

        // 非激活订阅（哪怕配置了自动更新周期）不应在后台自动更新
        sub.auto_update_interval_minutes = Some(60);
        sub.last_updated = Some(1_000_000);
        sub.is_active = false;
        assert_eq!(should_auto_update_subscription(&sub, 10_000_000, None), None);

        // 激活订阅到达（interval - 30s 容差）后允许触发，未过退避期前跳过
        sub.is_active = true;
        let due_ms = 1_000_000 + 3_600_000 - AUTO_UPDATE_DUE_TOLERANCE_MS;
        assert_eq!(should_auto_update_subscription(&sub, due_ms - 1, None), None);
        assert_eq!(
            should_auto_update_subscription(&sub, due_ms, Some(due_ms + 60_000)),
            None
        );
        assert_eq!(
            should_auto_update_subscription(&sub, due_ms, None),
            Some(3_600_000)
        );
    }

    #[test]
    fn test_extract_unique_node_domains_filters_ip_dedups_and_samples() {
        let make = |tag: &str, server: Option<&str>| crate::core::parser::ParsedOutbound {
            tag: tag.to_string(),
            r#type: "hysteria2".to_string(),
            server: server.map(str::to_string),
            server_port: Some(443),
            raw_json: serde_json::json!({}),
        };
        let nodes = vec![
            make("ip4", Some("1.1.1.1")),
            make("ip6", Some("2606:4700:4700::1111")),
            make("empty", Some("  ")),
            make("none", None),
            make("d1", Some("A.Example.com")),
            make("d1_dup", Some("a.example.com")),
            make("d2", Some("b.example.com")),
            make("d3", Some("c.example.com")),
            make("d4", Some("d.example.com")),
        ];
        let all = extract_unique_node_domains(&nodes, 10);
        assert_eq!(
            all,
            vec!["a.example.com", "b.example.com", "c.example.com", "d.example.com"]
        );
        let sampled = extract_unique_node_domains(&nodes, 2);
        assert_eq!(sampled.len(), 2);
        assert_eq!(sampled, vec!["a.example.com", "c.example.com"]);
    }

    #[test]
    fn test_should_trigger_dns_fail_refresh_thresholds() {
        assert!(!should_trigger_dns_fail_refresh(0, 0));
        // 少于 3 个唯一域名时需全部失败才触发
        assert!(!should_trigger_dns_fail_refresh(1, 2));
        assert!(should_trigger_dns_fail_refresh(2, 2));
        // 3 个及以上时需同时满足 >= 3 个且占比 >= 30%
        assert!(!should_trigger_dns_fail_refresh(2, 5));
        assert!(!should_trigger_dns_fail_refresh(3, 12)); // 25% < 30%
        assert!(should_trigger_dns_fail_refresh(4, 12)); // 33% >= 30%
        assert!(should_trigger_dns_fail_refresh(3, 10)); // 30% >= 30%
    }

    #[test]
    fn test_has_node_domains_changed_skips_unchanged_and_detects_diff() {
        let make = |tag: &str, r#type: &str, server: Option<&str>| crate::core::parser::ParsedOutbound {
            tag: tag.to_string(),
            r#type: r#type.to_string(),
            server: server.map(str::to_string),
            server_port: Some(443),
            raw_json: serde_json::json!({}),
        };

        let old_nodes = vec![
            make("香港 01", "vless", Some("HK.Example.com")),
            make("日本 01", "trojan", Some("jp.example.com")),
            make("官网: example.com", "vless", Some("ad.example.com")),
        ];
        // 仅顺序调换、大小写变化、或公告节点变化，有效节点域名未变 -> false
        let same_domain_nodes = vec![
            make("日本 01", "trojan", Some("JP.example.com")),
            make("香港 01", "vless", Some("hk.example.com")),
            make("剩余流量 100GB", "vless", Some("other-ad.example.com")),
        ];
        assert!(!has_node_domains_changed(Some(&old_nodes), &same_domain_nodes));

        // 无历史快照 -> true
        assert!(has_node_domains_changed(None, &same_domain_nodes));

        // 节点域名发生变化 -> true
        let changed_nodes = vec![
            make("香港 01", "vless", Some("hk2.example.com")),
            make("日本 01", "trojan", Some("jp.example.com")),
        ];
        assert!(has_node_domains_changed(Some(&old_nodes), &changed_nodes));

        // 新订阅不含任何有效代理节点 -> false
        let only_ads = vec![make("剩余流量 100GB", "vless", Some("ad.example.com"))];
        assert!(!has_node_domains_changed(Some(&old_nodes), &only_ads));
    }

    #[test]
    fn test_wildcard_random_prefix_detection_and_cooldown() {
        let make = |tag: &str, server: &str, port: u16| crate::core::parser::ParsedOutbound {
            tag: tag.to_string(),
            r#type: "vless".to_string(),
            server: Some(server.to_string()),
            server_port: Some(port),
            raw_json: serde_json::json!({}),
        };

        let old_wildcard = vec![
            make("HK-01", "3k7wh772e.szf-node.552213.xyz", 1104),
            make("HK-02", "bjkana21e.szf-node.552213.xyz", 1104),
            make("HK-03", "l0wc1c0pe.szf-node.552213.xyz", 1105),
        ];
        // 泛解析随机前缀全部轮换，但父域与端口未变 -> NeedsWildcardIpCheck
        let rotated_wildcard = vec![
            make("HK-01", "3ebh6bwue.szf-node.552213.xyz", 1104),
            make("HK-02", "8er2n9ome.szf-node.552213.xyz", 1104),
            make("HK-03", "9aa1bc2de.szf-node.552213.xyz", 1105),
        ];
assert!(matches!(
    compare_node_domains_sync(Some(&old_wildcard), &rotated_wildcard),
    DomainChangeCheck::NeedsWildcardIpCheck(ref s)
        if s.len() == 1
            && s[0].0 == "szf-node.552213.xyz"
            && s[0].1.len() == 3
            && s[0].2.len() == 3
            && s[0].1.iter().all(|h| old_wildcard.iter().any(|n| n.server.as_deref() == Some(h.as_str())))
            && s[0].2.iter().all(|h| rotated_wildcard.iter().any(|n| n.server.as_deref() == Some(h.as_str())))
));

        // 泛解析父域未变但端口变化 -> Changed
        let port_changed = vec![
            make("HK-01", "3ebh6bwue.szf-node.552213.xyz", 2104),
            make("HK-02", "8er2n9ome.szf-node.552213.xyz", 1104),
            make("HK-03", "9aa1bc2de.szf-node.552213.xyz", 1105),
        ];
        assert_eq!(
            compare_node_domains_sync(Some(&old_wildcard), &port_changed),
            DomainChangeCheck::Changed
        );

        // 常规命名子域（非随机高熵串）更换 -> Changed，不误归并
        let old_named = vec![
            make("HK-01", "hk1.airport.com", 443),
            make("JP-01", "jp1.airport.com", 443),
            make("SG-01", "sg1.airport.com", 443),
        ];
        let new_named = vec![
            make("HK-01", "hk2.airport.com", 443),
            make("JP-01", "jp2.airport.com", 443),
            make("SG-01", "sg2.airport.com", 443),
        ];
        assert_eq!(
            compare_node_domains_sync(Some(&old_named), &new_named),
            DomainChangeCheck::Changed
        );

        // 冷却窗口逻辑验证
        let map = std::sync::OnceLock::new();
        assert!(!is_in_cooldown(&map, "sub-a", 1_000));
        set_cooldown(&map, "sub-a", 10_000);
        assert!(is_in_cooldown(&map, "sub-a", 5_000));
        assert!(!is_in_cooldown(&map, "sub-a", 10_000));
    }
}
