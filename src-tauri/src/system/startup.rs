use std::sync::Arc;
use tauri::Manager;
use log::{info, warn, error};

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
        let program_data = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".to_string());
        let redundant_config = std::path::PathBuf::from(program_data).join("Auroweave").join("config.json");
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

    info!("[migrate] 检测到旧数据目录: {:?}，开始迁移至统一目录...", old_dir);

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
pub async fn apply_core_mode_with_fallback(
    app_handle: &tauri::AppHandle,
) -> Result<(), String> {
    // ---- 步骤1: 前置检查，确认 config.json 存在 ----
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
                return Ok(());
            }
            info!("[app] 默认 config.json 已创建");
        } else {
            error!("[app] 序列化默认配置失败");
            return Ok(());
        }
    }

    // ---- 步骤2: 根据最新 settings 重建 config.json ----
    // 端口、TUN 等配置可能已变化，需要重建后再拉起（失败记录详情，不再静默丢弃）
    if let Err(e) = crate::commands::settings::rebuild_config_from_settings(app_handle) {
        error!("[app] 重建 config.json 失败（将以现有配置继续启动）: {}", e);
    }
    // 每次读取最新的 settings，避免使用过期的本地缓存
    let mut settings = crate::commands::settings::settings_get_internal(app_handle);

    // 自动降级恢复：上次因一次性故障（慢机器/杀软扫描超时）被自动回退 local 时，
    // 本次启动仍先按服务模式尝试；再次失败才真正降级——旧实现首次失败即把
    // run_mode 永久写死为 local，造成「模式抖动后永不恢复服务模式」。
    let auto_retry_service = settings.core.run_mode == "local"
        && settings.core.service.last_fallback_reason.is_some();
    if auto_retry_service {
        info!(
            "[app] 上次曾自动回退 local（原因: {:?}），本次重试服务模式",
            settings.core.service.last_fallback_reason
        );
        // 仅修改本次尝试的判定；成功路径持久化 run_mode=service 并清除原因，
        // 失败路径在 fallback 块中恢复持久化 run_mode=local
        settings.core.run_mode = "service".to_string();
    }

    let sm = app_handle.state::<Arc<crate::core::sidecar::SidecarManager>>().inner().clone();
    let path_str = config_path.to_string_lossy().to_string();

    info!("[app] 检测到 config.json，当前运行模式: {}", settings.core.run_mode);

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
            if let Err(e) = crate::system::sysproxy::set_system_proxy_with_backup_silent(
                app_handle,
                false,
                0,
            ) {
                // 失败不静默：残留代理 = 整机断网，必须留下线索
                // （真正的兜底在 direct 快速路径的 finalize_direct_release）
                error!("[app] 启动前清理系统代理失败: {}", e);
            }
        }
    }
    let _ = sm.stop().await;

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
                    if let Err(e) = crate::commands::settings::sync_config_to_service(app_handle).await {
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
            info!("[app] 已回退为本地运行模式，开始 local 模式拉起流程...");

            // 重新读取最新 settings 进行后续判断
            let fb_settings = crate::commands::settings::settings_get_internal(app_handle);
            let port = fb_settings.mixed_port;

            if fb_settings.tun_enabled {
                // local 模式 + TUN
                #[cfg(target_os = "windows")]
                {
                    // Windows: 通过计划任务静默提权拉起 sing-box TUN
                    if let Err(e) = crate::system::service_control::stop_direct_tun_task().await {
                        warn!("[app] 回退前清理计划任务 TUN 残留失败: {}", e);
                    }
                    if let Err(e) = crate::system::service_control::run_direct_tun_task(app_handle) {
                        error!("[app] 回退直接模式时静默拉起 TUN 失败: {}", e);
                        persist_settings_patch(app_handle, |s| { s.tun_enabled = false; });
                        spawn_local_start(app_handle, sm.clone(), path_str.clone(), port);
                    } else {
                        info!("[app] 回退直接模式 TUN 计划任务触发成功，等待进程启动...");
                        if !wait_for_singbox_running().await {
                            error!("[app] 本地运行模式下静默提权启动 TUN 失败: 进程未运行");
                            #[cfg(target_os = "windows")]
                            cleanup_tun_task_before_fallback().await;
                            persist_settings_patch(app_handle, |s| { s.tun_enabled = false; });
                            spawn_local_start(app_handle, sm.clone(), path_str.clone(), port);
                        }
                    }
                }
                #[cfg(target_os = "macos")]
                {
                    // macOS: sing-box 通过 SUID 机制获得 root 特权，统一通过 sm.start 拉起
                    if let Err(e) = sm.start(&path_str).await {
                        error!("[app] 回退模式启动 sing-box TUN 失败: {}", e);
                        persist_settings_patch(app_handle, |s| { s.tun_enabled = false; });
                        spawn_local_start(app_handle, sm.clone(), path_str.clone(), port);
                    } else {
                        enforce_tun_invariant(app_handle);
                    }
                }
                #[cfg(target_os = "linux")]
                {
                    // Linux: 直接启动 sing-box（TUN 需要应用以特权运行或使用 sudo）
                    if let Err(e) = sm.start(&path_str).await {
                        error!("[app] 回退模式启动 sing-box TUN 失败: {}", e);
                        persist_settings_patch(app_handle, |s| { s.tun_enabled = false; });
                        spawn_local_start(app_handle, sm.clone(), path_str.clone(), port);
                    }
                }
            } else {
                // local 模式无 TUN：直接启动子进程
                let _ = sm.start(&path_str).await;
                if let Err(e) =
                    crate::system::sysproxy::set_system_proxy_with_backup(app_handle, true, port)
                {
                    error!(
                        "[app] 回退模式设置系统代理失败（内核已起但流量未接管）: {}",
                        e
                    );
                }
            }
            // 内核已拉起：探测面快照可能与新配置脱节（配置在内核停止期间被
            // 订阅操作改写过），补一次幂等刷新对齐 tag 集
            crate::probe::spawn_pipeline_refresh(app_handle);
            return Ok(());
        }

        // ---- 步骤4a-1: 服务模式成功路径上的直连快速路径 ----
        // 放在 fallback 处理之后：若服务未安装/启动/同步失败，先走 run_mode=local 回退，
        // 再判断 direct 快速路径，避免"提前 return 导致回退永不发生"。
        // （direct 快速路径仅由成功的服务模式处理：通知服务停止内核即可，无需拉起）
        let current_settings = crate::commands::settings::settings_get_internal(app_handle);
        if current_settings.proxy_mode == "direct" && !current_settings.tun_enabled {
            info!("[app] 服务模式下：系统处于直连且TUN关闭，通知服务停止内核");
            let _ = crate::core::ipc_client::send_ipc_request("SHUTDOWN_CORE", None).await;
            crate::system::sysproxy::restore_macos_tun_dns_silent();
            // 收尾同 local 路径：内核都要停了，系统代理必须回读校验为已关闭
            return crate::system::sysproxy::ensure_system_proxy_disabled(app_handle);
        }

        // ---- 步骤4a-3: 服务模式成功，设置系统代理 ----
        info!("[app] 配置已成功同步至系统服务");
        // 服务模式就绪：持久化 run_mode=service 并清除自动回退原因，
        // 使「自动降级恢复」在下次启动不再误重试
        if auto_retry_service {
            persist_settings_patch(app_handle, |s| {
                s.core.run_mode = "service".to_string();
                s.core.service.last_fallback_reason = None;
            });
        }
        let final_settings = crate::commands::settings::settings_get_internal(app_handle);
        if final_settings.tun_enabled {
            enforce_tun_invariant(app_handle);
        } else if final_settings.inbound_mode == "none" {
            // 仅代理模式（none）：仅作为代理端口服务，不接管系统网络
            crate::system::sysproxy::restore_macos_tun_dns_silent();
            let _ = crate::system::sysproxy::ensure_system_proxy_disabled(app_handle);
            info!("[app] 服务模式处于仅代理模式 (none)，系统代理保持关闭");
        } else {
            crate::system::sysproxy::restore_macos_tun_dns_silent();
            if let Err(e) = crate::system::sysproxy::set_system_proxy_with_backup(
                app_handle,
                true,
                final_settings.mixed_port,
            ) {
                error!("[app] 服务模式设置系统代理失败: {}", e);
            }
        }
    } else {
        // ---- 步骤4b: 本地直接运行模式分支 ----
        info!("[app] 直接运行模式 | TUN 已启用: {}", settings.tun_enabled);

        // Windows：清理可能残留的 TUN 计划任务内核。
        // 严禁提前到 run_mode 分支判断之前无条件调用——该函数按进程名
        // 强杀 aurodaemon/sing-box，而服务模式的宿主正是 AuroDaemon.exe，
        // 无条件调用等于每次启动/改设置/订阅刷新都先杀掉系统服务再重启，
        // 人为放大每次变更的断流窗口，还可能导致服务模式被误降级。
        #[cfg(target_os = "windows")]
        if let Err(e) = crate::system::service_control::stop_direct_tun_task().await {
            warn!("[app] 启动前清理计划任务 TUN 残留失败: {}", e);
        }

        // 直连且 TUN 关闭 → sing-box 保持停止，完全释放网络
        // 这是纯直连模式，不启动任何代理进程
        if settings.proxy_mode == "direct" && !settings.tun_enabled {
            info!("[app] 系统处于直连且TUN关闭，sing-box 保持停止");
            return finalize_direct_release(app_handle, &sm, &path_str, settings.mixed_port);
        }

        let port = settings.mixed_port;

        if settings.tun_enabled {
            // local 模式 + TUN
            #[cfg(target_os = "windows")]
            {
                // Windows: 通过计划任务静默提权拉起 sing-box TUN
                if let Err(e) = crate::system::service_control::run_direct_tun_task(app_handle) {
                    error!("[app] 启动时直接模式下静默拉起 TUN 失败: {}", e);
                    persist_settings_patch(app_handle, |s| { s.tun_enabled = false; });
                    spawn_local_start(app_handle, sm.clone(), path_str.clone(), port);
                    return Err(format!("静默提权任务启动失败，已回退为普通系统代理模式: {}", e));
                } else {
                    info!("[app] 计划任务 TUN 触发成功，等待进程启动...");
                    if wait_for_singbox_running().await {
                        info!("[app] 本地运行模式下通过计划任务静默提权启动 TUN 成功");
                    } else {
                        error!("[app] 本地运行模式下静默提权启动 TUN 失败: 进程未运行");
                        #[cfg(target_os = "windows")]
                        cleanup_tun_task_before_fallback().await;
                        persist_settings_patch(app_handle, |s| { s.tun_enabled = false; });
                        spawn_local_start(app_handle, sm.clone(), path_str.clone(), port);
                        return Err("计划任务启动成功，但内核进程未见运行（可能配置错误或防病毒扫描延迟），已回退为系统代理".to_string());
                    }
                }
            }
            #[cfg(target_os = "macos")]
            {
                // macOS: sing-box 通过 SUID 机制获得 root 特权，统一通过 sm.start 拉起（永久免密）
                if let Err(e) = sm.start(&path_str).await {
                    error!("[app] macOS 启动 sing-box TUN 失败: {}", e);
                    persist_settings_patch(app_handle, |s| { s.tun_enabled = false; });
                    spawn_local_start(app_handle, sm.clone(), path_str.clone(), port);
                    return Err(format!("TUN 模式启动失败: {}", e));
                }
            }
            #[cfg(target_os = "linux")]
            {
                // Linux: 直接启动 sing-box（TUN 需要应用以特权运行或使用 sudo）
                info!("[app] Linux 直接启动 sing-box TUN 模式");
                if let Err(e) = sm.start(&path_str).await {
                    error!("[app] 启动 sing-box TUN 失败: {}", e);
                    persist_settings_patch(app_handle, |s| { s.tun_enabled = false; });
                    spawn_local_start(app_handle, sm.clone(), path_str.clone(), port);
                    return Err(format!("TUN 启动失败（可能需要管理员权限），已回退为系统代理: {}", e));
                }
            }

            // 三条平台分支走到这里 = TUN 已成功接管
            enforce_tun_invariant(app_handle);
        } else {
            // local 模式无 TUN：直接启动 sing-box 子进程
            if let Err(e) = sm.start(&path_str).await {
                warn!("[app] 启动 sing-box 失败: {}", e);
                return Err(format!("启动内核进程失败: {}", e));
            } else {
                info!("[app] sing-box 进程已拉起");
                if settings.inbound_mode == "none" {
                    // 仅代理模式（none）：仅监听代理端口，不修改系统代理
                    crate::system::sysproxy::restore_macos_tun_dns_silent();
                    let _ = crate::system::sysproxy::ensure_system_proxy_disabled(app_handle);
                    info!("[app] 处于仅代理模式 (none)，系统代理保持关闭");
                } else if let Err(e) =
                    crate::system::sysproxy::set_system_proxy_with_backup(app_handle, true, port)
                {
                    error!("[app] 设置系统代理失败（内核已运行但流量未接管）: {}", e);
                }
            }
        }
    }

    // 内核成功接管（含服务模式与本地模式）后补一次幂等的探测面刷新：
    // 内核停止期间 config.json 可能已被订阅切换等路径改写，探测面留旧快照
    // 会让批量测延迟/解锁与内核 tag 零交集（2026-10-23 实录）
    crate::probe::spawn_pipeline_refresh(app_handle);
    Ok(())
}

