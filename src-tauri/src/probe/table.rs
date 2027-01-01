/// 节点延迟表 —— 探测结果的唯一真相源
/// 作者: TanXiang
///
/// 内存态 + 落盘（stats.dat）。所有「组」都只是这张表的视图：组不再各自发起
/// 探测，只按成员过滤本表来回答「谁最快」。
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

/// 探测分层：决定该节点的下次探测间隔
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProbeTier {
    /// 当前选中 / pinned / top-N：用户随时可能在用，必须新鲜
    Active,
    /// 健康备用：偶尔刷新即可
    Standby,
    /// 连续失败：指数退避，长时间失败后近乎停止
    Cooling,
}

impl ProbeTier {
    /// 本层基准间隔（毫秒）
    pub fn base_interval_ms(self) -> i64 {
        match self {
            ProbeTier::Active => 60_000,
            ProbeTier::Standby => 300_000,
            // Cooling 的实际间隔由 fail_streak 指数放大，基准取退避首档
            ProbeTier::Cooling => 30_000,
        }
    }
}

/// 分层间隔覆盖（用户可配）
///
/// 用户在「分组测速设置」里设的 interval 现在作用于探测面，而不是内核 urltest
/// （配置已不再生成 urltest 出站）。Active 层**不**接受覆盖——正在使用的节点
/// 必须保持新鲜，否则用户设 30 分钟会让当前出口半小时不校验。
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct TierIntervals {
    pub active_ms: i64,
    pub standby_ms: i64,
    pub cooling_ms: i64,
}

impl Default for TierIntervals {
    fn default() -> Self {
        Self {
            active_ms: 60_000,
            standby_ms: 300_000,
            cooling_ms: 30_000,
        }
    }
}

/// 失败分类 —— 决定退避行为
///
/// 旧实现对所有失败一视同仁（`delay==0 → sleep 400ms → 重试一次`）。但实测
/// 延迟分布 p50=803ms / p90=1437ms / max=2975ms，超时预算 3000ms——**超时的
/// 节点重试仍然超时**，重试只是把耗时翻倍。真正值得立即重试的只有瞬态类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureClass {
    /// 探测超时：节点慢或已死。退避，不立即重试（旧实现的重试在这里纯属浪费）
    Timeout,
    /// 连接被拒 / 不可达：节点已下线。快速退避
    Unreachable,
    /// DNS 解析失败：节点配置问题，重试无用。快速退避
    Dns,
    /// TLS 握手失败：唯一值得立即重试的瞬态类
    Tls,
    /// 其他/未知
    Unknown,
}

impl FailureClass {
    /// 是否值得立即重试一次（旧实现对全部失败重试，这是唯一的例外）
    pub fn worth_retry_now(self) -> bool {
        matches!(self, FailureClass::Tls)
    }

    /// 退避加速系数：越"确定是节点坏了"退避越快
    pub fn backoff_weight(self) -> u32 {
        match self {
            FailureClass::Tls => 1,      // 可能是抖动，温和
            FailureClass::Timeout => 2,  // 大概率真慢
            FailureClass::Unknown => 2,
            FailureClass::Unreachable => 3, // 基本可判定下线
            FailureClass::Dns => 4,        // 配置错，重试无意义
        }
    }
}

/// 节点延迟画像 —— 区分「天生慢」与「抖动大」
///
/// # 全部使用相对量纲，不含任何绝对毫秒阈值
///
/// 早期版本用「中位 > 1500ms 算慢」「floor = 2000ms」这类**绝对阈值**，
/// 那是照着某一个机场的样本反推的，直接换订阅就失效：
///
/// ```text
/// 欧洲订阅（median 50ms）→ floor 2000ms 成了唯一约束，
///                          50ms 的节点也要等 2×2000=4s 才判死
/// 跨太平洋专线（median 800ms 稳定）→ 3×800=2400ms 勉强够，
///                          但若该线路 p50=1200ms 就逼近 ceil
/// ```
///
/// 故此处只用**比值**：节点自身的离散度、以及它与全体节点中位数的相对位置。
/// 绝对毫秒值一律由观测数据推导（fleet median），不写死。
///
/// # 两个关键量
///
/// - `jitter` = (p95 − median) / median：该节点自身的波动幅度。**无量纲**，
///   与机场无关
/// - `rel_slow` = median / fleet_median：该节点比同订阅其他节点慢多少倍。
///   **无量纲**，自动适配「整体很快」或「整体很慢」的订阅
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LatencyProfile {
    /// 样本不足，无法判断
    Unknown,
    /// 与全体节点同步（既不特别慢也不特别抖）
    Typical,
    /// 明显比同订阅其他节点慢，但自身稳定 → 天生慢线路
    RelativelySlow,
    /// 自身波动大 → 抖动
    Jittery,
}

impl LatencyProfile {
    /// 判定所需的最少样本
    const MIN_SAMPLES: usize = 4;
    /// 相对全体中位数慢到此倍数以上即判「天生慢」（2× = 明显更慢）
    const REL_SLOW_RATIO: f64 = 2.0;
    /// 自身离散度超过此值即判「抖动」（p95 达中位数的 2 倍）
    const JITTER_RATIO: f64 = 1.0;

    /// 由样本 + 全体中位数判定画像
    ///
    /// `fleet_median_ms` 为全体节点成功延迟的中位数（0 = 尚无全局样本）。
    pub fn classify(samples: &[u16], fleet_median_ms: u64) -> Self {
        if samples.len() < Self::MIN_SAMPLES {
            return LatencyProfile::Unknown;
        }
        let mut v: Vec<u64> = samples.iter().map(|s| *s as u64).collect();
        v.sort_unstable();
        let median = v[v.len() / 2] as f64;
        if median <= 0.0 {
            return LatencyProfile::Unknown;
        }
        let p95 = v[((v.len() as f64) * 0.95).min(v.len() as f64 - 1.0) as usize] as f64;
        // 自身波动：无量纲
        let jitter = (p95 - median) / median;
        // 相对全体：与订阅整体对比，自动适配整体快/慢
        let rel_slow = if fleet_median_ms > 0 {
            median / fleet_median_ms as f64
        } else {
            1.0
        };

        if jitter >= Self::JITTER_RATIO {
            LatencyProfile::Jittery
        } else if fleet_median_ms > 0 && rel_slow >= Self::REL_SLOW_RATIO {
            LatencyProfile::RelativelySlow
        } else {
            LatencyProfile::Typical
        }
    }

    /// 该画像下的余量倍数调整
    ///
    /// - `RelativelySlow`：基线本身就大，按同一倍数算出的超时可能撞上
    ///   `ceil` 而失去区分度，故额外 +1 档
    /// - 其余：基准倍数（抖动已由「按倍数而非按绝对值放宽」天然覆盖）
    pub fn slack_adjust(self, base_slack: u32) -> u32 {
        match self {
            LatencyProfile::RelativelySlow => base_slack.saturating_add(1),
            _ => base_slack,
        }
    }
}

/// 自适应超时策略 —— 按节点自身历史 RTT 推导探测超时
///
/// # 为什么不能用固定值
///
/// 全局固定超时无法区分「节点已死」与「节点天生慢」。实测本机 1756 条
/// 真实样本的延迟分布：
///
/// ```text
/// p50=802  p75=1020  p90=1402  p95=1605  p99=2390  max=2975
/// ```
///
/// 在这个分布上，固定值必然二选一失败（按样本统计误杀率）：
///
/// | 固定超时 | 误杀健康节点 |
/// |---|---|
/// | 1500ms | 6.4% |
/// | 2000ms | 2.3% |
/// | 2500ms | 0.6% |
/// | 3000ms | 0%（旧值） |
///
/// 取 3000ms 虽不误杀，却让**每个高速节点**的故障检测白白多等 2 秒——
/// 而高速节点恰恰是最该被快速发现失效的那批。取 1500ms 则把慢节点反复误杀，
/// 触发本不该发生的故障转移。
///
/// # 策略（三层，逐层精确化）
///
/// ```text
/// 样本 < 20   →  timeout = clamp(基线 × 3,  fleet中位×2,  fleet中位×8)
/// 样本 ≥ 20   →  timeout = clamp(经验p95 × 1.2, 同上)
/// 连续失败    →  上述结果再 ÷2（失效节点往往 TCP 直接被拒，不必等满余量）
/// ```
///
/// **上下界是相对量纲而非绝对毫秒数**——这是跨机场自适应的关键。绝对值只对
/// 采样时那一家有效：fleet 50ms（欧洲节点）→ floor 100ms，故障快速判定；
/// fleet 800ms（跨洋专线）→ floor 1600ms，慢节点不被自身速度误杀。
/// 另有 500ms 绝对下限兜底「fleet 极快时 floor 退化到毫秒级」的极端情况。
///
/// **经验分位数替代固定倍数**：实测 203 节点中 `3×median / 经验p95` 的
/// 中位数为 1.78——固定 3 倍对 87% 的节点都过于宽松，等于白等：
/// 巴西节点 p95=1371ms 却要等 2682ms 才判失效。样本累积到 20+ 后自动切换，
/// 用户无需配置任何参数。
///
/// 门槛为何是 20 而非更小：经验分位数的分辨率由样本量决定，n<20 时 p95 会
/// 退化为最大值（n=12 → 索引 11 = max），等于「拿单个离群点当下限」，比固定
/// 倍数更不稳。20 是 p95 首次取得真实分辨率的位置。
#[derive(Debug, Clone)]
pub struct AdaptiveTimeout {
    /// 全局 RTT 指数滑动均值（跨节点共享，作为新节点先验）
    global_ewma_ms: Arc<AtomicU32>,
    /// 余量倍数
    pub slack: u32,
    /// 下限相对 fleet 中位数的倍数：再快的节点也不低于 fleet×此值
    ///
    /// 用倍数而非绝对毫秒，才能同时适配「欧洲 50ms 节点」与
    /// 「跨太平洋 800ms 专线」两类订阅——绝对值只对采样时那一家有效。
    pub floor_ratio: f64,
    /// 上限相对 fleet 中位数的倍数：保证故障检测延迟有上界
    pub ceil_ratio: f64,
    /// 冷启动兜底：连一个样本都没有时用（毫秒）。
    /// 仅在首轮探测前生效，一旦有任意样本即被 fleet 中位数取代。
    pub cold_start_ms: u64,
}

impl Default for AdaptiveTimeout {
    fn default() -> Self {
        Self {
            global_ewma_ms: Arc::new(AtomicU32::new(0)),
            slack: 3,
            // 2× / 8× fleet 中位数：既不为极快节点设过高的绝对下限，
            // 也不给极慢节点无限放宽
            floor_ratio: 2.0,
            ceil_ratio: 8.0,
            cold_start_ms: 5000,
        }
    }
}

impl AdaptiveTimeout {
    /// 覆盖冷启动兜底值（首轮探测前、尚无任何样本时使用）
    ///
    /// 用 builder 而非结构体更新语法：`global_ewma_ms` 刻意保持私有
    /// （它是跨节点共享的运行时状态，不该被外部随手重置）。
    pub fn with_cold_start(mut self, ms: u64) -> Self {
        self.cold_start_ms = ms.max(1);
        self
    }

    /// 由样本经验分位数导出超时上界；样本不足时返回 None
    ///
    /// 要求 ≥ `MIN_SAMPLES_FOR_EMPIRICAL` 个样本：经验分位数的分辨率由样本量
    /// 决定，样本太少时 p95 实际等于最大值（一个离群点就顶满），不可信。
    ///
    /// 用 `p95 × 1.2` 而非 `p99 × k`：p99 需要 20+ 样本才有意义，而 p95 在
    /// 12 个样本时已有 0.6 个样本的分辨率。1.2 倍于 p95 覆盖了「比历史最差
    /// 情况再差一点」的余量，足以吸收新出现的抖动。
    /// 启用经验分位数所需的最小样本数
    ///
    /// 取 20 而非更小的值：经验分位数的**分辨率**由样本量决定，样本过少时
    /// p95 会退化为「最大值」（n=12 时 p95 索引 11 = max；n<20 基本必然如此），
    /// 那等价于「用最大值当下限」——一个离群样本就能把超时顶满，比固定倍数
    /// 还不稳。20 是 p95 首次获得真实分辨率的位置（n=20 → 索引 18，非 max）。
    const MIN_SAMPLES_FOR_EMPIRICAL: usize = 20;
    const EMPIRICAL_MARGIN_NUM: u64 = 6; // 1.2 = 6/5
    const EMPIRICAL_MARGIN_DEN: u64 = 5;

    fn empirical_ceiling(samples: &[u16]) -> Option<u64> {
        if samples.len() < Self::MIN_SAMPLES_FOR_EMPIRICAL {
            return None;
        }
        let mut v: Vec<u64> = samples.iter().map(|s| *s as u64).collect();
        v.sort_unstable();
        // p95 位置：向上取整，保证「至少覆盖 95% 的观测」
        let idx = ((v.len() as u64 * 95).div_ceil(100) as usize).clamp(1, v.len()) - 1;
        let p95 = v[idx];
        Some(p95 * Self::EMPIRICAL_MARGIN_NUM / Self::EMPIRICAL_MARGIN_DEN)
    }

    /// 记录一次成功 RTT，更新全局先验（EWMA）
    ///
    /// 权重取 **1/16** 而非常见的 1/4：全局先验只服务于「无历史的新节点」，
    /// 它错了会让一批新节点集体用错超时，故必须**极难被单次观测带偏**。
    ///
    /// 实测对比（先验 800ms，来了一个 9000ms 的异常样本）：
    /// ```text
    /// α=1/4  → 2850ms（+256%，单次异常把先验推高 3.5 倍）
    /// α=1/8  → 1825ms（+128%）
    /// α=1/16 → 1312ms（+64%）
    /// ```
    /// 再叠加 `max_step` 上限：任何单次观测最多把先验抬高 1/3，杜绝离群值主导。
    /// 代价是收敛慢（需约 30~50 个样本才跟上真实分布），但先验本身只需
    /// 「大致正确」——真正的精度由各节点自己的 `rtt_ms` 提供。
    pub fn observe(&self, rtt_ms: u16) {
        let prev = self.global_ewma_ms.load(Ordering::Relaxed);
        let next = if prev == 0 {
            rtt_ms as u32
        } else {
            // α=1/16，再以「单次最多抬升 1/3」封顶，杜绝离群值主导
            let ewma = prev.saturating_mul(15).saturating_add(rtt_ms as u32) / 16;
            let cap = prev.saturating_add(prev / 3).max(1);
            ewma.min(cap)
        };
        self.global_ewma_ms.store(next, Ordering::Relaxed);
    }

    /// 全局先验（0 = 尚无任何样本）
    pub fn global_baseline_ms(&self) -> u32 {
        self.global_ewma_ms.load(Ordering::Relaxed)
    }

    /// 计算某节点本次探测的超时（毫秒）
    ///
    /// `node` 的延迟是该节点自己的最近一次成功值——它反映「这条线路有多快」，
    /// 比全局统计更能预测「它现在还该不该在这个时间内回应」。
    pub fn timeout_ms_for(&self, node: Option<&NodeProbe>) -> u64 {
        self.timeout_ms_for_with(node, None)
    }

