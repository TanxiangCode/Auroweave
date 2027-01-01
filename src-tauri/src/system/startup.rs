use log::{error, info, warn};
use std::sync::Arc;
use tauri::Manager;

/// 迁移旧版配置数据到统一配置目录
///
/// 迁移流程：
/// 1. 创建统一配置目录（`%ProgramData%\Auroweave\config` 或 Tauri 配置目录）
/// 2. 清理旧版冗余的 `%ProgramData%\Auroweave\config.json`
/// 3. 获取旧版 Tauri 默认配置目录（`app_config_dir`）
/// 4. 若旧目录不存在或与新目录相同，跳过迁移
/// 5. 检查迁移标记文件 `.migrated`，若已迁移过则跳过
/// 6. 复制 config.json / settings.json / config.backup.json 到新目录
/// 7. 写入迁移完成标记，避免重复迁移
pub fn migrate_legacy_data(app_handle: &tauri::AppHandle) {
    // 步骤1: 创建统一配置目录
    let new_config_dir = crate::get_config_dir();
    let _ = std::fs::create_dir_all(&new_config_dir);

    // 步骤2: 清理旧版冗余的 config.json（仅 Windows 的 ProgramData 路径）
    #[cfg(target_os = "windows")]
    {
        let program_data =
            std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".to_string());
        let redundant_config = std::path::PathBuf::from(program_data)
            .join("Auroweave")
            .join("config.json");
        if redundant_config.exists() {
            let _ = std::fs::remove_file(redundant_config);
        }
    }

    // 步骤3: 获取旧版 Tauri 默认配置目录
    let old_dir = match app_handle.path().app_config_dir() {
        Ok(d) => d,
        Err(_) => return,
    };

    // 步骤4: 若旧目录不存在或与新目录相同，跳过迁移
    if !old_dir.exists() || old_dir == new_config_dir {
        return;
    }

    // 步骤5: 检查迁移标记文件，若已迁移过则跳过
    let migration_flag = new_config_dir.join(".migrated");
    if migration_flag.exists() {
        return;
    }

    info!(
        "[migrate] 检测到旧数据目录: {:?}，开始迁移至统一目录...",
        old_dir
    );

    // 步骤6: 逐个复制配置文件（仅在目标不存在时复制，避免覆盖）
    let files = vec!["config.json", "settings.json", "config.backup.json"];
    for file in files {
        let old_file = old_dir.join(file);
        let new_file = new_config_dir.join(file);
        if old_file.exists() && !new_file.exists() {
            match std::fs::copy(&old_file, &new_file) {
                Ok(_) => info!("[migrate] {} 迁移成功", file),
                Err(e) => warn!("[migrate] {} 迁移失败: {}", file, e),
            }
        }
    }

    // 步骤7: 写入迁移完成标记，避免重复迁移
    let _ = std::fs::write(&migration_flag, "migrated");
    info!("[migrate] 数据迁移完成，统一目录: {:?}", new_config_dir);
}

/// 根据当前设置应用核心运行模式（本地/服务模式 + TUN 开关）
///
/// 这是应用启动和模式切换时的核心编排函数，完整流程如下：
///
/// 1. **前置检查**：确认 config.json 存在，若不存在则自动创建默认配置（仅含 direct/block 出站）
/// 2. **重建配置**：根据最新 settings 重建 config.json
/// 3. **统一清理**：无论之前处于什么状态，先停止系统代理、TUN 计划任务、sing-box 进程
/// 4. **分支决策**：根据 run_mode 分为 service / local 两条路径
///
/// **service 模式路径**：
///   - 检查系统服务状态（未安装/已停止/运行中）
///   - 未安装或启动失败 → 回退为 local 模式（记录 fallback_reason）
///   - 服务就绪后同步配置到服务端
///   - 若 proxy_mode=direct 且 TUN 关闭 → 通知服务停止内核，直接返回
///   - fallback 路径：修改 run_mode=local 并持久化，再走 local 模式拉起逻辑
///
/// **local 模式路径**：
///   - 若 proxy_mode=direct 且 TUN 关闭 → sing-box 保持停止，直接返回
///   - TUN 启用：通过计划任务静默提权拉起 sing-box（需要管理员权限）
///     - 拉起失败 → 回退 tun_enabled=false，改用普通系统代理
///   - TUN 未启用：直接启动 sing-box 子进程 + 设置系统代理
///
/// **竞态修复**：每次修改 settings 时，先重新从磁盘读取最新值，修改后立即持久化，
/// 避免本地变量与磁盘不一致的竞态问题。
pub(crate) static APPLY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static APPLIED: std::sync::Mutex<Option<(u64, String, String)>> = std::sync::Mutex::new(None);
pub(crate) fn forget_applied() {
    *APPLIED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    crate::core::clash_api::invalidate_instance();
}

