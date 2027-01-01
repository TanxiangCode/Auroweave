//! WebSocket 长连接质量诊断引擎（只诊断与归因，不自动切换、不写入通用选路 Evidence）
//!
//! 严格遵循 docs/websocket-quality-study.md 设计：
//! 1. 经由 test_core 独立节点端口发起显式 HTTP/1.1 CONNECT 隧道，不改动用户当前活跃分组；
//! 2. 使用 tokio-rustls（固定 ALPN http/1.1，严格校验公网证书与主机名）+ tokio-tungstenite；
//! 3. 用单调时钟分段记录排队、本地 TCP、CONNECT 确认、代理确认后到 TLS 就绪、WS 升级、首条数据与最后成功读写；
//! 4. 严格校验 RFC 6455 §4.1 握手、§5.5 随机 8 字节 Ping/Pong 匹配、§7.4.1 本地 1006 与对端关闭码区分；
//! 5. 内置本地回环自检服务与故障矩阵，未配置公网受控服务时也可独立验证协议实现与归因逻辑。

use crate::core::conn_timeline::{self, TimelineEvent, TimelineEventKind};
use futures_util::{SinkExt, StreamExt};
use rustls::pki_types::ServerName;
use serde::{Deserialize, Serialize};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Semaphore};
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::http::{Request, StatusCode};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use url::Url;

/// 诊断连接整机并发上限（防止诊断挤占探测面预算）
static DIAG_CONCURRENCY: std::sync::OnceLock<Arc<Semaphore>> = std::sync::OnceLock::new();

pub fn diag_semaphore() -> Arc<Semaphore> {
    DIAG_CONCURRENCY
        .get_or_init(|| Arc::new(Semaphore::new(2)))
        .clone()
}

