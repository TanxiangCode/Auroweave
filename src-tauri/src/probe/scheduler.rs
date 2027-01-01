/// 探测调度器 —— 在常驻 test-core 上跑分层/抖动/退避的探测循环
/// 作者: TanXiang
///
/// 关键约束：**探测流量绝不经过主实例**。旧架构下 805 次探测挤在 180s 边界的
/// 瞬间、经主实例出站发出，实测导致用户真实请求 15.2s 超时（338 次）。本调度器
/// 把探测放到独立进程的专属端口上，实测 64 并发探测期间主实例 mixed 端口
/// 响应 112ms。
///
/// 生命周期：应用启动时 refresh 一次，订阅刷新时再次 refresh（指纹未变则零
/// 重启），退出时随进程树回收。
use super::table::{FailureClass, ProbeTable};
use crate::core::test_core::{PlanePorts, TestCoreManager, PROBE_PLANE_MAX_NODES, PROBE_PLANE_PORT_BASE};
use crate::core::parser::ParsedOutbound;
use log::info;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, OnceCell, RwLock};

/// 分级挂起的持有句柄（选点器可能尚未挂载，故内部是可选的）
#[must_use = "句柄一 drop 就解除挂起，立刻丢弃等于没有挂起"]
pub struct SuspendHandle {
    /// 只写不读：它的存在就是为了 drop 时解除挂起
    #[allow(dead_code)]
    inner: Option<super::selector::SuspendGuard>,
}

impl SuspendHandle {
    fn held(g: super::selector::SuspendGuard) -> Self {
        Self { inner: Some(g) }
    }
    fn none() -> Self {
        Self { inner: None }
    }

    /// 空句柄：不挂起任何东西，drop 无副作用（选点器未挂载时使用）
    pub fn unheld() -> Self {
        Self { inner: None }
    }
}

/// 探测结果分类
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ProbeOutcome {
    /// 成功，携带延迟毫秒
    Success(u16),
    /// 失败，携带分类
    Failure(FailureClass),
}

/// 调度参数
#[derive(Debug, Clone)]
pub struct ProbeConfig {
    /// 单节点探测超时（毫秒）
    ///
    /// 默认 5000 而非旧路径的 3000：实测该订阅延迟 p50=803ms / p90=1437ms /
    /// max=2975ms，3000ms 预算下大量健康节点贴着超时线被误杀，随后又要花
    /// 「超时+退避+重试」的代价重新确认一遍。
    pub timeout_ms: u64,
    /// 全局并发上限
    pub concurrency: usize,
    /// 单轮最多探测多少节点（削峰：避免一次 tick 突发）
    pub max_per_round: usize,
    /// 调度 tick 间隔
    pub tick_ms: u64,
    /// 探测 URL
    pub url: String,
    /// 结果有效期（毫秒）：超过则不参与"最优"评选
    pub fresh_ms: i64,
    /// Standby 层间隔（毫秒；用户可配）
    pub standby_interval_ms: i64,
    /// 第二次 RTT 是否复用预热建立的连接
    ///
    /// **平面级参数，不是每次请求的参数**：后台探测与手动批必须用同一套测量
    /// 参数，否则两者是不同口径的测量，既无法 in-flight 合流，也会让
    /// ProbeTable 收到不可比的样本（UI 显示的排名与选点器用的排名分裂）。
    pub persistent_reuse: bool,
}

impl Default for ProbeConfig {
    fn default() -> Self {
        Self {
            // 8000ms：实测 SKYLUMO 订阅首包 0.6~6s（2026-10-16），5000ms
            // 会把大量慢但可用的节点判死 → 退避拉长 → 候选池持续饥饿
            // （表现为"候选 10/57"常年不动、故障转移"无健康候选"）。
            timeout_ms: 8000,
            // 性能优化：温和并发度（从 64 降为 12），绝不挤占主代理通道与机场中转机连接池
            concurrency: 12,
            max_per_round: 16,
            tick_ms: 1000,
            url: super::DEFAULT_PROBE_URL.to_string(),
            fresh_ms: super::effective_fresh_ms(super::DEFAULT_STANDBY_INTERVAL_MS),
            // 300s（5分钟）：保持备用池周期覆盖且避免候选过期，同时对中转机并发温和
            standby_interval_ms: super::DEFAULT_STANDBY_INTERVAL_MS,
            persistent_reuse: true,
        }
    }
}

impl ProbeConfig {
    /// 覆盖 Standby 层间隔（用户「分组测速设置」里的 interval 入口）
    ///
    /// 下界 30s：低于此值 370 节点的探测率会高到像回到了旧架构的脉冲模式。
    pub fn with_standby_interval_ms(mut self, ms: i64) -> Self {
        self.standby_interval_ms = ms.clamp(30_000, 3_600_000);
        self.fresh_ms = super::effective_fresh_ms(self.standby_interval_ms);
        self
    }

    /// 派生分层间隔
    pub fn tier_intervals(&self) -> super::table::TierIntervals {
        super::table::TierIntervals {
            // Active 层固定 60s，不接受用户覆盖：正在用的出口必须保持新鲜
            active_ms: 60_000,
            standby_ms: self.standby_interval_ms,
            cooling_ms: 30_000,
        }
    }
}

/// 轻平面的端口映射 + in-flight 合流
///
/// 单独成结构（而非散在 `ProbeScheduler` 字段里）是为了让 `run_once` 的
/// `tokio::spawn` 任务能持有它：任务需要 owned 数据，而 `run_once` 只有 `&self`。
#[derive(Hash, Eq, PartialEq, Clone)]
struct ProbeKey {
    tag: String,
    url: String,
    timeout: Duration,
    reuse: bool,
    epoch: u64,
    generation: u64,
}
type InFlight = Arc<Mutex<HashMap<ProbeKey, Arc<OnceCell<Option<ProbeOutcome>>>>>>;
const RECHECK_MS: i64 = 2_000;

#[derive(Clone)]
pub struct ProbePlane {
    /// 端口映射 + 世代（与重平面吞吐面共用 `PlanePorts` 同一实现）
    ports: PlanePorts,
    /// 同节点的在飞测量：并发请求共享同一次真实测量
    inflight: InFlight,
    table: Arc<RwLock<ProbeTable>>,
    sequence: Arc<AtomicU64>,
    verifier: Arc<tokio::sync::Semaphore>,
    /// 并发预算：**后台探测与手动批共用**
    ///
    /// 两者现在是同一种测量、写同一张表。各自持一个信号量会叠加到 2× 并发，
    /// 在同一个 sing-box 进程里互相抬高分子——手动批跑一次就把后台样本污染一遍，
    /// 而这些样本正是选点器的输入。许可在合流单元内部获取，N 个等待者只占 1 个。
    semaphore: Arc<tokio::sync::Semaphore>,
}

impl Default for ProbePlane {
    fn default() -> Self {
        Self::with_concurrency(ProbeConfig::default().concurrency)
    }
}

static NETWORK_EPOCH: AtomicU64 = AtomicU64::new(0);
pub(crate) fn network_epoch() -> u64 {
    NETWORK_EPOCH.load(Ordering::Acquire)
}

// UDP connect 只让系统选择源地址，不发送数据报。
pub(crate) fn network_path() -> [Option<std::net::IpAddr>; 2] {
    [("0.0.0.0:0", "192.0.2.1:9"), ("[::]:0", "[2001:db8::1]:9")].map(|(bind, dest)| {
        let socket = std::net::UdpSocket::bind(bind).ok()?;
        socket.connect(dest).ok()?;
        socket.local_addr().ok().map(|addr| addr.ip())
    })
}

impl ProbePlane {
    pub fn with_concurrency(concurrency: usize) -> Self {
        Self {
            ports: PlanePorts::default(),
            table: Arc::new(RwLock::new(ProbeTable::new())),
            sequence: Default::default(),
            verifier: Arc::new(tokio::sync::Semaphore::new(3)),
            inflight: Arc::new(Mutex::new(HashMap::new())),
            semaphore: Arc::new(tokio::sync::Semaphore::new(concurrency.max(1))),
        }
    }

    /// 重写端口映射并推进世代
    pub async fn set_ports(&self, ports: HashMap<String, u16>) {
        self.ports.set_ports(ports).await;
    }

    pub(crate) async fn version(&self) -> (u64, u64) {
        (self.epoch(), self.table.read().await.generation)
    }

    pub async fn ports_snapshot(&self) -> HashMap<String, u16> {
        self.ports.snapshot().await
    }

    pub fn epoch(&self) -> u64 {
        self.ports.epoch()
    }

    /// 解析节点 tag → (专属端口, 平面世代)
    pub async fn resolve_port(&self, tag: &str) -> Option<(u16, u64)> {
        self.ports.resolve(tag).await
    }

    /// 取该节点的专属端口跑一次「非延迟」测量（解锁检测走这里）
    ///
    /// 与 `measure_node` 的差别只有两点：不经过合流（解锁结果不是可复用的延迟
    /// 样本）、测量逻辑由调用方自带。**世代判据是同一条**：失败且期间平面真的
    /// 重建过才按新映射重试一次；世代没变的失败就是节点自己的失败，不重测。
    ///
    /// 返回 `None` = 节点不在映射里（订阅刚刷新），调用方应走降级而不是记失败。
    pub async fn with_node_port<T, E, F, Fut>(&self, tag: &str, f: F) -> Option<Result<T, E>>
    where
        F: Fn(u16) -> Fut,
        Fut: std::future::Future<Output = Result<T, E>>,
    {
        self.ports.with_fresh_port(tag, f).await
    }

    /// 取一个进程并发预算许可
    ///
    /// 探测面是单个 sing-box 进程扛全量入站，预算由平面统一持有的理由是
    /// 「打这个进程的不止一类流量」：解锁原先自带信号量，于是后台 64 + 解锁 16
    /// = 80 路并发挤在同一进程里，**其他节点**的延迟样本一起被抬高，而样本正是
    /// 选点器的输入。解锁改为「先取自己的批内许可（尊重用户设的并发数），再取
    /// 这里的进程许可」，两处顺序一致，不构成环形等待。
    pub async fn acquire_budget(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.semaphore.clone().acquire_owned().await.ok()
    }

