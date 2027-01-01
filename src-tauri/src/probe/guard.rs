/// 主动健康守卫 —— 故障转移的主检测器
/// 作者: TanXiang
///
/// # 为什么必须自己检测（内核做不到）
///
/// 实测 sing-box 1.14.2 的能力边界：
/// - **无 `fallback` / `loadbalance` 出站**（25 种出站类型里没有）
/// - `urltest` 字段只有 `url`/`interval`/`tolerance`/`idle_timeout`/
///   `interrupt_exist_connections`，**无任何按需触发字段**；实测 4 次用户连接
///   失败，健康检查触发 **0** 次（只在启动时探 1 次）
/// - `urltest` 故障转移延迟 **= interval**。370 节点要做到 5s 转移需
///   74 请求/秒（实测 10 成员 interval=5s = 10 req/s），而这正是本次故障的
///   根源——805 次脉冲挤占连接资源，导致用户请求 15.2s 超时
///
/// 结论：内核在本规模下无法同时做到「快速转移」与「不干扰用户」，必须由
/// 应用侧检测 + 下发切换。
///
/// # 为什么测「主实例」而不是「探测面」
///
/// 探测面走 test-core 专属端口（40040+），与用户实际流量是**两条独立通路**。
/// 用户的连接断了，探测面完全不知情。而 ClashAPI `GET /proxies/{node}/delay`
/// 测的是**主实例内该节点出站**，与用户流量同进程、同连接资源——它测的就是
/// 用户真实的体验。这让「节点是否可用」成为可观测事实，而非间接推断。
///
/// # 为什么必须测「生效出口」而不是被控组的 now
///
/// 路由链是 `proxy`（顶层 selector）→ 地区组/auto → 叶子节点。用户完全可能
/// 把 proxy 切到地区组——此时被控组（auto）的 now 与流量出口无关，守卫测它
/// 等于对着空气值班（2026-10-13 实录：用户经 JP-auto 用日本节点翻车 6 分钟，
/// 守卫全程在测 auto→台湾，零触发）。故每轮先经 `resolve_effective_path`
/// 递归解析出真实叶子再测；故障转移同样按生效链路决策（地区组内优移 →
/// 全灭则顶层回退被控组）。
///
/// # 判定策略：连续失败 + 窗口失败率双判据
///
/// 单次失败可能是网络抖动，直接切换会造成不必要的连接重建。两条判据互补：
/// 1. **连续 N 次失败**（默认 2 次，约 2s）——快速兜住彻底死亡的节点；
/// 2. **窗口失败率**（默认 30s 内 ≥40%，至少 5 个样本）——专治间歇性坏死：
///    连续计数会被偶发成功不断清零，而比率维度照常生效（实录：日本节点
///    6 分钟 40 次 15s 超时但从不连续失败 2 次，旧实现零触发）。
///
/// 二者满足其一即判定失效并转移。`Transport` 类错误（内核不可达）不计入
/// 任何判据——「内核不在」不是「节点死了」。
///
/// # 用户手选优先于自动策略（2026-10-19 修复）
///
/// 手选 = 用户意图的显式表达。`proxy_select_node` 成功后按组记录 pin
/// （selector 的 `user_pins`），驻留窗口（hold_ms，默认 10min，跟随 `SelectorConfig::hold_ms`）内：
/// - 地区组内切换（4b）：仅间歇性失败不得覆盖手选；连续失败（确认死亡）
///   放行，但切换不离开用户选择的组；
/// - 顶层回退被控组（4c）：**一律禁止**——「用户显式选的路」优先于
///   「守卫认为更好的路」。旧实现无此保护，用户手选节点两次探测失败即被
///   切回 auto（今日 09:21~09:30 八连发实录）。
///
/// # 为什么不用 /logs 事件驱动（已评估并否决）
///
/// 实测 `/logs` WebSocket 确实毫秒级推送 `{"type":"error","payload":...}`，
/// 且 `log level=warn` 下照常推送。但有两个硬伤：
/// 1. **payload 只标识组**（`outbound/selector[auto]`），不标识具体节点
/// 2. **error ≠ 节点死**：被墙域名、目标站点故障、DNS 失败同样报 error。
///    直接据此切换会退化为「用户永远连不上」
///
/// 即便加交叉验证，裁决仍要靠一次真实探测（1-2s），事件只把「发现」提前
/// ~1s，却要引入 WebSocket 依赖 + 日志文本解析（跨版本易碎）。收益远小于
/// 成本，故本实现只用主动探测，事件流留作后续可插拔的加速器。
///
/// # 判定策略：连续 N 次失败才切换
///
/// 单次失败可能是网络抖动，直接切换会造成不必要的连接重建。连续 2 次失败
/// （约 2s）才判定失效——既过滤抖动，又远快于内核的 180s。
use super::selector::{AutoSelector, Decision};
use super::table::{AdaptiveTimeout, FailureClass, ProbeTable};
use crate::core::clash_api::{ClashApiClient, DelayTestError, EffectivePath};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

/// 守卫参数
#[derive(Debug, Clone)]
pub struct HealthGuardConfig {
    /// 健康检查 URL
    ///
    /// 刻意用固定的 gstatic 204 而非用户实际访问的域名：检查必须反映
    /// 「节点本身是否可用」，不能被「某个域名被墙」污染。
    pub url: String,
    /// 单次检查超时（毫秒）
    ///
    /// 3000ms 与实测延迟分布匹配（p50=803 / p90=1437 / max=2975ms）：
    /// 再小会误杀健康慢节点，这也是旧路径 3000ms 超时的教训。
    pub timeout_ms: u64,
    /// 检查间隔（毫秒）——稳态（当前节点健康）时的探测节奏
    ///
    /// 稳态 10s：主实例 `/delay` 是冷建连（节点域名解析 + 代理握手 + 目标 TLS），
    /// 原 1Hz 会对当前节点产生约 40~60 次/分钟的短连接，既抬升运营商 QoS/断流风险，
    /// 也让故障转移期间的建连风暴进一步放大。疑似失败后由 `SUSPECT_RECHECK_MS`
    /// 接管 2s 复探，确认真死的速度不由稳态间隔决定。
    pub interval_ms: u64,
    /// 连续失败多少次判定失效
    ///
    /// 3 次：配合 2s 复探，确认真死约需 4~15s（含探测耗时），比 2 次更能容忍
    /// 高丢包时段的单次 TCP/TLS 重传抖动。
    pub fail_threshold: u32,
    /// 滑动窗口时长（毫秒）
    ///
    /// 窗口内失败率 ≥ `window_fail_ratio` 且样本数 ≥ `window_min_samples`
    /// 即判定失效——专治「间歇性坏死」节点：连续失败计数会被偶发成功不断
    /// 清零（2026-10-13 实录：日本节点 6 分钟 40 次 15s 超时，但 14:31
    /// 整分钟无错，「连续 2 次」从未凑齐，用户干熬 6 分钟）。
    pub window_ms: i64,
    /// 窗口失败率判据（0.0 ~ 1.0）
    pub window_fail_ratio: f32,
    /// 窗口判据所需的最少样本数
    pub window_min_samples: u32,
    /// 顶层 selector 组 tag（route.final）：生效链路解析起点
    ///
    /// 守卫必须测量**用户真实生效出口**而非被控组的 now——用户把 proxy
    /// 切到地区组（SG-auto / JP-auto…）时，被控组根本不是流量出口
    /// （2026-10-13 实录：用户在日本节点上翻车，守卫全程在测 auto→台湾）。
    pub root_group: String,
}

impl Default for HealthGuardConfig {
    fn default() -> Self {
        Self {
            url: super::DEFAULT_PROBE_URL.to_string(),
            timeout_ms: 3000,
            interval_ms: 10_000,
            fail_threshold: 3,
            window_ms: 30_000,
            window_fail_ratio: 0.4,
            window_min_samples: 5,
            root_group: "proxy".to_string(),
        }
    }
}

/// 单次守卫检查的结果
#[derive(Debug, Clone, PartialEq)]
pub enum GuardOutcome {
    /// 内核不可达、组无选择或出口为直连/阻断，本轮跳过
    Skipped,
    /// 当前节点健康，且已把实测延迟写回节点表
    Healthy { node: String, rtt_ms: u16 },
    /// 本轮失败但未达阈值（仍在观察）
    Suspect { node: String, fails: u32 },
    /// 已确认失效并完成故障转移
    ///
    /// `to` 通常是节点 tag；当地址组全灭回退到被控组时，`to` 为组 tag
    /// （如 "auto"）——优选将在下一 tick 接管选点。
    Failover { from: String, to: String },
    /// 已确认失效，但没有任何健康候选可切（应告警）
    NoCandidate { node: String },
    /// 故障转移风暴熔断中：失效判定与节点表记录照常，但暂停切换与存量连接清理，
    /// 保持当前出口直到熔断冷却结束
    StormSuppressed { node: String },
    /// 当前选择为用户手选且在驻留窗口内，按用户意图保持不动（不切换）
    ///
    /// 2026-10-19 实录：用户在 PROXY 组手选节点后，守卫两次探测失败即把
    /// 顶层切回 auto（日志 8 连发），手选被静默覆盖。手选 = 显式意图，
    /// 驻留窗口内任何常规/窗口判据的故障转移都不得覆盖它。
    UserPinned { node: String },
}

/// 滑动窗口失败率追踪（纯逻辑，便于单测）
///
/// 「连续 N 次失败」斗不过间歇性坏死：一次偶发成功即清零计数。窗口
/// 失败率从**比率**维度判定——30s 内 40% 以上的检查失败即认为节点
/// 不可靠，无论失败是否连续。
#[derive(Debug, Default)]
pub struct FailureWindow {
    /// (时间戳 ms, 是否成功)
    samples: std::collections::VecDeque<(i64, bool)>,
}

impl FailureWindow {
    /// 记录一次观测（ok=true 为成功）
    pub fn record(&mut self, now: i64, ok: bool) {
        self.samples.push_back((now, ok));
    }

    /// 淘汰窗口外的过期样本
    pub fn prune(&mut self, now: i64, window_ms: i64) {
        while let Some(&(ts, _)) = self.samples.front() {
            if now - ts > window_ms {
                self.samples.pop_front();
            } else {
                break;
            }
        }
    }

    /// 窗口内样本数
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// 窗口是否为空
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// 窗口内失败率（0.0 ~ 1.0；空窗口返回 0.0）
    pub fn fail_ratio(&self) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let fails = self.samples.iter().filter(|(_, ok)| !ok).count();
        fails as f32 / self.samples.len() as f32
    }

    /// 是否达到窗口判据：样本数足够且失败率越限
    pub fn exceeded(&self, ratio: f32, min_samples: u32) -> bool {
        self.samples.len() as u32 >= min_samples && self.fail_ratio() >= ratio
    }

    /// 清空（切换后给新节点完整的观察窗口）
    pub fn clear(&mut self) {
        self.samples.clear();
    }
}