/// TUN 接管的系统代理不变式：系统代理必须关闭
///
/// TUN 已在网卡层接管全部流量，系统代理同时开启会造成"双开"：流量先被 TUN
/// 抓一次，再被系统代理送进 mixed 端口二次接管，表现为状态混乱、连接重复、
/// 部分应用不走代理。
///
/// 此前 local TUN 分支与 config_editor 的 TUN 分支都不碰系统代理，只依赖启动
/// 流程开头的清理（且被进程内期望态门控），"应用重启 + 有残留"的组合下会在
/// 切换瞬间出现双开窗口。统一用 ensure_system_proxy_disabled 做回读校验，
/// 且在 TUN 已接管后再执行一次，避免启动期清理与本次接管之间的时间差。
fn enforce_tun_invariant(app_handle: &tauri::AppHandle) {
    if let Err(e) = crate::system::sysproxy::ensure_system_proxy_disabled(app_handle) {
        error!("[app] TUN 接管要求关闭系统代理，但关闭失败（双开风险）: {}", e);
    }
    // macOS TUN 模式下同步将系统 DNS 指向 172.19.0.2（TUN 对端），
    // 强制 mDNSResponder 流量走 utun 隧道，彻底避免物理网卡 DNS 抢答投毒与 IPv6 泄漏
    crate::system::sysproxy::set_macos_tun_dns();
}