    /// 画像感知版：传入该节点近期的成功延迟样本后自动选择余量
    ///
    /// 样本不足时画像为 `Unknown`，用基准倍数——此时**无法**区分「天生慢」
    /// 与「抖动」，保守起见不额外放宽。这是有意的：宁可少优化，也不能在
    /// 信息不足时做出错误判断。
    pub fn timeout_ms_for_with(
        &self,
        node: Option<&NodeProbe>,
        samples: Option<&[u16]>,
    ) -> u64 {
        let samples = samples.unwrap_or(&[]);
        let profile = LatencyProfile::classify(samples, self.global_baseline_ms() as u64);
        // 画像修正余量：相对慢的节点基线本就大，需成比例放宽
        let slack = profile.slack_adjust(self.slack);

        // 样本充分时**改用经验分位数**替代固定倍数——这是「用得越久越准」的落点。
        //
        // 固定 3×median 对多数节点是过度宽松：实测 203 节点中
        // `3×median / 经验p95` 的中位数为 1.78（即余量比实际需要宽 78%），
        // 87% 的节点都能收紧。巴西节点 p95=1371ms 却要等 2682ms 才发现失效。
        //
        // 改用 `p95 × 1.2` 后：既覆盖历史观测到的全部抖动（1.2 倍于 p95），
        // 又不必为一个罕见离群点付出 3 倍代价。样本越少越接近经验分位数，
        // 故冷启动期（小样本）仍走固定倍数——那时经验分位数不可信。
        let empirical = Self::empirical_ceiling(samples);
        let baseline = node
            .and_then(|n| n.rtt_ms)
            .map(|r| r as u32)
            .or_else(|| {
                let g = self.global_baseline_ms();
                if g > 0 {
                    Some(g)
                } else {
                    None
                }
            })
            .unwrap_or(self.cold_start_ms as u32);

        // 上下界由 **fleet 中位数 × 比例** 导出，而非写死毫秒数。
        // 这是跨机场自适应的关键：fleet 50ms → floor 100ms（快节点快速判定）；
        // fleet 800ms → floor 1600ms（慢节点不会被自身速度误杀）。
        // 500ms 绝对下限兜底「fleet 极快时 floor 退化到毫秒级」的极端情况。
        let anchor = if self.global_baseline_ms() > 0 {
            self.global_baseline_ms() as f64
        } else {
            // 冷启动：用当前节点自身基线当锚，避免全部退化为兜底值
            baseline as f64
        };
        let floor = (anchor * self.floor_ratio).max(500.0);
        // `RelativelySlow` 已证实在「稳定地慢」，多等一会远小于误杀可用节点
        let ceil = match profile {
            LatencyProfile::RelativelySlow => (anchor * self.ceil_ratio * 2.0).max(floor),
            _ => (anchor * self.ceil_ratio).max(floor),
        };

        // 连续失败时收紧：失效节点通常立即失败（连接被拒），无需等满余量。
        // 封顶 1 倍——收到 floor 保护，且不把偶发抖动误判为快速失效。
        // 基准超时：经验分位数优先（样本充分时），否则用「基线 × 余量」
        let anchor_timeout = match empirical {
            Some(t) => t,
            None => baseline.saturating_mul(slack) as u64,
        };

        let shrink = 1u32 << node.map(|n| n.fail_streak).unwrap_or(0).min(1);
        let raw = anchor_timeout / shrink as u64;
        (raw as f64).clamp(floor, ceil) as u64
    }
}

/// 单节点探测态
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeProbe {
    pub tag: String,
    /// 最近一次成功延迟（毫秒）。None = 从未成功或已失效
    pub rtt_ms: Option<u16>,
    /// 最近一次成功的时间戳（毫秒）
    pub last_ok_at: Option<i64>,
    /// 最近一次探测失败的时间戳（毫秒）；故障转移的判据。
    /// 与 `last_ok_at` 比较可知「最近一次探测究竟成功还是失败」。
    pub last_failed_at: Option<i64>,
    /// 连续失败次数
    pub fail_streak: u32,
    pub tier: ProbeTier,
    /// 下次应探测的时间戳（毫秒，含抖动）
    pub next_due_at: i64,
    /// 分层间隔基准（用户可配；随节点走以支持按组差异化）
    pub intervals: TierIntervals,
    /// 近期成功延迟样本（环形缓冲，容量 `RTT_SAMPLE_CAP`）
    ///
    /// 用途：`LatencyProfile` 据此区分「天生慢」与「抖动大」——这是自适应
    /// 超时能自动适配任意机场（而非只适配本机实测数据）的关键。
    /// 只存成功样本：失败节点没有「延迟」可言。
    pub rtt_samples: Vec<u16>,
    /// 最近一次有效吞吐测速下载速度（字节/秒；None 表示尚未测速）
    #[serde(default)]
    pub download_bps: Option<u64>,
    /// 最近一次吞吐测速时间戳（毫秒；用于计算时间衰减）
    #[serde(default)]
    pub speed_tested_at: Option<i64>,
    /// 节点在线可靠性估计 p(成功)（仅内存态，0..1；新节点从先验起步）
    ///
    /// 每次探测成功/失败都按 EWMA 更新，并按时间向先验衰减。相比「每次故障
    /// 转移 +80ms」的加性记账，它同时表达「失败频率」与「恢复程度」：偶发
    /// 超时只造成小幅下降，连续成功会自然回升；订阅整批换新后新节点直接
    /// 从先验起步，不依赖任何历史。
    #[serde(skip)]
    pub p_ok: f32,
    /// p_ok 最近一次更新时间（毫秒）
    #[serde(skip)]
    pub p_ok_at: Option<i64>,
    /// 节点协议类型（小写，如 "hysteria2" / "vless" / "anytls"，仅内存态用于协议级连续翻车退避）
    #[serde(skip)]
    pub protocol: Option<String>,
    /// 主实例真实路径 RTT 的 EWMA（毫秒，仅内存态）
    ///
    /// 与 `rtt_samples`（轻平面复用连接样本）分开记账：轻平面测的是测试内核里
    /// 的热连接，主实例测的是用户真实内核里新建连接的延迟，两者可能差数倍
    /// （实测：轻平面 90ms 的节点在主实例上 400ms+）。评分取两者较大值，避免
    /// 「测试面很快、真实路径很慢」的节点持续压过真实可用的候选。
    #[serde(skip)]
    pub hot_rtt_ms: Option<f32>,
    /// 主实例真实路径 RTT 最近一次更新时间（毫秒）
    #[serde(skip)]
    pub hot_rtt_at: Option<i64>,
    #[serde(skip)]
    pub evidence: super::quality::Evidence,
}

/// 测速权重有效期（7 天）：超过该时长后权重完全衰减回中性 1.0，避免陈旧测速长期绑架选点
pub const SPEED_WEIGHT_MAX_AGE_MS: i64 = 7 * 24 * 3600 * 1000;
/// 高速节点最大等效延迟折扣因子（0.60 = 最多折算 40% 延迟优势，防止极高延迟节点强行反超低延迟节点）
pub const SPEED_MIN_FACTOR: f64 = 0.60;
/// 低速/0 速节点最大等效延迟惩罚因子（1.50 = 明显拉大极慢节点与高速节点的等效差距）
pub const SPEED_SLOW_PENALTY_MAX: f64 = 1.50;
/// 测速权重中性基准带宽（Mbps）：低于此值惩罚，高于此值按对数平滑折扣
const SPEED_NEUTRAL_MBPS: f64 = 5.0;
/// 测速折扣封顶带宽（Mbps）：100 Mbps（12.5 MB/s）即取得最大折扣 `SPEED_MIN_FACTOR`
const SPEED_CAP_MBPS: f64 = 100.0;

/// 在线可靠性模型的先验成功率与先验强度（新节点/长期无观测节点从这里起步）
pub const RELIABILITY_PRIOR: f32 = 0.95;
/// 可靠性估计向先验衰减的半衰期（20 分钟）：节点长期不被观测时逐渐回到中性先验
pub const RELIABILITY_HALF_LIFE_MS: i64 = 20 * 60 * 1000;
/// 单次成功/失败对 p_ok 的更新步长（失败步长更大：故障证据更重）
const RELIABILITY_ALPHA_SUCCESS: f32 = 0.05;
const RELIABILITY_ALPHA_FAILURE: f32 = 0.15;
/// 失败概率折算成等效延迟的代价（500ms）：一次失败约等于用户感知一次可重试的卡顿
pub const FAILURE_EQUIV_COST_MS: f32 = 500.0;

/// 协议级短期连续翻车统计窗口（5 分钟）：避免单类协议遇运营商 QoS 时在多节点间连环踩雷
pub const PROTOCOL_FAILOVER_WINDOW_MS: i64 = 5 * 60 * 1000;
/// 触发协议级短期退避所需的最少不同翻车节点数（单节点偶发波动不惩罚全协议）
pub const PROTOCOL_FAILOVER_TRIGGER_NODES: usize = 2;
/// 协议级退避窗口（15 分钟线性衰减归零，过后恢复协议正常优先级）
pub const PROTOCOL_PENALTY_WINDOW_MS: i64 = 15 * 60 * 1000;
/// 协议级退避基础等效延迟惩罚（+120ms，足够在拥塞期临时让位于稳定 TCP 兜底节点）
pub const PROTOCOL_PENALTY_BASE_MS: u16 = 120;

/// 刚切出节点的软惩罚窗口（20 分钟线性衰减归零，抑制 A→B→A 往返乒乓）
pub const SWITCH_OUT_PENALTY_WINDOW_MS: i64 = 20 * 60 * 1000;
/// 刚切出节点的基础等效延迟惩罚（+80ms，足够阻止刚换出的旧节点因微小抖动立即回弹）
pub const SWITCH_OUT_PENALTY_BASE_MS: u16 = 80;

/// 计算吞吐测速对延迟评分的乘数因子（纯函数，便于单测）
///
/// - 因子 `< 1.0` 表示高速加权（等效延迟更低、更优先）；
/// - 因子 `== 1.0` 表示中性（无测速记录或已过期，完全退化为纯延迟排序）；
/// - 因子 `> 1.0` 表示极慢/0 速轻度惩罚。
pub fn speed_weight_factor(download_bps: Option<u64>, tested_at: Option<i64>, now: i64) -> f64 {
    let (Some(bps), Some(ts)) = (download_bps, tested_at) else {
        return 1.0;
    };
    let age = (now - ts).max(0);
    if age >= SPEED_WEIGHT_MAX_AGE_MS {
        return 1.0;
    }

    let mbps = (bps as f64) * 8.0 / 1_000_000.0;
    let base_factor = if mbps < SPEED_NEUTRAL_MBPS {
        SPEED_SLOW_PENALTY_MAX
            - (mbps / SPEED_NEUTRAL_MBPS) * (SPEED_SLOW_PENALTY_MAX - 1.0)
    } else {
        let norm = ((mbps / SPEED_NEUTRAL_MBPS).ln()
            / (SPEED_CAP_MBPS / SPEED_NEUTRAL_MBPS).ln())
        .clamp(0.0, 1.0);
        1.0 - norm * (1.0 - SPEED_MIN_FACTOR)
    };

    // 在有效期内随时间流逝向 1.0 线性衰减
    let freshness = 1.0 - (age as f64 / SPEED_WEIGHT_MAX_AGE_MS as f64);
    1.0 + (base_factor - 1.0) * freshness
}

/// 单节点评分明细（解释层：区分测试口径与真实路径口径）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScoreDetail {
    /// 轻平面稳定延迟（复用热连接，节点卡片默认展示口径）
    pub light_ms: Option<u16>,
    /// 主实例真实路径 EWMA（新鲜期内）
    pub hot_ms: Option<u16>,
    /// 综合等效评分（速度权重 + 可靠性/协议惩罚后）
    pub score: Option<u16>,
}

/// RTT 样本环形容量
///
/// 取 32 而非 8：经验分位数的**分辨率**由样本数决定——8 个样本时 p95 的
/// 位置只有 0.4 个样本的分辨率（实际等于最大值），一个离群点就能顶满超时。
/// 实测本机 341 节点的样本数 p50=5 / max=13，从未达到 20，故此前任何基于
/// 分位数的推导都不可靠；容量提到 32 并配合持久化，样本会随使用自然累积。
///
/// 存储代价可接受：370 节点 × 32 × 2B ≈ 24KB（持久化后同一量级）。
pub const RTT_SAMPLE_CAP: usize = 32;

/// 选点稳定延迟中位数窗口：取最近 N 次成功样本（奇数免插值，抗 1~2 次离群抖动且快速响应线路变化）
pub const STABLE_RTT_WINDOW: usize = 5;

/// 热路径 RTT 参与评分的有效期（20 分钟）：守卫每 10s 实测当前节点，正常远短于该值；
/// 延长有效期可让预检写回的候选真实路径 RTT 持久生效，避免 5 分钟后过期又反复触发无效预检
pub const HOT_RTT_FRESH_MS: i64 = 20 * 60 * 1000;

/// 热路径 RTT 的 EWMA 连续混合窗口（5 分钟）：超过该间隔的新样本不再与旧样本做 EWMA 混合，
/// 直接重置为新观测，避免 15~19 分钟前的晚高峰旧样本继续拖累当前评分
pub const HOT_RTT_EWMA_CONTINUITY_MS: i64 = 5 * 60 * 1000;

/// 热路径超出轻平面差值的全额保持期（5 分钟）：5 分钟内按 100% 计入 `max(light, hot)`，
/// 5~20 分钟之间超出部分线性衰减回归轻平面，防止预检单次瞬时抖动雪藏好节点 20 分钟
const HOT_RTT_EXCESS_FULL_HOLD_MS: i64 = 5 * 60 * 1000;

/// 热路径 RTT EWMA 平滑系数（新样本权重 0.4：两个样本后即明显偏向新观测，又能滤单次抖动）
const HOT_RTT_EWMA_ALPHA: f32 = 0.4;

impl NodeProbe {
    pub fn new(tag: &str, now: i64) -> Self {
        Self::with_intervals(tag, now, TierIntervals::default())
    }

    /// 指定分层间隔构造
    pub fn with_intervals(tag: &str, now: i64, intervals: TierIntervals) -> Self {
        Self {
            tag: tag.to_string(),
            rtt_ms: None,
            last_ok_at: None,
            last_failed_at: None,
            fail_streak: 0,
            tier: ProbeTier::Standby,
            // 首轮抖动：避免启动瞬间 370 个节点同时开火（这正是旧架构的脉冲）
            next_due_at: now
                + Self::jitter_offset(tag, intervals.standby_ms),
            intervals,
            rtt_samples: Vec::with_capacity(RTT_SAMPLE_CAP),
            download_bps: None,
            speed_tested_at: None,
            p_ok: RELIABILITY_PRIOR,
            p_ok_at: None,
            protocol: None,
            hot_rtt_ms: None,
            evidence: Default::default(),
            hot_rtt_at: None,
        }
    }

    /// 记入一条 RTT 样本（环形，满则丢弃最旧的）
    fn push_sample(&mut self, rtt_ms: u16) {
        if self.rtt_samples.len() >= RTT_SAMPLE_CAP {
            self.rtt_samples.remove(0);
        }
        self.rtt_samples.push(rtt_ms);
    }

    /// 该节点的延迟画像（`fleet_median_ms` 为全体节点中位数，0 = 尚无全局样本）
    pub fn latency_profile(&self, fleet_median_ms: u64) -> LatencyProfile {
        LatencyProfile::classify(&self.rtt_samples, fleet_median_ms)
    }

    /// 本层基准间隔（读用户覆盖，非硬编码）
    pub fn base_interval_ms(&self) -> i64 {
        match self.tier {
            ProbeTier::Active => self.intervals.active_ms,
            ProbeTier::Standby => self.intervals.standby_ms,
            ProbeTier::Cooling => self.intervals.cooling_ms,
        }
    }

