/// IPC 命令 — 代理节点与分组
/// 作者: TanXiang
use crate::core::clash_api::ClashApiClient;
use crate::error::{ApiResponse, AppError};
use serde::{Deserialize, Serialize};
use tauri::Manager;


#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ProxyGroup {
    pub tag: String,
    pub r#type: String,
    pub proxies: Vec<String>,
    pub now: Option<String>,
    pub url: Option<String>,
    pub interval: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ProxyNode {
    pub tag: String,
    pub r#type: String,
    pub region: Option<String>,
    pub country_code: Option<String>,
    pub is_active: Option<bool>,
}

/// 获取所有代理分组
#[tauri::command]
pub async fn proxy_get_groups() -> ApiResponse<Vec<ProxyGroup>> {
    let client = ClashApiClient::default();
    match client.get_proxies().await {
        Ok(json) => {
            let mut groups = Vec::new();
            if let Some(proxies) = json.get("proxies").and_then(|p| p.as_object()) {
                for (name, val) in proxies {
                    let group_type = val.get("type").and_then(|t| t.as_str()).unwrap_or("Selector");
                    if group_type == "Selector" || group_type == "URLTest" {
                        let now = val.get("now").and_then(|n| n.as_str()).map(|s| s.to_string());
                        let list = val.get("all").and_then(|a| a.as_array())
                            .map(|arr| arr.iter().filter_map(|item| item.as_str().map(|s| s.to_string())).collect())
                            .unwrap_or_default();

                        groups.push(ProxyGroup {
                            tag: name.clone(),
                            r#type: group_type.to_lowercase(),
                            proxies: list,
                            now,
                            url: None,
                            interval: None,
                        });
                    }
                }
            }
            ApiResponse::ok(groups)
        }
        Err(e) => ApiResponse::err(e, 502),
    }
}

/// 获取分组内所有节点
#[tauri::command]
pub async fn proxy_get_group_nodes(group_tag: String) -> ApiResponse<Vec<ProxyNode>> {
    let client = ClashApiClient::default();
    match client.get_proxies().await {
        Ok(json) => {
            let mut nodes = Vec::new();
            if let Some(proxies) = json.get("proxies").and_then(|p| p.as_object()) {
                if let Some(group_val) = proxies.get(&group_tag) {
                    if let Some(all) = group_val.get("all").and_then(|a| a.as_array()) {
                        let current_now = group_val.get("now").and_then(|n| n.as_str()).unwrap_or("");
                        for item in all {
                            if let Some(node_name) = item.as_str() {
                                let node_type = proxies.get(node_name)
                                    .and_then(|n| n.get("type"))
                                    .and_then(|t| t.as_str())
                                    .unwrap_or("unknown");

                                nodes.push(ProxyNode {
                                    tag: node_name.to_string(),
                                    r#type: node_type.to_string(),
                                    region: None,
                                    country_code: None,
                                    is_active: Some(node_name == current_now),
                                });
                            }
                        }
                    }
                }
            }
            ApiResponse::ok(nodes)
        }
        Err(e) => ApiResponse::err(e, 502),
    }
}

/// 切换分组当前节点
#[tauri::command]
pub async fn proxy_select_node(
    app_handle: tauri::AppHandle,
    group_tag: String,
    node_tag: String,
) -> ApiResponse<()> {
    let client = ClashApiClient::default();
    match client
        .manual_select(
            &group_tag,
            &node_tag,
            crate::commands::settings::settings_get_cached().close_connections_on_switch,
        )
        .await
    {
        Ok(()) => {
            // 手选保护：通知选点器记录 pin 并重置守卫观测窗口，避免旧节点失败污染新手选节点
            crate::probe::notify_user_selection(&app_handle, &group_tag, &node_tag).await;
            // LB 手选协同感知：若用户在 balance 组内手选节点，通知 LB 重置倒计时赋予静默保护期
            if group_tag == "balance" {
                if let Some(slot) = app_handle.try_state::<crate::probe::LbSlot>() {
                    if let Some(mgr) = slot.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                        mgr.notify_external_selection(&node_tag);
                    }
                }
            }
            // 协调探测面内核生命周期（切到 auto 拉起探测，切回手选单节点则休眠回收第二进程）
            let handle_clone = app_handle.clone();
            tauri::async_runtime::spawn(async move {
                crate::probe::sync_probe_lifecycle(&handle_clone).await;
            });
            ApiResponse::ok(())
        }
        Err(e) => ApiResponse::err(e, 500),
    }
}