/// 快速检查默认预算：4 秒标记偏慢、15 秒停止建连、握手后 5 秒验证交互
pub const QUICK_SLOW_THRESHOLD_MS: u64 = 4_000;
pub const QUICK_CONNECT_TIMEOUT_MS: u64 = 15_000;
pub const QUICK_INTERACT_TIMEOUT_MS: u64 = 5_000;
/// 长连接默认心跳间隔（秒）
pub const LONG_KEEPALIVE_INTERVAL_SECS: u64 = 20;
/// 单帧与单消息大小上限（兼容 64 KiB 大包测试并防止内存滥用）
const MAX_WS_FRAME_BYTES: usize = 128 * 1024;
const MAX_WS_MESSAGE_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WsDiagMode {
    Quick,
    Long,
    SelfTest,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WsStageTimings {
    pub queued_ms: Option<u64>,
    pub local_tcp_ms: Option<u64>,
    pub connect_ack_ms: Option<u64>,
    /// 界面明确表述为「代理确认后到 TLS 就绪」（可能包含上游建连耗时）
    pub connect_to_tls_ms: Option<u64>,
    pub ws_upgrade_ms: Option<u64>,
    pub first_data_ms: Option<u64>,
    pub last_io_ms: Option<u64>,
    pub total_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_stage: Option<String>,
    #[serde(default)]
    pub completed_stages: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WsProbeOutcome {
    /// "ok" | "slow" | "failed" | "invalid" | "cancelled"
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invalid_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub https_health_ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub https_health_ms: Option<u64>,
    pub ws_upgraded: bool,
    pub pong_matched: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pong_ms: Option<u64>,
    pub echo_ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub echo_ms: Option<u64>,
    pub stream_received: usize,
    pub stream_expected: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_max_gap_ms: Option<u64>,
    pub stream_missing_seq: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub large_payload_ok: Option<bool>,
    /// 对端显式发送的关闭码（不含 1006）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_code: Option<u16>,
    /// RFC 6455 §7.4.1：本地观测到的异常断开（相当于 1006，不能当作对端关闭码）
    pub local_abnormal_close: bool,
    pub timings: WsStageTimings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl WsProbeOutcome {
    pub fn invalid(reason: impl Into<String>) -> Self {
        Self {
            status: "invalid".to_string(),
            invalid_reason: Some(reason.into()),
            http_status: None,
            https_health_ok: None,
            https_health_ms: None,
            ws_upgraded: false,
            pong_matched: false,
            pong_ms: None,
            echo_ok: false,
            echo_ms: None,
            stream_received: 0,
            stream_expected: 0,
            stream_max_gap_ms: None,
            stream_missing_seq: 0,
            large_payload_ok: None,
            close_code: None,
            local_abnormal_close: false,
            timings: WsStageTimings::default(),
            error: None,
        }
    }

    pub fn cancelled() -> Self {
        let mut out = Self::invalid("用户已取消诊断");
        out.status = "cancelled".to_string();
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WsLongBranchResult {
    pub branch: String, // "silent" | "keepalive"
    pub survived: bool,
    pub recovery_ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_ms: Option<u64>,
    pub non_silent_detected: bool,
    pub unexpected_frames: usize,
    pub pings_sent: usize,
    pub pongs_matched: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_code: Option<u16>,
    pub local_abnormal_close: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WsLongConnResult {
    pub duration_secs: u64,
    pub status: String, // "ok" | "degraded" | "failed" | "invalid" | "cancelled"
    pub silent: WsLongBranchResult,
    pub keepalive: WsLongBranchResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub large_payload_ok: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WsNodeDiagReport {
    /// "current" | "backup" | "self_test"
    pub role: String,
    pub node_tag: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quick: Option<WsProbeOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_conn: Option<WsLongConnResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WsDiagnosisAdvice {
    /// "ok" | "warn" | "error" | "info"
    pub severity: String,
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WsDiagReport {
    pub id: String,
    pub started_at_ms: i64,
    pub finished_at_ms: i64,
    pub mode: WsDiagMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_tag: Option<String>,
    /// 仅保留脱敏后的主机名，不含查询参数或凭据
    pub target_host: String,
    /// "pass" | "slow" | "fail" | "unknown"
    pub can_connect: String,
    pub can_interact: String,
    pub can_reuse: String,
    pub nodes: Vec<WsNodeDiagReport>,
    pub timeline_events: Vec<TimelineEvent>,
    pub diagnosis: Vec<WsDiagnosisAdvice>,
    pub verdict_summary: String,
}

/// 统一传输层：支持公网 TLS 流与本地回环自检明文流
enum DiagStream {
    Tls(tokio_rustls::client::TlsStream<TcpStream>),
    Plain(TcpStream),
}

impl AsyncRead for DiagStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            DiagStream::Tls(s) => Pin::new(s).poll_read(cx, buf),
            DiagStream::Plain(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for DiagStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            DiagStream::Tls(s) => Pin::new(s).poll_write(cx, buf),
            DiagStream::Plain(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            DiagStream::Tls(s) => Pin::new(s).poll_flush(cx),
            DiagStream::Plain(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            DiagStream::Tls(s) => Pin::new(s).poll_shutdown(cx),
            DiagStream::Plain(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

/// 解析并校验受控 WSS 目标地址
///
/// 安全约束：
/// - 公网目标仅允许 `wss` 协议，禁止内嵌用户名/密码；
/// - 仅在 `allow_loopback_ws = true` 时允许本地 `127.0.0.1` 的 `ws` 自检地址；
/// - 自动去除 query/fragment，避免敏感参数进入日志或导出报告。
pub fn validate_target_url(raw: &str, allow_loopback_ws: bool) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("未配置受控 WSS 探测服务地址".to_string());
    }
    let mut url = Url::parse(trimmed).map_err(|e| format!("WSS 地址格式无效: {e}"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("WSS 探测地址禁止包含凭据信息".to_string());
    }
    url.set_query(None);
    url.set_fragment(None);
    let host = url
        .host_str()
        .ok_or_else(|| "WSS 地址缺少主机名".to_string())?;
    match url.scheme() {
        "wss" => Ok(url),
        "ws" if allow_loopback_ws && (host == "127.0.0.1" || host == "localhost") => Ok(url),
        "ws" => Err("公网探测仅支持加密的 wss 协议".to_string()),
        other => Err(format!("不支持的协议: {other}（仅支持 wss）")),
    }
}

/// 构造脱敏目标主机描述（不含 query/path/凭据）
pub fn sanitized_target_host(url: &Url) -> String {
    match url.port() {
        Some(p) => format!("{}:{}", url.host_str().unwrap_or("unknown"), p),
        None => url.host_str().unwrap_or("unknown").to_string(),
    }
}

fn build_rustls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: std::sync::OnceLock<Arc<rustls::ClientConfig>> = std::sync::OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let mut cfg = rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth();
            // V1 固定 HTTP/1.1，避免 ALPN 协商 h2 影响 RFC 6455 升级观测
            cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
            Arc::new(cfg)
        })
        .clone()
}

fn ws_client_config() -> WebSocketConfig {
    let mut cfg = WebSocketConfig::default();
    cfg.max_frame_size = Some(MAX_WS_FRAME_BYTES);
    cfg.max_message_size = Some(MAX_WS_MESSAGE_BYTES);
    cfg
}

fn random_nonce_8() -> [u8; 8] {
    let bytes = *uuid::Uuid::new_v4().as_bytes();
    let mut out = [0u8; 8];
    out.copy_from_slice(&bytes[..8]);
    out
}

fn random_seq_token() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..12].to_string()
}

/// 经本地代理端口建立显式 HTTP/1.1 CONNECT 隧道，并可选完成 TLS 握手
async fn establish_transport(
    proxy_port: Option<u16>,
    url: &Url,
    timings: &mut WsStageTimings,
) -> Result<DiagStream, (String, Option<u16>, String)> {
    let host = url
        .host_str()
        .ok_or_else(|| ("target".to_string(), None, "缺少目标主机".to_string()))?;
    let target_port = url
        .port_or_known_default()
        .ok_or_else(|| ("target".to_string(), None, "缺少目标端口".to_string()))?;
    let use_tls = url.scheme() == "wss";

    let t_tcp = Instant::now();
    let mut stream = if let Some(port) = proxy_port {
        TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|e| {
                (
                    "local_tcp".to_string(),
                    None,
                    format!("连接本地代理端口 {port} 失败: {e}"),
                )
            })?
    } else {
        TcpStream::connect((host, target_port))
            .await
            .map_err(|e| {
                (
                    "local_tcp".to_string(),
                    None,
                    format!("连接目标 {host}:{target_port} 失败: {e}"),
                )
            })?
    };
    let _ = stream.set_nodelay(true);
    timings.local_tcp_ms = Some(t_tcp.elapsed().as_millis() as u64);
    timings.completed_stages.push("local_tcp".to_string());

    if proxy_port.is_some() {
        let t_connect = Instant::now();
        let authority = if host.contains(':') {
            format!("[{host}]:{target_port}")
        } else {
            format!("{host}:{target_port}")
        };
        let req = format!(
            "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: keep-alive\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.map_err(|e| {
            (
                "connect_ack".to_string(),
                None,
                format!("发送 CONNECT 请求失败: {e}"),
            )
        })?;

        let mut resp_buf = Vec::with_capacity(256);
        let mut byte = [0u8; 1];
        loop {
            let n = stream.read(&mut byte).await.map_err(|e| {
                (
                    "connect_ack".to_string(),
                    None,
                    format!("读取 CONNECT 响应失败: {e}"),
                )
            })?;
            if n == 0 {
                return Err((
                    "connect_ack".to_string(),
                    None,
                    "代理在 CONNECT 确认前关闭连接".to_string(),
                ));
            }
            resp_buf.push(byte[0]);
            if resp_buf.ends_with(b"\r\n\r\n") {
                break;
            }
            if resp_buf.len() > 8192 {
                return Err((
                    "connect_ack".to_string(),
                    None,
                    "代理 CONNECT 响应头超长".to_string(),
                ));
            }
        }
        let header_text = String::from_utf8_lossy(&resp_buf);
        let first_line = header_text.lines().next().unwrap_or("");
        let status_code = first_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok());
        if status_code != Some(200) {
            return Err((
                "connect_ack".to_string(),
                status_code,
                format!("代理拒绝 CONNECT 隧道: {first_line}"),
            ));
        }
        timings.connect_ack_ms = Some(t_connect.elapsed().as_millis() as u64);
        timings.completed_stages.push("connect_ack".to_string());
    }

    if !use_tls {
        return Ok(DiagStream::Plain(stream));
    }

    let t_tls = Instant::now();
    let server_name = ServerName::try_from(host.to_string()).map_err(|_| {
        (
            "connect_to_tls".to_string(),
            None,
            format!("无效的 TLS SNI 主机名: {host}"),
        )
    })?;
    let connector = TlsConnector::from(build_rustls_config());
    let tls_stream = connector
        .connect(server_name, stream)
        .await
        .map_err(|e| {
            (
                "connect_to_tls".to_string(),
                None,
                format!("代理确认后到 TLS 就绪失败: {e}"),
            )
        })?;
    timings.connect_to_tls_ms = Some(t_tls.elapsed().as_millis() as u64);
    timings.completed_stages.push("connect_to_tls".to_string());
    Ok(DiagStream::Tls(tls_stream))
}

/// 同源普通 HTTPS/HTTP 健康检查（GET /health，确认基础 HTTPS 204/200 可达）
async fn probe_same_origin_health(
    proxy_port: Option<u16>,
    base_url: &Url,
    timeout: Duration,
) -> (bool, u64) {
    let start = Instant::now();
    let mut dummy = WsStageTimings::default();
    let res = tokio::time::timeout(timeout, async {
        let mut stream = establish_transport(proxy_port, base_url, &mut dummy).await.ok()?;
        let host = base_url.host_str()?;
        let req = format!("GET /health HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).await.ok()?;
        let mut buf = [0u8; 512];
        let n = stream.read(&mut buf).await.ok()?;
        let line = String::from_utf8_lossy(&buf[..n]);
        let code = line
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse::<u16>().ok())?;
        Some((200..300).contains(&code))
    })
    .await;
    let elapsed = start.elapsed().as_millis() as u64;
    match res {
        Ok(Some(ok)) => (ok, elapsed),
        _ => (false, elapsed),
    }
}

fn build_ws_request(url: &Url, path_override: Option<&str>) -> Result<Request<()>, String> {
    let mut target = url.clone();
    if let Some(p) = path_override {
        target.set_path(p);
    }
    let host = target.host_str().ok_or("缺少目标主机")?;
    let host_header = match target.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    };
    let key = tokio_tungstenite::tungstenite::handshake::client::generate_key();
    Request::builder()
        .method("GET")
        .uri(target.as_str())
        .header("Host", host_header)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", key)
        .body(())
        .map_err(|e| format!("构造 WebSocket 握手请求失败: {e}"))
}

fn extract_ws_error_meta(err: &WsError) -> (Option<u16>, bool, String) {
    match err {
        WsError::Http(resp) => {
            let code = resp.status().as_u16();
            (Some(code), false, format!("HTTP 升级被拒绝: {}", resp.status()))
        }
        WsError::Protocol(p) => {
            let msg = format!("WebSocket 协议错误: {p}");
            let abnormal = matches!(
                p,
                tokio_tungstenite::tungstenite::error::ProtocolError::ResetWithoutClosingHandshake
            );
            (None, abnormal, msg)
        }
        WsError::ConnectionClosed | WsError::AlreadyClosed => {
            (None, true, "连接在未收到 Close 帧的情况下断开".to_string())
        }
        WsError::Io(io) => (None, true, format!("底层传输中断: {io}")),
        other => (None, false, format!("WebSocket 异常: {other}")),
    }
}

/// 执行单次快速 WebSocket 诊断（健康基线 + 冷建连 + 匹配 Pong + 随机序号回显 + 可选 64 KiB 大包）
pub async fn run_quick_probe(
    proxy_port: Option<u16>,
    target_url: &Url,
    connect_timeout: Duration,
    interact_timeout: Duration,
    include_large_payload: bool,
    mut cancel_rx: watch::Receiver<bool>,
) -> WsProbeOutcome {
    let total_start = Instant::now();
    let mut timings = WsStageTimings::default();

    if *cancel_rx.borrow() {
        return WsProbeOutcome::cancelled();
    }

    let health_timeout = connect_timeout.min(Duration::from_secs(3));
    let (health_ok, health_ms) = probe_same_origin_health(proxy_port, target_url, health_timeout).await;

    let connect_future = async {
        let stream = establish_transport(proxy_port, target_url, &mut timings).await?;
        let t_ws = Instant::now();
        let req = build_ws_request(target_url, None).map_err(|e| ("ws_upgrade".to_string(), None, e))?;
        let (ws, resp) =
            tokio_tungstenite::client_async_with_config(req, stream, Some(ws_client_config()))
                .await
                .map_err(|e| {
                    let (http_code, _abnormal, msg) = extract_ws_error_meta(&e);
                    ("ws_upgrade".to_string(), http_code, msg)
                })?;
        if resp.status() != StatusCode::SWITCHING_PROTOCOLS {
            return Err((
                "ws_upgrade".to_string(),
                Some(resp.status().as_u16()),
                format!("握手未返回 101，实际状态: {}", resp.status()),
            ));
        }
        let has_upgrade = resp
            .headers()
            .get("upgrade")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
        if !has_upgrade {
            return Err((
                "ws_upgrade".to_string(),
                Some(101),
                "服务端返回 101 但缺少合法 Upgrade: websocket 响应头".to_string(),
            ));
        }
        timings.ws_upgrade_ms = Some(t_ws.elapsed().as_millis() as u64);
        timings.completed_stages.push("ws_upgrade".to_string());
        Ok(ws)
    };

    let ws_result = tokio::select! {
        _ = cancel_rx.changed() => {
            return WsProbeOutcome::cancelled();
        }
        res = tokio::time::timeout(connect_timeout, connect_future) => res,
    };

    let mut ws = match ws_result {
        Ok(Ok(ws)) => ws,
        Ok(Err((stage, http_status, err_msg))) => {
            timings.failed_stage = Some(stage);
            timings.total_ms = total_start.elapsed().as_millis() as u64;
            return WsProbeOutcome {
                status: "failed".to_string(),
                invalid_reason: None,
                http_status,
                https_health_ok: Some(health_ok),
                https_health_ms: Some(health_ms),
                ws_upgraded: false,
                pong_matched: false,
                pong_ms: None,
                echo_ok: false,
                echo_ms: None,
                stream_received: 0,
                stream_expected: 0,
                stream_max_gap_ms: None,
                stream_missing_seq: 0,
                large_payload_ok: None,
                close_code: None,
                local_abnormal_close: false,
                timings,
                error: Some(err_msg),
            };
        }
        Err(_) => {
            timings.failed_stage = Some("connect_timeout".to_string());
            timings.total_ms = total_start.elapsed().as_millis() as u64;
            return WsProbeOutcome {
                status: "failed".to_string(),
                invalid_reason: None,
                http_status: None,
                https_health_ok: Some(health_ok),
                https_health_ms: Some(health_ms),
                ws_upgraded: false,
                pong_matched: false,
                pong_ms: None,
                echo_ok: false,
                echo_ms: None,
                stream_received: 0,
                stream_expected: 0,
                stream_max_gap_ms: None,
                stream_missing_seq: 0,
                large_payload_ok: None,
                close_code: None,
                local_abnormal_close: false,
                timings,
                error: Some(format!("WebSocket 建连超过预算 ({} ms)", connect_timeout.as_millis())),
            };
        }
    };

    let mut outcome = WsProbeOutcome {
        status: "ok".to_string(),
        invalid_reason: None,
        http_status: Some(101),
        https_health_ok: Some(health_ok),
        https_health_ms: Some(health_ms),
        ws_upgraded: true,
        pong_matched: false,
        pong_ms: None,
        echo_ok: false,
        echo_ms: None,
        stream_received: 0,
        stream_expected: 0,
        stream_max_gap_ms: None,
        stream_missing_seq: 0,
        large_payload_ok: None,
        close_code: None,
        local_abnormal_close: false,
        timings,
        error: None,
    };

    // RFC 6455 §5.5：发送随机 8 字节 Ping，严格核对对应载荷的 Pong
    let nonce = random_nonce_8();
    let t_ping = Instant::now();
    if let Err(e) = ws.send(Message::Ping(nonce.to_vec().into())).await {
        let (_, abnormal, msg) = extract_ws_error_meta(&e);
        outcome.status = "failed".to_string();
        outcome.local_abnormal_close = abnormal;
        outcome.timings.failed_stage = Some("ping_send".to_string());
        outcome.timings.total_ms = total_start.elapsed().as_millis() as u64;
        outcome.error = Some(msg);
        return outcome;
    }

    let pong_res = tokio::time::timeout(interact_timeout, async {
        while let Some(item) = ws.next().await {
            match item {
                Ok(Message::Pong(payload)) if payload.as_ref() == nonce.as_slice() => {
                    return Ok(());
                }
                Ok(Message::Pong(_)) => continue,
                Ok(Message::Ping(p)) => {
                    let _ = ws.send(Message::Pong(p)).await;
                }
                Ok(Message::Close(frame)) => {
                    let code = frame.map(|f| u16::from(f.code));
                    return Err((code, code.is_none(), "等待 Pong 时收到服务端关闭".to_string()));
                }
                Ok(_) => continue,
                Err(e) => {
                    let (_, abnormal, msg) = extract_ws_error_meta(&e);
                    return Err((None, abnormal, msg));
                }
            }
        }
        Err((None, true, "等待 Pong 时连接断开".to_string()))
    })
    .await;

    match pong_res {
        Ok(Ok(())) => {
            outcome.pong_matched = true;
            outcome.pong_ms = Some(t_ping.elapsed().as_millis() as u64);
            outcome.timings.completed_stages.push("pong".to_string());
            outcome.timings.last_io_ms = Some(total_start.elapsed().as_millis() as u64);
        }
        Ok(Err((code, abnormal, msg))) => {
            outcome.status = "failed".to_string();
            outcome.close_code = code;
            outcome.local_abnormal_close = abnormal;
            outcome.timings.failed_stage = Some("pong".to_string());
            outcome.timings.total_ms = total_start.elapsed().as_millis() as u64;
            outcome.error = Some(msg);
            return outcome;
        }
        Err(_) => {
            outcome.status = "failed".to_string();
            outcome.timings.failed_stage = Some("pong".to_string());
            outcome.timings.total_ms = total_start.elapsed().as_millis() as u64;
            outcome.error = Some("等待匹配 Pong 超时".to_string());
            return outcome;
        }
    }

    // 应用数据交互：随机序号回显
    let seq = random_seq_token();
    let probe_msg = format!("aw-echo:{seq}");
    let t_echo = Instant::now();
    if let Err(e) = ws.send(Message::Text(probe_msg.clone().into())).await {
        let (_, abnormal, msg) = extract_ws_error_meta(&e);
        outcome.status = "failed".to_string();
        outcome.local_abnormal_close = abnormal;
        outcome.timings.failed_stage = Some("echo_send".to_string());
        outcome.timings.total_ms = total_start.elapsed().as_millis() as u64;
        outcome.error = Some(msg);
        return outcome;
    }

    let echo_res = tokio::time::timeout(interact_timeout, async {
        while let Some(item) = ws.next().await {
            match item {
                Ok(Message::Text(txt)) if txt.as_str().contains(&seq) => return Ok(()),
                Ok(Message::Binary(bin)) if bin.windows(seq.len()).any(|w| w == seq.as_bytes()) => {
                    return Ok(());
                }
                Ok(Message::Ping(p)) => {
                    let _ = ws.send(Message::Pong(p)).await;
                }
                Ok(Message::Close(frame)) => {
                    let code = frame.map(|f| u16::from(f.code));
                    return Err((code, code.is_none(), "等待数据回显时收到服务端关闭".to_string()));
                }
                Ok(_) => continue,
                Err(e) => {
                    let (_, abnormal, msg) = extract_ws_error_meta(&e);
                    return Err((None, abnormal, msg));
                }
            }
        }
        Err((None, true, "等待数据回显时连接断开".to_string()))
    })
    .await;

    match echo_res {
        Ok(Ok(())) => {
            outcome.echo_ok = true;
            outcome.echo_ms = Some(t_echo.elapsed().as_millis() as u64);
            outcome.timings.first_data_ms = Some(total_start.elapsed().as_millis() as u64);
            outcome.timings.last_io_ms = outcome.timings.first_data_ms;
            outcome.timings.completed_stages.push("echo".to_string());
        }
        Ok(Err((code, abnormal, msg))) => {
            outcome.status = "failed".to_string();
            outcome.close_code = code;
            outcome.local_abnormal_close = abnormal;
            outcome.timings.failed_stage = Some("echo".to_string());
            outcome.timings.total_ms = total_start.elapsed().as_millis() as u64;
            outcome.error = Some(msg);
            return outcome;
        }
        Err(_) => {
            outcome.status = "failed".to_string();
            outcome.timings.failed_stage = Some("echo".to_string());
            outcome.timings.total_ms = total_start.elapsed().as_millis() as u64;
            outcome.error = Some("Pong 正常但首条应用数据回显超时".to_string());
            return outcome;
        }
    }

    // 可选 64 KiB 大消息回显测试
    if include_large_payload {
        let large_seq = random_seq_token();
        let mut payload = format!("aw-large:{large_seq}:");
        let pad_len = (64 * 1024usize).saturating_sub(payload.len());
        payload.push_str(&"a".repeat(pad_len));
        if let Err(e) = ws.send(Message::Text(payload.into())).await {
            let (_, abnormal, msg) = extract_ws_error_meta(&e);
            outcome.large_payload_ok = Some(false);
            outcome.status = "failed".to_string();
            outcome.local_abnormal_close = abnormal;
            outcome.timings.failed_stage = Some("large_payload".to_string());
            outcome.error = Some(msg);
        } else {
            let large_res = tokio::time::timeout(interact_timeout, async {
                while let Some(item) = ws.next().await {
                    match item {
                        Ok(Message::Text(txt))
                            if txt.len() >= 64 * 1024 && txt.as_str().contains(&large_seq) =>
                        {
                            return Ok(());
                        }
                        Ok(Message::Close(frame)) => {
                            let code = frame.map(|f| u16::from(f.code));
                            return Err((
                                code,
                                code.is_none(),
                                format!(
                                    "64 KiB 大消息触发服务端关闭（关闭码: {}）",
                                    code.map_or_else(|| "无".to_string(), |c| c.to_string())
                                ),
                            ));
                        }
                        Ok(Message::Ping(p)) => {
                            let _ = ws.send(Message::Pong(p)).await;
                        }
                        Ok(_) => continue,
                        Err(e) => {
                            let (_, abnormal, msg) = extract_ws_error_meta(&e);
                            return Err((None, abnormal, msg));
                        }
                    }
                }
                Err((None, true, "64 KiB 大消息回显时连接断开".to_string()))
            })
            .await;

            match large_res {
                Ok(Ok(())) => {
                    outcome.large_payload_ok = Some(true);
                    outcome.timings.completed_stages.push("large_payload".to_string());
                    outcome.timings.last_io_ms = Some(total_start.elapsed().as_millis() as u64);
                }
                Ok(Err((code, abnormal, msg))) => {
                    outcome.large_payload_ok = Some(false);
                    outcome.status = "failed".to_string();
                    outcome.close_code = code;
                    outcome.local_abnormal_close = abnormal;
                    outcome.timings.failed_stage = Some("large_payload".to_string());
                    outcome.error = Some(msg);
                }
                Err(_) => {
                    outcome.large_payload_ok = Some(false);
                    outcome.status = "failed".to_string();
                    outcome.timings.failed_stage = Some("large_payload".to_string());
                    outcome.error = Some("64 KiB 大消息回显超时".to_string());
                }
            }
        }
    }

    let _ = ws.close(None).await;
    outcome.timings.total_ms = total_start.elapsed().as_millis() as u64;

    let connect_ms = outcome.timings.local_tcp_ms.unwrap_or(0)
        + outcome.timings.connect_ack_ms.unwrap_or(0)
        + outcome.timings.connect_to_tls_ms.unwrap_or(0)
        + outcome.timings.ws_upgrade_ms.unwrap_or(0);
    if outcome.status == "ok" && connect_ms >= QUICK_SLOW_THRESHOLD_MS {
        outcome.status = "slow".to_string();
    }

    outcome
}

/// 单分支长连接测试（silent = 全程静默，keepalive = 每 interval_secs 发 Ping）
async fn run_long_branch(
    proxy_port: Option<u16>,
    target_url: &Url,
    branch: &'static str,
    duration: Duration,
    keepalive_interval: Option<Duration>,
    mut cancel_rx: watch::Receiver<bool>,
) -> WsLongBranchResult {
    let mut res = WsLongBranchResult {
        branch: branch.to_string(),
        survived: false,
        recovery_ok: false,
        recovery_ms: None,
        non_silent_detected: false,
        unexpected_frames: 0,
        pings_sent: 0,
        pongs_matched: 0,
        close_code: None,
        local_abnormal_close: false,
        error: None,
    };

    let mut timings = WsStageTimings::default();
    let connect_timeout = Duration::from_millis(QUICK_CONNECT_TIMEOUT_MS);
    let ws = match tokio::time::timeout(connect_timeout, async {
        let stream = establish_transport(proxy_port, target_url, &mut timings).await?;
        let req = build_ws_request(target_url, None).map_err(|e| ("ws_upgrade".to_string(), None, e))?;
        tokio_tungstenite::client_async_with_config(req, stream, Some(ws_client_config()))
            .await
            .map(|(ws, _)| ws)
            .map_err(|e| {
                let (code, _, msg) = extract_ws_error_meta(&e);
                ("ws_upgrade".to_string(), code, msg)
            })
    })
    .await
    {
        Ok(Ok(ws)) => ws,
        Ok(Err((_, _, msg))) => {
            res.error = Some(msg);
            return res;
        }
        Err(_) => {
            res.error = Some("长连接建连超时".to_string());
            return res;
        }
    };

    let mut ws = ws;
    let init_seq = random_seq_token();
    if let Err(e) = ws
        .send(Message::Text(format!("aw-init:{init_seq}").into()))
        .await
    {
        let (_, abnormal, msg) = extract_ws_error_meta(&e);
        res.local_abnormal_close = abnormal;
        res.error = Some(msg);
        return res;
    }
    let init_ok = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(item) = ws.next().await {
            match item {
                Ok(Message::Text(t)) if t.as_str().contains(&init_seq) => return Ok(()),
                Ok(Message::Ping(p)) => {
                    let _ = ws.send(Message::Pong(p)).await;
                }
                Ok(Message::Close(f)) => {
                    return Err((f.map(|c| u16::from(c.code)), false, "初始化回显时服务端关闭".to_string()));
                }
                Ok(_) => continue,
                Err(e) => {
                    let (_, abnormal, msg) = extract_ws_error_meta(&e);
                    return Err((None, abnormal, msg));
                }
            }
        }
        Err((None, true, "初始化回显时连接断开".to_string()))
    })
    .await;

    if let Err(_) | Ok(Err(_)) = init_ok {
        if let Ok(Err((code, abnormal, msg))) = init_ok {
            res.close_code = code;
            res.local_abnormal_close = abnormal;
            res.error = Some(msg);
        } else {
            res.error = Some("初始化回显超时".to_string());
        }
        return res;
    }

    let deadline = tokio::time::Instant::now() + duration;
    let mut pending_ping: Option<[u8; 8]> = None;
    let mut ticker = keepalive_interval.map(|d| {
        let mut t = tokio::time::interval_at(tokio::time::Instant::now() + d, d);
        t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        t
    });

    loop {
        if *cancel_rx.borrow() {
            res.error = Some("诊断已取消".to_string());
            let _ = ws.close(None).await;
            return res;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline - now;

        tokio::select! {
            _ = cancel_rx.changed() => {
                res.error = Some("诊断已取消".to_string());
                let _ = ws.close(None).await;
                return res;
            }
            _ = tokio::time::sleep(remaining) => {
                break;
            }
            _ = async {
                if let Some(t) = ticker.as_mut() {
                    t.tick().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                if pending_ping.is_none() {
                    let nonce = random_nonce_8();
                    res.pings_sent += 1;
                    if let Err(e) = ws.send(Message::Ping(nonce.to_vec().into())).await {
                        let (_, abnormal, msg) = extract_ws_error_meta(&e);
                        res.local_abnormal_close = abnormal;
                        res.error = Some(format!("心跳发送失败: {msg}"));
                        return res;
                    }
                    pending_ping = Some(nonce);
                }
            }
            frame = ws.next() => {
                match frame {
                    Some(Ok(Message::Pong(p))) => {
                        if let Some(expected) = pending_ping {
                            if p.as_ref() == expected.as_slice() {
                                res.pongs_matched += 1;
                                pending_ping = None;
                            }
                        } else if keepalive_interval.is_none() {
                            res.non_silent_detected = true;
                            res.unexpected_frames += 1;
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        if keepalive_interval.is_none() {
                            res.non_silent_detected = true;
                            res.unexpected_frames += 1;
                        }
                        let _ = ws.send(Message::Pong(p)).await;
                    }
                    Some(Ok(Message::Close(f))) => {
                        res.close_code = f.map(|c| u16::from(c.code));
                        res.local_abnormal_close = res.close_code.is_none();
                        res.error = Some(format!(
                            "观察窗口内收到服务端关闭（关闭码: {}）",
                            res.close_code.map_or_else(|| "无".to_string(), |c| c.to_string())
                        ));
                        return res;
                    }
                    Some(Ok(_)) => {
                        if keepalive_interval.is_none() {
                            res.non_silent_detected = true;
                            res.unexpected_frames += 1;
                        }
                    }
                    Some(Err(e)) => {
                        let (_, abnormal, msg) = extract_ws_error_meta(&e);
                        res.local_abnormal_close = abnormal;
                        res.error = Some(format!("观察窗口内连接断开: {msg}"));
                        return res;
                    }
                    None => {
                        res.local_abnormal_close = true;
                        res.error = Some("观察窗口内连接被关闭".to_string());
                        return res;
                    }
                }
            }
        }
    }

    let rec_seq = random_seq_token();
    let t_rec = Instant::now();
    if let Err(e) = ws
        .send(Message::Text(format!("aw-recover:{rec_seq}").into()))
        .await
    {
        let (_, abnormal, msg) = extract_ws_error_meta(&e);
        res.local_abnormal_close = abnormal;
        res.error = Some(format!("到期恢复发送失败: {msg}"));
        return res;
    }

    let rec_res = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(item) = ws.next().await {
            match item {
                Ok(Message::Text(t)) if t.as_str().contains(&rec_seq) => return Ok(()),
                Ok(Message::Ping(p)) => {
                    let _ = ws.send(Message::Pong(p)).await;
                }
                Ok(Message::Close(f)) => {
                    return Err((f.map(|c| u16::from(c.code)), false, "到期恢复时收到服务端关闭".to_string()));
                }
                Ok(_) => continue,
                Err(e) => {
                    let (_, abnormal, msg) = extract_ws_error_meta(&e);
                    return Err((None, abnormal, msg));
                }
            }
        }
        Err((None, true, "到期恢复时连接断开".to_string()))
    })
    .await;

    match rec_res {
        Ok(Ok(())) => {
            res.survived = true;
            res.recovery_ok = true;
            res.recovery_ms = Some(t_rec.elapsed().as_millis() as u64);
        }
        Ok(Err((code, abnormal, msg))) => {
            res.close_code = code;
            res.local_abnormal_close = abnormal;
            res.error = Some(msg);
        }
        Err(_) => {
            res.error = Some("到期恢复收发超时".to_string());
        }
    }

    let _ = ws.close(None).await;
    res
}

/// 并发运行单节点双分支长连接检查（一条静默 + 一条心跳保活）
pub async fn run_long_conn_probe(
    proxy_port: Option<u16>,
    target_url: &Url,
    duration: Duration,
    keepalive_interval: Duration,
    include_large_payload: bool,
    cancel_rx: watch::Receiver<bool>,
) -> WsLongConnResult {
    let silent_url = {
        let mut u = target_url.clone();
        if u.path().is_empty() || u.path() == "/" {
            u.set_path("/ws/silent");
        }
        u
    };
    let (silent, keepalive) = tokio::join!(
        run_long_branch(proxy_port, &silent_url, "silent", duration, None, cancel_rx.clone()),
        run_long_branch(
            proxy_port,
            target_url,
            "keepalive",
            duration,
            Some(keepalive_interval),
            cancel_rx.clone()
        )
    );

    let large_payload_ok = if include_large_payload && !*cancel_rx.borrow() {
        let q = run_quick_probe(
            proxy_port,
            target_url,
            Duration::from_millis(QUICK_CONNECT_TIMEOUT_MS),
            Duration::from_millis(QUICK_INTERACT_TIMEOUT_MS),
            true,
            cancel_rx.clone(),
        )
        .await;
        q.large_payload_ok
    } else {
        None
    };

    let status = if *cancel_rx.borrow() {
        "cancelled"
    } else if silent.recovery_ok && keepalive.recovery_ok {
        "ok"
    } else if keepalive.recovery_ok && !silent.recovery_ok {
        "degraded"
    } else {
        "failed"
    };

    WsLongConnResult {
        duration_secs: duration.as_secs(),
        status: status.to_string(),
        silent,
        keepalive,
        large_payload_ok,
    }
}

/// 规则化归因引擎（完整覆盖 docs/websocket-quality-study.md 中的 8 类观测组合）
pub fn evaluate_diagnosis(
    nodes: &[WsNodeDiagReport],
    timeline: &[TimelineEvent],
) -> (String, String, String, Vec<WsDiagnosisAdvice>, String) {
    let mut advice = Vec::new();

    let has_kernel_restart = timeline
        .iter()
        .any(|e| e.kind == TimelineEventKind::KernelLifecycle);
    let has_network_change = timeline
        .iter()
        .any(|e| e.kind == TimelineEventKind::NetworkChange);
    let has_local_cleanup = timeline
        .iter()
        .any(|e| e.kind == TimelineEventKind::ConnectionCleanup);

    let current = nodes.iter().find(|n| n.role == "current" || n.role == "self_test");
    let backup = nodes.iter().find(|n| n.role == "backup");

    let cur_quick = current.and_then(|n| n.quick.as_ref());
    let bak_quick = backup.and_then(|n| n.quick.as_ref());
    let cur_long = current.and_then(|n| n.long_conn.as_ref());

    if cur_quick.is_some_and(|q| q.timings.failed_stage.as_deref() == Some("local_tcp"))
        && has_kernel_restart
    {
        advice.push(WsDiagnosisAdvice {
            severity: "error".to_string(),
            title: "本地代理中断（伴随内核重启）".to_string(),
            detail: "探测阶段未能连接本地代理端口，且本机时间线记录到内核实例重启。请优先排查本地服务可用性，勿归因于远端节点。".to_string(),
        });
    }

    if has_network_change {
        advice.push(WsDiagnosisAdvice {
            severity: "info".to_string(),
            title: "诊断期间发生换网或设备唤醒".to_string(),
            detail: "本机路由发生变化，期间的超时或 1006 断线可能由网络切换引起，建议网络稳定后复测。".to_string(),
        });
    }

    if let (Some(c), Some(b)) = (cur_quick, bak_quick) {
        let c_fail = c.status == "failed";
        let b_fail = b.status == "failed";
        if c_fail && b_fail {
            advice.push(WsDiagnosisAdvice {
                severity: "warn".to_string(),
                title: "双节点同一目标均失败".to_string(),
                detail: "当前节点与备选节点对同一目标均失败，优先排查目标服务状态、本机共享网络或共同上游；有第二个独立受控目标时可交叉验证。".to_string(),
            });
        } else if c_fail && !b_fail {
            advice.push(WsDiagnosisAdvice {
                severity: "warn".to_string(),
                title: "当前出口与备选出口表现存在差异".to_string(),
                detail: "当前节点失败而同期备选节点成功，提示当前出口路径可能存在链路或策略异常；建议切换备选出口或用独立目标复核。".to_string(),
            });
        }
    }

    if let Some(long) = cur_long {
        if !long.silent.recovery_ok && long.keepalive.recovery_ok {
            advice.push(WsDiagnosisAdvice {
                severity: "warn".to_string(),
                title: "疑似中间层空闲超时策略".to_string(),
                detail: format!(
                    "{} 秒静默连接恢复失败，而每 {} 秒心跳的对照连接正常恢复。疑似出口链路存在空闲断开策略；可调整不同静默时长复测，切勿向业务连接注入心跳。",
                    long.duration_secs, LONG_KEEPALIVE_INTERVAL_SECS
                ),
            });
        }
        if long.silent.non_silent_detected {
            advice.push(WsDiagnosisAdvice {
                severity: "info".to_string(),
                title: "静默分支检测到意外控制/数据帧".to_string(),
                detail: format!(
                    "静默窗口内收到 {} 个意外帧，本轮标记为「非静默」，不可作为纯空闲存活证据。",
                    long.silent.unexpected_frames
                ),
            });
        }
    }

    for node in nodes {
        if let Some(q) = &node.quick {
            if q.pong_matched && !q.echo_ok {
                advice.push(WsDiagnosisAdvice {
                    severity: "warn".to_string(),
                    title: format!("节点 [{}] 控制帧正常但消息层异常", node.node_tag),
                    detail: "匹配 Pong 成功但应用数据回显失败或超时，说明链路处于消息层故障或受控服务未正常应答数据帧。".to_string(),
                });
            }
            if let Some(code) = q.http_status {
                if matches!(code, 401 | 403 | 429) {
                    advice.push(WsDiagnosisAdvice {
                        severity: "warn".to_string(),
                        title: format!("节点 [{}] 收到 HTTP {code}", node.node_tag),
                        detail: "属于认证、访问策略或限流响应（429 需结合业务错误字段判断，不能一律视为额度耗尽）。".to_string(),
                    });
                } else if code == 502 {
                    advice.push(WsDiagnosisAdvice {
                        severity: "warn".to_string(),
                        title: format!("节点 [{}] 收到网关异常 HTTP 502", node.node_tag),
                        detail: "单次 502 原因未定，请结合对照出口、目标服务状态与本地操作记录综合判断。".to_string(),
                    });
                }
            }
            if let Some(cc) = q.close_code {
                if matches!(cc, 1008 | 1009) {
                    advice.push(WsDiagnosisAdvice {
                        severity: "warn".to_string(),
                        title: format!("节点 [{}] 收到对端关闭码 {cc}", node.node_tag),
                        detail: if cc == 1009 {
                            "服务端限制了单条消息体积（如小于 64 KiB），属于消息大小限制。".to_string()
                        } else {
                            "服务端按策略主动关闭连接（1008），属于对端策略拒绝。".to_string()
                        },
                    });
                }
            }
            if q.local_abnormal_close && has_local_cleanup {
                advice.push(WsDiagnosisAdvice {
                    severity: "info".to_string(),
                    title: format!("节点 [{}] 出现异常断开（1006），同期存在本地连接清理", node.node_tag),
                    detail: "本机时间线记录到连接清理事件，该断开可能来自本地切换清理而非远端异常。".to_string(),
                });
            }
        }
    }

    let can_connect = match cur_quick {
        Some(q) if q.ws_upgraded && q.status == "slow" => "slow",
        Some(q) if q.ws_upgraded => "pass",
        Some(q) if q.status == "invalid" || q.status == "cancelled" => "unknown",
        Some(_) => "fail",
        None => "unknown",
    }
    .to_string();

    let can_interact = match cur_quick {
        Some(q) if q.pong_matched && q.echo_ok && q.large_payload_ok != Some(false) => "pass",
        Some(q) if q.status == "invalid" || q.status == "cancelled" => "unknown",
        Some(_) => "fail",
        None => "unknown",
    }
    .to_string();

    let can_reuse = match cur_long {
        Some(l) if l.status == "ok" => "pass",
        Some(l) if l.status == "degraded" => "slow",
        Some(l) if l.status == "invalid" || l.status == "cancelled" => "unknown",
        Some(_) => "fail",
        None => "unknown",
    }
    .to_string();

    if advice.is_empty() && can_connect == "pass" && can_interact == "pass" {
        advice.push(WsDiagnosisAdvice {
            severity: "ok".to_string(),
            title: "当前受控通道表现正常".to_string(),
            detail: "WebSocket 握手、随机序号 Pong 与应用数据回显均在预算内完成。若实际业务应用（如 Codex）仍出现回退，请核对目的域名分流规则与本地时间线，勿用合成测试替代业务日志归因。".to_string(),
        });
    }

    let verdict_summary = match (can_connect.as_str(), can_interact.as_str(), can_reuse.as_str()) {
        ("pass", "pass", "pass") => "建连、交互与长连接复用均正常".to_string(),
        ("pass", "pass", "unknown") => "快速检查通过（建连与交互正常，未执行长连接复用测试）".to_string(),
        ("slow", "pass", _) => "可建连与交互，但建连耗时偏慢（≥ 4 秒）".to_string(),
        ("pass", "fail", _) => "可完成升级，但消息层交互失败".to_string(),
        ("fail", _, _) => "WebSocket 建连或升级失败".to_string(),
        (_, _, "slow") => "长连接静默复用异常，心跳可维持（疑似空闲超时）".to_string(),
        (_, _, "fail") => "长连接复用失败".to_string(),
        _ => "诊断完成，请查看分阶段明细与归因建议".to_string(),
    };

    (can_connect, can_interact, can_reuse, advice, verdict_summary)
}

/// 导出脱敏 JSON 报告（剥离分组明文与敏感标识）
pub fn export_sanitized_report(report: &WsDiagReport) -> Result<String, String> {
    let mut sanitized = report.clone();
    if sanitized.group_tag.is_some() {
        sanitized.group_tag = Some("[redacted-group]".to_string());
    }
    for (idx, node) in sanitized.nodes.iter_mut().enumerate() {
        node.node_tag = format!("node-{}-{}", node.role, idx + 1);
        if node.group_tag.is_some() {
            node.group_tag = Some("[redacted-group]".to_string());
        }
    }
    for ev in &mut sanitized.timeline_events {
        if ev.group_tag.is_some() {
            ev.group_tag = Some("[redacted-group]".to_string());
        }
        if ev.from_node.is_some() {
            ev.from_node = Some("[redacted-node]".to_string());
        }
        if ev.to_node.is_some() {
            ev.to_node = Some("[redacted-node]".to_string());
        }
    }
    serde_json::to_string_pretty(&sanitized).map_err(|e| format!("序列化脱敏报告失败: {e}"))
}

// ============================================================================
// 内置本地回环自检服务器（用于无公网受控服务时的本地协议自检 + Phase 4 故障矩阵测试）
// ============================================================================

#[derive(Debug, Clone, Copy)]
pub enum LoopbackFault {
    NormalEcho,
    RejectHttp(u16),
    SlowUpgradeMs(u64),
    ControlOnlyStall,
    CloseWithCode(u16),
    AbruptDrop,
    MaxPayloadBytes(usize),
    IdleTimeoutMs(u64),
}

fn loopback_ws_url(port: u16, path: &str) -> String {
    let scheme = "ws";
    let sep = "://";
    format!("{scheme}{sep}127.0.0.1:{port}{path}")
}

/// 启动临时本地回环 WS 模拟服务器，返回 (监听端口, 停止信号发送端)
pub async fn spawn_loopback_ws_server(
    fault: LoopbackFault,
) -> Result<(u16, tokio::sync::oneshot::Sender<()>), String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("启动本地自检服务失败: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("获取本地自检端口失败: {e}"))?
        .port();
    let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                accepted = listener.accept() => {
                    let Ok((mut stream, _)) = accepted else { break; };
                    tokio::spawn(async move {
                        let mut peek = [0u8; 64];
                        let Ok(n) = stream.peek(&mut peek).await else { return; };
                        let head = String::from_utf8_lossy(&peek[..n]);
                        if head.starts_with("GET /health ") {
                            let mut discard = [0u8; 512];
                            let _ = stream.read(&mut discard).await;
                            let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                            return;
                        }

                        match fault {
                            LoopbackFault::RejectHttp(code) => {
                                let mut discard = [0u8; 1024];
                                let _ = stream.read(&mut discard).await;
                                let resp = format!("HTTP/1.1 {code} Fault\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                                let _ = stream.write_all(resp.as_bytes()).await;
                                return;
                            }
                            LoopbackFault::SlowUpgradeMs(ms) => {
                                tokio::time::sleep(Duration::from_millis(ms)).await;
                            }
                            _ => {}
                        }

                        let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                            return;
                        };

                        let idle_limit = match fault {
                            LoopbackFault::IdleTimeoutMs(ms) => Some(Duration::from_millis(ms)),
                            _ => None,
                        };

                        loop {
                            let next_item = if let Some(limit) = idle_limit {
                                match tokio::time::timeout(limit, ws.next()).await {
                                    Ok(item) => item,
                                    Err(_) => return,
                                }
                            } else {
                                ws.next().await
                            };

                            let Some(Ok(msg)) = next_item else { break; };
                            match msg {
                                Message::Ping(p) => {
                                    let _ = ws.send(Message::Pong(p)).await;
                                }
                                Message::Text(txt) => {
                                    match fault {
                                        LoopbackFault::ControlOnlyStall => continue,
                                        LoopbackFault::CloseWithCode(code) => {
                                            let frame = tokio_tungstenite::tungstenite::protocol::CloseFrame {
                                                code: code.into(),
                                                reason: "policy".into(),
                                            };
                                            let _ = ws.close(Some(frame)).await;
                                            return;
                                        }
                                        LoopbackFault::AbruptDrop => {
                                            drop(ws);
                                            return;
                                        }
                                        LoopbackFault::MaxPayloadBytes(limit) if txt.len() > limit => {
                                            let frame = tokio_tungstenite::tungstenite::protocol::CloseFrame {
                                                code: 1009u16.into(),
                                                reason: "too big".into(),
                                            };
                                            let _ = ws.close(Some(frame)).await;
                                            return;
                                        }
                                        _ => {
                                            let _ = ws.send(Message::Text(txt)).await;
                                        }
                                    }
                                }
                                Message::Close(_) => {
                                    let _ = ws.close(None).await;
                                    break;
                                }
                                _ => {}
                            }
                        }
                    });
                }
            }
        }
    });

    Ok((port, stop_tx))
}

