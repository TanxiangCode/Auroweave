/// 自动选点器 —— `auto` 组由 selector 承载后，由本模块决定选谁
/// 作者: TanXiang
///
/// # 为什么需要它
///
/// `auto` 从 `urltest` 改为 `selector` 后，内核不再「自己探自己选」——它变成一个
/// 纯粹的被控执行器。谁来选？本模块：读节点表（唯一真相源）→ 算 argmin(rtt)
/// → 经 ClashAPI `PUT /proxies/auto` 下发切换。
///
/// # 为什么断网暗窗接近 0
///
/// sing-box 的 `store_selected` 已废弃，**随 `cache_file.enabled` 默认生效**
/// （docs/experimental/clash-api.zh.md:128-138），即 selector 的当前选择被持久化。
/// 实测（sing-box 1.14.2 / macOS-arm64）：切到 C → 杀进程 → 重启，`now` 仍为 C。
/// 所以内核重启后自己就恢复了上次选择，不等本模块跑完第一轮探测。
///
/// # 迟滞：防止优选抖动
///
/// 最优节点每次探测都可能换人（网络抖动）。若无条件跟随，用户会经历「无感知但
/// 持续重建连接」——比不优选更糟。两条防线：
///
/// 1. **切换阈值**：新候选必须比当前节点快 `min_gain_ms` 以上才切。实测该订阅
///    p50=803ms / 候选间差距常在几十毫秒量级，阈值过小会天天切。
/// 2. **最小驻留时间**：切过之后 `hold_ms` 内不再动，给连接建立留出稳定窗口。
use super::table::ProbeTable;
use crate::core::clash_api::{ClashApiClient, Cleanup, DelayTestError, Ticket};
use futures_util::{stream::FuturesUnordered, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::Arc;
use tokio::sync::RwLock;

/// 紧急回退的陈旧数据宽限倍数：当前节点确认失效且无新鲜候选时，允许使用
/// `fresh_ms × 该倍数` 窗口内成功过的节点作为候选（与 `table::restore_from`
/// 的历史宽限同量级）。困守已确认死亡的节点 = 100% 断网，不如试陈旧节点。
const EMERGENCY_STALE_FACTOR: i64 = 10;

/// 单组首批和最大并发数。紧急切换出现连续明确失败时，最多补齐一批。
const PREFLIGHT_CANDIDATES: usize = 3;
const EMERGENCY_CANDIDATES: usize = PREFLIGHT_CANDIDATES * 2;
const PREFLIGHT_SLACK_MS: u64 = 500;

/// 自适应增益比例（当前分数的 20%）：全分段按 `max(min_gain_ms, cur * 20%)` 生效，
/// 250ms 以下由 `min_gain_ms=50` 兜底，中高延迟段按比例提高门槛以滤除跨境抖动
const ADAPTIVE_GAIN_RATIO: f64 = 0.20;
/// 常规优选预检失败后的基础退避冷却（60s），连续失败指数退避至上限（300s）
const PREFLIGHT_COOLDOWN_BASE_MS: i64 = 60_000;
const PREFLIGHT_COOLDOWN_MAX_MS: i64 = 300_000;
/// 同口径初筛放行阈值：当前节点热路径 RTT 达到该值（或显著劣于轻平面）视为明显劣化，
/// 不再走轻平面初筛，允许直接拿真实路径做预检比对
const ACTIVE_HOT_DEGRADED_FLOOR_MS: u16 = 650;

/// 统一自适应增益门槛：常规决策与预检复核共用，消除两处阈值不一致
pub(crate) fn required_gain_ms(cur_score: u16, min_gain_ms: u16) -> u16 {
    min_gain_ms.max(((cur_score as f64) * ADAPTIVE_GAIN_RATIO).round() as u16)
}

/// 选点参数
#[derive(Debug, Clone, PartialEq)]
pub struct SelectorConfig {
    /// 被控的组 tag
    pub group_tag: String,
    /// 顶层 selector 组 tag（route.final）：路径感知门控的观察对象。
    /// 顶层当前指向受托管的自动优选组（`auto` / `*-auto` / `urltest` 型自定义组）时，
    /// 优选跟随该组执行；指向手动节点或 `selector` 型自定义组时，优选降级为
    /// 只入队写缓存不切换；回归沿（顶层切回托管组）立即取队中最优切一次。
    pub root_group: String,
    /// 需要由 AutoSelector 驱动自动优选的自定义策略组 tag 集合（`group_type == "urltest"` 的 `custom-*` 组）
    pub auto_custom_groups: HashSet<String>,
    /// 被已启用分流规则（custom_rules / app_rules）引用的 urltest 自定义组列表：
    /// 即使顶层 proxy 未直接指向它们，也复用同一份 ProbeTable 与单次 GET /proxies 快照自动优选，
    /// 不产生任何额外的内核重复探测。
    pub routing_auto_groups: Vec<String>,
    pub groups: std::collections::HashMap<String, crate::commands::settings::GroupTestConfig>,
    /// 新候选至少要比当前快这么多毫秒才值得切换
    pub min_gain_ms: u16,
    /// 两次切换之间的最小间隔（防止连续抖动）
    pub hold_ms: i64,
    /// 候选新鲜度上限（毫秒）
    pub fresh_ms: i64,
    /// 切换预检测试 URL（与健康守卫同一目标，保证测量口径一致）
    pub probe_url: String,
    /// 切换预检的单节点超时（毫秒）。默认 4000：略高于内核对失效出站的
    /// connect_timeout（4s），让真死节点以 503 及时返回而不是被预检超时截断。
    pub preflight_timeout_ms: u64,
    /// 自动切换成功后是否按组精准切断旧节点上的空闲连接（正在传输的连接跳过并后台空闲收尾）
    pub close_connections_on_switch: bool,
}

impl SelectorConfig {
    pub fn target(&self, group: &str) -> &str {
        self.groups
            .get(group)
            .and_then(|g| g.url.as_deref())
            .map(str::trim)
            .filter(|u| u.starts_with("https://"))
            .unwrap_or(&self.probe_url)
    }
    fn profile(&self, group: &str) -> Option<super::quality::Profile> {
        self.groups.get(group).and_then(|g| g.profile)
    }
    fn gain(&self, group: &str) -> u16 {
        self.groups
            .get(group)
            .and_then(|g| g.tolerance)
            .map_or(self.min_gain_ms, |v| v.clamp(1, 1000) as u16)
    }
}

impl Default for SelectorConfig {
    fn default() -> Self {
        Self {
            group_tag: "auto".to_string(),
            root_group: "proxy".to_string(),
            auto_custom_groups: HashSet::new(),
            routing_auto_groups: Vec::new(),
            groups: Default::default(),
            // 实测候选间延迟差异常在几十毫秒；50ms 阈值过滤噪声，
            // 又不至于让明显更快的节点（差 200ms+）被忽略
            min_gain_ms: 50,
            // 10 分钟驻留：避免长连接与跨境稳态时段因小幅抖动被频繁切走
            // （故障转移与事件性收敛不受驻留期限制）
            hold_ms: 600_000,
            fresh_ms: super::effective_fresh_ms(super::DEFAULT_STANDBY_INTERVAL_MS),
            probe_url: super::DEFAULT_PROBE_URL.to_string(),
            preflight_timeout_ms: 4_000,
            close_connections_on_switch: false,
        }
    }
}

/// 判断目标策略组是否属于由 AutoSelector 托管的自动优选组：
/// - 被控主自动组（默认 `"auto"`）
/// - 地区自动优选组（`"*-auto"`）
/// - 规则类型为 `urltest` 的自定义分组（`cfg.auto_custom_groups`）
pub fn is_managed_auto_group(target: &str, cfg: &SelectorConfig) -> bool {
    target == cfg.group_tag
        || target.ends_with("-auto")
        || cfg.auto_custom_groups.contains(target)
}

/// 选点决策结果
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// 无需切换（已是当前最优 / 无新鲜候选 / 仍在驻留期）
    Hold,
    /// 切换到新节点
    ///
    /// `emergency` 为真表示这是**故障转移**（当前节点已确认失效），而非
    /// 常规优选——故障转移不受驻留期与增益阈值约束。
    ///
    /// `fast` 为真表示这是**可用性优先的立即切换**：当前节点没有新鲜基线
    /// （无从判断收益），但已有新鲜健康候选——先切过去把网通上，迟滞与
    /// 增益阈值留给之后的常规优选收敛。手选 pin 场景在上游已被拦截，
    /// 不会误伤用户手选。
    Switch {
        from: String,
        to: String,
        rtt_ms: u16,
        emergency: bool,
        fast: bool,
    },
}

/// 一轮选点决策的解释快照（供 UI/日志回答「为什么（不）切换」）
///
/// `current` 与实际参与比较的候选都同时携带两种口径：
/// - `light_ms`：轻平面测试延迟（复用热连接，节点卡片默认展示的就是它）；
/// - `hot_ms`：主实例真实路径 EWMA（主实例 / 守卫实测）。
/// 评分 `score` 是二者取大、乘速度权重、加可靠性/协议惩罚后的等效分。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SelectionExplain {
    /// 生成本解释的时刻（毫秒）
    pub at: i64,
    /// 受托管的目标组
    pub group: String,
    /// 决策时刻内核中被控组的选择
    pub current: Option<String>,
    pub current_light_ms: Option<u16>,
    pub current_hot_ms: Option<u16>,
    pub current_score: Option<u16>,
    /// 当前节点最近一次探测是否失败
    pub current_failed: bool,
    /// 评分最优候选（可能等于当前节点）
    pub best: Option<SelectionCandidate>,
    /// 本轮实际切换到的新节点（仅 Switch 成功后填写）
    pub target: Option<String>,
    pub outcome: SelectionOutcome,
    /// 驻留期剩余（毫秒，outcome = hold_window 时有效）
    pub hold_remaining_ms: Option<i64>,
    /// 常规优选所需的增益阈值（毫秒，outcome = hold_insufficient_gain 时有效）
    pub required_gain_ms: Option<u16>,
    /// 诊断补充（如预检改切、切换失败原因）
    pub detail: Option<String>,
}

impl SelectionExplain {
    fn hold(at: i64, group: String, outcome: SelectionOutcome) -> Self {
        Self {
            at,
            group,
            current: None,
            current_light_ms: None,
            current_hot_ms: None,
            current_score: None,
            current_failed: false,
            best: None,
            target: None,
            outcome,
            hold_remaining_ms: None,
            required_gain_ms: None,
            detail: None,
        }
    }
}

/// 解释层里的候选节点快照
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SelectionCandidate {
    pub tag: String,
    pub light_ms: Option<u16>,
    pub hot_ms: Option<u16>,
    pub score: u16,
}

/// 选点结果分类（解释层对外的稳定枚举，前端据此渲染文案）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionOutcome {
    /// 常规优选切换
    Switched,
    /// 故障转移（当前节点已确认失效）
    SwitchedEmergency,
    /// 立即切换（可用性优先 / 扫池收敛 / 接管回归沿）
    SwitchedFast,
    /// 挂起中（批量测速 / 解锁等不可扰动场景）
    HoldSuspended,
    /// 挂起刚解除，本轮主动等待干净样本
    HoldJustReleased,
    /// 探测面成员为空
    HoldNoMembers,
    /// 内核不可用
    HoldKernelUnavailable,
    /// 顶层出口被用户手动接管（指向非托管组/节点）
    HoldTakenOver,
    /// 可选集为空（探测成员与内核组成员无交集）
    HoldEmptySelectable,
    /// 无新鲜健康候选
    HoldNoCandidate,
    /// 当前节点是驻留窗口内的用户手选
    HoldPinned,
    /// 自动切换驻留期内
    HoldWindow,
    /// 候选增益不足（未超过自适应阈值）
    HoldInsufficientGain,
    /// 当前节点已是最优候选
    HoldAlreadyOptimal,
    /// 预检未通过：候选真实路径不可用或收益不足
    HoldPreflightFailed,
    /// 预检：主实例不可达，放弃本轮切换
    HoldPreflightKernelUnavailable,
    /// 切换指令下发失败
    HoldSwitchFailed,
    /// 未分类的 Hold（理论兜底）
    Hold,
}

/// 纯函数式决策：给定当前节点（含其延迟与失效状态）与最优候选，产出决策
///
/// 抽成纯函数是为了能单测——选点逻辑是「用户网络体验」的最后一道闸，
/// 任何误判都直接表现为用户被切到坏节点，或卡死在坏节点上。
///
/// # 三类切换，三套规则
///
/// | | 立即切换（`fast`） | 常规优选 | 故障转移（`current_failed`） |
/// |---|---|---|---|
/// | 触发 | 当前无基线但有健康候选 | 别的节点明显更快 | 当前节点已确认失效 |
/// | 驻留期 | 遵守（切换后照常计时） | 遵守 | **忽略** |
/// | 增益阈值 | 不适用（无基线可比） | 遵守 | **忽略** |
/// | 语义 | 可用性优先：先通网 | 优化 | 可用性 |
///
/// `current_rtt` 为 `None` 且 `current_failed` 为 false 的场景是「当前节点尚未
/// 有新鲜探测数据」（内核刚从 cache 恢复选择、数据过期、从未探测）。此时无从
/// 判断切换收益，但**可用性优先于最优性**：已有新鲜健康候选时立即切过去，
/// 先把网通上，迟滞与增益留给之后的常规优选收敛。旧行为「无基线恒 Hold」
/// 会让内核恢复的坏选择继续服役（2026-10-13 实录：用户因此在死节点上干等
/// 数分钟）。用户手选场景由 `user_pinned` 在上游拦截，不受本规则影响。
///
/// `user_pinned` 为 true 表示当前节点是用户近期手选的（驻留窗口内）：常规优选
/// 与立即切换均不得覆盖（仅故障转移可越过）。
/// 常规决策被迟滞挡住的原因（解释层用；与 [`decide`] 的分支顺序一一对应）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HoldReason {
    /// 无新鲜候选
    NoCandidate,
    /// 最优候选就是当前节点
    AlreadyOptimal,
    /// 当前节点是驻留窗口内的用户手选
    Pinned,
    /// 自动切换驻留期内（剩余毫秒）
    HoldWindow { remaining_ms: i64 },
    /// 增益未达到自适应阈值（本次所需增益）
    InsufficientGain { required_gain_ms: u16 },
}

pub fn decide(
    current: &str,
    current_rtt: Option<u16>,
    current_failed: bool,
    best: Option<(&str, u16)>,
    cfg: &SelectorConfig,
    last_switch_at: Option<i64>,
    now: i64,
    user_pinned: bool,
) -> Decision {
    decide_explained(
        current,
        current_rtt,
        current_failed,
        best,
        cfg,
        last_switch_at,
        now,
        user_pinned,
    )
    .0
}

/// 与 [`decide`] 完全一致，同时返回 Hold 的具体原因（解释层用）
pub(crate) fn decide_explained(
    current: &str,
    current_rtt: Option<u16>,
    current_failed: bool,
    best: Option<(&str, u16)>,
    cfg: &SelectorConfig,
    last_switch_at: Option<i64>,
    now: i64,
    user_pinned: bool,
) -> (Decision, Option<HoldReason>) {
    let Some((candidate, rtt)) = best else {
        // 无新鲜候选：宁可保持当前，也不要切到陈旧数据指向的节点
        return (Decision::Hold, Some(HoldReason::NoCandidate));
    };
    if candidate == current {
        return (Decision::Hold, Some(HoldReason::AlreadyOptimal));
    }

    // 故障转移：当前节点已确认失效 → 无视迟滞与手选 pin，立刻切
    if current_failed {
        return (
            Decision::Switch {
                from: current.to_string(),
                to: candidate.to_string(),
                rtt_ms: rtt,
                emergency: true,
                fast: false,
            },
            None,
        );
    }

    // 用户手选保护：驻留窗口内常规优选不得覆盖手选（emergency 已在上方放行）
    if user_pinned {
        return (Decision::Hold, Some(HoldReason::Pinned));
    }

    // 常规优选的迟滞：驻留期
    if let Some(t) = last_switch_at {
        let elapsed = now - t;
        if elapsed < cfg.hold_ms {
            return (
                Decision::Hold,
                Some(HoldReason::HoldWindow {
                    remaining_ms: (cfg.hold_ms - elapsed).max(0),
                }),
            );
        }
    }
    // 常规优选的迟滞：增益不足（用 u32 避免 u16 加法溢出）。
    // 阈值自适应：全分段统一按 `max(min_gain_ms, cur * 20%)` 计算，滤除中高延迟噪声。
    match current_rtt {
        Some(cur) => {
            let gain = required_gain_ms(cur, cfg.min_gain_ms);
            if (rtt as u32) + (gain as u32) > cur as u32 {
                return (
                    Decision::Hold,
                    Some(HoldReason::InsufficientGain {
                        required_gain_ms: gain,
                    }),
                );
            }
        }
        // 当前节点无新鲜基线：无从比较收益，但可用性优先——已有新鲜
        // 健康候选就立即切换，先把网通上，后续优选再收敛到最优。
        None => {
            return (
                Decision::Switch {
                    from: current.to_string(),
                    to: candidate.to_string(),
                    rtt_ms: rtt,
                    emergency: false,
                    fast: true,
                },
                None,
            );
        }
    }
    (
        Decision::Switch {
            from: current.to_string(),
            to: candidate.to_string(),
            rtt_ms: rtt,
            emergency: false,
            fast: false,
        },
        None,
    )
}

/// 事件性升级（纯函数）：扫池收敛 / 手动接管回归沿到来、常规决策因迟滞
/// （增益不足/驻留期）Hold 时，直接切到全局最优。
///
/// 不升级的情形：非事件轮次、用户手选 pin（显式意图优先于收敛最优）、
/// 最优就是当前节点（无需动）、常规决策已是 Switch（emergency 优先级更高，
/// 不得被改写语义）。
fn upgrade_hold_for_event(
    d: &Decision,
    event: bool,
    user_pinned: bool,
    best: Option<(&str, u16)>,
    current: &str,
) -> Decision {
    if !event || user_pinned || !matches!(d, Decision::Hold) {
        return d.clone();
    }
    match best {
        Some((cand, rtt)) if cand != current => Decision::Switch {
            from: current.to_string(),
            to: cand.to_string(),
            rtt_ms: rtt,
            emergency: false,
            fast: true,
        },
        _ => d.clone(),
    }
}