    /// 哈希抖动偏移（0..interval 毫秒）
    ///
    /// 用 tag 哈希而非随机数：同一节点每次重启的相位稳定，探测节奏可预期；
    /// 不同节点相位散开，把 370 次探测摊平到整个间隔窗口而非挤在 t=0。
    pub fn jitter_offset(tag: &str, interval_ms: i64) -> i64 {
        if interval_ms <= 0 {
            return 0;
        }
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in tag.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x1000_0000_01b3);
        }
        (h % interval_ms as u64) as i64
    }

    /// 是否已到探测时间
    pub fn is_due(&self, now: i64) -> bool {
        now >= self.next_due_at
    }

    /// 记录一次成功
    pub fn record_success(&mut self, rtt_ms: u16, now: i64) {
        self.evidence.light_ok = Some(now);
        self.evidence.suspect = 0;
        self.record_reliability(true, now);
        self.push_sample(rtt_ms);
        self.rtt_ms = Some(rtt_ms);
        self.last_ok_at = Some(now);
        self.fail_streak = 0;
        // 成功即脱离 Cooling
        if self.tier == ProbeTier::Cooling {
            self.tier = ProbeTier::Standby;
        }
        self.schedule_next(now, None);
    }

    /// 记录一次「主实例实测」延迟（健康守卫/切换预检回写）
    ///
    /// 与 `record_success` 的区别：守卫经主实例测得的是冷连接延迟，而轻平面测的是
    /// 复用连接（热连接）延迟；若直接无条件写入 `rtt_samples`，会让当前活跃节点
    /// 携带偏高的冷连接样本与候选池里的热连接样本竞争，导致被误判「不够快」。
    ///
    /// 因此此处仅更新存活态（`last_ok_at`、`fail_streak=0`、`tier=Active`），
    /// 延迟进入独立的 `hot_rtt_ms` EWMA（参与评分，见 [`Self::effective_score_ms`]）；
    /// 仅当节点尚无轻平面延迟基线（`rtt_ms.is_none()`，如冷启动或刚从失败恢复）时
    /// 才回填一次延迟作为保底基线，且不推迟 `next_due_at`，让轻平面按 60s Active
    /// 节奏继续提供同口径的热连接样本。
    pub fn record_observed(&mut self, rtt_ms: u16, now: i64) {
        if self.rtt_ms.is_none() {
            self.push_sample(rtt_ms);
            self.rtt_ms = Some(rtt_ms);
        }
        self.record_hot_rtt(rtt_ms, now);
        self.tier = ProbeTier::Active;
    }

    /// 只记账主实例真实路径 RTT（切换前预检使用，不改变探测分层）
    pub fn record_hot_rtt(&mut self, rtt_ms: u16, now: i64) {
        self.evidence.main_ok = Some(now);
        self.record_reliability(true, now);
        let prev_fresh = self
            .hot_rtt_at
            .is_some_and(|at| (0..=HOT_RTT_EWMA_CONTINUITY_MS).contains(&(now - at)));
        let ewma = match self.hot_rtt_ms {
            Some(prev) if prev_fresh => prev + HOT_RTT_EWMA_ALPHA * (rtt_ms as f32 - prev),
            _ => rtt_ms as f32,
        };
        self.hot_rtt_ms = Some(ewma.clamp(1.0, u16::MAX as f32));
        self.hot_rtt_at = Some(now);
        self.last_ok_at = Some(now);
        self.fail_streak = 0;
    }

    /// 新鲜的热路径 RTT（四舍五入为毫秒）；无观测或已过期返回 `None`
    pub fn hot_rtt(&self, now: i64) -> Option<u16> {
        let at = self.hot_rtt_at?;
        let age = now - at;
        if !(0..=HOT_RTT_FRESH_MS).contains(&age) {
            return None;
        }
        self.hot_rtt_ms
            .map(|v| v.round().clamp(1.0, u16::MAX as f32) as u16)
    }

    /// 更新在线可靠性估计：先按半衰期向先验衰减，再按结果做一步 EWMA
    fn record_reliability(&mut self, success: bool, now: i64) {
        let decayed = self.decayed_p_ok(now);
        let alpha = if success {
            RELIABILITY_ALPHA_SUCCESS
        } else {
            RELIABILITY_ALPHA_FAILURE
        };
        let target = if success { 1.0 } else { 0.0 };
        self.p_ok = (decayed + alpha * (target - decayed)).clamp(0.0, 1.0);
        self.p_ok_at = Some(now);
    }

    fn decayed_p_ok(&self, now: i64) -> f32 {
        match self.p_ok_at {
            Some(at) if now > at => {
                let keep = 0.5f64.powf((now - at) as f64 / RELIABILITY_HALF_LIFE_MS as f64);
                (RELIABILITY_PRIOR as f64
                    + (self.p_ok as f64 - RELIABILITY_PRIOR as f64) * keep) as f32
            }
            _ => self.p_ok,
        }
    }

    /// 可靠性折算的等效延迟惩罚（毫秒）：`(1 - p_ok) × 失败代价`。
    /// 偶发失败的代价随成功恢复与时间衰减自然下降，无需固定窗口。
    pub fn reliability_penalty_ms(&self, now: i64) -> u16 {
        ((1.0 - self.decayed_p_ok(now)) * FAILURE_EQUIV_COST_MS)
            .round()
            .clamp(0.0, u16::MAX as f32) as u16
    }

    /// 记录一次失败（按分类退避）
    ///
    /// **立即作废该节点的延迟**：`rtt_ms` / `last_ok_at` 必须清空。保留旧值
    /// 会造成一个致命后果——已断线的节点仍以「上次的成功延迟」参与最优评选，
    /// 持续被选为最优，用户因此卡死在死节点上（实测复现：节点 A 连续两次
    /// 失败后 `best_of` 仍返回 A，故障转移完全不触发）。
    ///
    /// 迟滞只应作用于「两个都健康的节点之间比谁快」，绝不能凌驾于
    /// 「当前节点是否还活着」之上——后者是可用性问题，前者是优化问题。
    ///
    /// **Active 层例外**：当前正在使用的节点失败时**不退避**（见
    /// [`Self::pin_active`]）——退避会让故障转移延迟随失败次数指数增长。
    pub fn record_failure(&mut self, class: FailureClass, now: i64) {
        self.evidence.light_ok = None;
        self.record_reliability(false, now);
        // 作废旧延迟：失败即视为「当前不可用」
        self.rtt_ms = None;
        self.last_ok_at = None;
        self.hot_rtt_ms = None;
        self.hot_rtt_at = None;
        // 显式记录「最近一次探测失败」——故障转移的判据。
        // 不能靠 rtt_ms.is_none() 推断：从未探测过的新节点同样是 None，
        // 会被误判为失效而触发无谓切换。
        self.last_failed_at = Some(now);

        self.fail_streak = self.fail_streak.saturating_add(1);
        if self.tier == ProbeTier::Active {
            // 当前节点：保持 Active 层探测间隔，不进长退避，以便尽快确认恢复
            self.next_due_at = now + self.intervals.active_ms;
            return;
        }

        // 连续失败即降为 Cooling（成功时自动回升 Standby）
        self.tier = ProbeTier::Cooling;
        self.schedule_next(now, Some(class));
    }

    /// 最近一次探测是否失败过（故障转移判据）
    ///
    /// 只认「探过且失败」，不认「从未探过」——后者是信息缺失而非失效。
    pub fn last_probe_failed(&self) -> bool {
        match (self.last_failed_at, self.last_ok_at) {
            (Some(f), o) => o.map_or(true, |ok| f > ok),
            (None, _) => false,
        }
    }

    /// 导出给前端展示的延迟值：
    /// - 最近一次探测失败 → `Some(0)`（前端显示「超时」）
    /// - 最近一次探测成功 → `Some(rtt_ms as u32)`（> 0）
    /// - 从未探测过 → `None`（前端显示「未测」）
    pub fn display_latency_ms(&self) -> Option<u32> {
        if self.last_probe_failed() {
            Some(0)
        } else {
            self.rtt_ms.filter(|&r| r > 0).map(u32::from)
        }
    }

    /// 计算下次探测时间（基准间隔 × 退避倍数 × 抖动）
    fn schedule_next(&mut self, now: i64, class: Option<FailureClass>) {
        let base = self.base_interval_ms();
        // 指数退避：30s → 60s → 120s ... 上限 1h；再按失败分类加速
        let shift = self.fail_streak.min(7); // 2^7=128，30s×128≈64min，由 min 钳到 1h
        let weight = class.map(|c| c.backoff_weight()).unwrap_or(1) as i64;
        // 抖动只作用于「基准间隔」而非「退避后总量」：否则大 jitter 可能让
        // 第 N 次失败的下次探测时间早于第 N-1 次，退避形同虚设（单测已捕获）。
        // 这样 base 仍是退避下界，offset 落在 [base, 2*base)，
        // 退避倍数增长时 offset 必然同步增长 —— 单调不减得以保持。
        let jitter_span = base;
        let offset = base
            .saturating_add(Self::jitter_offset(&self.tag, jitter_span))
            .saturating_mul(1i64 << shift)
            .saturating_mul(weight)
            .min(3_600_000);
        self.next_due_at = now + offset;
    }

    /// 有效延迟：仅当结果新鲜（`max_age_ms` 内成功过）才返回
    ///
    /// 陈旧的"最优"比没有最优更危险——按陈旧数据切换会把用户切到已下线的节点。
    pub fn effective_rtt(&self, now: i64, max_age_ms: i64) -> Option<u16> {
        let last = self.last_ok_at?;
        if now - last > max_age_ms {
            return None;
        }
        self.rtt_ms
    }

    /// 稳定延迟估计：样本充足时取最近 `STABLE_RTT_WINDOW` 次成功样本的**中位数**，否则退回最近一次值
    ///
    /// 选点输入若是「最后一次成功 RTT」单样本，抖动节点一次偶发低值即可成为
    /// 全场最优，随后被切走、恢复常态后又切回——形成以驻留期为周期的 A↔B 振荡；
    /// 若取全部 32 样本，则会因过往数小时的高延迟历史锁死当前好节点。
    /// 因此仅取最近 5 个样本：既能免疫 1~2 次偶发离群值，又能快速响应真实线路改善。
    pub fn stable_rtt(&self) -> Option<u16> {
        if self.rtt_samples.len() >= 4 {
            let start = self.rtt_samples.len().saturating_sub(STABLE_RTT_WINDOW);
            let mut v: Vec<u16> = self.rtt_samples[start..].to_vec();
            v.sort_unstable();
            let mid = v.len() / 2;
            Some(if v.len() % 2 == 0 {
                ((v[mid - 1] as u32 + v[mid] as u32) / 2) as u16
            } else {
                v[mid]
            })
        } else {
            self.rtt_ms
        }
    }

    /// 新鲜性门控 + 稳定延迟估计（选点专用：`best_of` 与 selector 当前节点取值）
    pub fn effective_rtt_stable(&self, now: i64, max_age_ms: i64) -> Option<u16> {
        let last = self.last_ok_at?;
        if now - last > max_age_ms {
            return None;
        }
        self.stable_rtt()
    }

    /// 记录一次吞吐测速结果（仅更新速率权重缓存，不改变节点探活健康态）
    pub fn record_speed(&mut self, download_bps: u64, tested_at: i64) {
        self.download_bps = Some(download_bps);
        self.speed_tested_at = Some(tested_at);
    }

    /// 计算带测速权重与在线可靠性惩罚的等效延迟评分，返回 `(real_rtt_ms, weighted_score_ms)`
    ///
    /// 仍以 `effective_rtt_stable` 为健康准入门槛：非新鲜/失效节点返回 `None`，
    /// 测速再快的死节点也绝不参与优选。真实延迟取轻平面稳定值与主实例热路径
    /// 观测（新鲜期内）的**较大者**：测试面很快但真实路径很慢的节点不应因此占优。
    /// 评分 = 等效延迟 × 测速权重 + `(1 - p_ok) × 失败代价`，p_ok 由每次探测结果在线更新。
    pub fn effective_score_ms(&self, now: i64, max_age_ms: i64) -> Option<(u16, u16)> {
        let light_rtt = self.effective_rtt_stable(now, max_age_ms)?;
        let real_rtt = match (self.hot_rtt(now), self.hot_rtt_at) {
            (Some(hot), Some(at)) if hot > light_rtt => {
                let age = (now - at).max(0);
                if age <= HOT_RTT_EXCESS_FULL_HOLD_MS {
                    hot
                } else {
                    let decay_span = (HOT_RTT_FRESH_MS - HOT_RTT_EXCESS_FULL_HOLD_MS).max(1) as f64;
                    let remain = ((HOT_RTT_FRESH_MS - age).max(0) as f64) / decay_span;
                    let excess = ((hot - light_rtt) as f64 * remain).round() as u16;
                    light_rtt.saturating_add(excess)
                }
            }
            (Some(hot), _) => light_rtt.max(hot),
            (None, _) => light_rtt,
        };
        let factor = speed_weight_factor(self.download_bps, self.speed_tested_at, now);
        let base_score = ((real_rtt as f64) * factor)
            .round()
            .clamp(1.0, u16::MAX as f64) as u16;
        let penalty = self.reliability_penalty_ms(now);
        Some((real_rtt, base_score.saturating_add(penalty)))
    }

    /// 纯轻平面口径综合评分（不含热路径 RTT）：用于在当前节点热路径正常、
    /// 候选尚无热路径观测时做同口径初筛，避免热路径冷建连基线与轻平面热连接基线直接比对引发误判
    pub fn light_score_ms(&self, now: i64, max_age_ms: i64) -> Option<(u16, u16)> {
        let light_rtt = self.effective_rtt_stable(now, max_age_ms)?;
        let factor = speed_weight_factor(self.download_bps, self.speed_tested_at, now);
        let base_score = ((light_rtt as f64) * factor)
            .round()
            .clamp(1.0, u16::MAX as f64) as u16;
        let penalty = self.reliability_penalty_ms(now);
        Some((light_rtt, base_score.saturating_add(penalty)))
    }

    /// 在 fresh 窗口内是否有过一次探测样本（成功或失败皆算）
    ///
    /// 扫池收敛的覆盖判据：「全员探过一轮」不要求全员健康——失败节点同样
    /// 提供了确定信息（排除出候选），等待它们重探只会推迟收敛。
    pub fn has_fresh_sample(&self, now: i64, max_age_ms: i64) -> bool {
        let last = self.last_ok_at.max(self.last_failed_at);
        matches!(last, Some(t) if now - t <= max_age_ms)
    }

    /// 记录一次「手动测延迟失败」（用户在代理页手动触发的批量延迟测试）
    ///
    /// 与 [`Self::record_failure`] 的区别：**不增 fail_streak、不进退避**。
    /// 手动批量测试在主实例拥塞、瞬态抖动下会产生大量 delay=0，若照单全收，
    /// 一次误操作就能把健康节点推入 30s×2^n 的深退避，自动切换长期缺少
    /// 新鲜候选（全 Hold），恢复需要数分钟到更久。
    /// 只作废延迟并保留 last_failed_at（故障转移判据语义不变：当前节点
    /// 手测失败仍可触发 emergency 切换）。
    pub fn record_manual_failure(&mut self, now: i64) {
        self.evidence.light_ok = None;
        self.record_reliability(false, now);
        self.rtt_ms = None;
        self.last_ok_at = None;
        self.hot_rtt_ms = None;
        self.hot_rtt_at = None;
        self.last_failed_at = Some(now);
    }
}



/// 节点延迟表
#[derive(Debug, Default)]
pub struct ProbeTable {
    pub profile: super::quality::Profile,
    pub generation: u64,
    nodes: HashMap<String, NodeProbe>,
    intervals: TierIntervals,
    /// 各协议近期翻车节点记录：protocol -> Vec<(node_tag, ts)>
    protocol_failovers: HashMap<String, Vec<(String, i64)>>,
    /// 各协议最近触发协议级退避的时间戳
    protocol_backoff_at: HashMap<String, i64>,
    /// 近期常规优选切出的旧节点时间戳：node_tag -> switch_out_at_ms
    recent_switch_outs: HashMap<String, i64>,
}