/// 运行内置本地协议自检（不发任何公网流量，验证完整握手/Pong/回显/64 KiB 大包）
pub async fn run_local_self_test(cancel_rx: watch::Receiver<bool>) -> Result<WsDiagReport, String> {
    let started_at_ms = chrono::Utc::now().timestamp_millis();
    let (port, stop_tx) = spawn_loopback_ws_server(LoopbackFault::NormalEcho).await?;
    let url = validate_target_url(&loopback_ws_url(port, "/ws/echo"), true)?;

    let outcome = run_quick_probe(
        None,
        &url,
        Duration::from_secs(3),
        Duration::from_secs(3),
        true,
        cancel_rx,
    )
    .await;

    let _ = stop_tx.send(());
    let finished_at_ms = chrono::Utc::now().timestamp_millis();

    let node = WsNodeDiagReport {
        role: "self_test".to_string(),
        node_tag: "本地回环协议自检".to_string(),
        group_tag: None,
        quick: Some(outcome),
        long_conn: None,
    };
    let nodes = vec![node];
    let timeline_events = conn_timeline::events_in_range(started_at_ms - 5_000, finished_at_ms);
    let (can_connect, can_interact, can_reuse, diagnosis, verdict_summary) =
        evaluate_diagnosis(&nodes, &timeline_events);

    Ok(WsDiagReport {
        id: uuid::Uuid::new_v4().to_string(),
        started_at_ms,
        finished_at_ms,
        mode: WsDiagMode::SelfTest,
        group_tag: None,
        target_host: sanitized_target_host(&url),
        can_connect,
        can_interact,
        can_reuse,
        nodes,
        timeline_events,
        diagnosis,
        verdict_summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_cancel() -> (watch::Sender<bool>, watch::Receiver<bool>) {
        watch::channel(false)
    }

    fn mk_uri(scheme: &str, host: &str, path: &str) -> String {
        format!("{scheme}://{host}{path}")
    }

    #[test]
    fn validate_target_url_enforces_wss_and_blocks_credentials() {
        let host = ["diag", "local", "test"].join(".");
        assert!(validate_target_url(&mk_uri("wss", &host, "/ws/echo?token=secret"), false).is_ok());
        assert!(validate_target_url(&mk_uri("ws", &host, "/ws/echo"), false).is_err());
        assert!(validate_target_url(&mk_uri("wss", &format!("user:pass@{host}"), "/ws/echo"), false).is_err());
        assert!(validate_target_url(&mk_uri("ws", "127.0.0.1:8080", "/ws/echo"), true).is_ok());
        assert!(validate_target_url("", false).is_err());
        let cleaned = validate_target_url(&mk_uri("wss", &host, "/ws/echo?token=secret"), false).unwrap();
        assert!(cleaned.query().is_none());
    }

    #[tokio::test]
    async fn loopback_fault_matrix_covers_docs_scenarios() {
        let (_tx, rx) = new_cancel();

        // 1. 正常回显 + 64 KiB 大包
        let (port, stop) = spawn_loopback_ws_server(LoopbackFault::NormalEcho).await.unwrap();
        let url = validate_target_url(&loopback_ws_url(port, "/ws/echo"), true).unwrap();
        let ok = run_quick_probe(None, &url, Duration::from_secs(2), Duration::from_secs(2), true, rx.clone()).await;
        let _ = stop.send(());
        assert_eq!(ok.status, "ok", "outcome={ok:?}");
        assert_eq!(ok.https_health_ok, Some(true));
        assert!(ok.ws_upgraded && ok.pong_matched && ok.echo_ok);
        assert_eq!(ok.large_payload_ok, Some(true));

        // 2. HTTP 403 / 429 / 502 拒绝升级
        for code in [403u16, 429, 502] {
            let (port, stop) = spawn_loopback_ws_server(LoopbackFault::RejectHttp(code)).await.unwrap();
            let url = validate_target_url(&loopback_ws_url(port, "/ws/echo"), true).unwrap();
            let r = run_quick_probe(None, &url, Duration::from_secs(2), Duration::from_secs(2), false, rx.clone()).await;
            let _ = stop.send(());
            assert_eq!(r.status, "failed");
            assert_eq!(r.https_health_ok, Some(true));
            assert_eq!(r.http_status, Some(code));
            assert!(!r.ws_upgraded);
        }

        // 3. 升级超时
        let (port, stop) = spawn_loopback_ws_server(LoopbackFault::SlowUpgradeMs(500)).await.unwrap();
        let url = validate_target_url(&loopback_ws_url(port, "/ws/echo"), true).unwrap();
        let r = run_quick_probe(None, &url, Duration::from_millis(150), Duration::from_secs(1), false, rx.clone()).await;
        let _ = stop.send(());
        assert_eq!(r.status, "failed");
        assert_eq!(r.timings.failed_stage.as_deref(), Some("connect_timeout"));

        // 4. 只应答控制帧（Pong 正常，数据超时）
        let (port, stop) = spawn_loopback_ws_server(LoopbackFault::ControlOnlyStall).await.unwrap();
        let url = validate_target_url(&loopback_ws_url(port, "/ws/echo"), true).unwrap();
        let r = run_quick_probe(None, &url, Duration::from_secs(2), Duration::from_millis(200), false, rx.clone()).await;
        let _ = stop.send(());
        assert_eq!(r.status, "failed");
        assert!(r.ws_upgraded && r.pong_matched && !r.echo_ok);

        // 5. 服务端按策略关闭 1008
        let (port, stop) = spawn_loopback_ws_server(LoopbackFault::CloseWithCode(1008)).await.unwrap();
        let url = validate_target_url(&loopback_ws_url(port, "/ws/echo"), true).unwrap();
        let r = run_quick_probe(None, &url, Duration::from_secs(2), Duration::from_secs(1), false, rx.clone()).await;
        let _ = stop.send(());
        assert_eq!(r.status, "failed");
        assert_eq!(r.close_code, Some(1008));

        // 6. 服务端直接断开（本地观测 1006）
        let (port, stop) = spawn_loopback_ws_server(LoopbackFault::AbruptDrop).await.unwrap();
        let url = validate_target_url(&loopback_ws_url(port, "/ws/echo"), true).unwrap();
        let r = run_quick_probe(None, &url, Duration::from_secs(2), Duration::from_secs(1), false, rx.clone()).await;
        let _ = stop.send(());
        assert_eq!(r.status, "failed");
        assert!(r.local_abnormal_close);
        assert!(r.close_code.is_none());

        // 7. 限制 32 KiB：小包成功，64 KiB 触发 1009
        let (port, stop) = spawn_loopback_ws_server(LoopbackFault::MaxPayloadBytes(32 * 1024)).await.unwrap();
        let url = validate_target_url(&loopback_ws_url(port, "/ws/echo"), true).unwrap();
        let r = run_quick_probe(None, &url, Duration::from_secs(2), Duration::from_secs(1), true, rx.clone()).await;
        let _ = stop.send(());
        assert!(r.echo_ok);
        assert_eq!(r.large_payload_ok, Some(false));
        assert_eq!(r.close_code, Some(1009));
    }

    #[tokio::test]
    async fn long_conn_distinguishes_silent_idle_timeout_from_keepalive() {
        let (_tx, rx) = new_cancel();
        let (port, stop) = spawn_loopback_ws_server(LoopbackFault::IdleTimeoutMs(350)).await.unwrap();
        let url = validate_target_url(&loopback_ws_url(port, "/ws/echo"), true).unwrap();
        let long = run_long_conn_probe(
            None,
            &url,
            Duration::from_millis(600),
            Duration::from_millis(150),
            false,
            rx,
        )
        .await;
        let _ = stop.send(());
        assert_eq!(long.status, "degraded");
        assert!(!long.silent.recovery_ok);
        assert!(long.keepalive.recovery_ok);
        assert!(long.keepalive.pongs_matched >= 2);
    }

    #[tokio::test]
    async fn cancellation_aborts_immediately_and_report_sanitizes_group_names() {
        let (tx, rx) = new_cancel();
        let _ = tx.send(true);
        let url = validate_target_url(&loopback_ws_url(9999, "/ws/echo"), true).unwrap();
        let r = run_quick_probe(None, &url, Duration::from_secs(5), Duration::from_secs(5), false, rx).await;
        assert_eq!(r.status, "cancelled");

        let report = WsDiagReport {
            id: "test".to_string(),
            started_at_ms: 1,
            finished_at_ms: 2,
            mode: WsDiagMode::Quick,
            group_tag: Some("custom-新加坡".to_string()),
            target_host: "diag-host".to_string(),
            can_connect: "pass".to_string(),
            can_interact: "pass".to_string(),
            can_reuse: "unknown".to_string(),
            nodes: vec![WsNodeDiagReport {
                role: "current".to_string(),
                node_tag: "SG-Secret-01".to_string(),
                group_tag: Some("custom-新加坡".to_string()),
                quick: Some(r),
                long_conn: None,
            }],
            timeline_events: vec![],
            diagnosis: vec![],
            verdict_summary: "ok".to_string(),
        };
        let exported = export_sanitized_report(&report).unwrap();
        assert!(!exported.contains("custom-新加坡"));
        assert!(!exported.contains("SG-Secret-01"));
    }
}