/// 挂起级别——谁需要被挡住
///
/// 两级的必要性：selector 轮换降级会**临时改用户真实出口**，这时守卫测的不是
/// 用户真实路径，必须连守卫一起挡；而解锁/测速走独立测试内核时用户出口没变，
/// 只是测量流量会污染同进程其他节点的延迟样本（选点输入），挡切换即可、
/// 不该让故障转移停摆。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Suspend {
    Off = 0,
    /// 挡自动优选切换，健康守卫照常工作
    Switching = 1,
    /// 切换与守卫一起挡（selector 被临时改指向别的节点）
    Full = 2,
}

/// 挂起请求集合：生效级别 = 所有在飞请求的最高级
///
/// 单个 bool 标志在这里不成立：吞吐降级持 Full 期间，解锁批若把自己的
/// Switching 写进同一个标志，会把 Full **降级**、守卫被错误恢复。取最大值则
/// 各方互不干扰，且各方只增删自己的条目。
#[derive(Default)]
struct SuspendState {
    /// (请求 id, 级别)。id 让 Drop 能精确摘除自己那一份
    active: std::sync::Mutex<Vec<(u64, Suspend)>>,
    next_id: std::sync::atomic::AtomicU64,
    /// 刚刚「从挂起状态完全解除」的标记，由下一次 `run_once` 消费
    just_released: std::sync::atomic::AtomicBool,
}

/// 挂起句柄。drop 即解除——早退、panic、`?` 都不会漏放。
///
/// **没有布尔版接口**：布尔语义要求每个提前 return 与 panic 路径都记得写回
/// false，漏一次就是优选与健康守卫永久停摆；句柄把这件事交给作用域。
#[must_use = "句柄一 drop 就解除挂起，立刻丢弃等于没有挂起"]
pub struct SuspendGuard {
    state: Arc<SuspendState>,
    id: u64,
}