/// 优选管线状态快照（前端「为什么优选不动」诊断用）
///
/// 汇总三件事：候选池规模（探测面健康数）、守卫观测（生效出口与失败
/// 判据进度）、生效链路是否落在被控组内。2026-10-13 排障结论：用户把
/// proxy 切到地区组时，优选与守卫盯的组根本不是流量出口——此时
/// `managing_effective` 为 false，UI 应明确告知「当前出口不受自动优选
/// 管理」，避免用户对着一个没在管自己路径的功能干等。
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PipelineStatus {
    /// 系统代理期望、本地入口和外部探测分别报告。
    pub desired_proxy: bool,
    pub local_ready: bool,
    pub takeover: String,
    pub application_verified: Option<bool>,
    pub sample_count: u64,
    pub brier: Option<f64>,
    pub recovered_retries: u64,
    pub retry_count: u64,
    pub network_epoch: u64,
    pub healthy: usize,
    /// 探测面节点总数
    pub total: usize,
    /// 守卫最近实测的生效叶子节点
    pub guard_leaf: Option<String>,
    /// 叶子的宿主组（auto / 地区组 / proxy）
    pub guard_host_group: Option<String>,
    /// 被控组 tag（优选负责的组）
    pub selector_group: String,
    /// 生效出口是否落在被控组内（false = 优选没在管你当前的出口）
    pub managing_effective: bool,
    /// 守卫连续失败计数（未达阈值为 0）
    pub consecutive_fails: u32,
    /// 守卫窗口失败率（0.0 ~ 1.0）
    pub window_fail_ratio: f32,
    /// 最近一轮自动选点的决策解释（selector 未挂载或尚未跑过时为 None）
    pub selection: Option<crate::probe::selector::SelectionExplain>,
}

#[tauri::command]
pub async fn proxy_get_pipeline_status(
    app_handle: tauri::AppHandle,
) -> ApiResponse<Option<PipelineStatus>> {
    let Some(sch) = app_handle
        .try_state::<std::sync::Arc<crate::probe::scheduler::ProbeScheduler>>()
        .map(|s| s.inner().clone())
    else {
        return ApiResponse::ok(None);
    };
    let now = chrono::Utc::now().timestamp_millis();
    let fresh_ms = sch.config().await.fresh_ms;
    let table = sch.table();
    let (healthy, total) = {
        let t = table.read().await;
        t.health_summary(now, fresh_ms)
    };
    // 最近一轮选点解释（无网络请求；selector 未挂载时为空）
    let selection = match sch.selector_arc().await {
        Some(sel) => sel.last_explain().await,
        None => None,
    };

    // 守卫状态（未挂载时为 None——管线尚未建立）
    // 先取出 Arc 再释放 std Mutex，避免持锁跨 await
    let guard_arc = {
        let slot = app_handle.state::<crate::probe::GuardSlot>();
        let g = slot.0.lock().unwrap_or_else(|e| e.into_inner());
        g.clone()
    };
    let (guard_leaf, guard_host_group, consecutive_fails, window_fail_ratio, selector_group) =
        match guard_arc.as_ref() {
            Some(guard) => {
                let st = guard.status();
                let group = match sch.selector_arc().await {
                    Some(s) => s.config().await.group_tag.clone(),
                    None => "auto".to_string(),
                };
                (
                    st.leaf,
                    st.host_group,
                    st.consecutive_fails,
                    st.window_fail_ratio,
                    group,
                )
            }
            None => (None, None, 0, 0.0, "auto".to_string()),
        };

    let managing_effective = guard_host_group
        .as_deref()
        .map(|h| h == selector_group)
        .unwrap_or(false);

    let settings = crate::commands::settings::settings_get_internal(&app_handle);
    let local_ready =
        crate::core::sidecar::ready(settings.clash_api_port, settings.mixed_port).await;
    let takeover = if !local_ready {
        "unavailable"
    } else if settings.tun_enabled {
        if crate::system::startup::tun_present() {
            "tun"
        } else {
            "unavailable"
        }
    } else if settings.inbound_mode == "none" {
        "mixed"
    } else if crate::system::sysproxy::get_system_proxy_status()
        && crate::system::sysproxy::is_own_proxy_endpoint(&app_handle, settings.mixed_port)
    {
        "system"
    } else {
        "unavailable"
    };
    let t = table.read().await;
    let application_verified = guard_leaf
        .as_deref()
        .and_then(|leaf| t.get(leaf))
        .and_then(|n| {
            let e = &n.evidence;
            let recent = e.application_ok.max(e.application_failed)?;
            (local_ready && now - recent < 60_000)
                .then_some(e.application_ok > e.application_failed)
        });
    let mut sample_count = 0;
    let mut loss = 0.;
    let mut retry_count = 0;
    let mut recovered_retries = 0;
    for n in t.iter() {
        let (count, score) = n.evidence.calibration();
        sample_count += count;
        loss += count as f64 * score;
        retry_count += n.evidence.retries;
        recovered_retries += n.evidence.rescued;
    }
    ApiResponse::ok(Some(PipelineStatus {
        desired_proxy: crate::system::proxy_guard::is_desired_enabled(),
        local_ready,
        takeover: takeover.into(),
        application_verified,
        sample_count,
        brier: (sample_count > 0).then(|| loss / sample_count as f64),
        recovered_retries,
        retry_count,
        network_epoch: crate::probe::scheduler::network_epoch(),
        healthy,
        total,
        guard_leaf,
        guard_host_group,
        selector_group,
        managing_effective,
        consecutive_fails,
        window_fail_ratio,
        selection,
    }))
}