pub async fn apply_core_mode_with_fallback(app_handle: &tauri::AppHandle) -> Result<(), String> {
    // ---- 步骤1: 前置检查，确认 config.json 存在 ----
    let _apply = APPLY.lock().await;
    let result = apply_locked(app_handle).await;
    if result.is_err() {
        crate::system::proxy_guard::reconcile_soon();
    }
    result
}

pub(crate) async fn apply_locked(app_handle: &tauri::AppHandle) -> Result<(), String> {
    let config_dir = crate::get_config_dir();
    let config_path = config_dir.join("config.json");
    if !config_path.exists() {
        info!("[app] 尚未检测到 config.json，自动创建默认配置...");
        let settings = crate::commands::settings::settings_get_internal(app_handle);
        let default_config = crate::core::config_builder::generate_minimal_config(
            settings.mixed_port,
            settings.clash_api_port,
        );
        if let Ok(content) = serde_json::to_string_pretty(&default_config) {
            if let Err(e) = std::fs::write(&config_path, content) {
                error!("[app] 创建默认 config.json 失败: {}", e);
                return Err(format!("创建默认配置失败: {e}"));
            }
            info!("[app] 默认 config.json 已创建");
        } else {
            error!("[app] 序列化默认配置失败");
            return Err("序列化默认配置失败".into());
        }
    }

    // ---- 步骤2: 根据最新 settings 重建 config.json ----
    // 端口、TUN 等配置可能已变化，需要重建后再拉起（失败记录详情，不再静默丢弃）
    crate::commands::settings::rebuild_config_from_settings(app_handle)
        .map_err(|e| e.to_string())?;
    let mut settings = crate::commands::settings::settings_get_internal(app_handle);

    // 自动降级恢复：上次因一次性故障（慢机器/杀软扫描超时）被自动回退 local 时，
    // 本次启动仍先按服务模式尝试；再次失败才真正降级——旧实现首次失败即把
    // run_mode 永久写死为 local，造成「模式抖动后永不恢复服务模式」。
    let auto_retry_service =
        settings.core.run_mode == "local" && settings.core.service.last_fallback_reason.is_some();
    if auto_retry_service {
        info!(
            "[app] 上次曾自动回退 local（原因: {:?}），本次重试服务模式",
            settings.core.service.last_fallback_reason
        );
        // 仅修改本次尝试的判定；成功路径持久化 run_mode=service 并清除原因，
        // 失败路径在 fallback 块中恢复持久化 run_mode=local
        settings.core.run_mode = "service".to_string();
    }

    let sm = app_handle
        .state::<Arc<crate::core::sidecar::SidecarManager>>()
        .inner()
        .clone();
    let path_str = config_path.to_string_lossy().to_string();

    info!(
        "[app] 检测到 config.json，当前运行模式: {}",
        settings.core.run_mode
    );

    // ---- 步骤3: 统一清理旧状态 ----
    // 无论之前处于什么模式，先释放系统代理、停止 sing-box 进程
    // Windows 额外停止计划任务 TUN
    // 使用静默模式清理，避免启动时弹出 macOS 密码框（后续设置新代理时会覆盖旧设置）
    //
    // 判据必须是"系统里实际是否存在我们的残留"，而不是进程内的期望态标志：
    // `is_desired_enabled()` 是 static AtomicBool，冷启动时恒为 false——上一进程
    // 是崩溃退出还是被资源管理器强杀，都无法跨进程传递这个状态。用它当闸门会让
    // 本步在**唯一需要它的场景**（上次没来得及清理）里恒不执行，残留代理只能等
    // 30s 后的守护才收敛，期间整机断网（F1）。
    //
    // 归属判定用 is_own_proxy_endpoint（读上次实际写入的端点，端口改过也
    // 不失配）+ 字段态判定（开关已关但 ProxyServer 仍脏），二者任一命中即清理。
    //
    // 性能：networksetup 批量子进程调用 150-400ms，故先做归属判定，
    // 确认确有残留才真正执行关闭/还原；无残留时零开销（绝大多数启动）。
    // 代价：确有残留时会多付一次探测（with_backup 内部会重算归属），
    // 但那本就是异常路径，换来常见路径完全零开销——值得。
    let direct = settings.proxy_mode == "direct" && !settings.tun_enabled;
    let signature = crate::commands::settings::config_file_hash().map(|hash| {
        (
            hash,
            settings.core.run_mode.clone(),
            settings.inbound_mode.clone(),
        )
    });
    if !direct {
        let candidate = std::fs::read(&config_path).map_err(|e| e.to_string())?;
        core_readiness::Endpoint::parse(&candidate)?;
        let bin = crate::core::sidecar::SidecarManager::resolve_binary_path()
            .map_err(|e| e.to_string())?;
        core_readiness::validate(&bin, &candidate).await?;
        if std::fs::read(&config_path).ok().as_ref() != Some(&candidate) {
            return Err("配置在检查时发生变化，请使用最新配置重试".into());
        }
        let unchanged =
            signature.is_some() && signature == *APPLIED.lock().unwrap_or_else(|e| e.into_inner());
        if unchanged
            && crate::core::sidecar::ready(settings.clash_api_port, settings.mixed_port).await
            && (!settings.tun_enabled || tun_present())
        {
            return finish_takeover(app_handle, &settings);
        }
    }
    forget_applied();
    {
        // 目标态将继续持有系统代理（非直连/TUN）时，端点指向我们的代理状态
        // （无论开关态还是字段态判据）不是崩溃残留，而是我们自己的活的代理
        // ——关掉再重开纯属 churn：每次订阅切换/内核重启都白付 2-4s
        // networksetup 往返，还平添一个断网窗口（2026-10-16 实录：切换聚合
        // 6s 里 4s 耗在系统代理反复开关）。收尾的 set_system_proxy 会把
        // 正确配置（含端口变更）重写一遍，正确性不受影响。
        // 端口变更场景下 is_own_proxy_endpoint（按当前 mixed_port 判定）
        // 为 false，仍走清理路径。
        let will_hold_proxy = settings.proxy_mode != "direct" || settings.tun_enabled;
        if !settings.tun_enabled {
            // 若本次目标态不启用 TUN，先静默清理可能残留的 macOS TUN 系统 DNS 接管
            crate::system::sysproxy::restore_macos_tun_dns_silent();
        }
        let residual_switch =
            crate::system::sysproxy::is_own_proxy_endpoint(app_handle, settings.mixed_port);
        let residual_field = crate::system::sysproxy::is_proxy_field_polluted(app_handle);
        let own_live_proxy = residual_switch && will_hold_proxy;
        let need_cleanup = !own_live_proxy && (residual_switch || residual_field);
        if need_cleanup {
            info!(
                "[app] 启动前检测到上次残留（开关态: {}，字段态: {}），执行静默清理",
                residual_switch, residual_field
            );
            // 走静默版 with_backup：字段污染时同样需要还原原配置，
            // 且内含回读校验，能暴露"以为清干净了其实没清"。
            // 必须用 _silent：普通版在 macOS 上会经 osascript 弹密码框，
            // 而启动期清理的既定约束是静默完成、不打扰用户
            if let Err(e) =
                crate::system::sysproxy::set_system_proxy_with_backup_silent(app_handle, false, 0)
            {
                // 失败不静默：残留代理 = 整机断网，必须留下线索
                // （真正的兜底在 direct 快速路径的 finalize_direct_release）
                error!("[app] 启动前清理系统代理失败: {}", e);
            }
        }
    }
    sm.stop().await.map_err(|e| e.to_string())?;

    if settings.core.run_mode == "service" && direct {
        let response = crate::core::ipc_client::send_ipc_request("SHUTDOWN_CORE", None).await?;
        if !response.success {
            return Err(response.error.unwrap_or_else(|| "无法停止服务内核".into()));
        }
        return finalize_direct_release(app_handle, &sm, &path_str, settings.mixed_port);
    }
    if settings.core.run_mode == "service" {
        // ============ 服务模式路径 ============
        // ---- 步骤4a: 服务模式分支 ----
        // 检查系统服务状态，决定是直接使用服务还是回退本地模式
        let status = crate::system::service_control::query_service_status().unwrap_or_default();
        info!("[app] 系统服务当前状态: {}", status);

        let mut fallback = false;
        if status == "not_installed" {
            // 情况1: 服务未安装 → 记录原因，回退 local 模式
            warn!("[app] 系统服务未安装，回退为本地运行模式");
            // 原子更新：重新读取最新 settings 再修改，避免竞态
            persist_settings_patch(app_handle, |s| {
                s.core.service.last_fallback_reason = Some("not_installed".to_string());
            });
            fallback = true;
        } else {
            // 情况2: 服务已安装，尝试启动并同步配置
            if status == "stopped" {
                // 服务已停止，先启动服务
                info!("[app] 系统服务已停止，正在启动...");
                if let Err(e) = crate::system::service_control::start_service() {
                    error!("[app] 系统服务启动失败: {}，回退为本地运行模式", e);
                    persist_settings_patch(app_handle, |s| {
                        s.core.service.last_fallback_reason = Some("start_failed".to_string());
                    });
                    fallback = true;
                }
            }
            if !fallback {
                // 服务就绪后等待 IPC 管道就绪再同步配置：
                // 固定 500ms 在慢速机器上可能不足，改为 100ms/300ms/500ms 三次退避重试
                if !wait_for_service_ipc_ready().await {
                    error!("[app] 系统服务 IPC 管道未就绪，回退为本地运行模式");
                    persist_settings_patch(app_handle, |s| {
                        s.core.service.last_fallback_reason = Some("sync_failed".to_string());
                    });
                    fallback = true;
                } else {
                    info!("[app] 向系统服务同步配置文件...");
                    if let Err(e) =
                        crate::commands::settings::sync_config_to_service(app_handle).await
                    {
                        error!("[app] 配置同步至服务失败: {}，回退为本地运行模式", e);
                        persist_settings_patch(app_handle, |s| {
                            s.core.service.last_fallback_reason = Some("sync_failed".to_string());
                        });
                        fallback = true;
                    }
                }
            }
        }

        if fallback {
            // ---- 步骤4a-2: 服务模式失败，回退 local 模式拉起 ----
            // 本次会话按 local 拉起；持久化 run_mode=local + 失败原因。
            // 下次启动若 last_fallback_reason 仍有值会先重试服务模式（自动
            // 降级恢复），慢机器的一次性超时不再造成永久模式降级。
            persist_settings_patch(app_handle, |s| {
                s.core.run_mode = "local".to_string();
            });
            settings = crate::commands::settings::settings_get_internal(app_handle);
            if settings.core.run_mode != "local" {
                return Err("回退本地模式时未能保存设置".into());
            }
        } else {
            if auto_retry_service {
                persist_settings_patch(app_handle, |s| {
                    s.core.run_mode = "service".into();
                    s.core.service.last_fallback_reason = None;
                });
            }
            wait_ready(&settings).await?;
            finish_takeover(app_handle, &settings)?;
            *APPLIED.lock().unwrap_or_else(|e| e.into_inner()) = signature;
            return Ok(());
        }
    }

    #[cfg(windows)]
    if let Err(e) = crate::system::service_control::stop_direct_tun_task().await {
        warn!("[app] 清理旧计划任务失败: {e}");
    }
    if direct {
        return finalize_direct_release(app_handle, &sm, &path_str, settings.mixed_port);
    }
    if settings.tun_enabled {
        #[cfg(windows)]
        let started = crate::system::service_control::run_direct_tun_task(app_handle)
            .map_err(|e| e.to_string());
        #[cfg(not(windows))]
        let started = sm.start(&path_str).await.map_err(|e| e.to_string());
        let result = match started {
            Ok(()) => wait_ready(&settings).await,
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            warn!("[app] TUN 未就绪，重建普通代理配置后重试: {e}");
            #[cfg(windows)]
            cleanup_tun_task_before_fallback().await;
            sm.stop().await.map_err(|e| e.to_string())?;
            persist_settings_patch(app_handle, |s| {
                s.tun_enabled = false;
                s.inbound_mode = "system".into();
            });
            settings = crate::commands::settings::settings_get_internal(app_handle);
            if settings.tun_enabled {
                return Err("无法关闭 TUN，取消回退".into());
            }
            crate::commands::settings::rebuild_config_from_settings(app_handle)
                .map_err(|e| e.to_string())?;
            let bin = crate::core::sidecar::SidecarManager::resolve_binary_path()
                .map_err(|e| e.to_string())?;
            core_readiness::validate(
                &bin,
                &std::fs::read(&config_path).map_err(|e| e.to_string())?,
            )
            .await?;
            sm.start(&path_str)
                .await
                .map_err(|err| format!("TUN 启动失败 ({e})，普通代理回退失败 ({err})"))?;
        }
    } else {
        sm.start(&path_str)
            .await
            .map_err(|e| format!("启动内核进程失败: {e}"))?;
    }
    finish_takeover(app_handle, &settings)?;
    *APPLIED.lock().unwrap_or_else(|e| e.into_inner()) =
        crate::commands::settings::config_file_hash()
            .map(|h| (h, settings.core.run_mode, settings.inbound_mode));
    Ok(())
}