    /// 测量一个节点的延迟，同节点的并发请求合流为一次真实测量
    ///
    /// 后台 `run_once` 与用户手动批共用这一个入口——这正是合流有意义的前提：
    /// 两条链路必须用同一套测量参数，否则它们是两种口径的测量，合流无从谈起。
    ///
    /// 返回 `None` 表示节点不在端口映射里（订阅池外 / 平面未就绪），由调用方
    /// 决定降级还是记失败。
    ///
    /// 合流窗口只覆盖测量期间：首个完成者摘除条目，后续请求重新测量。
    /// 因此本方法**不是缓存**，不会让手动批拿到陈旧数字。
    pub async fn measure_node(
        &self,
        tag: &str,
        url: &str,
        timeout: Duration,
        persistent_reuse: bool,
    ) -> Option<ProbeOutcome> {
        self.measure_attempt(tag, url, timeout, persistent_reuse, false)
            .await
    }

    pub(crate) async fn measure_attempt(
        &self,
        tag: &str,
        url: &str,
        timeout: Duration,
        persistent_reuse: bool,
        retry: bool,
    ) -> Option<ProbeOutcome> {
        let key = ProbeKey {
            tag: tag.to_owned(),
            url: url.to_owned(),
            timeout,
            reuse: persistent_reuse,
            epoch: self.epoch(),
            generation: self.table.read().await.generation,
        };
        let cell = {
            let mut map = self.inflight.lock().await;
            map.retain(|_, cell| Arc::strong_count(cell) > 1);
            map.entry(key.clone())
                .or_insert_with(|| Arc::new(OnceCell::new()))
                .clone()
        };
        let outcome = cell.get_or_init(|| self.measure_once(&key, retry)).await;
        {
            let mut map = self.inflight.lock().await;
            if let Some(existing) = map.get(&key) {
                if Arc::ptr_eq(existing, &cell) {
                    map.remove(&key);
                }
            }
        }
        *outcome
    }

    /// 单次物理测量只写入一次。映射或网络变化后交给新一轮调度。
    async fn measure_once(&self, key: &ProbeKey, retry: bool) -> Option<ProbeOutcome> {
        let _permit = self.semaphore.acquire().await.ok()?;
        let (port, epoch) = self.resolve_port(&key.tag).await?;
        if epoch != key.epoch || self.table.read().await.generation != key.generation {
            return None;
        }
        let seq = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let start = now_ms();
        let outcome = measure_latency(port, &key.url, key.timeout, key.reuse).await;
        // A target-specific error must not poison an otherwise working route.
        if matches!(outcome, ProbeOutcome::Failure(_)) && key.url == super::DEFAULT_PROBE_URL {
            let fallback = build_probe_client(port, key.timeout.min(Duration::from_secs(2)))?;
            if fallback
                .get(super::ALTERNATE_PROBE_URL)
                .send()
                .await
                .is_ok_and(|r| acceptable_status(super::ALTERNATE_PROBE_URL, r.status()))
            {
                let mut t = self.table.write().await;
                if t.generation == key.generation && self.epoch() == epoch {
                    if let Some(n) = t.get_mut(&key.tag) {
                        n.next_due_at = now_ms() + 30_000;
                    }
                }
                return None;
            }
        }
        let mut t = self.table.write().await;
        if self.epoch() != epoch || t.generation != key.generation {
            return None;
        }
        // 由合并请求的初始化任务统一写入，避免各个调用方重复提交。
        if let Some(n) = t.get_mut(&key.tag) {
            if seq <= n.evidence.measurement {
                return None;
            }
            n.evidence.measurement = seq;
            let finished = now_ms();
            if !ProbeScheduler::apply_probe_outcome(n, &key.tag, outcome, start, finished) {
                return None;
            }
            if retry {
                n.evidence.retries += 1;
                n.evidence.rescued += u64::from(matches!(outcome, ProbeOutcome::Success(_)));
            } else {
                n.evidence
                    .observe(matches!(outcome, ProbeOutcome::Success(_)), finished);
            }
        }
        Some(outcome)
    }

    /// A probe of the active path or a candidate. Do not change node health twice.
    pub(crate) async fn verify(&self, tag: &str, url: &str, timeout: Duration) -> Option<bool> {
        let _permit = self.verifier.acquire().await.ok()?;
        let (port, epoch) = self.resolve_port(tag).await?;
        let client = build_probe_client(port, timeout)?;
        let result = client.get(url).send().await;
        if result
            .as_ref()
            .is_ok_and(|r| !acceptable_status(url, r.status()))
            && url == super::DEFAULT_PROBE_URL
        {
            let other = client.get(super::ALTERNATE_PROBE_URL).send().await;
            return (self.epoch() == epoch).then_some(
                other.is_ok_and(|r| acceptable_status(super::ALTERNATE_PROBE_URL, r.status())),
            );
        }
        if self.epoch() != epoch {
            return None;
        }
        Some(result.is_ok_and(|r| acceptable_status(url, r.status())))
    }
}

/// 不跟随重定向。标准空响应端点要求精确 204，其他地址要求 2xx。
fn acceptable_status(url: &str, status: reqwest::StatusCode) -> bool {
    if url
        .split('?')
        .next()
        .is_some_and(|p| p.ends_with("/generate_204"))
    {
        status == reqwest::StatusCode::NO_CONTENT
    } else {
        status.is_success()
    }
}

fn classify_status(url: &str, status: reqwest::StatusCode) -> Option<FailureClass> {
    if acceptable_status(url, status) {
        None
    } else if status.is_server_error() {
        Some(FailureClass::Unreachable)
    } else {
        Some(FailureClass::Unknown)
    }
}

/// 第二阶段 RTT 测量所需的最低剩余预算时长。
/// 若第一阶段预热耗时过长，剩余预算低于此阈值，则不发起第二发探测，避免大概率抖动超时；
/// 此时直接回退采用第一阶段已获得的耗时作为有效延迟结果。
const MIN_SECOND_STAGE_BUDGET: Duration = Duration::from_millis(1500);

/// 轻平面延迟测量：预热一次，再测第二次 RTT
///
/// **后台分层探测与用户手动批共用这一个函数。** 此前两者各有一套实现
/// （`probe_one` 单次冷连接 GET / `measure_unified_probe_delay` 预热 + 二次
/// RTT），后果是 in-flight 合流永远命中不了（不同方法即不同测量），且
/// ProbeTable 会收到两种不可比的样本——UI 显示的延迟排名与选点器使用的排名
/// 永久分裂。
///
/// - `persistent_reuse = true`：复用预热建立的连接测第二次 RTT（稳态延迟）
/// - `persistent_reuse = false`：丢弃预热客户端，以全新冷连接测第二次 RTT
///
/// 超时精细分配与高延迟慢节点容错：
/// 1. 总体时间预算为 `timeout`（默认 8000ms）。第一阶段（预热建连）和第二阶段（RTT 测量）
///    共享此总体预算。
/// 2. 若第一阶段成功拿到 200/204 等非 5xx 响应，记录耗时 `first_ms`。
///    - 若剩余预算不足 `1500ms`，直接回退采用 `first_ms` 作为 `ProbeOutcome::Success`！
///    - 若剩余预算充足，则在剩余预算内执行第二阶段探测。若第二阶段发生超时，
///      但第一发已经成功拿到 200/204，同样回退采用 `first_ms`，避免慢节点误判为死节点。
async fn measure_latency(
    port: u16,
    url: &str,
    timeout: Duration,
    persistent_reuse: bool,
) -> ProbeOutcome {
    let overall_start = std::time::Instant::now();

    let Some(client) = build_probe_client(port, timeout) else {
        return ProbeOutcome::Failure(FailureClass::Unknown);
    };

    // 第一阶段（预热）：建立并暖起客户端/节点连接。必须完整消费响应才能可靠复用连接。
    let first_start = std::time::Instant::now();
    match client.get(url).send().await {
        Ok(resp) => {
            if let Some(c) = classify_status(url, resp.status()) {
                return ProbeOutcome::Failure(c);
            }
            if let Err(e) = resp.bytes().await {
                return ProbeOutcome::Failure(classify_error(&e));
            }
        }
        Err(e) => return ProbeOutcome::Failure(classify_error(&e)),
    }
    let first_ms = first_start.elapsed().as_millis().clamp(1, u16::MAX as u128) as u16;

    // 检查剩余时间预算：
    // 若总 timeout > 1500ms 且剩余不足 1500ms，不再冒险发起第二发，回退采用第一发耗时；
    // 若总 timeout <= 1500ms（如特定单测），只要剩余时间能支撑发包（> 50ms），仍继续测第二发
    let elapsed = overall_start.elapsed();
    if timeout > MIN_SECOND_STAGE_BUDGET && elapsed + MIN_SECOND_STAGE_BUDGET > timeout {
        return ProbeOutcome::Success(first_ms);
    }
    let remaining = timeout.saturating_sub(elapsed);
    if remaining < Duration::from_millis(50) {
        return ProbeOutcome::Success(first_ms);
    }

    let target = if persistent_reuse {
        client
    } else {
        drop(client);
        match build_probe_client(port, remaining) {
            Some(c) => c,
            None => return ProbeOutcome::Failure(FailureClass::Unknown),
        }
    };

    // 第二阶段：在剩余预算内测第二次 RTT（稳态延迟）
    let second_start = std::time::Instant::now();
    let second_probe = async {
        let resp = target.get(url).send().await?;
        if let Some(c) = classify_status(url, resp.status()) {
            return Ok(ProbeOutcome::Failure(c));
        }
        resp.bytes().await?;
        let second_ms = second_start.elapsed().as_millis().clamp(1, u16::MAX as u128) as u16;
        Ok(ProbeOutcome::Success(second_ms))
    };

    match tokio::time::timeout(remaining, second_probe).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(e)) => {
            let err_class = classify_error(&e);
            if err_class == FailureClass::Timeout {
                // 第二发抖动超时，但第一发已成功拿到有效响应：回退采用第一发耗时，避免慢节点误判为死节点
                ProbeOutcome::Success(first_ms)
            } else {
                ProbeOutcome::Failure(err_class)
            }
        }
        Err(_elapsed) => {
            // 第二发在剩余时间内超时，但第一发已经成功拿到 200/204：回退采用第一发耗时
            ProbeOutcome::Success(first_ms)
        }
    }
}