/// 获取当前代理模式
#[tauri::command]
pub async fn proxy_get_mode() -> ApiResponse<String> {
    let client = ClashApiClient::default();
    match client.get_configs().await {
        Ok(configs) => {
            let mode = configs.get("mode")
                .and_then(|m| m.as_str())
                .unwrap_or("rule")
                .to_string();
            ApiResponse::ok(mode)
        }
        Err(e) => ApiResponse::err(e, 500),
    }
}

/// 切换代理模式
///
/// 完整流程:
/// 1. 校验模式合法性 (global / rule / direct)
/// 2. 通过 update_settings_internal 统一保存 proxy_mode 到 settings.json
/// 3. 重建 config.json（clash_api.default_mode 随之更新，rules 内置 direct 全量直连规则）
/// 4. 若内核已运行: PATCH /configs 运行时切换 clash mode（TUN/非 TUN 通用，
///    不重启进程、不重建 TUN 网卡，零弹窗平滑切换；PATCH 失败走核心自愈重启）
/// 5. 若内核未运行:
///    - rule/global → apply_core_mode_with_fallback 拉起进程
///    - direct + TUN → apply_core_mode_with_fallback 拉起 TUN 进程
///    - direct + 无 TUN → 直接启动 sing-box 子进程 + 设置系统代理
#[tauri::command]
pub async fn proxy_set_mode(app_handle: tauri::AppHandle, mode: String) -> ApiResponse<()> {
    if !["global", "rule", "direct"].contains(&mode.as_str()) {
        return ApiResponse::err(
            AppError::Validation(format!("无效的代理模式: {}", mode)),
            400,
        );
    }
    log::info!("[proxy] 切换代理模式: {}", mode);

    // 统一通过 update_settings_internal 保存 proxy_mode，避免绕过设置保存逻辑
    let patch = serde_json::json!({ "proxy_mode": mode.clone() });
    if let Err(e) = crate::commands::settings::update_settings_internal(&app_handle, patch) {
        log::error!("[proxy] 保存 proxy_mode 失败: {}", e);
        return ApiResponse::err(format!("保存代理模式失败: {}", e), 500);
    }

    // 重新读取保存后的设置，用于后续判断
    let settings = crate::commands::settings::settings_get_internal(&app_handle);

    // 重新构建 config.json
    if let Err(e) = crate::commands::settings::rebuild_config_from_settings(&app_handle) {
        return ApiResponse::err(e, 500);
    }

    let running_res = crate::commands::settings::core_query_running(app_handle.clone()).await;
    let Some(is_running) = running_res.data else {
        return ApiResponse::err("内核状态暂时不可用", 503);
    };

    // 若进程在运行中：无论是 TUN 模式还是非 TUN 模式，通过 Clash API 运行时热切换 mode
    // 无需重启 sing-box 进程，无需重建 TUN 网卡，实现零弹窗、毫秒级平滑切换。
    // 注意：PATCH /configs 的 mode 是唯一热切换真相源——route 规则以 clash_mode 条件
    // 联动（direct 时由 clash_mode:direct 规则全量直连），rebuild 不改写 route.final，
    // 保证"热切换"与"重启后"两种路径行为一致。
    if is_running {
        let client = ClashApiClient::default();
        let clash_mode = match mode.as_str() {
            "global" => "Global",
            "direct" => "Direct",
            _ => "Rule",
        };
        if let Err(e) = client
            .patch_configs(serde_json::json!({ "mode": clash_mode }))
            .await
        {
            // sing-box 不存在配置热重载 API（PUT /configs 恒 204 空实现），
            // PATCH 失败说明内核异常（刚重启 API 未就绪/已崩溃）——走统一自愈重启
            log::warn!(
                "[proxy] 通过 ClashAPI 热切换 mode 失败: {}，通过核心自愈流程恢复...",
                e
            );
            if let Err(re_err) =
                crate::system::startup::apply_core_mode_with_fallback(&app_handle).await
            {
                return ApiResponse::err(
                    format!("切换模式失败且核心恢复失败: {} / {}", e, re_err),
                    500,
                );
            }
        }

        let settings = crate::commands::settings::settings_get_internal(&app_handle);
        if let Err(e) = crate::system::startup::finish_takeover(&app_handle, &settings) {
            return ApiResponse::err(e, 500);
        }
        log::info!("[proxy] 代理模式已热切换为: {}", mode);
        crate::system::tray::sync_tray_menu_state(&app_handle);
        return ApiResponse::ok(());
    } else {
        // 核心未运行
        let result = if mode == "rule" || mode == "global" {
            // rule/global 模式：通过 apply_core_mode_with_fallback 拉起进程
            log::info!("[proxy] sing-box 处于停止状态，开始重新拉起进程...");
            match crate::system::startup::apply_core_mode_with_fallback(&app_handle).await {
                Ok(_) => ApiResponse::ok(()),
                Err(e) => ApiResponse::err(e, 500),
            }
        } else if settings.tun_enabled {
            // direct 模式 + TUN 启用：通过 apply_core_mode_with_fallback 拉起 TUN 进程
            // (apply_core_mode_with_fallback 对 direct + TUN 不会提前返回，会正常启动)
            log::info!("[proxy] direct 模式 + TUN，sing-box 处于停止状态，开始拉起 TUN 进程...");
            match crate::system::startup::apply_core_mode_with_fallback(&app_handle).await {
                Ok(_) => ApiResponse::ok(()),
                Err(e) => ApiResponse::err(e, 500),
            }
        } else {
            // direct 模式 + 无 TUN：直接启动 sing-box 子进程 + 设置系统代理
            // 不调用 apply_core_mode_with_fallback（它对 direct+无TUN 会停止 sing-box）
            // 这样 direct 模式下流量仍走 sing-box（route.final=direct），可统计流量
            log::info!("[proxy] direct 模式 + 无 TUN，直接拉起 sing-box 用于流量统计...");
            let sm = app_handle
                .state::<std::sync::Arc<crate::core::sidecar::SidecarManager>>()
                .inner()
                .clone();
            let config_dir = crate::get_config_dir();
            let config_path = config_dir.join("config.json");
            let config_path_str = config_path.to_string_lossy().to_string();
            match sm.start(&config_path_str).await {
                Ok(_) => {
                    if let Err(e) = crate::system::startup::finish_takeover(&app_handle, &settings)
                    {
                        return ApiResponse::err(e, 500);
                    }
                    ApiResponse::ok(())
                }
                Err(e) => ApiResponse::err(format!("启动内核失败: {}", e), 500),
            }
        };
        crate::system::tray::sync_tray_menu_state(&app_handle);
        result
    }
}