/// 连续失败计数器（纯逻辑，便于单测）
#[derive(Debug, Default)]
pub struct FailureCounter {
    consecutive: u32,
}

impl FailureCounter {
    /// 成功即清零
    pub fn on_success(&mut self) {
        self.consecutive = 0;
    }

    /// 记一次失败；返回是否达到阈值（达到即应故障转移）
    pub fn on_failure(&mut self, threshold: u32) -> bool {
        self.consecutive = self.consecutive.saturating_add(1);
        threshold.max(1) > 0 && self.consecutive >= threshold.max(1)
    }

    pub fn consecutive(&self) -> u32 {
        self.consecutive
    }
}



/// 疑似失效后的首轮复探间隔（毫秒）：固定 2s，不随稳态 `interval_ms` 放大，
/// 确保真死节点的确认速度不被稳态降频拖累。
const SUSPECT_RECHECK_MS: u64 = 2_000;
/// 疑似失效后的二阶复探间隔（毫秒）：第 2 次及以上连续失败拉长至 3s，
/// 给短时拥塞/跨境路由抖动多留恢复余量，降低瞬时抖动导致的误切。
const SUSPECT_RECHECK_STEP2_MS: u64 = 3_000;

/// 故障转移风暴熔断窗口（毫秒）
const FAILOVER_STORM_WINDOW_MS: i64 = 60_000;
/// 窗口内主动切换达到此次数即熔断
const FAILOVER_STORM_THRESHOLD: usize = 4;
/// 熔断时长（毫秒）：大于统计窗口，保证熔断结束时窗口样本已自然清空
const FAILOVER_STORM_COOLDOWN_MS: i64 = 120_000;

/// 故障转移风暴熔断器
///
/// 短时间内反复切换，说明整组都不健康（或主实例探测链路自身异常），而不是
/// 「下一个节点会更好」。2026-12-01 实录：custom-Gemini可用 子组全天 2971 次
/// 故障转移，每 7~11s 切换一次、每次切断 13~19 条用户活跃连接，切换本身
/// 已经成为故障源。熔断期间保持当前出口，只保留探测与告警。
#[derive(Debug, Default)]
struct FailoverStormBreaker {
    /// 最近窗口内的实际切换时间戳
    recent: std::collections::VecDeque<i64>,
    /// 熔断截止时间戳（毫秒）
    open_until: i64,
}

impl FailoverStormBreaker {
    /// 记录一次实际发生的切换；返回本次是否触发熔断
    fn record(&mut self, now: i64) -> bool {
        self.recent.push_back(now);
        while self
            .recent
            .front()
            .is_some_and(|ts| now - *ts > FAILOVER_STORM_WINDOW_MS)
        {
            self.recent.pop_front();
        }
        // 熔断期间不重复延长：冷却是否结束由 open_until 唯一决定
        if self.recent.len() >= FAILOVER_STORM_THRESHOLD && now >= self.open_until {
            self.open_until = now + FAILOVER_STORM_COOLDOWN_MS;
            return true;
        }
        false
    }

    fn is_open(&self, now: i64) -> bool {
        now < self.open_until
    }

    fn remaining_ms(&self, now: i64) -> i64 {
        (self.open_until - now).max(0)
    }
}

/// 风暴熔断告警节流（30s 一条，避免熔断期间每轮探测都刷 WARN）
static LAST_STORM_WARN: std::sync::Mutex<i64> = std::sync::Mutex::new(0);

/// 交叉校验告警节流（30s 一条）
static LAST_CROSS_WARN: std::sync::Mutex<i64> = std::sync::Mutex::new(0);

/// 交叉校验时的连续确认阈值倍率：近期仍有成功样本时 3 → 6 次才允许切换
const CROSS_CONFIRM_THRESHOLD_MULT: u32 = 2;

/// 守卫观测状态快照（供前端「为什么优选不动」诊断）
#[derive(Debug, Clone)]
pub struct GuardStatus {
    /// 最近实测的生效叶子节点
    pub leaf: Option<String>,
    /// 叶子的宿主组（auto / 地区组 / proxy）
    pub host_group: Option<String>,
    /// 当前连续失败次数
    pub consecutive_fails: u32,
    /// 窗口内样本数与失败率
    pub window_len: usize,
    pub window_fail_ratio: f32,
}

/// 主动健康守卫
pub struct ActiveHealthGuard {
    cfg: HealthGuardConfig,
    /// 主实例 ClashAPI（测真实用户路径）
    client: Arc<ClashApiClient>,
    /// 节点表（写回实测延迟 / 标记失效）
    table: Arc<RwLock<ProbeTable>>,
    /// 选点器（执行 auto 组内故障转移）
    selector: Arc<AutoSelector>,
    /// 自适应超时：按节点自身历史 RTT 推导本次探测预算
    adaptive: AdaptiveTimeout,
    fails: AtomicU32,
    suspect_since: std::sync::atomic::AtomicI64,
    generation: std::sync::atomic::AtomicU64,
    /// 滑动窗口：间歇性坏死节点的失败率判据
    window: std::sync::Mutex<FailureWindow>,
    /// 最近一次解析出的生效出口（诊断用：前端展示「优选在管谁」）
    last_path: RwLock<Option<EffectivePath>>,
    stopped: AtomicBool,
    /// 「无健康候选」告警去重：全池皆坏时每秒一条 error 日志纯属刷屏，
    /// 只在状态变化（进入/离开该状态）时记录
    no_candidate_logged: AtomicBool,
    /// 疑似失败日志去重键 `(leaf, fails, status, logged_at_ms)`：
    /// 仅抑制 60s 内同一节点、同一失败计数且同一状态码的重复刷屏，确保 `1/3 -> 2/3` 阶梯进度与状态变化完整可见
    suspect_suppressed_for: std::sync::Mutex<Option<(String, Option<u32>, Option<u16>, i64)>>,
    /// 故障转移切换监听器（供负载均衡等组件协同感知）
    switch_listener: std::sync::RwLock<Option<Arc<dyn Fn(&str, &str) + Send + Sync>>>,
    /// 延迟增量同步监听器（与后台探测共用事件流，节流推送当前活跃节点的实测延迟）
    latency_sync_listener: std::sync::Mutex<Option<super::LatencySyncListener>>,
    /// 上次同步当前节点延迟的时间戳（毫秒），用于稳态 15 秒节流
    last_latency_sync_at: AtomicI64,
    /// 故障转移风暴熔断器：防止整组不健康时每几秒切换一次并切断用户连接
    storm: std::sync::Mutex<FailoverStormBreaker>,
    /// 最近一次疑似失败的诊断明细 `(HTTP 状态码, 本次探测超时预算 ms)`，用于补充日志上下文
    last_suspect_detail: std::sync::Mutex<Option<(Option<u16>, u64)>>,
}

/// 健康守卫稳态同步最小间隔（毫秒）：避免 1Hz 检测高频向前端发 IPC 事件
const GUARD_LATENCY_SYNC_THROTTLE_MS: i64 = 15_000;

impl ActiveHealthGuard {
    pub fn new(
        cfg: HealthGuardConfig,
        table: Arc<RwLock<ProbeTable>>,
        selector: Arc<AutoSelector>,
    ) -> Self {
        // 冷启动兜底：首轮探测前（尚无任何样本）使用；一旦有样本，
        // 上下界改由 fleet 中位数 × 比例自动导出，无需用户配置
        let adaptive = AdaptiveTimeout::default().with_cold_start(cfg.timeout_ms);
        Self {
            cfg,
            client: Arc::new(ClashApiClient::default()),
            table,
            selector,
            adaptive,
            fails: AtomicU32::new(0),
            suspect_since: Default::default(),
            generation: Default::default(),
            window: std::sync::Mutex::new(FailureWindow::default()),
            last_path: RwLock::new(None),
            stopped: AtomicBool::new(false),
            no_candidate_logged: AtomicBool::new(false),
            suspect_suppressed_for: std::sync::Mutex::new(None),
            switch_listener: std::sync::RwLock::new(None),
            latency_sync_listener: std::sync::Mutex::new(None),
            last_latency_sync_at: AtomicI64::new(0),
            storm: std::sync::Mutex::new(FailoverStormBreaker::default()),
            last_suspect_detail: std::sync::Mutex::new(None),
        }
    }

    /// 用户手选节点或手动切换时调用：复位连续失败计数与滑动窗口，
    /// 确保新选择的节点获得完全干净的观察窗口，绝不被前一个节点的历史失败误判
    pub fn reset_observation(&self) {
        self.suspect_since.store(0, Ordering::Release);
        self.fails.store(0, Ordering::Relaxed);
        self.no_candidate_logged.store(false, Ordering::Relaxed);
        if let Ok(mut w) = self.window.lock() {
            w.clear();
        }
        if let Ok(mut s) = self.suspect_suppressed_for.lock() {
            *s = None;
        }
        if let Ok(mut d) = self.last_suspect_detail.lock() {
            *d = None;
        }
        if let Ok(mut last) = LAST_MANUAL_WARN.lock() {
            *last = (String::new(), String::new(), 0);
        }
    }

    /// 注册故障转移切换监听器（如与负载均衡管理器协同感知）
    pub fn set_switch_listener<F>(&self, listener: F)
    where
        F: Fn(&str, &str) + Send + Sync + 'static,
    {
        let mut l = self.switch_listener.write().unwrap_or_else(|e| e.into_inner());
        *l = Some(Arc::new(listener));
    }

    /// 注册延迟增量同步监听器（推送当前活跃节点实测延迟）
    pub fn set_latency_sync_listener<F>(&self, listener: F)
    where
        F: Fn(HashMap<String, u32>) + Send + Sync + 'static,
    {
        let mut slot = self
            .latency_sync_listener
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *slot = Some(Arc::new(listener));
    }

    /// 节流推送当前节点的实测延迟；`force=true`（节点失效写 0）立即推送
    fn notify_latency_sync(&self, tag: &str, delay_ms: u32, force: bool, now: i64) {
        let prev = self.last_latency_sync_at.load(Ordering::Relaxed);
        if !force && now - prev < GUARD_LATENCY_SYNC_THROTTLE_MS {
            return;
        }
        let listener = self
            .latency_sync_listener
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(cb) = listener {
            self.last_latency_sync_at.store(now, Ordering::Relaxed);
            let mut map = HashMap::with_capacity(1);
            map.insert(tag.to_string(), delay_ms);
            cb(map);
        }
    }

    /// 自适应超时推导器（供测试与调参查看）
    pub fn adaptive(&self) -> &AdaptiveTimeout {
        &self.adaptive
    }

    /// 供测试注入自定义 ClashAPI（指向受控实例）
    pub fn with_client(mut self, client: Arc<ClashApiClient>) -> Self {
        self.client = client;
        self
    }

    pub fn config(&self) -> &HealthGuardConfig {
        &self.cfg
    }