pub struct Scores<'a> {
    table: &'a ProbeTable,
    profile: super::quality::Profile,
}
impl std::ops::Deref for Scores<'_> {
    type Target = ProbeTable;
    fn deref(&self) -> &Self::Target {
        self.table
    }
}
impl Scores<'_> {
    pub fn effective_score_for(&self, tag: &str, now: i64, max_age_ms: i64) -> Option<(u16, u16)> {
        let n = self.nodes.get(tag)?;
        let (real_rtt, score) = n.effective_score_ms(now, max_age_ms)?;
        let score = self.profile.cost(n, real_rtt, score, now);
        let proto_penalty = self.protocol_penalty_ms(n.protocol.as_deref(), now);
        let switch_penalty = self.switch_out_penalty_ms(tag, now);
        Some((
            real_rtt,
            score
                .saturating_add(proto_penalty)
                .saturating_add(switch_penalty),
        ))
    }
    pub fn effective_score_for_current(
        &self,
        tag: &str,
        now: i64,
        max_age_ms: i64,
    ) -> Option<(u16, u16)> {
        let n = self.nodes.get(tag)?;
        let (real_rtt, score) = n.effective_score_ms(now, max_age_ms)?;
        let score = self.profile.cost(n, real_rtt, score, now);
        let proto_penalty = self.protocol_penalty_ms(n.protocol.as_deref(), now);
        Some((real_rtt, score.saturating_add(proto_penalty)))
    }
    pub fn light_score_for(&self, tag: &str, now: i64, max_age_ms: i64) -> Option<(u16, u16)> {
        let n = self.nodes.get(tag)?;
        let (light_rtt, score) = n.light_score_ms(now, max_age_ms)?;
        let score = self.profile.cost(n, light_rtt, score, now);
        let proto_penalty = self.protocol_penalty_ms(n.protocol.as_deref(), now);
        let switch_penalty = self.switch_out_penalty_ms(tag, now);
        Some((light_rtt, score.saturating_add(proto_penalty).saturating_add(switch_penalty)))
    }
    pub fn light_score_for_current(
        &self,
        tag: &str,
        now: i64,
        max_age_ms: i64,
    ) -> Option<(u16, u16)> {
        let n = self.nodes.get(tag)?;
        let (light_rtt, score) = n.light_score_ms(now, max_age_ms)?;
        let score = self.profile.cost(n, light_rtt, score, now);
        let proto_penalty = self.protocol_penalty_ms(n.protocol.as_deref(), now);
        Some((light_rtt, score.saturating_add(proto_penalty)))
    }
    pub fn ranked_scored(
        &self,
        members: &[String],
        now: i64,
        max_age_ms: i64,
    ) -> Vec<(String, u16, u16)> {
        let mut ranked: Vec<(String, u16, u16)> = members
            .iter()
            .filter_map(|tag| {
                self.effective_score_for(tag, now, max_age_ms)
                    .map(|(real_rtt, score)| (tag.clone(), real_rtt, score))
            })
            .collect();
        ranked.sort_by(|a, b| {
            a.2.cmp(&b.2)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.0.cmp(&b.0))
        });
        if self.profile == super::quality::Profile::Shadow && ranked.len() > 1 {
            let shadow = ranked.iter().min_by_key(|(tag, rt, score)| {
                super::quality::Profile::Interactive.cost(&self.nodes[tag], *rt, *score, now)
            });
            if let Some((tag, _, _)) = shadow {
                let (count, brier) = self.nodes[tag].evidence.calibration();
                log::debug!(
                    "[quality] shadow_changed={} samples={} brier={:.4}",
                    tag != &ranked[0].0,
                    count,
                    brier
                );
            }
        }
        ranked
    }
}
impl ProbeTable {
    pub fn scores(&self, profile: Option<super::quality::Profile>) -> Scores<'_> {
        Scores {
            table: self,
            profile: profile.unwrap_or(self.profile),
        }
    }
    pub fn new() -> Self {
        Self {
            profile: Default::default(),
            generation: 0,
            nodes: HashMap::new(),
            intervals: TierIntervals::default(),
            protocol_failovers: HashMap::new(),
            protocol_backoff_at: HashMap::new(),
            recent_switch_outs: HashMap::new(),
        }
    }

    /// 批量同步节点协议类型（小写），供协议级短期连续翻车退避使用
    pub fn set_protocols(&mut self, protocols: impl IntoIterator<Item = (String, String)>) {
        for (tag, proto) in protocols {
            if let Some(n) = self.nodes.get_mut(&tag) {
                n.protocol = Some(proto.to_ascii_lowercase());
            }
        }
    }

    /// 记录一次协议级翻车：5 分钟内 ≥ 2 个不同同协议节点翻车时激活该协议的短期退避
    fn record_protocol_failover(&mut self, tag: &str, protocol: &str, now: i64) {
        let proto = protocol.to_ascii_lowercase();
        if proto.is_empty() {
            return;
        }
        let entries = self.protocol_failovers.entry(proto.clone()).or_default();
        entries.retain(|(_, ts)| now - *ts >= 0 && now - *ts < PROTOCOL_FAILOVER_WINDOW_MS);
        if let Some(existing) = entries.iter_mut().find(|(t, _)| t == tag) {
            existing.1 = now;
        } else {
            entries.push((tag.to_string(), now));
        }
        if entries.len() >= PROTOCOL_FAILOVER_TRIGGER_NODES {
            let prev = self.protocol_backoff_at.insert(proto.clone(), now);
            if prev.is_none_or(|p| now - p >= PROTOCOL_FAILOVER_WINDOW_MS) {
                log::warn!(
                    "[probe] 协议 [{}] 在 5 分钟内已有 {} 个不同节点翻车，激活 {} 分钟短期退避 (+{}ms 线性衰减)",
                    proto,
                    entries.len(),
                    PROTOCOL_PENALTY_WINDOW_MS / 60_000,
                    PROTOCOL_PENALTY_BASE_MS
                );
            }
        }
    }

    /// 计算协议级短期退避带来的等效延迟惩罚（线性衰减至 0）
    pub fn protocol_penalty_ms(&self, protocol: Option<&str>, now: i64) -> u16 {
        let Some(proto) = protocol else {
            return 0;
        };
        let Some(&triggered_at) = self.protocol_backoff_at.get(&proto.to_ascii_lowercase()) else {
            return 0;
        };
        let age = now - triggered_at;
        if !(0..PROTOCOL_PENALTY_WINDOW_MS).contains(&age) {
            return 0;
        }
        let ratio = 1.0 - (age as f64 / PROTOCOL_PENALTY_WINDOW_MS as f64);
        ((PROTOCOL_PENALTY_BASE_MS as f64) * ratio).round() as u16
    }

    /// 记录一次常规优选切出，给旧节点施加短期软惩罚以抑制 A→B→A 往返乒乓
    pub fn record_switch_out(&mut self, tag: &str, now: i64) {
        self.recent_switch_outs.insert(tag.to_string(), now);
        self.recent_switch_outs.retain(|_, ts| {
            let age = now - *ts;
            (0..SWITCH_OUT_PENALTY_WINDOW_MS).contains(&age)
        });
    }

    /// 清除指定节点的切出软惩罚（当节点重新切入、手选或故障转移成为当前活跃节点时调用）
    pub fn clear_switch_out(&mut self, tag: &str) {
        self.recent_switch_outs.remove(tag);
    }

    /// 计算近期切出节点带来的软惩罚（在 `SWITCH_OUT_PENALTY_WINDOW_MS` 内线性衰减归零）
    pub fn switch_out_penalty_ms(&self, tag: &str, now: i64) -> u16 {
        let Some(&switched_at) = self.recent_switch_outs.get(tag) else {
            return 0;
        };
        let age = now - switched_at;
        if !(0..SWITCH_OUT_PENALTY_WINDOW_MS).contains(&age) {
            return 0;
        }
        let remain =
            (SWITCH_OUT_PENALTY_WINDOW_MS - age) as f64 / SWITCH_OUT_PENALTY_WINDOW_MS as f64;
        ((SWITCH_OUT_PENALTY_BASE_MS as f64) * remain).round() as u16
    }

    /// 计算节点综合评分（含测速权重、单节点近期翻车惩罚、协议级短期退避与切出软惩罚）
    pub fn effective_score_for(&self, tag: &str, now: i64, max_age_ms: i64) -> Option<(u16, u16)> {
        self.scores(None).effective_score_for(tag, now, max_age_ms)
    }

    /// 计算当前活跃节点的综合评分（不含切出软惩罚，避免节点经故障转移/手选回到 current 后自我虚高）
    pub fn effective_score_for_current(
        &self,
        tag: &str,
        now: i64,
        max_age_ms: i64,
    ) -> Option<(u16, u16)> {
        self.scores(None)
            .effective_score_for_current(tag, now, max_age_ms)
    }

    /// 计算节点纯轻平面口径综合评分（含测速权重、可靠性惩罚、协议退避与切出软惩罚，不含热路径 RTT）
    pub fn light_score_for(&self, tag: &str, now: i64, max_age_ms: i64) -> Option<(u16, u16)> {
        self.scores(None).light_score_for(tag, now, max_age_ms)
    }

    /// 计算当前活跃节点的纯轻平面口径综合评分（不含切出软惩罚与热路径 RTT）
    pub fn light_score_for_current(
        &self,
        tag: &str,
        now: i64,
        max_age_ms: i64,
    ) -> Option<(u16, u16)> {
        self.scores(None)
            .light_score_for_current(tag, now, max_age_ms)
    }

    /// 单节点评分明细（解释层：区分轻平面口径与真实路径口径）
    ///
    /// `light_ms` 是卡片默认展示的测试延迟（复用热连接、稳定中位数），
    /// `hot_ms` 是主实例真实路径 EWMA；`score` 是进入选点比较的综合等效分。
    /// 节点不存在或非新鲜时对应字段为 None。
    pub fn score_detail(&self, tag: &str, now: i64, max_age_ms: i64) -> ScoreDetail {
        let Some(n) = self.nodes.get(tag) else {
            return ScoreDetail::default();
        };
        let light_ms = n.effective_rtt_stable(now, max_age_ms);
        ScoreDetail {
            light_ms,
            hot_ms: n.hot_rtt(now),
            score: if light_ms.is_some() {
                self.effective_score_for(tag, now, max_age_ms).map(|(_, s)| s)
            } else {
                None
            },
        }
    }

    /// 设置分层间隔（用户配置的 interval 入口）
    ///
    /// 只影响**尚未进入退避**的节点；已退避的节点按自身节奏走完，
    /// 避免用户改设置后立刻打断既有退避（那会造成一轮探测突发）。
    pub fn reset_network(&mut self, now: i64) {
        let ranked: Vec<_> = self
            .nodes
            .iter()
            .filter(|(_, n)| n.tier != ProbeTier::Active)
            .filter_map(|(tag, n)| n.rtt_ms.map(|r| (tag.clone(), r, r)))
            .collect();
        let reserves: std::collections::HashSet<_> = self
            .nodes
            .values()
            .filter(|n| n.tier == ProbeTier::Active)
            .flat_map(|n| self.candidates(&ranked, &n.tag, true, now, 1))
            .collect();
        self.generation = self.generation.wrapping_add(1);
        self.protocol_failovers.clear();
        self.protocol_backoff_at.clear();
        self.recent_switch_outs.clear();
        for n in self.nodes.values_mut() {
            let mut next = NodeProbe::with_intervals(&n.tag, now, n.intervals);
            next.protocol = n.protocol.take();
            next.evidence.endpoint = std::mem::take(&mut n.evidence.endpoint);
            next.evidence.source = n.evidence.source.take();
            next.evidence.fingerprint = n.evidence.fingerprint;
            if n.tier == ProbeTier::Active {
                next.tier = ProbeTier::Active;
                next.next_due_at = now;
            } else if reserves.contains(&n.tag) {
                next.tier = ProbeTier::Standby;
                next.next_due_at = now.saturating_sub(1);
            }
            *n = next;
        }
    }

    /// 最多选择三个相关性低的备用节点，正常时保留排名第一的节点。
    /// 每个节点最多比较三组固定长度的历史记录。
    pub fn candidates(
        &self,
        ranked: &[(String, u16, u16)],
        current: &str,
        emergency: bool,
        now: i64,
        limit: usize,
    ) -> Vec<String> {
        let mut chosen = Vec::<String>::new();
        for _ in 0..limit {
            let best = ranked
                .iter()
                .filter(|(tag, _, _)| tag != current && !chosen.contains(tag))
                .min_by_key(|(tag, _, score)| {
                    let Some(n) = self.get(tag) else {
                        return u32::MAX;
                    };
                    let cost = chosen
                        .iter()
                        .map(String::as_str)
                        .chain(emergency.then_some(current))
                        .filter_map(|t| self.get(t))
                        .map(|other| {
                            n.evidence.shared_risk(&other.evidence, now)
                                + 150
                                    * u32::from(
                                        n.protocol.is_some() && n.protocol == other.protocol,
                                    )
                        })
                        .max()
                        .unwrap_or_default();
                    u32::from(*score) + cost
                });
            let Some((tag, _, _)) = best else {
                break;
            };
            chosen.push(tag.clone());
        }
        chosen
    }

    pub fn reconcile_active(&mut self, active: &std::collections::HashSet<String>, now: i64) {
        for (tag, n) in &mut self.nodes {
            if active.contains(tag) {
                if n.tier != ProbeTier::Active {
                    n.next_due_at = now;
                }
                n.tier = ProbeTier::Active;
            } else if n.tier == ProbeTier::Active {
                n.tier = if n.last_probe_failed() {
                    ProbeTier::Cooling
                } else {
                    ProbeTier::Standby
                };
            }
        }
    }

    pub fn set_intervals(&mut self, intervals: TierIntervals) {
        self.intervals = intervals;
        for n in self.nodes.values_mut() {
            n.intervals = intervals;
        }
    }

    pub fn intervals(&self) -> TierIntervals {
        self.intervals
    }

    /// 全量重设节点集（订阅刷新后调用）
    ///
    /// 保留仍在集合内的节点历史（避免刷新订阅导致全部节点重回"未测"，
    /// 那会让启动瞬间 370 个节点同时成为待探测项——重新制造脉冲）。
    pub fn reset_to(&mut self, tags: &[String], now: i64) {
        let incoming: std::collections::HashSet<&str> = tags.iter().map(|s| s.as_str()).collect();
        // 移除已消失的节点及其残留切出惩罚
        self.nodes.retain(|tag, _| incoming.contains(tag.as_str()));
        self.recent_switch_outs
            .retain(|tag, _| incoming.contains(tag.as_str()));
        // 新增节点（已存在的保留原状态）
        for tag in tags {
            self.nodes
                .entry(tag.clone())
                .or_insert_with(|| NodeProbe::with_intervals(tag, now, self.intervals));
        }
    }

    pub fn get(&self, tag: &str) -> Option<&NodeProbe> {
        self.nodes.get(tag)
    }

    /// 检查节点是否存在于表中
    pub fn contains(&self, tag: &str) -> bool {
        self.nodes.contains_key(tag)
    }

    pub fn get_mut(&mut self, tag: &str) -> Option<&mut NodeProbe> {
        self.nodes.get_mut(tag)
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// 迭代全部节点
    pub fn iter(&self) -> impl Iterator<Item = &NodeProbe> {
        self.nodes.values()
    }

    /// 取出当前到期的节点 tag（并顺带把它们推后，防止同轮重复派发）
    pub fn take_due(&mut self, now: i64, max_count: usize) -> Vec<String> {
        let mut due: Vec<String> = self
            .nodes
            .values()
            .filter(|n| n.is_due(now))
            .map(|n| n.tag.clone())
            .collect();
        due.sort_by_key(|tag| {
            let n = &self.nodes[tag];
            (n.tier != ProbeTier::Active, n.next_due_at, tag.clone())
        });
        due.truncate(max_count);
        // 派发后推后，避免本轮内被重复选中。
        // 用完整基准间隔（而非 /4）：/4 会让刚失败的节点 7 秒后又被重探，
        // 与退避设计（30s 起指数增长）相冲突。
        for tag in &due {
            if let Some(n) = self.nodes.get_mut(tag) {
                n.next_due_at = now + n.base_interval_ms();
            }
        }
        due
    }

    /// 将指定节点提升为 Active 层（当前选中 / pinned）
    pub fn promote(&mut self, tags: &[String], now: i64) {
        for tag in tags {
            if let Some(n) = self.nodes.get_mut(tag) {
                n.tier = ProbeTier::Active;
                n.schedule_next(now, None);
            }
        }
    }

    /// 标记「内核当前正在使用的节点」：提为 Active、立即到期、且锁定不退避
    ///
    /// 与 `promote` 的区别：这里把 `next_due_at` 直接设为 now（立即探测），
    /// 并清零 `fail_streak`——当前节点必须是故障转移信号的**首个**来源，
    /// 不能因为之前失败过就被推到退避队列末尾。
    ///
    /// **只在内核当前选择发生变化时调用**（probe 调度器保证）：若每轮无条件
    /// 调用，next_due_at 恒被归零 → 当前节点以 tick 节奏（1Hz）被反复探测，
    /// 60 倍于 Active 层设计间隔。
    /// 将非 `keep_tag` 的其它 Active 节点降级，保证全表 Active 层唯一性（DRY 公共方法）
    fn demote_other_actives(&mut self, keep_tag: &str, now: Option<i64>) {
        for (name, n) in self.nodes.iter_mut() {
            if name != keep_tag && n.tier == ProbeTier::Active {
                if n.fail_streak > 0 || n.last_probe_failed() {
                    n.tier = ProbeTier::Cooling;
                    n.fail_streak = n.fail_streak.max(1);
                    if let Some(t) = now {
                        n.schedule_next(t, None);
                    }
                } else {
                    n.tier = ProbeTier::Standby;
                }
            }
        }
    }

    pub fn pin_active(&mut self, tag: &str, now: i64) {
        self.demote_other_actives(tag, Some(now));
        if let Some(n) = self.nodes.get_mut(tag) {
            n.tier = ProbeTier::Active;
            n.fail_streak = 0;
            n.next_due_at = now;
        }
    }

    /// 保留其他分组的活跃节点，切后两秒独立复验。
    pub fn pin_active_deferred(&mut self, tag: &str, now: i64) {
        if let Some(n) = self.nodes.get_mut(tag) {
            n.tier = ProbeTier::Active;
            n.next_due_at = now + 2_000;
        }
    }

    /// 稳态触碰：仅确保节点处于 Active 层（失败不退避），**不改下次探测时间**
    ///
    /// 当前节点的探测节奏由三层保证：(1) 守卫每秒经主实例实测并
    /// `record_observed` 回写（顺带把探测面到期时间推后一个 Active 间隔）；
    /// (2) 探测面按 Active 层 60s 间隔正常轮转；(3) 失败时 Active 层不退避。
    /// 因此稳态无需也不应把 next_due_at 归零——那会把探测配额放大 60 倍。
    pub fn touch_active(&mut self, tag: &str) {
        if let Some(n) = self.nodes.get_mut(tag) {
            n.tier = ProbeTier::Active;
        }
    }

    /// 节点失效触发故障转移时调用：强制将该死节点从 Active 降级为 Cooling、
    /// 作废当前延迟并按失败分类施加退避（单节点可靠性已由 `record_failure` 记账）
    /// （注：调用前 record_failure 已累加过 fail_streak，此处仅用 max(1) 兜底，避免双重累加）
    pub fn demote_failed_active(&mut self, tag: &str, class: FailureClass, now: i64) {
        let mut proto = None;
        if let Some(n) = self.nodes.get_mut(tag) {
            n.rtt_ms = None;
            n.last_ok_at = None;
            n.hot_rtt_ms = None;
            n.hot_rtt_at = None;
            n.last_failed_at = Some(now);
            n.fail_streak = n.fail_streak.max(1);
            n.tier = ProbeTier::Cooling;
            n.schedule_next(now, Some(class));
            proto = n.protocol.clone();
        }
        if let Some(p) = proto {
            self.record_protocol_failover(tag, &p, now);
        }
    }

    /// 记录一次已确认的故障转移，用于协议级相关性退避
    /// （单节点可靠性由 p_ok 记账，这里只关心“同协议是否在多节点连环翻车”）
    pub fn record_failover(&mut self, tag: &str, now: i64) {
        let proto = self.nodes.get(tag).and_then(|n| n.protocol.clone());
        if let Some(p) = proto {
            self.record_protocol_failover(tag, &p, now);
        }
    }

    /// 更新指定节点的最近吞吐测速缓存（供自动优选测速加权使用）
    pub fn update_speed(&mut self, tag: &str, download_bps: u64, tested_at: i64) {
        if let Some(n) = self.nodes.get_mut(tag) {
            n.record_speed(download_bps, tested_at);
        }
    }

    /// 从持久化测速历史批量回填各节点的吞吐速率（启动回填时调用）
    pub fn restore_speeds(
        &mut self,
        records: &HashMap<String, crate::core::stats_db::SpeedtestRecord>,
    ) {
        for (tag, rec) in records {
            if let Some(n) = self.nodes.get_mut(tag) {
                n.record_speed(rec.download_bps, rec.tested_at);
            }
        }
    }

    /// 按等效评分排序全部新鲜候选（含切换预检需要的前 N 名）
    ///
    /// 排序规则：等效评分 `weighted_score_ms` 最小优先 → 同分按真实延迟 `real_rtt_ms`
    /// 最小优先 → 仍同分按 `tag` 字典序取小者，保证结果稳定可复现。
    pub fn ranked_scored(
        &self,
        members: &[String],
        now: i64,
        max_age_ms: i64,
    ) -> Vec<(String, u16, u16)> {
        self.scores(None).ranked_scored(members, now, max_age_ms)
    }

    /// 选出最优节点（含等效评分）：返回 `(tag, real_rtt_ms, weighted_score_ms)`
    pub fn best_of_scored(
        &self,
        members: &[String],
        now: i64,
        max_age_ms: i64,
    ) -> Option<(String, u16, u16)> {
        self.ranked_scored(members, now, max_age_ms)
            .into_iter()
            .next()
    }

    /// 选出最优节点：在成员中挑综合评分最优且结果新鲜的
    ///
    /// 返回 `(tag, real_rtt_ms)`。当节点无测速记录或测速已过期时，完全退化为
    /// [`NodeProbe::effective_rtt_stable`]（近期样本中位数）纯延迟排序；有新鲜测速
    /// 记录时，速度越快等效评分越低（权重越高）。同分时按真实延迟与 tag 字典序兜底。
    pub fn best_of(&self, members: &[String], now: i64, max_age_ms: i64) -> Option<(String, u16)> {
        self.best_of_scored(members, now, max_age_ms)
            .map(|(tag, real_rtt, _)| (tag, real_rtt))
    }

    /// 健康节点统计：(结果新鲜的节点数, 总节点数)
    pub fn health_summary(&self, now: i64, max_age_ms: i64) -> (usize, usize) {
        let healthy = self
            .nodes
            .values()
            .filter(|n| n.effective_rtt(now, max_age_ms).is_some())
            .count();
        (healthy, self.nodes.len())
    }

    /// 导出全部已探测节点的展示延迟快照（供前端 `latencyMap` 镜像同步）
    pub fn latency_snapshot(&self) -> std::collections::HashMap<String, u32> {
        self.nodes
            .iter()
            .filter_map(|(tag, n)| n.display_latency_ms().map(|ms| (tag.clone(), ms)))
            .collect()
    }

    /// members 中在 fresh 窗口内有过探测样本（成功或失败）的节点数
    ///
    /// 扫池收敛的覆盖计数：达到 `members.len()` 即一轮扫池完成。
    pub fn fresh_sample_count(&self, members: &[String], now: i64, max_age_ms: i64) -> usize {
        members
            .iter()
            .filter(|tag| {
                self.nodes
                    .get(*tag)
                    .map(|n| n.has_fresh_sample(now, max_age_ms))
                    .unwrap_or(false)
            })
            .count()
    }

    /// 扫池收敛覆盖数计算：
    /// 判定哪些节点已被本轮扫池覆盖。
    /// 覆盖条件（满足任一即算）：
    /// 1. 本轮上弦（armed_at）之后有过探测记录（无论成功或失败）；
    /// 2. 处于 Cooling 冷却退避状态（已知失效，无需等待其长退避完成）；
    /// 3. 在 fresh_ms 窗口内有新鲜样本。
    pub fn convergence_covered_count(&self, members: &[String], armed_at: i64, now: i64, fresh_ms: i64) -> usize {
        members
            .iter()
            .filter(|tag| {
                let Some(n) = self.nodes.get(*tag) else {
                    return false;
                };
                let probed_after_armed = n
                    .last_ok_at
                    .max(n.last_failed_at)
                    .map_or(false, |t| t >= armed_at);
                let in_cooling_backoff = n.tier == ProbeTier::Cooling && n.fail_streak > 0 && n.next_due_at > now;
                let fresh = n.has_fresh_sample(now, fresh_ms);
                probed_after_armed || in_cooling_backoff || fresh
            })
            .count()
    }

    /// 新鲜成功成员列表（保持传入顺序，负载均衡轮换用）
    ///
    /// 判据与 [`NodeProbe::effective_rtt_stable`] 一致（窗口内有成功记录），
    /// 另排除「最近一次探测失败」的成员——它们已知死亡，轮换过去只是再死一次
    /// （与 emergency_candidate 的排除语义对齐）。
    pub fn fresh_success_members(&self, members: &[String], now: i64, max_age_ms: i64) -> Vec<String> {
        members
            .iter()
            .filter(|tag| {
                self.nodes
                    .get(*tag)
                    .map(|n| n.effective_rtt_stable(now, max_age_ms).is_some() && !n.last_probe_failed())
                    .unwrap_or(false)
            })
            .cloned()
            .collect()
    }

    /// 紧急候选：当前节点已确认失效、且没有任何新鲜健康节点时的退路
    ///
    /// 语义：**困守一个已确认死亡的节点 = 100% 断网；尝试一个陈旧/未知节点
    /// 至少有概率恢复**。因此这里故意放宽「新鲜」要求，分两级：
    /// 1. **陈旧成功**：`stale_ms` 窗口内成功过、且最近一次探测未失败的成员
    ///    中取最快（曾可用，最可能恢复）；
    /// 2. **从未探测**：表中没有任何探测记录的成员（未知好过已知死亡）。
    ///
    /// 最近一次探测失败（已知死亡）的节点两级都不返回——切过去只是再死一次。
    /// 调用方（守卫/选点器）仅在 `current_failed` 时使用；应急切换不受驻留期
    /// 与增益阈值约束（见 `selector::decide` 的 emergency 分支）。
    ///
    /// `stale_ms` 建议取 `fresh_ms * 10`（与 `restore_from` 的历史宽限同量级）。
    pub fn emergency_candidate(
        &self,
        members: &[String],
        now: i64,
        stale_ms: i64,
    ) -> Option<String> {
        // 第一级：陈旧成功（快者优先；同速按 tag 字典序保证可复现）
        let stale_best = members
            .iter()
            .filter_map(|tag| {
                let n = self.nodes.get(tag)?;
                if n.last_probe_failed() {
                    return None;
                }
                let ok_at = n.last_ok_at?;
                if now - ok_at > stale_ms {
                    return None;
                }
                n.rtt_ms.map(|rtt| (tag.clone(), rtt))
            })
            .min_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
            .map(|(tag, _)| tag);
        if stale_best.is_some() {
            return stale_best;
        }
        // 第二级：从未探测过的成员（按成员顺序取第一个，稳定可复现）
        members.iter().find(|tag| {
            self.nodes
                .get(tag.as_str())
                .map(|n| {
                    n.rtt_ms.is_none() && n.last_ok_at.is_none() && !n.last_probe_failed()
                })
                .unwrap_or(false)
        }).cloned()
    }

    /// 兜底轮换候选：当某自动策略组（`custom-*` / `*-auto`）全员既不满足新鲜度、
    /// 又因历史/近期探测失败导致 `emergency_candidate` 返回 `None` 时调用。
    ///
    /// 按最近一次失败时间**最久远者优先**挑选 `!= exclude` 的真实成员（未失败者最先，
    /// 其次失败时间最旧），保证自动分组在确认死亡后总能向其他成员轮换尝试恢复，
    /// 而不是永久锁死在同一个已失效节点上。
    pub fn fallback_rotation_candidate(&self, members: &[String], exclude: &str) -> Option<String> {
        let mut tracked: Vec<(&str, i64, usize)> = Vec::new();
        let mut untracked_first: Option<&str> = None;

        for (idx, tag) in members.iter().enumerate() {
            if tag == exclude || crate::commands::speedtest::is_builtin_or_special_group(tag) {
                continue;
            }
            if let Some(n) = self.nodes.get(tag.as_str()) {
                let fail_ts = n.last_failed_at.unwrap_or(i64::MIN);
                tracked.push((tag.as_str(), fail_ts, idx));
            } else if untracked_first.is_none() {
                untracked_first = Some(tag.as_str());
            }
        }

        if let Some((tag, _, _)) = tracked
            .into_iter()
            .min_by_key(|&(_, fail_ts, idx)| (fail_ts, idx))
        {
            return Some(tag.to_string());
        }
        untracked_first.map(|s| s.to_string())
    }

    /// 从持久化记录回填历史（启动时调用）
    ///
    /// 与 `reset_to` 的分工：先 `reset_to` 建立当前节点集，再 `restore_from`
    /// 填回历史。**只回填仍然新鲜的记录**——回填陈旧延迟会让启动首轮就按
    /// 过期数据选点，把用户切到已下线的节点。
    pub fn restore_from(&mut self, records: &[crate::core::stats_db::ProbeStateRecord], now: i64, max_age_ms: i64) {
        for r in records {
            let Some(n) = self.nodes.get_mut(&r.node_tag) else {
                continue; // 节点已随订阅刷新消失
            };
            n.rtt_ms = r.rtt_ms;
            n.last_ok_at = r.last_ok_at;
            n.fail_streak = r.fail_streak;
            // 回填历史样本：经验分位数需跨重启累积，否则用户每次重启都退回
            // 「样本不足」状态，永远无法收敛
            n.rtt_samples = r.rtt_samples.iter().copied().take(RTT_SAMPLE_CAP).collect();
            // 仍然新鲜的失败计数保留（继续退避），过期记录视为无效
            if n
                .last_ok_at
                .map(|t| now - t > max_age_ms)
                .unwrap_or(true)
            {
                n.rtt_ms = None;
                n.last_ok_at = None;
            }
            if n.fail_streak > 0 {
                n.tier = ProbeTier::Cooling;
            }
        }
    }

    /// 导出当前全部状态（落盘用）
    pub fn snapshot(&self) -> Vec<crate::core::stats_db::ProbeStateRecord> {
        self.nodes
            .values()
            .map(|n| crate::core::stats_db::ProbeStateRecord {
                node_tag: n.tag.clone(),
                rtt_ms: n.rtt_ms,
                last_ok_at: n.last_ok_at,
                fail_streak: n.fail_streak,
                rtt_samples: n.rtt_samples.clone(),
            })
            .collect()
    }
}