/// 强制设置系统代理开启或注销 (自救/外部调用入口)
///
/// 走带快照的写入口：这也是一次"接管"，必须先记录用户原配置，
/// 关闭时再把字段还原回去。期望态由 set_system_proxy 内部统一维护。
#[tauri::command]
pub async fn sysproxy_set(
    app_handle: tauri::AppHandle,
    enabled: bool,
    port: u16,
) -> ApiResponse<()> {
    log::info!(
        "[proxy] 强制设置系统代理状态: enabled={}, port={}",
        enabled,
        port
    );
    match crate::system::sysproxy::set_system_proxy_with_backup(&app_handle, enabled, port) {
        Ok(_) => ApiResponse::ok(()),
        Err(e) => {
            log::error!("[proxy] 设置系统代理失败: enabled={}, port={}, 原因: {}", enabled, port, e);
            ApiResponse::err(format!("设置系统代理失败: {}", e), 500)
        }
    }
}

/// 以管理员身份提权重启当前 Auroweave 程序
#[tauri::command]
pub async fn app_restart_as_admin(#[allow(unused_variables)] app_handle: tauri::AppHandle) -> ApiResponse<()> {
log::info!("[proxy] 准备以管理员身份提权重启程序");
if let Ok(current_exe) = std::env::current_exe() {
#[allow(unused_variables)]
let exe_path = current_exe.to_string_lossy().to_string();

#[cfg(target_os = "windows")]
{
// 通过 PowerShell 执行 Start-Process -Verb RunAs 提权运行当前 exe
// 安全防护：对 exe_path 中的单引号进行转义，防止 PowerShell 命令注入
// PowerShell 单引号字符串中，单引号用两个连续单引号表示
let escaped_path = exe_path.replace('\'', "''");
let ps_command = format!("Start-Process -FilePath '{}' -Verb RunAs", escaped_path);

let mut cmd = std::process::Command::new("powershell");
cmd.args(&[
"-NoProfile",
"-WindowStyle", "Hidden",
"-Command",
&ps_command
]);
crate::system::process::hide_window(&mut cmd);
let status = cmd.status();

if status.is_ok() {
// 注销系统代理，防止退出时残留
if let Err(e) =
crate::system::sysproxy::set_system_proxy_with_backup(&app_handle, false, 0)
{
log::error!("[proxy] 提权重启前注销系统代理失败（重启后可能残留）: {}", e);
}
app_handle.exit(0);
return ApiResponse::ok(());
}
}
}
ApiResponse::err("以管理员身份提权重启失败".to_string(), 500)
}

