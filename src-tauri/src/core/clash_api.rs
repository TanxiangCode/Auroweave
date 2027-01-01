/// Sing-box ClashAPI HTTP 客户端
/// 作者: TanXiang
use crate::error::{ApiResponse, AppError};
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use reqwest::Client;
use serde_json::Value;
use std::time::Duration;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::OnceLock;

pub static CLASH_API_PORT: AtomicU16 = AtomicU16::new(9090);

pub fn set_clash_api_port(port: u16) {
    CLASH_API_PORT.store(port, Ordering::Relaxed);
}

pub fn get_clash_api_port() -> u16 {
    CLASH_API_PORT.load(Ordering::Relaxed)
}

/// ClashAPI 访问令牌：首次生成随机值并原子落盘，之后所有请求统一携带 Bearer 头。
/// 修复原 secret 为空导致本机任意进程/浏览器跨站请求可完全控制内核的问题。
static CLASH_API_SECRET: OnceLock<String> = OnceLock::new();

pub fn get_clash_api_secret() -> &'static str {
    CLASH_API_SECRET.get_or_init(|| {
        let path = crate::get_data_root().join("clash_api_secret");
        if let Ok(s) = std::fs::read_to_string(&path) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        let token = uuid::Uuid::new_v4().simple().to_string();
        if let Err(e) = crate::fs_utils::atomic_write(&path, token.as_bytes()) {
            log::warn!("[clash_api] 持久化 ClashAPI secret 失败（本次会话使用内存值）: {}", e);
        }
        token
    })
}

/// 供前端 WebSocket 拼接 ?token= 参数使用（浏览器 WS 无法设置 Header）
#[tauri::command]
pub fn core_get_clash_secret() -> ApiResponse<String> {
    ApiResponse::ok(get_clash_api_secret().to_string())
}