/// 直连模式收尾：关停系统代理 + 回读校验残留 + 兜底保网
///
/// 系统代理停在 127.0.0.1 而内核已停 = 整机断网，因此"关闭代理"必须以
/// **回读校验**为成功判据（见 sysproxy::ensure_system_proxy_disabled）。
/// 万一关不掉（用户拒绝提权 / 个别网络服务拒绝写入），这里兜底把内核拉起：
/// 系统代理本就指向本地 mixed 端口，内核在则网络照常可用，绝不留下
/// "代理还开着、内核却没了"的静默断网状态，同时把失败原因上抛给调用方。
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
        if crate::core::ipc_client::send_ipc_request("GET_STATUS", None).await.is_ok() {
            return true;
        }
    }
    false
}

/// 在后台异步启动 sing-box 子进程并设置系统代理
///
/// 用于 TUN 拉起失败后的回退场景：在后台 spawn 一个任务启动普通代理模式，
/// 避免阻塞当前调用链。
fn spawn_local_start(
    app_handle: &tauri::AppHandle,
    sm: Arc<crate::core::sidecar::SidecarManager>,
    path: String,
    port: u16,
) {
    let handle = app_handle.clone();
    tokio::spawn(async move {
        crate::system::sysproxy::restore_macos_tun_dns_silent();
        let _ = sm.start(&path).await;
        // 走带快照的入口：TUN 回退同样是一次"接管"，必须先记录用户原配置
        if let Err(e) = crate::system::sysproxy::set_system_proxy_with_backup(&handle, true, port) {
            error!("[app] TUN 回退为系统代理时设置失败（用户以为已接管）: {}", e);
        }
    });
}

