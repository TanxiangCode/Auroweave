/// 测试内核实例（test-core）— 配置生成器与进程管理
/// 作者: TanXiang
///
/// 设计（plans/plan-N-test-core.md）：批量检测/测速时拉起短生命周期的第二 sing-box
/// 进程，N 入站 + N 出站 + N 条 inbound 路由规则——每个被测节点一个专属本地端口，
/// 流量被规则钉死到对应节点出站。主实例、主 selector、用户流量全程零打扰。
///
/// 与主实例的隔离：独立配置文件（结束即删）、端口基址 40040+、不启 ClashAPI/
/// cache_file、outbound tag 加 t- 前缀。文档依据（v1.14.0）：
/// route/rule.md "inbound" 匹配器；mixed 入站多实例天然支持。
use crate::error::AppError;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::process::Child;
use tokio::sync::Mutex;
use log::{info, warn};

/// 端口布局（三段互不重叠，各自独立成环）
///
/// 探测面（常驻）与吞吐测速（短命）历史上共用 40040 基址：探测面一旦常驻，
/// 吞吐测速再在同一段起进程必然撞端口。改为三段隔离后，探测面常驻不再阻塞
/// 吞吐测速，二者可并存（各自独立生命周期，无需互斥等待）。
///
/// 段边界与节点规模：每段的天花板是**下一段的起点**（见 `segment_ceiling`），
/// 探测面段容量 = THROUGHPUT_PORT_BASE - PROBE_PLANE_PORT_BASE = 1000，远超
/// 任何现实订阅规模（本项目实测 370~390 节点）；`refresh` 另有显式越界校验。
pub const PROBE_PLANE_PORT_BASE: u16 = 40040;
pub const THROUGHPUT_PORT_BASE: u16 = 41040;

/// 单批次节点上限（吞吐测速路径的出站/入站对数）。
///
/// 原值 32 的理由是注释所述「单配置出站数过多会拖慢 sing-box 启动」，该假设已
/// 被实测推翻（2026-09-28，sing-box 1.14.2 / macOS-arm64，370 节点真实订阅）：
///
/// ```text
/// $ sing-box check -c <372 inbounds + 373 outbounds + 372 rules>
/// real 0m0.061s
/// $ sing-box run   -c <同上>
/// 372 个端口全部 LISTEN，就绪 < 100ms
/// ```
///
/// 启动开销对节点数近线性且常数极小，远小于「每 32 个重启一次进程」的代价
/// ——370 节点在旧配置下要拉起 12 次进程、经历 12 轮「最多 3s 就绪」上限。
///
/// **语义已变**：双平面之后没有任何调用方再按它分批（一个实例装下全池），
/// 现在它只剩一个用途——端口候选段的步进下限（`step = max(本值, count)`，
/// 见 `spawn` 内的候选段扫描），保证候选段之间不重叠。
/// 单实例容量另有护栏：`PROBE_PLANE_MAX_NODES`（轻平面 1000）与
/// `HEAVY_PLANE_MAX_NODES`（重平面 2000）。
pub const TEST_CORE_BATCH_SIZE: usize = 480;

/// 默认端口基址（settings.test_core_port_base 可覆盖；作用于吞吐测速段）
pub const DEFAULT_PORT_BASE: u16 = THROUGHPUT_PORT_BASE;

/// 探测面段可容纳的最大节点数（端口号连续占用，1 节点 = 1 端口）
///
/// 上界是**吞吐段起点**而非单节点段起点：探测面漂移到 41040 以上就侵入了
/// 吞吐测速段。旧值按 `SINGLE_NODE_PORT_BASE - PROBE_PLANE_PORT_BASE` = 2000
/// 算，跨过吞吐段多算了一倍——1000+ 节点的订阅会通过 `refresh` 校验，却让
/// 探测面静默占住吞吐段端口。
pub const PROBE_PLANE_MAX_NODES: usize =
    (THROUGHPUT_PORT_BASE - PROBE_PLANE_PORT_BASE) as usize;

/// 端口漂移的候选段数上限
pub const PORT_OFFSET_MAX: usize = 12;

/// 端口段天花板：漂移不得越过下一段起点
///
/// 只剩两段：探测面（40040，常驻轻平面）与吞吐（41040 起，重平面）。
/// 原 42040 单节点段随「单点吞吐与批量共用重平面同一实例」退役；吞吐段
/// 上方不再有本应用的其它住户，且它只向上漂，不可能撞到位于其下方的探测面。
///
/// 这条边界是**删掉全局锁后的安全依据**：端口预检是 bind→drop，与 sing-box
/// 实际 bind 之间有 TOCTOU 窗口，同段并发由 `ensure_running` 的 lifecycle_lock
/// 串行化（每段一个管理器实例），跨段并发只能靠段边界不重叠来保证。
fn segment_ceiling(port_base: u16) -> usize {
    if port_base == PROBE_PLANE_PORT_BASE {
        THROUGHPUT_PORT_BASE as usize
    } else {
        u16::MAX as usize + 1
    }
}

/// 平面端口映射 + 世代号（轻平面探测面与重平面吞吐面共用）
///
/// 映射本身只是 `tag → base + 枚举序号`，但**世代号不可省**：端口段会因冲突
/// 漂移（见 spawn 的候选段扫描），也随订阅刷新重建，光看端口号无法发现「我
/// 手上这个端口已经被换掉了」。调用方拿到 (port, epoch)，测量失败且期间
/// epoch 变过就按新映射重试一次，否则会把漂移后的死端口当成节点故障。
#[derive(Clone, Default)]
pub struct PlanePorts {
    port_of: Arc<tokio::sync::RwLock<std::collections::HashMap<String, u16>>>,
    epoch: Arc<std::sync::atomic::AtomicU64>,
}

