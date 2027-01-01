/// 探测调度 —— 节点延迟的唯一真相源
/// 作者: TanXiang
///
/// # 为什么存在
///
/// 旧架构把「探测一个节点」建模成「组的行为」：每个 urltest 组按自己的 interval
/// 无条件重测全部成员。组之间成员重叠时，同一节点被重复测量 N 次——实测 370 节点
/// 订阅下 8 个 urltest 组每轮发出 805 次探测（唯一节点仅 370，冗余 54%），且全部
/// `interval: 180s` 相等 → 每 180s 一次探测脉冲。
///
/// 脉冲的代价不是带宽而是**排队**：探测与用户流量共用主实例的出站连接资源，
/// 805 次探测挤在瞬间完成时，用户真实请求排在后面，实测 singbox.log 出现 338 次
/// `outbound/urltest[auto]: failed to create session: context deadline exceeded`，
/// 每次 15.2s（github.com / bing.com / googleusercontent 等真实域名）。
///
/// # 本模块的解法
///
/// 1. **测量面与数据面分离**：探测全部走常驻 test-core（独立进程、独立端口段
///    40040+），主实例只服务用户流量。实测 64 并发探测期间主实例 mixed 端口
///    响应 112ms。
/// 2. **单次测量，多处消费**：节点表是唯一真相，组只是视图。
/// 3. **探测频率与决策价值成正比**：分层间隔 + 指数退避 + 哈希抖动。
///
/// # 分层间隔
///
/// | 层 | 定义 | 间隔 |
/// |---|---|---|
/// | Active | 当前选中 / pinned / top-N | 60s |
/// | Standby | 健康备用 | 120s（`standby_interval_ms`，auto 组 interval 可覆盖）|
/// | Cooling | 连续失败 | 30s→5m→30m→1h |
///
/// 370 节点全部按 180s 探测 = 每小时 7400 次测量，来服务「用户每小时 1 次
/// 选点」——200 倍过采样。分层后稳态约 60 次/分，且从脉冲变为细流。
pub mod quality;
pub mod table;
pub mod scheduler;
pub mod selector;
pub mod guard;
pub mod load_balance;
pub mod ws_diag;

pub use guard::{ActiveHealthGuard, GuardOutcome, GuardStatus, HealthGuardConfig};
pub use load_balance::{LoadBalanceConfig, LoadBalanceManager};
pub use scheduler::ProbeScheduler;
pub use selector::{AutoSelector, Decision, SelectorConfig};
pub use table::{AdaptiveTimeout, FailureClass, NodeProbe, ProbeTable, ProbeTier};

/// 轻平面探测、健康守卫与吞吐连通性预检默认目标：
/// 使用 HTTPS 204（与 sing-box urltest 默认一致），覆盖完整 TLS 握手，防止仅 TCP/HTTP 假活节点混入候选池。
pub const ALTERNATE_PROBE_URL: &str = "https://cp.cloudflare.com/generate_204";
pub const DEFAULT_PROBE_URL: &str = "https://www.gstatic.com/generate_204";

/// Standby 默认后台探测周期（5 分钟）
pub const DEFAULT_STANDBY_INTERVAL_MS: i64 = 300_000;

/// 按 Standby 探测周期计算节点表与选点器的健康新鲜度上限：
/// 至少保留「1 个完整 Standby 周期 + 180s 宽限」（最低 240s），避免备用节点在等待下轮探测期间过期引发「无健康候选」。
pub const fn effective_fresh_ms(standby_interval_ms: i64) -> i64 {
    let min_fresh = 240_000;
    let padded = standby_interval_ms.saturating_add(180_000);
    if padded > min_fresh {
        padded
    } else {
        min_fresh
    }
}

/// 判断顶层代理目标是否需维持常驻探测面
pub(crate) fn is_auto_probe_target(now: &str) -> bool {
    now == "auto" || now.ends_with("-auto") || now == "balance" || now.starts_with("custom-")
}

use tauri::{Emitter, Manager};

/// 探测结果事件名（前端实时刷新延迟列表）
pub const PROBE_PROGRESS_EVENT: &str = "probe-progress";

/// 后台自动探测 / 健康守卫延迟增量同步事件名（静默刷新前端 latencyMap，不触发批量进度条）
pub const PROBE_LATENCY_SYNC_EVENT: &str = "probe-latency-sync";

/// 后端延迟增量同步回调类型（nodeTag -> ms，0 表示超时/失败）
pub type LatencySyncListener =
    std::sync::Arc<dyn Fn(std::collections::HashMap<String, u32>) + Send + Sync>;

/// 向前端推送后端延迟表的增量变化（由调度器与健康守卫共用）
pub(crate) fn emit_probe_latency_sync(
    app: &tauri::AppHandle,
    updates: std::collections::HashMap<String, u32>,
) {
    if updates.is_empty() {
        return;
    }
    let _ = app.emit(PROBE_LATENCY_SYNC_EVENT, updates);
}

/// 健康守卫句柄槽（managed state）：Exit 停止、ensure_pipeline 补建
#[derive(Default)]
pub struct GuardSlot(pub std::sync::Mutex<Option<std::sync::Arc<ActiveHealthGuard>>>);

/// 负载均衡管理器句柄槽（managed state）：配置热更新、Exit 停止
#[derive(Default)]
pub struct LbSlot(pub std::sync::Mutex<Option<std::sync::Arc<LoadBalanceManager>>>);