#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000_000;

    fn tags(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("node-{i:03}")).collect()
    }

    #[test]
    fn network_reset_expires_evidence_and_prioritizes_diverse_reserve() {
        let mut t = ProbeTable::new();
        let names = tags(4);
        t.reset_to(&names, NOW);
        for (i, name) in names.iter().enumerate() {
            let n = t.get_mut(name).unwrap();
            n.record_success(40 + i as u16, NOW);
            n.evidence.endpoint = if i < 2 {
                "shared".into()
            } else {
                "other".into()
            };
            n.evidence.observe(true, NOW);
            n.download_bps = Some(1_000_000);
        }
        let active = [names[0].clone(), names[3].clone()].into_iter().collect();
        t.reconcile_active(&active, NOW);
        assert_eq!(t.iter().filter(|n| n.tier == ProbeTier::Active).count(), 2);
        let ranked = t.ranked_scored(&names, NOW, 10000);
        assert_eq!(
            t.candidates(&ranked, &names[0], true, NOW, 1),
            vec![names[2].clone()]
        );
        t.reset_network(NOW + 1);
        assert_eq!(t.generation, 1);
        assert!(t.iter().all(|n| n.download_bps.is_none()
            && n.rtt_ms.is_none()
            && n.evidence.light_ok.is_none()));
        let due = t.take_due(NOW + 1, 3);
        assert!(due[..2].iter().all(|n| active.contains(n)));
        assert!(due[2] == names[2] || due[2] == names[1]);
    }

    #[test]
    fn group_scores_are_independent_and_shadow_keeps_legacy_order() {
        use super::super::quality::Profile;
        let mut t = ProbeTable::new();
        let names = tags(2);
        t.reset_to(&names, NOW);
        t.get_mut(&names[0]).unwrap().record_success(50, NOW);
        t.get_mut(&names[1]).unwrap().record_success(200, NOW);
        t.update_speed(&names[0], 250_000, NOW);
        t.update_speed(&names[1], 20_000_000, NOW);
        let best = |profile| {
            t.scores(Some(profile)).ranked_scored(&names, NOW, 10_000)[0]
                .0
                .clone()
        };
        assert_eq!(best(Profile::Interactive), names[0]);
        assert_eq!(best(Profile::Download), names[1]);
        assert_eq!(best(Profile::Legacy), best(Profile::Shadow));
    }

    // ---- 紧急候选（2026-10-16：困守死节点 = 100% 断网）----

    #[test]
    fn emergency_candidate_prefers_stale_success_over_unprobed() {
        // 陈旧成功（宽限窗口内）优先于从未探测——曾可用的最可能恢复
        let mut t = ProbeTable::new();
        let members = vec!["A".to_string(), "B".to_string(), "C".to_string()];
        t.reset_to(&members, NOW);
        // A：10 分钟前成功（stale_ms=20min 宽限内）
        t.get_mut("A").unwrap().record_success(800, NOW - 600_000);
        // C：从未探测
        let stale_ms = 1_200_000;
        assert_eq!(
            t.emergency_candidate(&members, NOW, stale_ms).as_deref(),
            Some("A")
        );
    }

    #[test]
    fn emergency_candidate_excludes_known_dead_nodes() {
        // 最近一次探测失败的节点两级都不得返回——切过去只是再死一次
        let mut t = ProbeTable::new();
        let members = vec!["A".to_string(), "B".to_string()];
        t.reset_to(&members, NOW);
        t.get_mut("A").unwrap().record_success(100, NOW - 600_000);
        t.get_mut("A").unwrap().record_failure(FailureClass::Timeout, NOW - 60_000);
        // B：从未探测 → 唯一可试的候选
        assert_eq!(
            t.emergency_candidate(&members, NOW, 1_200_000).as_deref(),
            Some("B")
        );
    }

    #[test]
    fn emergency_candidate_falls_back_to_first_unprobed() {
        // 陈旧成功全部失败后 → 按成员顺序取第一个从未探测的（稳定可复现）
        let mut t = ProbeTable::new();
        let members = vec!["A".to_string(), "B".to_string(), "C".to_string()];
        t.reset_to(&members, NOW);
        t.get_mut("A").unwrap().record_success(500, NOW - 600_000);
        t.get_mut("A").unwrap().record_failure(FailureClass::Timeout, NOW);
        assert_eq!(
            t.emergency_candidate(&members, NOW, 1_200_000).as_deref(),
            Some("B"),
            "A 已死，应退到从未探测的 B"
        );
    }

    #[test]
    fn emergency_candidate_none_when_all_dead() {
        // 全池皆死：无候选可试，返回 None（调用方保持当前并告警）
        let mut t = ProbeTable::new();
        let members = vec!["A".to_string(), "B".to_string()];
        t.reset_to(&members, NOW);
        t.get_mut("A").unwrap().record_failure(FailureClass::Timeout, NOW);
        t.get_mut("B").unwrap().record_failure(FailureClass::Unreachable, NOW);
        assert!(t.emergency_candidate(&members, NOW, 1_200_000).is_none());
    }

    #[test]
    fn emergency_candidate_ignores_stale_beyond_window() {
        // 超出宽限窗口的陈旧成功视为无效（数据太旧，节点可能已更换）
        let mut t = ProbeTable::new();
        let members = vec!["A".to_string()];
        t.reset_to(&members, NOW);
        t.get_mut("A").unwrap().record_success(500, NOW - 3_600_000); // 1 小时前
        assert!(t.emergency_candidate(&members, NOW, 1_200_000).is_none());
    }

    #[test]
    fn jitter_spreads_nodes_across_the_window() {
        // 核心不变量：370 节点不得挤在同一时刻开火（旧架构的探测脉冲）
        let ts = tags(370);
        let window = ProbeTier::Standby.base_interval_ms();
        let offsets: Vec<i64> = ts
            .iter()
            .map(|t| NodeProbe::jitter_offset(t, window))
            .collect();
        // 全部落在窗口内
        assert!(offsets.iter().all(|&o| o >= 0 && o < window));
        // 分布分散：10 个等宽桶，每桶都应有节点（否则说明相位聚集）
        let mut buckets = [0usize; 10];
        for &o in &offsets {
            let idx = ((o as f64 / window as f64) * 10.0) as usize;
            buckets[idx.min(9)] += 1;
        }
        assert!(
            buckets.iter().all(|&c| c > 0),
            "抖动未分散，桶分布 {:?}",
            buckets
        );
    }

    #[test]
    fn jitter_is_deterministic_across_restarts() {
        // 相位稳定：同一节点每次重启抖动一致，探测节奏可预期
        assert_eq!(
            NodeProbe::jitter_offset("node-001", 300_000),
            NodeProbe::jitter_offset("node-001", 300_000)
        );
        assert_eq!(NodeProbe::jitter_offset("x", 0), 0);
        assert_eq!(NodeProbe::jitter_offset("x", -5), 0);
    }

    #[test]
    fn backoff_grows_monotonically_and_is_capped() {
        let mut n = NodeProbe::new("a", NOW);
        let mut last_gap = 0i64;
        for i in 0..10 {
            n.record_failure(FailureClass::Timeout, NOW);
            let gap = n.next_due_at - NOW;
            assert!(gap > 0, "第 {} 次失败后间隔必须为正", i + 1);
            assert!(gap <= 3_600_000, "退避不得超过 1h，实际 {}ms", gap);
            if i > 0 {
                assert!(gap >= last_gap, "退避必须单调不减");
            }
            last_gap = gap;
        }
        assert!(last_gap > 1_800_000, "多次失败后应退避到半小时以上");
    }

    #[test]
    fn failure_class_weight_orders_backoff() {
        // 配置错(Dns)退避应快于瞬态(Tls)
        let mut tls = NodeProbe::new("a", NOW);
        let mut dns = NodeProbe::new("a", NOW);
        tls.record_failure(FailureClass::Tls, NOW);
        dns.record_failure(FailureClass::Dns, NOW);
        assert!(dns.next_due_at > tls.next_due_at);

        // 唯一值得立即重试的是 TLS（旧实现对全部失败重试）
        assert!(FailureClass::Tls.worth_retry_now());
        for c in [
            FailureClass::Timeout,
            FailureClass::Unreachable,
            FailureClass::Dns,
            FailureClass::Unknown,
        ] {
            assert!(!c.worth_retry_now(), "{:?} 不应立即重试", c);
        }
    }

    #[test]
    fn success_resets_streak_and_lifts_cooling() {
        let mut n = NodeProbe::new("a", NOW);
        n.record_failure(FailureClass::Timeout, NOW);
        n.record_failure(FailureClass::Timeout, NOW);
        assert_eq!(n.fail_streak, 2);
        n.record_success(250, NOW);
        assert_eq!(n.fail_streak, 0);
        assert_eq!(n.tier, ProbeTier::Standby, "成功后应脱离 Cooling");
        assert_eq!(n.rtt_ms, Some(250));
        assert_eq!(n.last_ok_at, Some(NOW));
    }

    #[test]
    fn stale_results_are_not_effective() {
        // 陈旧的"最优"比没有最优更危险：会把用户切到已下线节点
        let mut n = NodeProbe::new("a", NOW);
        n.record_success(200, NOW);
        assert_eq!(n.effective_rtt(NOW + 60_000, 120_000), Some(200));
        assert_eq!(n.effective_rtt(NOW + 200_000, 120_000), None);
    }

    #[test]
    fn take_due_is_deterministic_and_does_not_repeat() {
        let mut t = ProbeTable::new();
        let ts = tags(50);
        t.reset_to(&ts, NOW);
        for tag in &ts {
            t.get_mut(tag).unwrap().next_due_at = NOW;
        }
        let first = t.take_due(NOW, 10);
        assert_eq!(first.len(), 10);
        let mut sorted = first.clone();
        sorted.sort();
        assert_eq!(first, sorted, "派发顺序必须稳定可复现");
        let second = t.take_due(NOW, 10);
        assert!(
            !second.iter().any(|t2| first.contains(t2)),
            "同轮重复派发：{:?}",
            second
        );
    }

    #[test]
    fn reset_to_preserves_history_of_surviving_nodes() {
        // 订阅刷新不得让全部节点重回"未测"——那会重新制造启动脉冲
        let mut t = ProbeTable::new();
        t.reset_to(&tags(370), NOW);
        t.get_mut("node-000").unwrap().record_success(180, NOW);

        let mut after = tags(360);
        for i in 0..10 {
            after.push(format!("fresh-{i}"));
        }
        t.reset_to(&after, NOW);

        assert_eq!(
            t.get("node-000").unwrap().rtt_ms,
            Some(180),
            "存活节点历史应保留"
        );
        assert!(t.get("node-369").is_none(), "消失节点应被移除");
        assert!(t.get("fresh-0").is_some(), "新增节点应入表");
        assert_eq!(t.len(), 370);
    }

    #[test]
    fn best_of_ignores_stale_and_is_stable_on_ties() {
        let mut t = ProbeTable::new();
        let ts = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        t.reset_to(&ts, NOW);
        t.get_mut("a").unwrap().record_success(300, NOW);
        t.get_mut("b").unwrap().record_success(200, NOW);
        t.get_mut("c").unwrap().record_success(200, NOW);

        let best = t.best_of(&ts, NOW, 120_000).unwrap();
        assert_eq!(best.1, 200);
        assert_eq!(best.0, "b", "同延迟应按 tag 字典序稳定选取");
        // 全部过期 → 无最优（宁可不动，也不要切到陈旧节点）
        assert!(t.best_of(&ts, NOW + 500_000, 120_000).is_none());
    }

    #[test]
    fn health_summary_counts_only_fresh_successes() {
        let mut t = ProbeTable::new();
        let ts = tags(10);
        t.reset_to(&ts, NOW);
        for tag in ts.iter().take(4) {
            t.get_mut(tag).unwrap().record_success(150, NOW);
        }
        assert_eq!(t.health_summary(NOW, 120_000), (4, 10));
        assert_eq!(t.health_summary(NOW + 500_000, 120_000).0, 0);
    }

    #[test]
    fn promote_marks_active_and_shortens_interval() {
        let mut t = ProbeTable::new();
        let ts = tags(3);
        t.reset_to(&ts, NOW);
        t.promote(&["node-000".to_string()], NOW);
        assert_eq!(t.get("node-000").unwrap().tier, ProbeTier::Active);
        assert_eq!(t.get("node-001").unwrap().tier, ProbeTier::Standby);
        let a = t.get("node-000").unwrap().next_due_at - NOW;
        // 抖动作用于基准间隔 → offset 落在 [base, 2*base)
        let base = ProbeTier::Active.base_interval_ms();
        assert!(
            a >= base && a < 2 * base,
            "Active 下次探测应落在 [{base}, {}), 实际 {a}",
            2 * base
        );
    }

    #[test]
    fn touch_active_keeps_due_time() {
        // 稳态触碰只提层不归零到期时间：否则当前节点以 tick 节奏（1Hz）被
        // 反复探测，60 倍于 Active 层设计间隔（pin 1Hz 过探测回归防线）
        let mut t = ProbeTable::new();
        let ts = tags(1);
        t.reset_to(&ts, NOW);
        t.get_mut("node-000").unwrap().next_due_at = NOW + 45_000;
        t.touch_active("node-000");
        let n = t.get("node-000").unwrap();
        assert_eq!(n.tier, ProbeTier::Active);
        assert_eq!(n.next_due_at, NOW + 45_000, "touch_active 不得改到期时间");
        assert!(!n.is_due(NOW));
    }

    #[test]
    fn stable_rtt_uses_median_against_single_outlier() {
        // 抖动节点一次偶发低值不得成为「最优」：中位数对单次离群免疫
        let mut jittery = NodeProbe::new("j", NOW);
        for rtt in [800u16, 820, 790, 810, 100] {
            jittery.push_sample(rtt);
        }
        jittery.rtt_ms = Some(100); // 最后一次恰为离群低值
        assert_eq!(
            jittery.stable_rtt(),
            Some(800),
            "中位数应忽略单次离群低值"
        );

        // 样本不足时退回最近值（不臆造统计）
        let mut few = NodeProbe::new("f", NOW);
        few.record_success(120, NOW);
        assert_eq!(few.stable_rtt(), Some(120));
    }

    #[test]
    fn best_of_resists_jitter_outlier() {
        // 稳定 300ms 节点 vs 抖动节点（中位 500、末次 100）：
        // 单样本口径下抖动节点会凭末次低值夺优，中位数口径下不会
        let mut t = ProbeTable::new();
        let ts = vec!["steady".to_string(), "jittery".to_string()];
        t.reset_to(&ts, NOW);
        t.get_mut("steady").unwrap().record_success(300, NOW);
        let j = t.get_mut("jittery").unwrap();
        for rtt in [500u16, 510, 495, 505, 100] {
            j.push_sample(rtt);
        }
        j.rtt_ms = Some(100);
        j.last_ok_at = Some(NOW);

        let best = t.best_of(&ts, NOW, 120_000).unwrap();
        assert_eq!(best.0, "steady", "抖动节点的离群低值不得夺得最优");
    }

    #[test]
    fn manual_failure_clears_rtt_without_backoff() {
        // 手动测延迟失败：作废延迟、保留失效判据，但不得推入退避
        let mut t = ProbeTable::new();
        let ts = tags(2);
        t.reset_to(&ts, NOW);
        t.get_mut("node-000").unwrap().record_success(200, NOW);
        let due_before = t.get("node-000").unwrap().next_due_at;

        t.get_mut("node-000").unwrap().record_manual_failure(NOW + 1000);
        let n = t.get("node-000").unwrap();
        assert_eq!(n.rtt_ms, None, "手测失败应作废 rtt");
        assert_eq!(n.last_failed_at, Some(NOW + 1000), "保留故障转移判据");
        assert!(n.last_probe_failed(), "手测失败应可触发 emergency 判定");
        assert_eq!(n.fail_streak, 0, "手测失败不得累计退避计数");
        assert_eq!(
            n.next_due_at, due_before,
            "手测失败不得改变探测节奏"
        );
        assert_ne!(n.tier, ProbeTier::Cooling, "手测失败不得把节点打入 Cooling");
    }
}