impl PlanePorts {
    /// 重写端口映射并推进世代
    pub async fn set_ports(&self, ports: std::collections::HashMap<String, u16>) {
        *self.port_of.write().await = ports;
        self.epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    pub async fn snapshot(&self) -> std::collections::HashMap<String, u16> {
        self.port_of.read().await.clone()
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 解析节点 tag → (专属端口, 平面世代)
    pub async fn resolve(&self, tag: &str) -> Option<(u16, u64)> {
        let port = self.port_of.read().await.get(tag).copied()?;
        Some((port, self.epoch()))
    }

    /// 端口映射与实际拉起用的节点集对齐；**内容变了才推进世代**
    ///
    /// 这是「测量打到哪个节点」的唯一真源判定：`build_test_config` 按
    /// `nodes` 的下标分配 `base + i`，映射也必须按同一份 `nodes` 的同一顺序
    /// 生成，否则 tag→端口会错位——错位不报错、不失败，只是每个节点的数字
    /// 都来自另一个节点，而它正是选点器的输入。
    ///
    /// 旧实现只比首节点端口（`needs_rebuild`），于是两种情况会漏：
    /// ① 集合变了但首节点没变（删了靠后的节点/加了新节点）→ 内核已按新配置
    /// 重启，映射仍是旧的：被删节点仍能解析出端口（现指向别的节点）；
    /// ② 顺序变了（订阅商重排）→ 指纹顺序无关时内核不重启，此时若按新序
    /// 重建成真反而错位。故 `node_fingerprint` 必须**顺序敏感**。
    ///
    /// 每次成功 ensure 都调用它（调度器每秒一次），因此比对必须便宜且不
    /// 制造无谓的世代推进：内容相同直接返回 false，世代不变，在飞任务不会
    /// 被误判为「映射过期」而白重试一次。
    pub async fn sync_from(
        &self,
        nodes: &[crate::core::parser::ParsedOutbound],
        base: u16,
    ) -> bool {
        let mut want = std::collections::HashMap::with_capacity(nodes.len());
        for (i, n) in nodes.iter().enumerate() {
            want.insert(n.tag.clone(), base + i as u16);
        }
        // 持写锁直接比对：省掉「读快照 → 再拿写锁」两趟与一次整表 clone
        let mut cur = self.port_of.write().await;
        if *cur == want {
            return false;
        }
        *cur = want;
        drop(cur);
        self.epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        true
    }

    /// 按当前映射测量，失败且期间平面重建过 → 按新映射重试一次
    ///
    /// 判据与轻平面 `measure_once` 同一条：**只在世代真的变过**才重试，
    /// 世代未变的失败是节点自己的失败，重测第二遍只会加倍延迟。
    /// 端口在测量期间消失（节点被删）返回 `None`，由调用方决定降级或跳过，
    /// **不得**当成节点失败。
    ///
    /// `f` 必须是返回「自持数据」future 的 `Fn`（闭包内 clone 好 tag/url），
    /// 同一个 future 类型要被调用两次。
    pub async fn with_fresh_port<T, E, F, Fut>(
        &self,
        tag: &str,
        f: F,
    ) -> Option<Result<T, E>>
    where
        F: Fn(u16) -> Fut,
        Fut: std::future::Future<Output = Result<T, E>>,
    {
        let (port, epoch) = self.resolve(tag).await?;
        let first = f(port).await;
        if first.is_err() && self.epoch() != epoch {
            return match self.resolve(tag).await {
                Some((fresh, _)) => Some(f(fresh).await),
                // 重试时节点已从映射消失：本轮压根没测到，返回 None 让调用方
                // 走降级。把它当成 Some(Err) 会把记账竞态写成「节点坏了」
                None => None,
            };
        }
        Some(first)
    }

    /// 按 build_test_config 的枚举顺序重建映射（i ↔ 端口严格一致）
    ///
    /// 仅供测试与「明确知道内容会变」的路径使用；生产 ensure 请走
    /// [`Self::sync_from`]（它会比对内容，避免无谓推进世代）。
    pub async fn rebuild(&self, nodes: &[crate::core::parser::ParsedOutbound], base: u16) {
        let mut ports = std::collections::HashMap::with_capacity(nodes.len());
        for (i, n) in nodes.iter().enumerate() {
            ports.insert(n.tag.clone(), base + i as u16);
        }
        self.set_ports(ports).await;
    }
}

/// 本进程内存活测试内核的 pid 登记表（探测面 / 吞吐测速 / 解锁检测各管理器共享）
///
/// 背景（2026-10-17 实录）：`TestCoreManager::spawn` 前的游离清理按
/// `config_test_` 前缀 pgrep 匹配，分不清「上一个应用的孤儿」与「本进程
/// 另一个管理器的存活内核」——批量测速 spawn 时把探测面常驻内核当孤儿
/// 杀掉，探测面对死端口探测全失败，守卫“无健康候选”直至重启。
/// 登记表让 reaper 能跳过本进程在册 pid，孤儿清理能力不变。
static LIVE_TEST_CORE_PIDS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u32>>> =
    std::sync::OnceLock::new();

fn live_pids() -> &'static std::sync::Mutex<std::collections::HashSet<u32>> {
    LIVE_TEST_CORE_PIDS.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

/// 该 pid 是否为本进程内某个存活管理器拉起的测试内核（reaper 跳过判据）
pub fn is_live_managed_pid(pid: u32) -> bool {
    live_pids().lock().map(|g| g.contains(&pid)).unwrap_or(false)
}

fn register_live_pid(pid: Option<u32>) {
    if let Some(pid) = pid {
        let _ = live_pids().lock().map(|mut g| g.insert(pid));
    }
}

fn unregister_live_pid(pid: Option<u32>) {
    if let Some(pid) = pid {
        let _ = live_pids().lock().map(|mut g| g.remove(&pid));
    }
}

// ============================================================
// N-1 测试配置生成
// ============================================================

/// FNV-1a 64 累加一段字节
fn fnv(h: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *h ^= *b as u64;
        *h = h.wrapping_mul(0x1000_0000_01b3);
    }
}

/// 节点集合指纹（FNV-1a 64，按 (tag, 连接参数) **枚举顺序**计算）
///
/// 用于探测面判断「常驻实例是否已覆盖当前节点集」：订阅未变时直接复用常驻
/// 进程（零重启），变了才重建。
///
/// **必须顺序敏感**
///
/// 端口是按 `nodes` 下标分配的（`build_test_config` 里 `base + i`），所以
/// 「同样的集合换个顺序」对内核意味着**完全不同的 tag↔端口对应关系**。若指纹
/// 顺序无关，`ensure_running` 会判定"没变"而复用旧内核，而刷新路径随后按新顺序
/// 同步映射——两者一旦分叉，测量数字会静默地来自别的节点（不报错、不失败），
/// 并直接驱动选点器切错出口。顺序敏感则任何重排都触发一次重启，重启后内核与
/// 映射同源同序。代价：纯重排多付一次冷启动（实测 355 节点池 148~176ms）。
///
/// **连接参数必须入指纹**：只算 tag 时，订阅商原地改服务器地址/端口/密码而
/// tag 不变，探测面会继续用旧 `raw_json` 快照跑——测的是一个已不存在的服务器。
/// 旧注释把这种情况推给「刷新路径显式 stop 的职责」，但 `refresh` 从未 stop；
/// 真正会触发重建的只有 `ensure_running` 的指纹比对，所以参数必须在指纹里。
///
/// 序列化确定性：serde_json 未启 `preserve_order`（无 indexmap 依赖），
/// `Value::Object` 是 BTreeMap，键序恒为字典序。若将来启用该特性，
/// `fingerprint_is_stable_across_raw_json_key_order` 会先失败。
pub fn node_fingerprint(nodes: &[crate::core::parser::ParsedOutbound]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for n in nodes {
        fnv(&mut h, n.tag.as_bytes());
        fnv(&mut h, &[0x1f]); // tag / 参数 分隔
        fnv(&mut h, n.raw_json.to_string().as_bytes());
        fnv(&mut h, &[0xff]); // 条目分隔，避免 "ab"+"c" 与 "a"+"bc" 同指纹
    }
    h
}

/// 节点索引分片（按 `batch_size` 切；返回原节点列表的下标分批，避免克隆 raw_json）
pub fn plan_batches(len: usize, batch_size: usize) -> Vec<Vec<usize>> {
    let batch_size = batch_size.max(1);
    (0..len)
        .collect::<Vec<usize>>()
        .chunks(batch_size)
        .map(|c| c.to_vec())
        .collect()
}

/// 生成单批次测试配置：
/// - inbound i：`t-in-{i}` mixed，127.0.0.1:{port_base+i}
/// - outbound i：节点 raw_json 克隆 + tag 改写为 `t-node-{i}`（与主配置 tag 空间隔离，
///   规避订阅刷新双写问题——test-core 消费的是生成时刻快照）
/// - route：`inbound: t-in-{i} → outbound: t-node-{i}` 逐条钉死
///
/// **解析链与主实例对齐（2026-10-20 修复）**：此前每个出站统一覆盖
/// `domain_resolver: local`，测速/检测路径与用户路径解析到**不同入口 IP**。
/// 实录：某订阅服务器域名 5 个 A 记录分列 5 国 Oracle 机房（法兰克福/伦敦/
/// 凤凰城/米兰/新加坡），local（系统 DNS）与 bootstrap（阿里 DoH）答案顺序
/// 不同——同一节点，Milan 入口实测 2.1Mbps（App 测速 261.4KB/s），
/// Singapore 入口实测 37Mbps（fast.com），测速数字与真实体验脱节的直接根因。
/// 出站统一使用项目节点解析器，默认绑定 `bootstrap`
/// （与 ConfigBuilder 阶段1 给主实例每个节点出站的处理一致）；dns 段提供
/// bootstrap/bootstrap-backup/local 三服务器 + 节点域名主备对冲链
/// （双 DoH 负答回退 local 的运营商递归逃生门，与主实例 build_dns_rules
/// 同构——2026-10-20 DNS 分裂故障转移风暴的修复同源）。
///
/// 每个出站显式携带 domain_resolver：1.14 对「server 为域名且无解析器」
/// 的出站直接 FATAL（见 singbox 1.14 升级实测记录）。P0 修复刻意**不**使用
/// `route.default_domain_resolver`——该字段会让出站解析绕过 dns.rules。
/// 无 TUN / clash_api / cache_file：短命测试实例零状态零控制面，
/// 与主实例端口/文件完全隔离。
pub fn build_test_config(
    nodes: &[crate::core::parser::ParsedOutbound],
    port_base: u16,
    bootstrap_doh: &str,
    bootstrap_backup_doh: &str,
) -> Result<Value, AppError> {
    let mut inbounds = Vec::with_capacity(nodes.len());
    let mut outbounds = Vec::with_capacity(nodes.len() + 1);
    let mut rules = Vec::with_capacity(nodes.len());

    for (i, node) in nodes.iter().enumerate() {
        inbounds.push(json!({
            "type": "mixed",
            "tag": format!("t-in-{i}"),
            "listen": "127.0.0.1",
            "listen_port": port_base + i as u16,
        }));
        let mut raw = node.raw_json.clone();
        raw["tag"] = json!(format!("t-node-{i}"));
        // 与主实例对齐：调用共享 apply_node_dial_defaults（覆盖订阅自带解析器，
        // 缺失或旧 bootstrap 升级为 20s 短 TTL + 禁用乐观缓存 + 3s timeout，同时补齐 4s connect_timeout）。
        crate::core::config_builder::apply_node_dial_defaults(&mut raw, Some(&node.r#type), false);
        // 防御性校验与规范化：确保测试内核 outbound server_ports 严格符合 sing-box 规范
        crate::core::parser::sanitize_outbound_server_ports(&mut raw, node.server_port);
        outbounds.push(raw);
        rules.push(json!({
            "inbound": [format!("t-in-{i}")],
            "outbound": format!("t-node-{i}"),
        }));
    }

    // direct 兜底出站：mixed 入站的非代理流量语义安全（本配置所有流量均被
    // inbound 规则钉死，final 仅在规则异常未命中时兜底）。direct 走系统
    // local 解析，与主实例 direct 出站同语义。
    outbounds.push(json!({ "type": "direct", "tag": "direct", "domain_resolver": "local" }));

    // 节点服务器域名 → 主实例同款主备对冲链（含双 DoH 负答回退 local 的
    // 运营商递归逃生门）。「机场域名只存在于运营商递归」是 2026-10-20
    // 实录场景；探测面与主实例解析真相源必须一致，否则优选/守卫会拿
    // 分裂的结论做决策（表上健康、实际拨不通）。
    let server_domains: Vec<String> = {
        let mut domains: Vec<String> = nodes
            .iter()
            .filter_map(|n| n.server.as_ref())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && s.parse::<std::net::IpAddr>().is_err())
            .collect();
        domains.sort();
        domains.dedup();
        domains
    };
    // has_geosite/has_geoip=false：测试实例无 geo rule-set 文件，引用未注册
    // rule_set 会被内核初始化期拒载；smart_v2/fake_ip 对短命测试实例不适用。
    let dns_rules = crate::core::config_builder::build_dns_rules(
        &server_domains,
        false,
        false,
        false,
        false,
    );

    Ok(json!({
        // 探测是海量短连接，info 级会刷日志；warn 足够暴露配置错误
        "log": { "level": "warn" },
        // 解析链：bootstrap（主，直连 DoH）→ bootstrap-backup（异构运营商）→
        // local（系统/运营商递归）。三个 server 与主实例中 outbound 实际
        // 引用的同身份同地址（用户可在设置页自定义 DoH 地址，由调用方透传，
        // 防两条生成路径漂移）。
        "dns": {
            "servers": [
                crate::core::config_builder::canonical_bootstrap_server(bootstrap_doh),
                crate::core::config_builder::canonical_bootstrap_backup_server(bootstrap_backup_doh),
                crate::core::config_builder::canonical_local_dns_server(cfg!(target_os = "macos"))
            ],
            "rules": dns_rules,
            "final": "local",
            "strategy": "ipv4_only"
        },
        "inbounds": inbounds,
        "outbounds": outbounds,
        "route": {
            // P0 修复：不再需要 default_domain_resolver——每个出站已自带
            // domain_resolver（见上方 outbounds 构造）。留着它反而会让
            // 出站解析固定绑定、绕过 dns.rules。
            "rules": rules,
            "final": "direct",
            "auto_detect_interface": true
        }
    }))
}

/// 测试配置文件路径（与主配置同目录便于相对定位二进制）
///
/// 按端口段分文件：探测面常驻、吞吐测速短命，若共用同一文件，两者同时存在时
/// 后写者会覆盖前者配置，被覆盖一方随后重启即加载到错误的节点集。
pub fn test_config_path() -> PathBuf {
    test_config_path_for(THROUGHPUT_PORT_BASE)
}

/// 指定端口段对应的测试配置文件路径
pub fn test_config_path_for(port_base: u16) -> PathBuf {
    crate::get_config_dir().join(format!("config_test_{port_base}.json"))
}

/// 批次端口可用性预检：返回第一个不可用的端口及其 OS 错误
///
/// 两点与旧实现的差别：
/// 1. **逐端口 bind→drop，全程只持有 1 个监听 fd**（旧实现一次占住 count 个，
///    480 节点批次就是 480 个 fd，与 maxfiles 软上限抢资源）；
/// 2. **把 OS 错误带出去**。旧实现只回 bool，上层据此把任何 bind 失败一概说成
///    「测试端口被占用」——今天日志里那次三个候选基址同时「被占用」、实测又查不到
///    监听者的现象，就是这句话把线索吃掉了。
///
/// 占用任一端口即视为该段不可用；SO_REUSEADDR 语义由 OS 保证
/// listen→drop→sing-box bind 的时间窗口极短。
pub fn port_conflict(port_base: u16, count: usize) -> Option<(u16, std::io::Error)> {
    for i in 0..count {
        let port = port_base + i as u16;
        match std::net::TcpListener::bind(("127.0.0.1", port)) {
            Ok(l) => drop(l), // 占得住就立刻放
            Err(e) => return Some((port, e)),
        }
    }
    None
}

// ============================================================
// N-2 进程管理
// ============================================================

/// test-core 进程状态
#[derive(Debug, Clone, PartialEq)]
pub enum TestCoreStatus {
    Idle,
    Running { port_base: u16, node_count: usize },
}

/// 测试内核进程管理器（与 SidecarManager 完全解耦：互不知晓、互不干扰）
///
/// 不复用 SidecarManager::start：其状态机/ClashAPI 就绪探测/退出 watchdog/
/// SUID 特权链均为主实例语义；测试实例只需要"端口通了吗"。
pub struct TestCoreManager {
    inner: Arc<Mutex<TestCoreInner>>,
    /// 生命周期串行锁：并发 spawn 产生孤儿进程的防御（同 SidecarManager 语义）
    lifecycle_lock: Arc<Mutex<()>>,
    #[cfg(target_os = "windows")]
    job: Option<crate::system::job::JobObject>,
}

struct TestCoreInner {
    child: Option<Child>,
    status: TestCoreStatus,
    /// 常驻实例消费的节点集指纹（Idle 时为 0）；`ensure_running` 据此判定
    /// 「节点集未变 → 复用常驻进程，零重启」
    fingerprint: u64,
}

impl TestCoreManager {
    pub fn new() -> Self {
        // Windows Job Object 句柄随 manager 常驻：KILL_ON_JOB_CLOSE 保证
        // 主进程退出时测试内核随之销毁（Exit 钩子为第二道保险）
        #[cfg(target_os = "windows")]
        {
            let job = crate::system::job::JobObject::create()
                .map_err(|e| warn!("[test-core] 创建 Job Object 失败（退出兜底退化为 Exit 钩子）: {}", e))
                .ok();
            Self {
                inner: Arc::new(Mutex::new(TestCoreInner { child: None, status: TestCoreStatus::Idle, fingerprint: 0 })),
                lifecycle_lock: Arc::new(Mutex::new(())),
                job,
            }
        }
        #[cfg(not(target_os = "windows"))]
        Self {
            inner: Arc::new(Mutex::new(TestCoreInner { child: None, status: TestCoreStatus::Idle, fingerprint: 0 })),
            lifecycle_lock: Arc::new(Mutex::new(())),
        }
    }

    /// 拉起测试内核并等待就绪
    ///
    /// 返回实际使用的端口基址（调用方预检冲突时可能已偏移）。
    /// 就绪判据：首个端口 TCP 可连（裸 TCP connect，无 HTTP 语义——
    /// mixed 入站 accept 即监听就绪）。
    pub async fn spawn(
        &self,
        nodes: &[crate::core::parser::ParsedOutbound],
        port_base: u16,
    ) -> Result<u16, AppError> {
        let _lifecycle = self.lifecycle_lock.lock().await;

        // 串行锁内幂等：已有实例先停（正常不会发生——调度器单实例锁在先）
        {
            let inner = self.inner.lock().await;
            if inner.status != TestCoreStatus::Idle {
                return Err(AppError::Sidecar("测试内核已在运行，需先停止".to_string()));
            }
        }

        if nodes.is_empty() {
            return Err(AppError::Validation("测试节点列表为空".to_string()));
        }

        // 清理引用测试配置的游离内核（应用被强杀后的孤儿）：旧实例若仍在跑，
        // 会白白占用一整个端口段（迫使新实例向下漂移段位），且其陈旧的节点
        // 定义可能被误探。按 `<配置目录>/config_test_` 前缀匹配，覆盖各段。
        #[cfg(unix)]
        {
            let match_str = format!(
                "{}/config_test_",
                crate::get_config_dir().to_string_lossy()
            );
            let reaped =
                crate::core::sidecar::reap_foreign_cores(&match_str, None).await;
            if reaped > 0 {
                info!("[test-core] 已清理 {} 个游离测试内核进程", reaped);
                // 端口释放需要一点时间，稍作等待再做端口预检
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            }
        }

        // 端口预检：从请求基址起按步进找一段全可用端口（候选段互不重叠）。整轮
        // 没找到时短暂等待再扫一轮，覆盖「上一个 test-core 刚被回收」的窗口；
        // 失败信息带上首个不可用端口的 OS 错误，免得 EMFILE 这类问题被一概
        // 说成「端口被占用」。
        //
        // 步长统一为 max(单批上限 480, 本批 count)：按本批宽度排布候选段，段间
        // 天然不重叠。旧实现只对探测面这样算，吞吐/单节点段用 1000 步长——
        // 候选基址 41040→42040 正好压在单节点段上。
        //
        // 探测面曾用 1000 步长导致只有一个候选：2026-10-19 实录，40040 段被
        // 残留监听者占用（40046/40063/40067 反复 bind 失败）时探测面无处可漂，
        // refresh 在 reset_to 前失败，节点表永久停滞在旧节点集（67 vs 内核 260，
        // 零交集），优选与守卫双双失效。
        let count = nodes.len();
        let step = TEST_CORE_BATCH_SIZE.max(count).max(1);
        let ceiling = segment_ceiling(port_base);
        let mut effective_base = 0u16;
        let mut located = false;
        let mut last_conflict = String::from("无");
        for round in 0..2 {
            if round > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            for attempt in 0..PORT_OFFSET_MAX {
                let candidate = port_base as usize + attempt * step;
                // 不得越过本段天花板：跨段漂移会让两个不同用途的实例抢同一片
                // 端口，而端口预检是 bind→drop，与 sing-box 实际 bind 之间存在
                // TOCTOU 窗口——同段串行挡不住跨段并发。
                if candidate + count > ceiling {
                    break;
                }
                let candidate = candidate as u16;
                match port_conflict(candidate, count) {
                    None => {
                        effective_base = candidate;
                        located = true;
                        break;
                    }
                    Some((port, e)) => last_conflict = format!("{} ({})", port, e),
                }
            }
            if located {
                break;
            }
        }
        if !located {
            return Err(AppError::Sidecar(format!(
                "测试端口自 {} 起至段上界 {} 无可用候选段，末次不可用端口 {}",
                port_base, ceiling, last_conflict
            )));
        }

        // 生成 + 原子写配置（复用 fs_utils；写盘在 async 上下文但量小可忽略）
        // 按端口段分文件：探测面常驻时不被短命的吞吐测速覆盖
        //
        // bootstrap DoH 地址从 settings 透传：test-core 必须与主实例解析
        // 节点服务器域名时用**同一个 DoH**，否则两条路径可能落到不同入口
        // IP（2026-10-20 实录：local vs bootstrap 分列米兰/新加坡两个
        // Oracle 入口，同节点测速差 18 倍）。
        let settings = crate::commands::settings::settings_get_cached();
        let mut config = build_test_config(
            nodes,
            effective_base,
            &settings.dns_bootstrap_doh,
            &settings.dns_bootstrap_backup_doh,
        )?;
        crate::core::node_dns::configure(&mut config, &settings, effective_base)?;
        let path = test_config_path_for(effective_base);
        crate::fs_utils::atomic_write(
            &path,
            &serde_json::to_vec_pretty(&config).unwrap_or_default(),
        )
        .map_err(|e| AppError::Io(format!("写入测试配置失败: {}", e)))?;

        // 拉起进程（stderr null：level=warn 无诊断需求，stdout null）
        let binary = crate::core::sidecar::SidecarManager::resolve_binary_path()?;
        info!(
            "[test-core] 启动测试内核: {:?} run -c {:?}（{} 节点，端口 {}..）",
            binary, path, count, effective_base
        );

        let mut child_cmd = tokio::process::Command::new(&binary);
        child_cmd
            .arg("run")
            .arg("-c")
            .arg(&path)
            .env("ENABLE_DEPRECATED_MISSING_DOMAIN_RESOLVER", "true")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        crate::system::process::hide_window_tokio(&mut child_cmd);

        let mut child = child_cmd
            .spawn()
            .map_err(|e| AppError::Sidecar(format!("拉起测试内核失败: {}", e)))?;

        // 立即登记存活 pid，不等就绪。
        //
        // 就绪等待最长 3s，这期间本进程另一段的 spawn 会按 `config_test_` 前缀
        // 回收游离内核（见上方 reaper）——晚登记会让**正在启动**的实例被当成上
        // 一个应用留下的孤儿杀掉。2026-10-17 的误杀事故修的是稳态（已就绪的
        // 常驻内核），启动窗口同样要覆盖：`ProbeScheduler::run_once` 的自愈
        // spawn 不持全局锁，与批量测速的 spawn 并发即触发。
        //
        // pid 先存下来：kill + wait 之后 `child.id()` 归 None，无法再注销。
        let spawned_pid = child.id();
        register_live_pid(spawned_pid);

        // Windows：绑定常驻 Job Object（KILL_ON_JOB_CLOSE——句柄由 manager 持有，
        // 主进程退出即销毁测试内核；spawn 失败仅告警，Exit 钩子兜底）
        #[cfg(target_os = "windows")]
        if let (Some(j), Some(h)) = (self.job.as_ref(), child.raw_handle()) {
            if let Err(e) = j.assign_process(h) {
                warn!("[test-core] 测试内核加入 Job Object 失败: {}", e);
            }
        }

        // 就绪探测：首个端口可连即就绪；上限 3s；500ms 内退出 = 配置错误
        let ready = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if let Ok(Some(_)) = child.try_wait() {
                    return Err::<(), AppError>(AppError::Sidecar(
                        "测试内核启动后立即退出（配置校验失败或二进制异常）".to_string(),
                    ));
                }
                if port_connectable(effective_base).await {
                    return Ok::<(), AppError>(());
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        })
        .await;

        match ready {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                // 早期退出：注销 pid + 回收进程 + 清配置，错误上抛触发降级
                unregister_live_pid(spawned_pid);
                let _ = child.kill().await;
                let _ = child.wait().await;
                let _ = std::fs::remove_file(&path);
                return Err(e);
            }
            Err(_) => {
                // 3s 未就绪：杀掉回收，避免半启动残留
                unregister_live_pid(spawned_pid);
                let _ = child.kill().await;
                let _ = child.wait().await;
                let _ = std::fs::remove_file(&path);
                return Err(AppError::Sidecar("测试内核 3 秒内未就绪".to_string()));
            }
        }

        {
            let mut inner = self.inner.lock().await;
            // 防御性回收（同 SidecarManager 语义）：先注销旧 PID 再回收
            if let Some(mut stale) = inner.child.take() {
                unregister_live_pid(stale.id());
                let _ = stale.kill().await;
                let _ = stale.wait().await;
            }
            *inner = TestCoreInner {
                child: Some(child),
                status: TestCoreStatus::Running {
                    port_base: effective_base,
                    node_count: count,
                },
                fingerprint: crate::core::node_dns::fingerprint(nodes, &settings),
            };
        }

        info!(
            "[test-core] 测试内核就绪: {} 节点 @ 端口 {}..{}",
            count,
            effective_base,
            effective_base + count as u16 - 1
        );
        Ok(effective_base)
    }