fn build_probe_client(port: u16, timeout: Duration) -> Option<reqwest::Client> {
    let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{port}")).ok()?;
    reqwest::Client::builder()
        .proxy(proxy)
        .redirect(reqwest::redirect::Policy::none())
        .pool_idle_timeout(Duration::from_secs(30))
        .connect_timeout(timeout)
        .timeout(timeout)
        .build()
        .ok()
}

/// 自愈重启的失败冷却门
///
/// `ensure_running` 的失败路径最长 3s+，而调度 tick 与用户手动批会并发进来，
/// 全部堆在 `lifecycle_lock` 上各等一次超时。冷却期内的重试直接返回。
///
/// 冷却时长做成字段而非 `const`：单测要用毫秒级把这段时间真的走完，否则
/// 「冷却中拒绝、冷却完放行」在测试里无法区分。
#[derive(Clone)]
struct HealGate {
    last_failure: Arc<Mutex<Option<Instant>>>,
    cooldown: Duration,
}

impl HealGate {
    fn new() -> Self {
        Self {
            last_failure: Arc::new(Mutex::new(None)),
            cooldown: Duration::from_secs(1),
        }
    }

    #[cfg(test)]
    fn with_cooldown(cooldown: Duration) -> Self {
        Self { last_failure: Arc::new(Mutex::new(None)), cooldown }
    }

    /// 冷却中 = true，调用方本轮放弃重启
    async fn is_cooling(&self) -> bool {
        match *self.last_failure.lock().await {
            Some(at) => at.elapsed() < self.cooldown,
            None => false,
        }
    }

    async fn record_failure(&self) {
        *self.last_failure.lock().await = Some(Instant::now());
    }

    async fn record_success(&self) {
        *self.last_failure.lock().await = None;
    }
}

/// 探测调度器
pub struct ProbeScheduler {
    config: RwLock<ProbeConfig>,
    /// 节点表（唯一真相源）
    table: Arc<RwLock<ProbeTable>>,
    /// 常驻探测内核
    core: Arc<TestCoreManager>,
    /// 端口映射 + in-flight 合流（手动批与后台探测共用）
    plane: ProbePlane,
    /// 自愈重启的失败冷却门（见 `HealGate`）
    heal_gate: HealGate,
    /// 最近一次 refresh 的节点集（自愈重启时重建常驻内核用）
    last_nodes: Arc<RwLock<Option<Vec<ParsedOutbound>>>>,
    /// 选点器：`auto` 改 selector 后的决策方（可为空——内核不可用时跳过）
    selector: Arc<tokio::sync::Mutex<Option<Arc<super::selector::AutoSelector>>>>,
    /// 上一次 pin 的内核当前选择：仅当选择**变化**时才 pin_active（立即探测），
    /// 稳态走 touch_active（不归零到期时间）。无条件 pin 会把当前节点压成
    /// 1Hz 探测（60 倍于 Active 层间隔）并让每 tick 都拉全量 /proxies。
    /// 次级分流托管组已 pin 为 Active 的节点集合（按物理节点去重）
    /// 调度循环是否已启动（ensure_loop 幂等哨兵）
    loop_started: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    /// 调度循环世代号：每次启动/休眠推进世代，确保被 shutdown 淘汰的旧循环绝不与新循环并发共存
    loop_gen: Arc<AtomicU64>,
    /// 保护 (loop_started, stopped, loop_gen) 状态跃迁的短互斥锁（内部绝不跨 await）
    loop_state_lock: Arc<std::sync::Mutex<()>>,
    /// 串行化探测面内核启停与节点快照更新，防止 refresh 与并发 ensure_plane 竞态连环重启
    plane_lifecycle_lock: tokio::sync::Mutex<()>,
    resolver_version: AtomicU64,
    /// 后台延迟同步监听器（推送变化给前端镜像）
    latency_sync_listener: std::sync::Mutex<Option<super::LatencySyncListener>>,
}

impl ProbeScheduler {
    pub fn new(config: ProbeConfig) -> Self {
        let plane = ProbePlane::with_concurrency(config.concurrency);
        Self {
            config: RwLock::new(config),
            table: plane.table.clone(),
            core: Arc::new(TestCoreManager::new()),
            plane,
            heal_gate: HealGate::new(),
            last_nodes: Arc::new(RwLock::new(None)),
            selector: Arc::new(tokio::sync::Mutex::new(None)),
            loop_started: Arc::new(AtomicBool::new(false)),
            stopped: Arc::new(AtomicBool::new(false)),
            loop_gen: Arc::new(AtomicU64::new(0)),
            loop_state_lock: Arc::new(std::sync::Mutex::new(())),
            plane_lifecycle_lock: tokio::sync::Mutex::new(()),
            resolver_version: AtomicU64::new(0),
            latency_sync_listener: std::sync::Mutex::new(None),
        }
    }

    /// 注册后台延迟同步监听器（向前端推送自动重测/恢复的延迟变化）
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

    /// 锁外触发后台延迟同步通知（空映射自动跳过）
    fn notify_latency_sync(&self, updates: HashMap<String, u32>) {
        if updates.is_empty() {
            return;
        }
        let listener = self
            .latency_sync_listener
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(cb) = listener {
            cb(updates);
        }
    }

    /// 挂载选点器：`auto` 改 selector 后由它决定选谁
    pub async fn attach_selector(&self, sel: Arc<super::selector::AutoSelector>) {
        *self.selector.lock().await = Some(sel);
    }

    /// 选点器是否已挂载（探测管线补建判断用）
    pub async fn has_selector(&self) -> bool {
        self.selector.lock().await.is_some()
    }

    /// 选点器句柄（守卫创建/挂起控制用；未挂载返回 None）
    pub async fn selector_arc(&self) -> Option<Arc<super::selector::AutoSelector>> {
        self.selector.lock().await.clone()
    }

    /// 用户手选保护：按组分记录 pin（**任意 selector 组**）。
    ///
    /// 2026-10-19 修复：旧实现只在 `group_tag == 被控组(auto)` 时记录，
    /// 用户在 PROXY 组/地区组内手选的节点没有任何 pin——守卫探测失败即
    /// 把顶层 proxy 切回 auto，手选被静默覆盖（今日日志 8 连发实录）。
    /// pin 现由 selector 按 group_tag 统一保管，守卫 failover 直接查询。
    pub async fn notify_user_selection(&self, group_tag: &str, node_tag: &str) {
        if let Some(sel) = self.selector.lock().await.clone() {
            sel.notify_user_selection(group_tag, node_tag).await;
        }
    }

    /// 某组当前选择是否为驻留窗口内的用户手选（守卫 failover 查询）
    pub async fn is_user_pinned(&self, group_tag: &str, node_tag: &str, now: i64) -> bool {
        if let Some(sel) = self.selector.lock().await.clone() {
            sel.is_pinned(group_tag, node_tag, now).await
        } else {
            false
        }
    }

    /// 分级挂起，句柄 drop 即解除（批量解锁期间只挡切换、不挡守卫）
    ///
    /// 选点器尚未挂载时返回一个空句柄——不挂起任何东西，drop 无副作用。
    pub async fn acquire_suspend(
        &self,
        level: super::selector::Suspend,
    ) -> SuspendHandle {
        match self.selector.lock().await.clone() {
            Some(sel) => SuspendHandle::held(sel.acquire_suspend(level)),
            None => SuspendHandle::none(),
        }
    }

    /// 执行一轮选点（内部调用；选点器未挂载时静默跳过）
    ///
    /// 选点失败绝不影响代理可用性：auto 此刻仍持有内核恢复的上次选择，
    /// 那是一个已知可用的节点——不动就是「维持现状」。
    pub async fn run_selection(&self) -> Option<super::selector::Decision> {
        let sel = self.selector.lock().await.clone()?;
        let d = sel.run_once().await;
        if sel.is_suspended() {
            // 批量测速轮换期间不 pin：轮换中的临时选择不代表用户真实出口
            return Some(d);
        }
        // 内核当前使用的节点必须以 Active 层节奏（60s、不退避）被探测——
        // 这是故障转移信号的唯一来源（探测面看不到用户流量断开）。
        // 用 run_once 已观测到的选择，避免每 tick 重复拉全量 /proxies。
        let mut active: std::collections::HashSet<_> =
            sel.last_seen_extra_currents().await.into_iter().collect();
        if let Some(cur) = sel.last_seen_current().await {
            active.insert(cur);
        }
        self.table.write().await.reconcile_active(&active, now_ms());
        Some(d)
    }

    /// 只读访问节点表（供组视图查询「谁最快」）
    pub fn table(&self) -> Arc<RwLock<ProbeTable>> {
        self.table.clone()
    }

    pub async fn config(&self) -> ProbeConfig {
        self.config.read().await.clone()
    }

    /// 更新调度参数（url / Standby 间隔等，来自「分组测速设置」）
    ///
    /// 供探测管线（补）建时把用户设置注入：此前 `probe_config()` 是死代码，
    /// 用户对 auto 组配置的 interval/tolerance/url 对调度与选点完全无效。
    pub async fn update_config(&self, cfg: ProbeConfig) {
        let intervals = cfg.tier_intervals();
        let old = std::mem::replace(&mut *self.config.write().await, cfg.clone());
        if old.url != cfg.url || old.persistent_reuse != cfg.persistent_reuse {
            self.table.write().await.reset_network(now_ms());
        }
        self.table.write().await.set_intervals(intervals);
    }