/// selector 轮换期间的 **Full** 挂起句柄（吞吐降级测速 / 解锁降级共用）
///
/// 轮换改的是用户真实出口，必须连健康守卫一起挡：守卫每秒测当前选择，对它
/// 刚被临时选中的坏节点测失败会触发伪故障转移；自动优选也会把正在测的节点
/// 切走，结果张冠李戴。
///
/// 返回的是 RAII 句柄，**不提供布尔版**：布尔接口需要调用方自己保证每个提前
/// return / panic 路径都写回 false，漏一次就等于优选与守卫永久停摆。句柄 drop
/// 即解除，函数签名本身就是提醒。探测管线未建时返回空句柄（无对象可挂起）。
pub async fn full_suspend(app: &tauri::AppHandle) -> scheduler::SuspendHandle {
    match app.try_state::<std::sync::Arc<ProbeScheduler>>() {
        Some(sch) => sch
            .acquire_suspend(selector::Suspend::Full)
            .await,
        None => scheduler::SuspendHandle::unheld(),
    }
}

/// 独立平面（轻/重平面）批量任务期间的 **Switching** 挂起句柄
///
/// 仅暂停常规自动优选（避免批量任务引起的延迟样本波动触发无意义切换），
/// **不挡健康守卫与紧急故障转移**：若用户主出口节点真死，守卫仍可立即切走。
pub async fn switching_suspend(app: &tauri::AppHandle) -> scheduler::SuspendHandle {
    match app.try_state::<std::sync::Arc<ProbeScheduler>>() {
        Some(sch) => sch
            .acquire_suspend(selector::Suspend::Switching)
            .await,
        None => scheduler::SuspendHandle::unheld(),
    }
}

/// 用户手选节点通知：通知 selector 记录 pin，并通知 guard 复位连续失败与窗口，
/// 避免旧节点的连续失败污染新手选节点
pub async fn notify_user_selection(app: &tauri::AppHandle, group_tag: &str, node_tag: &str) {
    if let Some(sch) = app
        .try_state::<std::sync::Arc<scheduler::ProbeScheduler>>()
        .map(|s| s.inner().clone())
    {
        sch.notify_user_selection(group_tag, node_tag).await;
    }
    if let Some(slot) = app.try_state::<GuardSlot>() {
        if let Some(guard) = slot.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            guard.reset_observation();
        }
    }
}

/// 投递一次探测面刷新（fire-and-forget；`ensure_pipeline` 幂等且有入口锁）
///
/// 订阅切换/内核拉起等「节点集或配置刚变化」的路径统一调这里。探测面（轻平面）
/// 是独立 test-core 进程，主内核停着也能刷新；任何一路漏投递，平面就会留旧快照，
/// 与内核 tag 零交集后批量测延迟/解锁整批秒败（2026-10-23 17:47 实录）。
pub fn spawn_pipeline_refresh(app: &tauri::AppHandle) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = ensure_pipeline(&handle, false).await {
            log::warn!("[probe] 探测面刷新失败（不影响代理可用性）: {}", e);
        }
    });
}

/// 投递一次探测管线生命周期协调（按需拉起或休眠）
pub fn spawn_probe_lifecycle_sync(app: &tauri::AppHandle) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        sync_probe_lifecycle(&handle).await;
    });
}

/// 端口覆盖缺口计数：请求 tag 里有多少不在平面映射中（批量入口预检的判据）
pub fn count_uncovered(
    ports: &std::collections::HashMap<String, u16>,
    tags: &[String],
) -> usize {
    tags.iter().filter(|t| !ports.contains_key(*t)).count()
}

/// 仅按需初始化/刷新轻平面（不启动后台轮询与守卫），供纯手动模式下临时测延迟/解锁使用
async fn ensure_plane_initialized(
    app: &tauri::AppHandle,
    sch: &ProbeScheduler,
) -> Result<(), crate::error::AppError> {
    let nodes = crate::commands::subscription::collect_active_outbounds()?;
    if nodes.is_empty() {
        return Err(crate::error::AppError::Validation(
            "当前无活跃订阅节点，无法初始化探测面".to_string(),
        ));
    }
    let _entry = pipeline_lock().lock().await;
    let restore = !HISTORY_RESTORED.swap(true, std::sync::atomic::Ordering::SeqCst);
    let settings = crate::commands::settings::settings_get_internal(app);
    let (probe_cfg, _) = pipeline_configs_from_settings(&settings);
    sch.update_config(probe_cfg).await;
    sch.refresh(nodes, restore).await
}