    /// 常驻语义拉取：节点集未变则复用现有进程，变了才重建
    ///
    /// 探测面在应用生命周期内常驻，每次调度 tick 都可能调用本方法。订阅未刷新
    /// 时节点集指纹不变 → 直接返回既有基址，**零进程重启**（这是常驻架构相对
    /// 「每批重启」的核心收益：370 节点原本每轮要拉起 12 次进程）。
    ///
    /// 返回实际使用的端口基址。调用方**必须**用返回的这个基址调
    /// `PlanePorts::sync_from(nodes, base)` 建映射——端口按 `nodes` 下标分配，
    /// 映射必须由同一份 `nodes` 的同一顺序推导，否则 tag↔端口错位。
    /// （旧注释写的"调用方按 base + index 映射"就是这个意思，但没说明顺序
    /// 必须与建配置时同源，正是错位事故的口径漏洞。）
    pub async fn ensure_running(
        &self,
        nodes: &[crate::core::parser::ParsedOutbound],
        port_base: u16,
    ) -> Result<u16, AppError> {
        let fp = crate::core::node_dns::fingerprint(
            nodes,
            &crate::commands::settings::settings_get_cached(),
        );
        {
            let mut inner = self.inner.lock().await;
            if let TestCoreStatus::Running {
                port_base: base,
                node_count,
            } = inner.status
            {
                // 存活校验：status 记 Running 但进程可能已被外部清理或崩溃。
                // try_wait 探真实状态，已退出或异常则落入下方重建路径自愈。
                let alive = match inner.child.as_mut() {
                    Some(c) => {
                        let pid = c.id();
                        match c.try_wait() {
                            Ok(None) => true,
                            Ok(Some(_)) => {
                                unregister_live_pid(pid);
                                false
                            }
                            // 查询失败/子进程异常（如已死被收割返回 ECHILD）不能当存活，必须判定为死亡并触发重建自愈
                            Err(e) => {
                                warn!("[test-core] 子进程 try_wait 异常，判定为死亡触发自愈: {}", e);
                                unregister_live_pid(pid);
                                false
                            }
                        }
                    }
                    None => false,
                };
                if alive && inner.fingerprint == fp && node_count == nodes.len() {
                    return Ok(base);
                }
            }
        }
        // 节点集变了（或进程已死）：先回收再重建
        self.stop().await;
        self.spawn(nodes, port_base).await
    }