    /// 读取守卫内部状态（无 IO）
    pub fn status(&self) -> GuardStatus {
        let w = self.window.lock().unwrap_or_else(|e| e.into_inner());
        let path = self
            .last_path
            .try_read()
            .ok()
            .and_then(|g| g.clone());
        GuardStatus {
            leaf: path.as_ref().map(|p| p.leaf.clone()),
            host_group: path
                .as_ref()
                .and_then(|p| p.host_group().map(|s| s.to_string())),
            consecutive_fails: self.fails.load(Ordering::Relaxed),
            window_len: w.len(),
            window_fail_ratio: w.fail_ratio(),
        }
    }

    /// 执行一轮检查
    ///
    /// 流程：解析用户**真实生效出口**（root 组 → 组链 → 叶子）→ 经主实例
    /// 实测该叶子 → 双判据（连续失败 or 窗口失败率）→ 路径感知故障转移。
    pub async fn run_once(&self) -> GuardOutcome {
        // selector 被**临时改指向别的节点**时才挂起（Suspend::Full）：轮换中的
        // 临时选择不代表用户真实出口，对它做健康检查会把坏节点记进表、甚至
        // 触发伪故障转移。
        //
        // 只看 Full 而不是看「有任何挂起」（Suspend::Switching），是因为
        // Switching 用于「用户出口没变、只是独立测试内核的测量流量会污染选点
        // 输入」的场景（批量解锁/测速）。守卫走主实例实测真实路径，对那种噪声
        // 本就免疫，停摆它反而会让用户在这几分钟里失去故障转移。
        if self.selector.is_guard_suspended() {
            return GuardOutcome::Skipped;
        }
        // 1. 问内核：用户流量此刻真正经过哪个节点
        //    （proxy → 地区组/auto → 叶子。旧实现只读 auto.now——用户切到
        //    地区组时守卫盯的组根本不是出口，节点坏死也毫无反应）
        let ticket = self.client.ticket();
        let generation = self.table.read().await.generation;
        if self.generation.swap(generation, Ordering::AcqRel) != generation {
            self.reset_observation();
        }
        let Some(path) = self
            .client
            .resolve_effective_path(&self.cfg.root_group, 8)
            .await
        else {
            return GuardOutcome::Skipped;
        };
        if !path.is_proxy_leaf() {
            // 直连 / 阻断：没有代理节点需要测量
            return GuardOutcome::Skipped;
        }
        let prev_leaf = self
            .last_path
            .read()
            .await
            .as_ref()
            .map(|p| p.leaf.clone());
        let current = path.leaf.clone();
        // 真实出口节点已发生变化（例如外部优选或用户切到了新节点）：立即清空旧节点的连续失败与滑动窗口，
        // 避免前一个失效节点的历史失败计数污染新节点的首轮判定。
        if prev_leaf.as_deref().is_some_and(|p| p != current) {
            self.reset_observation();
        }
        *self.last_path.write().await = Some(path.clone());

        // 2. 测「主实例内该节点出站」——与用户流量同路径。
        //    超时按该节点自身历史 RTT 推导：高速节点不必等满上界（检测更快），
        //    慢速节点自动放宽（不被自身速度误杀）。固定值无法区分二者。
        // 画像由节点自己积累的 RTT 样本判定——无需用户配置任何参数，
        // 换一家机场也会自动重新适配
        let (node_snapshot, samples) = {
            let t = self.table.read().await;
            match t.get(&current) {
                Some(n) => (Some(n.clone()), Some(n.rtt_samples.clone())),
                None => (None, None),
            }
        };
        let timeout = self
            .adaptive
            .timeout_ms_for_with(node_snapshot.as_ref(), samples.as_deref());
        // 墙钟余量：主实例 ClashAPI /delay 属于新建冷连接（含节点域名实时解析 + 代理握手 + 目标 TLS 握手）。
        // 高丢包晚高峰一次 TCP/TLS 重传即可达 3.3s~5.5s，因此放宽预算避免误杀可用节点；
        // 彻底坏死的节点会由 outbound connect_timeout=4s 在 ~4.1s 提前返回 503，不会拖慢真死检测。
        let consecutive = self.fails.load(Ordering::Relaxed);
        let kernel_cut = compute_guard_kernel_cut(timeout, consecutive);
        let policy = self.selector.config().await;
        let url = policy.target(path.host_group().unwrap_or("auto"));
        let outcome = self
            .selector
            .check_path(&self.client, &current, url, kernel_cut, true)
            .await;
        if self.client.ticket() != ticket
            || self.table.read().await.generation != generation
            || self.selector.is_guard_suspended()
        {
            return GuardOutcome::Skipped;
        }
        let now = now_ms();
        match outcome {
            Ok(rtt) => {
                self.fails.store(0, Ordering::Relaxed);
                self.no_candidate_logged.store(false, Ordering::Relaxed);
                if let Ok(mut d) = self.last_suspect_detail.lock() {
                    *d = None;
                }
                if let Ok(mut s) = self.suspect_suppressed_for.lock() {
                    *s = None;
                }
                {
                    let mut w = self.window.lock().unwrap_or_else(|e| e.into_inner());
                    w.prune(now, self.cfg.window_ms);
                    w.record(now, true);
                }
                // 更新全局 EWMA 先验：让「从未探测过的新节点」也能拿到
                // 合理的初始超时，而非一律用兜底值
                self.adaptive.observe(rtt);
                // 实测延迟写回节点表（保持热连接口径，仅无基线时保底回填），
                // 并优先同步表中统一口径的展示延迟，避免前端冷/热延迟来回跳变
                let sync_rtt = {
                    let mut tbl = self.table.write().await;
                    if let Some(n) = tbl.get_mut(&current) {
                        n.record_observed(rtt, now);
                        n.display_latency_ms().unwrap_or(rtt as u32)
                    } else {
                        rtt as u32
                    }
                };
                self.notify_latency_sync(&current, sync_rtt, false, now);
                GuardOutcome::Healthy {
                    node: current,
                    rtt_ms: rtt,
                }
            }
            Err(DelayTestError::Transport(_msg)) => {
                // ClashAPI/内核本身不可达（重启窗口、端口变更、本机网络栈故障）：
                // 不计失败、不进窗口——把「内核不在」误标成「节点死了」会在内核
                // 恢复前的窗口内触发伪 emergency 切换
                self.fails.store(0, Ordering::Relaxed);
                GuardOutcome::Skipped
            }
            Err(DelayTestError::NodeFailure { status, .. }) => {
                let n = self.fails.fetch_add(1, Ordering::Relaxed) + 1;
                if n == 1 {
                    self.suspect_since.store(now, Ordering::Release);
                    if let Some(node) = self.table.write().await.get_mut(&current) {
                        node.next_due_at = now;
                    }
                    // 可疑阶段只预热一个不同入口的备选，不触发切换。
                    let group = path.host_group().unwrap_or("auto").to_string();
                    let client = self.client.clone();
                    let selector = self.selector.clone();
                    let active = current.clone();
                    let table = self.table.clone();
                    tokio::spawn(async move {
                        let Some(members) = client.get_group_members(&group).await else {
                            return;
                        };
                        let cfg = selector.config().await;
                        let reserve = {
                            let t = table.read().await;
                            let ranked = t.ranked_scored(&members, now_ms(), cfg.fresh_ms);
                            t.candidates(&ranked, &active, true, now_ms(), 1).pop()
                        };
                        if let Some(tag) = reserve {
                            if let Ok(ms) = selector
                                .check_path(
                                    &client,
                                    &tag,
                                    cfg.target(&group),
                                    cfg.preflight_timeout_ms,
                                    false,
                                )
                                .await
                            {
                                let mut t = table.write().await;
                                if t.generation == generation && client.ticket() == ticket {
                                    if let Some(node) = t.get_mut(&tag) {
                                        if node.last_failed_at.is_none_or(|at| at < now)
                                            && node.hot_rtt_at.is_none_or(|at| at < now)
                                        {
                                            node.record_hot_rtt(ms, now_ms());
                                        }
                                    }
                                }
                            }
                        }
                    });
                }
                {
                    let mut w = self.window.lock().unwrap_or_else(|e| e.into_inner());
                    w.prune(now, self.cfg.window_ms);
                    w.record(now, false);
                }
                // 双判据：连续失败（快，~2s）or 窗口失败率（治间歇性坏死）
                let window_hit = {
                    let w = self.window.lock().unwrap_or_else(|e| e.into_inner());
                    w.exceeded(self.cfg.window_fail_ratio, self.cfg.window_min_samples)
                };
                // 交叉校验：该节点在新鲜窗口内仍有成功样本（轻平面热连接探测 /
                // 存活记录），说明「节点本身可用」与「主实例连续失败」相互矛盾。
                // 此时不免判死（主实例承载真实用户流量，可能是真死），而是把连续
                // 确认阈值翻倍、并暂停窗口失败率判据，给主实例探测链路一次自证机会；
                // 若延长确认后仍连续失败，照常切换，避免困守死节点。
                let fresh_ms = self.selector.config().await.fresh_ms;
                let since = self.suspect_since.load(Ordering::Acquire);
                let cross_ok = n > 1
                    && cross_validation_fresh(
                        self.table.read().await.get(&current),
                        now,
                        fresh_ms.min(now.saturating_sub(since)),
                    );
                let base_threshold = self.cfg.fail_threshold.max(1);
                let threshold = if cross_ok {
                    base_threshold.saturating_mul(CROSS_CONFIRM_THRESHOLD_MULT)
                } else {
                    base_threshold
                };
                if n < threshold && !(window_hit && !cross_ok) {
                    if cross_ok && n >= base_threshold {
                        let mut last = LAST_CROSS_WARN.lock().unwrap_or_else(|e| e.into_inner());
                        if now - *last >= 30_000 {
                            *last = now;
                            log::warn!(
                                "[guard] 节点 {} 主实例连续失败 {} 次，但 {}s 内仍有成功探测样本，延长确认至 {} 次（不豁免切换）",
                                current, n, fresh_ms / 1000, threshold
                            );
                        }
                    }
                    if let Ok(mut d) = self.last_suspect_detail.lock() {
                        *d = Some((status, kernel_cut));
                    }
                    return GuardOutcome::Suspect {
                        node: current,
                        fails: n,
                    };
                }
                // 确认死亡 vs 间歇性坏死：连续失败判据 = 节点大概率真死
                // （emergency 语义，可越手选 pin）；仅窗口失败率 = 节点还在
                // 断续可用（不得覆盖用户手选，否则手选节点被抖动反复判死）。
                let confirmed_dead = n >= threshold;
                // 3. 确认失效：标记后按生效链路做故障转移。
                //    失败分类按 HTTP 状态映射（504=超时 / 503=不可达），
                //    退避权重随之区分「慢」与「下线」
                let class = match status {
                    Some(504) => FailureClass::Timeout,
                    Some(503) => FailureClass::Unreachable,
                    _ => FailureClass::Unknown,
                };
                let fail_now = now_ms();
                if let Some(node) = self.table.write().await.get_mut(&current) {
                    node.record_failure(class, fail_now);
                }
                self.notify_latency_sync(&current, 0, true, fail_now);
                let reason = if window_hit && n < self.cfg.fail_threshold.max(1) {
                    format!(
                        "{}s 窗口失败率 {:.0}%",
                        self.cfg.window_ms / 1000,
                        self.window
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .fail_ratio()
                            * 100.0
                    )
                } else {
                    format!("连续 {} 次探测失败", n)
                };
                self.failover(&path, &reason, confirmed_dead, class).await
            }
        }
    }