/// 批量入口自愈：确保平面就绪**且端口映射覆盖请求的 tag 集**
///
/// `ensure_plane` 的「就绪」只代表进程活着 + 内存里有快照，快照可能停在旧订阅
/// 上（排他切换时内核未运行、刷新投递失败等）或尚未初始化（纯手动模式启动即休眠）。
/// 这里做一层按需自愈兜底：先尝试 `ensure_plane`，若尚未初始化或请求 tag 有缺口，
/// 则重读订阅按需刷新轻平面（不强行拉起后台轮询）再确认一次。刷新后仍缺的 tag
/// 属订阅池外/已下线，由调用方按各自语义处理（延迟批记失败、解锁批走 selector 降级）。
///
/// 返回 Err = 平面始终拉不起来（含刷新失败），调用方走整批降级/报错路径。
pub async fn ensure_plane_covering(
    app: &tauri::AppHandle,
    tags: &[String],
) -> Result<scheduler::ProbePlane, crate::error::AppError> {
    let Some(sch) = app
        .try_state::<std::sync::Arc<ProbeScheduler>>()
        .map(|s| s.inner().clone())
    else {
        return Err(crate::error::AppError::Sidecar(
            "探测管线未初始化（无调度器状态）".to_string(),
        ));
    };
    // 快照漂移检测必须排在 `ensure_plane` 之前：`ensure_plane` 只认内存里的
    // `last_nodes`，快照陈旧时它会复用「进程活着但配置过期」的内核并返回 Ok，
    // 后面的 tag 覆盖检查也同样发现不了（节点名没变）。
    if plane_snapshot_drifted(&sch).await {
        log::warn!(
            "[probe] 探测面快照与当前订阅节点指纹不一致（节点地址/端口/密码已变更），重建轻平面"
        );
        if let Err(e) = ensure_plane_initialized(app, &sch).await {
            log::warn!("[probe] 按指纹漂移重建轻平面失败（回退原路径）: {}", e);
        }
    }
    if let Err(e) = sch.ensure_plane().await {
        log::info!("[probe] 探测面未就绪（{}），按需初始化轻平面...", e);
        ensure_plane_initialized(app, &sch).await?;
        sch.ensure_plane().await?;
    }
    let missing = count_uncovered(&sch.plane().ports_snapshot().await, tags);
    if missing == 0 {
        return Ok(sch.plane());
    }
    log::warn!(
        "[probe] 平面快照疑似过期：{} 个请求 tag 不在端口映射（共 {} 个），按需刷新探测面后重试",
        missing,
        tags.len()
    );
    ensure_plane_initialized(app, &sch).await?;
    sch.ensure_plane().await?;
    let missing = count_uncovered(&sch.plane().ports_snapshot().await, tags);
    if missing > 0 {
        log::warn!(
            "[probe] 刷新后仍有 {} 个 tag 无专属端口（订阅池外/已下线，走各自失败或降级路径）",
            missing
        );
    }
    Ok(sch.plane())
}

/// 探测面内存快照是否已与当前订阅节点集漂移。
///
/// 判据用节点指纹（tag + 完整连接参数），而不是端口映射覆盖的 tag 集合：
/// 订阅商原地更换节点域名/端口/密码时节点名不变，覆盖判据 `missing == 0`
/// 会判定「无需刷新」，平面于是永久跑旧快照。
///
/// 2026-12-11 15:31 实录：机场把 315 个节点的域名从 `szf-0oko…`（已整片
/// NXDOMAIN）换成 `szf-1ebt…`，轻平面仍用 14:26 生成的死域名配置，单节点
/// 测延迟 0.03s 内 DNS 失败——前端把「立即失败」渲染成了「超时」。
///
/// 订阅原文读取失败或当前无活跃节点时返回 `false`，交给原有
/// `ensure_plane` 路径处理，不因一次读盘失败就打断测速。
async fn plane_snapshot_drifted(sch: &ProbeScheduler) -> bool {
    let Ok(nodes) = crate::commands::subscription::collect_active_outbounds() else {
        return false;
    };
    if nodes.is_empty() {
        return false;
    }
    let Some(fp) = sch.snapshot_fingerprint().await else {
        // 无快照：交给 ensure_plane 报「未就绪」走初始化路径，不在这里重复刷新
        return false;
    };
    fp != crate::core::test_core::node_fingerprint(&nodes)
}

/// 从「分组测速设置」推导探测调度与选点参数
///
/// `ConfigBuilder::probe_config()` 曾是死代码——GroupEditModal 保存的
/// interval/tolerance/url 对探测面与选点器完全无效（UI 有入口、后端不消费）。
/// 此处为唯一消费点：interval → 探测面 Standby 间隔；tolerance → 选点增益
/// 阈值（语义等价：「差多少才值得动」）；url → 探测目标。
pub fn pipeline_configs_from_settings(
    settings: &crate::commands::settings::AppSettings,
) -> (crate::probe::scheduler::ProbeConfig, crate::probe::selector::SelectorConfig) {
    let mut probe_cfg = crate::probe::scheduler::ProbeConfig::default();
    // 测量口径是平面级的：这个开关同时决定后台探测与手动批的第二次 RTT 是否
    // 复用预热连接。两者必须一致，否则是两种口径的测量，无法合流也不可比。
    probe_cfg.persistent_reuse = settings.latency_persistent_reuse;
    let mut sel_cfg = crate::probe::selector::SelectorConfig::default();
    if let Some(cfg) = settings.group_configs.get("auto") {
        if let Some(secs) = cfg.interval.filter(|s| *s > 0) {
            probe_cfg = probe_cfg.with_standby_interval_ms((secs.min(3600) * 1000) as i64);
        }
        if let Some(url) = cfg
            .url
            .as_deref()
            .map(str::trim)
            .filter(|u| u.starts_with("https://"))
        {
            probe_cfg.url = url.to_string();
        }
        if let Some(tol) = cfg.tolerance {
            sel_cfg.min_gain_ms = tol.clamp(1, 1000) as u16;
        }
    }
    // 收集所有启用且类型为 urltest 的自定义分组，纳入 AutoSelector 自动优选托管范围
    for rule in &settings.custom_group_rules {
        let enabled = rule
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let group_type = rule
            .get("group_type")
            .and_then(|v| v.as_str())
            .unwrap_or("virtual");
        let name = rule
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if enabled && group_type == "urltest" && !name.is_empty() {
            sel_cfg
                .auto_custom_groups
                .insert(format!("custom-{}", name));
        }
    }
    // 选点器新鲜度窗口必须始终跟随最终 Standby 间隔，防止备用节点过期；
    // 切换预检与健康守卫共用同一测试目标，保证冷/热路径测量口径可比
    sel_cfg.groups = settings.group_configs.clone();
    sel_cfg.fresh_ms = probe_cfg.fresh_ms;
    sel_cfg.probe_url = probe_cfg.url.clone();
    sel_cfg.close_connections_on_switch = settings.close_connections_on_switch;
    (probe_cfg, sel_cfg)
}