    /// 用订阅节点集重设表并确保常驻内核就绪
    ///
    /// **顺序敏感（原子性）**：先 `ensure_running` 拉起常驻内核，成功后才
    /// `reset_to` 更新表与端口映射。旧顺序（先 reset_to 后 ensure_running）
    /// 在拉起失败时提前返回——表已是新节点集而 port_of 仍是旧映射，后续
    /// 探测把全部新节点按「端口缺失」记为 Unreachable 并打入指数退避，
    /// 候选池长期缩水。
    ///
    /// 节点集未变时 `ensure_running` 零重启（指纹命中直接返回既有基址）。
    /// `restore_history` 为 true 时从 `stats.dat` 回填历史延迟（仅首次启动，
    /// 订阅刷新场景保留内存中已有状态，避免用旧数据覆盖新结果）。
    pub async fn refresh(
        &self,
        nodes: Vec<ParsedOutbound>,
        restore_history: bool,
    ) -> Result<(), crate::error::AppError> {
        let _lifecycle = self.plane_lifecycle_lock.lock().await;
        if nodes.len() > PROBE_PLANE_MAX_NODES {
            return Err(crate::error::AppError::Validation(format!(
                "节点数 {} 超出探测面端口段容量 {}，请检查订阅",
                nodes.len(),
                PROBE_PLANE_MAX_NODES
            )));
        }

        let resolver_version = crate::core::node_dns::fingerprint(
            &[],
            &crate::commands::settings::settings_get_cached(),
        );
        let previous = self.resolver_version.load(Ordering::Acquire);
        let changed = previous != 0 && previous != resolver_version;
        let nodes_changed = self.snapshot_fingerprint().await
            != Some(crate::core::test_core::node_fingerprint(&nodes));
        if changed || nodes_changed {
            self.plane.set_ports(HashMap::new()).await;
            let mut table = self.table.write().await;
            if changed {
                table.reset_network(now_ms())
            } else {
                table.generation = table.generation.wrapping_add(1)
            }
        }
        let tags: Vec<String> = nodes.iter().map(|n| n.tag.clone()).collect();

        // 常驻内核（未变化则复用，零重启）。必须先拉起成功再更新 last_nodes 和表状态，
        // 避免拉起失败导致 last_nodes 与底层端口映射不一致产生分裂状态 (Split-brain)
        //
        // 端口段可能因冲突漂移（test_core::spawn 的候选段扫描）——返回的
        // effective_base 才是真相。旧实现硬编码 PROBE_PLANE_PORT_BASE 建端口
        // 映射，漂移后全部探测打到死端口（端口缺失 → 手动失败 → 候选池枯竭）。
        let base = self
            .core
            .ensure_running(&nodes, PROBE_PLANE_PORT_BASE)
            .await?;

        // tag → 端口（与 build_test_config 的枚举顺序严格一致；基址以实际生效段为准）
        // 用 sync_from 而不是无条件重建：映射内容没变时不推进世代，避免每次刷新
        // 都把在飞的延迟/解锁任务判成「端口过期」白重试一遍。
        self.resolver_version
            .store(resolver_version, Ordering::Release);
        self.plane.ports.sync_from(&nodes, base).await;

        // 成功就绪后再持久化节点快照
        *self.last_nodes.write().await = Some(nodes.clone());

        {
            let mut t = self.table.write().await;
            t.set_intervals(self.config.read().await.tier_intervals());
            t.reset_to(&tags, now_ms());
            for node in &nodes {
                let fp = crate::core::test_core::node_fingerprint(std::slice::from_ref(node));
                if let Some(n) = t.get_mut(&node.tag) {
                    if n.evidence.fingerprint != 0 && n.evidence.fingerprint != fp {
                        *n = super::NodeProbe::with_intervals(&node.tag, now_ms(), n.intervals);
                    }
                    n.evidence.fingerprint = fp;
                    n.evidence.endpoint = node.server.as_deref().unwrap_or("").to_ascii_lowercase();
                }
            }
            t.set_protocols(
                nodes
                    .iter()
                    .map(|n| (n.tag.clone(), n.r#type.to_ascii_lowercase())),
            );
            // 回填持久化历史：重启后不必把 370 个节点全部重探一遍。
            // 只在「表刚建立」时回填（订阅刷新时表已保留存量状态，
            // 再回填会用旧数据覆盖刚探到的新结果）。
            if restore_history {
                let records = crate::core::stats_db::load_probe_states();
                if !records.is_empty() {
                    let list: Vec<_> = records.into_values().collect();
                    t.restore_from(
                        &list,
                        now_ms(),
                        self.config.read().await.fresh_ms * 10, // 历史宽限：10×新鲜度
                    );
                    log::info!("[probe] 已回填 {} 条历史探测记录", list.len());
                }
                if let Ok(speeds) = crate::core::stats_db::get_latest_speedtest_per_node() {
                    if !speeds.is_empty() {
                        t.restore_speeds(&speeds);
                        log::info!("[probe] 已回填 {} 条历史测速权重记录", speeds.len());
                    }
                }
            }
        }
        // 节点集变化后旧 pin 记录失效（tag 可能已消失）

        // 选点器成员同步：auto 组成员即全量有效节点。
        // 地区组 / 自定义组是它的子集，选点器按各自 tag 另建实例即可。
        if let Some(sel) = self.selector.lock().await.clone() {
            sel.set_members(tags.clone()).await;
        }

        let (healthy, total, snap_updates) = {
            let t = self.table.read().await;
            let (h, tot) = t.health_summary(now_ms(), self.config.read().await.fresh_ms);
            let snap = if restore_history {
                t.latency_snapshot()
            } else {
                HashMap::new()
            };
            (h, tot, snap)
        };
        if !snap_updates.is_empty() {
            self.notify_latency_sync(snap_updates);
        }
        info!(
            "[probe] 探测面就绪: {} 节点（健康 {}），端口段 {}",
            total,
            healthy,
            base
        );
        Ok(())
    }

    /// 活跃节点为空或关闭探测时清空调度状态并停止常驻内核（防止下线订阅回魂）
    pub async fn clear(&self) {
        *self.last_nodes.write().await = None;
        self.plane.set_ports(HashMap::new()).await;
        self.table.write().await.reset_to(&[], now_ms());
        if let Some(sel) = self.selector.lock().await.clone() {
            sel.set_members(Vec::new()).await;
        }
        self.core.stop().await;
        info!("[probe] 调度器状态已清空，常驻内核已停止");
    }

    /// 把指定节点提为 Active（当前选中 / pinned）
    ///
    /// Active 层间隔 60s（Standby 300s）。**不参与退避**——见
    /// [`Self::pin_active`] 对「内核当前正在使用的节点」的特殊处理。
    pub async fn promote(&self, tags: &[String]) {
        self.table.write().await.promote(tags, now_ms());
    }

    /// 标记「内核当前正在使用的节点」并锁定其探测节奏
    ///
    /// 这是故障转移能成立的关键。探测面走 test-core 专属端口，与用户实际
    /// 流量是两条独立通路——**用户的连接断开，探测面无从得知**，只能靠下一轮
    /// 探测发现该节点已死。因此当前节点必须被优先、频繁地探测，且**不能退避**：
    ///
    /// - 退避会让故障转移延迟随失败次数指数增长（第 3 次失败要等 2 分钟才
    ///   重新确认，用户已经断了很久）
    /// - 故 `fail_streak` 归零、间隔钳在 `active_ms`（60s）
    ///
    /// 代价是「当前节点恰好被墙」时会持续消耗探测配额（60s 一次）——可接受，
    /// 因为它同时也是故障转移的信号来源。
    pub async fn pin_active(&self, tag: &str) {
        self.table.write().await.pin_active(tag, now_ms());
    }

    /// 确保常驻内核活着，并把端口映射同步到实际生效的基址
    ///
    /// 后台 `run_once` 与用户手动批共用这一个入口——手动批直接测量前必须先
    /// 走这里，否则平面刚死时会整批拿到「端口缺失」。
    ///
    /// 常驻内核可能被外部清理/崩溃（status 记录仍在但进程已死）。不做存活校验
    /// 的后果是探测面对死端口全部失败、健康度归零、守卫“无健康候选”，直至下次
    /// 订阅变更才恢复（2026-10-17 实录：测速批次的游离清理误伤后，错误持续约
    /// 25 分钟）。指纹命中且进程存活时零开销（一次锁 + try_wait）。
    ///
    /// 重启可能发生端口段漂移（候选段扫描）：返回的 effective_base 与
    /// PROBE_PLANE_PORT_BASE 不同时必须按同序重建映射，否则测量打到漂移前的
    /// 死端口（端口缺失 → 手动失败 → 候选池枯竭）。
    ///
    /// 失败冷却：见 `HealGate`。
    ///
    /// 当前订阅快照（`last_nodes`）的节点指纹；尚未初始化时返回 `None`。
    ///
    /// 消费方是 `probe::ensure_plane_covering` 的漂移检测。只看端口映射覆盖
    /// （tag）不够：订阅商原地更换节点域名/端口/密码时节点名不变，覆盖判据
    /// `missing == 0` 会判定「无需刷新」，平面于是永久跑旧快照。
    /// 2026-12-11 15:31 实录：机场把 315 个节点的域名从 `szf-0oko…`（当时已
    /// 整片 NXDOMAIN）换成 `szf-1ebt…`，轻平面仍复用 14:26 的死域名配置，
    /// 单节点测延迟 0.03s 内失败，UI 显示为「全部节点超时」。
    pub async fn snapshot_fingerprint(&self) -> Option<u64> {
        self.last_nodes
            .read()
            .await
            .as_ref()
            .map(|nodes| crate::core::test_core::node_fingerprint(nodes))
    }

    pub async fn ensure_plane(&self) -> Result<u16, crate::error::AppError> {
        let _lifecycle = self.plane_lifecycle_lock.lock().await;
        let Some(nodes) = self.last_nodes.read().await.clone() else {
            return Err(crate::error::AppError::Validation(
                "探测面尚未就绪（无订阅节点快照）".to_string(),
            ));
        };
        if self.heal_gate.is_cooling().await {
            return Err(crate::error::AppError::Sidecar(
                "探测面上次拉起失败，冷却中".to_string(),
            ));
        }
        match self.core.ensure_running(&nodes, PROBE_PLANE_PORT_BASE).await {
            Ok(base) => {
                self.heal_gate.record_success().await;
                // 端口与实际生效基址/节点序不符（重建、漂移、订阅变更）→ 同步映射
                if self.plane.ports.sync_from(&nodes, base).await {
                    log::warn!(
                        "[probe] 常驻内核端口段基址 {}，已重建端口映射（{} 节点）",
                        base,
                        nodes.len()
                    );
                }
                Ok(base)
            }
            Err(e) => {
                self.heal_gate.record_failure().await;
                log::warn!("[probe] 常驻内核自愈重启失败（本轮探测照旧，下轮重试）: {}", e);
                Err(e)
            }
        }
    }

    /// 轻平面句柄（手动批 / 解锁检测经它测量，与后台探测自动合流）
    pub fn plane(&self) -> ProbePlane {
        self.plane.clone()
    }

    /// 测量一个节点：参数取自平面配置，调用方不得自带（否则口径分裂）
    ///
    /// 返回 `None` = 节点不在端口映射里（订阅池外 / 平面未就绪）。
    pub async fn measure_node(&self, tag: &str) -> Option<ProbeOutcome> {
        let (url, timeout, reuse) = {
            let c = self.config.read().await;
            (
                c.url.clone(),
                Duration::from_millis(c.timeout_ms),
                c.persistent_reuse,
            )
        };
        self.plane.measure_node(tag, &url, timeout, reuse).await
    }

    /// 将单条轻平面探测结果写回节点表，返回是否产生了应落盘的状态变更。
    /// 若在途探测发起期间（`round_started_at` 之后）该节点已被健康守卫等路径标记失效，
    /// 则忽略旧的 `Success` 结果，防止已淘汰节点“死灰复燃”。
    ///
    /// 注意：不再以 `node.tier == Cooling && node.next_due_at > write_now` 拦截，
    /// 因为 `take_due` 在派发到期节点时会立即将 `next_due_at` 推后 30 秒，若再按
    /// `next_due_at > write_now` 拦截，会导致所有 `Cooling` 节点在正常到期重探成功时
    /// 永久丢弃成功结果、彻底无法恢复。
    fn apply_probe_outcome(
        node: &mut super::table::NodeProbe,
        tag: &str,
        outcome: ProbeOutcome,
        round_started_at: i64,
        write_now: i64,
    ) -> bool {
        match outcome {
            ProbeOutcome::Success(rtt) => {
                let failed_since_dispatch = node
                    .last_failed_at
                    .is_some_and(|f| f >= round_started_at);
                if failed_since_dispatch {
                    log::debug!(
                        "[probe] 忽略节点 [{}] 在途探测成功结果：测量期间已被标记失效",
                        tag
                    );
                    false
                } else {
                    node.record_success(rtt, write_now);
                    true
                }
            }
            ProbeOutcome::Failure(c) => {
                if node.last_ok_at.is_some_and(|ok| ok >= round_started_at)
                    || node.last_failed_at.is_some_and(|f| f >= round_started_at) {
                    return false;
                }
                node.evidence.light_failed = Some(write_now);
                node.evidence.light_ok = None;
                node.evidence.suspect = node.evidence.suspect.saturating_add(1);
                if node.tier == super::ProbeTier::Active && node.evidence.suspect < 2 {
                    node.next_due_at = write_now + RECHECK_MS;
                    return true;
                }
                node.record_failure(c, write_now);
                true
            }
        }
    }

    /// 执行一轮探测：取到期节点 → 受控并发探测 → 回写结果
    ///
    /// 返回本轮实际探测数量。`max_per_round` 保证单轮突发受控。
    pub async fn run_once(&self) -> usize {
        let round_started_at = now_ms();

        // 自愈 + 端口映射同步（与手动批共用同一入口，见 ensure_plane）。
        // 失败已在内部告警；本轮探测照旧，下轮重试。
        if self.last_nodes.read().await.is_some() && self.ensure_plane().await.is_err() {
            return 0;
        }

        let due: Vec<String> = {
            let mut t = self.table.write().await;
            let cap = self.config.read().await.max_per_round;
            let recent = t
                .iter()
                .filter(|n| {
                    n.evidence
                        .light_failed
                        .is_some_and(|ts| round_started_at - ts < 15_000)
                })
                .take(4)
                .count();
            let budget = if recent >= 4 || self.plane.semaphore.available_permits() <= 2 {
                cap.min(4)
            } else {
                cap
            };
            t.take_due(round_started_at, budget)
        };
        if due.is_empty() {
            return 0;
        }

        let ports = self.plane.ports_snapshot().await;
        let (url, timeout, reuse) = {
            let c = self.config.read().await;
            (
                c.url.clone(),
                Duration::from_millis(c.timeout_ms),
                c.persistent_reuse,
            )
        };
        /// 后台单轮派发错峰间隔（毫秒），削平同源中转机瞬时并发握手尖峰
        const BACKGROUND_PROBE_STAGGER_MS: u64 = 60;

        let mut tasks = tokio::task::JoinSet::new();
        let generation = self.table.read().await.generation;
        let mut touched = Vec::new();
        for (index, tag) in due.into_iter().enumerate() {
            if !ports.contains_key(&tag) {
                continue;
            }
            let plane = self.plane.clone();
            let url = url.clone();
            tasks.spawn(async move {
                tokio::time::sleep(Duration::from_millis(
                    index as u64 * BACKGROUND_PROBE_STAGGER_MS,
                ))
                .await;
                if plane.table.read().await.generation != generation {
                    return None;
                }
                plane
                    .measure_node(&tag, &url, timeout, reuse)
                    .await
                    .map(|_| tag)
            });
        }
        // 每个结果完成后立即写入，当前节点故障时有可用备用就能切换，
        // 无需等待同一批次中最慢的探测。
        let mut selected_early = false;
        while let Some(next) = tasks.join_next().await {
            if let Ok(Some(tag)) = next {
                touched.push(tag);
                if !selected_early
                    && self
                        .table
                        .read()
                        .await
                        .iter()
                        .any(|n| n.tier == super::ProbeTier::Active && n.last_probe_failed())
                {
                    selected_early = true;
                    self.run_selection().await;
                }
            }
        }
        if self.table.read().await.generation != generation {
            return 0;
        }
        let probed = touched.len();
        if !touched.is_empty() {
            let (snapshot, sync_updates) = {
                let t = self.table.read().await;
                let snap: Vec<_> = t
                    .snapshot()
                    .into_iter()
                    .filter(|r| touched.contains(&r.node_tag))
                    .collect();
                let mut updates = HashMap::with_capacity(touched.len());
                for tag in &touched {
                    if let Some(delay) = t.get(tag).and_then(|n| n.display_latency_ms()) {
                        updates.insert(tag.clone(), delay);
                    }
                }
                (snap, updates)
            };
            tokio::task::spawn_blocking(move || {
                crate::core::stats_db::upsert_probe_states(snapshot);
            });
            self.notify_latency_sync(sync_updates);
        }
        probed
    }

    /// 推进并申请一个新的调度世代（ensure_loop / spawn_loop 共用）
    fn begin_loop_generation(&self) -> u64 {
        let _guard = self.loop_state_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.stopped.store(false, Ordering::SeqCst);
        self.loop_started.store(true, Ordering::SeqCst);
        self.loop_gen.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// 内部按指定世代启动调度循环
    fn spawn_loop_with_gen(self: Arc<Self>, my_gen: u64) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let tick = Duration::from_millis(self.config.read().await.tick_ms);
            let mut last = now_ms();
            let mut path = network_path();
            let mut poll = tokio::time::interval(Duration::from_secs(5));
            poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            poll.tick().await;
            while !self.stopped.load(Ordering::SeqCst)
                && self.loop_gen.load(Ordering::SeqCst) == my_gen
            {
                let watch = async {
                    loop {
                        poll.tick().await;
                        let next = network_path();
                        let now = now_ms();
                        let changed = next != path || !(0..=30_000).contains(&(now - last));
                        path = next;
                        last = now;
                        if changed {
                            break;
                        }
                    }
                };
                let n = tokio::select! {
                    count=self.run_once()=>count,
                    _=watch=>{
                        if self.loop_gen.load(Ordering::SeqCst)!=my_gen {break;}
                        let new_epoch = NETWORK_EPOCH.fetch_add(1,Ordering::AcqRel) + 1;
                        crate::core::conn_timeline::record_network_change(new_epoch, "本机路由变化或设备休眠唤醒");
                        crate::core::clash_api::invalidate_instance();
                        self.table.write().await.reset_network(now_ms());
                        crate::system::proxy_guard::reconcile_soon();
                        log::info!("[probe] 路由改变或设备唤醒，优先复验当前节点和独立备用");
                        continue;
                    }
                };
                if self.stopped.load(Ordering::SeqCst)
                    || self.loop_gen.load(Ordering::SeqCst) != my_gen
                {
                    break;
                }
                if n > 0 {
                    // 健康度快照：20 分钟窗口（与紧急回退窗口同量级），用于诊断
                    // 「探测在跑但候选池空」类问题（2026-10-17 实录）
                    let (healthy, total) = {
                        let t = self.table.read().await;
                        t.health_summary(now_ms(), 1_200_000)
                    };
                    log::debug!(
                        "[probe] 本轮探测 {} 个节点（健康 {}/{}，20min 窗口）",
                        n,
                        healthy,
                        total
                    );
                    // 有新数据才值得选点；空轮不重复问内核（省一次 /proxies 全量拉取）
                    self.run_selection().await;
                }
                tokio::time::sleep(tick.min(Duration::from_secs(5))).await;
            }
            {
                let _guard = self
                    .loop_state_lock
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if self.loop_gen.load(Ordering::SeqCst) == my_gen {
                    self.loop_started.store(false, Ordering::SeqCst);
                }
            }
            info!("[probe] 调度循环退出");
        })
    }