impl Drop for SuspendGuard {
    fn drop(&mut self) {
        let emptied = {
            let Ok(mut g) = self.state.active.lock() else {
                return;
            };
            g.retain(|(id, _)| *id != self.id);
            g.is_empty()
        };
        // 最后一个持有者解除 → 标记，交给下一次 run_once 消费（见其内注释）
        if emptied {
            self.state
                .just_released
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// 分流规则引用的次级托管组（urltest 自定义组）的独立运行态：
/// 与主托管组共用同一份 `ProbeTable` 与单次 `GET /proxies` 快照，但驻留期、
/// 扫池收敛与预检退避按组隔离，互不干扰。
#[derive(Debug, Default)]
struct SecondaryGroupState {
    last_switch_at: Option<i64>,
    last_current: Option<String>,
    convergence_armed_at: i64,
    preflight_cooldown_until: i64,
    preflight_fail_streak: u32,
    no_candidate_logged: bool,
}

impl SecondaryGroupState {
    fn reset_preflight_cooldown(&mut self) {
        self.preflight_cooldown_until = 0;
        self.preflight_fail_streak = 0;
    }

    fn arm_preflight_cooldown(&mut self, now: i64) -> i64 {
        if self.preflight_cooldown_until > 0
            && now.saturating_sub(self.preflight_cooldown_until) >= PREFLIGHT_COOLDOWN_MAX_MS
        {
            self.preflight_fail_streak = 0;
        }
        self.preflight_fail_streak = self.preflight_fail_streak.saturating_add(1);
        let shift = self.preflight_fail_streak.saturating_sub(1).min(3);
        let cooldown = (PREFLIGHT_COOLDOWN_BASE_MS << shift).min(PREFLIGHT_COOLDOWN_MAX_MS);
        self.preflight_cooldown_until = now.saturating_add(cooldown);
        cooldown
    }
}

/// 自动选点器
pub struct AutoSelector {
    cfg: RwLock<SelectorConfig>,
    table: Arc<RwLock<ProbeTable>>,
    client: Arc<ClashApiClient>,
    members: RwLock<Vec<String>>,
    last_switch_at: RwLock<Option<i64>>,
    /// 最近一轮 run_once 观测到的内核当前选择（免重复 GET /proxies）
    last_current: RwLock<Option<String>>,
    /// 用户手选 pin：group_tag → (节点 tag, 手选时刻)。
    ///
    /// 2026-10-19 实录修复：旧实现只记录被控组（auto）的手选，用户在 PROXY
    /// 组/地区组内手选的节点没有任何保护——守卫探测两次失败就把顶层
    /// proxy 切回 auto（日志 8 连发「顶层 proxy -> auto」），用户的手选
    /// 被静默覆盖。pin 按组记录后，任何组的手选都在驻留窗口内受保护。
    user_pins: RwLock<HashMap<String, (String, i64)>>,
    /// 预检复用在途任务，提交由 ClashAPI 分组串行。
    plane: Option<super::scheduler::ProbePlane>,
    checks: tokio::sync::Mutex<
        std::collections::HashMap<
            (String, String, u64, u64, Ticket, u64),
            Arc<tokio::sync::OnceCell<Result<u16, DelayTestError>>>,
        >,
    >,
    normal_budget: tokio::sync::Semaphore,
    urgent_budget: tokio::sync::Semaphore,
    /// 挂起状态，见 [`Suspend`]：run_once 在 Switching/Full 下恒 Hold，
    /// 守卫只在 Full 下 Skipped。
    suspend: Arc<SuspendState>,
    /// 「无候选」状态告警去重：全池皆坏时避免每秒一条 debug 日志刷屏
    no_candidate_logged: AtomicBool,
    /// 路径感知门控：上一轮观测到顶层不指向被控组（用户手动接管）。
    /// 探测与表更新不经 run_once，照常进行（= 只入队写缓存）；切换暂停，
    /// 回归沿（顶层切回被控组）时立即取队中最优切一次。
    taken_over: AtomicBool,
    /// 扫池收敛待决：成员集变更时记录上弦时刻戳；可选集全员探明（或已知冷却退避）
    /// 的那一刻做一次忽略增益阈值的收敛切换到全局最优（「探完切最优」），随后回归常规迟滞。0 表示未上弦。
    convergence_armed_at: AtomicI64,
    /// 上一轮实际执行优选的策略组 tag（用于检测托管组切换沿）
    active_group: RwLock<Option<String>>,
    /// 最近一轮决策的解释快照（无网络请求即可读取，供 UI/排障）
    last_explain: RwLock<Option<SelectionExplain>>,
    /// 常规优选预检失败冷却截止时间（epoch ms，0 表示未冷却）；紧急故障转移与 fast 切换不受限
    preflight_cooldown_until: AtomicI64,
    /// 连续常规预检失败次数（用于指数退避 60s -> 120s -> 240s -> 300s）
    preflight_fail_streak: AtomicU32,
    /// 分流规则引用的次级 urltest 自定义组独立运行态（按 group_tag 隔离）
    secondary_states: RwLock<HashMap<String, SecondaryGroupState>>,
}

/// 解析目标策略组状态时的 Hold 原因
enum TargetGroupHold {
    /// 内核 /proxies 不可用或目标组不存在
    Unavailable,
    /// 顶层指向非托管组（用户手动接管）
    TakenOver(Option<String>),
}

/// 切换预检结果
enum PreflightOutcome {
    /// 通过预检：实际切换目标与其主实例实测 RTT（可能不同于原评分第一名）
    Pass { tag: String, rtt: u16 },
    /// 候选存在真实路径获益不足（`unreachable > 0` 时说明同时存在不可达候选，需按 WARN 记录）
    InsufficientGain {
        tried: usize,
        skipped: usize,
        unreachable: usize,
    },
    /// 已实测的候选全部不可用（失败已记入节点表，按 WARN 记录）
    AllUnreachable { tried: usize },
    /// 主实例不可达：无法区分节点故障与内核故障，本轮不得记录失败
    KernelUnavailable,
}

impl AutoSelector {
    pub fn new(cfg: SelectorConfig, table: Arc<RwLock<ProbeTable>>) -> Self {
        Self {
            cfg: RwLock::new(cfg),
            table,
            client: Arc::new(ClashApiClient::default()),
            members: RwLock::new(Vec::new()),
            last_switch_at: RwLock::new(None),
            last_current: RwLock::new(None),
            user_pins: RwLock::new(HashMap::new()),
            plane: None,
            checks: Default::default(),
            normal_budget: tokio::sync::Semaphore::new(6),
            urgent_budget: tokio::sync::Semaphore::new(3),
            suspend: Arc::new(SuspendState::default()),
            no_candidate_logged: AtomicBool::new(false),
            taken_over: AtomicBool::new(false),
            convergence_armed_at: AtomicI64::new(0),
            active_group: RwLock::new(None),
            last_explain: RwLock::new(None),
            preflight_cooldown_until: AtomicI64::new(0),
            preflight_fail_streak: AtomicU32::new(0),
            secondary_states: RwLock::new(HashMap::new()),
        }
    }

    /// 清除常规预检冷却与失败连击计数
    fn reset_preflight_cooldown(&self) {
        self.preflight_cooldown_until.store(0, Ordering::Relaxed);
        self.preflight_fail_streak.store(0, Ordering::Relaxed);
    }

    /// 常规预检未通过时按指数退避开启冷却窗口（60s -> 120s -> 240s -> 300s），返回本次冷却时长。
    /// 若距上次冷却结束已超过 `PREFLIGHT_COOLDOWN_MAX_MS`，先将连击计数归零避免陈旧连击直跳高档。
    fn arm_preflight_cooldown(&self, now: i64) -> i64 {
        let prev_until = self.preflight_cooldown_until.load(Ordering::Relaxed);
        if prev_until > 0 && now.saturating_sub(prev_until) >= PREFLIGHT_COOLDOWN_MAX_MS {
            self.preflight_fail_streak.store(0, Ordering::Relaxed);
        }
        let streak = self.preflight_fail_streak.fetch_add(1, Ordering::Relaxed) + 1;
        let shift = (streak.saturating_sub(1)).min(3);
        let cooldown = (PREFLIGHT_COOLDOWN_BASE_MS << shift).min(PREFLIGHT_COOLDOWN_MAX_MS);
        self.preflight_cooldown_until
            .store(now.saturating_add(cooldown), Ordering::Relaxed);
        cooldown
    }

    /// 注入自定义 ClashAPI（测试指向受控内核实例时使用）
    pub fn with_plane(mut self, plane: super::scheduler::ProbePlane) -> Self {
        self.plane = Some(plane);
        self
    }
    pub fn with_client(mut self, client: Arc<ClashApiClient>) -> Self {
        self.client = client;
        self
    }

    /// 更新选点参数（分组测速设置的 tolerance 变化时同步）
    pub async fn update_config(&self, cfg: SelectorConfig) {
        if *self.cfg.read().await == cfg {
            return;
        }
        let active_routing: HashSet<String> = cfg.routing_auto_groups.iter().cloned().collect();
        *self.cfg.write().await = cfg;
        self.client.supersede();
        self.reset_preflight_cooldown();
        let mut sec = self.secondary_states.write().await;
        sec.retain(|k, _| active_routing.contains(k));
        for st in sec.values_mut() {
            st.reset_preflight_cooldown();
        }
    }

    /// 参数快照（内部使用：避免逐字段读锁）
    async fn cfg_snapshot(&self) -> SelectorConfig {
        self.cfg.read().await.clone()
    }

    /// 设置候选成员（组内节点列表）
    ///
    /// 成员集变化（订阅刷新/首次挂载）= 新一轮扫池：记录上弦时间戳，
    /// 全员探完做一次「切到全局最优」；内容不变则不打扰在途的扫池周期。
    pub async fn set_members(&self, members: Vec<String>) {
        let changed = *self.members.read().await != members;
        if changed {
            self.client.supersede();
            let now = now_ms();
            self.convergence_armed_at.store(now, Ordering::Relaxed);
            self.reset_preflight_cooldown();
            let mut sec = self.secondary_states.write().await;
            for st in sec.values_mut() {
                st.convergence_armed_at = now;
                st.reset_preflight_cooldown();
            }
        }

        // 清理幽灵 Pin：如果被 pin 的节点已不在新 members 中（且不是保留策略组如 auto/balance/地区组等），
        // 自动从 user_pins 剔除该下线节点的记录，防止幽灵 Pin 阻碍后续自动优选。
        {
            let member_set: std::collections::HashSet<&str> =
                members.iter().map(|s| s.as_str()).collect();
            let mut pins = self.user_pins.write().await;
            pins.retain(|group, (node_tag, _)| {
                let keep = member_set.contains(node_tag.as_str())
                    || crate::commands::speedtest::is_builtin_or_special_group(node_tag);
                if !keep {
                    log::info!(
                        "[selector] 节点 [{}] 已下线，自动清理组 [{}] 的幽灵手选 Pin",
                        node_tag,
                        group
                    );
                }
                keep
            });
        }

        *self.members.write().await = members;
    }

    pub async fn config(&self) -> SelectorConfig {
        self.cfg.read().await.clone()
    }

    /// 读内核顶层路由 + 解析实际受托管的目标优选组 + 读取该组当前选择与真实成员列表（同一次 GET /proxies）
    ///
    /// 成员列表是**内核真相**：探测面的 members 来自订阅聚合解析结果，可能
    /// 包含被 ConfigBuilder 排除出组的 tag（公告/伪节点、保留名冲突），
    /// 对它们发 PUT 会被内核 400 拒绝。
    ///
    /// 路径感知门控：
    /// - 顶层存在且指向受托管自动组（`auto` / `*-auto` / `urltest` 型 `custom-*`）→ 跟随该组优选；
    /// - 顶层存在但指向非托管目标（裸节点 / `balance` / `selector` 型自定义组）→ 返回 `TakenOver`；
    /// - 顶层不存在（自定义拓扑）→ 退回默认 `cfg.group_tag`。
    fn resolve_target_group_state_from_proxies(
        proxies: &serde_json::Value,
        cfg: &SelectorConfig,
    ) -> Result<(String, String, Vec<String>), TargetGroupHold> {
        let root_now = proxies
            .get(&cfg.root_group)
            .and_then(|g| g.get("now"))
            .and_then(|n| n.as_str())
            .map(String::from);

        let target_group = match root_now {
            Some(ref target) if is_managed_auto_group(target, cfg) => target.clone(),
            Some(other) => return Err(TargetGroupHold::TakenOver(Some(other))),
            None => cfg.group_tag.clone(),
        };

        let (now, members) = extract_group_state(proxies, &target_group)
            .ok_or(TargetGroupHold::Unavailable)?;
        Ok((target_group, now, members))
    }

    /// 读内核默认被控组的当前选择 + 真实成员列表 + 顶层组当前选择（供外部/集成测试查询）
    pub async fn current_group_state(&self) -> Option<(String, Vec<String>, Option<String>)> {
        let cfg = self.cfg.read().await.clone();
        let json = self.client.get_proxies().await.ok()?;
        let proxies = json.get("proxies")?;
        let (now, members) = extract_group_state(proxies, &cfg.group_tag)?;
        let root_now = proxies
            .get(&cfg.root_group)
            .and_then(|g| g.get("now"))
            .and_then(|n| n.as_str())
            .map(String::from);
        Some((now, members, root_now))
    }

    /// 记录一次用户手选（proxy_select_node 成功后调用，**任意组**）
    ///
    /// 手选 = 用户意图的显式表达，必须与本模块的常规优选协调：
    /// - 写入手选 pin：hold_ms 驻留窗口内常规优选不得覆盖（emergency 可越过）
    /// - 同步 last_switch_at：与自动切换共用同一套驻留语义（仅当前受托管组或主被控组）
    ///
    /// pin 按 group_tag 记录：守卫的路径感知故障转移据此判断「用户是否
    /// 显式选过顶层/宿主组当前的选择」——2026-10-19 修复前只有 auto 组
    /// 的手选被记录，PROXY 组的手选会被守卫静默切回 auto。
    pub async fn notify_user_selection(&self, group_tag: &str, node_tag: &str) {
        let now = now_ms();
        let hold_ms = self.cfg.read().await.hold_ms;
        self.user_pins
            .write()
            .await
            .insert(group_tag.to_string(), (node_tag.to_string(), now));
        // last_switch_at / last_current 只对当前受托管的优选组有意义：
        // 顶层或其他非托管组手选不得污染被控组的驻留判定与当前观测。
        let is_active_target = group_tag == self.cfg.read().await.group_tag
            || self.active_group.read().await.as_deref() == Some(group_tag);
        if is_active_target {
            *self.last_switch_at.write().await = Some(now);
            // 手选后立即记录为当前选择，省一次 GET /proxies（内核已应用该选择）
            *self.last_current.write().await = Some(node_tag.to_string());
            self.reset_preflight_cooldown();
            self.table.write().await.clear_switch_out(node_tag);
        } else {
            let mut sec = self.secondary_states.write().await;
            if let Some(st) = sec.get_mut(group_tag) {
                st.last_switch_at = Some(now);
                st.last_current = Some(node_tag.to_string());
                st.reset_preflight_cooldown();
                self.table.write().await.clear_switch_out(node_tag);
            }
        }
        log::info!(
            "[selector] 用户手选 {}@{}，{}ms 内常规优选不覆盖",
            node_tag,
            group_tag,
            hold_ms
        );
    }

    /// 获取切换互斥锁（供健康守卫在子组切换时与优选串行执行）
    pub async fn is_managed_group(&self, group: &str) -> bool {
        let cfg = self.cfg.read().await;
        is_managed_auto_group(group, &cfg)
    }

    /// 记录一次外部故障转移（如健康守卫在子组内切换），刷新驻留计时避免兜底节点被过早切回
    pub async fn notify_external_failover(&self, group_tag: &str, to_node: &str, now: i64) {
        self.user_pins.write().await.remove(group_tag);
        *self.last_switch_at.write().await = Some(now);
        let is_active = self.active_group.read().await.as_deref() == Some(group_tag);
        let is_managed = is_active || self.is_managed_group(group_tag).await;
        if is_managed {
            *self.last_current.write().await = Some(to_node.to_string());
            self.reset_preflight_cooldown();
            self.table.write().await.clear_switch_out(to_node);
        }
        let mut sec = self.secondary_states.write().await;
        if let Some(st) = sec.get_mut(group_tag) {
            st.last_switch_at = Some(now);
            st.last_current = Some(to_node.to_string());
            st.reset_preflight_cooldown();
            self.table.write().await.clear_switch_out(to_node);
        }
    }

    /// 某组当前选择是否为驻留窗口内的用户手选（守卫 failover 判据）
    pub async fn is_pinned(&self, group_tag: &str, node_tag: &str, now: i64) -> bool {
        let hold_ms = self.cfg.read().await.hold_ms;
        let pins = self.user_pins.read().await;
        matches!(
            pins.get(group_tag),
            Some((tag, at)) if tag == node_tag && now - at < hold_ms
        )
    }

    /// 作废某组的手选 pin（该组选择已被非手选路径改变时调用）
    ///
    /// 守卫 4b/4c 故障转移成功后调用：pin 记录的选择已不再是当前选择，
    /// 留着会在下次匹配时误导「用户仍守着旧节点」的判断。
    pub async fn clear_pin(&self, group_tag: &str) {
        self.user_pins.write().await.remove(group_tag);
    }

    /// 申请一次挂起；返回句柄，drop 时解除
    pub fn acquire_suspend(&self, level: Suspend) -> SuspendGuard {
        let id = self.suspend.next_id.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut g) = self.suspend.active.lock() {
            g.push((id, level));
        }
        // 新请求进来就把「刚解除」标记清掉：解除事件只对紧接着的那一次选点有意
        // 义，被新一轮挂起盖过去之后它该在下一次解除时重新产生
        self.suspend
            .just_released
            .store(false, std::sync::atomic::Ordering::Relaxed);
        SuspendGuard { state: self.suspend.clone(), id }
    }

    /// 当前生效级别（在飞请求的最高级）
    pub fn suspend_level(&self) -> Suspend {
        self.suspend
            .active
            .lock()
            .map(|g| g.iter().map(|(_, l)| *l).max().unwrap_or(Suspend::Off))
            .unwrap_or(Suspend::Off)
    }

    /// 是否应挡自动优选切换（Switching 及以上）
    pub fn is_suspended(&self) -> bool {
        self.suspend_level() != Suspend::Off
    }

    /// 是否应挡健康守卫（仅 Full：用户真实出口被临时改动时）
    pub fn is_guard_suspended(&self) -> bool {
        self.suspend_level() == Suspend::Full
    }

    /// 最近一轮 run_once 观测到的内核当前选择（无网络请求）
    pub async fn last_seen_current(&self) -> Option<String> {
        self.last_current.read().await.clone()
    }

    /// 最近一轮 run_once 观测到的次级分流托管组当前选择列表（去重，无网络请求），
    /// 供 ProbeScheduler 将其一并纳入 Active 档位（物理节点去重，不重复探测）
    pub async fn last_seen_extra_currents(&self) -> Vec<String> {
        let sec = self.secondary_states.read().await;
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for st in sec.values() {
            if let Some(ref cur) = st.last_current {
                if seen.insert(cur.clone()) {
                    out.push(cur.clone());
                }
            }
        }
        out
    }

    /// 最近一轮选点决策的解释快照（无网络请求）
    pub async fn last_explain(&self) -> Option<SelectionExplain> {
        self.last_explain.read().await.clone()
    }

    #[cfg(test)]
    pub async fn last_switch_for_test(&self) -> Option<i64> {
        *self.last_switch_at.read().await
    }

    #[cfg(test)]
    pub fn pending_convergence_for_test(&self) -> bool {
        self.convergence_armed_at.load(Ordering::Relaxed) > 0
    }

    #[cfg(test)]
    pub fn disarm_convergence_for_test(&self) {
        self.convergence_armed_at.store(0, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn taken_over_for_test(&self) -> bool {
        self.taken_over.load(Ordering::Relaxed)
    }

    /// 执行一轮选点：读表 → 决策 → 下发
    ///
    /// 快照与测量均在提交锁外，写入前重新核对用户意图和组状态。
    pub async fn run_once(&self) -> Decision {
        let (d, explain) = self.run_once_inner(false).await;
        *self.last_explain.write().await = Some(explain);
        d
    }

    /// 健康守卫确认当前节点失效时调用的紧急故障转移入口：
    /// 允许穿透 `Suspend::Switching`（独立平面批量测速/解锁不改主出口，不应让用户困守死节点），
    /// 仅在 `Suspend::Full`（主 selector 正在轮换）时才让路。
    pub async fn run_emergency_failover(&self) -> Decision {
        let (d, explain) = self.run_once_inner(true).await;
        *self.last_explain.write().await = Some(explain);
        d
    }

    /// `run_once` 的实现体：返回决策的同时产出可解释快照
    async fn run_once_inner(&self, emergency_bypass_switching: bool) -> (Decision, SelectionExplain) {
        let now = now_ms();
        let mut ex = {
            let cfg = self.cfg_snapshot().await;
            SelectionExplain::hold(now, cfg.group_tag.clone(), SelectionOutcome::HoldSuspended)
        };
        if emergency_bypass_switching {
            if self.is_guard_suspended() {
                return (Decision::Hold, ex);
            }
        } else if self.is_suspended() {
            return (Decision::Hold, ex);
        }
        // 挂起刚解除的那一轮不选点，并顺手把驻留期重新上弦。
        //
        // 为什么必须这样：批量解锁/测速期间探测仍在跑，同进程里的其他节点样本
        // 被一起抬高（抢的是同一个 sing-box 的 CPU 与事件循环），而这些样本正是
        // best_of 的输入。挂起只挡住了「批内」的切换——批一结束，下一轮就会拿
        // 批内污染的排名做不可逆动作。这里补上被砍掉的那层护栏：解除后先让驻留
        // 期（5min）挡住常规优选，而全池在 fresh 窗口（2min）内已被重探过一轮，
        // 到那时排名用的是干净数据。故障转移不受影响（emergency_bypass_switching 直接放行）。
        if !emergency_bypass_switching
            && self
                .suspend
                .just_released
                .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            *self.last_switch_at.write().await = Some(now);
            log::debug!("[selector] 挂起刚解除：本轮不选点并重新上弦驻留期，等干净样本");
            ex.outcome = SelectionOutcome::HoldJustReleased;
            return (Decision::Hold, ex);
        }
        let ticket = self.client.ticket();
        let cfg = self.cfg_snapshot().await;
        let members = self.members.read().await.clone();
        if members.is_empty() {
            log::debug!("[selector] Hold：探测面成员为空");
            ex.outcome = SelectionOutcome::HoldNoMembers;
            return (Decision::Hold, ex);
        }

        // 单次 GET /proxies 快照同时服务主托管组与分流规则引用的次级 urltest 自定义组
        let proxies_json = match self.client.get_proxies().await {
            Ok(j) => j,
            Err(_) => {
                log::debug!("[selector] Hold：内核托管优选组状态不可用");
                ex.outcome = SelectionOutcome::HoldKernelUnavailable;
                return (Decision::Hold, ex);
            }
        };
        let Some(proxies_map) = proxies_json.get("proxies") else {
            log::debug!("[selector] Hold：内核托管优选组状态不可用");
            ex.outcome = SelectionOutcome::HoldKernelUnavailable;
            return (Decision::Hold, ex);
        };

        // 当前目标组与选中节点以内核为准（用户可能手动切过）；非托管接管或内核不可用则本轮主组不动，
        // 但被分流规则引用的 urltest 自定义组仍可继续在同一份快照上独立优选。
        let (target_group, current, group_members) =
            match Self::resolve_target_group_state_from_proxies(proxies_map, &cfg) {
                Ok(state) => state,
                Err(TargetGroupHold::TakenOver(root_now)) => {
                    if !self.taken_over.swap(true, Ordering::Relaxed) {
                        log::info!(
                            "[selector] 顶层 {} 指向 {}（用户手动接管），优选暂停切换、探测照常入队",
                            cfg.root_group,
                            root_now.as_deref().unwrap_or("?")
                        );
                    }
                    if !emergency_bypass_switching && !cfg.routing_auto_groups.is_empty() {
                        self.run_secondary_routing_groups(
                            proxies_map,
                            None,
                            &members,
                            &cfg,
                            now,
                            ticket,
                        )
                        .await;
                    }
                    ex.outcome = SelectionOutcome::HoldTakenOver;
                    ex.detail =
                        root_now.map(|root| format!("顶层 {} 当前指向 {}", cfg.root_group, root));
                    return (Decision::Hold, ex);
                }
                Err(TargetGroupHold::Unavailable) => {
                    if !emergency_bypass_switching && !cfg.routing_auto_groups.is_empty() {
                        self.run_secondary_routing_groups(
                            proxies_map,
                            None,
                            &members,
                            &cfg,
                            now,
                            ticket,
                        )
                        .await;
                    }
                    log::debug!("[selector] Hold：内核托管优选组状态不可用");
                    ex.outcome = SelectionOutcome::HoldKernelUnavailable;
                    return (Decision::Hold, ex);
                }
            };
        let root = proxies_map[&cfg.root_group]["now"].as_str();
        let primary = self.evaluate_primary_group(
            target_group.clone(),
            current,
            group_members,
            &members,
            &cfg,
            now,
            ex,
            ticket,
            root,
        );
        let secondary = async {
            if !emergency_bypass_switching && !cfg.routing_auto_groups.is_empty() {
                self.run_secondary_routing_groups(
                    proxies_map,
                    Some(&target_group),
                    &members,
                    &cfg,
                    now,
                    ticket,
                )
                .await;
            }
        };
        tokio::join!(primary, secondary).0
    }

    #[allow(clippy::too_many_arguments)]
    async fn evaluate_primary_group(
        &self,
        target_group: String,
        current: String,
        group_members: Vec<String>,
        members: &[String],
        cfg: &SelectorConfig,
        now: i64,
        mut ex: SelectionExplain,
        ticket: Ticket,
        root: Option<&str>,
    ) -> (Decision, SelectionExplain) {
        ex.group = target_group.clone();
        ex.current = Some(current.clone());
        *self.last_current.write().await = Some(current.clone());
        let returned_from_takeover = self.taken_over.swap(false, Ordering::Relaxed);
        let group_switched = {
            let mut ag = self.active_group.write().await;
            let changed = ag.as_deref() != Some(target_group.as_str());
            let had_prev = ag.is_some();
            if changed {
                *ag = Some(target_group.clone());
            }
            changed && had_prev
        };
        if group_switched || returned_from_takeover {
            self.reset_preflight_cooldown();
        }

        // 可选集 = 探测面成员 ∩ 内核真实组成员。
        // 探测面 members 来自聚合解析结果，可能包含被 ConfigBuilder 排除出
        // auto 组的 tag（公告/伪节点如 SKYLUMO.CC、保留名冲突）——对它们发
        // PUT 会被内核 400 拒绝，紧急回退选中时表现为"切换失败→无候选"。
        // 内核未披露成员列表（异常）时退回全量，保持旧行为。
        let selectable: Vec<String> = if group_members.is_empty() {
            members.to_vec()
        } else {
            let allowed: HashSet<&String> = group_members.iter().collect();
            members
                .iter()
                .filter(|m| allowed.contains(*m))
                .cloned()
                .collect()
        };
        if selectable.is_empty() {
            log::debug!(
                "[selector] Hold：可选集为空（探测成员 {} 与内核组成员 {} 无交集）",
                members.len(),
                group_members.len()
            );
            ex.outcome = SelectionOutcome::HoldEmptySelectable;
            ex.detail = Some(format!(
                "探测成员 {} 与内核组成员 {} 无交集",
                members.len(),
                group_members.len()
            ));
            return (Decision::Hold, ex);
        }

        // 当前节点的新鲜等效评分 + 是否已被探测确认失效；候选按等效评分排名
        // （迟滞比较双方必须同口径，最终日志与 Decision 对外仍呈现真实 RTT）
        let (
            current_score,
            current_light_score,
            current_failed,
            ranked,
            current_detail,
            best_detail,
            best_light_score,
        ) = {
            let t = self.table.read().await;
            let t = t.scores(cfg.profile(&target_group));
            let node = t.get(&current);
            let cur = t
                .effective_score_for_current(&current, now, cfg.fresh_ms)
                .map(|(_, score)| score);
            let cur_light = t
                .light_score_for_current(&current, now, cfg.fresh_ms)
                .map(|(_, score)| score);
            // 「最近一次探测失败」才是失效判据（last_probe_failed）。
            // 不能用 rtt.is_none()：从未探测过的新节点同样为 None。
            let failed = node.map(|n| n.last_probe_failed()).unwrap_or(false);
            let mut r = t.ranked_scored(&selectable, now, cfg.fresh_ms);
            // 紧急回退：当前节点已确认失效、且没有新鲜健康候选时，不能困守
            // 死节点（旧行为直接 Hold → 守卫报「已失效但无健康候选，保持当前」，
            // 用户在整个候选池枯竭期 100% 断网）。退而求其次：陈旧成功 >
            // 从未探测（见 table::emergency_candidate）；应急切换不受迟滞
            // 与增益阈值约束（decide 的 current_failed 分支）。
            // rtt 以 0 占位（未探测节点无历史延迟），仅用于日志展示。
            if r.is_empty() && failed {
                if let Some(tag) =
                    t.emergency_candidate(&selectable, now, cfg.fresh_ms * EMERGENCY_STALE_FACTOR)
                {
                    r.push((tag, 0, 0));
                }
            }
            let cur_detail = t.score_detail(&current, now, cfg.fresh_ms);
            let best_detail = r.first().map(|(tag, _, _)| t.score_detail(tag, now, cfg.fresh_ms));
            let best_light = r
                .first()
                .and_then(|(tag, _, _)| t.light_score_for(tag, now, cfg.fresh_ms))
                .map(|(_, score)| score);
            (cur, cur_light, failed, r, cur_detail, best_detail, best_light)
        };
        ex.current_light_ms = current_detail.light_ms;
        ex.current_hot_ms = current_detail.hot_ms;
        ex.current_score = current_score;
        ex.current_failed = current_failed;

        let best_scored = ranked.first().cloned();
        let best_score_ref = best_scored
            .as_ref()
            .map(|(tag, _, score)| (tag.as_str(), *score));
        let best_real_rtt = best_scored.as_ref().map(|(_, real_rtt, _)| *real_rtt);
        if let Some((tag, _, score)) = &best_scored {
            let detail = best_detail.unwrap_or_default();
            ex.best = Some(SelectionCandidate {
                tag: tag.clone(),
                light_ms: detail.light_ms,
                hot_ms: detail.hot_ms,
                score: *score,
            });
        }
        if best_scored.is_none() {
            if !self.no_candidate_logged.swap(true, Ordering::Relaxed) {
                log::debug!(
                    "[selector] 无候选：current_failed={}，可选 {}，当前节点探测失败判据亦无陈旧成功/未探测成员（紧急回退为空，后续重复抑制）",
                    current_failed,
                    selectable.len()
                );
            }
        } else {
            self.no_candidate_logged.store(false, Ordering::Relaxed);
        }

        // 用户手选 pin：目标组当前节点是驻留窗口内的手选时生效
        let user_pinned = {
            let pins = self.user_pins.read().await;
            matches!(
                pins.get(target_group.as_str()),
                Some((tag, at)) if tag == &current && now - at < cfg.hold_ms
            )
        };

        // 扫池收敛：成员集变更后的第一轮「可选集全员探明（或已知冷却退避）」完成时刻，
        // 做一次忽略增益阈值的切换到全局最优（「全部探查完毕再切最优」），
        // 之后回归常规迟滞。覆盖判据含失败/退避节点（探过或已知故障即算），手选 pin 与
        // 挂起照常生效——收敛不是故障转移，不得覆盖用户显式意图。
        let armed_at = self.convergence_armed_at.load(Ordering::Relaxed);
        let convergence_ready = armed_at > 0
            && {
                let covered = {
                    let t = self.table.read().await;
                    t.convergence_covered_count(&selectable, armed_at, now, cfg.fresh_ms)
                };
                if covered >= selectable.len() {
                    self.convergence_armed_at.store(0, Ordering::Relaxed);
                    log::info!(
                        "[selector] 扫池完成（{} 节点全部探明或退避），执行收敛判定",
                        selectable.len()
                    );
                    true
                } else {
                    false
                }
            };

        // 同口径初筛：当活跃节点有热路径观测且未明显劣化、而候选仅有轻平面观测时，
        // 若直接用 current.hot_ms 对阵 candidate.light_ms，会因「冷建连 vs 复用热连接」口径差异
        // 反复触发无意义的预检；改用双方纯轻平面评分做常规初筛，明显劣化时仍直接走真实路径比对。
        let current_hot_severely_degraded = current_detail.hot_ms.is_some_and(|hot| {
            hot >= ACTIVE_HOT_DEGRADED_FLOOR_MS
                || current_detail.light_ms.is_some_and(|light| {
                    (hot as u32) > (light as u32) * 3 / 2 + 150
                        || hot.saturating_sub(light) >= 300
                })
        });
        let use_light_screening = !current_failed
            && current_detail.hot_ms.is_some()
            && current_detail.light_ms.is_some()
            && current_light_score.is_some()
            && !current_hot_severely_degraded
            && best_detail.is_some_and(|d| d.hot_ms.is_none())
            && best_light_score.is_some();
        let (screen_current_score, screen_best_ref) = if use_light_screening {
            let best_ref = match (best_score_ref, best_light_score) {
                (Some((tag, _)), Some(ls)) => Some((tag, ls)),
                (other, _) => other,
            };
            (current_light_score, best_ref)
        } else {
            (current_score, best_score_ref)
        };

        let (raw, hold_reason) = decide_explained(
            &current,
            screen_current_score,
            current_failed,
            screen_best_ref,
            cfg,
            *self.last_switch_at.read().await,
            now,
            user_pinned,
        );

        // 事件性升级：扫池收敛 / 手动接管回归沿 / 切换托管策略组到来，而常规决策因迟滞 Hold
        // 时，直接切到全局最优（fast 语义：先保可用/回归即用最优）。
        let mut d = upgrade_hold_for_event(
            &raw,
            convergence_ready || returned_from_takeover || group_switched,
            user_pinned,
            best_score_ref,
            &current,
        );
        ex.outcome = match &d {
            Decision::Switch { emergency: true, .. } => SelectionOutcome::SwitchedEmergency,
            Decision::Switch { fast: true, .. } => SelectionOutcome::SwitchedFast,
            Decision::Switch { .. } => SelectionOutcome::Switched,
            Decision::Hold => match hold_reason {
                Some(HoldReason::NoCandidate) => SelectionOutcome::HoldNoCandidate,
                Some(HoldReason::AlreadyOptimal) => SelectionOutcome::HoldAlreadyOptimal,
                Some(HoldReason::Pinned) => SelectionOutcome::HoldPinned,
                Some(HoldReason::HoldWindow { remaining_ms }) => {
                    ex.hold_remaining_ms = Some(remaining_ms);
                    SelectionOutcome::HoldWindow
                }
                Some(HoldReason::InsufficientGain { required_gain_ms }) => {
                    ex.required_gain_ms = Some(required_gain_ms);
                    if use_light_screening {
                        if let (Some(cl), Some(bl)) = (current_light_score, best_light_score) {
                            ex.detail = Some(format!(
                                "轻平面同口径初筛获益不足（当前 {}ms vs 候选 {}ms，需 ≥{}ms）",
                                cl, bl, required_gain_ms
                            ));
                        }
                    }
                    SelectionOutcome::HoldInsufficientGain
                }
                None => SelectionOutcome::Hold,
            },
        };
        // 决策结果中的 rtt_ms 始终对外呈现真实延迟（而非加权等效分）
        if let Decision::Switch { ref mut rtt_ms, .. } = d {
            if let Some(real) = best_real_rtt {
                *rtt_ms = real;
            }
        }

        // 切换前预检：经主实例实测候选的真实路径延迟。轻平面快的节点在用户
        // 真实内核上可能完全不可用（实测多次切换后 5~8 秒内即被守卫判死），
        // 预检把这类失败挡在切换之前，失败候选顺延到下一名。
        if let Decision::Switch { emergency, fast, .. } = &d {
            let require_gain = !emergency && !fast;
            if require_gain {
                let cooldown_until = self.preflight_cooldown_until.load(Ordering::Relaxed);
                if now < cooldown_until {
                    let rem = cooldown_until - now;
                    ex.outcome = SelectionOutcome::HoldPreflightFailed;
                    ex.hold_remaining_ms = Some(rem);
                    ex.detail = Some(format!("预检冷却期内（剩余 {}s）", (rem + 999) / 1000));
                    return (Decision::Hold, ex);
                }
            }
            match self
                .preflight_candidates(
                    &self.client,
                    &ranked,
                    &current,
                    require_gain,
                    *emergency,
                    cfg,
                    &target_group,
                )
                .await
            {
                PreflightOutcome::Pass { tag, rtt } => {
                    self.reset_preflight_cooldown();
                    if let Decision::Switch { to, rtt_ms, .. } = &mut d {
                        if *to != tag {
                            log::info!("[selector] 预检：原候选 {} 未通过，改切 {}", to, tag);
                            ex.detail = Some(format!(
                                "原评分第一 {} 未通过真实路径预检，改切 {}",
                                to, tag
                            ));
                        }
                        *to = tag;
                        *rtt_ms = rtt;
                    }
                }
                PreflightOutcome::InsufficientGain {
                    tried,
                    skipped,
                    unreachable,
                } => {
                    let cd_sec = if require_gain {
                        Some(self.arm_preflight_cooldown(now_ms()) / 1000)
                    } else {
                        None
                    };
                    if unreachable > 0 {
                        log::warn!(
                            "[selector] 预检：{} 个候选中 {} 个获益不足、{} 个不可达，本轮保持当前 {}{}",
                            tried,
                            skipped,
                            unreachable,
                            current,
                            cd_sec.map(|s| format!("（预检冷却 {}s）", s)).unwrap_or_default()
                        );
                        ex.detail = Some(format!(
                            "{} 个候选中 {} 个获益不足、{} 个不可达{}",
                            tried,
                            skipped,
                            unreachable,
                            cd_sec.map(|s| format!("，预检冷却 {}s", s)).unwrap_or_default()
                        ));
                    } else {
                        log::info!(
                            "[selector] 预检：{} 个候选真实路径获益不足（跳过 {} 个），本轮保持当前 {}{}",
                            tried,
                            skipped,
                            current,
                            cd_sec.map(|s| format!("（预检冷却 {}s）", s)).unwrap_or_default()
                        );
                        ex.detail = Some(format!(
                            "{} 个候选真实路径获益不足（已跳过 {} 个）{}",
                            tried,
                            skipped,
                            cd_sec.map(|s| format!("，预检冷却 {}s", s)).unwrap_or_default()
                        ));
                    }
                    ex.outcome = SelectionOutcome::HoldPreflightFailed;
                    return (Decision::Hold, ex);
                }
                PreflightOutcome::AllUnreachable { tried } => {
                    let cd_sec = if require_gain {
                        Some(self.arm_preflight_cooldown(now_ms()) / 1000)
                    } else {
                        None
                    };
                    log::warn!(
                        "[selector] 预检：{} 个候选真实路径均不可用，本轮保持当前 {}{}",
                        tried,
                        current,
                        cd_sec.map(|s| format!("（预检冷却 {}s）", s)).unwrap_or_default()
                    );
                    ex.outcome = SelectionOutcome::HoldPreflightFailed;
                    ex.detail = Some(format!(
                        "{} 个候选真实路径均不可用{}",
                        tried,
                        cd_sec.map(|s| format!("，预检冷却 {}s", s)).unwrap_or_default()
                    ));
                    return (Decision::Hold, ex);
                }
                PreflightOutcome::KernelUnavailable => {
                    log::debug!("[selector] 预检：主实例不可达，本轮放弃切换");
                    ex.outcome = SelectionOutcome::HoldPreflightKernelUnavailable;
                    ex.detail = Some("主实例不可达，无法区分节点故障与内核故障".to_string());
                    return (Decision::Hold, ex);
                }
            }
        }

        if let Decision::Switch {
            from,
            to,
            rtt_ms,
            emergency,
            fast,
        } = &d
        {
            if self.is_guard_suspended()
                || (!*emergency && self.is_suspended())
                || (*emergency
                    && self
                        .table
                        .read()
                        .await
                        .get(from)
                        .is_some_and(|n| !n.last_probe_failed()))
            {
                return (Decision::Hold, ex);
            }
            let cleanup = if *emergency {
                Cleanup::Failed
            } else if cfg.close_connections_on_switch {
                Cleanup::Idle
            } else {
                Cleanup::Preserve
            };
            match self
                .client
                .commit(
                    ticket,
                    &target_group,
                    Some(from),
                    root.map(|r| (cfg.root_group.as_str(), r)),
                    to,
                    cleanup,
                )
                .await
            {
                Ok(()) => {
                    // 预检可能耗时数秒，记账用下发完成时刻，避免驻留期被提前起算
                    let switch_at = now_ms();
                    *self.last_switch_at.write().await = Some(switch_at);
                    // 同步更新最近观测到的当前选择：避免外层 run_selection 紧接着读
                    // last_seen_current() 仍拿到切换前的旧节点并误将死节点重新 touch_active
                    *self.last_current.write().await = Some(to.clone());
                    // 切换成功即作废该组的手选 pin（内核选择已变，pin 失去对象）
                    self.user_pins.write().await.remove(&target_group);
                    {
                        let mut table = self.table.write().await;
                        table.clear_switch_out(to);
                        if let Some(n) = table.get_mut(to) {
                            n.next_due_at = switch_at + 2_000;
                        }
                    }
                    ex.target = Some(to.clone());
                    if *emergency {
                        // 仅在故障转移（当前节点已确认失效）时定向切断仍挂在旧节点上的连接；
                        // 常规优选与 fast 切换保留存量健康连接，避免长连接被无故打断。
                        // 同步降级旧节点为 Cooling（作废延迟并刷新 last_failed_at）且将新节点置为 Active，
                        // 防止健康守卫兜底轮换随后把刚判死的节点在数秒内弹回。
                        {
                            let mut t = self.table.write().await;
                            t.demote_failed_active(from, super::table::FailureClass::Unknown, switch_at);
                            t.pin_active_deferred(to, switch_at);
                        }
                        if *rtt_ms == 0 {
                            log::warn!(
                                "[selector] 紧急回退：{} 已失效且无新鲜健康候选，{} -> {}（陈旧/未探测节点，试通）",
                                target_group,
                                current,
                                to
                            );
                            ex.detail = Some("无新鲜健康候选，尝试陈旧/未探测节点".to_string());
                        } else {
                            log::warn!(
                                "[selector] 故障转移：{} 已失效，{} -> {}（{}ms）",
                                target_group,
                                current,
                                to,
                                rtt_ms
                            );
                        }
                    } else if *fast {
                        log::info!(
                            "[selector] {} 立即切换（先保可用）: {} -> {}（{}ms）",
                            target_group,
                            current,
                            to,
                            rtt_ms
                        );
                    } else {
                        self.table.write().await.record_switch_out(from, switch_at);
                        log::info!(
                            "[selector] {} 切换: {} -> {}（{}ms）",
                            target_group,
                            current,
                            to,
                            rtt_ms
                        );
                    }
                }
                Err(e) => {
                    // 切换失败不回滚：内核仍用旧选择，那仍是一个已知节点。
                    // 不重试是刻意的——下一轮 tick 会再决策，避免在此处
                    // 阻塞调度循环（若内核正在重启，重试也只会连续失败）。
                    log::warn!("[selector] 切换到 {} 失败: {}", to, e);
                    ex.outcome = SelectionOutcome::HoldSwitchFailed;
                    ex.detail = Some(format!("切换指令下发失败: {}", e));
                    return (Decision::Hold, ex);
                }
            }
        }
        (d, ex)
    }

    /// 对被已启用分流规则引用的次级 urltest 自定义组执行自动优选：
    /// 复用本轮已拉取的 `proxies` 快照与共享 `ProbeTable`（稳态零额外网络请求），
    /// 仅在某个组真正决定切换时对该组候选按需执行主实例预检。
    async fn run_secondary_routing_groups(
        &self,
        proxies: &serde_json::Value,
        primary_group: Option<&str>,
        members: &[String],
        cfg: &SelectorConfig,
        now: i64,
        ticket: Ticket,
    ) {
        let active_set: HashSet<&str> =
            cfg.routing_auto_groups.iter().map(String::as_str).collect();
        {
            let mut sec = self.secondary_states.write().await;
            sec.retain(|k, _| active_set.contains(k.as_str()));
        }

        let mut groups = FuturesUnordered::new();
        for group_tag in &cfg.routing_auto_groups {
            if groups.len() >= 3 {
                groups.next().await;
            }
            groups.push(async move {
            if primary_group == Some(group_tag.as_str()) {
                return;
            }
            let Some((current, group_members)) = extract_group_state(proxies, group_tag) else {
                return;
            };
            let selectable: Vec<String> = if group_members.is_empty() {
                members.to_vec()
            } else {
                let allowed:HashSet<&String>=group_members.iter().collect();
                members.iter().filter(|m| allowed.contains(*m))
                    .cloned()
                    .collect()
            };
            if selectable.is_empty() {
                return;
            }

            let (last_switch_at, armed_at) = {
                let mut sec = self.secondary_states.write().await;
                let st = sec.entry(group_tag.clone()).or_insert_with(|| SecondaryGroupState {
                    convergence_armed_at: now,
                    ..SecondaryGroupState::default()
                });
                st.last_current = Some(current.clone());
                (st.last_switch_at, st.convergence_armed_at)
            };

            let (
                current_score,
                current_light_score,
                current_failed,
                ranked,
                current_detail,
                best_detail,
                best_light_score,
            ) = {
                let t = self.table.read().await;
                let t=t.scores(cfg.profile(group_tag));
            let node = t.get(&current);
                let cur = t
                    .effective_score_for_current(&current, now, cfg.fresh_ms)
                    .map(|(_, score)| score);
                let cur_light = t
                    .light_score_for_current(&current, now, cfg.fresh_ms)
                    .map(|(_, score)| score);
                let failed = node.map(|n| n.last_probe_failed()).unwrap_or(false);
                let mut r = t.ranked_scored(&selectable, now, cfg.fresh_ms);
                if r.is_empty() && failed {
                    if let Some(tag) = t.emergency_candidate(
                        &selectable,
                        now,
                        cfg.fresh_ms * EMERGENCY_STALE_FACTOR,
                    ) {
                        r.push((tag, 0, 0));
                    }
                }
                let cur_detail = t.score_detail(&current, now, cfg.fresh_ms);
                let best_detail = r
                    .first()
                    .map(|(tag, _, _)| t.score_detail(tag, now, cfg.fresh_ms));
                let best_light = r
                    .first()
                    .and_then(|(tag, _, _)| t.light_score_for(tag, now, cfg.fresh_ms))
                    .map(|(_, score)| score);
                (
                    cur,
                    cur_light,
                    failed,
                    r,
                    cur_detail,
                    best_detail,
                    best_light,
                )
            };

            let best_scored = ranked.first().cloned();
            let best_score_ref = best_scored
                .as_ref()
                .map(|(tag, _, score)| (tag.as_str(), *score));
            let best_real_rtt = best_scored.as_ref().map(|(_, real_rtt, _)| *real_rtt);

            {
                let mut sec = self.secondary_states.write().await;
                if let Some(st) = sec.get_mut(group_tag) {
                    if best_scored.is_none() {
                        if !st.no_candidate_logged {
                            st.no_candidate_logged = true;
                            log::debug!(
                                "[selector] 分流组 {} 无新鲜候选（current_failed={}，可选 {}）",
                                group_tag,
                                current_failed,
                                selectable.len()
                            );
                        }
                    } else {
                        st.no_candidate_logged = false;
                    }
                }
            }

            let user_pinned = {
                let pins = self.user_pins.read().await;
                matches!(
                    pins.get(group_tag.as_str()),
                    Some((tag, at)) if tag == &current && now - at < cfg.hold_ms
                )
            };

            let convergence_ready = armed_at > 0 && {
                let covered = {
                    let t = self.table.read().await;
                    t.convergence_covered_count(&selectable, armed_at, now, cfg.fresh_ms)
                };
                if covered >= selectable.len() {
                    if let Some(st) = self.secondary_states.write().await.get_mut(group_tag) {
                        st.convergence_armed_at = 0;
                    }
                    log::info!(
                        "[selector] 分流组 {} 扫池完成（{} 节点全部探明或退避），执行收敛判定",
                        group_tag,
                        selectable.len()
                    );
                    true
                } else {
                    false
                }
            };

            let current_hot_severely_degraded = current_detail.hot_ms.is_some_and(|hot| {
                hot >= ACTIVE_HOT_DEGRADED_FLOOR_MS
                    || current_detail.light_ms.is_some_and(|light| {
                        (hot as u32) > (light as u32) * 3 / 2 + 150
                            || hot.saturating_sub(light) >= 300
                    })
            });
            let use_light_screening = !current_failed
                && current_detail.hot_ms.is_some()
                && current_detail.light_ms.is_some()
                && current_light_score.is_some()
                && !current_hot_severely_degraded
                && best_detail.is_some_and(|d| d.hot_ms.is_none())
                && best_light_score.is_some();
            let (screen_current_score, screen_best_ref) = if use_light_screening {
                let best_ref = match (best_score_ref, best_light_score) {
                    (Some((tag, _)), Some(ls)) => Some((tag, ls)),
                    (other, _) => other,
                };
                (current_light_score, best_ref)
            } else {
                (current_score, best_score_ref)
            };

            let (raw, _) = decide_explained(
                &current,
                screen_current_score,
                current_failed,
                screen_best_ref,
                cfg,
                last_switch_at,
                now,
                user_pinned,
            );
            let mut d = upgrade_hold_for_event(
                &raw,
                convergence_ready,
                user_pinned,
                best_score_ref,
                &current,
            );
            if let Decision::Switch { ref mut rtt_ms, .. } = d {
                if let Some(real) = best_real_rtt {
                    *rtt_ms = real;
                }
            }

            if let Decision::Switch {
                emergency, fast, ..
            } = &d
            {
                let require_gain = !emergency && !fast;
                if require_gain {
                    let cooldown_until = self
                        .secondary_states
                        .read()
                        .await
                        .get(group_tag)
                        .map(|s| s.preflight_cooldown_until)
                        .unwrap_or(0);
                    if now < cooldown_until {
                        return;
                    }
                }
                match self
                    .preflight_candidates(&self.client,&ranked, &current, require_gain, *emergency,cfg,group_tag)
                    .await
                {
                    PreflightOutcome::Pass { tag, rtt } => {
                        if let Some(st) = self.secondary_states.write().await.get_mut(group_tag) {
                            st.reset_preflight_cooldown();
                        }
                        if let Decision::Switch { to, rtt_ms, .. } = &mut d {
                            *to = tag;
                            *rtt_ms = rtt;
                        }
                    }
                    PreflightOutcome::InsufficientGain {
                        tried,
                        skipped,
                        unreachable,
                    } => {
                        let cd_sec = if require_gain {
                            self.secondary_states
                                .write()
                                .await
                                .get_mut(group_tag)
                                .map(|st| st.arm_preflight_cooldown(now_ms()) / 1000)
                        } else {
                            None
                        };
                        log::info!(
                            "[selector] 分流组 {} 预检未通过（{} 候选中 {} 获益不足、{} 不可达），保持当前 {}{}",
                            group_tag,
                            tried,
                            skipped,
                            unreachable,
                            current,
                            cd_sec.map(|s| format!("（冷却 {}s）", s)).unwrap_or_default()
                        );
                        return;
                    }
                    PreflightOutcome::AllUnreachable { tried } => {
                        let cd_sec = if require_gain {
                            self.secondary_states
                                .write()
                                .await
                                .get_mut(group_tag)
                                .map(|st| st.arm_preflight_cooldown(now_ms()) / 1000)
                        } else {
                            None
                        };
                        log::warn!(
                            "[selector] 分流组 {} 预检：{} 个候选真实路径均不可用，保持当前 {}{}",
                            group_tag,
                            tried,
                            current,
                            cd_sec.map(|s| format!("（冷却 {}s）", s)).unwrap_or_default()
                        );
                        return;
                    }
                    PreflightOutcome::KernelUnavailable => {
                        return;
                    }
                }
            }

            if let Decision::Switch {
                from,
                to,
                rtt_ms,
                emergency,
                fast,
            } = &d
            {
                if self.is_guard_suspended() || (!*emergency && self.is_suspended()) ||
                    (*emergency && self.table.read().await.get(from).is_some_and(|n|!n.last_probe_failed())) {return;}
                let cleanup=if *emergency {Cleanup::Failed} else if cfg.close_connections_on_switch {Cleanup::Idle} else {Cleanup::Preserve};
                match self.client.commit(ticket,group_tag,Some(from),None,to,cleanup).await {
                    Ok(()) => {
                        let switch_at = now_ms();
                        if let Some(st) = self.secondary_states.write().await.get_mut(group_tag) {
                            st.last_switch_at = Some(switch_at);
                            st.last_current = Some(to.clone());
                        }
                        self.user_pins.write().await.remove(group_tag);
                        {
                        let mut table=self.table.write().await;
                        table.clear_switch_out(to);
                        if let Some(n)=table.get_mut(to){n.next_due_at=switch_at+2_000;}
                    }
                        if *emergency {
                            {
                                let mut t = self.table.write().await;
                                t.demote_failed_active(
                                    from,
                                    super::table::FailureClass::Unknown,
                                    switch_at,
                                );
                                t.pin_active_deferred(to, switch_at);
                            }
                            log::warn!(
                                "[selector] 分流组 {} 故障转移: {} -> {}（{}ms）",
                                group_tag,
                                current,
                                to,
                                rtt_ms
                            );
                        } else if *fast {
                            log::info!(
                                "[selector] 分流组 {} 立即切换（先保可用）: {} -> {}（{}ms）",
                                group_tag,
                                current,
                                to,
                                rtt_ms
                            );
                        } else {
                            self.table.write().await.record_switch_out(from, switch_at);
                            log::info!(
                                "[selector] 分流组 {} 切换: {} -> {}（{}ms）",
                                group_tag,
                                current,
                                to,
                                rtt_ms
                            );
                        }
                    }
                    Err(e) => {
                        log::warn!("[selector] 分流组 {} 切换到 {} 失败: {}", group_tag, to, e);
                    }
                }
            }
            });
        }
        while groups.next().await.is_some(){}
    }

    /// 选出最优但不下发（供前端「推荐节点」展示）
    pub async fn recommend(&self) -> Option<(String, u16)> {
        let members = self.members.read().await.clone();
        let fresh_ms = self.cfg.read().await.fresh_ms;
        let t = self.table.read().await;
        t.best_of(&members, now_ms(), fresh_ms)
    }

    /// 相同运行环境、地址、节点和超时的预检只发起一次，紧急路径有独立预算。
    pub(crate) async fn check_path(
        &self,
        client: &ClashApiClient,
        tag: &str,
        url: &str,
        timeout_ms: u64,
        urgent: bool,
    ) -> Result<u16, DelayTestError> {
        use std::time::Duration;
        let generation = self.table.read().await.generation;
        let key = (
            tag.to_owned(),
            url.to_owned(),
            timeout_ms,
            generation,
            client.ticket(),
            self.plane.as_ref().map_or(0, |p| p.epoch()),
        );
        let cell = {
            let mut map = self.checks.lock().await;
            map.retain(|_, c| Arc::strong_count(c) > 1);
            map.entry(key.clone()).or_default().clone()
        };
        let result = cell
            .get_or_init(|| async {
                let budget = if urgent {
                    &self.urgent_budget
                } else {
                    &self.normal_budget
                };
                let _permit = budget.acquire().await.unwrap();
                let timeout = Duration::from_millis(timeout_ms);
                let check = async {
                    let delay = client.get_node_delay_typed(tag, url, timeout_ms);
                    let Some(plane) = &self.plane else {
                        return delay.await;
                    };
                    let (main, strict) = tokio::join!(delay, plane.verify(tag, url, timeout));
                    if let Some(ok) = strict {
                        let mut table = self.table.write().await;
                        if client.ticket() != key.4 || generation != table.generation {
                            return Err(DelayTestError::Transport("网络或配置已变化".into()));
                        }
                        if let Some(n) = table.get_mut(tag) {
                            if ok {
                                n.evidence.application_ok = Some(now_ms())
                            } else {
                                n.evidence.application_failed = Some(now_ms())
                            }
                        }
                    }
                    match (main, strict) {
                        (Ok(ms), Some(true)) => Ok(ms),
                        (Err(e), _) => Err(e),
                        _ => Err(DelayTestError::Transport("独立目标未通过，暂缓切换".into())),
                    }
                };
                tokio::time::timeout(timeout + Duration::from_millis(PREFLIGHT_SLACK_MS), check)
                    .await
                    .unwrap_or_else(|_| Err(DelayTestError::Transport("预检超时".into())))
            })
            .await
            .clone();
        let mut map = self.checks.lock().await;
        if map.get(&key).is_some_and(|v| Arc::ptr_eq(v, &cell)) {
            map.remove(&key);
        }
        result
    }

    pub(crate) async fn emergency_target(
        &self,
        client: &ClashApiClient,
        group: &str,
        current: &str,
        members: &[String],
        fallback: Option<String>,
    ) -> Option<String> {
        let cfg = self.config().await;
        let mut ranked = self
            .table
            .read()
            .await
            .scores(cfg.profile(group))
            .ranked_scored(members, now_ms(), cfg.fresh_ms);
        ranked.retain(|(tag, _, _)| tag != current);
        if ranked.is_empty() {
            if let Some(tag) = fallback {
                ranked.push((tag, 0, 0));
            }
        }
        match self
            .preflight_candidates(client, &ranked, current, false, true, &cfg, group)
            .await
        {
            PreflightOutcome::Pass { tag, .. } => Some(tag),
            _ => None,
        }
    }

    async fn preflight_candidates(
        &self,
        client: &ClashApiClient,
        ranked: &[(String, u16, u16)],
        current: &str,
        require_gain: bool,
        emergency: bool,
        cfg: &SelectorConfig,
        group: &str,
    ) -> PreflightOutcome {
        let ticket = client.ticket();
        let limit = if emergency {
            EMERGENCY_CANDIDATES
        } else {
            PREFLIGHT_CANDIDATES
        };
        let (generation, candidates) = {
            let t = self.table.read().await;
            (
                t.generation,
                t.candidates(ranked, current, emergency, now_ms(), limit),
            )
        };
        let started = now_ms();
        // 紧急预检共用一个截止时间，含等待并发许可的时间。补选不能再等一个完整超时。
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_millis(cfg.preflight_timeout_ms + PREFLIGHT_SLACK_MS);
        let check = |(idx, tag): (usize, String)| async move {
            if emergency && idx == 2 {
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            }
            let probe = self.check_path(
                client,
                &tag,
                cfg.target(group),
                cfg.preflight_timeout_ms,
                emergency,
            );
            let res = if emergency {
                tokio::time::timeout_at(deadline, probe)
                    .await
                    .unwrap_or_else(|_| {
                        Err(DelayTestError::Transport("本轮紧急预检预算已用完".into()))
                    })
            } else {
                probe.await
            };
            (idx, tag, res)
        };
        let mut remaining = candidates.into_iter().enumerate();
        let mut tasks = FuturesUnordered::new();
        for item in remaining.by_ref().take(PREFLIGHT_CANDIDATES) {
            tasks.push(check(item));
        }
        let mut attempted = 0;
        let mut answered = 0;
        let mut valid = Vec::new();
        while let Some((idx, tag, res)) = tasks.next().await {
            attempted += 1;
            let mut t = self.table.write().await;
            if generation != t.generation || ticket != client.ticket() {
                return PreflightOutcome::KernelUnavailable;
            }
            let Some(n) = t.get_mut(&tag) else { continue };
            if n.hot_rtt_at.is_some_and(|ts| ts > started)
                || n.last_failed_at.is_some_and(|ts| ts > started)
            {
                continue;
            }
            match res {
                Ok(rtt) => {
                    answered += 1;
                    n.record_hot_rtt(rtt, now_ms());
                    if emergency {
                        return PreflightOutcome::Pass { tag, rtt };
                    }
                    valid.push((idx, tag, rtt));
                }
                Err(DelayTestError::NodeFailure { status, .. }) => {
                    answered += 1;
                    if cfg.target(group) == cfg.probe_url
                        && n.last_ok_at.is_none_or(|ts| ts <= started)
                    {
                        n.record_failure(
                            if status == Some(504) {
                                super::table::FailureClass::Timeout
                            } else {
                                super::table::FailureClass::Unreachable
                            },
                            now_ms(),
                        );
                    }
                    // 仅内核明确返回的节点失败触发补选。控制接口错误和超时不扩大探测。
                    if emergency
                        && answered >= 2
                        && !self.is_guard_suspended()
                        && tokio::time::Instant::now() < deadline
                    {
                        if let Some(item) = remaining.next() {
                            tasks.push(check(item));
                        }
                    }
                }
                Err(DelayTestError::Transport(_)) => {}
            }
        }
        if attempted > 0 && answered == 0 {
            return PreflightOutcome::KernelUnavailable;
        }
        // 被取消、控制接口无回应、已有更新结果的请求不应计作不可达。
        let tried = answered;
        if valid.is_empty() {
            return PreflightOutcome::AllUnreachable { tried };
        }
        let t = self.table.read().await;
        let now = now_ms();
        let t = t.scores(cfg.profile(group));
        let cur = t
            .effective_score_for_current(current, now, cfg.fresh_ms)
            .map(|(_, s)| s);
        let cost = |tag: &str| {
            t.effective_score_for(tag, now, cfg.fresh_ms)
                .map(|(_, s)| s)
                .unwrap_or(u16::MAX)
        };
        valid.sort_by_key(|(i, tag, _)| (cost(tag), *i));
        let skipped = valid.len();
        for (_, tag, rtt) in valid {
            if require_gain
                && cur.is_some_and(|c| {
                    u32::from(cost(&tag)) + u32::from(required_gain_ms(c, cfg.gain(group)))
                        > u32::from(c)
                })
            {
                continue;
            }
            return PreflightOutcome::Pass { tag, rtt };
        }
        PreflightOutcome::InsufficientGain {
            tried,
            skipped,
            unreachable: tried - skipped,
        }
    }
}

fn extract_group_state(
    proxies: &serde_json::Value,
    group_tag: &str,
) -> Option<(String, Vec<String>)> {
    let group = proxies.get(group_tag)?;
    let now = group.get("now")?.as_str()?.to_string();
    let members = group
        .get("all")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    Some((now, members))
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::table::{FailureClass, NodeProbe, ProbeTable};

    const NOW: i64 = 1_700_000_000_000;

    fn cfg() -> SelectorConfig {
        SelectorConfig::default()
    }

    #[test]
    fn no_candidate_means_hold_never_switch_to_stale() {
        // 陈旧的"最优"比没有最优更危险：会把用户切到已下线节点
        assert_eq!(decide("A", Some(100), false, None, &cfg(), None, NOW, false), Decision::Hold);
    }

    #[test]
    fn same_node_is_hold() {
        assert_eq!(decide("A", Some(100), false, Some(("A", 100)), &cfg(), None, NOW, false), Decision::Hold);
    }

    #[test]
    fn switches_when_candidate_is_clearly_better() {
        let d = decide("A", Some(900), false, Some(("B", 200)), &cfg(), None, NOW, false);
        assert_eq!(
            d,
            Decision::Switch { from: "A".into(), to: "B".into(), rtt_ms: 200, emergency: false, fast: false }
        );
    }

    #[test]
    fn marginal_gain_does_not_switch() {
        // 只快 30ms < 阈值 50ms：属于噪声，不值得重建用户连接
        let d = decide("A", Some(800), false, Some(("B", 770)), &cfg(), None, NOW, false);
        assert_eq!(d, Decision::Hold);
    }

    #[test]
    fn gain_exactly_at_threshold_switches() {
        // cur=200（固定阈值区间内）：200-150=50 == min_gain_ms，边界上应切
        let d = decide("A", Some(200), false, Some(("B", 150)), &cfg(), None, NOW, false);
        assert!(matches!(d, Decision::Switch { .. }));
    }

    #[test]
    fn hold_reasons_distinguish_no_candidate_optimal_pin_window_and_gain() {
        let (d, r) = decide_explained("A", Some(100), false, None, &cfg(), None, NOW, false);
        assert_eq!((d, r), (Decision::Hold, Some(HoldReason::NoCandidate)));

        let (_, r) =
            decide_explained("A", Some(100), false, Some(("A", 100)), &cfg(), None, NOW, false);
        assert_eq!(r, Some(HoldReason::AlreadyOptimal));

        let (_, r) =
            decide_explained("A", Some(900), false, Some(("B", 200)), &cfg(), Some(NOW), NOW, true);
        assert_eq!(r, Some(HoldReason::Pinned), "手选 pin 必须可解释");

        let (_, r) = decide_explained(
            "A",
            Some(900),
            false,
            Some(("B", 200)),
            &cfg(),
            Some(NOW - 60_000),
            NOW,
            false,
        );
        assert_eq!(
            r,
            Some(HoldReason::HoldWindow {
                remaining_ms: cfg().hold_ms - 60_000
            }),
            "驻留期 Hold 必须带剩余时间"
        );

        let (_, r) =
            decide_explained("A", Some(800), false, Some(("B", 770)), &cfg(), None, NOW, false);
        assert_eq!(
            r,
            Some(HoldReason::InsufficientGain {
                required_gain_ms: 160
            }),
            "增益不足 Hold 必须带所需阈值（慢节点的自适应值）"
        );
    }

    #[test]
    fn slow_current_requires_proportional_gain() {
        // cur=800：自适应阈值 max(50, 800×20%=160)，只快 120ms 不够
        let d = decide("A", Some(800), false, Some(("B", 680)), &cfg(), None, NOW, false);
        assert_eq!(d, Decision::Hold);
        // 恰好快 160ms 达到自适应阈值
        let d = decide("A", Some(800), false, Some(("B", 640)), &cfg(), None, NOW, false);
        assert!(matches!(d, Decision::Switch { .. }));
        // 中等延迟 cur=400：max(50, 400×20%=80) 同样按比例生效
        let d = decide("A", Some(400), false, Some(("B", 340)), &cfg(), None, NOW, false);
        assert_eq!(d, Decision::Hold);
        let d = decide("A", Some(400), false, Some(("B", 320)), &cfg(), None, NOW, false);
        assert!(matches!(d, Decision::Switch { .. }));
    }

    #[test]
    fn unknown_current_switches_immediately_when_healthy_candidate_exists() {
        // current_rtt=None（内核刚恢复选择/数据过期）→ 无基线无从谈收益，
        // 但可用性优先：已有新鲜健康候选就立即切换，先把网通上。
        // （旧行为「无基线恒 Hold」会让内核恢复的死选择继续服役：
        // 2026-10-13 实录中用户因此在坏节点上干等了数分钟。）
        let d = decide("A", None, false, Some(("B", 800)), &cfg(), None, NOW, false);
        assert_eq!(
            d,
            Decision::Switch { from: "A".into(), to: "B".into(), rtt_ms: 800, emergency: false, fast: true },
            "无基线但有健康候选时必须立即切换"
        );
    }

    #[test]
    fn unknown_current_with_user_pin_still_holds() {
        // 反向保护：无基线的当前节点若是用户手选的，立即切换同样不得覆盖
        let d = decide("A", None, false, Some(("B", 100)), &cfg(), Some(NOW), NOW, true);
        assert_eq!(d, Decision::Hold, "手选 pin 期间立即切换也不得触发");
    }

    #[test]
    fn unknown_current_without_candidate_still_holds() {
        // 无基线且无健康候选：宁可保持，也不要切到陈旧数据指向的节点
        let d = decide("A", None, false, None, &cfg(), None, NOW, false);
        assert_eq!(d, Decision::Hold);
    }

    #[test]
    fn user_pin_blocks_regular_switch_but_not_emergency() {
        // 手选保护：驻留窗口内常规优选不得覆盖手选节点
        let d = decide("A", Some(900), false, Some(("B", 200)), &cfg(), Some(NOW), NOW, true);
        assert_eq!(d, Decision::Hold, "手选 pin 期间常规优选不得切换");
        // 但故障转移可越过 pin：手选节点已死时必须切
        let d2 = decide("A", Some(900), true, Some(("B", 200)), &cfg(), Some(NOW), NOW, true);
        assert!(
            matches!(d2, Decision::Switch { emergency: true, .. }),
            "手选节点失效时 emergency 切换必须生效"
        );
    }

    #[test]
    fn respects_hold_window() {
        // 刚切过 1 分钟内不动
        let d = decide("B", Some(800), false, Some(("C", 100)), &cfg(), Some(NOW - 60_000), NOW, false);
        assert_eq!(d, Decision::Hold, "驻留期内应保持不动");
    }

    #[test]
    fn allows_switch_after_hold_window() {
        let d = decide("B", Some(800), false, Some(("C", 100)), &cfg(), Some(NOW - 700_000), NOW, false);
        assert!(matches!(d, Decision::Switch { .. }));
    }

    #[test]
    fn extreme_rtt_does_not_overflow() {
        // u16 加法溢出防护：65535 + 50 在 u16 下会回绕成 85，从而误判为「不够快」
        let d = decide("A", Some(u16::MAX), false, Some(("B", 1)), &cfg(), None, NOW, false);
        assert!(matches!(d, Decision::Switch { .. }));
    }

    // ---- 事件性升级（扫池收敛 / 手动接管回归沿）----

    /// 收敛事件把迟滞 Hold 升级为「切到全局最优」：增益阈值与驻留期都不适用
    #[test]
    fn convergence_event_upgrades_hysteresis_hold() {
        // B 只快 30ms（< 50ms 阈值），常规决策是 Hold；收敛事件必须升级为切换
        let regular = decide("A", Some(800), false, Some(("B", 770)), &cfg(), Some(NOW), NOW, false);
        assert_eq!(regular, Decision::Hold);
        let upgraded = upgrade_hold_for_event(&regular, true, false, Some(("B", 770)), "A");
        assert!(matches!(
            upgraded,
            Decision::Switch { to, emergency: false, fast: true, .. } if to == "B"
        ));
    }

    /// 手选 pin 优先于收敛最优：显式意图不被事件性升级覆盖
    #[test]
    fn convergence_event_respects_user_pin() {
        let regular = decide("A", Some(800), false, Some(("B", 770)), &cfg(), Some(NOW), NOW, false);
        assert_eq!(
            upgrade_hold_for_event(&regular, true, true, Some(("B", 770)), "A"),
            Decision::Hold,
            "pin 期间收敛事件也不得切换"
        );
    }

    /// 最优即当前节点（或无候选）时无事可做；非事件轮次不升级
    #[test]
    fn convergence_event_no_op_when_best_is_current_or_absent() {
        let hold = Decision::Hold;
        assert_eq!(
            upgrade_hold_for_event(&hold, true, false, Some(("A", 100)), "A"),
            Decision::Hold,
            "最优就是当前节点，无需切换"
        );
        assert_eq!(
            upgrade_hold_for_event(&hold, true, false, None, "A"),
            Decision::Hold
        );
        assert_eq!(
            upgrade_hold_for_event(&hold, false, false, Some(("B", 1)), "A"),
            Decision::Hold,
            "非事件轮次保持常规迟滞"
        );
    }

    /// emergency 决策语义不被事件性升级改写（已是 Switch，原样保留）
    #[test]
    fn convergence_event_does_not_touch_emergency() {
        let emergency = decide("A", None, true, Some(("B", 990)), &cfg(), None, NOW, false);
        assert!(matches!(emergency, Decision::Switch { emergency: true, .. }));
        assert!(matches!(
            upgrade_hold_for_event(&emergency, true, false, Some(("B", 990)), "A"),
            Decision::Switch { emergency: true, .. }
        ));
    }

    /// 成员集变更上弦收敛待决；内容不变不得重置（避免每次订阅刷新都多切一次）
    #[tokio::test]
    async fn set_members_arms_convergence_only_on_change() {
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let sel = AutoSelector::new(cfg(), table);
        assert!(!sel.pending_convergence_for_test(), "前置：未上弦");
        sel.set_members(vec!["A".into(), "B".into()]).await;
        assert!(sel.pending_convergence_for_test(), "成员变更必须上弦");
        // 模拟收敛已消费（run_once 内部置 false），同内容刷新不得重新上弦
        sel.disarm_convergence_for_test();
        sel.set_members(vec!["A".into(), "B".into()]).await;
        assert!(
            !sel.pending_convergence_for_test(),
            "内容相同不得重复上弦（否则每次订阅刷新都多切一次）"
        );
        sel.set_members(vec!["A".into()]).await;
        assert!(sel.pending_convergence_for_test(), "成员集真变更需重新上弦");
    }

    /// 扫池覆盖计数：成功/失败样本都算覆盖，陈旧与缺失不算
    #[test]
    fn fresh_sample_count_covers_success_and_failure() {
        let mut t = ProbeTable::new();
        let members: Vec<String> = vec!["ok".into(), "dead".into(), "stale".into(), "missing".into()];
        t.reset_to(&members, NOW);
        t.get_mut("ok").unwrap().record_success(100, NOW);
        t.get_mut("dead").unwrap().record_failure(FailureClass::Timeout, NOW);
        t.get_mut("stale").unwrap().record_success(100, NOW - 300_000);
        assert_eq!(t.fresh_sample_count(&members, NOW, 120_000), 2);
        // 部分成员列表：只统计传入的成员
        assert_eq!(t.fresh_sample_count(&["stale".to_string()], NOW, 120_000), 0);
    }

    // ---- 故障转移（2026-09-28 回归）----
    //
    // 背景：auto 从 urltest 改为 selector 后，「节点失效自动切换」的责任
    // 落到本模块。首次实现存在致命缺陷——record_failure 不清 rtt_ms，导致
    // 死节点仍以旧延迟参与评选并被持续选中，故障转移**完全不触发**。
    // 下列测试即该缺陷的回归防线。

    #[test]
    fn failure_invalidates_stored_rtt_immediately() {
        // 死节点绝不能继续携带旧延迟参与评选
        let mut n = NodeProbe::new("A", NOW);
        n.record_success(500, NOW);
        assert_eq!(n.rtt_ms, Some(500));
        n.record_failure(FailureClass::Unreachable, NOW + 1000);
        assert_eq!(n.rtt_ms, None, "失败后必须作废 rtt_ms");
        assert_eq!(n.last_ok_at, None, "失败后必须作废 last_ok_at");
        assert!(
            n.effective_rtt(NOW + 1000, 120_000).is_none(),
            "失效节点的 effective_rtt 必须为 None，否则会被当成健康候选"
        );
    }

    #[test]
    fn dead_node_is_never_selected_as_best() {
        let mut t = ProbeTable::new();
        let members: Vec<String> = vec!["A".into(), "B".into(), "C".into()];
        t.reset_to(&members, NOW);
        t.get_mut("A").unwrap().record_success(500, NOW);
        t.get_mut("B").unwrap().record_success(700, NOW);
        t.get_mut("C").unwrap().record_success(900, NOW);
        // A 彻底断线
        t.get_mut("A").unwrap().record_failure(FailureClass::Unreachable, NOW + 1000);

        let best = t.best_of(&members, NOW + 1000, 120_000);
        assert_eq!(
            best.map(|(tag, _)| tag),
            Some("B".to_string()),
            "死节点 A 不得被选为最优"
        );
    }

    #[test]
    fn emergency_switch_ignores_hold_window() {
        // 当前节点已失效 → 即使刚切过（驻留期内）也必须立刻切
        let d = decide(
            "A",
            None,
            true, // current_failed
            Some(("C", 2000)), // 候选反而更慢，但总比没有强
            &cfg(),
            Some(NOW - 10_000), // 刚切过 10 秒
            NOW,
            false,
        );
        match d {
            Decision::Switch { to, emergency, .. } => {
                assert_eq!(to, "C");
                assert!(emergency, "失效切换必须标记为 emergency");
            }
            Decision::Hold => panic!("当前节点已失效却判 Hold，故障转移失效"),
        }
    }

    #[test]
    fn emergency_switch_ignores_gain_threshold() {
        // 候选只快 10ms（远低于 50ms 阈值）→ 常规优选会 Hold，
        // 但当前节点已死，必须切
        let d = decide("A", None, true, Some(("B", 990)), &cfg(), None, NOW, false);
        assert!(
            matches!(d, Decision::Switch { emergency: true, .. }),
            "失效时不得被增益阈值阻挡"
        );
    }

    #[test]
    fn non_failed_unknown_node_still_respects_hysteresis() {
        // 反向保护：current_rtt=None 但 current_failed=false
        // （用户手选了从未探测过的节点）→ 走常规优选，不得当成失效
        let d = decide("A", None, false, Some(("B", 100)), &cfg(), Some(NOW - 1_000), NOW, false);
        assert_eq!(d, Decision::Hold, "驻留期内不得因未探节点而切换");
    }

    #[test]
    fn last_probe_failed_distinguishes_never_probed_from_failed() {
        let mut n = NodeProbe::new("A", NOW);
        // 从未探测
        assert!(!n.last_probe_failed(), "从未探测 ≠ 失效");
        // 探测失败
        n.record_failure(FailureClass::Timeout, NOW + 1000);
        assert!(n.last_probe_failed(), "探过且失败 = 失效");
        // 之后又成功了
        n.record_success(300, NOW + 2000);
        assert!(!n.last_probe_failed(), "恢复成功后不再是失效状态");
    }

    #[test]
    fn active_node_failure_does_not_back_off() {
        // 当前节点失败后必须在 active_ms 内重探。
        // 若退避，故障转移延迟会随失败次数指数增长（第 3 次失败等 2 分钟），
        // 用户已经断了很久——这是「节点失效能否自动切换」的核心约束。
        let mut t = ProbeTable::new();
        t.reset_to(&["A".to_string()], NOW);
        t.pin_active("A", NOW);
        let mut cur = NOW;
        for i in 0..5 {
            t.get_mut("A").unwrap().record_failure(FailureClass::Timeout, cur);
            let gap = t.get("A").unwrap().next_due_at - cur;
            assert!(
                gap <= 60_000,
                "第 {} 次失败后退避 {}ms 超过 active 间隔，故障转移会被拖慢",
                i + 1,
                gap
            );
            cur += gap;
        }
    }

    #[test]
    fn standby_node_failure_still_backs_off() {
        // 反向保护：非当前节点仍应退避，否则 370 个坏节点会持续消耗探测配额
        let mut t = ProbeTable::new();
        t.reset_to(&["B".to_string()], NOW);
        let mut gaps = Vec::new();
        let mut cur = NOW;
        for _ in 0..3 {
            t.get_mut("B").unwrap().record_failure(FailureClass::Timeout, cur);
            let gap = t.get("B").unwrap().next_due_at - cur;
            gaps.push(gap);
            cur += gap;
        }
        assert!(
            gaps.windows(2).all(|w| w[1] >= w[0]),
            "备用节点退避必须单调不减: {:?}",
            gaps
        );
        assert!(gaps[2] > gaps[0], "备用节点必须真实退避: {:?}", gaps);
    }

    #[test]
    fn pin_active_makes_node_due_immediately() {
        // 当前节点必须优先被探测（它失效的信号最重要）
        let mut t = ProbeTable::new();
        t.reset_to(&["A".to_string()], NOW);
        // 人为推后
        t.get_mut("A").unwrap().next_due_at = NOW + 300_000;
        t.pin_active("A", NOW);
        assert_eq!(t.get("A").unwrap().next_due_at, NOW, "pin 后应立即到期");
        assert!(t.get("A").unwrap().is_due(NOW));
    }

    #[tokio::test]
    async fn recommend_reads_single_source_of_truth() {
        let mut t = ProbeTable::new();
        let members: Vec<String> = vec!["a".into(), "b".into()];
        let now = now_ms();
        t.reset_to(&members, now);
        t.get_mut("a").unwrap().record_success(900, now);
        t.get_mut("b").unwrap().record_success(300, now);
        let table = Arc::new(RwLock::new(t));
        let sel = AutoSelector::new(cfg(), table);
        sel.set_members(members).await;
        let rec = sel.recommend().await;
        assert_eq!(rec.map(|(tag, _)| tag), Some("b".to_string()));
    }

    // ---- 按组手选 pin（2026-10-19 修复）----
    //
    // 背景：旧实现只记录 auto 组的手选。用户在 PROXY 组手选节点后，守卫
    // 两次探测失败即把顶层 proxy 切回 auto——手选被静默覆盖（今日日志
    // 09:21~09:30 八连发「顶层 proxy -> auto」实录）。pin 现按组记录。

    #[tokio::test]
    async fn pin_is_scoped_to_group_and_node() {
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let sel = AutoSelector::new(cfg(), table);
        let now = now_ms();
        // 用户在 PROXY 组手选 X（守卫 4c 的主要保护对象）
        sel.notify_user_selection("proxy", "X").await;
        assert!(sel.is_pinned("proxy", "X", now).await, "同组同节点必须 pin");
        assert!(!sel.is_pinned("SG-auto", "X", now).await, "pin 不得跨组");
        assert!(!sel.is_pinned("proxy", "Y", now).await, "pin 不得跨节点");
        // 驻留窗口（默认 10min）后失效
        assert!(
            !sel.is_pinned("proxy", "X", now + cfg().hold_ms + 1).await,
            "过期 pin 必须失效"
        );
    }

    #[tokio::test]
    async fn pin_on_region_group_recorded_independently() {
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let sel = AutoSelector::new(cfg(), table);
        let now = now_ms();
        // 用户在地区组内手选（守卫 4b 的保护对象）与在 auto 组手选互不干扰
        sel.notify_user_selection("SG-auto", "S1").await;
        sel.notify_user_selection("auto", "A1").await;
        assert!(sel.is_pinned("SG-auto", "S1", now).await);
        assert!(sel.is_pinned("auto", "A1", now).await);
        assert!(!sel.is_pinned("SG-auto", "A1", now).await);
        assert!(!sel.is_pinned("auto", "S1", now).await);
    }

    #[tokio::test]
    async fn manual_selection_on_auto_still_arms_last_switch() {
        // auto 组手选保留旧语义：写 last_switch_at（驻留计时统一）
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let sel = AutoSelector::new(cfg(), table);
        sel.notify_user_selection("auto", "A1").await;
        assert_eq!(sel.last_seen_current().await.as_deref(), Some("A1"));
        // 非被控组手选不得污染 auto 的当前选择观测
        let table2 = Arc::new(RwLock::new(ProbeTable::new()));
        let sel2 = AutoSelector::new(cfg(), table2);
        sel2.notify_user_selection("proxy", "X").await;
        assert_eq!(sel2.last_seen_current().await, None);
    }

    #[tokio::test]
    async fn clear_pin_invalidates_after_external_switch() {
        // 守卫 4b/4c 切换成功后调 clear_pin：pin 记录的选择已不存在
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let sel = AutoSelector::new(cfg(), table);
        let now = now_ms();
        sel.notify_user_selection("SG-auto", "S1").await;
        sel.notify_user_selection("proxy", "X").await;
        assert!(sel.is_pinned("SG-auto", "S1", now).await);
        sel.clear_pin("SG-auto").await;
        assert!(!sel.is_pinned("SG-auto", "S1", now).await);
        // 清一组不影响另一组
        assert!(sel.is_pinned("proxy", "X", now).await);
    }

    /// 挂起期间必须直接 Hold 且完全不碰内核
    ///
    /// 吞吐/解锁的 selector 轮换降级会临时改用户真实出口。这期间自动优选若照
    /// 常决策会把正在测的节点切走（测的是别的节点的带宽）；守卫还会对临时选中
    /// 的坏节点触发伪故障转移。批量测速与批量解锁的挂起开关都依赖这个行为。
    #[tokio::test]
    async fn suspended_selector_holds_and_touches_nothing() {
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let sel = AutoSelector::new(cfg(), table);
        let held = sel.acquire_suspend(Suspend::Full);
        assert!(sel.is_suspended(), "申请后必须可回读");
        assert!(
            matches!(sel.run_once().await, Decision::Hold),
            "挂起期间不得做任何切换决策"
        );
        drop(held);
        assert!(!sel.is_suspended(), "句柄 drop 即解除");
    }

    /// 解释层：Hold 的原因必须被记录下来（无内核/无网络也能读）
    #[tokio::test]
    async fn explain_records_hold_reason_without_network() {
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let sel = AutoSelector::new(cfg(), table);
        assert!(matches!(sel.run_once().await, Decision::Hold));
        let ex = sel.last_explain().await.expect("每轮决策都必须留下解释");
        assert_eq!(ex.outcome, SelectionOutcome::HoldNoMembers);
        assert_eq!(ex.group, "auto");
        assert!(ex.current.is_none(), "尚未读到内核选择时 current 为空");

        let held = sel.acquire_suspend(Suspend::Full);
        assert!(matches!(sel.run_once().await, Decision::Hold));
        assert_eq!(
            sel.last_explain().await.unwrap().outcome,
            SelectionOutcome::HoldSuspended
        );
        drop(held);
    }

    #[test]
    fn suspend_flag_defaults_off() {
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let sel = AutoSelector::new(cfg(), table);
        assert!(!sel.is_suspended(), "默认不得挂起，否则自动优选静默失效");
    }
    /// 生效级别 = 在飞请求的最高级，且**解除高级别后回落到次高级别**
    ///
    /// 这钉的是拆两级时最容易写的错：把挂起做成单个值，解锁批后来设一个
    /// Switching 就把吞吐正在持有的 Full 降级、守卫被错误恢复；反过来先设
    /// Switching 后设 Full，Full 释放时若直接清零，也会把 Switching 抹掉。
    #[tokio::test]
    async fn suspend_level_is_max_of_requests_and_falls_back_not_clears() {
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let sel = AutoSelector::new(cfg(), table);
        assert_eq!(sel.suspend_level(), Suspend::Off);

        let low = sel.acquire_suspend(Suspend::Switching);
        assert_eq!(sel.suspend_level(), Suspend::Switching);
        assert!(sel.is_suspended(), "Switching 应挡自动优选");
        assert!(!sel.is_guard_suspended(), "Switching 不该挡健康守卫");

        let high = sel.acquire_suspend(Suspend::Full);
        assert_eq!(sel.suspend_level(), Suspend::Full, "两级并存时取最高");
        assert!(sel.is_guard_suspended());

        // 释放高级别 → 回落到次高，而不是清零
        drop(high);
        assert_eq!(
            sel.suspend_level(),
            Suspend::Switching,
            "Full 释放后 Switching 请求必须仍然生效"
        );
        // 释放次高级别 → 才真正解除
        drop(low);
        assert_eq!(sel.suspend_level(), Suspend::Off);
    }

    /// 两条不同来源的挂起同时在飞：互不覆盖，各自释放各自的
    ///
    /// 吞吐降级（Full）与解锁主路径（Switching）可能同时在飞。拆两级时最容易
    /// 写成的错是「单个布尔值」：解锁后设的 Switching 会把吞吐的 Full 降级
    /// （守卫被错误恢复），或先设的后设互相抹掉。现在两条都是句柄，语义同构。
    #[tokio::test]
    async fn two_sources_of_suspend_do_not_downgrade_each_other() {
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let sel = AutoSelector::new(cfg(), table);

        let unlock_low = sel.acquire_suspend(Suspend::Switching);
        let heavy_high = sel.acquire_suspend(Suspend::Full); // 吞吐降级
        assert_eq!(sel.suspend_level(), Suspend::Full);

        // 解锁先释放自己那份，不得把吞吐的 Full 一起带走
        drop(unlock_low);
        assert_eq!(
            sel.suspend_level(),
            Suspend::Full,
            "释放低级别请求不得降级吞吐正在持有的 Full"
        );
        assert!(sel.is_guard_suspended());

        // Full 释放后若还有其它请求，回落到它而不是清零
        let another = sel.acquire_suspend(Suspend::Switching);
        drop(heavy_high);
        assert_eq!(sel.suspend_level(), Suspend::Switching);
        assert!(!sel.is_guard_suspended(), "只剩 Switching 时守卫必须恢复");
        drop(another);
        assert_eq!(sel.suspend_level(), Suspend::Off);
    }

    /// Switching 只挡选点切换，不挡守卫
    ///
    /// 守卫走主实例实测用户真实路径，对独立测试内核的流量噪声本就免疫；
    /// 把它一起停掉等于在批量解锁的 2-3 分钟里让用户失去故障转移。
    #[tokio::test]
    async fn switching_suspends_selection_but_not_guard() {
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let sel = AutoSelector::new(cfg(), table);
        let guard = sel.acquire_suspend(Suspend::Switching);

        assert!(
            matches!(sel.run_once().await, Decision::Hold),
            "Switching 期间优选必须停在原地"
        );
        assert!(
            !sel.is_guard_suspended(),
            "Switching 期间守卫不得停摆（用户出口没有被改动）"
        );
        drop(guard);

        let _rotate = sel.acquire_suspend(Suspend::Full);
        assert!(sel.is_guard_suspended(), "Full（轮换）期间守卫必须停摆");
    }

    /// 挂起**完全**解除后：下一轮不选点、并把驻留期重新上弦
    ///
    /// 钉的是 R1 护栏被砍之后剩下的那个洞：批内挡切换有效，但批一结束，
    /// best_of 立刻会拿批内被抬高的样本排名。解除时上弦驻留期（5min > 新鲜
    /// 窗口 2min），等全池用干净数据重探一轮再允许常规优选；故障转移仍然
    /// 立即放行（decide 里 emergency 先返回）。
    #[tokio::test]
    async fn full_release_arms_dwell_and_skips_exactly_one_round() {
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let sel = AutoSelector::new(cfg(), table);
        assert!(
            sel.last_switch_for_test().await.is_none(),
            "前置：从未切换、驻留期未上弦"
        );

        let a = sel.acquire_suspend(Suspend::Switching);
        let b = sel.acquire_suspend(Suspend::Full);
        drop(b);
        // 还剩一个持有者 → 没解除，run_once 只会因为挂起而 Hold，不得上弦
        assert!(sel.is_suspended(), "尚有持有者时不得提前解除");
        assert!(matches!(sel.run_once().await, Decision::Hold));
        assert!(
            sel.last_switch_for_test().await.is_none(),
            "未完全解除不得视为「批结束」"
        );

        drop(a);
        assert!(!sel.is_suspended());
        assert!(matches!(sel.run_once().await, Decision::Hold));
        assert!(
            sel.last_switch_for_test().await.is_some(),
            "解除后的第一轮必须上弦驻留期，让排名改用干净样本"
        );

        // 只补一次：第二轮不得再刷新驻留期起点（否则优选永远出不去）
        let armed = sel.last_switch_for_test().await;
        let _ = sel.run_once().await;
        assert_eq!(
            sel.last_switch_for_test().await, armed,
            "解除事件只能被消费一次"
        );
    }

    #[tokio::test]
    async fn set_members_cleans_ghost_pins_for_offline_nodes() {
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let sel = AutoSelector::new(cfg(), table);
        let now = now_ms();

        // 1. 节点存活
        sel.notify_user_selection("proxy", "NodeAlive").await;
        // 2. 节点已下线
        sel.notify_user_selection("group1", "NodeDead").await;
        // 3. 保留策略组 auto
        sel.notify_user_selection("group2", "auto").await;
        // 4. 地区组 HK-auto
        sel.notify_user_selection("group3", "HK-auto").await;

        assert!(sel.is_pinned("proxy", "NodeAlive", now).await);
        assert!(sel.is_pinned("group1", "NodeDead", now).await);
        assert!(sel.is_pinned("group2", "auto", now).await);
        assert!(sel.is_pinned("group3", "HK-auto", now).await);

        // 新订阅节点列表中只有 NodeAlive 和 NewNode，NodeDead 已被删除
        sel.set_members(vec!["NodeAlive".to_string(), "NewNode".to_string()]).await;

        // 验证：NodeDead 的幽灵 Pin 已被清理
        assert!(!sel.is_pinned("group1", "NodeDead", now).await, "下线节点的幽灵 Pin 必须被清除");
        // 验证：存活节点与系统保留策略组的 Pin 保持有效
        assert!(sel.is_pinned("proxy", "NodeAlive", now).await, "存活节点的 Pin 应保留");
        assert!(sel.is_pinned("group2", "auto", now).await, "auto 策略组的 Pin 应保留");
        assert!(sel.is_pinned("group3", "HK-auto", now).await, "地区组 HK-auto 的 Pin 应保留");
    }

    async fn spawn_mock_clash_server(
        current_node: Arc<std::sync::Mutex<String>>,
        deleted_conns: Arc<std::sync::Mutex<Vec<String>>>,
        delays: Arc<std::sync::Mutex<HashMap<String, u16>>>,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let current_node = current_node.clone();
                let deleted_conns = deleted_conns.clone();
                let delays = delays.clone();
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
                        let cur = current_node.lock().unwrap().clone();
                        let body = serde_json::json!({
                            "proxies": {
                                "proxy": { "type": "Selector", "now": "auto", "all": ["auto"] },
                                "auto": { "type": "Selector", "now": cur, "all": ["NodeA", "NodeB", "NodeC"] }
                            }
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else if method == "GET" && path.starts_with("/proxies/") && path.contains("/delay") {
                        let raw = path
                            .trim_start_matches("/proxies/")
                            .split('/')
                            .next()
                            .unwrap_or("");
                        let tag = urlencoding::decode(raw)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| raw.to_string());
                        let delay = delays.lock().unwrap().get(&tag).copied().unwrap_or(200);
                        if delay >= 1000 {
                            tokio::time::sleep(std::time::Duration::from_millis(delay as u64))
                                .await;
                        }
                        // 0 表示该节点在主实例上不可用（预检应把它判失败）
                        if delay == 0 {
                            let body = serde_json::json!({ "message": "timeout" }).to_string();
                            format!(
                                "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            )
                        } else {
                            let body = serde_json::json!({ "delay": delay }).to_string();
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            )
                        }
                    } else if method == "PUT" && path == "/proxies/auto" {
                        if let Some((_, body)) = req.split_once("\r\n\r\n") {
                            if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
                                if let Some(name) = v.get("name").and_then(|n| n.as_str()) {
                                    *current_node.lock().unwrap() = name.to_string();
                                }
                            }
                        }
                        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else if method == "GET" && path == "/connections" {
                        let body = serde_json::json!({
                            "connections": [
                                { "id": "conn-on-a", "chains": ["proxy", "auto", "NodeA"], "rule": "Match" },
                                { "id": "shared-b", "chains": ["other", "NodeB"], "rule":"Match" },
                                { "id": "conn-on-b", "chains": ["proxy", "auto", "NodeB"], "rule": "Match" },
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
                        deleted_conns.lock().unwrap().push(id);
                        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (addr, handle)
    }

    #[tokio::test]
    async fn emergency_refills_failed_slots_only_inside_the_group_and_budget() {
        let current = Arc::new(std::sync::Mutex::new("A".to_string()));
        let delays = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let (addr, server) =
            spawn_mock_clash_server(current, Default::default(), delays.clone()).await;
        let client = Arc::new(ClashApiClient::new(Some(format!("http://{addr}"))));
        let members: Vec<_> = "ABCDEFGHX".chars().map(|c| c.to_string()).collect();
        // X 只属于其他分组，H 排在本组补选上限之外。
        let ranked: Vec<_> = members[1..8]
            .iter()
            .enumerate()
            .map(|(i, tag)| (tag.clone(), 10, 10 + i as u16))
            .collect();
        for (emergency, fourth_works, expected_count) in
            [(false, true, 3), (true, true, 4), (true, false, 6)]
        {
            let mut table = ProbeTable::new();
            table.reset_to(&members, now_ms());
            let sel = AutoSelector::new(cfg(), Arc::new(RwLock::new(table)))
                .with_client(client.clone());
            {
                let mut map = delays.lock().unwrap();
                for name in &members[1..7] {
                    map.insert(name.clone(), 0);
                }
                if fourth_works {
                    map.insert("E".into(), 62);
                }
            }
            let result = sel
                .preflight_candidates(&client, &ranked, "A", false, emergency, &cfg(), "custom-ai")
                .await;
            if emergency && fourth_works {
                assert!(matches!(result, PreflightOutcome::Pass { tag, rtt: 62 } if tag == "E"));
            } else {
                assert!(matches!(result, PreflightOutcome::AllUnreachable { tried } if tried == expected_count));
            }
            let t = sel.table.read().await;
            for tag in ["X", "H"] {
                assert!(t.get(tag).unwrap().hot_rtt_at.is_none());
            }
        }
        server.abort();
    }

    #[tokio::test]
    async fn emergency_does_not_wait_for_the_tail_and_stale_commit_loses_to_manual() {
        let current = Arc::new(std::sync::Mutex::new("NodeA".to_string()));
        let delays = Arc::new(std::sync::Mutex::new(HashMap::from([
            ("NodeB".to_string(), 1800),
            ("NodeC".to_string(), 50),
        ])));
        let (addr, server) =
            spawn_mock_clash_server(current.clone(), Default::default(), delays).await;
        let client = Arc::new(ClashApiClient::new(Some(format!("http://{addr}"))));
        let mut table = ProbeTable::new();
        table.reset_to(&["NodeA".into(), "NodeB".into(), "NodeC".into()], now_ms());
        let sel =
            AutoSelector::new(cfg(), Arc::new(RwLock::new(table))).with_client(client.clone());
        let ticket = client.ticket();
        let ranked = vec![("NodeB".into(), 20, 20), ("NodeC".into(), 50, 50)];
        let reply = tokio::time::timeout(
            std::time::Duration::from_millis(800),
            sel.preflight_candidates(&client, &ranked, "NodeA", false, true, &cfg(), "auto"),
        )
        .await
        .expect("慢尾不应阻塞紧急切换");
        assert!(matches!(reply,PreflightOutcome::Pass{tag,..} if tag=="NodeC"));
        assert!(!sel
            .table
            .read()
            .await
            .get("NodeB")
            .unwrap()
            .last_probe_failed());
        let rotation = client.rotation_client();
        client.manual_select("auto", "NodeB", false).await.unwrap();
        assert!(rotation.select_node("auto", "NodeA").await.is_err());
        client.manual_select("auto", "NodeA", false).await.unwrap();
        assert!(client
            .commit(
                ticket,
                "auto",
                Some("NodeA"),
                None,
                "NodeC",
                Cleanup::Failed
            )
            .await
            .is_err());
        assert_eq!(&*current.lock().unwrap(), "NodeA");
        server.abort();
    }

    #[tokio::test]
    async fn regular_switch_preserves_connections_while_emergency_cleans_dead_outbound() {
        let now = now_ms();
        let current_node = Arc::new(std::sync::Mutex::new("NodeA".to_string()));
        let deleted_conns = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let delays = Arc::new(std::sync::Mutex::new(HashMap::from([
            ("NodeA".to_string(), 300u16),
            ("NodeB".to_string(), 100u16),
        ])));
        let (addr, server) =
            spawn_mock_clash_server(current_node.clone(), deleted_conns.clone(), delays).await;

        let mut t = ProbeTable::new();
        let members = vec!["NodeA".to_string(), "NodeB".to_string()];
        t.reset_to(&members, now);
        t.get_mut("NodeA").unwrap().record_success(300, now);
        t.get_mut("NodeB").unwrap().record_success(100, now);
        let table = Arc::new(RwLock::new(t));

        let client = Arc::new(ClashApiClient::new(Some(format!("http://{}", addr))));
        client.invalidate_proxies_snapshot();
        let sel = AutoSelector::new(cfg(), table.clone()).with_client(client.clone());
        sel.set_members(members).await;

        // 1. 常规优选切换（NodeA 健康，只是 NodeB 更快）：不应关闭任何存量连接
        let d1 = sel.run_once().await;
        assert!(
            matches!(d1, Decision::Switch { ref from, ref to, emergency: false, .. } if from == "NodeA" && to == "NodeB"),
            "预期常规优选切换 NodeA -> NodeB，实际 {:?}",
            d1
        );
        assert!(
            deleted_conns.lock().unwrap().is_empty(),
            "常规优选切换不得中断存量健康连接: {:?}",
            *deleted_conns.lock().unwrap()
        );

        // 2. 故障转移切换（NodeB 确认失效，回切 NodeA）：应仅清理挂在 NodeB 上的连接
        {
            let mut tbl = table.write().await;
            tbl.get_mut("NodeB")
                .unwrap()
                .record_failure(FailureClass::Unreachable, now + 1000);
            tbl.get_mut("NodeA")
                .unwrap()
                .record_success(150, now + 1000);
        }
        let d2 = sel.run_once().await;
        assert!(
            matches!(d2, Decision::Switch { ref from, ref to, emergency: true, .. } if from == "NodeB" && to == "NodeA"),
            "预期故障转移 NodeB -> NodeA，实际 {:?}",
            d2
        );
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while deleted_conns.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            *deleted_conns.lock().unwrap(),
            vec!["conn-on-b".to_string()],
            "故障转移必须只清理失效节点 NodeB 的存量连接"
        );

        server.abort();
        client.invalidate_proxies_snapshot();
    }

    #[tokio::test]
    async fn throughput_weighted_selection_switches_to_fast_node_and_reports_real_rtt() {
        let now = now_ms();
        let current_node = Arc::new(std::sync::Mutex::new("NodeA".to_string()));
        let deleted_conns = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let delays = Arc::new(std::sync::Mutex::new(HashMap::from([
            ("NodeA".to_string(), 180u16),
            ("NodeB".to_string(), 200u16),
        ])));
        let (addr, server) =
            spawn_mock_clash_server(current_node.clone(), deleted_conns, delays).await;

        let mut t = ProbeTable::new();
        let members = vec!["NodeA".to_string(), "NodeB".to_string()];
        t.reset_to(&members, now);
        // NodeA: 180ms 未测速 (score=180)
        t.get_mut("NodeA").unwrap().record_success(180, now);
        // NodeB: 200ms 但 500 Mbps 高速 (score = 200 * 0.60 = 120，优势 60ms >= min_gain_ms 50)
        t.get_mut("NodeB").unwrap().record_success(200, now);
        t.update_speed("NodeB", 62_500_000, now);
        let table = Arc::new(RwLock::new(t));

        let client = Arc::new(ClashApiClient::new(Some(format!("http://{}", addr))));
        client.invalidate_proxies_snapshot();
        let sel = AutoSelector::new(cfg(), table).with_client(client.clone());
        sel.set_members(members).await;
        // 关闭刚 set_members 触发的收敛事件，纯验证常规加权优选 + 迟滞增益
        sel.disarm_convergence_for_test();

        let d = sel.run_once().await;
        assert_eq!(
            d,
            Decision::Switch {
                from: "NodeA".into(),
                to: "NodeB".into(),
                rtt_ms: 200, // 对外呈现真实 RTT，而非加权等效分 120
                emergency: false,
                fast: false,
            }
        );

        server.abort();
    }

    async fn spawn_multi_group_mock_clash_server(
        root_now: Arc<std::sync::Mutex<String>>,
        group_state: Arc<std::sync::Mutex<HashMap<String, (String, Vec<String>)>>>,
        put_calls: Arc<std::sync::Mutex<Vec<(String, String)>>>,
        delays: Arc<std::sync::Mutex<HashMap<String, u16>>>,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let root_now = root_now.clone();
                let group_state = group_state.clone();
                let put_calls = put_calls.clone();
                let delays = delays.clone();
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
                        let r_now = root_now.lock().unwrap().clone();
                        let state = group_state.lock().unwrap();
                        let mut proxies = serde_json::Map::new();
                        let all_groups: Vec<String> = state.keys().cloned().collect();
                        proxies.insert(
                            "proxy".to_string(),
                            serde_json::json!({ "type": "Selector", "now": r_now, "all": all_groups }),
                        );
                        for (g, (cur, members)) in state.iter() {
                            proxies.insert(
                                g.clone(),
                                serde_json::json!({ "type": "Selector", "now": cur, "all": members }),
                            );
                        }
                        let body = serde_json::json!({ "proxies": proxies }).to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else if method == "GET" && path.starts_with("/proxies/") && path.contains("/delay") {
                        let raw = path
                            .trim_start_matches("/proxies/")
                            .split('/')
                            .next()
                            .unwrap_or("");
                        let tag = urlencoding::decode(raw)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| raw.to_string());
                        let delay = delays.lock().unwrap().get(&tag).copied().unwrap_or(120);
                        // 0 表示该节点在主实例上不可用（预检应把它判失败）
                        if delay == 0 {
                            let body = serde_json::json!({ "message": "timeout" }).to_string();
                            format!(
                                "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            )
                        } else {
                            let body = serde_json::json!({ "delay": delay }).to_string();
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            )
                        }
                    } else if method == "PUT" && path.starts_with("/proxies/") {
                        let encoded_group = path.trim_start_matches("/proxies/");
                        let decoded_group = urlencoding::decode(encoded_group)
                            .map(|c| c.into_owned())
                            .unwrap_or_else(|_| encoded_group.to_string());
                        if let Some((_, body)) = req.split_once("\r\n\r\n") {
                            if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
                                if let Some(name) = v.get("name").and_then(|n| n.as_str()) {
                                    put_calls.lock().unwrap().push((decoded_group.clone(), name.to_string()));
                                    if let Some((cur, _)) = group_state.lock().unwrap().get_mut(&decoded_group) {
                                        *cur = name.to_string();
                                    }
                                }
                            }
                        }
                        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (addr, handle)
    }

    #[tokio::test]
    async fn managed_custom_urltest_and_region_groups_auto_switch_while_manual_holds() {
        let now = now_ms();
        let root_now = Arc::new(std::sync::Mutex::new("custom-Gemini可用".to_string()));
        let mut init_groups = HashMap::new();
        init_groups.insert(
            "auto".to_string(),
            ("NodeA".to_string(), vec!["NodeA".to_string(), "NodeB".to_string(), "NodeC".to_string()]),
        );
        init_groups.insert(
            "custom-Gemini可用".to_string(),
            ("NodeA".to_string(), vec!["NodeA".to_string(), "NodeB".to_string()]),
        );
        init_groups.insert(
            "JP-auto".to_string(),
            ("NodeC".to_string(), vec!["NodeB".to_string(), "NodeC".to_string()]),
        );
        init_groups.insert(
            "custom-手选组".to_string(),
            ("NodeA".to_string(), vec!["NodeA".to_string(), "NodeB".to_string()]),
        );
        let group_state = Arc::new(std::sync::Mutex::new(init_groups));
        let put_calls = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
        let delays = Arc::new(std::sync::Mutex::new(HashMap::from([
            ("NodeA".to_string(), 400u16),
            ("NodeB".to_string(), 120u16),
            ("NodeC".to_string(), 350u16),
        ])));
        let (addr, server) = spawn_multi_group_mock_clash_server(
            root_now.clone(),
            group_state.clone(),
            put_calls.clone(),
            delays,
        )
        .await;

        let mut t = ProbeTable::new();
        let members = vec!["NodeA".to_string(), "NodeB".to_string(), "NodeC".to_string()];
        t.reset_to(&members, now);
        t.get_mut("NodeA").unwrap().record_success(400, now);
        t.get_mut("NodeB").unwrap().record_success(120, now);
        t.get_mut("NodeC").unwrap().record_success(350, now);
        let table = Arc::new(RwLock::new(t));

        let mut sel_cfg = cfg();
        sel_cfg.auto_custom_groups.insert("custom-Gemini可用".to_string());
        let client = Arc::new(ClashApiClient::new(Some(format!("http://{}", addr))));
        client.invalidate_proxies_snapshot();
        let sel = AutoSelector::new(sel_cfg, table).with_client(client.clone());
        sel.set_members(members).await;
        sel.disarm_convergence_for_test();

        // 1. 顶层指向 custom-Gemini可用（urltest 型）：应自动切换到组内最优 NodeB，且 PUT 到 custom-Gemini可用
        let d1 = sel.run_once().await;
        assert_eq!(
            d1,
            Decision::Switch {
                from: "NodeA".into(),
                to: "NodeB".into(),
                rtt_ms: 120,
                emergency: false,
                fast: false,
            }
        );
        assert_eq!(
            put_calls.lock().unwrap().last().cloned(),
            Some(("custom-Gemini可用".to_string(), "NodeB".to_string()))
        );

        // 2. 顶层切到 JP-auto（地区优选组）：应触发托管组切换沿并切换到组内最优 NodeB（事件性升级 fast=true）
        *root_now.lock().unwrap() = "JP-auto".to_string();
        let d2 = sel.run_once().await;
        assert_eq!(
            d2,
            Decision::Switch {
                from: "NodeC".into(),
                to: "NodeB".into(),
                rtt_ms: 120,
                emergency: false,
                fast: true,
            }
        );
        assert_eq!(
            put_calls.lock().unwrap().last().cloned(),
            Some(("JP-auto".to_string(), "NodeB".to_string()))
        );

        // 3. 顶层切到未托管的 custom-手选组（selector 型）：必须暂停优选并标记 taken_over
        *root_now.lock().unwrap() = "custom-手选组".to_string();
        let d3 = sel.run_once().await;
        assert_eq!(d3, Decision::Hold);
        assert!(sel.taken_over_for_test(), "指向 selector 型自定义组应判定为手动接管");

        // 4. 切回 custom-Gemini可用，但用户在组内手选了 NodeA（pin 保护期内）：必须保持 Hold
        {
            let mut st = group_state.lock().unwrap();
            st.get_mut("custom-Gemini可用").unwrap().0 = "NodeA".to_string();
        }
        *root_now.lock().unwrap() = "custom-Gemini可用".to_string();
        sel.notify_user_selection("custom-Gemini可用", "NodeA").await;
        let d4 = sel.run_once().await;
        assert_eq!(d4, Decision::Hold, "驻留期内组内手选 pin 必须保护不被优选覆盖");

        server.abort();
        client.invalidate_proxies_snapshot();
    }

    #[tokio::test]
    async fn emergency_failover_demotes_failed_node_and_prevents_immediate_bounce_back() {
        let now = now_ms();
        let root_now = Arc::new(std::sync::Mutex::new("auto".to_string()));
        let mut init_groups = HashMap::new();
        init_groups.insert(
            "auto".to_string(),
            (
                "NodeA".to_string(),
                vec!["NodeA".to_string(), "NodeB".to_string(), "NodeC".to_string()],
            ),
        );
        let group_state = Arc::new(std::sync::Mutex::new(init_groups));
        let put_calls = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
        let delays = Arc::new(std::sync::Mutex::new(HashMap::from([
            ("NodeA".to_string(), 400u16),
            ("NodeB".to_string(), 120u16),
            ("NodeC".to_string(), 120u16),
        ])));
        let (addr, server) = spawn_multi_group_mock_clash_server(
            root_now,
            group_state,
            put_calls,
            delays,
        )
        .await;

        let mut t = ProbeTable::new();
        let members = vec![
            "NodeA".to_string(),
            "NodeB".to_string(),
            "NodeC".to_string(),
        ];
        t.reset_to(&members, now - 60_000);
        // NodeA 刚失败，NodeB 更早以前失败（但均在陈旧冷却期），NodeC 也健康可用
        t.get_mut("NodeA")
            .unwrap()
            .record_failure(FailureClass::Timeout, now - 1000);
        t.get_mut("NodeB")
            .unwrap()
            .record_failure(FailureClass::Timeout, now - 30_000);
        t.get_mut("NodeC").unwrap().record_success(120, now);
        let table = Arc::new(RwLock::new(t));

        let client = Arc::new(ClashApiClient::new(Some(format!("http://{}", addr))));
        client.invalidate_proxies_snapshot();
        let sel = AutoSelector::new(cfg(), table.clone()).with_client(client.clone());
        sel.set_members(members.clone()).await;

        let d = sel.run_once().await;
        assert!(
            matches!(d, Decision::Switch { ref from, ref to, emergency: true, .. } if from == "NodeA" && to == "NodeC"),
            "预期 emergency 故障转移 NodeA -> NodeC，实际 {:?}",
            d
        );

        {
            let tbl = table.read().await;
            let node_a = tbl.get("NodeA").unwrap();
            assert_eq!(node_a.tier, crate::probe::table::ProbeTier::Cooling);
            assert!(node_a.rtt_ms.is_none(), "被淘汰节点延迟必须作废");
            assert!(node_a.last_failed_at.is_some(), "必须刷新 last_failed_at");
            assert_eq!(
                tbl.get("NodeC").unwrap().tier,
                crate::probe::table::ProbeTier::Active,
                "新选中节点应同步置为 Active"
            );
            // 若 NodeC 随后在守卫端也失效，兜底轮换应优先尝试更久未失败的 NodeB，而不是刚被淘汰的 NodeA
            assert_eq!(
                tbl.fallback_rotation_candidate(&members, "NodeC").as_deref(),
                Some("NodeB"),
                "兜底轮换不得立即把刚淘汰的 NodeA 弹回"
            );
        }

        server.abort();
        client.invalidate_proxies_snapshot();
    }

    #[tokio::test]
    async fn preflight_skips_candidate_dead_on_real_path_and_switches_to_next() {
        let now = now_ms();
        let current_node = Arc::new(std::sync::Mutex::new("NodeA".to_string()));
        let deleted_conns = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let delays = Arc::new(std::sync::Mutex::new(HashMap::from([
            ("NodeA".to_string(), 300u16),
            ("NodeB".to_string(), 0u16), // 轻平面最快，但主实例真实路径不可用
            ("NodeC".to_string(), 160u16),
        ])));
        let (addr, server) =
            spawn_mock_clash_server(current_node.clone(), deleted_conns, delays).await;

        let mut t = ProbeTable::new();
        let members = vec!["NodeA".to_string(), "NodeB".to_string(), "NodeC".to_string()];
        t.reset_to(&members, now);
        t.get_mut("NodeA").unwrap().record_success(300, now);
        t.get_mut("NodeB").unwrap().record_success(90, now);
        t.get_mut("NodeC").unwrap().record_success(150, now);
        let table = Arc::new(RwLock::new(t));

        let client = Arc::new(ClashApiClient::new(Some(format!("http://{}", addr))));
        client.invalidate_proxies_snapshot();
        let sel = AutoSelector::new(cfg(), table.clone()).with_client(client.clone());
        sel.set_members(members).await;
        sel.disarm_convergence_for_test();

        let d = sel.run_once().await;
        assert!(
            matches!(d, Decision::Switch { ref from, ref to, rtt_ms: 160, emergency: false, .. } if from == "NodeA" && to == "NodeC"),
            "预检应跳过真实路径失败的 NodeB 并改切 NodeC，实际 {:?}",
            d
        );
        {
            let tbl = table.read().await;
            assert!(
                tbl.get("NodeB").unwrap().last_probe_failed(),
                "预检失败的候选必须记入节点表"
            );
            assert_eq!(
                tbl.get("NodeC").unwrap().hot_rtt(now_ms()),
                Some(160),
                "通过预检的候选应写入热路径观测"
            );
        }
        let ex = sel.last_explain().await.expect("切换必须留下解释");
        assert_eq!(ex.outcome, SelectionOutcome::Switched);
        assert_eq!(ex.current.as_deref(), Some("NodeA"));
        assert_eq!(ex.target.as_deref(), Some("NodeC"));
        assert_eq!(
            ex.best.as_ref().map(|b| b.tag.as_str()),
            Some("NodeB"),
            "解释里的 best 是预检前的评分第一"
        );
        assert_eq!(
            ex.best.as_ref().and_then(|b| b.light_ms),
            Some(90),
            "候选必须同时暴露轻平面口径"
        );
        assert!(
            ex.detail.as_deref().unwrap_or_default().contains("改切"),
            "预检改切原因必须可解释: {:?}",
            ex.detail
        );

        server.abort();
        client.invalidate_proxies_snapshot();
    }

    #[tokio::test]
    async fn preflight_rejects_candidate_whose_real_path_is_slower_than_current() {
        let now = now_ms();
        let current_node = Arc::new(std::sync::Mutex::new("NodeA".to_string()));
        let deleted_conns = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let delays = Arc::new(std::sync::Mutex::new(HashMap::from([
            ("NodeA".to_string(), 200u16),
            ("NodeB".to_string(), 280u16), // 轻平面 90ms 虚快，真实路径比当前还慢
        ])));
        let (addr, server) =
            spawn_mock_clash_server(current_node.clone(), deleted_conns, delays).await;

        let mut t = ProbeTable::new();
        let members = vec!["NodeA".to_string(), "NodeB".to_string()];
        t.reset_to(&members, now);
        t.get_mut("NodeA").unwrap().record_success(200, now);
        t.get_mut("NodeB").unwrap().record_success(90, now);
        let table = Arc::new(RwLock::new(t));

        let client = Arc::new(ClashApiClient::new(Some(format!("http://{}", addr))));
        client.invalidate_proxies_snapshot();
        let sel = AutoSelector::new(cfg(), table.clone()).with_client(client.clone());
        sel.set_members(members.clone()).await;
        sel.disarm_convergence_for_test();

        // 常规决策认为 NodeB(90ms) 比当前快 110ms；预检发现真实路径 280ms，应放弃切换
        let d = sel.run_once().await;
        assert_eq!(d, Decision::Hold, "预检证明无收益时必须保持当前");
        {
            let tbl = table.read().await;
            assert_eq!(tbl.get("NodeB").unwrap().hot_rtt(now_ms()), Some(280));
            assert_eq!(
                tbl.best_of(&members, now_ms(), cfg().fresh_ms).map(|(tag, _)| tag),
                Some("NodeA".to_string()),
                "热路径观测写回后当前节点应重新成为最优"
            );
        }
        let ex = sel.last_explain().await.unwrap();
        assert_eq!(
            ex.outcome,
            SelectionOutcome::HoldPreflightFailed,
            "预检拒绝切换必须可解释（而非泛泛的 Hold）"
        );
        assert!(ex.detail.is_some());

        server.abort();
        client.invalidate_proxies_snapshot();
    }

    #[tokio::test]
    async fn preflight_cooldown_suppresses_repeat_and_does_not_block_emergency() {
        let now = now_ms();
        let current_node = Arc::new(std::sync::Mutex::new("NodeA".to_string()));
        let deleted_conns = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let delays = Arc::new(std::sync::Mutex::new(HashMap::from([
            ("NodeA".to_string(), 400u16),
            ("NodeB".to_string(), 360u16), // 400 需 80ms 增益，360 获益不足 -> 触发冷却
        ])));
        let (addr, server) =
            spawn_mock_clash_server(current_node.clone(), deleted_conns, delays.clone()).await;

        let mut t = ProbeTable::new();
        let members = vec!["NodeA".to_string(), "NodeB".to_string()];
        t.reset_to(&members, now);
        t.get_mut("NodeA").unwrap().record_success(400, now);
        t.get_mut("NodeB").unwrap().record_success(100, now);
        let table = Arc::new(RwLock::new(t));

        let client = Arc::new(ClashApiClient::new(Some(format!("http://{}", addr))));
        client.invalidate_proxies_snapshot();
        let sel = AutoSelector::new(cfg(), table.clone()).with_client(client.clone());
        sel.set_members(members.clone()).await;
        sel.disarm_convergence_for_test();

        // 第 1 轮：预检发现 NodeB 真实路径 360ms 相对 400ms 获益不足（需 80ms），触发冷却
        let d1 = sel.run_once().await;
        assert_eq!(d1, Decision::Hold);
        let ex1 = sel.last_explain().await.unwrap();
        assert_eq!(ex1.outcome, SelectionOutcome::HoldPreflightFailed);
        assert!(
            ex1.detail.as_deref().unwrap_or_default().contains("获益不足"),
            "获益不足需在 detail 中区分: {:?}",
            ex1.detail
        );

        // 即使把 NodeB 的轻平面改得极快（清空表内热路径残留），冷却期内第 2 轮常规优选仍直接被冷却拦截，不再发预检
        {
            let mut tbl = table.write().await;
            *tbl = ProbeTable::new();
            tbl.reset_to(&members, now);
            tbl.get_mut("NodeA").unwrap().record_success(400, now);
            tbl.get_mut("NodeB").unwrap().record_success(50, now);
        }
        let d2 = sel.run_once().await;
        assert_eq!(d2, Decision::Hold);
        let ex2 = sel.last_explain().await.unwrap();
        assert_eq!(ex2.outcome, SelectionOutcome::HoldPreflightFailed);
        assert!(ex2.hold_remaining_ms.is_some());
        assert!(
            ex2.detail.as_deref().unwrap_or_default().contains("预检冷却期"),
            "冷却期拦截需可解释: {:?}",
            ex2.detail
        );

        // 紧急故障转移绝不受预检冷却阻塞
        {
            let mut tbl = table.write().await;
            tbl.get_mut("NodeA")
                .unwrap()
                .record_failure(FailureClass::Timeout, now_ms());
        }
        let d3 = sel.run_once().await;
        assert!(
            matches!(d3, Decision::Switch { ref to, emergency: true, .. } if to == "NodeB"),
            "紧急故障转移必须穿透预检冷却，实际: {:?}",
            d3
        );
        assert_eq!(
            sel.preflight_cooldown_until.load(Ordering::Relaxed),
            0,
            "预检通过后必须重置冷却状态"
        );

        server.abort();
        client.invalidate_proxies_snapshot();
    }

    #[tokio::test]
    async fn light_screening_prevents_hot_vs_cold_false_preflight_but_allows_degraded_active() {
        let now = now_ms();
        let current_node = Arc::new(std::sync::Mutex::new("NodeA".to_string()));
        let deleted_conns = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let delays = Arc::new(std::sync::Mutex::new(HashMap::from([
            ("NodeA".to_string(), 320u16),
            ("NodeB".to_string(), 320u16),
        ])));
        let (addr, server) =
            spawn_mock_clash_server(current_node.clone(), deleted_conns, delays.clone()).await;

        let mut t = ProbeTable::new();
        let members = vec!["NodeA".to_string(), "NodeB".to_string()];
        t.reset_to(&members, now);
        // NodeA 轻平面 160ms，热路径 320ms（正常冷热差，未劣化）；NodeB 仅有轻平面 150ms
        t.get_mut("NodeA").unwrap().record_success(160, now);
        t.get_mut("NodeA").unwrap().record_hot_rtt(320, now);
        t.get_mut("NodeB").unwrap().record_success(150, now);
        let table = Arc::new(RwLock::new(t));

        let client = Arc::new(ClashApiClient::new(Some(format!("http://{}", addr))));
        client.invalidate_proxies_snapshot();
        let sel = AutoSelector::new(cfg(), table.clone()).with_client(client.clone());
        sel.set_members(members.clone()).await;
        sel.disarm_convergence_for_test();

        // 同口径初筛：160ms vs 150ms 差距仅 10ms，直接 HoldInsufficientGain，不触发预检
        let d1 = sel.run_once().await;
        assert_eq!(d1, Decision::Hold);
        let ex1 = sel.last_explain().await.unwrap();
        assert_eq!(ex1.outcome, SelectionOutcome::HoldInsufficientGain);
        assert!(
            ex1.detail.as_deref().unwrap_or_default().contains("轻平面同口径初筛"),
            "轻平面初筛拦截需给出同口径说明: {:?}",
            ex1.detail
        );
        assert!(
            table.read().await.get("NodeB").unwrap().hot_rtt(now_ms()).is_none(),
            "同口径初筛拦截时不得触发对 NodeB 的真实路径预检"
        );

        // 当 NodeA 热路径明显劣化（>= 800ms）且 NodeB 真实路径确实更快时，必须放行预检并切换
        delays.lock().unwrap().insert("NodeB".to_string(), 180u16);
        {
            let mut tbl = table.write().await;
            tbl.get_mut("NodeA").unwrap().record_hot_rtt(900, now_ms());
            tbl.get_mut("NodeA").unwrap().record_hot_rtt(900, now_ms());
            tbl.get_mut("NodeA").unwrap().record_hot_rtt(900, now_ms());
        }
        let d2 = sel.run_once().await;
        assert!(
            matches!(d2, Decision::Switch { ref to, emergency: false, .. } if to == "NodeB"),
            "活跃节点热路径明显劣化时必须放行预检并切换，实际: {:?}",
            d2
        );

        server.abort();
        client.invalidate_proxies_snapshot();
    }

    #[tokio::test]
    async fn regular_switch_records_switch_out_penalty_on_old_node() {
        let now = now_ms();
        let current_node = Arc::new(std::sync::Mutex::new("NodeA".to_string()));
        let deleted_conns = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let delays = Arc::new(std::sync::Mutex::new(HashMap::from([
            ("NodeA".to_string(), 350u16),
            ("NodeB".to_string(), 120u16),
        ])));
        let (addr, server) =
            spawn_mock_clash_server(current_node.clone(), deleted_conns, delays).await;

        let mut t = ProbeTable::new();
        let members = vec!["NodeA".to_string(), "NodeB".to_string()];
        t.reset_to(&members, now);
        t.get_mut("NodeA").unwrap().record_success(350, now);
        t.get_mut("NodeB").unwrap().record_success(120, now);
        let table = Arc::new(RwLock::new(t));

        let client = Arc::new(ClashApiClient::new(Some(format!("http://{}", addr))));
        client.invalidate_proxies_snapshot();
        let sel = AutoSelector::new(cfg(), table.clone()).with_client(client.clone());
        sel.set_members(members).await;
        sel.disarm_convergence_for_test();

        let d = sel.run_once().await;
        assert!(matches!(d, Decision::Switch { from, to, emergency: false, .. } if from == "NodeA" && to == "NodeB"));
        let penalty = table.read().await.switch_out_penalty_ms("NodeA", now_ms());
        assert!(
            penalty > 0,
            "常规优选切出后旧节点必须立即带切出软惩罚以抑制乒乓，实际: {}",
            penalty
        );

        server.abort();
        client.invalidate_proxies_snapshot();
    }

    #[test]
    fn preflight_cooldown_reaches_300s_cap_and_resets_after_quiet_period() {
        let table = Arc::new(RwLock::new(ProbeTable::new()));
        let sel = AutoSelector::new(cfg(), table);
        let t0 = 1_000_000i64;
        assert_eq!(sel.arm_preflight_cooldown(t0), 60_000);
        assert_eq!(sel.arm_preflight_cooldown(t0 + 60_000), 120_000);
        assert_eq!(sel.arm_preflight_cooldown(t0 + 180_000), 240_000);
        assert_eq!(sel.arm_preflight_cooldown(t0 + 420_000), 300_000);
        // 冷却结束后长时间平静（>= 300s），连击归零重新从 60s 起步
        let quiet_later = t0 + 420_000 + 300_000 + PREFLIGHT_COOLDOWN_MAX_MS;
        assert_eq!(sel.arm_preflight_cooldown(quiet_later), 60_000);
    }
}