/// 收集被已启用分流规则（custom_rules / app_rules）引用的 urltest 自定义组列表（去重排序）。
/// 这些分组即使未被顶层 proxy 直接选中，也会在 AutoSelector 每轮复用的单次 /proxies 快照中自动优选。
pub fn collect_routing_auto_groups(
    auto_custom_groups: &std::collections::HashSet<String>,
    custom_rules: &[crate::commands::routing::CustomRuleItem],
    app_rules: &std::collections::HashMap<String, String>,
) -> Vec<String> {
    if auto_custom_groups.is_empty() {
        return Vec::new();
    }
    let mut matched = std::collections::BTreeSet::new();
    for rule in custom_rules {
        if rule.enabled && auto_custom_groups.contains(rule.outbound_tag.as_str()) {
            matched.insert(rule.outbound_tag.clone());
        }
    }
    for outbound in app_rules.values() {
        if auto_custom_groups.contains(outbound.as_str()) {
            matched.insert(outbound.clone());
        }
    }
    matched.into_iter().collect()
}

/// `ensure_pipeline` 入口锁
///
/// 启动 setup、订阅刷新、settings 保存三处并发调用会在同一瞬间都看见「选点器
/// 缺位」，各建一个 AutoSelector：后挂载的把先挂载的挤掉，而守卫槽里留的是
/// **被弃用的那个**——它的 switch_lock / 手选 pin / 挂起标志与真正在跑的选点器
/// 完全脱钩，手选保护与切换互斥同时失效。
static PIPELINE_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
/// 本进程首次建立非空探测管线时从 `stats.dat` 回填历史探测延迟（避免冷启动健康度归零），
/// 后续订阅刷新直接保留内存最新状态。
static HISTORY_RESTORED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn pipeline_lock() -> &'static tokio::sync::Mutex<()> {
    PIPELINE_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// 判断当前顶层选中的目标是否已在配置更新后失效或下线：
/// - 物理节点不在活跃节点集合中 → 已下线；
/// - 地区组（`*-auto`）或自定义真实策略组（`custom-*`）若提供当前内核代理映射且不再存在 → 已失效；
/// - 内置核心策略组（`auto`/`balance` 等）恒视为有效。
pub fn is_selected_proxy_target_offline(
    root_now: &str,
    valid_tags: &std::collections::HashSet<String>,
    existing_groups: Option<&std::collections::HashSet<String>>,
) -> bool {
    if !crate::commands::speedtest::is_builtin_or_special_group(root_now) {
        return !valid_tags.contains(root_now);
    }
    if root_now.starts_with("custom-") || root_now.ends_with("-auto") {
        if let Some(groups) = existing_groups {
            return !groups.contains(root_now);
        }
    }
    false
}

/// 判断当前顶层选中的节点是否已在订阅更新后下线（既不是系统策略组，也不在活跃节点列表中）
pub fn is_selected_node_offline(root_now: &str, valid_tags: &std::collections::HashSet<String>) -> bool {
    is_selected_proxy_target_offline(root_now, valid_tags, None)
}