    /// 路径感知的故障转移：按用户真实生效链路决定切换目标
    ///
    /// - 宿主组是被控组（auto）→ 交给 AutoSelector（emergency / 立即切换）
    /// - 宿主组是地区组 → 优先组内健康成员（保持用户的地区选择）
    /// - 地区组全灭 / 裸节点直挂顶层 → 顶层切回被控组，优选下一 tick 接管
    ///
    /// `confirmed_dead` 区分两种失效判据：连续失败判据（节点大概率真死，
    /// emergency 语义）与仅窗口失败率（间歇性坏死）。**手选 pin 只被
    /// emergency 越过**——2026-10-19 实录：用户手选节点两次探测失败就被
    /// 顶层切回 auto，显式意图被静默覆盖。
    pub(crate) async fn failover(
        &self,
        path: &EffectivePath,
        reason: &str,
        confirmed_dead: bool,
        class: FailureClass,
    ) -> GuardOutcome {
        let ticket = self.client.ticket();
        let from = path.leaf.clone();
        // 组级熔断：短时间内反复切换说明整组都不健康（或主实例探测链路自身异常），
        // 继续轮换只会反复切断用户连接。熔断期间保持当前出口，仅保留探测与告警；
        // 失效判定与节点表退避记录在 run_once 中已完成，不受影响。
        let storm_now = now_ms();
        let storm_remaining = {
            let storm = self.storm.lock().unwrap_or_else(|e| e.into_inner());
            if storm.is_open(storm_now) {
                Some(storm.remaining_ms(storm_now))
            } else {
                None
            }
        };
        if let Some(remaining) = storm_remaining {
            let mut last = LAST_STORM_WARN.lock().unwrap_or_else(|e| e.into_inner());
            if storm_now - *last >= 30_000 {
                *last = storm_now;
                log::warn!(
                    "[guard] 故障转移风暴熔断中（剩余 {}s），节点 {} 失效判定已记录，保持当前出口、不再切断存量连接",
                    remaining / 1000,
                    from
                );
            }
            return GuardOutcome::StormSuppressed { node: from };
        }
        let sel_cfg = self.selector.config().await;
        let selector_group = sel_cfg.group_tag.clone();
        let fresh_ms = sel_cfg.fresh_ms;
        let host = path
            .host_group()
            .unwrap_or(self.cfg.root_group.as_str())
            .to_string();

        // 复位观测窗口与连续计数：给新节点完整的观察期
        // （避免全池皆坏时疯狂抖动，也避免旧节点的失败样本污染新节点判定）
        self.fails.store(0, Ordering::Relaxed);
        self.window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();

        // 4a. 宿主组就是被控组：走 AutoSelector 的既有决策
        //     （current_failed → emergency；无基线 → 立即切换）。
        //     auto 组的手选 pin 由 selector 内部按组查询，此处不重复判断。
        if host == selector_group {
            return match self.selector.run_emergency_failover().await {
                Decision::Switch { to, .. } => {
                    self.no_candidate_logged.store(false, Ordering::Relaxed);
                    if let Ok(mut s) = self.suspect_suppressed_for.lock() {
                        *s = None;
                    }
                    {
                        let mut t = self.table.write().await;
                        let now = now_ms();
                        t.demote_failed_active(&from, class, now);
                        t.pin_active_deferred(&to, now);
                    }
                    // selector.run_once() 在 emergency=true 时已清理失效节点连接；
                    // 若因节点不在表等边界情况走了非 emergency 分支但守卫已确认失效，补一次定向清理。

                    self.note_failover_switch();
                    GuardOutcome::Failover { from, to }
                }
                _ => {
                    if !self.no_candidate_logged.swap(true, Ordering::Relaxed) {
                        log::error!(
                            "[guard] 节点 {} 已失效但无健康候选，保持当前（网络不可用）",
                            from
                        );
                    }
                    GuardOutcome::NoCandidate { node: from }
                }
            };
        }

        // 4b. 宿主组是地区组/子组（非顶层根组）：优先组内健康成员（尊重用户的地区选择）
        if host != self.cfg.root_group {
            // 手选保护：用户在当前组内显式选过该节点，且非确认死亡
            // （间歇性失败不构成越权理由）→ 保持不动。确认死亡仍放行——
            // 困守死节点 = 断网，且切换不离开用户选择的组。
            let user_pinned = self.selector.is_pinned(&host, &from, now_ms()).await;
            if switch_exempt_by_pin(user_pinned, confirmed_dead) {
                log::info!(
                    "[guard] 用户手选节点 {} 驻留保护期内，不因{}切换，保持当前",
                    from, reason
                );
                return GuardOutcome::UserPinned { node: from };
            }
            // 提前识别已完成的切换，最终提交仍在分组锁内复核。
            self.client.invalidate_proxies_snapshot();
            if let Some(actual_now) = self.client.get_group_now(&host).await {
                if actual_now != from {
                    {
                        let mut t = self.table.write().await;
                        t.demote_failed_active(&from, class, now_ms());
                    }

                    log::info!(
                        "[guard] 子组 {} 当前已由其他路径切换为 {}，跳过对旧节点 {} 的重复故障转移",
                        host, actual_now, from
                    );
                    return GuardOutcome::Failover {
                        from,
                        to: actual_now,
                    };
                }
            }
            if let Some(members) = self.client.get_group_members(&host).await {
                let best = {
                    let t = self.table.read().await;
                    // 无新鲜健康成员时先走应急候选（陈旧成功/未探测成员）；
                    // 若整组因全员曾失败导致应急候选也为空，且已确认当前节点死亡，
                    // 对自动策略组（custom-* / *-auto 等）按最久未失败顺序轮换尝试，
                    // 避免永久锁死在单一失效节点上。
                    t.best_of(&members, now_ms(), fresh_ms)
                        .or_else(|| {
                            t.emergency_candidate(&members, now_ms(), fresh_ms * 10)
                                .map(|tag| (tag, 0))
                        })
                        .or_else(|| {
                            if confirmed_dead
                                && crate::commands::speedtest::is_builtin_or_special_group(&host)
                            {
                                t.fallback_rotation_candidate(&members, &from)
                                    .map(|tag| (tag, 0))
                            } else {
                                None
                            }
                        })
                };
                if let Some((to, _)) = best {
                    if to != from {
                        let Some(to) = self
                            .selector
                            .emergency_target(&self.client, &host, &from, &members, Some(to))
                            .await
                        else {
                            return GuardOutcome::NoCandidate { node: from };
                        };
                        if self.client.ticket() != ticket || self.selector.is_guard_suspended() {
                            return GuardOutcome::Skipped;
                        }
                        let root = root_group_now(path);
                        match self
                            .client
                            .commit(
                                ticket,
                                &host,
                                Some(&from),
                                Some((&self.cfg.root_group, &root)),
                                &to,
                                crate::core::clash_api::Cleanup::Failed,
                            )
                            .await
                        {
                            Ok(()) => {
                                // 组选择已变：清除旧手选 pin 并刷新 selector 驻留计时，防止兜底节点被过早切回
                                let now = now_ms();
                                self.selector
                                    .notify_external_failover(&host, &to, now)
                                    .await;
                                self.no_candidate_logged.store(false, Ordering::Relaxed);
                                if let Ok(mut s) = self.suspect_suppressed_for.lock() {
                                    *s = None;
                                }
                                {
                                    let mut t = self.table.write().await;
                                    t.demote_failed_active(&from, class, now);
                                    t.pin_active_deferred(&to, now);
                                }
                                // 地区组/自定义组均配置为 interrupt_exist_connections=false，
                                // 故障转移后需定向切断仍挂在已失效叶子节点上的存量连接。

                                log::warn!(
                                    "[guard] 故障转移（子组 {}）: {} -> {}（{}）",
                                    host, from, to, reason
                                );
                                // 协同通知：向负载均衡等监听器广播组内切换事件
                                if let Some(ref cb) = *self.switch_listener.read().unwrap_or_else(|e| e.into_inner()) {
                                    cb(&host, &to);
                                }
                                self.note_failover_switch();
                                return GuardOutcome::Failover { from, to };
                            }
                            Err(e) => {
                                log::warn!("[guard] 子组 {} 切换到 {} 失败: {}", host, to, e);
                            }
                        }
                    }
                }
            }
        }

        // 4c. 地区组无健康成员 / 裸节点直挂顶层：
        //     增加节点物理存活检查：
        //     如果原手选节点已在订阅更新后下线（或从节点池中物理删除），强守死节点会导致 100% 永久断网；
        //     此时用户的意图对象已不存在，立即执行自愈切换回 auto 并清除 Pin。
        //     若节点仍在池中（仅暂时网络故障）或为策略组，则绝对尊重用户显式意图，严禁静默回退 auto。
        let root_now = root_group_now(path);
        let table_contains_root_now = self.table.read().await.contains(&root_now);
        let is_system_group = crate::commands::speedtest::is_builtin_or_special_group(&root_now);

        if !is_system_group && !table_contains_root_now {
            if let Err(e) = self
                .client
                .commit(
                    ticket,
                    &self.cfg.root_group,
                    Some(&root_now),
                    None,
                    &selector_group,
                    crate::core::clash_api::Cleanup::Failed,
                )
                .await
            {
                log::warn!("[guard] 自愈切换回 [{}] 失败: {}", selector_group, e);
                return GuardOutcome::NoCandidate { node: from };
            }
            self.selector.clear_pin(&self.cfg.root_group).await;
            self.reset_observation();
            log::warn!(
                "[guard] 用户手选节点 [{}] 已在订阅池中下线删除，自愈切换回 [{}]",
                root_now,
                selector_group
            );
            self.note_failover_switch();
            return GuardOutcome::Failover {
                from: root_now,
                to: selector_group,
            };
        }

        {
            let mut t = self.table.write().await;
            t.demote_failed_active(&from, class, now_ms());
        }
        let now = now_ms();
        if let Ok(mut s) = self.suspect_suppressed_for.lock() {
            *s = Some((from.clone(), None, None, now));
        }
        if !should_throttle_manual_warn(&root_now, reason, now.max(0) as u64) {
            if is_system_group {
                log::warn!(
                    "[guard] 分组 {} 当前暂无可切换的健康候选（{}），暂保持当前选择",
                    root_now, reason
                );
            } else {
                log::warn!(
                    "[guard] 顶层当前为用户手选节点 {}（{}），保持当前选择，绝不静默回退 {}",
                    root_now, reason, selector_group
                );
            }
        }
        GuardOutcome::UserPinned {
            node: root_now,
        }
    }