#[cfg(test)]
mod adaptive_timeout_tests {
    use super::*;

    const NOW: i64 = 1_700_000_000_000;

    fn node_with(rtt: Option<u16>, samples: &[u16]) -> NodeProbe {
        let mut n = NodeProbe::new("x", NOW);
        n.rtt_ms = rtt;
        n.rtt_samples = samples.to_vec();
        n
    }

    /// 喂样本让全局先验（fleet 中位数代理）收敛到目标值
    fn seeded(target_ms: u16) -> AdaptiveTimeout {
        let a = AdaptiveTimeout::default();
        for _ in 0..64 {
            a.observe(target_ms);
        }
        a
    }

    // ---- 核心：跨机场自适应 ----

    /// 同一个 3×余量，在「快订阅」与「慢订阅」上应给出正比的结果。
    /// 这是相对量纲改造的立论：写死毫秒只会对采样时那一家有效。
    #[test]
    fn timeout_scales_with_fleet_speed_not_hardcoded() {
        let fast = seeded(50); // 欧洲订阅：中位 50ms
        let slow = seeded(800); // 跨太平洋：中位 800ms

        let t_fast = fast.timeout_ms_for(Some(&node_with(Some(50), &[])));
        let t_slow = slow.timeout_ms_for(Some(&node_with(Some(800), &[])));

        assert!(
            t_slow > t_fast * 4,
            "慢订阅的超时应远大于快订阅：{t_slow} vs {t_fast}"
        );
        // 且慢订阅的超时不应被某个写死的上限压平
        assert!(t_slow > 2_000, "慢订阅被硬编码上限压平了：{t_slow}");
    }

    /// 地板：快订阅的节点也必须留抖动余量，但不应像绝对 floor=2000ms 那样
    /// 让 50ms 的节点白等 4 秒。
    #[test]
    fn fast_fleet_gets_small_floor() {
        let a = seeded(50);
        let t = a.timeout_ms_for(Some(&node_with(Some(50), &[])));
        assert!(t < 1_000, "快订阅的 floor 过大：{t}ms（应为 ~2×50=100~500）");
        assert!(t >= 500, "仍需绝对下限防抖：{t}ms");
    }

    /// 冷启动：零样本时用兜底值，但不得崩溃
    #[test]
    fn cold_start_is_safe() {
        let a = AdaptiveTimeout::default();
        let t = a.timeout_ms_for(None);
        assert!(t > 0, "冷启动超时必须为正");
    }

    // ---- 画像：只用相对量纲 ----

    /// 抖动节点：自身 p95 达中位 2 倍
    #[test]
    fn jittery_profile_needs_no_extra_slack() {
        // 中位 800，p95 1600 → jitter=1.0 → Jittery
        let p = LatencyProfile::classify(&[800, 820, 780, 1600, 790], 800);
        assert_eq!(p, LatencyProfile::Jittery);
        // 抖动已由「按倍数放宽」覆盖，无需再加 slack
        assert_eq!(p.slack_adjust(3), 3);
    }

    /// 相对慢：比全体中位数慢 2 倍以上，但自身稳定
    #[test]
    fn relatively_slow_profile_gets_extra_slack() {
        // 中位 1600 稳定，fleet 中位 800 → rel_slow=2.0 → RelativelySlow
        let p = LatencyProfile::classify(&[1600, 1580, 1620, 1610], 800);
        assert_eq!(p, LatencyProfile::RelativelySlow);
        assert_eq!(p.slack_adjust(3), 4, "相对慢的节点需要额外余量");
    }

    /// 同样的绝对延迟，fleet 不同 → 画像不同。这是相对量纲的核心价值。
    #[test]
    fn same_rtt_yields_different_profile_by_fleet() {
        let samples = [1600, 1580, 1620, 1610];
        // 混在大池子里（fleet 800）→ 相对慢
        assert_eq!(
            LatencyProfile::classify(&samples, 800),
            LatencyProfile::RelativelySlow
        );
        // 混在小池子里（fleet 2000）→ 只是典型
        assert_eq!(
            LatencyProfile::classify(&samples, 2000),
            LatencyProfile::Typical
        );
    }

    /// 样本不足时不得妄下判断
    #[test]
    fn insufficient_samples_yield_unknown() {
        assert_eq!(LatencyProfile::classify(&[100, 200], 800), LatencyProfile::Unknown);
        assert_eq!(LatencyProfile::classify(&[], 800), LatencyProfile::Unknown);
    }

    /// 中位快但波动大 → Jittery 优先于 RelativelySlow
    #[test]
    fn jitter_takes_precedence_over_slow() {
        // 中位 1600（慢）但 p95 4000（cv=1.5 抖）→ 抖动是主要矛盾
        let p = LatencyProfile::classify(&[1600, 1610, 1590, 4000, 1605], 800);
        assert_eq!(p, LatencyProfile::Jittery);
    }