/// 仅拉起内核，**不触碰系统代理**
///
/// 与 spawn_local_start 的区别：系统代理已经处于开启态（且关不掉），
/// 此处要做的只是让 127.0.0.1:mixed_port 上有人监听，避免整机断网。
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

/// 轮询等待 sing-box 进程启动（最多 10 秒）
///
/// 在通过计划任务静默提权启动 TUN 后，需要等待进程实际运行起来。
/// 每 200ms 检测一次，最多检测 50 次（共 10 秒）。旧实现 5 秒在杀软扫描
/// AuroDaemon.exe 的机器上不足——超时即降级会造成「计划任务内核稍后启动，
/// 与降级拉起的 sidecar 实例争抢端口」的双内核竞争。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
async fn wait_for_singbox_running() -> bool {
    for _ in 0..50 {
        tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;
        if crate::system::service_control::query_singbox_process_running() {
            return true;
        }
    }
    false
}

/// TUN 计划任务等待超时后的收尾：先清理计划任务内核再降级
///
/// 降级前必须 `schtasks /end` + 按名清场：计划任务可能仍在冷启动（杀软扫描），
/// 直接 spawn_local_start 会稍后与新 sidecar 实例争抢 mixed/clash 端口。
#[cfg(target_os = "windows")]
async fn cleanup_tun_task_before_fallback() {
    warn!("[app] TUN 计划任务等待超时，先清理计划任务内核再降级为系统代理");
    if let Err(e) = crate::system::service_control::stop_direct_tun_task().await {
        warn!("[app] 超时收尾清理计划任务 TUN 残留失败: {}", e);
    }
    tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
}