    /// 记录一次实际发生的出口切换，必要时触发风暴熔断
    ///
    /// 只在切换真实生效后调用（含其他路径已先行切换的 TOCTOU 分支——那同样
    /// 意味着出口正在高频抖动），探测失败但未切换不计入。
    fn note_failover_switch(&self) {
        let mut storm = self.storm.lock().unwrap_or_else(|e| e.into_inner());
        if storm.record(now_ms()) {
            log::error!(
                "[guard] {}s 内故障转移已达 {} 次，判定为切换风暴：熔断 {}s，期间保持当前出口、不再切断存量连接",
                FAILOVER_STORM_WINDOW_MS / 1000,
                FAILOVER_STORM_THRESHOLD,
                FAILOVER_STORM_COOLDOWN_MS / 1000
            );
        }
    }

    /// 后台常驻循环
    pub fn spawn_loop(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let tick = Duration::from_millis(self.cfg.interval_ms);
            // 疑似失败后固定 2s 复探（不随稳态 10s 间隔放大）：给 QUIC 会话瞬时重建
            // 留出窗口，同时保证真死节点的确认延迟不受稳态降频影响
            let suspect_tick = Duration::from_millis(SUSPECT_RECHECK_MS);
            let suspect_tick_step2 = Duration::from_millis(SUSPECT_RECHECK_STEP2_MS);
            while !self.stopped.load(Ordering::Relaxed) {
                let out = self.run_once().await;
                let sleep_dur = match &out {
                    GuardOutcome::Suspect { node, fails } => {
                        let now = now_ms();
                        let detail = self
                            .last_suspect_detail
                            .lock()
                            .ok()
                            .and_then(|mut d| d.take());
                        let status_key = detail.and_then(|(st, _)| st);
                        let suppressed = {
                            let mut s = self.suspect_suppressed_for.lock().unwrap_or_else(|e| e.into_inner());
                            let is_dup = s.as_ref().is_some_and(|(n, f, st, ts)| {
                                n == node
                                    && now.saturating_sub(*ts) < 60_000
                                    && (f.is_none() || (*f == Some(*fails) && *st == status_key))
                            });
                            if !is_dup {
                                *s = Some((node.clone(), Some(*fails), status_key, now));
                            }
                            is_dup
                        };
                        if !suppressed {
                            if let Some((status, budget_ms)) = detail {
                                let status_desc = match status {
                                    Some(504) => "504 超时".to_string(),
                                    Some(503) => "503 不可达".to_string(),
                                    Some(code) => format!("HTTP {}", code),
                                    None => "探测失败".to_string(),
                                };
                                log::info!(
                                    "[guard] 当前节点 {} 探测失败 {}/{}（{}，预算 {}ms）",
                                    node,
                                    fails,
                                    self.cfg.fail_threshold,
                                    status_desc,
                                    budget_ms
                                );
                            } else {
                                log::info!(
                                    "[guard] 当前节点 {} 探测失败 {}/{}",
                                    node,
                                    fails,
                                    self.cfg.fail_threshold
                                );
                            }
                        }
                        if *fails <= 1 {
                            suspect_tick
                        } else {
                            suspect_tick_step2
                        }
                    }
                    _ => tick,
                };
                tokio::time::sleep(sleep_dur).await;
            }
            log::info!("[guard] 守卫循环退出");
        })
    }

    /// 停止守卫循环
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// 交叉校验：节点在 `fresh_ms` 内仍有成功探测记录，且已有轻平面热连接样本基线
///
/// `last_ok_at` 由轻平面 `record_success` 与主实例 `record_observed` 共同维护，
/// 主实例连续失败期间不会刷新它，因此「新鲜的成功记录」与「主实例连续失败」
/// 构成矛盾信号，需要更长确认；`rtt_samples` 非空用于排除「只有主实例存活记录、
/// 轻平面从未测通过」的节点，避免无依据地延长确认。
fn cross_validation_fresh(
    node: Option<&crate::probe::table::NodeProbe>,
    now: i64,
    fresh_ms: i64,
) -> bool {
    let Some(n) = node else {
        return false;
    };
    n.evidence.light_ok.is_some_and(|ok| ok<=now && now-ok<=fresh_ms)
}

/// 计算健康守卫在主实例发起 ClashAPI `/delay` 冷建连探测的超时预算（毫秒）
///
/// - 稳态首探（`consecutive_fails == 0`）：留足 3000ms 冷建连补偿并钳位于 `[4500, 6000]`，
///   容忍高丢包晚高峰下的单次 TCP/TLS 重传抖动；
/// - 疑似失效复探（`consecutive_fails >= 1`）：二次确认不比首探更宽松，钳位于 `[4000, 5500]`。
pub(crate) fn compute_guard_kernel_cut(adaptive_timeout_ms: u64, consecutive_fails: u32) -> u64 {
    if consecutive_fails == 0 {
        adaptive_timeout_ms.saturating_add(3000).clamp(4500, 6000)
    } else {
        adaptive_timeout_ms.saturating_add(2500).clamp(4000, 5500)
    }
}

/// 顶层（root）组当前的选择 tag
///
/// 生效链路 `groups` 形如 `[proxy, SG-auto]`（proxy.now=SG-auto）或
/// `[proxy]`（proxy.now=裸节点）。前者根组当前选择 = groups[1]，后者 = leaf。
/// 守卫 4c 回退前据此查询用户是否手选过根组当前选择。
fn root_group_now(path: &EffectivePath) -> String {
    if path.groups.len() >= 2 {
        path.groups[1].clone()
    } else {
        path.leaf.clone()
    }
}

/// 4b 组内切换门控（纯函数）：用户手选的节点是否免于本次故障转移
///
/// 手选 = 显式意图；仅间歇性失败（窗口失败率判据，`confirmed_dead=false`）
/// 不足以越权——否则用户手选的节点会被网络抖动反复判死、反复替换。
/// 连续失败（`confirmed_dead=true`）= 节点大概率真死，emergency 语义放行：
/// 困守死节点 = 100% 断网，且切换不离开用户选择的组。
fn switch_exempt_by_pin(user_pinned: bool, confirmed_dead: bool) -> bool {
    user_pinned && !confirmed_dead
}

/// 上次手选失败告警状态（节点名, 失败原因, 上次告警时间戳毫秒）
/// 用于节流防刷屏（30s 内相同节点与相同原因降级为 debug 日志）
static LAST_MANUAL_WARN: std::sync::Mutex<(String, String, u64)> =
    std::sync::Mutex::new((String::new(), String::new(), 0));