/// 内核版本信息（版本号 + 提权状态 + 实际路径）
///
/// 提权状态随附返回：macOS 的 TUN 模式依赖 SUID root，内核升级/重装后
/// 可能丢失。前端据此主动提示用户，而不是等 TUN 起不来再去排查。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SingboxVersionInfo {
    /// 版本号，如 1.14.2
    pub version: String,
    /// 是否具备 SUID root 权限（macOS TUN 模式前提）
    pub privileged: bool,
    /// 实际解析到的内核路径（排查命名/多版本问题用）
    pub path: String,
}

/// 获取内核版本号
///
/// Command::output() 是阻塞系统调用（外部进程执行 + 管道读取），
/// 移入 spawn_blocking 避免阻塞 tokio 异步运行时工作线程。
#[tauri::command]
pub async fn proxy_get_singbox_version() -> ApiResponse<SingboxVersionInfo> {
    let version_result = tauri::async_runtime::spawn_blocking(|| {
        crate::core::sidecar::SidecarManager::resolve_binary_path().map(|path| {
            // SUID 状态：macOS TUN 模式依赖它，升级/换机后可能丢失。
            // 一并返回让前端能主动提示，而不是等 TUN 起不来再排查
            let privileged = crate::core::sidecar::SidecarManager::is_privileged_binary(&path);
            let mut cmd = std::process::Command::new(&path);
            cmd.arg("version");
            crate::system::process::hide_window(&mut cmd);
            let version = match cmd.output() {
                Ok(output) => {
                    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
                    // 提取版本号（sing-box version 1.14.0）
                    stdout
                        .lines()
                        .find(|l| l.starts_with("sing-box version "))
                        .map(|l| l.replace("sing-box version ", "").trim().to_string())
                        .or_else(|| stdout.lines().next().map(|s| s.to_string()))
                        .unwrap_or_else(|| "Unknown".to_string())
                }
                Err(_) => "Unknown".to_string(),
            };
            SingboxVersionInfo {
                version,
                privileged,
                path: path.to_string_lossy().to_string(),
            }
        })
    })
    .await
    .unwrap_or_else(|e| Err(crate::error::AppError::Unknown(format!("版本查询任务失败: {}", e))));

    match version_result {
        Ok(info) => ApiResponse::ok(info),
        Err(_) => ApiResponse::err("未找到内核程序", 404),
    }
}