use std::sync::{
    atomic::{AtomicU64 as Revision, Ordering as Order},
    Arc as Shared,
};
#[derive(Default)]
struct Control {
    intent: Revision,
    groups: std::sync::Mutex<std::collections::HashMap<String, Shared<tokio::sync::Mutex<()>>>>,
}
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Ticket(u64, u64);
static INSTANCE: Revision = Revision::new(0);
pub(crate) fn invalidate_instance() {
    INSTANCE.fetch_add(1, Order::AcqRel);
    if let Some(cache) = PROXIES_SNAPSHOT.get() {
        cache.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cleanup {
    Preserve,
    Idle,
    Failed,
}

#[derive(Clone)]
pub struct ClashApiClient {
    client: Client,
    /// 显式指定的 base URL（测试注入受控内核实例时使用）。
    /// None = 每次请求按当前设置端口动态构造——selector/guard 长期持有
    /// 客户端，若烘焙 base_url，用户改 clash_api_port 后请求会永久指向
    /// 旧端口（自动切换/健康守卫静默停摆直到应用重启）。
    base_override: Option<String>,
    rotation: Option<Ticket>,
}

/// /proxies 全量快照（按 base_url 隔离的 1s TTL 缓存；select_node 写后清除对应实例快照保证读到最新 now）
///
/// 按 base_url 分桶：生产环境所有客户端共享同一 `127.0.0.1:<port>` 条目，
/// 测试环境各自绑定随机端口的 mock server，并行测试时绝不互相串台。
static PROXIES_SNAPSHOT: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, Value)>>,
> = std::sync::OnceLock::new();

/// 延迟测试失败的分类（健康守卫据此区分「内核不可达」与「节点失败」）
///
/// 二者后果截然不同：节点失败要记表、累计阈值、触发故障转移；而 ClashAPI
/// 本身不可达（内核重启窗口/端口变更/本机网络栈故障）时写表会把「内核
/// 不在」误标成「节点死了」，内核恢复前的窗口内触发伪 emergency 切换。
#[derive(Debug, Clone)]
pub enum DelayTestError {
    /// 请求本身失败（连接拒绝/超时）——ClashAPI 不可达，本轮应跳过
    Transport(String),
    /// 内核已应答但节点测量失败——真实的节点失败，携带 HTTP 状态码
    NodeFailure { status: Option<u16>, message: String },
}

/// 生效出口链路：从顶层 selector 组递归解析到叶子出站
///
/// `groups` 含顶层组，如 `proxy → SG-auto` 时为 `["proxy", "SG-auto"]`；
/// `leaf` 是最终承载流量的节点 tag（`direct` / `block` 亦原样返回，由
/// 调用方判定是否可测量）。
#[derive(Debug, Clone)]
pub struct EffectivePath {
    pub groups: Vec<String>,
    pub leaf: String,
}

impl EffectivePath {
    /// 叶子节点的直接宿主组（链路中最后一个组）；裸节点直挂顶层组时为顶层组
    pub fn host_group(&self) -> Option<&str> {
        self.groups.last().map(|s| s.as_str())
    }

    /// 出口是否为代理节点（排除 direct / block / 空）
    pub fn is_proxy_leaf(&self) -> bool {
        !self.leaf.is_empty() && self.leaf != "direct" && self.leaf != "block"
    }
}

/// 从 `/proxies` 快照解析生效链路（纯函数，便于单测）
///
/// 字段语义以 sing-box ClashAPI 响应为准（与 proxy_get_groups 等既有消费方
/// 一致，勿与配置文件的拼法混淆）：
/// - `type`：**首字母大写**——`Selector` / `URLTest` / `Direct` / `AnyTLS` …
/// - `now`：selector 组的当前选择；
/// - `all`：组成员数组（配置文件里叫 `outbounds`，API 响应里叫 `all`）。
///
/// `Fallback` / `LoadBalance` 无稳定单一 `now`，解析到它们即停止——
/// 调用方按「无法测量」处理。
pub fn resolve_path_from_snapshot(
    proxies: &serde_json::Value,
    root_tag: &str,
    max_depth: usize,
) -> Option<EffectivePath> {
    let depth_limit = max_depth.max(1);
    let mut groups: Vec<String> = Vec::new();
    let mut current = root_tag.to_string();
    for _ in 0..depth_limit {
        let node = proxies.get(&current)?;
        let node_type = node.get("type").and_then(|t| t.as_str()).unwrap_or("");
        let now = match node_type {
            "Selector" | "URLTest" => node
                .get("now")
                .and_then(|n| n.as_str())
                .filter(|s| !s.is_empty())?,
            // Fallback/LoadBalance 无稳定单一出口：无法测量，交调用方跳过
            "Fallback" | "LoadBalance" => return None,
            // Direct/Block/Reject/DNS/节点出站：叶子，停止递归
            _ => break,
        };
        groups.push(current);
        current = now.to_string();
    }
    Some(EffectivePath { groups, leaf: current })
}

/// 构造直连本地 Clash API 的 HTTP Client（统一配置 .no_proxy() 与 Bearer 鉴权，避免代理截获）
pub fn build_loopback_client(timeout: Duration) -> Client {
    let mut headers = HeaderMap::new();
    let secret = get_clash_api_secret().to_string();
    if let Ok(v) = HeaderValue::from_str(&format!("Bearer {}", secret)) {
        headers.insert(AUTHORIZATION, v);
    }
    Client::builder()
        .no_proxy()
        .default_headers(headers)
        .timeout(timeout)
        .build()
        .unwrap_or_default()
}

impl ClashApiClient {
    pub fn new(base_url: Option<String>) -> Self {
        // 所有请求默认携带 Authorization: Bearer <secret> 并直连本地
        let mut headers = HeaderMap::new();
        let secret = get_clash_api_secret().to_string();
        if let Ok(v) = HeaderValue::from_str(&format!("Bearer {}", secret)) {
            headers.insert(AUTHORIZATION, v);
        }
        let client = Client::builder()
            .no_proxy()
            .default_headers(headers)
            .timeout(Duration::from_secs(10))
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(50)
            .build()
            .unwrap_or_default();

        Self {
            client,
            base_override: base_url,
            rotation: None,
        }
    }

    /// 当前请求的 base URL：显式注入优先，否则按实时端口构造
    fn base_url(&self) -> String {
        self.base_override
            .clone()
            .unwrap_or_else(|| format!("http://127.0.0.1:{}", get_clash_api_port()))
    }

    /// 获取所有代理分组与节点
    ///
    /// 1 秒 TTL 快照复用：/proxies 全量 JSON 300 节点时约几百 KB，前端视图
    /// 挂载周期（fetchGroups + fetchGroupNodes）与单节点测速的 selector
    /// 查找会在同一秒内重复拉取——1s 内直接复用同一份快照。
    /// （切换节点 select_node 后的读取不受影响：写后清缓存）
    pub async fn get_proxies(&self) -> Result<Value, AppError> {
        let base = self.base_url();
        let cache = PROXIES_SNAPSHOT.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
        {
            let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((ts, cached)) = guard.get(&base) {
                if ts.elapsed() < Duration::from_secs(1) {
                    return Ok(cached.clone());
                }
            }
        }

        let url = format!("{}/proxies", base);
        let resp = self.client.get(&url)
            .send().await
            .map_err(|e| AppError::Network(format!("ClashAPI 请求失败: {}", e)))?;

        let status = resp.status();
        let body = resp.text().await
            .map_err(|e| AppError::Network(format!("ClashAPI 读取响应失败: {}", e)))?;
        if !status.is_success() {
            return Err(AppError::Network(format!("ClashAPI 请求失败: HTTP {} {}", status, body)));
        }
        let val: Value = serde_json::from_str(&body)
            .map_err(|e| AppError::Network(format!("ClashAPI 解析 JSON 失败: {}", e)))?;
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(base, (std::time::Instant::now(), val.clone()));
        Ok(val)
    }

    /// 使当前 base_url 对应的 /proxies 快照失效（select_node 等写操作后调用，保证下次读到最新 now）
    pub(crate) fn invalidate_proxies_snapshot(&self) {
        let base = self.base_url();
        let cache = PROXIES_SNAPSHOT
            .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(&base);
    }

    /// 同一内核端点共享手选版本和分组提交锁。
    fn control(&self) -> Shared<Control> {
        static CONTROLS: OnceLock<
            std::sync::Mutex<std::collections::HashMap<String, Shared<Control>>>,
        > = OnceLock::new();
        CONTROLS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(self.base_url())
            .or_default()
            .clone()
    }
    pub(crate) fn ticket(&self) -> Ticket {
        Ticket(
            INSTANCE.load(Order::Acquire),
            self.control().intent.load(Order::Acquire),
        )
    }
    pub(crate) fn supersede(&self) {
        self.control().intent.fetch_add(1, Order::AcqRel);
        self.invalidate_proxies_snapshot();
    }

    pub(crate) async fn fresh_proxies(&self) -> Result<Value, AppError> {
        self.client
            .get(format!("{}/proxies", self.base_url()))
            .timeout(Duration::from_millis(1500))
            .send()
            .await
            .and_then(|resp| resp.error_for_status())
            .map_err(|e| AppError::Network(format!("读取当前选组失败: {e}")))?
            .json()
            .await
            .map_err(|e| AppError::Network(format!("无效的内核选组状态: {e}")))
    }

    /// 只有内核明确返回出站失败才计入节点健康。鉴权、配置漂移和格式错误属于控制面故障。
    pub async fn get_node_delay_typed(
        &self,
        node_tag: &str,
        test_url: &str,
        timeout_ms: u64,
    ) -> Result<u16, DelayTestError> {
        let encoded_tag = urlencoding::encode(node_tag);
        let encoded_url = urlencoding::encode(test_url);
        let url = format!(
            "{}/proxies/{}/delay?timeout={}&url={}",
            self.base_url(), encoded_tag, timeout_ms, encoded_url
        );

        let resp = self.client.get(&url)
            .timeout(Duration::from_millis(timeout_ms + 5000))
            .send()
            .await
            .map_err(|e| DelayTestError::Transport(e.to_string()))?;

        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() && !matches!(status.as_u16(), 503 | 504) {
            return Err(DelayTestError::Transport(format!(
                "内核延迟接口返回 {status}"
            )));
        }
        if !status.is_success() {
            let msg = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| {
                    v.get("message")
                        .and_then(|m| m.as_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or(body.clone());
            return Err(DelayTestError::NodeFailure {
                status: Some(status.as_u16()),
                message: msg,
            });
        }
        let val: Value = serde_json::from_str(&body)
            .map_err(|e| DelayTestError::Transport(format!("解析延迟测试 JSON 失败: {e}")))?;
        val["delay"]
            .as_u64()
            .and_then(|d| u16::try_from(d).ok())
            .ok_or_else(|| DelayTestError::Transport("内核返回无效延迟".into()))
    }

    /// 触发 URLTest 组的延迟测试。
    /// sing-box 的组测速端点返回 {map[tag]delay}（全部子节点的延迟映射，非单一 delay 值），
    /// 这里仅以 HTTP 状态判定触发是否成功（组已执行测速并自动重选），
    /// 子节点延迟由调用方另行通过 get_proxies / 缓存观察。
    pub async fn trigger_urltest_group_delay(
        &self,
        group_tag: &str,
        test_url: &str,
        timeout_ms: u64,
    ) -> Result<(), AppError> {
        let encoded_tag = urlencoding::encode(group_tag);
        let encoded_url = urlencoding::encode(test_url);
        let url = format!(
            "{}/proxies/{}/delay?timeout={}&url={}",
            self.base_url(),
            encoded_tag,
            timeout_ms,
            encoded_url
        );

        let resp = self
            .client
            .get(&url)
            .timeout(Duration::from_millis(timeout_ms + 5000))
            .send()
            .await
            .map_err(|e| AppError::Network(format!("URLTest 组延迟测试请求失败: {}", e)))?;

        let status = resp.status();
        if status.as_u16() == 404 {
            return Err(AppError::Network(format!(
                "分组 [{}] 不存在（配置可能未按预期加载）",
                group_tag
            )));
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            let msg = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| {
                    v.get("message")
                        .and_then(|m| m.as_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or(body.clone());
            return Err(AppError::Network(format!(
                "URLTest 组测速失败: HTTP {} {}",
                status, msg
            )));
        }
        Ok(())
    }

    /// 切换 Selector 当前节点
    pub async fn select_node(&self, group_tag: &str, node_tag: &str) -> Result<(), AppError> {
        self.commit(
            self.rotation.unwrap_or_else(|| self.ticket()),
            group_tag,
            None,
            None,
            node_tag,
            Cleanup::Preserve,
        )
        .await
    }

    /// 带上临时轮换开始时的选择版本，还原与继续测量均不能覆盖期间的手选。
    pub(crate) fn rotation_client(&self) -> Self {
        Self {
            rotation: Some(self.ticket()),
            ..self.clone()
        }
    }

    pub(crate) fn interrupted(&self) -> bool {
        self.rotation.is_some_and(|t| t != self.ticket())
    }

    pub(crate) async fn manual_select(
        &self,
        group: &str,
        node: &str,
        close: bool,
    ) -> Result<(), AppError> {
        self.supersede();
        self.commit(
            self.ticket(),
            group,
            None,
            None,
            node,
            if close {
                Cleanup::Failed
            } else {
                Cleanup::Preserve
            },
        )
        .await
    }

    pub(crate) async fn commit(
        &self,
        ticket: Ticket,
        group_tag: &str,
        expected: Option<&str>,
        root: Option<(&str, &str)>,
        node_tag: &str,
        cleanup: Cleanup,
    ) -> Result<(), AppError> {
        let control = self.control();
        let gate = control
            .groups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(group_tag.to_owned())
            .or_default()
            .clone();
        let stale = || AppError::Network("选组、成员或运行环境已变化，取消过期切换".into());
        let _guard = gate.lock().await;
        if ticket != self.ticket() {
            return Err(stale());
        }
        let snapshot = self.fresh_proxies().await?;
        let groups = &snapshot["proxies"];
        let group = &groups[group_tag];
        let from = group["now"].as_str().ok_or_else(stale)?;
        if expected.is_some_and(|old| old != from)
            || root.is_some_and(|(name, old)| groups[name]["now"] != old)
            || group["all"]
                .as_array()
                .or_else(|| group["outbounds"].as_array())
                .is_some_and(|members| !members.iter().any(|m| m == node_tag))
        {
            return Err(stale());
        }
        if from == node_tag {
            return Ok(());
        }
        let tracked = if cleanup != Cleanup::Preserve {
            tokio::time::timeout(Duration::from_millis(200), self.get_connections())
                .await
                .ok()
                .and_then(Result::ok)
                .map(|data| collect_group_outbound_bytes(&data, group_tag, from))
                .unwrap_or_default()
        } else {
            Default::default()
        };
        if ticket != self.ticket() {
            return Err(stale());
        }
        let url = format!(
            "{}/proxies/{}",
            self.base_url(),
            urlencoding::encode(group_tag)
        );
        let body = serde_json::json!({ "name": node_tag });

        let resp = self
            .client
            .put(&url)
            .timeout(Duration::from_millis(1500))
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("切换节点请求失败: {}", e)))?;

        if !resp.status().is_success() {
            return Err(AppError::Network(format!(
                "切换节点返回错误状态: {}",
                resp.status()
            )));
        }

        // 写后清快照：保证切换后立即读 /proxies 能拿到最新 now
        self.invalidate_proxies_snapshot();
        let after = self.fresh_proxies().await?;
        if ticket != self.ticket()
            || after["proxies"][group_tag]["now"] != node_tag
            || root.is_some_and(|(name, old)| after["proxies"][name]["now"] != old)
        {
            return Err(stale());
        }
        crate::core::conn_timeline::record_group_switch(
            group_tag,
            from,
            node_tag,
            &format!("{cleanup:?}"),
        );
        if !tracked.is_empty() {
            Shared::new(self.clone()).spawn_graceful_group_outbound_cleanup(
                group_tag.to_string(),
                from.to_string(),
                tracked,
                cleanup,
                ticket,
            );
        }
        Ok(())
    }

    /// 解析用户**真实生效出口**：root 组 →（组链）→ 叶子节点
    ///
    /// 为什么需要：健康守卫原先只读 `auto.now`——用户把 proxy 切到地区组
    /// （SG-auto / JP-auto…）时，优选与守卫盯的组根本不是流量出口，节点
    /// 坏死也毫无反应（2026-10-13 实录：用户在日本节点上 6 分钟 40 次
    /// 15s 超时，守卫全程在测 auto→台湾，一次都没触发）。
    ///
    /// 复用 /proxies 的 1s TTL 快照，无额外请求。深度上限防环：配置本身
    /// 不可能成环，但快照与切换的竞态窗口可能出现自引用。
    pub async fn resolve_effective_path(&self, root_tag: &str, max_depth: usize) -> Option<EffectivePath> {
        let json = self.get_proxies().await.ok()?;
        resolve_path_from_snapshot(json.get("proxies")?, root_tag, max_depth)
    }

    /// 读取组成员列表（selector/urltest 的成员数组）
    ///
    /// 供守卫在地区组内做故障转移时限定候选范围（保持用户的地区选择）。
    /// 字段名：ClashAPI /proxies 响应用 `all`（与 proxy_get_groups 等既有
    /// 消费方一致）；`outbounds` 是配置文件的拼法，作容错回退。
    pub async fn get_group_members(&self, group_tag: &str) -> Option<Vec<String>> {
        let json = self.get_proxies().await.ok()?;
        let node = json.get("proxies")?.get(group_tag)?;
        let arr = node
            .get("all")
            .or_else(|| node.get("outbounds"))?
            .as_array()?;
        Some(
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect(),
        )
    }

    /// 读取策略组当前选中的出站名（`proxies[group_tag].now`）
    ///
    /// 复用 `/proxies` 快照读取；在 `select_node` 写操作之后因快照已失效，可拿到最新值。
    pub async fn get_group_now(&self, group_tag: &str) -> Option<String> {
        let json = self.get_proxies().await.ok()?;
        json.get("proxies")?
            .get(group_tag)?
            .get("now")?
            .as_str()
            .map(str::to_string)
    }

    // 注意：不存在"配置热重载"能力——sing-box 的 PUT /configs 在全部版本（含 1.14）
    // 都是恒返回 204 的空实现，不会执行任何重载。让新 config.json 生效必须通过
    // 进程重启（本地：SidecarManager 重启；服务模式：RELOAD_CONFIG IPC 触发服务端
    // 停旧进程+起新进程）。原 reload_config 方法已删除，防止误用其"假成功"。
    // PATCH /configs 仅支持运行时字段（mode 等），用于模式热切换。

    /// 获取当前配置
    pub async fn get_configs(&self) -> Result<serde_json::Value, AppError> {
        let url = format!("{}/configs", self.base_url());
        let resp = self.client.get(&url).send().await
            .map_err(|e| AppError::Network(format!("获取配置失败: {}", e)))?;

        let val: serde_json::Value = resp.json().await
            .map_err(|e| AppError::Network(format!("解析配置失败: {}", e)))?;

        Ok(val)
    }

    /// 更新配置
    ///
    /// PATCH /configs 恒返回 204（即使 mode 非法也会静默 no-op）——
    /// 因此当 body 含 "mode" 时附带回读校验：GET /configs 比对 mode
    /// （大小写不敏感，sing-box 用 EqualFold 匹配），不一致视为热切换失败，
    /// 让调用方走自愈重启路径而不是拿到假成功。
    pub async fn patch_configs(&self, body: serde_json::Value) -> Result<(), AppError> {
        let url = format!("{}/configs", self.base_url());
        let resp = self.client.patch(&url).json(&body).send().await
            .map_err(|e| AppError::Network(format!("更新配置请求失败: {}", e)))?;

        if !resp.status().is_success() {
            return Err(AppError::Network(format!("更新配置返回错误状态: {}", resp.status())));
        }

        // mode 热切换的假成功防护（204 ≠ 生效）
        if let Some(target_mode) = body.get("mode").and_then(|m| m.as_str()) {
            let applied = self.get_configs().await
                .ok()
                .and_then(|cfg| cfg.get("mode").and_then(|m| m.as_str()).map(|s| s.to_string()));
            match applied {
                Some(current) if current.eq_ignore_ascii_case(target_mode) => {}
                Some(current) => {
                    return Err(AppError::Network(format!(
                        "模式热切换未生效（目标 {}，内核仍为 {}）",
                        target_mode, current
                    )));
                }
                None => {
                    // 回读失败（内核刚重启 API 未就绪等）——不阻断，但记录告警
                    log::warn!("[clash_api] PATCH mode 后回读配置失败，跳过校验");
                }
            }
        }

        Ok(())
    }

    /// 关闭单条活跃连接

    pub async fn close_connection(&self, id: &str) -> Result<(), AppError> {
        let url = format!("{}/connections/{}", self.base_url(), urlencoding::encode(id));
        let resp = self.client.delete(&url).send().await
            .map_err(|e| AppError::Network(format!("关闭连接请求失败: {}", e)))?;

        if !resp.status().is_success() && resp.status() != reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::Network(format!("关闭连接返回错误状态: {}", resp.status())));
        }

        Ok(())
    }

    /// 关闭所有活跃连接
    pub async fn close_all_connections(&self) -> Result<(), AppError> {
        let url = format!("{}/connections", self.base_url());
        let resp = self.client.delete(&url).send().await
            .map_err(|e| AppError::Network(format!("关闭所有连接请求失败: {}", e)))?;

        if !resp.status().is_success() {
            return Err(AppError::Network(format!("关闭所有连接返回错误状态: {}", resp.status())));
        }

        Ok(())
    }

    /// 获取当前所有活跃连接
    pub async fn get_connections(&self) -> Result<serde_json::Value, AppError> {
        let url = format!("{}/connections", self.base_url());
        let resp = self.client.get(&url).send().await
            .map_err(|e| AppError::Network(format!("获取连接列表失败: {}", e)))?;

        if !resp.status().is_success() {
            return Err(AppError::Network(format!("获取连接列表返回错误状态: {}", resp.status())));
        }

        let body: serde_json::Value = resp.json().await
            .map_err(|e| AppError::Network(format!("解析连接列表失败: {}", e)))?;

        Ok(body)
    }
}

/// 判断单条 ClashAPI 连接是否属于纯直连（仅经过 direct / dns-out，或无链路但命中 direct 规则）
fn is_pure_direct_connection(conn: &serde_json::Value) -> bool {
    // sing-box 在 ClashAPI 的 chains 字段记录连接经过的 outbound 标签链，例如 ["direct"]
    let chains: Vec<&str> = conn
        .get("chains")
        .and_then(|c| c.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();

    if chains.is_empty() {
        let rule = conn.get("rule").and_then(|r| r.as_str()).unwrap_or("");
        rule.to_lowercase().contains("direct")
    } else {
        chains
            .iter()
            .all(|tag| tag.eq_ignore_ascii_case("direct") || tag.eq_ignore_ascii_case("dns-out"))
    }
}

/// 判断单条 ClashAPI 连接是否经过指定出站（匹配 chains 中任意一跳或顶层 outbound 字段）
fn connection_uses_outbound(conn: &serde_json::Value, outbound_tag: &str) -> bool {
    if outbound_tag.is_empty() {
        return false;
    }
    if let Some(chains) = conn.get("chains").and_then(|c| c.as_array()) {
        if chains.iter().any(|v| v.as_str() == Some(outbound_tag)) {
            return true;
        }
    }
    conn.get("outbound").and_then(|o| o.as_str()) == Some(outbound_tag)
}

/// 判断连接是否同时经过指定策略组与指定旧出站节点（精准按组隔离，不误伤其他组）
fn connection_uses_group_and_outbound(
    conn: &serde_json::Value,
    group_tag: &str,
    outbound_tag: &str,
) -> bool {
    if outbound_tag.is_empty() {
        return false;
    }
    if group_tag.is_empty() || group_tag == outbound_tag {
        return connection_uses_outbound(conn, outbound_tag);
    }
    connection_uses_outbound(conn, group_tag) && connection_uses_outbound(conn, outbound_tag)
}

fn connection_total_bytes(conn: &serde_json::Value) -> u64 {
    let up = conn.get("upload").and_then(|v| v.as_u64()).unwrap_or(0);
    let down = conn.get("download").and_then(|v| v.as_u64()).unwrap_or(0);
    up.saturating_add(down)
}

/// 提取当前经过 (group_tag, outbound_tag) 的活跃连接及其累计传输字节数
fn collect_group_outbound_bytes(
    data: &serde_json::Value,
    group_tag: &str,
    outbound_tag: &str,
) -> std::collections::HashMap<String, u64> {
    let mut map = std::collections::HashMap::new();
    let Some(connections) = data.get("connections").and_then(|c| c.as_array()) else {
        return map;
    };
    for conn in connections {
        if !connection_uses_group_and_outbound(conn, group_tag, outbound_tag) {
            continue;
        }
        if let Some(id) = conn.get("id").and_then(|v| v.as_str()) {
            map.insert(id.to_string(), connection_total_bytes(conn));
        }
    }
    map
}

/// 活跃传输判定阈值：单条连接在采样窗口内字节增量 >= 512 B 视为正在传输（如 AI 流式响应/下载），
/// 小于该阈值视为保活/空闲长连接（HTTP/2 PING 等几十字节帧不会触发误判）
const ACTIVE_TRANSFER_THRESHOLD_BYTES: u64 = 512;
const TRANSFER_SAMPLE_WINDOW_MS: u64 = 800;
const DRAIN_RETRY_INTERVAL_MS: u64 = 5_000;
const DRAIN_MAX_ROUNDS: usize = 6;

/// 仅保留代理连接的本地标识和字节计数，供定时刷新判断传输是否仍在继续。
#[derive(Default)]
pub(crate) struct ProxyActivity(std::collections::HashMap<String, u64>);

impl ProxyActivity {
    pub(crate) fn from_snapshot(data: &Value) -> Self {
        let mut bytes = std::collections::HashMap::new();
        if let Some(connections) = data["connections"].as_array() {
            for conn in connections {
                if is_pure_direct_connection(conn) {
                    continue;
                }
                if let Some(id) = conn["id"].as_str() {
                    bytes.insert(id.to_owned(), connection_total_bytes(conn));
                }
            }
        }
        Self(bytes)
    }

    pub(crate) fn busy_since(&self, previous: Option<&Self>) -> bool {
        // 首次见到已有连接先留一个观察窗口，后续忽略无传输的常驻连接。
        let Some(previous) = previous else { return !self.0.is_empty() };
        self.0.iter().any(|(id, total)| {
            total.saturating_sub(previous.0.get(id).copied().unwrap_or(0))
                >= ACTIVE_TRANSFER_THRESHOLD_BYTES
        })
    }
}

/// 对比前后两次 /connections 快照，将待清理连接拆分为：
/// - idle_ids：窗口内增量 < threshold 的空闲/保活连接（可立即切断）
/// - still_active：窗口内增量 >= threshold 的正在传输连接（跳过不切，留给后续空闲收尾）
/// 已自然关闭的连接自动从集合中移除。
fn partition_idle_and_active_connections(
    prev_bytes: &std::collections::HashMap<String, u64>,
    next_data: &serde_json::Value,
    active_threshold_bytes: u64,
) -> (Vec<String>, std::collections::HashMap<String, u64>) {
    let mut idle_ids = Vec::new();
    let mut still_active = std::collections::HashMap::new();
    let Some(connections) = next_data.get("connections").and_then(|c| c.as_array()) else {
        return (idle_ids, still_active);
    };
    for conn in connections {
        let Some(id) = conn.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(&prev) = prev_bytes.get(id) else {
            continue;
        };
        let cur = connection_total_bytes(conn);
        if cur.saturating_sub(prev) < active_threshold_bytes {
            idle_ids.push(id.to_string());
        } else {
            still_active.insert(id.to_string(), cur);
        }
    }
    (idle_ids, still_active)
}

/// 从 `/connections` 响应体中筛出满足条件的连接 ID 列表
fn filter_matching_connection_ids<F>(data: &serde_json::Value, predicate: F) -> Vec<String>
where
    F: Fn(&serde_json::Value) -> bool,
{
    let Some(connections) = data.get("connections").and_then(|c| c.as_array()) else {
        return Vec::new();
    };
    connections
        .iter()
        .filter(|conn| predicate(conn))
        .filter_map(|conn| conn.get("id").and_then(|id| id.as_str()).map(String::from))
        .collect()
}

impl ClashApiClient {
    /// 通用按条件批量关闭活跃连接（复用查询、筛选与并发 DELETE 逻辑）
    async fn close_matching_connections<F>(&self, action_label: &str, predicate: F) -> Result<usize, AppError>
    where
        F: Fn(&serde_json::Value) -> bool,
    {
        let data = match self.get_connections().await {
            Ok(d) => d,
            Err(e) => {
                log::warn!("[clash_api] 获取连接列表失败，跳过{}切断连接: {}", action_label, e);
                return Ok(0);
            }
        };

        let to_close = filter_matching_connection_ids(&data, predicate);
        let count = to_close.len();
        if count == 0 {
            return Ok(0);
        }

        log::info!(
            "[clash_api] {}: 正在切断 {} 条匹配连接",
            action_label,
            count
        );

        let mut set = tokio::task::JoinSet::new();
        for id in to_close {
            if set.len() >= 8 {
                set.join_next().await;
            }
            let client = self.clone();
            set.spawn(async move {
                let _ = client.close_connection(&id).await;
            });
        }
        while set.join_next().await.is_some() {}

        Ok(count)
    }

    /// 仅切断经过代理节点的活跃连接（保留直连）
    pub async fn close_proxied_connections(&self) -> Result<usize, AppError> {
        self.close_matching_connections("切换节点（保留直连）", |conn| {
            !is_pure_direct_connection(conn)
        })
        .await
    }

    /// 仅切断当前仍经过指定出站的活跃连接（不影响其他健康节点与直连连接）
    pub async fn close_connections_for_outbound(
        &self,
        outbound_tag: &str,
    ) -> Result<usize, AppError> {
        if outbound_tag.is_empty() {
            return Ok(0);
        }
        let label = format!("故障转移清理失效节点 [{}]", outbound_tag);
        self.close_matching_connections(&label, |conn| connection_uses_outbound(conn, outbound_tag))
            .await
    }

    async fn close_connection_ids(&self, ids: Vec<String>) {
        let mut set = tokio::task::JoinSet::new();
        for id in ids {
            if set.len() >= 8 {
                set.join_next().await;
            }
            let client = self.clone();
            set.spawn(async move {
                let _ = client.close_connection(&id).await;
            });
        }
        while set.join_next().await.is_some() {}
    }

    /// 自动优选/立即切换后的「精准按组 + 活跃传输保护」连接清理（异步后台执行，绝不阻塞选点器）：
    /// 1. 仅匹配 chains 中同时包含 group_tag 与旧节点 outbound_tag 的连接，不误伤其他组；
    /// 2. 800ms 短窗口双采样：空闲/保活长连接（增量 < 512B，如空闲 HTTP/2 / gRPC）立即切断；
    ///    正在传输的连接（增量 >= 512B，如 AI 流式响应/下载）跳过不切；
    /// 3. 对跳过的正在传输连接，后台每 5s 轻量复查一次（最多 6 轮 / 30s），传输结束变空闲后立即收尾切断。
    fn spawn_graceful_group_outbound_cleanup(
        self: std::sync::Arc<Self>,
        group_tag: String,
        outbound_tag: String,
        tracked: std::collections::HashMap<String, u64>,
        cleanup: Cleanup,
        ticket: Ticket,
    ) {
        if outbound_tag.is_empty() {
            return;
        }
        tokio::spawn(async move {
            if cleanup == Cleanup::Idle {
                tokio::time::sleep(Duration::from_millis(TRANSFER_SAMPLE_WINDOW_MS)).await;
            }
            let Ok(mut d1) = self.get_connections().await else {
                return;
            };
            if self.ticket() != ticket {
                return;
            }
            if let Some(conns) = d1["connections"].as_array_mut() {
                conns.retain(|c| connection_uses_group_and_outbound(c, &group_tag, &outbound_tag));
            }
            if cleanup == Cleanup::Failed {
                let ids = filter_matching_connection_ids(&d1, |c| {
                    c["id"].as_str().is_some_and(|id| tracked.contains_key(id))
                });
                if !ids.is_empty() {
                    crate::core::conn_timeline::record_connection_cleanup(
                        &group_tag,
                        &outbound_tag,
                        "Failed",
                        ids.clone(),
                        format!("故障切换强制清理 {} 条旧连接", ids.len()),
                    );
                }
                self.close_connection_ids(ids).await;
                return;
            }
            let (idle_ids, mut still_active) = partition_idle_and_active_connections(
                &tracked,
                &d1,
                ACTIVE_TRANSFER_THRESHOLD_BYTES,
            );
            if !idle_ids.is_empty() {
                log::info!(
                    "[clash_api] 自动切换 [{}] 清理旧节点 [{}] 空闲连接: 切断 {} 条（保留 {} 条正在传输）",
                    group_tag,
                    outbound_tag,
                    idle_ids.len(),
                    still_active.len()
                );
                crate::core::conn_timeline::record_connection_cleanup(
                    &group_tag,
                    &outbound_tag,
                    "Idle",
                    idle_ids.clone(),
                    format!(
                        "自动切换清理 {} 条空闲连接（保留 {} 条活跃传输）",
                        idle_ids.len(),
                        still_active.len()
                    ),
                );
                self.close_connection_ids(idle_ids).await;
            } else if !still_active.is_empty() {
                log::info!(
                    "[clash_api] 自动切换 [{}] 旧节点 [{}] 仍有 {} 条连接正在传输，暂不切断并转入后台空闲收尾",
                    group_tag,
                    outbound_tag,
                    still_active.len()
                );
            }

            // 后台延迟收尾：仅跟踪先前正在传输的旧连接 ID，传输完变空闲即切断
            for _ in 0..DRAIN_MAX_ROUNDS {
                if still_active.is_empty() {
                    break;
                }
                let wait_ms = DRAIN_RETRY_INTERVAL_MS.saturating_sub(TRANSFER_SAMPLE_WINDOW_MS);
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;

                let Ok(da) = self.get_connections().await else {
                    break;
                };
                // 刷新存量基线并剔除已自然关闭的连接
                let mut baseline = std::collections::HashMap::new();
                if let Some(conns) = da.get("connections").and_then(|c| c.as_array()) {
                    for conn in conns {
                        if let Some(id) = conn.get("id").and_then(|v| v.as_str()) {
                            if still_active.contains_key(id) {
                                baseline.insert(id.to_string(), connection_total_bytes(conn));
                            }
                        }
                    }
                }
                if baseline.is_empty() {
                    break;
                }

                tokio::time::sleep(Duration::from_millis(TRANSFER_SAMPLE_WINDOW_MS)).await;
                let Ok(db) = self.get_connections().await else {
                    break;
                };
                if self.ticket() != ticket {
                    return;
                }
                let mut filtered = db;
                if let Some(conns) = filtered["connections"].as_array_mut() {
                    conns.retain(|c| {
                        connection_uses_group_and_outbound(c, &group_tag, &outbound_tag)
                    });
                }
                let (drain_idle, next_active) = partition_idle_and_active_connections(
                    &baseline,
                    &filtered,
                    ACTIVE_TRANSFER_THRESHOLD_BYTES,
                );
                if !drain_idle.is_empty() {
                    log::info!(
                        "[clash_api] 自动切换 [{}] 延迟收尾旧节点 [{}] 空闲连接: 切断 {} 条（剩余 {} 条仍在传输）",
                        group_tag,
                        outbound_tag,
                        drain_idle.len(),
                        next_active.len()
                    );
                    self.close_connection_ids(drain_idle).await;
                }
                still_active = next_active;
            }
        });
    }

    /// 故障转移后的失效出站连接清理（带超时保护，不阻塞切换与守卫循环）
    pub async fn cleanup_failed_outbound_connections(&self, outbound_tag: &str) {
        if outbound_tag.is_empty() {
            return;
        }
        match tokio::time::timeout(
            Duration::from_millis(1500),
            self.close_connections_for_outbound(outbound_tag),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => log::warn!(
                "[clash_api] 清理失效节点 [{}] 连接失败: {}",
                outbound_tag,
                e
            ),
            Err(_) => log::warn!(
                "[clash_api] 清理失效节点 [{}] 连接超时（1500ms），已跳过",
                outbound_tag
            ),
        }
    }
}

impl Default for ClashApiClient {
    fn default() -> Self {
        // 进程级共享单例：此前每次 default() 都重建 reqwest Client
        //（builder 构建 + 连接池冷启动），代理页每次激活的多个 IPC 命令
        //（get_groups / get_mode / select_node…）各建一个客户端，
        // 连接池无法复用、TLS 握手重复，是页面进入卡顿的放大因素之一。
        // 仅缓存 Client（连接池）；base_url 不再烘焙——selector/guard 长期
        // 持有客户端，改 clash_api_port 后必须立即生效，故每次请求动态构造。
        static CACHED: OnceLock<std::sync::Mutex<Option<Client>>> = OnceLock::new();
        let cache = CACHED.get_or_init(|| std::sync::Mutex::new(None));
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(client) = guard.as_ref() {
            return Self {
                client: client.clone(),
                base_override: None,
                rotation: None,
            };
        }
        let client = Self::new(None);
        *guard = Some(client.client.clone());
        client
    }
}

#[cfg(test)]
mod effective_path_tests {
    use super::*;
    use serde_json::json;

    /// 构造 /proxies 快照（type 首字母大写、成员字段为 all——与 API 响应一致）
    fn snapshot() -> serde_json::Value {
        json!({
            "proxies": {
                "proxy": { "type": "Selector", "now": "SG-auto", "all": ["auto", "balance", "SG-auto"] },
                "auto": { "type": "Selector", "now": "🇯🇵 日本-极速-anytls-001", "all": ["🇯🇵 日本-极速-anytls-001", "🇩🇪 德国-anytls-001"] },
                "SG-auto": { "type": "Selector", "now": "🇸🇬 新加坡极速-anytls-001", "all": ["🇸🇬 新加坡极速-anytls-001", "🇸🇬 新加坡极速-anytls-002"] },
                "urltest-ish": { "type": "URLTest", "now": "node-x", "all": ["node-x", "node-y"] },
                "balance": { "type": "Selector", "now": "auto", "all": ["auto", "SG-auto"] },
                "🇸🇬 新加坡极速-anytls-001": { "type": "AnyTLS" },
                "🇯🇵 日本-极速-anytls-001": { "type": "AnyTLS" },
                "node-x": { "type": "Shadowsocks" },
                "direct": { "type": "Direct" },
                "block": { "type": "Block" }
            }
        })
    }

    #[test]
    fn resolves_through_region_group_chain() {
        // 2026-10-13 实录场景：用户经 SG-auto 上网，守卫必须看见新加坡节点
        let p = resolve_path_from_snapshot(&snapshot()["proxies"], "proxy", 8).unwrap();
        assert_eq!(p.groups, vec!["proxy".to_string(), "SG-auto".to_string()]);
        assert_eq!(p.leaf, "🇸🇬 新加坡极速-anytls-001");
        assert_eq!(p.host_group(), Some("SG-auto"));
        assert!(p.is_proxy_leaf());
    }

    #[test]
    fn resolves_through_auto_group_chain() {
        // 验证 auto 链：proxy→auto→节点（宿主组为被控组，failover 4a 的输入）
        let mut snap = snapshot();
        snap["proxies"]["proxy"]["now"] = json!("auto");
        let p = resolve_path_from_snapshot(&snap["proxies"], "proxy", 8).unwrap();
        assert_eq!(p.groups, vec!["proxy".to_string(), "auto".to_string()]);
        assert_eq!(p.leaf, "🇯🇵 日本-极速-anytls-001");
        assert_eq!(p.host_group(), Some("auto"));
    }

    #[test]
    fn bare_node_directly_under_root() {
        let mut snap = snapshot();
        snap["proxies"]["proxy"]["now"] = json!("🇸🇬 新加坡极速-anytls-001");
        let p = resolve_path_from_snapshot(&snap["proxies"], "proxy", 8).unwrap();
        assert_eq!(p.groups, vec!["proxy".to_string()]);
        assert_eq!(p.leaf, "🇸🇬 新加坡极速-anytls-001");
        // 裸节点直挂顶层：宿主组即顶层组（failover 4c 的输入）
        assert_eq!(p.host_group(), Some("proxy"));
    }

    #[test]
    fn urltest_type_is_also_a_group() {
        let p = resolve_path_from_snapshot(&snapshot()["proxies"], "urltest-ish", 8).unwrap();
        assert_eq!(p.leaf, "node-x");
        assert_eq!(p.host_group(), Some("urltest-ish"));
    }

    #[test]
    fn direct_and_block_are_not_proxy_leaves() {
        let mut snap = snapshot();
        snap["proxies"]["proxy"]["now"] = json!("direct");
        let p = resolve_path_from_snapshot(&snap["proxies"], "proxy", 8).unwrap();
        assert_eq!(p.leaf, "direct");
        assert!(!p.is_proxy_leaf(), "direct 出口不应触发守卫测量");
    }

    #[test]
    fn missing_root_group_returns_none() {
        assert!(resolve_path_from_snapshot(&snapshot()["proxies"], "nonexistent", 8).is_none());
    }

    #[test]
    fn group_without_now_returns_none() {
        // Selector 尚无 now（不应发生，但快照竞态时可能出现）→ 无法解析
        let mut snap = snapshot();
        snap["proxies"]["proxy"]["now"] = json!("");
        assert!(resolve_path_from_snapshot(&snap["proxies"], "proxy", 8).is_none());
    }

    #[test]
    fn depth_limit_stops_recursion() {
        // depth=1：只解析根组，叶子即根组的 now（组 tag）
        let p = resolve_path_from_snapshot(&snapshot()["proxies"], "proxy", 1).unwrap();
        assert_eq!(p.groups, vec!["proxy".to_string()]);
        assert_eq!(p.leaf, "SG-auto");
    }

    #[test]
    fn loadbalance_group_returns_none() {
        // Fallback/LoadBalance 无稳定 now——无法测量单一节点，返回 None
        // 让守卫按「跳过」处理（而不是把组 tag 当叶子去测，那只会误触发转移）
        let mut snap = snapshot();
        snap["proxies"]["proxy"]["now"] = json!("balance");
        snap["proxies"]["balance"]["type"] = json!("LoadBalance");
        snap["proxies"]["balance"]["now"] = json!(serde_json::Value::Null);
        assert!(resolve_path_from_snapshot(&snap["proxies"], "proxy", 8).is_none());
    }
}

#[cfg(test)]
mod connection_cleanup_tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn scheduled_refresh_observes_transfers_not_direct_or_idle_connections() {
        let sample = |bytes| ProxyActivity::from_snapshot(&json!({"connections":[
            {"id":"web","chains":["proxy","auto","node"],"download":bytes},
            {"id":"lan","chains":["direct"],"upload":bytes * 100}
        ]}));
        let first = sample(1000);
        assert!(first.busy_since(None));
        assert!(!sample(1100).busy_since(Some(&first)));
        assert!(sample(1700).busy_since(Some(&first)));
        let direct = ProxyActivity::from_snapshot(&json!({"connections":[
            {"id":"direct","chains":["direct"],"upload":99999}
        ]}));
        assert!(!direct.busy_since(None));
        assert!(!direct.busy_since(Some(&first)));
    }

    fn sample_connections_payload() -> serde_json::Value {
        json!({
            "connections": [
                {
                    "id": "c-dead",
                    "chains": ["proxy", "auto", "dead-node"],
                    "rule": "Match"
                },
                {
                    "id": "c-alive",
                    "chains": ["proxy", "auto", "healthy-node"],
                    "rule": "Match"
                },
                {
                    "id": "c-direct",
                    "chains": ["direct"],
                    "rule": "GeoSite -> cn"
                },
                {
                    "id": "c-fallback-outbound",
                    "outbound": "dead-node",
                    "rule": "Match"
                }
            ]
        })
    }

    #[test]
    fn filters_connections_by_outbound_tag_and_direct_flag() {
        let payload = sample_connections_payload();

        let dead_ids = filter_matching_connection_ids(&payload, |conn| {
            connection_uses_outbound(conn, "dead-node")
        });
        assert_eq!(dead_ids, vec!["c-dead", "c-fallback-outbound"]);

        let empty_ids = filter_matching_connection_ids(&payload, |conn| {
            connection_uses_outbound(conn, "")
        });
        assert!(empty_ids.is_empty());

        let proxied_ids =
            filter_matching_connection_ids(&payload, |conn| !is_pure_direct_connection(conn));
        assert_eq!(
            proxied_ids,
            vec!["c-dead", "c-alive", "c-fallback-outbound"]
        );
    }

    #[tokio::test]
    async fn close_connections_for_outbound_only_deletes_matching_connections() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let deleted = Arc::new(Mutex::new(Vec::<String>::new()));
        let deleted_srv = deleted.clone();

        let payload_str = json!({
            "connections": [
                { "id": "c-dead", "chains": ["proxy", "auto", "dead-node"], "rule": "Match" },
                { "id": "c-alive", "chains": ["proxy", "auto", "healthy-node"], "rule": "Match" },
                { "id": "c-direct", "chains": ["direct"], "rule": "RuleSet" }
            ]
        })
        .to_string();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let deleted_srv = deleted_srv.clone();
                let payload_str = payload_str.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");

                    let resp = if method == "GET" && path == "/connections" {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            payload_str.len(),
                            payload_str
                        )
                    } else if method == "DELETE" && path.starts_with("/connections/") {
                        let id = path.trim_start_matches("/connections/").to_string();
                        deleted_srv.lock().unwrap().push(id);
                        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let client = ClashApiClient::new(Some(format!("http://{}", addr)));
        let closed = client.close_connections_for_outbound("dead-node").await.unwrap();
        assert_eq!(closed, 1);
        assert_eq!(*deleted.lock().unwrap(), vec!["c-dead".to_string()]);

        // 对照验证 close_proxied_connections 仍会关闭全部代理连接并保留直连
        deleted.lock().unwrap().clear();
        let closed_proxied = client.close_proxied_connections().await.unwrap();
        assert_eq!(closed_proxied, 2);
        let mut got = deleted.lock().unwrap().clone();
        got.sort();
        assert_eq!(got, vec!["c-alive".to_string(), "c-dead".to_string()]);

        server.abort();
    }
}