    /// 后台调度循环（启动即常驻）
    ///
    /// 每 tick 两件事：先测量（探测到期节点），再选点（据表决策）。
    /// 顺序有意义——先有新数据，选点才有依据。
    pub fn spawn_loop(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        let my_gen = self.begin_loop_generation();
        self.spawn_loop_with_gen(my_gen)
    }

    /// 幂等启动调度循环（探测管线补建与休眠唤醒用）
    ///
    /// 启动时 refresh 失败或曾因切到单节点而调用 `shutdown()` 休眠后，
    /// 当用户重新切回自动策略组或订阅刷新时，必须能重新唤醒调度循环；
    /// 同时若已有活跃世代正在运行，直接复用（幂等）。
    pub fn ensure_loop(self: &Arc<Self>) {
        let maybe_gen = {
            let _guard = self.loop_state_lock.lock().unwrap_or_else(|e| e.into_inner());
            if self.loop_started.load(Ordering::SeqCst) && !self.stopped.load(Ordering::SeqCst) {
                None
            } else {
                self.stopped.store(false, Ordering::SeqCst);
                self.loop_started.store(true, Ordering::SeqCst);
                Some(self.loop_gen.fetch_add(1, Ordering::SeqCst) + 1)
            }
        };
        if let Some(my_gen) = maybe_gen {
            self.clone().spawn_loop_with_gen(my_gen);
        }
    }