/// 确保探测管线（表 refresh → 选点器 → 调度循环 → 健康守卫）完整就绪
///
/// **幂等**：已就绪的组件只做必要的 refresh/成员同步，缺失的组件按序补建。
/// 启动路径与订阅刷新路径共用。旧实现在「启动时 refresh 失败」后循环、
/// 选点器与守卫永不创建，而后续订阅刷新只调 refresh 补表——自动切换
/// 整场静默失效直到应用重启。
pub async fn ensure_pipeline(
    app: &tauri::AppHandle,
    restore_history: bool,
) -> Result<(), crate::error::AppError> {
    let mut sources = std::collections::HashMap::new();
    let (nodes, _) = crate::commands::subscription::collect_with_sources(None, &mut sources)?;
    if nodes.is_empty() {
        log::info!("[probe] 活跃节点为空，重置探测管线状态与停止常驻内核");
        if let Some(probe) = app.try_state::<std::sync::Arc<ProbeScheduler>>() {
            probe.inner().clear().await;
        }
        return Ok(());
    }
    let node_tags: std::collections::HashSet<String> =
        nodes.iter().map(|n| n.tag.clone()).collect();
    let _entry = pipeline_lock().lock().await;
    let restore = restore_history
        || !HISTORY_RESTORED.swap(true, std::sync::atomic::Ordering::SeqCst);
    let probe = app.state::<std::sync::Arc<ProbeScheduler>>().inner().clone();
    {
        let sync_app = app.clone();
        probe.set_latency_sync_listener(move |updates| {
            emit_probe_latency_sync(&sync_app, updates);
        });
    }
    let settings = crate::commands::settings::settings_get_internal(app);
    let (probe_cfg, mut sel_cfg) = pipeline_configs_from_settings(&settings);
    let custom_rules = crate::commands::routing::load_custom_rules_internal();
    let app_rules = crate::commands::routing::load_app_rules_internal();
    sel_cfg.routing_auto_groups =
        collect_routing_auto_groups(&sel_cfg.auto_custom_groups, &custom_rules, &app_rules);

    let probe_url = probe_cfg.url.clone();
    probe.update_config(probe_cfg).await;
    probe.refresh(nodes, restore).await?;
    {
        let table = probe.table();
        let mut t = table.write().await;
        t.profile = settings.routing_profile;
        for (tag, source) in sources {
            if let Some(n) = t.get_mut(&tag) { n.evidence.source = Some(source); }
        }
    }

    // 选点器：缺位则补建，已存在则同步参数。两条路径都要走到守卫补建，
    // 旧实现在「已挂载」分支直接 return，守卫只在选点器新建那一路才存在。
    let sel: Option<std::sync::Arc<AutoSelector>> = if probe.has_selector().await {
        let existing = probe.selector_arc().await;
        // 已挂载：同步选点参数（tolerance 变化即时生效）；成员 refresh 内已同步
        if let Some(s) = existing.as_ref() {
            s.update_config(sel_cfg).await;
        }
        existing
    } else {
        // auto 已是 selector，「选谁」由 AutoSelector 依据节点表经 ClashAPI
        // 下发。此时 auto 已持有内核从 cache 恢复的上次选择，
        // 即「网络先可用，优选后收敛」。
        let new_sel = std::sync::Arc::new(
            AutoSelector::new(sel_cfg, probe.table()).with_plane(probe.plane()),
        );
        probe.attach_selector(new_sel.clone()).await;
        // 首建补成员：refresh 内的 set_members 在选点器尚不存在时被跳过，
        // 若不在此处从节点表回填，新选择器的成员列表永远为空 → run_once
        // 恒 Hold → 守卫“已失效但无健康候选”（2026-10-17 实录：用户卡在
        // 坏节点上无法自动切换，健康度明明有 24/27）。订阅刷新路径的后续
        // refresh 会用新成员覆盖，此处只需保证首建即有成员。
        let initial_members: Vec<String> = probe
            .table()
            .read()
            .await
            .snapshot()
            .into_iter()
            .map(|r| r.node_tag)
            .collect();
        new_sel.set_members(initial_members).await;
        Some(new_sel)
    };
    // 主动防御：检查顶层 proxy 组当前选中项是否已被物理删除（包括已被删除/清空的地区组与 custom-* 组）
    let clash_client = crate::core::clash_api::ClashApiClient::default();
    let ticket = clash_client.ticket();
    if let Ok(proxies_data) = clash_client.get_proxies().await {
        if let Some(proxies_map) = proxies_data.get("proxies").and_then(|p| p.as_object()) {
            if let Some(selector) = sel.as_ref() {
                let cfg = selector.config().await;
                let active: std::collections::HashSet<_> = std::iter::once(&cfg.root_group)
                    .chain(cfg.routing_auto_groups.iter())
                    .filter_map(|tag| {
                        crate::core::clash_api::resolve_path_from_snapshot(
                            &proxies_data["proxies"],
                            tag,
                            8,
                        )
                    })
                    .filter(|p| p.is_proxy_leaf())
                    .map(|p| p.leaf)
                    .collect();
                let table = probe.table();
                let mut t = table.write().await;
                let now = chrono::Utc::now().timestamp_millis();
                t.reconcile_active(&active, now);
                if restore {
                    let ranked = t.ranked_scored(
                        &node_tags.iter().cloned().collect::<Vec<_>>(),
                        now,
                        cfg.fresh_ms * 10,
                    );
                    for tag in &active {
                        if let Some(name) = t.candidates(&ranked, tag, true, now, 1).pop() {
                            if let Some(n) = t.get_mut(&name) {
                                n.next_due_at = now.saturating_sub(1);
                            }
                        }
                    }
                }
            }
            let existing_targets: std::collections::HashSet<String> =
                proxies_map.keys().cloned().collect();
            if let Some(proxy_val) = proxies_map.get("proxy") {
                if let Some(root_now) = proxy_val.get("now").and_then(|n| n.as_str()) {
                    if is_selected_proxy_target_offline(
                        root_now,
                        &node_tags,
                        Some(&existing_targets),
                    ) {
                        log::info!(
                            "[probe] 顶层 proxy 组原选中项 [{}] 已在配置更新后下线删除，主动切回 [auto]",
                            root_now
                        );
                        if let Err(e) = clash_client
                            .commit(
                                ticket,
                                "proxy",
                                Some(root_now),
                                None,
                                "auto",
                                crate::core::clash_api::Cleanup::Failed,
                            )
                            .await
                        {
                            log::warn!("[probe] 主动切回 auto 失败: {}", e);
                        } else if let Some(s) = sel.as_ref() {
                            s.clear_pin("proxy").await;
                        }
                    }
                }
            }
        }
    }

    probe.ensure_loop();
    // 守卫每轮读取当前选择和最新的分组目标。
    if let Some(sel) = sel {
        let slot = app.state::<GuardSlot>();
        let mut g = slot.0.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            let guard_cfg = HealthGuardConfig {
                url: probe_url,
                ..HealthGuardConfig::default()
            };
            let guard = std::sync::Arc::new(ActiveHealthGuard::new(
                guard_cfg,
                probe.table(),
                sel.clone(),
            ));
            {
                let sync_app = app.clone();
                guard.set_latency_sync_listener(move |updates| {
                    emit_probe_latency_sync(&sync_app, updates);
                });
            }
            let app_handle = app.clone();
            guard.set_switch_listener(move |group: &str, node: &str| {
                if group == "balance" {
                    if let Some(slot) = app_handle.try_state::<LbSlot>() {
                        if let Some(mgr) = slot.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                            mgr.notify_external_selection(node);
                        }
                    }
                }
            });
            guard.clone().spawn_loop();
            *g = Some(guard);
        }

        // 负载均衡管理器：balance 组的应用侧出口轮换（缺位补建、配置从
        // settings 恢复；运行中由 load_balance_apply 命令就地热更新。
        // update_config 为同步方法，整个块不跨 await）
        let lb_slot = app.state::<LbSlot>();
        let mut lb = lb_slot.0.lock().unwrap_or_else(|e| e.into_inner());
        let lb_interval_ms = (settings.load_balance_interval_secs as i64).max(10) * 1000;
        match lb.as_ref() {
            Some(mgr) => mgr.update_config(settings.load_balance_enabled, lb_interval_ms),
            None => {
                let mgr = std::sync::Arc::new(LoadBalanceManager::new(
                    LoadBalanceConfig {
                        enabled: settings.load_balance_enabled,
                        interval_ms: lb_interval_ms,
                    },
                    probe.table(),
                    sel,
                ));
                mgr.spawn_loop();
                *lb = Some(mgr);
            }
        }
    }
    Ok(())
}