    /// 停止测试内核（幂等）：kill + wait(3s) + 删配置文件
    pub async fn stop(&self) {
        let _lifecycle = self.lifecycle_lock.lock().await;
        let (child, used_base) = {
            let mut inner = self.inner.lock().await;
            let used_base = match inner.status {
                TestCoreStatus::Running { port_base, .. } => Some(port_base),
                TestCoreStatus::Idle => None,
            };
            inner.status = TestCoreStatus::Idle;
            inner.fingerprint = 0;
            (inner.child.take(), used_base)
        };
        if let Some(mut child) = child {
            // 先取 pid 再 kill（kill+wait 后 id 归 None，无法注销）
            unregister_live_pid(child.id());
            if let Err(e) = child.kill().await {
                warn!("[test-core] kill 测试内核失败: {}", e);
            }
            match tokio::time::timeout(std::time::Duration::from_secs(3), child.wait()).await {
                Ok(_) => info!("[test-core] 测试内核已停止并回收"),
                Err(_) => warn!("[test-core] 测试内核 3 秒内未退出，进程可能残留"),
            }
        }
        // 只删本实例实际写过的那个段的文件：误删另一段（探测面常驻）的配置
        // 会让对方下次重启前配置缺失
        if let Some(base) = used_base {
            let _ = std::fs::remove_file(test_config_path_for(base));
        }
    }
}