    /// 停止调度并回收常驻内核（可被后续 `ensure_loop()` 安全唤醒重建）
    pub async fn shutdown(&self) {
        let _lifecycle = self.plane_lifecycle_lock.lock().await;
        {
            let _guard = self.loop_state_lock.lock().unwrap_or_else(|e| e.into_inner());
            self.stopped.store(true, Ordering::SeqCst);
            self.loop_started.store(false, Ordering::SeqCst);
            self.loop_gen.fetch_add(1, Ordering::SeqCst);
        }
        self.core.stop().await;
        // 内核已停，快照与端口映射必须一起失效：否则下一次「按需拉起轻平面」
        // （纯手动模式下每次测延迟/解锁都会走）会拿这份快照直接重建内核，
        // 跳过从订阅重读。订阅若在此期间换了节点服务器（tag 不变、域名整批
        // 更换），测速就会一直打在旧地址上，且因指纹与自己相等而永不重建。
        // 2026-12-11 15:31 实录：14:26 的旧快照（`szf-0oko…` 已 NXDOMAIN）被
        // 原样复用，单节点测延迟 0.03s 内全失败，看起来像「节点全挂」。
        *self.last_nodes.write().await = None;
        self.plane.set_ports(HashMap::new()).await;
    }
}

impl Default for ProbeScheduler {
    fn default() -> Self {
        Self::new(ProbeConfig::default())
    }
}