#[cfg(test)]
mod graceful_cleanup_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn group_and_outbound_filter_isolates_target_group() {
        let data = json!({
            "connections": [
                { "id": "c1", "chains": ["NodeA", "custom-GoogleAI节点组"], "upload": 100, "download": 200 },
                { "id": "c2", "chains": ["NodeA", "auto", "proxy"], "upload": 100, "download": 200 },
                { "id": "c3", "chains": ["NodeB", "custom-GoogleAI节点组"], "upload": 100, "download": 200 }
            ]
        });
        let matched = collect_group_outbound_bytes(&data, "custom-GoogleAI节点组", "NodeA");
        assert_eq!(matched.len(), 1);
        assert_eq!(matched.get("c1"), Some(&300));
    }

    #[test]
    fn partition_separates_idle_keepalive_from_active_transfer() {
        let mut prev = std::collections::HashMap::new();
        prev.insert("idle-grpc".to_string(), 10_000);
        prev.insert("streaming-ai".to_string(), 20_000);
        prev.insert("already-closed".to_string(), 5_000);

        let next = json!({
            "connections": [
                // 仅 64B HTTP/2 PING 帧：判定为空闲，可切断
                { "id": "idle-grpc", "upload": 5_032, "download": 5_032 },
                // 增量 4096B：正在传输，跳过不切
                { "id": "streaming-ai", "upload": 10_000, "download": 14_096 },
                // 未在 prev 中的新连接：不触碰
                { "id": "brand-new", "upload": 0, "download": 0 }
            ]
        });

        let (idle, active) = partition_idle_and_active_connections(&prev, &next, 512);
        assert_eq!(idle, vec!["idle-grpc".to_string()]);
        assert_eq!(active.len(), 1);
        assert_eq!(active.get("streaming-ai"), Some(&24_096));
    }
}