    // ---- EWMA 先验抗离群 ----

    #[test]
    fn ewma_resists_single_outlier() {
        let a = AdaptiveTimeout::default();
        for _ in 0..40 {
            a.observe(500);
        }
        let before = a.global_baseline_ms();
        a.observe(9000);
        let after = a.global_baseline_ms();
        assert!(
            after <= before + before / 3,
            "单次异常从 {before} 拉到 {after}，抗抖动不足"
        );
    }

    #[test]
    fn ewma_acts_as_prior_for_new_nodes() {
        let a = seeded(2000);
        let t = a.timeout_ms_for(None);
        assert!(t > 0);
        // 新节点继承全体先验，而非冷启动兜底值
        assert!(t >= 2_000, "新节点未继承先验：{t}");
    }

    // ---- 失败收缩 ----

    #[test]
    fn consecutive_failure_shrinks_timeout() {
        let a = seeded(800);
        let mut n = node_with(Some(800), &[]);
        let normal = a.timeout_ms_for(Some(&n));
        n.fail_streak = 1;
        let shrunk = a.timeout_ms_for(Some(&n));
        assert!(shrunk <= normal, "失败后应收紧：{normal} → {shrunk}");
    }

    /// 相对慢的节点即便连续失败也不得低于地板
    #[test]
    fn shrink_respects_floor() {
        let a = seeded(2000);
        let mut n = node_with(Some(2000), &[]);
        n.fail_streak = 3;
        let t = a.timeout_ms_for(Some(&n));
        assert!(t >= 500, "收缩后跌破地板：{t}");
    }

    /// 样本环容量受控：不会随节点数 × 历史无限膨胀
    #[test]
    fn rtt_samples_ring_is_bounded() {
        let mut n = NodeProbe::new("x", NOW);
        for i in 0..(RTT_SAMPLE_CAP * 3) {
            n.push_sample(100 + i as u16);
        }
        assert_eq!(n.rtt_samples.len(), RTT_SAMPLE_CAP);
    }
}

#[cfg(test)]
mod empirical_timeout_tests {
    use super::*;

    /// 核心承诺：样本不足时用固定倍数（保守），样本充分后切换到经验分位数
    #[test]
    fn small_samples_use_fixed_slack_large_use_empirical() {
        let a = AdaptiveTimeout::default();
        let mut n = NodeProbe::new("x", 0);
        n.rtt_ms = Some(800);

        // 样本不足 12：走固定倍数（3×800=2400）
        let few: Vec<u16> = vec![800, 810, 790, 805, 795];
        let t_few = a.timeout_ms_for_with(Some(&n), Some(&few));
        assert_eq!(t_few, 2400, "样本不足时应走固定倍数");

        // 样本 ≥12 且 p95 远低于 3×median：应收紧。
        // 注意下限：冷启动时 anchor 回退为节点自身基线，floor = 800×2 = 1600，
        // 会盖过经验值（p95×1.2 ≈ 972）——这是有意的「相对下限」保护，
        // 防止超时塌缩到毫秒级。样本累积 + EWMA 起来后 anchor 才是 fleet 中位数。
        let many: Vec<u16> = vec![
            800, 805, 795, 810, 798, 802, 807, 793, 801, 806, 799, 804, 803, 796, 809, 801,
            797, 805, 800, 804,
        ];
        let t_many = a.timeout_ms_for_with(Some(&n), Some(&many));
        assert!(
            t_many < t_few,
            "样本充分后应改用经验分位数并收紧：{t_many} < {t_few}"
        );
        // 稳态节点的 p95≈810×1.2=972 低于相对下限 1600，故结果等于 floor
        assert_eq!(t_many, 1600, "冷启动下相对下限应生效");
    }

    /// fleet EWMA 起来后（多节点样本累积），anchor 才是全池中位数
    #[test]
    fn empirical_takes_effect_once_fleet_baseline_known() {
        let a = AdaptiveTimeout::default();
        // 先喂一批慢节点，让全局 EWMA 抬高（fleet 中位数变大 → floor 抬高）
        for _ in 0..30 {
            a.observe(2000);
        }
        let mut n = NodeProbe::new("fast", 0);
        n.rtt_ms = Some(300);
        // 样本充分且极稳：经验值远低于 floor，应被 floor 托住（防塌缩）
        let steady: Vec<u16> = vec![300, 305, 295, 302, 298, 303, 297, 301, 299, 304, 296, 300];
        let t = a.timeout_ms_for_with(Some(&n), Some(&steady));
        // fleet≈2000 → floor≈4000，任何经验值都会被托到该量级
        assert!(
            t >= 3500,
            "fleet 慢时应托住快节点的超时，避免误杀，实际 {t}"
        );
    }

    /// 抖动大的节点：经验分位数会自然放宽（自动识别「这个节点就是抖」）
    #[test]
    fn jittery_node_gets_larger_empirical_ceiling() {
        let a = AdaptiveTimeout::default();
        let mut n = NodeProbe::new("x", 0);
        n.rtt_ms = Some(800);
        let steady: Vec<u16> = vec![
            800, 805, 795, 802, 798, 803, 797, 801, 799, 804, 796, 800, 806, 794, 802, 800,
            798, 804, 801, 799,
        ];
        // 同样中位数，但一半是离群高值
        let jittery: Vec<u16> = vec![
            800, 2500, 810, 2400, 805, 2600, 795, 2300, 802, 2550, 798, 2200, 806, 2450,
            799, 2350, 803, 2505, 801, 2400,
        ];
        let t_steady = a.timeout_ms_for_with(Some(&n), Some(&steady));
        let t_jit = a.timeout_ms_for_with(Some(&n), Some(&jittery));
        // 稳态：经验 p95≈810×1.2=972 → 落到相对下限 1600
        // 抖动：经验 p95≈2500×1.2=3000 → 高于下限，取 3000+
        // 关键性质：抖动节点的超时**由经验数据决定**，不靠固定倍数兜底
        assert!(
            t_jit > t_steady,
            "抖动节点应获得大于稳态节点的余量：{t_jit} vs {t_steady}"
        );
        assert!(
            t_jit >= 2500,
            "抖动节点的超时应覆盖其历史 p95（约 2500ms），实际 {t_jit}"
        );
    }

    /// 关键收益：固定 3× 对多数节点过度宽松
    #[test]
    fn empirical_is_tighter_than_fixed_slack_for_typical_node() {
        let a = AdaptiveTimeout::default();
        let mut n = NodeProbe::new("x", 0);
        // 巴西节点实测：中位 894，p95 1371，3×median=2682 过度宽松
        n.rtt_ms = Some(894);
        let samples: Vec<u16> = vec![
            894, 900, 890, 1371, 895, 888, 1360, 892, 1371, 897, 891, 1365, 893, 899, 889,
            1370, 896, 887, 1362, 894,
        ];
        let t = a.timeout_ms_for_with(Some(&n), Some(&samples));
        assert!(
            t < 894 * 3,
            "经验分位数应显著紧于固定 3 倍：{t} vs {}",
            894 * 3
        );
    }

    /// 经验分位数不得把超时压到「绝对下限」以下
    ///
    /// floor 是相对量纲（fleet_median × floor_ratio，另有 500ms 绝对兜底），
    /// 故此处断言的是那个绝对兜底——它是防止超时退化成毫秒级的最后防线。
    #[test]
    fn empirical_respects_absolute_floor() {
        let a = AdaptiveTimeout::default();
        let mut n = NodeProbe::new("x", 0);
        n.rtt_ms = Some(20);
        // 极快且极稳的节点：经验 p95×1.2 仅 24ms，必须被兜底托住
        let fast: Vec<u16> = vec![
            20, 21, 19, 22, 20, 21, 19, 20, 22, 21, 19, 20, 21, 20, 22, 19, 21, 20, 19, 21,
        ];
        let t = a.timeout_ms_for_with(Some(&n), Some(&fast));
        assert!(t >= 500, "极快节点的超时 {t} 不应低于 500ms 绝对兜底");
    }

    /// 样本持久化后跨重启回填（这是「用得越久越准」的前提）
    #[test]
    fn samples_survive_snapshot_roundtrip() {
        let mut n = NodeProbe::new("x", 0);
        for i in 0..20u16 {
            n.record_success(800 + i * 5, 0);
        }
        let rec = crate::core::stats_db::ProbeStateRecord {
            node_tag: n.tag.clone(),
            rtt_ms: n.rtt_ms,
            last_ok_at: n.last_ok_at,
            fail_streak: n.fail_streak,
            rtt_samples: n.rtt_samples.clone(),
        };
        // 模拟落库 → 读回 → 重建节点
        let mut t = ProbeTable::new();
        t.reset_to(&["x".to_string()], 0);
        t.restore_from(&[rec], 0, 120_000);
        assert_eq!(
            t.get("x").unwrap().rtt_samples.len(),
            n.rtt_samples.len(),
            "样本必须跨「持久化」往返保留"
        );
    }

    /// 回归：门槛必须是 20 而非更小
    ///
    /// 经验 p95 在 n<20 时退化为「最大值」（n=12 → 索引 11 = max），
    /// 等于拿单个离群样本当下限——比固定倍数更不稳。20 是 p95 首次取得
    /// 真实分辨率的位置。门槛若被下调，本测试会失败。
    #[test]
    fn empirical_threshold_is_guarded_against_quantile_degeneration() {
        assert_eq!(
            AdaptiveTimeout::MIN_SAMPLES_FOR_EMPIRICAL,
            20,
            "低于 20 时 p95 退化为 max，经验值不可信"
        );
        // 实证：n=19 的 p95 必然是 max，n=20 才不是
        let degenerate = [800u16, 2500, 810, 2400, 805, 2600, 795, 2300, 802, 2550, 798, 2200, 806, 2450, 799, 2350, 803, 2505, 801]
            .to_vec();
        let mut with20 = degenerate.clone();
        with20.push(2400);
        let a = AdaptiveTimeout::default();
        let t19 = a.timeout_ms_for_with(None, Some(&degenerate));
        let t20 = a.timeout_ms_for_with(None, Some(&with20));
        assert!(
            t19 > t20,
            "n=19 应被当作「样本不足」而更保守，{t19} vs {t20}"
        );
    }

    /// 样本有界：长期运行不得让节点态无限膨胀
    #[test]
    fn sample_ring_stays_bounded_after_long_run() {
        let mut n = NodeProbe::new("x", 0);
        for i in 0..500u16 {
            n.record_success(1000 + (i % 300) as u16, 0);
        }
        assert_eq!(n.rtt_samples.len(), RTT_SAMPLE_CAP);
    }

    #[test]
    fn convergence_covered_count_includes_cooling_and_fresh() {
        let mut t = ProbeTable::new();
        let members = vec!["live".to_string(), "cooling".to_string(), "unprobed".to_string()];
        t.reset_to(&members, 0);

        let armed_at = 100_000;
        let now = 105_000;
        let fresh_ms = 120_000;

        // live 节点在上弦后探测成功
        t.get_mut("live").unwrap().record_success(200, 102_000);

        // cooling 节点很久以前就失败了（超 120s），且正在退避（next_due_at > now）
        let cooling_node = t.get_mut("cooling").unwrap();
        cooling_node.tier = ProbeTier::Cooling;
        cooling_node.fail_streak = 2;
        cooling_node.last_failed_at = Some(10_000); // 远早于 fresh_ms
        cooling_node.next_due_at = 200_000; // 退避中

        // unprobed 从未探测，未进退避
        assert_eq!(t.convergence_covered_count(&members, armed_at, now, fresh_ms), 2);

        // unprobed 探过失败后也计入覆盖
        t.get_mut("unprobed").unwrap().record_failure(FailureClass::Timeout, 104_000);
        assert_eq!(t.convergence_covered_count(&members, armed_at, now, fresh_ms), 3);
    }

    #[test]
    fn pin_active_enforces_exclusive_active_and_demotes_failed_to_cooling() {
        let mut t = ProbeTable::new();
        let members = vec!["A".to_string(), "B".to_string(), "C".to_string()];
        t.reset_to(&members, 0);

        // 先 pin A 为 Active，且 A 正常成功过
        t.pin_active("A", 1_000);
        t.get_mut("A").unwrap().record_success(200, 1_500);
        assert_eq!(t.get("A").unwrap().tier, ProbeTier::Active);

        // 切到 B：A 未失败，应自动降为 Standby
        t.pin_active("B", 2_000);
        assert_eq!(t.get("A").unwrap().tier, ProbeTier::Standby);
        assert_eq!(t.get("B").unwrap().tier, ProbeTier::Active);

        // B 在 Active 期间探测失败，随后切到 C：B 应降为 Cooling 且排入长退避
        t.get_mut("B").unwrap().record_failure(FailureClass::Timeout, 3_000);
        assert_eq!(t.get("B").unwrap().fail_streak, 1);
        t.pin_active("C", 3_100);
        assert_eq!(t.get("B").unwrap().tier, ProbeTier::Cooling);
        assert_eq!(t.get("C").unwrap().tier, ProbeTier::Active);
        assert!(
            t.get("B").unwrap().next_due_at > 3_100 + 60_000,
            "失败降级为 Cooling 的旧 Active 节点必须排入指数退避，而非继续用 60s Active 间隔"
        );
    }

    #[test]
    fn fallback_rotation_candidate_picks_oldest_failed_and_skips_current() {
        let mut t = ProbeTable::new();
        let members = vec![
            "N1".to_string(),
            "N2".to_string(),
            "N3".to_string(),
            "auto".to_string(),
        ];
        t.reset_to(&members[..3], 10_000);
        t.get_mut("N1").unwrap().record_failure(FailureClass::Timeout, 20_000);
        t.get_mut("N2").unwrap().record_failure(FailureClass::Timeout, 12_000);
        t.get_mut("N3").unwrap().record_failure(FailureClass::Timeout, 18_000);

        // 所有成员均失败 -> 常规与应急候选为空
        assert_eq!(t.best_of(&members, 25_000, 300_000), None);
        assert_eq!(t.emergency_candidate(&members, 25_000, 3_000_000), None);

        // 应跳过 N1（当前已死）及策略组 "auto"，选失败时间最久远的 N2
        assert_eq!(
            t.fallback_rotation_candidate(&members, "N1").as_deref(),
            Some("N2")
        );
        // N2 刚又失败后，下次排除 N2 应轮到 N3
        t.get_mut("N2").unwrap().record_failure(FailureClass::Timeout, 26_000);
        assert_eq!(
            t.fallback_rotation_candidate(&members, "N2").as_deref(),
            Some("N3")
        );
    }

    #[test]
    fn pin_active_deferred_demotes_failed_active_and_defers_new_due_time() {
        let mut t = ProbeTable::new();
        t.reset_to(&["A".to_string(), "B".to_string()], 1_000);
        t.pin_active("A", 1_000);
        t.get_mut("A").unwrap().record_failure(FailureClass::Timeout, 2_000);

        // 故障转移切换到 B 时使用 pin_active_deferred：
        // A 应立即降入 Cooling 并进入退避；B 成为 Active 且两秒后独立复验
        t.demote_failed_active("A", FailureClass::Timeout, 2_100);
        t.pin_active_deferred("B", 2_100);

        let a = t.get("A").unwrap();
        let b = t.get("B").unwrap();
        assert_eq!(a.tier, ProbeTier::Cooling);
        assert!(a.next_due_at > 2_100);
        assert_eq!(b.tier, ProbeTier::Active);
        assert_eq!(b.fail_streak, 0);
        assert_eq!(b.next_due_at, 2_100 + 2_000);
    }

    #[test]
    fn speed_weight_factor_scales_with_throughput_and_decays_over_time() {
        let now = 1_000_000_000i64;
        // 无测速或超过 7 天有效期，完全中性 1.0
        assert!((speed_weight_factor(None, None, now) - 1.0).abs() < 1e-9);
        assert!((speed_weight_factor(Some(50_000_000), Some(now - SPEED_WEIGHT_MAX_AGE_MS), now) - 1.0).abs() < 1e-9);

        // 0 bps 给予最高 1.50 惩罚，5 Mbps 中性 1.0
        assert!((speed_weight_factor(Some(0), Some(now), now) - SPEED_SLOW_PENALTY_MAX).abs() < 1e-9);
        let five_mbps_bps = 625_000u64; // 5 Mbps
        assert!((speed_weight_factor(Some(five_mbps_bps), Some(now), now) - 1.0).abs() < 1e-6);

        // 100+ Mbps 达到最小折扣 SPEED_MIN_FACTOR (0.60)
        let hundred_mbps_bps = 12_500_000u64; // 100 Mbps
        assert!((speed_weight_factor(Some(hundred_mbps_bps), Some(now), now) - SPEED_MIN_FACTOR).abs() < 1e-6);

        // 半衰期（3.5 天）应收敛到 1.0 与 0.60 的中点 0.80
        let half_age_factor = speed_weight_factor(
            Some(hundred_mbps_bps),
            Some(now - SPEED_WEIGHT_MAX_AGE_MS / 2),
            now,
        );
        assert!((half_age_factor - 0.80).abs() < 1e-6);
    }