pub(crate) fn tun_present() -> bool {
    // 绑定指定隧道地址，兼容 macOS 自动命名的 utun。
    std::net::UdpSocket::bind(("172.19.0.1", 0)).is_ok()
}

async fn wait_ready(settings: &crate::commands::settings::AppSettings) -> Result<(), String> {
    let endpoint = core_readiness::Endpoint::new(
        settings.clash_api_port,
        settings.mixed_port,
        crate::core::clash_api::get_clash_api_secret(),
    )?;
    let until = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    while tokio::time::Instant::now() < until {
        if endpoint.ready().await && (!settings.tun_enabled || tun_present()) {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
    Err("控制接口、mixed 握手或 TUN 地址未就绪".into())
}

pub(crate) fn finish_takeover(
    app: &tauri::AppHandle,
    settings: &crate::commands::settings::AppSettings,
) -> Result<(), String> {
    use crate::system::sysproxy::*;
    if settings.tun_enabled {
        ensure_system_proxy_disabled(app)?;
        if !tun_present() {
            return Err("TUN 接管地址尚不可用".into());
        }
        set_macos_tun_dns();
    } else {
        restore_macos_tun_dns_silent();
        if settings.inbound_mode == "none" {
            ensure_system_proxy_disabled(app)?;
        } else {
            let port = settings.mixed_port;
            let result = set_system_proxy_with_backup(app, true, port);
            if result.is_err() || !get_system_proxy_status() || !is_own_proxy_endpoint(app, port) {
                crate::system::proxy_guard::set_desired(false);
                let reason = result
                    .err()
                    .unwrap_or_else(|| "写入代理后回读不一致".into());
                if is_own_proxy_endpoint(app, port) || is_proxy_field_polluted(app) {
                    set_system_proxy_with_backup_silent(app, false, 0)
                        .map_err(|e| format!("{reason}，还原失败: {e}"))?;
                }
                return Err(reason);
            }
        }
    }
    crate::probe::spawn_probe_lifecycle_sync(app);
    Ok(())
}

fn finalize_direct_release(
    app_handle: &tauri::AppHandle,
    sm: &Arc<crate::core::sidecar::SidecarManager>,
    config_path: &str,
    port: u16,
) -> Result<(), String> {
    crate::system::sysproxy::restore_macos_tun_dns_silent();
    match crate::system::sysproxy::ensure_system_proxy_disabled(app_handle) {
        Ok(()) => Ok(()),
        Err(e) => {
            error!("[app] 系统代理未能关闭: {}（残留代理端口 {}）", e, port);
            spawn_core_only(sm.clone(), config_path.to_string());
            Err(format!(
                "{}；已临时保留内核运行以避免断网，请重新关闭或在系统设置中手动关闭代理",
                e
            ))
        }
    }
}

/// 原子性地更新 settings：读取最新值 → 应用闭包修改 → 持久化保存
///
/// 解决竞态问题：避免使用过期的本地 settings 变量直接修改并保存，
/// 而是每次都从磁盘读取最新值，确保并发修改不会互相覆盖。
/// 持久化经由 update_settings_internal：acquire_persist_lock 串行化 + 原子写入（tmp + rename）。
fn persist_settings_patch<F>(app_handle: &tauri::AppHandle, patch_fn: F)
where
    F: FnOnce(&mut crate::commands::settings::AppSettings),
{
    let mut settings = crate::commands::settings::settings_get_internal(app_handle);
    patch_fn(&mut settings);
    let patch_value = match serde_json::to_value(&settings) {
        Ok(v) => v,
        Err(e) => {
            // 序列化失败时不写盘（比旧实现的空对象兜底更安全：宁可不改也不清空）
            error!("[app] 持久化 settings 序列化失败，跳过本次更新: {}", e);
            return;
        }
    };
    if let Err(e) = crate::commands::settings::update_settings_internal(app_handle, patch_value) {
        error!("[app] 持久化 settings 更新失败: {}", e);
    }
}

/// 等待系统服务 IPC 管道就绪（带退避的 6 次重试，总时长约 5s）
///
/// 旧实现 3 次（100/300/500ms，总约 900ms）在慢机器/杀软扫描 AuroDaemon.exe
/// 时大概率不足——StartServiceW 在 StartPending 即返回，服务进程冷启动可能
/// 需要 2~5s。等待不足会把本可成功的服务模式误降级为 local。
async fn wait_for_service_ipc_ready() -> bool {
    const BACKOFFS_MS: [u64; 6] = [100, 200, 400, 800, 1600, 2000];
    for delay in BACKOFFS_MS {
        tokio::time::sleep(tokio::time::Duration::from_millis(delay)).await;
        // 用一次轻量 GET_STATUS 探测 IPC 管道可用性（成功即视为就绪）
        if crate::core::ipc_client::send_ipc_request("GET_STATUS", None)
            .await
            .is_ok()
        {
            return true;
        }
    }
    false
}

/// 直连释放失败时保留可用的本地监听，避免残留代理造成断网。
fn spawn_core_only(sm: Arc<crate::core::sidecar::SidecarManager>, path: String) {
    tokio::spawn(async move {
        if let Err(e) = sm.start(&path).await {
            error!(
                "[app] 兜底拉起内核失败（系统代理残留且无内核，网络不可用）: {}",
                e
            );
        }
    });
}

/// 确认降级前先取消可能延迟启动的计划任务。
#[cfg(target_os = "windows")]
async fn cleanup_tun_task_before_fallback() {
    warn!("[app] TUN 计划任务等待超时，先清理计划任务内核再降级为系统代理");
    if let Err(e) = crate::system::service_control::stop_direct_tun_task().await {
        warn!("[app] 超时收尾清理计划任务 TUN 残留失败: {}", e);
    }
    tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
}