/// 根据用户当前选择和系统设置，协调探测面内核的生命周期（按需拉起 vs 空闲休眠关闭）
pub async fn sync_probe_lifecycle(app: &tauri::AppHandle) {
    let settings = crate::commands::settings::settings_get_internal(app);
    // 1. 若开启了全局负载均衡，或存在被分流规则引用的 urltest 自定义组，
    //    必须保持探测面运行以提供共享 ProbeTable（物理节点去重，不重复探测）
    let (_, sel_cfg) = pipeline_configs_from_settings(&settings);
    let routing_auto_groups = collect_routing_auto_groups(
        &sel_cfg.auto_custom_groups,
        &crate::commands::routing::load_custom_rules_internal(),
        &crate::commands::routing::load_app_rules_internal(),
    );
    if settings.load_balance_enabled || !routing_auto_groups.is_empty() {
        let _ = ensure_pipeline(app, false).await;
        return;
    }

    // 2. 检查主代理组当前选中的目标是否为自动优选类（含 custom-*、*-auto、auto、balance）
    // 注意：ClashAPI 不可达或尚未就绪（启动竞态）时不能误判为“纯手动单节点”，否则会把探测循环关掉
    let client = crate::core::clash_api::ClashApiClient::default();
    let current_target = match client.get_proxies().await {
        Ok(data) => data
            .get("proxies")
            .and_then(|p| p.get("proxy"))
            .and_then(|proxy_val| proxy_val.get("now"))
            .and_then(|n| n.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        Err(e) => {
            log::debug!("[probe] 生命周期检查暂未连上 ClashAPI（保持现有探测态）: {}", e);
            if !HISTORY_RESTORED.load(std::sync::atomic::Ordering::SeqCst) {
                let _ = ensure_pipeline(app, true).await;
            }
            return;
        }
    };

    let Some(now) = current_target else {
        log::debug!("[probe] 顶层 proxy 组尚无有效选中目标，跳过休眠判定");
        if !HISTORY_RESTORED.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = ensure_pipeline(app, true).await;
        }
        return;
    };

    if is_auto_probe_target(&now) {
        let _ = ensure_pipeline(app, false).await;
        return;
    }

    // 3. 明确处于纯手选节点模式且未开负载均衡：持有管线锁后再休眠回收，防止与并发 ensure_pipeline 竞态
    if let Some(probe) = app.try_state::<std::sync::Arc<ProbeScheduler>>() {
        let _entry = pipeline_lock().lock().await;
        probe.inner().shutdown().await;
        log::info!("[probe] 用户处于纯手动单节点模式（{}），探测面内核已按需休眠回收", now);
    }
}

/// 停止健康守卫与负载均衡后台循环，并从槽位中取出句柄（确保下次开启代理时可重新创建并启动循环）
pub fn stop_guard_and_lb(app: &tauri::AppHandle) {
    if let Some(slot) = app.try_state::<GuardSlot>() {
        slot.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .map(|g| g.stop());
    }
    if let Some(slot) = app.try_state::<LbSlot>() {
        slot.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .map(|m| m.stop());
    }
}

/// 完整停止探测管线（健康守卫、负载均衡循环与常驻探测面 test-core 进程）
pub async fn shutdown_pipeline(app: &tauri::AppHandle) {
    stop_guard_and_lb(app);
    if let Some(probe) = app.try_state::<std::sync::Arc<ProbeScheduler>>() {
        let _entry = pipeline_lock().lock().await;
        probe.inner().shutdown().await;
        log::info!("[probe] 探测管线及常驻探测面内核已停止");
    }
}