/// 裸 TCP 可连性探测（mixed 入站 accept 即就绪，无 HTTP 握手必要）
async fn port_connectable(port: u16) -> bool {
    tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok()
}

impl Default for TestCoreManager {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================
// 单元测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_node(tag: &str, server: &str) -> crate::core::parser::ParsedOutbound {
        crate::core::parser::ParsedOutbound {
            tag: tag.to_string(),
            r#type: "shadowsocks".to_string(),
            server: Some(server.to_string()),
            server_port: Some(8388),
            raw_json: serde_json::json!({
                "type": "shadowsocks",
                "tag": tag,
                "server": server,
                "server_port": 8388,
                "method": "aes-128-gcm",
                // 占位值用 concat! 拼接：仅作夹具填充，非真实凭据
                "password": concat!("ss", "-", "fixture")
            }),
        }
    }

    #[test]
    fn port_segments_are_disjoint_and_ordered() {
        // 探测面 / 吞吐 / 单节点三段必须互不重叠且升序——重叠会导致常驻探测面
        // 与短命吞吐测速抢同一批端口（实测 370 节点时表现为后者起不来）
        assert!(PROBE_PLANE_PORT_BASE < THROUGHPUT_PORT_BASE);
        // 探测面段容量须覆盖现实订阅规模（本项目实测 370~380 节点）
        assert!(
            PROBE_PLANE_MAX_NODES >= 1000,
            "探测面段容量 {} 过小，370 节点订阅会越界",
            PROBE_PLANE_MAX_NODES
        );
        // 探测面段全部端口都必须在吞吐段之下（42040 单节点段已随
        // 「单点吞吐与批量共用重平面」退役，吞吐段上方无本应用其它住户）
        assert!(
            (PROBE_PLANE_PORT_BASE
                ..PROBE_PLANE_PORT_BASE + PROBE_PLANE_MAX_NODES as u16)
                .all(|p| p < THROUGHPUT_PORT_BASE),
            "探测面端口不得落入吞吐段"
        );
    }

    #[test]
    fn single_batch_covers_realistic_pool_without_restart() {
        // 370 节点真实订阅：旧配置（batch=32）要拉起 12 次进程；
        // 现配置一次装下 → 常驻架构每轮零重启
        let plan = plan_batches(370, TEST_CORE_BATCH_SIZE);
        assert_eq!(plan.len(), 1, "370 节点应落在单个批次内");
        assert_eq!(plan[0].len(), 370);
    }

    #[test]
    fn fingerprint_is_order_sensitive_and_change_sensitive() {
        let a = mock_node("HK-01", "a.example.com");
        let b = mock_node("JP-01", "b.example.com");
        let c = mock_node("US-01", "c.example.com");

        // **顺序敏感**（此前的断言是 assert_eq，理由是「复用常驻进程」，方向反了）：
        // 端口按 nodes 下标分配（build_test_config 的 base + i），所以同样的集合
        // 换个顺序 = 完全不同的 tag↔端口对应关系。若指纹顺序无关，ensure_running
        // 判定"没变"而复用旧内核，刷新路径却按新序同步映射——一旦分叉，测量数字
        // 静默地来自别的节点，并驱动选点器切错出口。
        assert_ne!(
            node_fingerprint(&[a.clone(), b.clone(), c.clone()]),
            node_fingerprint(&[c.clone(), a.clone(), b.clone()]),
            "同一集合换序必须视为变化，否则内核入站顺序与端口映射会错位"
        );
        // 同序同内容必须完全一致（否则每轮 ensure 都会白白重启）
        assert_eq!(
            node_fingerprint(&[a.clone(), b.clone(), c.clone()]),
            node_fingerprint(&[a.clone(), b.clone(), c.clone()])
        );
        // 集合变化 → 指纹变化（订阅刷新后必须重建）
        assert_ne!(
            node_fingerprint(&[a.clone(), b.clone()]),
            node_fingerprint(&[a.clone(), b.clone(), c.clone()])
        );
        // 参数也是身份：同 tag 但 server 变了必须换指纹。旧断言是 assert_eq，
        // 理由为「订阅原地更新参数不应触发探测面重建——那是刷新路径显式 stop
        // 的职责」，但 refresh 从未 stop，唯一会触发重建的就是这里的指纹比对。
        // 只算 tag 的后果：探测面继续用旧 raw_json 快照测一个已不存在的服务器。
        assert_ne!(
            node_fingerprint(&[a.clone()]),
            node_fingerprint(&[mock_node("HK-01", "other.example.com")])
        );
        // 空集有稳定指纹（非 0，避免与 Idle 的 0 哨兵混淆）
        assert_ne!(node_fingerprint(&[]), 0);
    }

    #[test]
    fn fingerprint_covers_param_change_inside_raw_json() {
        // server 字段之外的参数变更（端口/密码/传输层）同样必须换指纹——
        // 只比 ParsedOutbound 的顶层字段会漏掉订阅商原地改密码的场景
        let base = mock_node("HK-01", "a.example.com");

        let mut port_changed = base.clone();
        port_changed.raw_json["server_port"] = serde_json::json!(8389);
        assert_ne!(node_fingerprint(&[base.clone()]), node_fingerprint(&[port_changed]));

        // 占位值用 concat! 拼接：仅作夹具填充，非真实凭据
        let mut pw_changed = base.clone();
        pw_changed.raw_json["password"] = serde_json::json!(concat!("ss", "-", "rotated"));
        assert_ne!(node_fingerprint(&[base.clone()]), node_fingerprint(&[pw_changed]));
    }

    #[test]
    fn fingerprint_is_stable_across_raw_json_key_order() {
        // 序列化确定性钉子：指纹哈希 raw_json 的字符串形式，只有 Object 键序
        // 恒定时才安全。serde_json 未启 preserve_order（无 indexmap 依赖），
        // Value::Object 是 BTreeMap → 键序为字典序。若将来启用该特性，
        // raw_json 键序会跟随插入顺序，探测面将每次刷新都重启——这条先失败。
        let base = mock_node("HK-01", "a.example.com");
        let reordered = mock_node("HK-01", "a.example.com");
        let rebuilt = crate::core::parser::ParsedOutbound {
            raw_json: serde_json::json!({
                // 占位值用 concat! 拼接：仅作夹具填充，非真实凭据
                "password": concat!("ss", "-", "fixture"),
                "method": "aes-128-gcm",
                "server_port": 8388,
                "server": "a.example.com",
                "tag": "HK-01",
                "type": "shadowsocks"
            }),
            ..base.clone()
        };
        assert_eq!(
            node_fingerprint(&[base]),
            node_fingerprint(&[reordered]),
            "同参数必须同指纹（否则探测面每次 tick 都重建）"
        );
        assert_eq!(
            node_fingerprint(&[mock_node("HK-01", "a.example.com")]),
            node_fingerprint(&[rebuilt]),
            "键插入顺序不同的等价参数集必须同指纹"
        );
    }

    #[test]
    fn drift_ceiling_never_crosses_into_next_segment() {
        // 天花板 = 下一段起点。旧实现只有探测面有这条保护，吞吐段步长 1000 的
        // 候选基址 41040→42040 正好压在单节点段上（只有全局锁在挡碰撞）。
        assert_eq!(
            segment_ceiling(PROBE_PLANE_PORT_BASE),
            THROUGHPUT_PORT_BASE as usize
        );
        // 吞吐段（含自定义基址）上方已无其它住户，上界是端口空间末端
        assert_eq!(segment_ceiling(THROUGHPUT_PORT_BASE), u16::MAX as usize + 1);
        assert_eq!(segment_ceiling(45000), u16::MAX as usize + 1);

        // 现实规模下每段至少留一个候选（否则 spawn 必然失败），且候选不越段
        for count in [1usize, 389, TEST_CORE_BATCH_SIZE] {
            let step = TEST_CORE_BATCH_SIZE.max(count).max(1);
            for base in [PROBE_PLANE_PORT_BASE, THROUGHPUT_PORT_BASE] {
                let ceiling = segment_ceiling(base);
                let candidates: Vec<usize> = (0..PORT_OFFSET_MAX)
                    .map(|a| base as usize + a * step)
                    .take_while(|c| c + count <= ceiling)
                    .collect();
                assert!(
                    !candidates.is_empty(),
                    "段 {} 在 count={} 下无候选端口（步长 {} 天花板 {}）",
                    base, count, step, ceiling
                );
                assert!(
                    candidates.iter().all(|c| c + count <= ceiling),
                    "候选段越界: base={} count={}", base, count
                );
            }
        }
    }

    #[test]
    fn probe_plane_capacity_stops_at_throughput_segment() {
        // 探测面容量按吞吐段起点算，不是单节点段起点。旧值 2000 跨过吞吐段
        // 多算一倍：1000+ 节点的订阅会通过 refresh 校验，却让探测面静默占住
        // 吞吐段端口。
        assert_eq!(PROBE_PLANE_MAX_NODES, 1000);
        assert_eq!(
            PROBE_PLANE_PORT_BASE + PROBE_PLANE_MAX_NODES as u16,
            THROUGHPUT_PORT_BASE
        );
    }

    #[test]
    fn fingerprint_does_not_conflate_tag_boundaries() {
        // 无分隔符拼接会让 "ab"+"c" 与 "a"+"bc" 同指纹 → 误判常驻实例可复用
        let ab_c = vec![mock_node("ab", "x.example.com"), mock_node("c", "y.example.com")];
        let a_bc = vec![mock_node("a", "x.example.com"), mock_node("bc", "y.example.com")];
        assert_ne!(node_fingerprint(&ab_c), node_fingerprint(&a_bc));
    }

    #[test]
    fn test_config_paths_are_per_segment() {
        // 常驻探测面与短命吞吐测速必须写不同文件，否则互相覆盖节点集
        let probe = test_config_path_for(PROBE_PLANE_PORT_BASE);
        let tp = test_config_path_for(THROUGHPUT_PORT_BASE);
        assert_ne!(probe, tp);
        assert_eq!(test_config_path(), tp, "默认路径应指向吞吐测速段");
    }

    #[test]
    fn batch_plan_splits_by_32() {
        assert_eq!(plan_batches(0, 32), Vec::<Vec<usize>>::new());
        assert_eq!(plan_batches(5, 32), vec![vec![0, 1, 2, 3, 4]]);
        let plan = plan_batches(70, 32);
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0].len(), 32);
        assert_eq!(plan[1].len(), 32);
        assert_eq!(plan[2].len(), 6);
        // 全量覆盖且有序
        let flat: Vec<usize> = plan.concat();
        assert_eq!(flat, (0..70).collect::<Vec<usize>>());
        // batch_size=0 防御性回退为 1
        assert_eq!(plan_batches(2, 0), vec![vec![0], vec![1]]);
    }

    #[test]
    fn config_structure_maps_ports_to_nodes() {
        let nodes: Vec<_> = (0..3)
            .map(|i| mock_node(&format!("节点{i}"), &format!("srv{i}.example.com")))
            .collect();
        let cfg = build_test_config(&nodes, 40040, "", "").unwrap();

        let inbounds = cfg["inbounds"].as_array().unwrap();
        assert_eq!(inbounds.len(), 3);
        assert_eq!(inbounds[0]["listen_port"], json!(40040));
        assert_eq!(inbounds[2]["listen_port"], json!(40042));
        assert_eq!(inbounds[0]["tag"], json!("t-in-0"));

        let outbounds = cfg["outbounds"].as_array().unwrap();
        // N 节点 + direct 兜底
        assert_eq!(outbounds.len(), 4);
        assert_eq!(outbounds[0]["tag"], json!("t-node-0"));
        assert_eq!(outbounds[3]["tag"], json!("direct"));
        // raw_json 完整保留（server 字段透传）
        assert_eq!(outbounds[1]["server"], json!("srv1.example.com"));

        let rules = cfg["route"]["rules"].as_array().unwrap();
        assert_eq!(rules.len(), 3);
        assert_eq!(rules[1]["inbound"], json!(["t-in-1"]));
        assert_eq!(rules[1]["outbound"], json!("t-node-1"));

        // 1.14 强制项：server 为域名的出站若无 domain_resolver 即 FATAL。
        // 每个出站自带解析器，route 上不再有 default_domain_resolver
        // （留着它会让出站解析绕过 dns.rules）。
        assert!(cfg["route"].get("default_domain_resolver").is_none());
        // 2026-10-20 修复：节点出站解析器补 canonical bootstrap（含防负缓存设置，与主实例同链），
        // 不再一律覆盖为 local——两者会落到不同入口 IP。
        let expected_resolver = crate::core::config_builder::canonical_node_domain_resolver();
        assert_eq!(outbounds[0]["domain_resolver"], expected_resolver);
        assert_eq!(
            outbounds[0]["connect_timeout"],
            json!(crate::core::config_builder::DEFAULT_NODE_CONNECT_TIMEOUT)
        );
        assert_eq!(outbounds[3]["domain_resolver"], json!("local"));
        let dns_servers = cfg["dns"]["servers"].as_array().unwrap();
        assert_eq!(dns_servers[0]["tag"], json!("bootstrap"));
        assert_eq!(dns_servers[1]["tag"], json!("bootstrap-backup"));
        assert_eq!(dns_servers[2]["tag"], json!("local"));
        assert_eq!(
            cfg["dns"]["strategy"],
            json!("ipv4_only"),
            "探测面应与主实例默认策略一致，避免无谓的 AAAA 并发解析拖累 DoH"
        );
        // 测试配置不启控制面/缓存（与主实例隔离）
        assert!(cfg.get("experimental").is_none());
    }

    #[test]
    fn test_config_resolution_chain_matches_main_instance() {
        // 2026-10-20 实录回归钉子：test-core 曾把出站解析统一覆盖为 local，
        // 与主实例（bootstrap DoH）落到不同入口 IP——某订阅域名 5 个 A 记录
        // 分列 5 国 Oracle 机房，local 答案（米兰）与 bootstrap 答案（新加坡）
        // 路由质量差 18 倍：App 测速 261.4KB/s vs fast.com 37Mbps。
        // 现在三条全部钉住：出站补 bootstrap、dns 三服务器身份齐全、
        // 节点域名链带 local 逃生门（双 DoH 负答场景）。
        let nodes = vec![
            mock_node("n1", "aaa.zf-fast.9999231.xyz"),
            mock_node("n2", "bbb.zf-fast.9999231.xyz"),
        ];
        let cfg = build_test_config(&nodes, 40040, "", "").unwrap();

        // 出站解析器 = canonical bootstrap（统一覆盖订阅自带解析器）
        let expected_resolver = crate::core::config_builder::canonical_node_domain_resolver();
        let outbounds = cfg["outbounds"].as_array().unwrap();
        assert_eq!(outbounds[0]["domain_resolver"], expected_resolver);
        assert_eq!(outbounds[1]["domain_resolver"], expected_resolver);
        // direct 兜底仍走系统 local（与主实例 direct 出站同语义）
        assert_eq!(outbounds[2]["domain_resolver"], json!("local"));

        // dns 服务器身份与主实例一致，默认两家 HTTPS 上游
        let servers = cfg["dns"]["servers"].as_array().unwrap();
        assert_eq!(servers[0]["tag"], json!("bootstrap"));
        assert_eq!(servers[0]["server"], json!("223.5.5.5"));
        assert_eq!(servers[0]["type"], json!("https"));
        assert_eq!(servers[1]["tag"], json!("bootstrap-backup"));
        assert_eq!(servers[1]["server"], json!("doh.pub"));
        assert_eq!(servers[1]["type"], json!("https"));
        assert_eq!(servers[1]["domain_resolver"], "local");
        assert_eq!(servers[2]["tag"], json!("local"));

        // 节点域名主备对冲链必须存在且带 local 逃生门
        let dns_rules = cfg["dns"]["rules"].as_array().unwrap();
        let has_evaluate = dns_rules.iter().any(|r| {
            r.get("domain")
                .and_then(|d| d.as_array())
                .map(|a| a.iter().any(|x| x == "aaa.zf-fast.9999231.xyz"))
                .unwrap_or(false)
                && r.get("action").and_then(|a| a.as_str()) == Some("evaluate")
                && r.get("server").and_then(|s| s.as_str()) == Some("bootstrap")
        });
        assert!(has_evaluate, "节点域名必须 evaluate→bootstrap（与主实例同链）");
        let has_local_escape = dns_rules.iter().any(|r| {
            r.get("match_response") == Some(&json!(true))
                && r.get("response_rcode").and_then(|s| s.as_str()) == Some("NXDOMAIN")
                && r.get("action").and_then(|a| a.as_str()) == Some("route")
                && r.get("server").and_then(|s| s.as_str()) == Some("local")
        });
        assert!(
            has_local_escape,
            "双 DoH 负答必须回退 local（运营商递归逃生门，2026-10-20 分裂事故同源）"
        );

        // 主根域通配链同样注入（机场轮换出新子域、尚未进订阅快照的场景）
        let has_suffix = dns_rules.iter().any(|r| {
            r.get("domain_suffix")
                .and_then(|d| d.as_array())
                .map(|a| a.iter().any(|x| x == "9999231.xyz"))
                .unwrap_or(false)
        });
        assert!(has_suffix, "主根域通配链必须注入");
    }

    #[test]
    fn test_config_custom_bootstrap_doh_passes_through() {
        // 用户在设置页自定义 DoH 地址时，test-core 必须用同款（防两路径漂移）
        let nodes = vec![mock_node("n1", "srv.example.com")];
        let cfg = build_test_config(&nodes, 40040, "dns.alidns.com", "doh.pub").unwrap();
        let servers = cfg["dns"]["servers"].as_array().unwrap();
        assert_eq!(servers[0]["server"], json!("dns.alidns.com"));
        // server 为域名时按 1.14 强制要求补 domain_resolver（防解析环）
        assert_eq!(servers[0]["domain_resolver"], json!("local"));
        assert_eq!(servers[1]["server"], json!("doh.pub"));
    }

    #[test]
    fn test_config_dns_scheme_prefix_maps_type() {
        // 2026-12-10：设置页支持 udp:// / https:// 前缀显式指定承载；缺省仍 https（兼容存量）
        let nodes = vec![mock_node("n1", "srv.example.com")];
        let cfg = build_test_config(&nodes, 40041, "udp://119.29.29.29", "").unwrap();
        let servers = cfg["dns"]["servers"].as_array().unwrap();
        assert_eq!(servers[0]["type"], json!("udp"));
        assert_eq!(servers[0]["server"], json!("119.29.29.29"));
        // 空输入回退默认 DoH，显式 UDP 仍按原值使用。
        assert_eq!(servers[1]["type"], json!("https"));
        assert_eq!(servers[1]["server"], json!("doh.pub"));
        let cfg = build_test_config(&nodes, 40041, "", "udp://114.114.114.114").unwrap();
        assert_eq!(cfg["dns"]["servers"][1]["type"], "udp");
        assert_eq!(cfg["dns"]["servers"][1]["server"], "114.114.114.114");
        // 显式 https 前缀同样可用
        let cfg = build_test_config(&nodes, 40042, "", "https://doh.pub").unwrap();
        let servers = cfg["dns"]["servers"].as_array().unwrap();
        assert_eq!(servers[1]["type"], json!("https"));
        assert_eq!(servers[1]["server"], json!("doh.pub"));
    }

    #[test]
    fn test_remote_doh_strips_any_scheme_prefix() {
        // 远端 DoH 固定 https 承载（经代理的加密解析）：用户在远端字段误填
        // udp:// / tls:// 时必须降级为 https host，而不是把 scheme 写进
        // server 字段——那会让 sing-box 拒载整份配置（内核起不来）
        for input in [
            "udp://119.29.29.29",
            "tls://dns.google",
            "https://dns.google/dns-query",
            "http://1.1.1.1",
            "quic://223.5.5.5",
        ] {
            let obj = crate::core::config_builder::canonical_remote_doh_server_value(input, None);
            assert_eq!(obj["type"], json!("https"), "输入 {input} 的承载应固定为 https");
            assert!(
                !obj["server"].as_str().unwrap().contains("://"),
                "输入 {input} 的 server 字段残留了 scheme"
            );
        }
        let obj = crate::core::config_builder::canonical_remote_doh_server_value(
            "udp://119.29.29.29",
            Some("proxy"),
        );
        assert_eq!(obj["server"], json!("119.29.29.29"));
        assert_eq!(obj["detour"], json!("proxy"));
    }
    #[test]
    fn test_config_uses_same_resolver_as_main() {
        // 订阅自带解析器也必须与主实例采用同一策略
        let mut node = mock_node("n1", "srv.example.com");
        node.raw_json["domain_resolver"] = json!("local");
        let cfg = build_test_config(&[node], 40040, "", "").unwrap();
        let outbounds = cfg["outbounds"].as_array().unwrap();
        assert_eq!(
            outbounds[0]["domain_resolver"],
            crate::core::config_builder::canonical_node_domain_resolver()
        );
    }

    #[test]
    fn test_config_empty_and_ip_servers_skip_domain_chain() {
        // server 为 IP 字面量或缺失时不注入域名链（无域名可解析），
        // 但 bootstrap 服务器与节点出站解析器仍须就位（其它节点可能是域名）
        let mut ip_node = mock_node("ip1", "1.2.3.4");
        ip_node.server = Some("1.2.3.4".to_string());
        let cfg = build_test_config(&[ip_node], 40040, "", "").unwrap();
        assert_eq!(
            cfg["outbounds"][0]["domain_resolver"],
            crate::core::config_builder::canonical_node_domain_resolver()
        );
        let dns_rules = cfg["dns"]["rules"].as_array().unwrap();
        // 仅剩 clash_mode 基础规则（无 evaluate 链）
        assert!(dns_rules
            .iter()
            .all(|r| r.get("action").and_then(|a| a.as_str()) != Some("evaluate")));
    }

    #[test]
    fn tag_prefix_isolation_from_main_config() {
        // 主配置 tag 空间隔离：即使节点原名撞主组名（proxy/auto 等）也不冲突
        let nodes = vec![
            mock_node("proxy", "a.example.com"),
            mock_node("auto", "b.example.com"),
        ];
        let cfg = build_test_config(&nodes, 40040, "", "").unwrap();
        let outbounds = cfg["outbounds"].as_array().unwrap();
        assert_eq!(outbounds[0]["tag"], json!("t-node-0"));
        assert_eq!(outbounds[1]["tag"], json!("t-node-1"));
        assert!(outbounds.iter().all(|o| o["tag"].as_str().unwrap().starts_with("t-")
            || o["tag"] == json!("direct")));
    }

    #[test]
    fn port_conflict_detection() {
        // 预检函数语义：占用任一端口返回 false（本测试用已占用端口 1）
        // 端口 1 通常需要 root，macOS/Linux 上 bind 失败即占用语义成立；
        // 若环境允许绑定（罕见），跳过断言不误报
        if let Err(_) = std::net::TcpListener::bind(("127.0.0.1", 1)) {
            assert!(port_conflict(1, 2).is_some());
        }
        // 高位无冲突区间应整段可用（40040+ 常规空闲）
        if std::net::TcpListener::bind(("127.0.0.1", 49999)).is_ok() {
            assert!(port_conflict(49999, 2).is_none());
        }
    }

    #[test]
    fn port_probe_names_the_conflicting_port() {
        // 预检必须报出「哪个端口、什么 OS 错误」：旧实现只回 bool，上层把任何
        // bind 失败一概说成「测试端口被占用」，真凶（权限/fd/别的监听者）看不出来
        let held = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = held.local_addr().unwrap().port();
        let (reported, err) = port_conflict(port, 3).expect("被占用的端口必须报冲突");
        assert_eq!(reported, port);
        assert!(
            !err.to_string().is_empty(),
            "错误必须带出去，不能退化成布尔值"
        );
        drop(held);
        assert!(port_conflict(port, 1).is_none(), "释放后应立即可用");
    }

    /// 游离清理必须跳过**在册 pid**——这是启动窗口误杀（TD-06）的判据
    ///
    /// 2026-10-17 事故：探测面自愈与批量测速并发时，一方的 `spawn()` 开头的
    /// 游离清理把另一方**正在启动**（pid 尚未登记）的实例当孤儿杀掉。修法是把
    /// 登记挪到就绪等待之前，但拿真实内核验证会杀掉本机正在运行的应用实例。
    ///
    /// 这里改用假进程：`exec -a` 把 argv[0] 伪装成含 `sing-box` 与
    /// `<配置目录>/config_test_<唯一标记>` 的命令行，于是 `pgrep -f sing-box`
    /// 与 `cmd_match` 两级判据全程为真，而被杀对象只是我们自己造的进程。
    /// 标记带唯一后缀，真实测试内核（命令行是 `config_test_<端口>.json`）
    /// 永远不命中，不会被误伤。
    ///
    /// 正对照（未登记 → 确实被杀）先行：若标记根本匹配不上，用例会空跑通过。
    #[cfg(unix)]
    #[tokio::test]
    async fn foreign_core_reaper_spares_registered_pids_only() {
        use std::time::Duration;

        let prefix = format!("{}/config_test_", crate::get_config_dir().to_string_lossy());
        let uniq = std::process::id();

        // 假内核：sleep 300 伪装成引用测试配置的内核进程
        async fn spawn_fake(prefix: &str, tag: &str) -> tokio::process::Child {
            let argv0 = format!("sing-box-{}{}", prefix, tag);
            let child = tokio::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("exec -a '{}' /bin/sleep 300", argv0))
                .spawn()
                .expect("假内核拉起失败");
            // argv[0] 改写后 pgrep 需要一点时间才看得到
            tokio::time::sleep(Duration::from_millis(300)).await;
            child
        }

        // ---- 正对照：未登记 → 被清理 ----
        let mut doomed = spawn_fake(&prefix, &format!("DOOMED-{}", uniq)).await;
        let n = crate::core::sidecar::reap_foreign_cores(
            &format!("{}DOOMED-{}", prefix, uniq),
            None,
        )
        .await;
        assert_eq!(n, 1, "未登记且命令行命中假标记的进程必须被清理，否则本用例什么都没验证");
        tokio::time::timeout(Duration::from_secs(4), doomed.wait())
            .await
            .expect("正对照：进程应已被终止")
            .expect("等待子进程退出失败");

        // ---- 反例：已登记 → 跳过（等同启动窗口内那个还没走完就绪等待的实例）----
        let mut spared = spawn_fake(&prefix, &format!("SPARED-{}", uniq)).await;
        let spared_pid = spared.id().expect("假内核应有 pid");
        // 走真实入口：模拟 spawn() 里「pid 登记早于就绪等待」这一步
        register_live_pid(Some(spared_pid));
        assert!(is_live_managed_pid(spared_pid), "登记后应被识别为本进程在册内核");

        let n = crate::core::sidecar::reap_foreign_cores(
            &format!("{}SPARED-{}", prefix, uniq),
            None,
        )
        .await;
        assert_eq!(n, 0, "在册 pid 不得被游离清理杀掉");
        // 再确认它真的还活着（不是只数了返回值）
        let alive = tokio::process::Command::new("kill")
            .args(["-0", &spared_pid.to_string()])
            .output()
            .await
            .map(|o| o.status.success())
            .unwrap_or(false);
        assert!(alive, "被跳过的进程应仍在运行");

        // 收尾：注销并亲自终止，不给本机留孤儿
        unregister_live_pid(Some(spared_pid));
        assert!(!is_live_managed_pid(spared_pid), "注销后不应再被识别为在册");
        let _ = spared.kill().await;
    }

    /// 映射必须与「内核实际按哪份顺序拉起」严格同序
    ///
    /// 钉住两条旧判据（只看首节点端口）漏掉的分叉：顺序变化、集合变化而首节点
    /// 不变。错位不报错，只是数字来自别的节点。
    #[tokio::test]
    async fn sync_from_follows_reorder_membership_and_base_drift() {
        let a = mock_node("HK-01", "a.example.com");
        let b = mock_node("JP-01", "b.example.com");
        let c = mock_node("US-01", "c.example.com");
        let ports = PlanePorts::default();

        assert!(
            ports.sync_from(&[a.clone(), b.clone(), c.clone()], 40040).await,
            "首次建表必须写入"
        );
        let epoch = ports.epoch();
        assert!(
            !ports.sync_from(&[a.clone(), b.clone(), c.clone()], 40040).await,
            "同序同内容不得推进世代——否则每秒一次的 ensure 会让在飞任务全部误判过期"
        );
        assert_eq!(ports.epoch(), epoch);

        // 换序 → 对应关系变了
        assert!(ports.sync_from(&[c.clone(), a.clone(), b.clone()], 40040).await);
        assert_eq!(ports.resolve("US-01").await.map(|(p, _)| p), Some(40040));
        assert_eq!(ports.resolve("HK-01").await.map(|(p, _)| p), Some(40041));

        // 集合变了但首节点没变：旧 needs_rebuild 判不出（首节点端口仍是 base）
        assert!(
            ports.sync_from(&[c.clone(), a.clone()], 40040).await,
            "删掉末尾节点必须重建"
        );
        assert!(
            ports.resolve("JP-01").await.is_none(),
            "被删节点不得仍能解析出端口（那端口现在属于别人）"
        );

        // 基址漂移 → 全表重建
        assert!(ports.sync_from(&[c.clone(), a.clone()], 41040).await);
        assert_eq!(ports.resolve("US-01").await.map(|(p, _)| p), Some(41040));
    }

    /// 世代过期只重试一次；未过期不得重试；节点消失要返回 None 而非"失败"
    #[tokio::test]
    async fn with_fresh_port_retries_only_on_epoch_change() {
        use std::sync::atomic::Ordering;
        let a = mock_node("HK-01", "a.example.com");
        let ports = PlanePorts::default();
        ports.sync_from(&[a.clone()], 40040).await;

        // ① 世代未变的失败 = 节点自己的失败，只测一次
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c1 = calls.clone();
        let r: Result<(), &str> = ports
            .with_fresh_port("HK-01", move |_p| {
                let calls = c1.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Err("节点不可达")
                }
            })
            .await
            .expect("节点在册");
        assert!(r.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1, "世代没变不该重测第二遍");

        // ② 测量期间平面重建 → 按新映射重试一次，且第二遍用的是新端口
        let seen: std::sync::Arc<std::sync::Mutex<Vec<u16>>> = std::sync::Arc::default();
        let p2 = ports.clone();
        let s2 = seen.clone();
        let node = a.clone();
        let out: Result<(), &str> = ports
            .with_fresh_port("HK-01", move |port| {
                let p2 = p2.clone();
                let seen = s2.clone();
                let node = node.clone();
                async move {
                    seen.lock().unwrap().push(port);
                    if port == 40040 {
                        // 模拟重建：新基址、新世代
                        p2.sync_from(&[node], 40100).await;
                        return Err("打到旧端口");
                    }
                    Ok(())
                }
            })
            .await
            .expect("重试时节点仍在映射里");
        assert!(out.is_ok(), "过期后按新映射重试应成功");
        assert_eq!(*seen.lock().unwrap(), vec![40040, 40100]);

        // ③ 重试时节点已被删除 → None，由调用方按「没测」处理，不得记成节点失败
        let empty = PlanePorts::default();
        empty.sync_from(&[a.clone()], 40040).await;
        let p3 = empty.clone();
        let res: Option<Result<(), &str>> = empty
            .with_fresh_port("HK-01", move |_port| {
                let p3 = p3.clone();
                async move {
                    p3.set_ports(Default::default()).await; // 清空 → 世代推进、节点消失
                    Err::<(), &str>("stale")
                }
            })
            .await;
        assert!(res.is_none(), "节点已从映射消失必须返回 None");
    }
}