/// 关闭单条活跃连接
#[tauri::command]
pub async fn proxy_close_connection(id: String) -> ApiResponse<()> {
    let client = ClashApiClient::default();
    match client.close_connection(&id).await {
        Ok(_) => ApiResponse::ok(()),
        Err(e) => ApiResponse::err(e.to_string(), 500),
    }
}

/// 关闭所有活跃连接
#[tauri::command]
pub async fn proxy_close_all_connections() -> ApiResponse<()> {
    let client = ClashApiClient::default();
    match client.close_all_connections().await {
        Ok(_) => ApiResponse::ok(()),
        Err(e) => ApiResponse::err(e.to_string(), 500),
    }
}

/// 仅切断经过代理节点的活跃连接（保留直连）
#[tauri::command]
pub async fn proxy_close_proxied_connections() -> ApiResponse<usize> {
    let client = ClashApiClient::default();
    match client.close_proxied_connections().await {
        Ok(count) => ApiResponse::ok(count),
        Err(e) => ApiResponse::err(e.to_string(), 500),
    }
}


/// 连通性检测单条路径结果
#[derive(Debug, Serialize)]
pub struct ConnectivityPathResult {
    /// 路径名（"direct" 直连基线 / "proxied" 经代理出口）
    pub path: String,
    /// 是否成功取得出口 IP
    pub ok: bool,
    /// 出口公网 IP（失败为空）
    pub egress_ip: String,
    /// IP 归属地描述（ip-api.com 返回）
    pub location: String,
    /// 国家/地区代码（ISO 3166-1 alpha-2，如 "JP"/"US"，供前端渲染国旗）
    pub country_code: String,
    /// 总耗时毫秒
    pub elapsed_ms: u64,
    /// 错误信息（失败时）
    pub error: String,
}

/// 连通性检测汇总
#[derive(Debug, Serialize)]
pub struct ConnectivityReport {
    pub direct: ConnectivityPathResult,
    pub proxied: ConnectivityPathResult,
    /// 检测站点返回的直连和 mixed 路径出口 IP 是否不同。
    pub traffic_proxied: bool,
    /// 兼容原字段名。出口相同也可能由分流规则或 TUN 接管造成。
    pub leak_suspect: bool,
    /// 内核是否在运行（proxied 结果的解释依据）
    pub kernel_running: bool,
}