/// 吞吐测速完成联动：
/// 1. 将下载速度与测速时间同步写入内存 `ProbeTable`，供自动优选测速加权立即生效；
/// 2. 若节点跑出了有效下载速度（`download_bps > 0`），但当前在探测表中仍处于
///    「无有效延迟/上次探测失败（超时）」状态，自动在后台补测一次轻平面延迟并
///    通过 `latency-test-progress` 刷新前端展示，消除「有速度却显示超时」的割裂感。
pub fn on_throughput_measured(
    app: &tauri::AppHandle,
    tag: String,
    download_bps: u64,
    tested_at: i64,
    network: u64,
) {
    let Some(sch) = app
        .try_state::<std::sync::Arc<ProbeScheduler>>()
        .map(|s| s.inner().clone())
    else {
        return;
    };
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let need_latency_refresh = {
            let table = sch.table();
            let mut t = table.write().await;
            if network != scheduler::network_epoch() {
                return;
            }
            if download_bps > 0 {
                t.update_speed(&tag, download_bps, tested_at);
                t.get(&tag)
                    .is_some_and(|n| n.rtt_ms.is_none() || n.last_probe_failed())
            } else {
                // 失败的 0 bps 测速不得覆盖内存中已有的正速度权重
                false
            }
        };

        if !need_latency_refresh {
            return;
        }

        // 确保常驻探测面在线后补测单节点延迟（纯手动模式下也按需拉起轻平面）
        if ensure_plane_covering(&app_handle, std::slice::from_ref(&tag)).await.is_err() {
            return;
        }
        if let Some(scheduler::ProbeOutcome::Success(rtt)) = sch.measure_node(&tag).await {
            let _ = app_handle.emit(
                "latency-test-progress",
                crate::commands::speedtest::LatencyProgressPayload {
                    request_id: None,
                    current_index: 1,
                    total: 1,
                    current_node: tag.clone(),
                    delay: rtt,
                },
            );
            log::info!(
                "[probe] 节点 [{}] 吞吐测速有速度({} B/s)，已联动补测恢复延迟状态: {}ms",
                tag,
                download_bps,
                rtt
            );
        }
    });
}

#[cfg(test)]
mod pipeline_config_tests {
    use super::pipeline_configs_from_settings;
    use super::SelectorConfig;
    use crate::probe::scheduler::ProbeConfig;
    use crate::commands::settings::{AppSettings, GroupTestConfig};

    #[test]
    fn count_uncovered_on_empty_map_reports_all() {
        let ports = std::collections::HashMap::new();
        let tags = vec!["A".to_string(), "B".to_string()];
        assert_eq!(super::count_uncovered(&ports, &tags), 2);
        assert_eq!(super::count_uncovered(&ports, &[]), 0);
    }

    #[test]
    fn count_uncovered_ignores_covered_tags() {
        let mut ports = std::collections::HashMap::new();
        ports.insert("A".to_string(), 40040u16);
        ports.insert("B".to_string(), 40041u16);
        let tags = vec!["A".to_string(), "B".to_string(), "C".to_string()];
        // 平面只认识 A/B：缺口 1（C 属订阅池外/已下线）
        assert_eq!(super::count_uncovered(&ports, &tags), 1);
        // 全覆盖 → 0（无需刷新）
        assert_eq!(super::count_uncovered(&ports, &["A".to_string()]), 0);
    }

    fn auto_group(interval: Option<u64>, tolerance: Option<u64>, url: Option<&str>) -> AppSettings {
        let mut s = AppSettings::default();
        s.group_configs.insert(
            "auto".to_string(),
            GroupTestConfig {
                profile: None,
                interval,
                tolerance,
                url: url.map(str::to_string),
            },
        );
        s
    }

    #[test]
    fn group_settings_reach_probe_and_selector() {
        let (probe, sel) =
            pipeline_configs_from_settings(&auto_group(Some(900), Some(120), Some("  https://example.com/204  ")));
        assert_eq!(probe.standby_interval_ms, 900_000);
        assert_eq!(probe.url, "https://example.com/204");
        assert_eq!(sel.min_gain_ms, 120);
    }

    #[test]
    fn tolerance_and_interval_are_clamped_into_usable_range() {
        assert_eq!(pipeline_configs_from_settings(&auto_group(None, Some(5000), None)).1.min_gain_ms, 1000);
        assert_eq!(pipeline_configs_from_settings(&auto_group(None, Some(0), None)).1.min_gain_ms, 1);
        // 上界 1h、下界 30s：interval=0 视为未设置，不得把调度间隔打成 0
        assert_eq!(pipeline_configs_from_settings(&auto_group(Some(99999), None, None)).0.standby_interval_ms, 3_600_000);
        assert_eq!(
            pipeline_configs_from_settings(&auto_group(Some(0), None, None)).0.standby_interval_ms,
            ProbeConfig::default().standby_interval_ms
        );
    }

    #[test]
    fn empty_url_keeps_the_probe_default_target() {
        let (probe, _) = pipeline_configs_from_settings(&auto_group(None, None, Some("   ")));
        assert_eq!(probe.url, ProbeConfig::default().url);
    }

    #[test]
    fn only_the_auto_group_feeds_the_pipeline() {
        // 其余分组的测速设置目前没有落点（消费点只有 auto），
        // 若将来支持多组需要在 pipeline_configs_from_settings 里显式扩展
        let mut s = AppSettings::default();
        s.group_configs.insert(
            "其他分组".to_string(),
            GroupTestConfig {
                profile: None,
                interval: Some(1),
                tolerance: Some(999),
                url: Some("http://ignored/204".to_string()),
            },
        );
        let (probe, sel) = pipeline_configs_from_settings(&s);
        assert_eq!(
            probe.standby_interval_ms,
            ProbeConfig::default().standby_interval_ms
        );
        assert_eq!(sel.min_gain_ms, SelectorConfig::default().min_gain_ms);
        assert_eq!(probe.url, ProbeConfig::default().url);
    }