    #[test]
    fn best_of_prefers_faster_throughput_without_overriding_very_slow_latency() {
        let mut t = ProbeTable::new();
        let now = 1_000_000_000i64;
        let members = vec![
            "untested-low".to_string(),
            "fast-mid".to_string(),
            "high-rtt-fast".to_string(),
            "slow-low".to_string(),
        ];
        t.reset_to(&members, now);

        // untested-low: 120ms, 未测速 (score = 120)
        t.get_mut("untested-low").unwrap().record_success(120, now);
        // fast-mid: 150ms, 100 Mbps (score = 150 * 0.60 = 90)
        t.get_mut("fast-mid").unwrap().record_success(150, now);
        t.update_speed("fast-mid", 12_500_000, now);
        // high-rtt-fast: 500ms, 100 Mbps (score = 500 * 0.60 = 300 -> 不会反超 120ms/150ms)
        t.get_mut("high-rtt-fast").unwrap().record_success(500, now);
        t.update_speed("high-rtt-fast", 12_500_000, now);
        // slow-low: 100ms, 0 bps (score = 100 * 1.50 = 150 -> 劣于 fast-mid 与 untested-low)
        t.get_mut("slow-low").unwrap().record_success(100, now);
        t.update_speed("slow-low", 0, now);

        // 应选出 fast-mid，且返回其真实延迟 150ms、等效评分 90 + 可靠性惩罚
        let expected = 90 + t.get("fast-mid").unwrap().reliability_penalty_ms(now);
        assert_eq!(
            t.best_of_scored(&members, now, 300_000),
            Some(("fast-mid".to_string(), 150, expected))
        );
        assert_eq!(
            t.best_of(&members, now, 300_000),
            Some(("fast-mid".to_string(), 150))
        );

        // 去掉 fast-mid 后，未测速的 120ms 应优于 0bps 惩罚后的 150ms
        let rest = vec![
            "untested-low".to_string(),
            "high-rtt-fast".to_string(),
            "slow-low".to_string(),
        ];
        assert_eq!(
            t.best_of(&rest, now, 300_000),
            Some(("untested-low".to_string(), 120))
        );
    }

    #[test]
    fn latency_snapshot_maps_ok_failed_and_untested() {
        let mut t = ProbeTable::new();
        let now = 1_000_000_000i64;
        t.reset_to(
            &[
                "ok-node".to_string(),
                "failed-node".to_string(),
                "untested-node".to_string(),
            ],
            now,
        );
        t.get_mut("ok-node").unwrap().record_success(128, now);
        t.get_mut("failed-node")
            .unwrap()
            .record_failure(FailureClass::Timeout, now);

        let snap = t.latency_snapshot();
        assert_eq!(snap.get("ok-node"), Some(&128));
        assert_eq!(snap.get("failed-node"), Some(&0));
        assert!(!snap.contains_key("untested-node"));
    }

    #[test]
    fn record_observed_preserves_hot_probe_samples_and_only_backfills_when_empty() {
        let mut t = ProbeTable::new();
        let now = 1_000_000_000i64;
        t.reset_to(&["hot-node".to_string(), "cold-node".to_string()], now);

        // 1. 已有轻平面热连接样本：record_observed 不得混入冷连接样本或推迟 next_due_at
        let hot = t.get_mut("hot-node").unwrap();
        hot.record_success(120, now);
        let original_due = hot.next_due_at;
        hot.record_observed(850, now + 1000);
        assert_eq!(hot.rtt_ms, Some(120), "已有热连接延迟时不得被冷连接样本覆盖");
        assert_eq!(hot.rtt_samples, vec![120], "不得把冷连接样本混入 rtt_samples");
        assert_eq!(hot.next_due_at, original_due, "不得推迟轻平面 Active 探测节奏");
        assert_eq!(hot.last_ok_at, Some(now + 1000));
        assert_eq!(hot.tier, ProbeTier::Active);

        // 2. 尚无基线样本的节点：record_observed 正常回填保底延迟
        let cold = t.get_mut("cold-node").unwrap();
        assert_eq!(cold.rtt_ms, None);
        cold.record_observed(456, now + 2000);
        assert_eq!(cold.rtt_ms, Some(456));
        assert_eq!(cold.rtt_samples, vec![456]);
        assert_eq!(cold.tier, ProbeTier::Active);
    }

    #[test]
    fn hot_path_rtt_raises_effective_score_and_smooths_ewma() {
        let now = 1_000_000_000i64;
        let mut n = NodeProbe::new("node", now);
        n.record_success(90, now);
        // 主实例实测 400ms：评分必须按真实路径取较大值，而不是轻平面 90ms
        n.record_observed(400, now + 1000);
        let (real, score) = n.effective_score_ms(now + 1000, 80_000).unwrap();
        assert_eq!(real, 400);
        assert_eq!(score, 400 + n.reliability_penalty_ms(now + 1000));
        // 下一次实测 200ms：EWMA = 400 + 0.4*(200-400) = 320
        n.record_observed(200, now + 2000);
        assert_eq!(n.hot_rtt(now + 2000), Some(320));
        let (real, score) = n.effective_score_ms(now + 2000, 80_000).unwrap();
        assert_eq!(real, 320);
        assert_eq!(score, 320 + n.reliability_penalty_ms(now + 2000));
    }

    #[test]
    fn hot_path_rtt_expires_and_failure_clears_it() {
        let now = 1_000_000_000i64;
        let mut n = NodeProbe::new("node", now);
        n.record_success(90, now);
        n.record_observed(400, now);
        // 超过热数据有效期后回退轻平面口径（轻平面基线仍新鲜）
        let later = now + HOT_RTT_FRESH_MS + 1;
        let max_age = HOT_RTT_FRESH_MS + 60_000;
        let (real, _) = n.effective_score_ms(later, max_age).unwrap();
        assert_eq!(real, 90);
        // 主实例失败必须同时作废热数据与轻平面延迟
        n.record_failure(FailureClass::Timeout, later);
        assert!(n.hot_rtt(later).is_none());
        assert!(n.effective_score_ms(later, max_age).is_none());
    }

    #[test]
    fn stable_rtt_uses_recent_window_not_stale_history() {
        let now = 1_000_000_000i64;
        let mut n = NodeProbe::new("node", now);
        // 写入 20 个历史高延迟样本（如冷连接或晚高峰遗留样本）
        for _ in 0..20 {
            n.record_success(500, now);
        }
        // 随后连续 5 个近期样本恢复为低延迟（其中含 1 个偶发抖动 320ms）
        for rtt in [175u16, 185, 320, 180, 190] {
            n.record_success(rtt, now + 1000);
        }
        assert_eq!(n.rtt_samples.len(), 25, "全量样本仍应保留以供自适应超时计算");
        assert_eq!(
            n.stable_rtt(),
            Some(185),
            "选点中位数必须只取最近 5 个样本并过滤其中单次离群抖动"
        );
    }

    #[test]
    fn reliability_penalty_drops_on_failure_and_recovers_with_success_and_time() {
        let now = 1_000_000_000i64;
        let mut n = NodeProbe::new("node", now);
        assert_eq!(n.reliability_penalty_ms(now), 25, "新节点按 0.95 先验起步");
        n.record_success(100, now);
        // 一次失败：p ≈ 0.9525×0.85 = 0.8096 -> (1-p)×500 ≈ 95ms
        n.record_failure(FailureClass::Timeout, now + 1000);
        assert_eq!(n.reliability_penalty_ms(now + 1000), 95);
        // 连续成功逐步恢复
        for i in 1..=10 {
            n.record_success(100, now + 1000 + i * 1000);
        }
        assert!(
            n.reliability_penalty_ms(now + 11_000) < 60,
            "连续成功应让可靠性惩罚明显回落"
        );
        // 长时间无观测：向先验衰减
        let later = now + 4 * RELIABILITY_HALF_LIFE_MS;
        let p = n.reliability_penalty_ms(later);
        assert!(
            (p as i32 - 25).abs() <= 2,
            "长期无观测应回到先验附近，实际 {}",
            p
        );
    }

    #[test]
    fn best_of_demotes_frequently_failing_fast_node_below_stable_node() {
        let mut t = ProbeTable::new();
        let now = 1_000_000_000i64;
        let members = vec!["flaky-hy2".to_string(), "steady-reality".to_string()];
        t.reset_to(&members, now);

        // flaky-hy2 延迟 140ms，但连续失败两次（可靠性惩罚约 +150ms）
        {
            let n = t.get_mut("flaky-hy2").unwrap();
            n.record_success(140, now - 3000);
            n.record_failure(FailureClass::Timeout, now - 2000);
            n.record_failure(FailureClass::Timeout, now - 1000);
            n.record_success(140, now);
        }
        // steady-reality 延迟 180ms、无失败记录（score ≈ 204）
        t.get_mut("steady-reality").unwrap().record_success(180, now);

        assert_eq!(
            t.best_of(&members, now, 300_000),
            Some(("steady-reality".to_string(), 180)),
            "频繁失败的节点应让位于稳定节点"
        );

        // 长时间健康后（4 个半衰期）可靠性惩罚衰减，低延迟重新占优
        let later = now + 4 * RELIABILITY_HALF_LIFE_MS;
        t.get_mut("flaky-hy2").unwrap().record_success(140, later);
        t.get_mut("steady-reality").unwrap().record_success(180, later);
        assert_eq!(
            t.best_of(&members, later, 300_000),
            Some(("flaky-hy2".to_string(), 140)),
            "可靠性恢复后应允许低延迟节点重新优先"
        );
    }

    #[test]
    fn protocol_backoff_triggers_only_after_two_distinct_nodes_and_decays() {
        let mut t = ProbeTable::new();
        let now = 1_000_000_000i64;
        let members = vec![
            "hy2-1".to_string(),
            "hy2-2".to_string(),
            "tcp-reality".to_string(),
        ];
        t.reset_to(&members, now);
        t.set_protocols(vec![
            ("hy2-1".to_string(), "hysteria2".to_string()),
            ("hy2-2".to_string(), "hysteria2".to_string()),
            ("tcp-reality".to_string(), "vless".to_string()),
        ]);

        t.get_mut("hy2-1").unwrap().record_success(120, now);
        t.get_mut("hy2-2").unwrap().record_success(125, now);
        t.get_mut("tcp-reality").unwrap().record_success(180, now);

        // 仅 1 个 hy2 节点翻车：不应触发全协议惩罚，最快的 hy2-1 依然优先
        t.record_failover("hy2-1", now - 60_000);
        assert_eq!(t.protocol_penalty_ms(Some("hysteria2"), now), 0);
        assert_eq!(
            t.best_of(&members, now, 300_000),
            Some(("hy2-1".to_string(), 120))
        );

        // 5 分钟内第 2 个不同 hy2 节点也翻车（刚恢复或另有其他 hy2）：触发协议级短期退避 (+120ms -> 125+120=245 > 180)
        t.record_failover("hy2-2", now);
        assert_eq!(
            t.protocol_penalty_ms(Some("hysteria2"), now),
            PROTOCOL_PENALTY_BASE_MS
        );
        // 重新让 hy2-2 有新鲜样本（模拟探测面测出低延迟但正处协议退避期）
        t.get_mut("hy2-2").unwrap().record_success(125, now);
        assert_eq!(
            t.best_of(&members, now, 300_000),
            Some(("tcp-reality".to_string(), 180)),
            "触发协议级退避后应优先切到稳定的 TCP 节点兜底"
        );

        // 15 分钟窗口过去后，协议级退避与单节点可靠性惩罚均已衰减，hy2 恢复正常优先
        // （hy2-1 在 later 时刻已超 5 分钟新鲜窗口被排除，只剩 hy2-2 有新鲜样本）
        let later = now + PROTOCOL_PENALTY_WINDOW_MS + 1000;
        t.get_mut("hy2-2").unwrap().record_success(125, later);
        t.get_mut("tcp-reality").unwrap().record_success(180, later);
        assert_eq!(t.protocol_penalty_ms(Some("hysteria2"), later), 0);
        assert_eq!(
            t.best_of(&members, later, 300_000),
            Some(("hy2-2".to_string(), 125))
        );
    }

    #[test]
    fn switch_out_penalty_decays_linearly_and_light_score_excludes_hot_rtt() {
        let now = 2_000_000_000i64;
        let mut t = ProbeTable::new();
        t.reset_to(&["A".to_string(), "B".to_string()], now);
        t.get_mut("A").unwrap().record_success(120, now);
        t.get_mut("A").unwrap().record_hot_rtt(360, now);
        t.get_mut("B").unwrap().record_success(150, now);

        // light_score_for 不受 hot_rtt 影响，effective_score_for 取 max(light, hot)
        // （两者都会叠加相同的初始可靠性先验惩罚 rel）
        let rel = t.get("A").unwrap().reliability_penalty_ms(now);
        assert_eq!(t.light_score_for("A", now, 300_000), Some((120, 120 + rel)));
        assert_eq!(t.effective_score_for("A", now, 300_000), Some((360, 360 + rel)));

        // 记录 A 刚切出：立即施加基础软惩罚 (+80ms)
        t.record_switch_out("A", now);
        assert_eq!(t.switch_out_penalty_ms("A", now), SWITCH_OUT_PENALTY_BASE_MS);
        assert_eq!(
            t.light_score_for("A", now, 300_000),
            Some((120, 120 + rel + SWITCH_OUT_PENALTY_BASE_MS))
        );
        assert_eq!(
            t.effective_score_for("A", now, 300_000),
            Some((360, 360 + rel + SWITCH_OUT_PENALTY_BASE_MS))
        );

        // 半程线性衰减至约 50%
        let mid = now + SWITCH_OUT_PENALTY_WINDOW_MS / 2;
        assert_eq!(t.switch_out_penalty_ms("A", mid), SWITCH_OUT_PENALTY_BASE_MS / 2);

        // 满窗口归零
        let end = now + SWITCH_OUT_PENALTY_WINDOW_MS;
        assert_eq!(t.switch_out_penalty_ms("A", end), 0);

        // current 口径方法绝不叠加切出惩罚，且 clear_switch_out / reset_to 必须清理
        t.record_switch_out("A", now);
        assert_eq!(t.effective_score_for_current("A", now, 300_000), Some((360, 360 + rel)));
        assert_eq!(t.light_score_for_current("A", now, 300_000), Some((120, 120 + rel)));
        t.clear_switch_out("A");
        assert_eq!(t.switch_out_penalty_ms("A", now), 0);

        t.record_switch_out("A", now);
        t.reset_to(&["B".to_string()], now);
        assert_eq!(t.switch_out_penalty_ms("A", now), 0);
    }

    #[test]
    fn hot_rtt_excess_decays_after_5m_and_ewma_resets_after_continuity_window() {
        let now = 3_000_000_000i64;
        let mut n = NodeProbe::new("A", now);
        n.record_success(100, now);
        n.record_hot_rtt(500, now);

        // 5 分钟内全额保持 500ms
        let at_5m = now + HOT_RTT_EXCESS_FULL_HOLD_MS;
        assert_eq!(n.effective_score_ms(at_5m, HOT_RTT_FRESH_MS).unwrap().0, 500);

        // 12.5 分钟（衰减区间中点）：超出 400ms 衰减一半 -> 约 300ms
        let at_mid = now + HOT_RTT_EXCESS_FULL_HOLD_MS + (HOT_RTT_FRESH_MS - HOT_RTT_EXCESS_FULL_HOLD_MS) / 2;
        assert_eq!(n.effective_score_ms(at_mid, HOT_RTT_FRESH_MS).unwrap().0, 300);

        // 超过 5 分钟 EWMA 连续性窗口后收到新样本 120ms，直接重置而非混合 500ms
        let after_ewma = now + HOT_RTT_EWMA_CONTINUITY_MS + 1;
        n.record_hot_rtt(120, after_ewma);
        assert_eq!(n.hot_rtt(after_ewma), Some(120));
    }
}