/// 探测单条路径：直连 或 经 mixed 端口，取出口 IP 与归属地
async fn probe_path(proxy_url: Option<String>) -> ConnectivityPathResult {
    let start = std::time::Instant::now();
    // 禁用自动继承的系统及环境代理，只有 mixed 测试显式添加代理。
    let builder = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(8));
    let client = match &proxy_url {
        Some(url) => match reqwest::Proxy::all(url) {
            Ok(p) => builder.proxy(p).build(),
            Err(e) => Err(e.into()),
        },
        None => builder.build(),
    };

    let client = match client {
        Ok(c) => c,
        Err(e) => {
            return ConnectivityPathResult {
                path: if proxy_url.is_some() { "proxied".into() } else { "direct".into() },
                ok: false, egress_ip: String::new(), location: String::new(), country_code: String::new(),
                elapsed_ms: start.elapsed().as_millis() as u64,
                error: format!("构建 HTTP 客户端失败: {}", e),
            };
        }
    };

    // ip-api.com 聚合响应：query=出口IP，多行含国家/城市/ISP/国家代码
    match client.get("http://ip-api.com/json?fields=query,country,countryCode,city,isp&lang=zh-CN").send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<serde_json::Value>().await {
            Ok(v) => {
                let ip = v.get("query").and_then(|q| q.as_str()).unwrap_or("").to_string();
                let country = v.get("country").and_then(|q| q.as_str()).unwrap_or("");
                let city = v.get("city").and_then(|q| q.as_str()).unwrap_or("");
                let isp = v.get("isp").and_then(|q| q.as_str()).unwrap_or("");
                let country_code = v.get("countryCode").and_then(|q| q.as_str()).unwrap_or("").to_string();
                let location = format!("{}{} · {}", country, if city.is_empty() { String::new() } else { format!(" {}", city) }, isp);
                ConnectivityPathResult {
                    path: if proxy_url.is_some() { "proxied".into() } else { "direct".into() },
                    ok: !ip.is_empty(),
                    egress_ip: ip,
                    location,
                    country_code,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    error: String::new(),
                }
            }
            Err(e) => ConnectivityPathResult {
                path: if proxy_url.is_some() { "proxied".into() } else { "direct".into() },
                ok: false, egress_ip: String::new(), location: String::new(), country_code: String::new(),
                elapsed_ms: start.elapsed().as_millis() as u64,
                error: format!("解析出口信息失败: {}", e),
            },
        },
        Ok(resp) => ConnectivityPathResult {
            path: if proxy_url.is_some() { "proxied".into() } else { "direct".into() },
            ok: false, egress_ip: String::new(), location: String::new(), country_code: String::new(),
            elapsed_ms: start.elapsed().as_millis() as u64,
            error: format!("HTTP {}", resp.status()),
        },
        Err(e) => ConnectivityPathResult {
            path: if proxy_url.is_some() { "proxied".into() } else { "direct".into() },
            ok: false, egress_ip: String::new(), location: String::new(), country_code: String::new(),
            elapsed_ms: start.elapsed().as_millis() as u64,
            error: e.to_string(),
        },
    }
}

/// 连通性 / 出口检测：同时探测直连基线与经 mixed 端口的代理出口，
/// 对比双路径公网 IP 与归属地，判定流量是否真正经代理、是否存在直连泄漏。
#[tauri::command]
pub async fn proxy_connectivity_check(app_handle: tauri::AppHandle) -> ApiResponse<ConnectivityReport> {
    let settings = crate::commands::settings::settings_get_internal(&app_handle);
    let mixed_port = if settings.mixed_port > 0 { settings.mixed_port } else { 8890 };

    // 内核运行态：ClashAPI 探测（不要求运行，direct 基线独立有效）
    let kernel_running = ClashApiClient::default()
        .get_proxies()
        .await
        .map(|v| v.get("proxies").is_some())
        .unwrap_or(false);

    let (direct, proxied) = tokio::join!(
        probe_path(None),
        probe_path(Some(format!("http://127.0.0.1:{}", mixed_port))),
    );

    let traffic_proxied = direct.ok
        && proxied.ok
        && !direct.egress_ip.is_empty()
        && direct.egress_ip != proxied.egress_ip;

    // 对比只覆盖当前测试站点，不能据此推断其他业务的路由。
    let leak_suspect = direct.ok && proxied.ok && direct.egress_ip == proxied.egress_ip;

    log::info!(
        "[connectivity] direct={} proxied={} traffic_proxied={} leak_suspect={}",
        direct.ok, proxied.ok, traffic_proxied, leak_suspect
    );

    ApiResponse::ok(ConnectivityReport {
        direct,
        proxied,
        traffic_proxied,
        leak_suspect,
        kernel_running,
    })
}