    #[test]
    fn test_is_selected_node_offline_distinguishes_real_nodes_and_groups() {
        let mut valid_nodes = std::collections::HashSet::new();
        valid_nodes.insert("HK-01".to_string());
        valid_nodes.insert("JP-01".to_string());

        // 1. 物理节点存活：不是已下线
        assert!(!super::is_selected_node_offline("HK-01", &valid_nodes));
        assert!(!super::is_selected_node_offline("JP-01", &valid_nodes));

        // 2. 物理节点被删除：判断为已下线
        assert!(super::is_selected_node_offline("US-Deleted-01", &valid_nodes));
        assert!(super::is_selected_node_offline("Old-Node", &valid_nodes));

        // 3. 系统保留策略组与 custom-* 组：即使不在 valid_nodes 中，也绝不按节点下线处理；
        //    但若显式传入了 existing_groups 且自定义/地区组已从配置消失，则应判定失效并回退 auto
        assert!(!super::is_selected_node_offline("auto", &valid_nodes));
        assert!(!super::is_selected_node_offline("balance", &valid_nodes));
        assert!(!super::is_selected_node_offline("SG-auto", &valid_nodes));
        assert!(!super::is_selected_node_offline("HK-fallback", &valid_nodes));
        assert!(!super::is_selected_node_offline("US-balance", &valid_nodes));
        assert!(!super::is_selected_node_offline("custom-Gemini可用", &valid_nodes));

        let mut active_groups = std::collections::HashSet::new();
        active_groups.insert("auto".to_string());
        active_groups.insert("custom-Gemini可用".to_string());
        assert!(!super::is_selected_proxy_target_offline(
            "custom-Gemini可用",
            &valid_nodes,
            Some(&active_groups)
        ));
        assert!(super::is_selected_proxy_target_offline(
            "custom-已删除组",
            &valid_nodes,
            Some(&active_groups)
        ));
    }

    #[test]
    fn test_fresh_ms_scales_above_standby_interval_and_custom_uses_probe() {
        let (probe, sel) = pipeline_configs_from_settings(&auto_group(Some(900), None, None));
        assert_eq!(probe.standby_interval_ms, 900_000);
        assert_eq!(probe.fresh_ms, 1_080_000);
        assert_eq!(sel.fresh_ms, probe.fresh_ms);

        assert!(super::is_auto_probe_target("auto"));
        assert!(super::is_auto_probe_target("JP-auto"));
        assert!(super::is_auto_probe_target("custom-Gemini可用"));
        assert!(!super::is_auto_probe_target("香港 01"));
    }

    #[test]
    fn pipeline_configs_collects_enabled_urltest_custom_groups_only() {
        let mut s = AppSettings::default();
        s.custom_group_rules = vec![
            serde_json::json!({ "name": "Gemini可用", "enabled": true, "group_type": "urltest" }),
            serde_json::json!({ "name": "手选组", "enabled": true, "group_type": "selector" }),
            serde_json::json!({ "name": "均衡组", "enabled": true, "group_type": "balance" }),
            serde_json::json!({ "name": "纯展示", "enabled": true, "group_type": "virtual" }),
            serde_json::json!({ "name": "禁用优选", "enabled": false, "group_type": "urltest" }),
        ];
        let (_, sel) = pipeline_configs_from_settings(&s);
        assert!(sel.auto_custom_groups.contains("custom-Gemini可用"));
        assert!(!sel.auto_custom_groups.contains("custom-手选组"));
        assert!(!sel.auto_custom_groups.contains("custom-均衡组"));
        assert!(!sel.auto_custom_groups.contains("custom-纯展示"));
        assert!(!sel.auto_custom_groups.contains("custom-禁用优选"));
    }

    #[test]
    fn collect_routing_auto_groups_filters_enabled_rules_and_deduplicates() {
        let mut auto_groups = std::collections::HashSet::new();
        auto_groups.insert("custom-ChatGPT可用组".to_string());
        auto_groups.insert("custom-GoogleAI节点组".to_string());
        auto_groups.insert("custom-未引用组".to_string());

        let custom_rules = vec![
            crate::commands::routing::CustomRuleItem {
                id: "1".into(),
                name: Some("OpenAI".into()),
                rule_type: "rule_set".into(),
                payload: "openai".into(),
                outbound_tag: "custom-ChatGPT可用组".into(),
                enabled: true,
                description: None,
            },
            crate::commands::routing::CustomRuleItem {
                id: "2".into(),
                name: Some("Disabled".into()),
                rule_type: "rule_set".into(),
                payload: "claude".into(),
                outbound_tag: "custom-未引用组".into(),
                enabled: false,
                description: None,
            },
            crate::commands::routing::CustomRuleItem {
                id: "3".into(),
                name: Some("NonAuto".into()),
                rule_type: "rule_set".into(),
                payload: "github".into(),
                outbound_tag: "custom-Hysteria2节点组".into(),
                enabled: true,
                description: None,
            },
        ];
        let mut app_rules = std::collections::HashMap::new();
        app_rules.insert(
            "chrome.exe".to_string(),
            "custom-GoogleAI节点组".to_string(),
        );
        app_rules.insert("dup.exe".to_string(), "custom-ChatGPT可用组".to_string());

        let result = super::collect_routing_auto_groups(&auto_groups, &custom_rules, &app_rules);
        assert_eq!(
            result,
            vec![
                "custom-ChatGPT可用组".to_string(),
                "custom-GoogleAI节点组".to_string()
            ]
        );
    }
}