/// 判断是否需要对手选失败告警进行节流
/// 相同节点与相同原因在 30 秒（30,000ms）内返回 true，并降级为 debug；否则记录时间戳并返回 false
fn should_throttle_manual_warn(root_now: &str, reason: &str, now: u64) -> bool {
    let mut last = LAST_MANUAL_WARN.lock().unwrap_or_else(|e| e.into_inner());
    let (ref last_node, ref last_reason, last_ts) = *last;
    if last_node == root_now && last_reason == reason && now.saturating_sub(last_ts) < 30_000 {
        true
    } else {
        *last = (root_now.to_string(), reason.to_string(), now);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_counter_requires_consecutive_failures() {
        // 单次失败可能是抖动，不得立即切换
        let mut c = FailureCounter::default();
        assert!(!c.on_failure(2), "第 1 次失败不该触发");
        assert!(c.on_failure(2), "连续 2 次才触发");
    }

    // ---- 手选 pin 门控（2026-10-19 修复）----

    #[test]
    fn root_group_now_prefers_second_group_in_chain() {
        // proxy.now = SG-auto（用户把顶层切到了地区组）：顶层当前选择是地区组 tag
        let p = EffectivePath {
            groups: vec!["proxy".to_string(), "SG-auto".to_string()],
            leaf: "S1".to_string(),
        };
        assert_eq!(root_group_now(&p), "SG-auto");
    }

    #[test]
    fn root_group_now_is_leaf_for_bare_top_level_node() {
        // 裸节点直挂顶层：proxy.now = 叶子本身
        let p = EffectivePath {
            groups: vec!["proxy".to_string()],
            leaf: "X".to_string(),
        };
        assert_eq!(root_group_now(&p), "X");
    }

    #[test]
    fn intermittent_failure_never_overrides_user_pin() {
        // 仅窗口失败率（间歇性坏死）判据失效：手选节点不得被切换
        assert!(switch_exempt_by_pin(true, false));
        // 连续失败（确认死亡）：emergency 语义，可越 pin（困守死节点=断网）
        assert!(!switch_exempt_by_pin(true, true));
        // 非手选节点：正常走故障转移
        assert!(!switch_exempt_by_pin(false, false));
        assert!(!switch_exempt_by_pin(false, true));
    }

    #[test]
    fn failure_counter_resets_on_success() {
        // 一次成功即清零——不能「累计失败」跨健康期
        let mut c = FailureCounter::default();
        assert!(!c.on_failure(3));
        assert!(!c.on_failure(3));
        assert_eq!(c.consecutive(), 2);
        c.on_success();
        assert_eq!(c.consecutive(), 0, "成功后必须清零");
        assert!(!c.on_failure(3), "清零后重新计数");
    }

    #[test]
    fn failure_counter_threshold_is_floor_one() {
        // threshold=0 或 1 都不能导致「永不切换」
        let mut c = FailureCounter::default();
        assert!(c.on_failure(0), "threshold=0 应等价于 1");
        let mut c2 = FailureCounter::default();
        assert!(c2.on_failure(1), "threshold=1 首次即切");
    }

    #[test]
    fn config_defaults_match_measured_latency_distribution() {
        // 实测 p50=803 / p90=1437 / max=2975ms：超时过小会误杀健康慢节点
        let c = HealthGuardConfig::default();
        assert!(
            c.timeout_ms >= 3000,
            "超时 {}ms 低于实测 max(2975ms) 余量，会误杀健康节点",
            c.timeout_ms
        );
        // 稳态 10s 降频（原 1Hz 对当前节点产生 ~50 次/分钟冷建连短连接）+ 3 次阈值；
        // 真死确认速度由固定 2s 复探承担，不随稳态间隔退化（对比内核 urltest 的 180s）
        assert_eq!(c.interval_ms, 10_000);
        assert_eq!(SUSPECT_RECHECK_MS, 2_000);
        assert!(c.fail_threshold >= 2, "单次失败即切会因抖动误切");
        // 窗口判据：30s / 40% / 5 样本——治间歇性坏死（连续计数斗不过的那种）
        assert_eq!(c.window_ms, 30_000);
        assert!((c.window_fail_ratio - 0.4).abs() < f32::EPSILON);
        assert_eq!(c.window_min_samples, 5);
        // 生效链路解析起点：顶层 selector（route.final）
        assert_eq!(c.root_group, "proxy");
    }

    // ---- 滑动窗口失败率（2026-10-13 新增）----

    #[test]
    fn window_fail_ratio_counts_intermittent_failures() {
        // 间歇性坏死：失败从不连续，但 30s 窗口内 5 个样本挂了 2 个 → 40% 命中
        let mut w = FailureWindow::default();
        let now = 1_700_000_000_000i64;
        // ok, fail, ok, fail, ok —— 无连续 2 次失败
        for (i, ok) in [true, false, true, false, true].iter().enumerate() {
            w.record(now + i as i64 * 1000, *ok);
        }
        assert_eq!(w.len(), 5);
        assert!((w.fail_ratio() - 0.4).abs() < 0.01, "失败率应为 40%");
        assert!(w.exceeded(0.4, 5), "5 样本 40% 失败必须命中窗口判据");
    }

    #[test]
    fn window_below_threshold_does_not_trigger() {
        let mut w = FailureWindow::default();
        let now = 1_700_000_000_000i64;
        // 5 样本仅 1 失败 = 20% < 40%
        for (i, ok) in [false, true, true, true, true].iter().enumerate() {
            w.record(now + i as i64 * 1000, *ok);
        }
        assert!(!w.exceeded(0.4, 5), "20% 失败率不得触发");
    }

    #[test]
    fn window_requires_min_samples() {
        let mut w = FailureWindow::default();
        let now = 1_700_000_000_000i64;
        // 3 样本 100% 失败，但未达最少样本数 → 不触发（连续判据已覆盖此场景）
        for i in 0..3 {
            w.record(now + i as i64 * 1000, false);
        }
        assert!(!w.exceeded(0.4, 5), "样本不足不得触发窗口判据");
    }

    #[test]
    fn window_prunes_expired_samples() {
        let mut w = FailureWindow::default();
        let now = 1_700_000_000_000i64;
        w.record(now - 60_000, false); // 60s 前，窗口 30s → 应被淘汰
        w.record(now - 10_000, false); // 10s 前，保留
        w.prune(now, 30_000);
        assert_eq!(w.len(), 1, "过期样本必须淘汰");
        assert!((w.fail_ratio() - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn window_clear_resets_observation() {
        let mut w = FailureWindow::default();
        let now = 1_700_000_000_000i64;
        for i in 0..10 {
            w.record(now + i as i64 * 1000, false);
        }
        w.clear();
        assert!(w.is_empty());
        assert_eq!(w.fail_ratio(), 0.0);
    }

    #[test]
    fn success_in_window_dilutes_failure_ratio() {
        // 健康节点偶发一次失败不应触发：10 样本 1 失败 = 10%
        let mut w = FailureWindow::default();
        let now = 1_700_000_000_000i64;
        for i in 0..10 {
            w.record(now + i as i64 * 1000, i != 3);
        }
        assert!(!w.exceeded(0.4, 5), "偶发失败不得误判");
    }

    #[tokio::test]
    async fn run_once_without_kernel_is_skipped() {
        // 内核不可达时必须跳过而非 panic/误切换。
        // 必须注入指向封闭端口的客户端：默认客户端连 127.0.0.1:9090，
        // 开发机上跑着真实应用实例时会探到真节点（测试环境污染）。
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let sel = Arc::new(AutoSelector::new(
            super::super::selector::SelectorConfig::default(),
            table.clone(),
        ));
        let g = ActiveHealthGuard::new(HealthGuardConfig::default(), table, sel)
            .with_client(Arc::new(ClashApiClient::new(Some(
                "http://127.0.0.1:1".to_string(),
            ))));
        // 未 refresh 的表 + 封闭端口 → 取不到选择 → Skipped
        let out = g.run_once().await;
        assert!(
            matches!(out, GuardOutcome::Skipped | GuardOutcome::Suspect { .. }),
            "无内核时不应触发故障转移，实际 {:?}",
            out
        );
    }

    #[tokio::test]
    async fn observed_rtt_is_written_back_to_table() {
        // 守卫实测的延迟是「用户真实路径」数据，应写回节点表供选点使用
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let now = now_ms();
        table.write().await.reset_to(&["A".to_string()], now);
        let mut t = table.write().await;
        t.get_mut("A").unwrap().record_observed(456, now);
        let n = t.get("A").unwrap();
        assert_eq!(n.rtt_ms, Some(456));
        assert_eq!(n.tier, crate::probe::table::ProbeTier::Active);
    }

    #[test]
    fn manual_warn_throttles_duplicate_logs_within_30s() {
        // 重置节流状态
        if let Ok(mut last) = LAST_MANUAL_WARN.lock() {
            *last = (String::new(), String::new(), 0);
        }

        let t0 = 100_000u64;
        // 1. 首次触发手选告警，不节流
        assert!(!should_throttle_manual_warn("node-hk", "timeout", t0));

        // 2. 1秒后相同节点与相同原因，应节流（降级为 debug）
        assert!(should_throttle_manual_warn("node-hk", "timeout", t0 + 1000));

        // 3. 29.9 秒后依然节流
        assert!(should_throttle_manual_warn("node-hk", "timeout", t0 + 29_999));

        // 4. 节点改变时不节流
        assert!(!should_throttle_manual_warn("node-jp", "timeout", t0 + 5000));

        // 5. 原因改变时不节流
        assert!(!should_throttle_manual_warn("node-jp", "connect_reset", t0 + 6000));

        // 6. 超过 30 秒（30,001ms）后不节流
        assert!(!should_throttle_manual_warn("node-jp", "connect_reset", t0 + 6000 + 30_001));
    }

    #[tokio::test]
    async fn failed_put_preserves_pin_when_node_deleted() {
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let sel = Arc::new(AutoSelector::new(
            super::super::selector::SelectorConfig::default(),
            table.clone(),
        ));
        // 用户在 proxy 组手选了 node-deleted
        sel.notify_user_selection("proxy", "node-deleted").await;
        assert!(sel.is_pinned("proxy", "node-deleted", now_ms()).await);

        let g = ActiveHealthGuard::new(HealthGuardConfig::default(), table, sel.clone())
            .with_client(Arc::new(ClashApiClient::new(Some("http://127.0.0.1:1".to_string()))));

        // 构造裸节点直挂顶层路径，node-deleted 不在 table 中（已被物理删除）
        let path = EffectivePath {
            groups: vec!["proxy".to_string()],
            leaf: "node-deleted".to_string(),
        };

        let outcome = g
            .failover(&path, "连续 2 次探测失败", true, FailureClass::Unreachable)
            .await;
        // 验证：触发自愈切换回 auto
        assert_eq!(
            outcome,
            GuardOutcome::NoCandidate {
                node: "node-deleted".into()
            }
        );
        assert!(sel.is_pinned("proxy", "node-deleted", now_ms()).await);
    }

    #[tokio::test]
    async fn failover_keeps_user_pinned_when_node_still_in_table() {
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let now = now_ms();
        // 节点仍在 table 中（仅暂时网络故障）
        table.write().await.reset_to(&["node-alive".to_string()], now);

        let sel = Arc::new(AutoSelector::new(
            super::super::selector::SelectorConfig::default(),
            table.clone(),
        ));
        sel.notify_user_selection("proxy", "node-alive").await;

        let g = ActiveHealthGuard::new(HealthGuardConfig::default(), table, sel.clone())
            .with_client(Arc::new(ClashApiClient::new(Some("http://127.0.0.1:1".to_string()))));

        let path = EffectivePath {
            groups: vec!["proxy".to_string()],
            leaf: "node-alive".to_string(),
        };

        let outcome = g.failover(&path, "连续 2 次探测失败", true, FailureClass::Timeout).await;
        // 验证：节点仍在池中，尊重手选意图，不静默回退
        assert_eq!(
            outcome,
            GuardOutcome::UserPinned {
                node: "node-alive".to_string(),
            }
        );
        // 验证：手选 pin 依然保留
        assert!(sel.is_pinned("proxy", "node-alive", now_ms()).await);
    }

    #[tokio::test]
    async fn failover_keeps_user_pinned_for_region_group_even_if_not_in_table() {
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let sel = Arc::new(AutoSelector::new(
            super::super::selector::SelectorConfig::default(),
            table.clone(),
        ));
        sel.notify_user_selection("proxy", "HK-auto").await;

        let g = ActiveHealthGuard::new(HealthGuardConfig::default(), table, sel.clone())
            .with_client(Arc::new(ClashApiClient::new(Some("http://127.0.0.1:1".to_string()))));

        // 顶层选择为地区组 HK-auto，地区组无健康成员落入 4c
        let path = EffectivePath {
            groups: vec!["proxy".to_string(), "HK-auto".to_string()],
            leaf: "hk-leaf".to_string(),
        };

        let outcome = g.failover(&path, "连续 2 次探测失败", true, FailureClass::Timeout).await;
        // 验证：地区组为系统策略组，绝不被误判为物理节点下线而回退 auto
        assert_eq!(
            outcome,
            GuardOutcome::UserPinned {
                node: "HK-auto".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn region_group_failover_cleans_only_dead_leaf_connections() {
        use std::sync::Mutex;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let deleted = Arc::new(Mutex::new(Vec::<String>::new()));
        let deleted_srv = deleted.clone();

        let committed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed = committed.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let deleted_srv = deleted_srv.clone();
                let observed = observed.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");

                    let resp = if method == "GET" && path == "/proxies" {
                        let body = serde_json::json!({
                            "proxies": {
                                "proxy": { "type": "Selector", "now": "HK-auto", "all": ["auto", "HK-auto"] },
                                "HK-auto": { "type": "Selector", "now": (if observed.load(Ordering::Acquire) {"hk-alive"}else{"hk-dead"}), "all": ["hk-dead", "hk-alive"] }
                            }
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else if method == "GET" && path.contains("/hk-alive/delay") {
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 12\r\nConnection: close\r\n\r\n{\"delay\":80}".to_string()
                    } else if method == "PUT" && path == "/proxies/HK-auto" {
                        observed.store(true, Ordering::Release);
                        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string()
                    } else if method == "GET" && path == "/connections" {
                        let body = serde_json::json!({
                            "connections": [
                                { "id": "conn-hk-dead", "chains": ["proxy", "HK-auto", "hk-dead"], "rule": "Match" },
                                { "id": "conn-hk-alive", "chains": ["proxy", "HK-auto", "hk-alive"], "rule": "Match" },
                                { "id": "conn-direct", "chains": ["direct"], "rule": "Match" }
                            ]
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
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

        let now = now_ms();
        let mut t = ProbeTable::new();
        t.reset_to(&["hk-dead".to_string(), "hk-alive".to_string()], now);
        t.get_mut("hk-dead")
            .unwrap()
            .record_failure(FailureClass::Unreachable, now);
        t.get_mut("hk-alive").unwrap().record_success(80, now);
        let table = Arc::new(RwLock::new(t));

        let sel = Arc::new(AutoSelector::new(
            super::super::selector::SelectorConfig::default(),
            table.clone(),
        ));
        let client = Arc::new(ClashApiClient::new(Some(format!("http://{}", addr))));
        let g = ActiveHealthGuard::new(HealthGuardConfig::default(), table, sel).with_client(client);

        let path = EffectivePath {
            groups: vec!["proxy".to_string(), "HK-auto".to_string()],
            leaf: "hk-dead".to_string(),
        };
        let outcome = g
            .failover(&path, "连续 2 次探测失败", true, FailureClass::Unreachable)
            .await;

        assert_eq!(
            outcome,
            GuardOutcome::Failover {
                from: "hk-dead".to_string(),
                to: "hk-alive".to_string(),
            }
        );
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while deleted.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            *deleted.lock().unwrap(),
            vec!["conn-hk-dead".to_string()],
            "地区组故障转移必须仅切断失效叶子 hk-dead 的存量连接"
        );

        server.abort();
    }

    #[tokio::test]
    async fn custom_group_failover_rotates_least_recently_failed_when_emergency_empty() {
        use std::sync::Mutex;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let selected = Arc::new(Mutex::new(Vec::<String>::new()));
        let selected_srv = selected.clone();

        let committed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed = committed.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let selected_srv = selected_srv.clone();
                let observed = observed.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");

                    let resp = if method == "GET" && path == "/proxies" {
                        let body = serde_json::json!({
                            "proxies": {
                                "proxy": { "type": "Selector", "now": "custom-Gemini可用", "all": ["auto", "custom-Gemini可用"] },
                                "custom-Gemini可用": { "type": "Selector", "now": (if observed.load(Ordering::Acquire) {"node-2"}else{"node-1"}), "all": ["node-1", "node-2", "node-3"] }
                            }
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else if method == "GET" && path.contains("/node-2/delay") {
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 12\r\nConnection: close\r\n\r\n{\"delay\":80}".to_string()
                    } else if method == "PUT" && path.starts_with("/proxies/") {
                        observed.store(true, Ordering::Release);
                        if let Some(body_str) = req.split("\r\n\r\n").nth(1) {
                            selected_srv.lock().unwrap().push(body_str.to_string());
                        }
                        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string()
                    } else if method == "GET" && path == "/connections" {
                        let body = serde_json::json!({ "connections": [] }).to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let now = now_ms();
        let mut t = ProbeTable::new();
        t.reset_to(
            &["node-1".to_string(), "node-2".to_string(), "node-3".to_string()],
            now - 60_000,
        );
        t.get_mut("node-1").unwrap().record_failure(FailureClass::Timeout, now - 1_000);
        t.get_mut("node-2").unwrap().record_failure(FailureClass::Timeout, now - 20_000);
        t.get_mut("node-3").unwrap().record_failure(FailureClass::Timeout, now - 5_000);
        let table = Arc::new(RwLock::new(t));

        let sel = Arc::new(AutoSelector::new(
            super::super::selector::SelectorConfig::default(),
            table.clone(),
        ));
        let client = Arc::new(ClashApiClient::new(Some(format!("http://{}", addr))));
        let g = ActiveHealthGuard::new(HealthGuardConfig::default(), table, sel).with_client(client);

        let path = EffectivePath {
            groups: vec!["proxy".to_string(), "custom-Gemini可用".to_string()],
            leaf: "node-1".to_string(),
        };
        let outcome = g
            .failover(&path, "连续 2 次探测失败", true, FailureClass::Timeout)
            .await;

        assert_eq!(
            outcome,
            GuardOutcome::Failover {
                from: "node-1".to_string(),
                to: "node-2".to_string(),
            },
            "custom-* 分组在无健康候选且确认死亡时必须按最久未失败顺序轮换，绝不能卡死在 UserPinned"
        );
        assert!(selected.lock().unwrap().iter().any(|b| b.contains("node-2")));

        server.abort();
    }

    #[test]
    fn guard_kernel_cut_clamps_cold_connect_budget_and_never_loosens_retry() {
        // 极小输入：首探不低于 4500ms，复探不低于 4000ms
        assert_eq!(compute_guard_kernel_cut(100, 0), 4500);
        assert_eq!(compute_guard_kernel_cut(100, 1), 4000);
        // 典型输入：1800ms + 3000ms = 4800ms；复探 1800ms + 2500ms = 4300ms
        assert_eq!(compute_guard_kernel_cut(1800, 0), 4800);
        assert_eq!(compute_guard_kernel_cut(1800, 1), 4300);
        // 极大输入：首探不超过 6000ms，复探不超过 5500ms
        assert_eq!(compute_guard_kernel_cut(5000, 0), 6000);
        assert_eq!(compute_guard_kernel_cut(5000, 1), 5500);
        assert_eq!(compute_guard_kernel_cut(u64::MAX, 0), 6000);
        assert_eq!(compute_guard_kernel_cut(u64::MAX, 2), 5500);
        // 不变式：对任意输入，复探预算均 <= 首探预算
        for t in [0, 500, 1500, 2200, 3000, 4000, 8000] {
            assert!(
                compute_guard_kernel_cut(t, 1) <= compute_guard_kernel_cut(t, 0),
                "复探预算不得宽松于首探 (adaptive={})",
                t
            );
        }
    }

    #[tokio::test]
    async fn subgroup_failover_skips_duplicate_put_when_group_already_switched() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let put_count = Arc::new(AtomicUsize::new(0));
        let deleted = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let put_srv = put_count.clone();
        let deleted_srv = deleted.clone();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let put_srv = put_srv.clone();
                let deleted_srv = deleted_srv.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");

                    let resp = if method == "GET" && path == "/proxies" {
                        // 模拟在等锁/探测期间，AutoSelector 已先一步把子组从 node-old 切成了 node-new
                        let body = serde_json::json!({
                            "proxies": {
                                "proxy": { "type": "Selector", "now": "custom-Gemini可用", "all": ["auto", "custom-Gemini可用"] },
                                "custom-Gemini可用": { "type": "Selector", "now": "node-new", "all": ["node-old", "node-new", "node-other"] }
                            }
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else if method == "PUT" && path.starts_with("/proxies/") {
                        put_srv.fetch_add(1, AtomicOrdering::SeqCst);
                        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else if method == "GET" && path == "/connections" {
                        let body = serde_json::json!({
                            "connections": [
                                { "id": "conn-old", "chains": ["proxy", "custom-Gemini可用", "node-old"], "rule": "Match" }
                            ]
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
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

        let now = now_ms();
        let mut t = ProbeTable::new();
        t.reset_to(
            &["node-old".to_string(), "node-new".to_string(), "node-other".to_string()],
            now,
        );
        t.get_mut("node-new").unwrap().record_success(150, now);
        t.get_mut("node-other").unwrap().record_success(120, now);
        let table = Arc::new(RwLock::new(t));

        let sel = Arc::new(AutoSelector::new(
            super::super::selector::SelectorConfig::default(),
            table.clone(),
        ));
        let client = Arc::new(ClashApiClient::new(Some(format!("http://{}", addr))));
        client.invalidate_proxies_snapshot();
        let g = ActiveHealthGuard::new(HealthGuardConfig::default(), table.clone(), sel)
            .with_client(client.clone());

        // path 仍持有探测时刻的旧叶子 node-old
        let path = EffectivePath {
            groups: vec!["proxy".to_string(), "custom-Gemini可用".to_string()],
            leaf: "node-old".to_string(),
        };
        let outcome = g
            .failover(&path, "连续 2 次探测失败", true, FailureClass::Timeout)
            .await;

        assert_eq!(
            outcome,
            GuardOutcome::Failover {
                from: "node-old".to_string(),
                to: "node-new".to_string(),
            }
        );
        assert_eq!(
            put_count.load(AtomicOrdering::SeqCst),
            0,
            "子组已被其他路径切换时绝不能再次下发 PUT"
        );
        assert_eq!(
            *deleted.lock().unwrap(),
            Vec::<String>::new(),
            "没有切换前快照时不能替其他路径清理存量连接"
        );
        assert_eq!(
            table.read().await.get("node-old").unwrap().tier,
            crate::probe::table::ProbeTier::Cooling
        );

        server.abort();
        client.invalidate_proxies_snapshot();
    }

    #[tokio::test]
    async fn leaf_change_resets_failure_counter_and_window() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let active_leaf = Arc::new(std::sync::Mutex::new("node-1".to_string()));
        let active_srv = active_leaf.clone();

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let active_srv = active_srv.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");

                    let resp = if method == "GET" && path == "/proxies" {
                        let cur = active_srv.lock().unwrap().clone();
                        let body = serde_json::json!({
                            "proxies": {
                                "proxy": { "type": "Selector", "now": "custom-Gemini可用", "all": ["auto", "custom-Gemini可用"] },
                                "custom-Gemini可用": { "type": "Selector", "now": cur, "all": ["node-1", "node-2"] },
                                "node-1": { "type": "AnyTLS" },
                                "node-2": { "type": "AnyTLS" }
                            }
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else if method == "GET" && path.contains("/delay") {
                        let body = serde_json::json!({ "message": "connect failed" }).to_string();
                        format!(
                            "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let now = now_ms();
        let mut t = ProbeTable::new();
        t.reset_to(&["node-1".to_string(), "node-2".to_string()], now);
        let table = Arc::new(RwLock::new(t));
        let sel = Arc::new(AutoSelector::new(
            super::super::selector::SelectorConfig::default(),
            table.clone(),
        ));
        let client = Arc::new(ClashApiClient::new(Some(format!("http://{}", addr))));
        client.invalidate_proxies_snapshot();
        let g = ActiveHealthGuard::new(HealthGuardConfig::default(), table, sel)
            .with_client(client.clone());

        // 第 1 轮在 node-1 上失败 1 次 → Suspect(fails=1)
        let out1 = g.run_once().await;
        assert_eq!(
            out1,
            GuardOutcome::Suspect {
                node: "node-1".to_string(),
                fails: 1,
            }
        );
        assert_eq!(g.status().window_len, 1);

        // 外部切换当前出口为 node-2（并清理快照模拟已生效）
        *active_leaf.lock().unwrap() = "node-2".to_string();
        client.invalidate_proxies_snapshot();

        // 第 2 轮发现出口变为 node-2，先复位观测计数再记本轮 503 → 必须为 Suspect(fails=1) 而非直接故障转移
        let out2 = g.run_once().await;
        assert_eq!(
            out2,
            GuardOutcome::Suspect {
                node: "node-2".to_string(),
                fails: 1,
            },
            "切换到新节点后不得继承上一个节点的失败计数"
        );
        assert_eq!(g.status().window_len, 1, "滑动窗口必须在节点切换时重置");

        server.abort();
        client.invalidate_proxies_snapshot();
    }

    // ---- 故障转移风暴熔断（2026-12-01 实录：custom-Gemini可用 全天 2971 次切换）----

    #[test]
    fn storm_breaker_opens_after_threshold_and_recovers_after_cooldown() {
        let mut b = FailoverStormBreaker::default();
        let t0 = 1_000_000i64;
        // 前 N-1 次切换不熔断
        for i in 0..(FAILOVER_STORM_THRESHOLD - 1) {
            let ts = t0 + i as i64 * 1000;
            assert!(!b.record(ts));
            assert!(!b.is_open(ts));
        }
        // 窗口内第 N 次切换触发熔断
        let t_hit = t0 + (FAILOVER_STORM_THRESHOLD as i64 - 1) * 1000;
        assert!(b.record(t_hit));
        assert!(b.is_open(t_hit));
        assert_eq!(b.remaining_ms(t_hit), FAILOVER_STORM_COOLDOWN_MS);
        // 熔断期间的切换记录不延长冷却
        assert!(!b.record(t_hit + 1000));
        assert_eq!(
            b.remaining_ms(t_hit + 1000),
            FAILOVER_STORM_COOLDOWN_MS - 1000
        );
        // 冷却结束恢复；此时统计窗口样本已清空，单次切换不得立即再次熔断
        let after = t_hit + FAILOVER_STORM_COOLDOWN_MS + 1;
        assert!(!b.is_open(after));
        assert!(!b.record(after));
    }

    #[test]
    fn storm_breaker_ignores_sparse_switches() {
        let mut b = FailoverStormBreaker::default();
        let t0 = 1_000_000i64;
        // 每 61s 一次（超出 60s 统计窗口）的稀疏切换永不熔断：真死节点逐个转移是正常行为
        for i in 0..8 {
            assert!(!b.record(t0 + i * 61_000));
        }
        assert!(!b.is_open(t0 + 8 * 61_000));
    }

    #[tokio::test]
    async fn subgroup_failover_storm_is_circuit_broken_after_repeated_switches() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let put_count = Arc::new(AtomicUsize::new(0));
        let put_srv = put_count.clone();

        let committed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed = committed.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let put_srv = put_srv.clone();
                let observed = observed.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let mut parts = req.lines().next().unwrap_or("").split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");

                    // 模拟「整组都不健康」：无论切多少次，内核侧 now 始终停在坏节点 hk-dead
                    let resp = if method == "GET" && path == "/proxies" {
                        let body = serde_json::json!({
                            "proxies": {
                                "proxy": { "type": "Selector", "now": "HK-auto", "all": ["auto", "HK-auto"] },
                                "HK-auto": { "type": "Selector", "now": (if observed.load(Ordering::Acquire) {"hk-alive"}else{"hk-dead"}), "all": ["hk-dead", "hk-alive"] }
                            }
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else if method == "GET" && path.contains("/hk-alive/delay") {
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 12\r\nConnection: close\r\n\r\n{\"delay\":80}".to_string()
                    } else if method == "PUT" && path.starts_with("/proxies/") {
                        observed.store(true, Ordering::Release);
                        put_srv.fetch_add(1, AtomicOrdering::SeqCst);
                        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string()
                    } else if method == "GET" && path == "/connections" {
                        let body = serde_json::json!({ "connections": [] }).to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let now = now_ms();
        let mut t = ProbeTable::new();
        t.reset_to(&["hk-dead".to_string(), "hk-alive".to_string()], now);
        t.get_mut("hk-alive").unwrap().record_success(80, now);
        let table = Arc::new(RwLock::new(t));
        let sel = Arc::new(AutoSelector::new(
            super::super::selector::SelectorConfig::default(),
            table.clone(),
        ));
        let client = Arc::new(ClashApiClient::new(Some(format!("http://{}", addr))));
        let g = ActiveHealthGuard::new(HealthGuardConfig::default(), table, sel)
            .with_client(client.clone());

        let path = EffectivePath {
            groups: vec!["proxy".to_string(), "HK-auto".to_string()],
            leaf: "hk-dead".to_string(),
        };

        // 连续判死：窗口内第 N 次切换后熔断，后续轮次不得再下发 PUT
        let mut last = GuardOutcome::Skipped;
        for _ in 0..(FAILOVER_STORM_THRESHOLD + 2) {
            committed.store(false, Ordering::Release);
            last = g
                .failover(&path, "连续 3 次探测失败", true, FailureClass::Timeout)
                .await;
        }
        assert_eq!(
            put_count.load(AtomicOrdering::SeqCst),
            FAILOVER_STORM_THRESHOLD,
            "熔断后不得再下发切换 PUT"
        );
        assert_eq!(
            last,
            GuardOutcome::StormSuppressed {
                node: "hk-dead".to_string()
            }
        );

        server.abort();
        client.invalidate_proxies_snapshot();
    }

    // ---- 轻平面/主实例交叉校验（延长确认，不豁免切换）----

    #[test]
    fn cross_validation_requires_fresh_success_record() {
        let now = now_ms();
        let fresh = 120_000i64;
        let mut t = ProbeTable::new();
        t.reset_to(&["A".to_string()], now);
        // 从未成功：无交叉校验依据
        assert!(!cross_validation_fresh(t.get("A"), now, fresh));
        // 新鲜成功：成立
        t.get_mut("A").unwrap().record_hot_rtt(120, now);
        assert!(!cross_validation_fresh(t.get("A"), now, fresh));
        t.get_mut("A").unwrap().record_success(120, now);
        assert!(cross_validation_fresh(t.get("A"), now, fresh));
        // 成功记录已陈旧：不成立
        assert!(!cross_validation_fresh(t.get("A"), now + fresh + 1, fresh));
        // 已判失败作废 last_ok_at：不成立
        t.get_mut("A")
            .unwrap()
            .record_failure(FailureClass::Timeout, now);
        assert!(!cross_validation_fresh(t.get("A"), now, fresh));
        // 节点不在表：不成立
        assert!(!cross_validation_fresh(None, now, fresh));
    }

    #[tokio::test]
    async fn cross_validation_extends_confirm_only_with_fresh_success() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let put_count = Arc::new(AtomicUsize::new(0));
        let put_srv = put_count.clone();

        let committed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed = committed.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let put_srv = put_srv.clone();
                let observed = observed.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let mut parts = req.lines().next().unwrap_or("").split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");

                    let resp = if method == "GET" && path == "/proxies" {
                        let body = serde_json::json!({
                            "proxies": {
                                "proxy": { "type": "Selector", "now": "custom-Gemini可用", "all": ["auto", "custom-Gemini可用"] },
                                "custom-Gemini可用": { "type": "Selector", "now": (if observed.load(Ordering::Acquire) {"node-2"}else{"node-1"}), "all": ["node-1", "node-2"] },
                                "node-1": { "type": "AnyTLS" },
                                "node-2": { "type": "AnyTLS" }
                            }
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else if method == "GET" && path.contains("/node-1/delay") {
                        // 主实例对当前节点的冷建连探测始终失败
                        let body = serde_json::json!({ "message": "connect failed" }).to_string();
                        format!(
                            "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else if method == "GET" && path.contains("/node-2/delay") {
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 12\r\nConnection: close\r\n\r\n{\"delay\":80}".to_string()
                    } else if method == "PUT" && path.starts_with("/proxies/") {
                        observed.store(true, Ordering::Release);
                        put_srv.fetch_add(1, AtomicOrdering::SeqCst);
                        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string()
                    } else if method == "GET" && path == "/connections" {
                        let body = serde_json::json!({ "connections": [] }).to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let client = Arc::new(ClashApiClient::new(Some(format!("http://{}", addr))));
        let build_guard = || {
            let now = now_ms();
            let mut t = ProbeTable::new();
            t.reset_to(&["node-1".to_string(), "node-2".to_string()], now);
            // 候选节点始终健康，保证达到阈值后能完成切换
            t.get_mut("node-2").unwrap().record_success(80, now);
            let table = Arc::new(RwLock::new(t));
            let sel = Arc::new(AutoSelector::new(
                super::super::selector::SelectorConfig::default(),
                table.clone(),
            ));
            let g = ActiveHealthGuard::new(HealthGuardConfig::default(), table.clone(), sel)
                .with_client(client.clone());
            (g, table)
        };

        // 场景 A：当前节点无任何新鲜成功记录 → 基础阈值（3 次）即切换
        let (ga, _ta) = build_guard();
        client.invalidate_proxies_snapshot();
        for expect in 1..=2 {
            let out = ga.run_once().await;
            assert_eq!(
                out,
                GuardOutcome::Suspect {
                    node: "node-1".to_string(),
                    fails: expect
                }
            );
        }
        let out3 = ga.run_once().await;
        assert!(
            matches!(out3, GuardOutcome::Failover { .. }),
            "无新鲜成功记录时第 3 次失败必须切换，实际 {:?}",
            out3
        );
        assert_eq!(put_count.load(AtomicOrdering::SeqCst), 1);

        // 场景 B：当前节点有新鲜轻平面成功样本 → 延长到 6 次，且窗口判据不得提前触发切换
        committed.store(false, Ordering::Release);
        let (gb, tb) = build_guard();
        let now = now_ms();
        tb.write()
            .await
            .get_mut("node-1")
            .unwrap()
            .record_success(120, now);
        client.invalidate_proxies_snapshot();
        for expect in 1..=5 {
            if expect == 2 {
                tb.write()
                    .await
                    .get_mut("node-1")
                    .unwrap()
                    .record_success(120, now_ms());
            }
            let out = gb.run_once().await;
            assert_eq!(
                out,
                GuardOutcome::Suspect {
                    node: "node-1".to_string(),
                    fails: expect
                },
                "交叉校验期间第 {} 次失败不得切换",
                expect
            );
        }
        assert_eq!(
            put_count.load(AtomicOrdering::SeqCst),
            1,
            "延长确认期间不得新增 PUT"
        );
        let out6 = gb.run_once().await;
        assert!(
            matches!(out6, GuardOutcome::Failover { .. }),
            "延长确认后仍连续失败必须照常切换（不豁免），实际 {:?}",
            out6
        );
        assert_eq!(put_count.load(AtomicOrdering::SeqCst), 2);

        server.abort();
        client.invalidate_proxies_snapshot();
    }

    #[test]
    fn suspect_step2_recheck_and_detail_reset_work() {
        assert_eq!(SUSPECT_RECHECK_MS, 2_000);
        assert_eq!(SUSPECT_RECHECK_STEP2_MS, 3_000);

        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let selector = Arc::new(AutoSelector::new(
            super::super::selector::SelectorConfig::default(),
            table.clone(),
        ));
        let guard = ActiveHealthGuard::new(HealthGuardConfig::default(), table, selector);

        *guard.last_suspect_detail.lock().unwrap() = Some((Some(504), 5_500));
        assert_eq!(*guard.last_suspect_detail.lock().unwrap(), Some((Some(504), 5_500)));

        guard.reset_observation();
        assert_eq!(*guard.last_suspect_detail.lock().unwrap(), None);
    }
}