/// 把 reqwest 错误归类为 [`FailureClass`]
///
/// 分类的意义在于**决定是否立即重试**：旧实现对所有失败统一「退避 400ms 重试
/// 一次」，而超时的节点重试仍然超时，纯属把耗时翻倍。
fn classify_error(e: &reqwest::Error) -> FailureClass {
    if e.is_timeout() {
        return FailureClass::Timeout;
    }
    if e.is_connect() {
        return FailureClass::Unreachable;
    }
    if e.is_builder() {
        return FailureClass::Dns;
    }
    let src = e.to_string().to_lowercase();
    if src.contains("tls") || src.contains("handshake") || src.contains("certificate") {
        FailureClass::Tls
    } else if src.contains("dns") || src.contains("resolve") || src.contains("name") {
        FailureClass::Dns
    } else if src.contains("refused") || src.contains("reset") || src.contains("unreachable") {
        FailureClass::Unreachable
    } else {
        FailureClass::Unknown
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// 便捷：取当前最优节点（供组视图使用）
pub async fn best_of(
    table: &Arc<RwLock<ProbeTable>>,
    members: &[String],
    fresh_ms: i64,
) -> Option<(String, u16)> {
    let t = table.read().await;
    t.best_of(members, now_ms(), fresh_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_match_measured_fleet_p50() {
        // 默认超时必须宽于实测 p90(1437ms) 与 max(2975ms)，否则健康节点被误杀
        let c = ProbeConfig::default();
        assert!(c.timeout_ms >= 5000, "超时过短会误杀健康节点");
        assert!(
            c.fresh_ms > c.timeout_ms as i64,
            "结果有效期须大于单次超时"
        );
        // 温和后台并发度：防挤爆共享中转机连接池
        assert!((8..=128).contains(&c.concurrency));
    }

    #[tokio::test]
    async fn refresh_rejects_pool_larger_than_port_segment() {
        // 端口段容量是硬约束：越界会溢出到吞吐测速段
        let sch = ProbeScheduler::default();
        let nodes: Vec<ParsedOutbound> = (0..PROBE_PLANE_MAX_NODES + 1)
            .map(|i| ParsedOutbound {
                tag: format!("n{i}"),
                r#type: "shadowsocks".to_string(),
                server: Some("x.example.com".to_string()),
                server_port: Some(8388),
                raw_json: serde_json::json!({}),
            })
            .collect();
        assert!(sch.refresh(nodes, false).await.is_err());
    }

    #[tokio::test]
    async fn run_once_on_empty_table_is_noop() {
        // 表为空时不得启动任何探测（也不得触碰内核）
        let sch = ProbeScheduler::default();
        assert_eq!(sch.run_once().await, 0);
    }

    /// 计数式假 mixed 入站：按 HTTP 代理语义收请求、回 204
    ///
    /// 返回 (端口, 连接数, 请求数)。连接数区分「预热与被测复用同一连接」和
    /// 「冷模式另开一条」；请求数用于验证 in-flight 合流。
    ///
    /// 用 IP 字面量 URL 避免任何 DNS 依赖（http:// 经 HTTP 代理时客户端只连
    /// 代理、把绝对 URI 放进请求行，不解析目标主机）。
    async fn spawn_counting_proxy() -> (
        u16,
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        spawn_proxy_replying(b"HTTP/1.1 204 No Content\r\nConnection: keep-alive\r\n\r\n").await
    }

    /// 同上，但可指定应答状态行（判定 5xx / 4xx 口径用）
    async fn spawn_proxy_replying(
        reply: &'static [u8],
    ) -> (
        u16,
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let conns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reqs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (c_counter, r_counter) = (conns.clone(), reqs.clone());
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { break };
                let (c_counter, r_counter) = (c_counter.clone(), r_counter.clone());
                c_counter.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut stream = stream;
                    let mut buf: Vec<u8> = Vec::new();
                    let mut chunk = [0u8; 512];
                    loop {
                        match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                buf.extend_from_slice(&chunk[..n]);
                                // 同一连接上可能有多个请求（keep-alive 复用时
                                // 预热与被测请求走同一条连接），逐个计数并逐个应答
                                while let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                                {
                                    r_counter.fetch_add(1, Ordering::SeqCst);
                                    buf.drain(..pos + 4);
                                    if stream.write_all(reply).await.is_err() {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                });
            }
        });
        (port, conns, reqs)
    }

    /// 建一个「端口映射指向假入站」的调度器
    async fn scheduler_pointing_at(port: u16, tag: &str, reuse: bool) -> Arc<ProbeScheduler> {
        let sch = Arc::new(ProbeScheduler::default());
        sch.update_config(ProbeConfig {
            url: "http://127.0.0.1:9/generate_204".to_string(),
            timeout_ms: 3_000,
            persistent_reuse: reuse,
            ..ProbeConfig::default()
        })
        .await;
        let mut ports = HashMap::new();
        ports.insert(tag.to_string(), port);
        sch.plane.set_ports(ports).await;
        sch
    }

    #[tokio::test]
    async fn warm_reuse_measures_second_rtt_on_one_connection() {
        // 预热 + 被测复用同一条代理连接：这是「稳态延迟」口径的定义
        let (port, conns, reqs) = spawn_counting_proxy().await;
        let sch = scheduler_pointing_at(port, "节点A", true).await;
        assert!(matches!(
            sch.measure_node("节点A").await,
            Some(ProbeOutcome::Success(_))
        ));
        assert_eq!(conns.load(Ordering::SeqCst), 1, "复用模式不得另开连接");
        assert_eq!(reqs.load(Ordering::SeqCst), 2, "预热 + 被测各一个请求");
    }

    #[tokio::test]
    async fn cold_mode_measures_second_rtt_on_a_new_connection() {
        // 关闭复用后第二次探测走全新冷连接（对照连接复用带来的差异）
        let (port, conns, reqs) = spawn_counting_proxy().await;
        let sch = scheduler_pointing_at(port, "节点A", false).await;
        assert!(matches!(
            sch.measure_node("节点A").await,
            Some(ProbeOutcome::Success(_))
        ));
        assert_eq!(conns.load(Ordering::SeqCst), 2, "冷模式必须另开连接");
        assert_eq!(reqs.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn failure_keeps_its_classification() {
        // 旧 unified 路径把失败折叠成裸 0，手动批因此拿不到 FailureClass；
        // 合并后失败必须带分类——退避策略依赖它。
        let sch = Arc::new(ProbeScheduler::default());
        // 绑定后立即丢弃监听者，得到一个确定封闭的端口
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut ports = HashMap::new();
        ports.insert("死节点".to_string(), closed);
        sch.plane.set_ports(ports).await;
        assert_eq!(
            sch.measure_node("死节点").await,
            Some(ProbeOutcome::Failure(FailureClass::Unreachable))
        );
    }

    #[tokio::test]
    async fn gateway_5xx_is_a_node_failure() {
        // 2026-10-21 实测钉子：真实订阅里 11/16 个节点稳定返回 502，旧判据
        // 「只判能否拿到响应」把它们记成 record_success 并报出 126~5413ms 延迟，
        // 等于把死节点喂进选点器候选池。502 = sing-box 建不起出站会话。
        let (port, _conns, reqs) = spawn_proxy_replying(
            b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n",
        )
        .await;
        let sch = scheduler_pointing_at(port, "死节点", true).await;
        assert_eq!(
            sch.measure_node("死节点").await,
            Some(ProbeOutcome::Failure(FailureClass::Unreachable))
        );
        assert_eq!(
            reqs.load(Ordering::SeqCst),
            1,
            "预热就 5xx 时不得再测第二次（白花一个 timeout）"
        );
    }

    #[tokio::test]
    async fn unexpected_http_status_is_not_a_valid_measurement() {
        let (port, _conns, reqs) = spawn_proxy_replying(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n",
        )
        .await;
        let sch = scheduler_pointing_at(port, "节点A", true).await;
        assert!(matches!(
            sch.measure_node("节点A").await,
            Some(ProbeOutcome::Failure(_))
        ));
        assert_eq!(reqs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn stale_epoch_is_discarded_and_next_measurement_uses_new_mapping() {
        // 端口段漂移/订阅重建发生在测量期间时，失败必须被识别成「手上端口过期」
        // 而不是节点故障：按新映射重试一次。漏掉这一步会把漂移归因到节点本身
        // ——记失败 → 指数退避 → 候选池枯竭（2026-10-19 实录同源）。
        let (live_port, _c, reqs) = spawn_counting_proxy().await;
        // 黑洞端口：只保持监听、永不 accept，客户端连上后收不到响应 → 吃满超时。
        // 这样测量一定跨过后面的映射重建，才谈得上「过期识别」。
        let blackhole = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_port = blackhole.local_addr().unwrap().port();

        let sch = Arc::new(ProbeScheduler::default());
        sch.update_config(ProbeConfig {
            url: "http://127.0.0.1:9/generate_204".to_string(),
            timeout_ms: 1_200,
            ..ProbeConfig::default()
        })
        .await;
        let mut first = HashMap::new();
        first.insert("节点A".to_string(), dead_port);
        sch.plane.set_ports(first).await;

        let (s, live) = (sch.clone(), live_port);
        let flip = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            let mut second = HashMap::new();
            second.insert("节点A".to_string(), live);
            s.plane.set_ports(second).await;
        });

        let outcome = sch.measure_node("节点A").await;
        flip.await.unwrap();
        assert!(outcome.is_none());
        assert_eq!(reqs.load(Ordering::SeqCst), 0);
        let outcome = sch.measure_node("节点A").await;
        drop(blackhole);

        assert!(
            matches!(outcome, Some(ProbeOutcome::Success(_))),
            "新任务应按新映射测量成功，实际: {:?}",
            outcome
        );
        assert_eq!(
            reqs.load(Ordering::SeqCst),
            2,
            "重试应打到活端口（预热 + 被测各一个请求）"
        );
    }

    #[tokio::test]
    async fn failure_without_epoch_change_is_not_retried() {
        // 另一半：节点真的死了（世代没动）不得反复重试，否则每轮白等两个超时
        let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_port = dead.local_addr().unwrap().port();
        drop(dead); // 立即释放 → 连接被拒

        let sch = Arc::new(ProbeScheduler::default());
        sch.update_config(ProbeConfig {
            url: "http://198.18.0.1/generate_204".to_string(),
            timeout_ms: 3_000,
            ..ProbeConfig::default()
        })
        .await;
        let mut ports = HashMap::new();
        ports.insert("死节点".to_string(), dead_port);
        sch.plane.set_ports(ports).await;

        assert_eq!(
            sch.measure_node("死节点").await,
            Some(ProbeOutcome::Failure(FailureClass::Unreachable))
        );
    }

    #[tokio::test]
    async fn concurrent_measure_node_coalesces_into_one_measurement() {
        // in-flight 合流：同节点的 N 个并发请求共享一次真实测量。
        // 后台探测与手动批共用 measure_node 才有意义——两者参数不同则永远合不上。
        let (port, _conns, reqs) = spawn_counting_proxy().await;
        let sch = scheduler_pointing_at(port, "节点A", true).await;

        let mut tasks = Vec::new();
        for _ in 0..8 {
            let s = sch.clone();
            tasks.push(tokio::spawn(async move { s.measure_node("节点A").await }));
        }
        let mut outcomes = Vec::new();
        for t in tasks {
            outcomes.push(t.await.unwrap());
        }

        // 一次测量 = 预热 + 被测各一个请求（keep-alive 复用同一连接）
        assert_eq!(
            reqs.load(Ordering::SeqCst),
            2,
            "合流失效：底层测量被执行了多次"
        );
        assert!(
            outcomes
                .iter()
                .all(|o| matches!(o, Some(ProbeOutcome::Success(_)))),
            "8 个等待者都应拿到成功结果: {:?}",
            outcomes
        );
        let first = outcomes[0];
        assert!(
            outcomes.iter().all(|o| *o == first),
            "所有等待者必须拿到同一个结果对象: {:?}",
            outcomes
        );
    }

    #[tokio::test]
    async fn coalescing_window_is_not_a_cache() {
        // 合流窗口只覆盖测量期间。不摘除条目会让 measure_node 退化成永久缓存，
        // 用户第二次点「测延迟」就拿到上一次的数字。
        let (port, _conns, reqs) = spawn_counting_proxy().await;
        let sch = scheduler_pointing_at(port, "节点A", true).await;

        assert!(matches!(
            sch.measure_node("节点A").await,
            Some(ProbeOutcome::Success(_))
        ));
        assert_eq!(reqs.load(Ordering::SeqCst), 2);

        assert!(matches!(
            sch.measure_node("节点A").await,
            Some(ProbeOutcome::Success(_))
        ));
        assert_eq!(
            reqs.load(Ordering::SeqCst),
            4,
            "串行的第二次调用必须重新测量，不能吃上次的结果"
        );
    }

    #[tokio::test]
    async fn measure_node_returns_none_for_unmapped_node() {
        // 订阅池外节点没有专属端口：返回 None，由调用方决定降级还是记失败
        let (port, _conns, _reqs) = spawn_counting_proxy().await;
        let sch = scheduler_pointing_at(port, "节点A", true).await;
        assert_eq!(sch.measure_node("池外节点").await, None);
    }

    #[tokio::test]
    #[ignore = "需要当前订阅、sing-box 二进制与网络；用于口径对比取证"]
    async fn live_probe_plane_latency_distribution() {
        // 口径统一的阻塞发布取证：跑真实订阅，打出轻平面延迟分布，
        // 与迁移前 unified 路径的同批样本对比，确认无系统性偏移。
        let nodes: Vec<_> = crate::commands::subscription::collect_active_outbounds()
            .unwrap_or_default()
            .into_iter()
            .filter(|n| crate::core::parser::is_valid_proxy_node(n))
            .take(16)
            .collect();
        assert!(!nodes.is_empty(), "当前订阅没有有效节点");

        let sch = Arc::new(ProbeScheduler::default());
        sch.refresh(nodes.clone(), false)
            .await
            .expect("探测面拉起失败");

        let mut delays: Vec<u16> = Vec::new();
        for n in &nodes {
            if let Some(ProbeOutcome::Success(rtt)) = sch.measure_node(&n.tag).await {
                delays.push(rtt);
            }
        }
        sch.shutdown().await;

        delays.sort_unstable();
        println!(
            "live 轻平面延迟: 成功 {}/{} p50={:?} max={:?}",
            delays.len(),
            nodes.len(),
            delays.get(delays.len() / 2),
            delays.last()
        );
        assert!(!delays.is_empty(), "全部节点测量失败");
    }

    #[tokio::test]
    async fn set_ports_advances_epoch_so_callers_can_detect_stale_mapping() {
        // 世代号是「手上这个端口可能已失效」的唯一信号：端口段会因冲突漂移，
        // 光看端口号无法发现映射被重排过。
        let plane = ProbePlane::default();
        assert_eq!(plane.epoch(), 0);

        let mut first = HashMap::new();
        first.insert("A".to_string(), PROBE_PLANE_PORT_BASE);
        plane.set_ports(first).await;
        assert_eq!(plane.epoch(), 1);
        assert_eq!(
            plane.resolve_port("A").await,
            Some((PROBE_PLANE_PORT_BASE, 1))
        );
        assert_eq!(plane.resolve_port("B").await, None);

        // 段漂移：同一 tag 换端口，世代推进
        let mut drifted = HashMap::new();
        drifted.insert("A".to_string(), PROBE_PLANE_PORT_BASE + 480);
        plane.set_ports(drifted).await;
        assert_eq!(
            plane.resolve_port("A").await,
            Some((PROBE_PLANE_PORT_BASE + 480, 2))
        );

        // 清空映射同样推进世代（clear 后在飞测量必须能识别失效）
        plane.set_ports(HashMap::new()).await;
        assert_eq!(plane.epoch(), 3);
        assert_eq!(plane.resolve_port("A").await, None);
    }

    /// 冷却期内拒绝重启、冷却期满放行（TD-07）
    ///
    /// 真实失败分支本身在单测里走不到：`TestCoreManager::ensure_running` 一进来
    /// 就按生产标记做游离清理，测试进程会杀掉**正在运行的应用**的测试内核。
    /// 因此这里验的是从 `ensure_plane` 里抽出来的门——判据与调用点一致。
    #[tokio::test]
    async fn heal_gate_blocks_within_cooldown_then_releases() {
        let gate = HealGate::with_cooldown(Duration::from_millis(120));
        assert!(!gate.is_cooling().await, "从未失败不该冷却");
        gate.record_failure().await;
        assert!(gate.is_cooling().await, "刚失败应拒绝再次重启");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!gate.is_cooling().await, "冷却期满必须放行，否则平面永久自愈不了");
    }

    /// 重启成功要立刻清掉冷却：不能让下一次真死亡也被挡 1s
    #[tokio::test]
    async fn heal_gate_success_clears_the_cooldown() {
        let gate = HealGate::with_cooldown(Duration::from_secs(60));
        gate.record_failure().await;
        assert!(gate.is_cooling().await);
        gate.record_success().await;
        assert!(!gate.is_cooling().await, "成功后仍冷却会把可用平面挡在门外");
    }

    /// 并发失败只记录最近一次，不会把门永久卡住
    #[tokio::test]
    async fn heal_gate_concurrent_failures_still_expire() {
        let gate = HealGate::with_cooldown(Duration::from_millis(80));
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let g = gate.clone();
            tasks.push(tokio::spawn(async move { g.record_failure().await }));
        }
        for t in tasks {
            t.await.unwrap();
        }
        assert!(gate.is_cooling().await);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!gate.is_cooling().await, "重复失败不得累积成永久冷却");
    }

    /// 两阶段探测：第一发成功但剩余预算不足 1500ms 时，直接回退第一发耗时，不发第二发
    #[tokio::test]
    async fn second_stage_budget_insufficient_falls_back_to_first_ms() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let reqs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let r_counter = reqs.clone();

        tokio::spawn(async move {
            let reply = b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n";
            while let Ok((mut stream, _)) = listener.accept().await {
                let r_counter = r_counter.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 512];
                    while let Ok(n) = stream.read(&mut chunk).await {
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        while let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            r_counter.fetch_add(1, Ordering::SeqCst);
                            buf.drain(..pos + 4);
                            // 第一发故意延迟 800ms，使得总用时超过 800ms
                            tokio::time::sleep(Duration::from_millis(800)).await;
                            let _ = stream.write_all(reply).await;
                        }
                    }
                });
            }
        });

        let sch = Arc::new(ProbeScheduler::default());
        // 总超时 2000ms：第一发耗时约 800ms，剩余约 1200ms < 1500ms，直接回退第一发成功耗时，不再发第二发
        sch.update_config(ProbeConfig {
            url: "http://127.0.0.1:9/generate_204".to_string(),
            timeout_ms: 2_000,
            persistent_reuse: true,
            ..ProbeConfig::default()
        })
        .await;
        let mut ports = HashMap::new();
        ports.insert("慢节点".to_string(), port);
        sch.plane.set_ports(ports).await;

        let outcome = sch.measure_node("慢节点").await;
        assert!(
            matches!(outcome, Some(ProbeOutcome::Success(_))),
            "剩余预算不足时应直接回退第一发成功耗时，实际: {:?}",
            outcome
        );
        assert_eq!(
            reqs.load(Ordering::SeqCst),
            1,
            "剩余预算不足 1500ms 时不得再发第二发，请求数应为 1"
        );
    }

    /// 两阶段探测：第二发抖动挂起超时，回退采用第一发的耗时作为 Success
    #[tokio::test]
    async fn second_stage_timeout_falls_back_to_first_ms() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        // 假代理：第一发正常返回 204，第二发读取请求后静默挂起直到超时
        tokio::spawn(async move {
            let reply = b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n";
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 512];
                    let mut count = 0;
                    while let Ok(n) = stream.read(&mut chunk).await {
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        while let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            count += 1;
                            buf.drain(..pos + 4);
                            if count == 1 {
                                let _ = stream.write_all(reply).await;
                            } else {
                                // 第二发挂起不应答，模拟慢节点网络抖动挂起
                                tokio::time::sleep(Duration::from_secs(10)).await;
                            }
                        }
                    }
                });
            }
        });

        let sch = Arc::new(ProbeScheduler::default());
        // 总超时 2000ms：第一发秒回，剩余 >1500ms 会发起第二发，第二发在剩余时间内超时
        sch.update_config(ProbeConfig {
            url: "http://127.0.0.1:9/generate_204".to_string(),
            timeout_ms: 2_000,
            persistent_reuse: true,
            ..ProbeConfig::default()
        })
        .await;
        let mut ports = HashMap::new();
        ports.insert("高延迟抖动节点".to_string(), port);
        sch.plane.set_ports(ports).await;

        let outcome = sch.measure_node("高延迟抖动节点").await;
        assert!(
            matches!(outcome, Some(ProbeOutcome::Success(_))),
            "第二发抖动超时时应回退第一发成功耗时，不得判死节点，实际: {:?}",
            outcome
        );
    }

    #[tokio::test]
    async fn ensure_loop_restarts_after_shutdown() {
        let sch = Arc::new(ProbeScheduler::new(ProbeConfig {
            tick_ms: 20,
            ..ProbeConfig::default()
        }));

        sch.ensure_loop();
        let gen1 = sch.loop_gen.load(Ordering::SeqCst);
        assert!(sch.loop_started.load(Ordering::SeqCst));
        assert!(!sch.stopped.load(Ordering::SeqCst));

        // 幂等重复调用不该增加世代
        sch.ensure_loop();
        assert_eq!(sch.loop_gen.load(Ordering::SeqCst), gen1);

        // 休眠关闭后必须可重新唤醒
        sch.shutdown().await;
        assert!(sch.stopped.load(Ordering::SeqCst));
        assert!(!sch.loop_started.load(Ordering::SeqCst));
        tokio::time::sleep(Duration::from_millis(30)).await;

        sch.ensure_loop();
        let gen2 = sch.loop_gen.load(Ordering::SeqCst);
        assert!(gen2 > gen1, "休眠后重新 ensure_loop 必须推进世代并拉起新循环");
        assert!(sch.loop_started.load(Ordering::SeqCst));
        assert!(!sch.stopped.load(Ordering::SeqCst));

        sch.shutdown().await;
    }

    #[test]
    fn stale_in_flight_success_does_not_resurrect_failed_cooling_node() {
        use super::super::table::{FailureClass, NodeProbe, ProbeTier};

        let round_started_at = 10_000;
        let mut node = NodeProbe::new("node-a", round_started_at);
        node.tier = ProbeTier::Cooling;
        node.last_failed_at = Some(10_500);
        node.next_due_at = 70_000;
        node.fail_streak = 1;

        // 1. 探测在 10_000 发起，10_500 守卫将其标死，11_000 在途探测成功返回 → 必须被忽略
        let updated = ProbeScheduler::apply_probe_outcome(
            &mut node,
            "node-a",
            ProbeOutcome::Success(42),
            round_started_at,
            11_000,
        );
        assert!(!updated, "已被标记失效/处于 Cooling 的节点不得因在途成功写回而复活");
        assert_eq!(node.tier, ProbeTier::Cooling);
        assert_eq!(node.last_ok_at, None);
        assert_eq!(node.rtt_ms, None);

        // 2. 当失败发生在调度之前且 Cooling 退避已到期，正常成功应允许恢复
        node.next_due_at = 60_000;
        let recovered = ProbeScheduler::apply_probe_outcome(
            &mut node,
            "node-a",
            ProbeOutcome::Success(85),
            80_000,
            81_000,
        );
        assert!(recovered, "冷却到期后新一轮正常探测成功应允许恢复");
        assert_eq!(node.tier, ProbeTier::Standby);
        assert_eq!(node.rtt_ms, Some(85));

        // 3. 节点明确探测失败时正常记入失败
        let failed = ProbeScheduler::apply_probe_outcome(
            &mut node,
            "node-a",
            ProbeOutcome::Failure(FailureClass::Timeout),
            82_000,
            82_500,
        );
        assert!(failed);
        assert_eq!(node.rtt_ms, None);
        assert_eq!(node.tier, ProbeTier::Cooling);
    }

    #[test]
    fn cooling_node_recovers_after_take_due_pushes_next_due_at() {
        use super::super::table::{FailureClass, ProbeTable, ProbeTier};

        let mut table = ProbeTable::new();
        table.reset_to(&["node-cooling".to_string()], 1_000);
        {
            let node = table.get_mut("node-cooling").unwrap();
            node.record_failure(FailureClass::Timeout, 2_000);
            assert_eq!(node.tier, ProbeTier::Cooling);
            // 模拟冷却退避已到期
            node.next_due_at = 100_000;
        }

        // take_due 会将 next_due_at 推后 30_000ms，随后探测在 1_000ms 后成功返回
        let round_started_at = 100_000;
        let due = table.take_due(round_started_at, 16);
        assert_eq!(due, vec!["node-cooling".to_string()]);

        let node = table.get_mut("node-cooling").unwrap();
        assert!(
            node.next_due_at > round_started_at + 1_000,
            "take_due 应已把 next_due_at 推后"
        );

        let recovered = ProbeScheduler::apply_probe_outcome(
            node,
            "node-cooling",
            ProbeOutcome::Success(120),
            round_started_at,
            round_started_at + 1_000,
        );
        assert!(recovered, "take_due 派发后的 Cooling 节点探测成功必须允许恢复");
        assert_eq!(node.tier, ProbeTier::Standby);
        assert_eq!(node.rtt_ms, Some(120));
        assert_eq!(node.fail_streak, 0);
    }

    #[tokio::test]
    async fn uninitialized_scheduler_ensure_plane_reports_missing_snapshot() {
        let sch = ProbeScheduler::new(ProbeConfig::default());
        let err = sch
            .ensure_plane()
            .await
            .expect_err("纯手动模式未初始化时 ensure_plane 必须返回未就绪错误以便上层按需初始化");
        assert!(err.to_string().contains("探测面尚未就绪"));
    }
}
