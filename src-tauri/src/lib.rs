/// Auroweave — Rust 库入口
/// 作者: TanXiang
pub mod error;
pub mod commands;
pub mod core;
pub mod core_paths;
pub mod fs_utils;
pub mod probe;
pub mod speedtest;
pub mod system;

use core::sidecar::SidecarManager;
use speedtest::scheduler::SpeedTestScheduler;
use commands::unlock_check::UnlockCheckScheduler;
use probe::scheduler::{ProbeConfig, ProbeScheduler};
use std::sync::Arc;
use tauri::{Emitter, Manager};

/// 获取统一数据根目录：Windows 为 C:\ProgramData\Auroweave，macOS 为 ~/Library/Application Support/Auroweave
/// 服务、GUI 主程序共用此目录，SYSTEM 用户和普通用户均可访问。
pub fn get_data_root() -> std::path::PathBuf {
    #[cfg(target_os = "windows")]
    {
        let program_data = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".to_string());
        std::path::PathBuf::from(program_data).join("Auroweave")
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
        std::path::PathBuf::from(home).join("Library").join("Application Support").join("Auroweave")
    }
    #[cfg(target_os = "linux")]
    {
        std::path::PathBuf::from("/var/lib/Auroweave")
    }
}

/// 获取配置子目录：%ProgramData%\Auroweave\config\
pub fn get_config_dir() -> std::path::PathBuf {
    get_data_root().join("config")
}

/// 获取日志子目录：%ProgramData%\Auroweave\logs\
pub fn get_log_dir() -> std::path::PathBuf {
    get_data_root().join("logs")
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 确保日志目录存在
    let log_dir = get_log_dir();
    let _ = std::fs::create_dir_all(&log_dir);

    let sidecar_manager = Arc::new(SidecarManager::new());
    let speedtest_scheduler = Arc::new(SpeedTestScheduler::new());
    let unlock_scheduler = Arc::new(UnlockCheckScheduler::new());
    // 探测调度器（轻平面）：常驻 test-core + 分层/抖动/退避的延迟测量（唯一真相源）。
    // 承载后台探测、手动延迟与解锁；与吞吐的重平面走不同端口段，二者可并存互不阻塞。
    let probe_scheduler = Arc::new(ProbeScheduler::new(ProbeConfig::default()));
    // 重平面：吞吐测量的常驻（空闲回收）专属内核。批量与单点共用同一实例，
    // 串行由 plane.acquire() 的时隙锁保证（取代原 TEST_CORE_GLOBAL_LOCK）。
    // 它的空闲巡检必须走 tauri::async_runtime::spawn（见 spawn_idle_reaper 注释），
    // 否则在 AppKit 不可 unwind 的回调里 panic → 应用启动即崩。
    let throughput_plane = Arc::new(speedtest::plane::ThroughputPlane::new());
    let throughput_plane_for_exit = throughput_plane.clone();
    let throughput_plane_for_setup = throughput_plane.clone();
    let probe_scheduler_for_exit = probe_scheduler.clone();

    tauri::Builder::default()
        .manage(sidecar_manager.clone())
        .manage(speedtest_scheduler.clone())
        .manage(unlock_scheduler.clone())
        .manage(probe_scheduler.clone())
        .manage(throughput_plane.clone())
        // 健康守卫句柄槽：setup 启动、订阅刷新补建（ensure_pipeline）、Exit 停止
        .manage(probe::GuardSlot::default())
        .manage(probe::LbSlot::default())
        // 注册单例插件，确保只运行一个实例
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            // 如果尝试启动新实例，统一走 show_main_window 恢复托盘隐藏态并聚焦
            system::tray::show_main_window(app);
        }))
        // tauri-plugin-log：前端+后端统一写入同一日志文件（清除插件默认目标，防止双写 %LocalAppData% LogDir）
        .plugin({
            let builder = tauri_plugin_log::Builder::new()
                .clear_targets()
                // 输出到统一数据根目录 logs/auroweave.log（追加模式）
                .target(tauri_plugin_log::Target::new(
                    tauri_plugin_log::TargetKind::Folder {
                        path: log_dir.clone(),
                        file_name: Some("auroweave".to_string()),
                    }
                ))
                // 同时输出到 Webview DevTools 控制台
                .target(tauri_plugin_log::Target::new(
                    tauri_plugin_log::TargetKind::Webview
                ));
            #[cfg(debug_assertions)]
            let builder = builder.target(tauri_plugin_log::Target::new(
                tauri_plugin_log::TargetKind::Stdout
            ));
            builder
        }
                // 日志级别：开发态 Debug 便于排查，生产态 Info 避免高频探测 Debug 刷爆日志轮转
                .level(if cfg!(debug_assertions) {
                    log::LevelFilter::Debug
                } else {
                    log::LevelFilter::Info
                })
                // Tauri 内部框架仅记录 Warn 以上，减少噪音
                .level_for("tauri", log::LevelFilter::Warn)
                .level_for("tao", log::LevelFilter::Warn)
                .level_for("wry", log::LevelFilter::Warn)
                // 网络底层库仅记录 Warn 以上，避免后台高频探测产生数十万条 Trace/Debug 淹没应用日志
                .level_for("reqwest", log::LevelFilter::Warn)
                .level_for("hyper", log::LevelFilter::Warn)
                .level_for("hyper_util", log::LevelFilter::Warn)
                .level_for("h2", log::LevelFilter::Warn)
                .level_for("rustls", log::LevelFilter::Warn)
                // 时区显式本地化：插件默认 UseUtc，与 singbox.log 的 +0800
                // 相差 8 小时——排障时两个日志对不上时间线（2026-10-13 实录：
                // 会话日志被误读成"凌晨 6 点的短会话"）。
                .timezone_strategy(tauri_plugin_log::TimezoneStrategy::UseLocal)
                // 轮转显式配置：插件默认 40KB + KeepOne（超限直接删除整个文件）。
                // Trace 级下一场 15 分钟的会话即可越界——[probe]/[selector]/[guard]
                // 的证据在排障前就被日志系统自己吃掉（2026-10-13 实录）。
                // 10MB + 保留 5 个历史档：单会话约 2 小时量级，跨天可追溯。
                .max_file_size(10 * 1024 * 1024)
                .rotation_strategy(tauri_plugin_log::RotationStrategy::KeepSome(5))
                .build()
        )
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        // 开机自启：macOS 走 LaunchAgent（login item），初始状态由 setup 阶段按设置同步
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        // 软件自更新：process 提供重启能力（下载安装完成后重启生效），
        // updater 负责比对 GitHub Release / endpoint 的版本与签名校验。
        // 两者必须同时注册，否则前端调 relaunch 会报插件未初始化。
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            commands::proxy::proxy_get_groups,
            commands::proxy::proxy_get_group_nodes,
            commands::proxy::proxy_select_node,
            commands::proxy::proxy_get_pipeline_status,
            commands::proxy::proxy_get_mode,
            commands::proxy::proxy_set_mode,
            commands::proxy::proxy_get_singbox_version,
            commands::proxy::proxy_close_connection,
            commands::proxy::proxy_close_all_connections,
            commands::proxy::proxy_close_proxied_connections,
            commands::proxy::proxy_connectivity_check,
            commands::ws_diag::diag_get_connection_timeline,
            commands::ws_diag::diag_ws_run,
            commands::ws_diag::diag_ws_cancel,
            commands::ws_diag::diag_ws_export_sanitized,
            commands::proxy::sysproxy_set,
            commands::proxy::app_restart_as_admin,
            commands::subscription::subscription_import,
            commands::subscription::subscription_import_content,
            commands::subscription::subscription_update_meta,
            commands::subscription::region_exclusions_apply,
            commands::subscription::load_balance_apply,
            commands::subscription::subscription_get_all,

            commands::subscription::subscription_delete,
            commands::subscription::subscription_delete_all,
            commands::subscription::subscription_refresh,
            commands::subscription::subscription_activate,
            commands::subscription::subscription_inspect,
            commands::subscription::custom_groups_apply,
            commands::subscription::ruleset_force_update,
            commands::subscription::ruleset_get_status,
            commands::settings::settings_get_all,
            commands::settings::settings_save,
            commands::settings::settings_inject_terminal_proxy,
            commands::settings::settings_export_diagnostic_log,
            commands::settings::inbound_mode_set,
            commands::settings::system_get_lan_ip,
            commands::settings::tun_set_enabled,
            commands::settings::service_query_status,
            commands::settings::service_install,
            commands::settings::service_uninstall,
            commands::settings::service_start,
            commands::settings::service_stop,
            commands::settings::service_read_log,
            commands::speedtest::speedtest_run_latency,
            commands::speedtest::speedtest_run_single,
            commands::speedtest::speedtest_run_batch,
            commands::speedtest::speedtest_cancel_batch,
            commands::speedtest::speedtest_cancel_latency,
            commands::speedtest::speedtest_get_results,
            commands::speedtest::speedtest_get_latency_results,
            commands::speedtest::speedtest_get_history,
            // AI 服务解锁检测
            commands::unlock_check::unlock_check_single,
            commands::unlock_check::unlock_check_batch,
            commands::unlock_check::unlock_check_cancel,
            commands::unlock_check::unlock_check_get_latest,
            commands::routing::routing_get_processes,
            commands::routing::routing_get_installed_apps,
            commands::routing::routing_pick_local_app,
            commands::routing::routing_get_process_icon,
            commands::routing::routing_get_app_rules,
            commands::routing::routing_save_app_rule,
            commands::routing::routing_get_custom_rules,
            commands::routing::routing_save_custom_rules,
            commands::routing::routing_add_custom_rule,
            commands::routing::routing_delete_custom_rule,
            commands::routing::routing_export_rules,
            commands::routing::routing_import_rules,
            commands::routing::routing_extract_parent_domain,
            // 日志管理命令

            commands::logging::log_read_app,
            commands::logging::log_read_service,
            commands::logging::log_read_kernel,
            commands::logging::log_clear_all,
            commands::settings::core_query_running,
            commands::settings::core_start,
            commands::settings::core_stop,
            // 流量统计命令
            commands::stats::get_traffic_history,
            commands::stats::get_app_traffic_stats,
            commands::stats::stats_clear_all,
            commands::settings::settings_restore_backup,
            // 分组测速配置更新（GroupEditModal 保存）
            commands::settings::group_update_config,
            // sing-box 内核版本检测与在线更新
            commands::singbox_update::core_check_singbox_update,
            commands::singbox_update::core_upgrade_singbox,
            // 内核升级进度回查（前端切页/重载后复原按钮进度）
            commands::singbox_update::core_upgrade_status,
            // 配置编辑器（plan-Q）：schema 导出 + 安全编辑
            commands::config_editor::config_export_schema,
            commands::config_editor::config_editor_load,
            commands::config_editor::config_editor_save,
            commands::config_editor::config_editor_restart_core,
            // ClashAPI 访问令牌（供前端 WebSocket 鉴权）
            core::clash_api::core_get_clash_secret,
            // 托盘实时网速同步
            system::tray::tray_update_traffic,
        ])


        .setup(move |app| {
            let main_window = app.get_webview_window("main")
                .expect("找不到主窗口，请检查 tauri.conf.json 中的窗口配置");

            // 重平面空闲巡检：一次点测速会装下全池入站，闲置 5 分钟后必须自己
            // 释放端口段，不能等下一次测速才发现要重建。放在 setup 内与其它
            // 后台循环同处一处；用 async_runtime::spawn 才与位置无关
            throughput_plane_for_setup.spawn_idle_reaper();

            // 初始化系统托盘与右键快捷菜单
            if let Err(e) = system::tray::setup_tray(app.handle()) {
                log::error!("[tray] 初始化托盘失败: {}", e);
            }

            // 开机自启状态校准：settings.auto_start 与系统注册（LaunchAgent）对齐
            let settings_for_autostart = commands::settings::settings_get_internal(app.handle());
            if let Err(e) = system::autostart::sync_autostart(app.handle(), settings_for_autostart.auto_start) {
                log::error!("[autostart] 启动时同步自启状态失败: {}", e);
            }

            // 监听窗口生命周期事件：关闭拦截至托盘 + 聚焦恢复 WebView2 可见态
            let handle_for_window = app.handle().clone();
            main_window.on_window_event(move |event| {
                match event {
                    tauri::WindowEvent::CloseRequested { api, .. } => {
                        let settings = commands::settings::settings_get_internal(&handle_for_window);
                        if settings.minimize_to_tray {
                            api.prevent_close();
                            system::tray::hide_main_window(&handle_for_window);
                        }
                    }
                    tauri::WindowEvent::Focused(true) => {
                        // 覆盖全局热键/任务栏等绕过 show_main_window 的唤醒路径
                        #[cfg(target_os = "windows")]
                        if let Some(window) = handle_for_window.get_webview_window("main") {
                            let _ = window.with_webview(|wv| unsafe {
                                let _ = wv.controller().SetIsVisible(true);
                            });
                        }
                        let _ = handle_for_window.emit("app-window-visibility", true);
                    }
                    _ => {}
                }
            });

            // 执行旧数据迁移（首次启动时将 %APPDATA% 数据迁移到 %ProgramData%）
            system::startup::migrate_legacy_data(app.handle());

            // 初始化全局 ClashAPI 端口
            let (_, clash_port) = speedtest::get_configured_ports(app.handle());
            core::clash_api::set_clash_api_port(clash_port);

            log::info!("[app] Auroweave 启动 | 数据根目录: {:?}", get_data_root());
            log::info!("[app] Tauri 主窗口已创建");

            let app_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = system::startup::apply_core_mode_with_fallback(&app_handle).await {
                    log::error!("[app] 核心自愈与拉起发生错误: {}", e);
                    // 拉起失败兜底：仍按当前配置尝试协调探测管线生命周期
                    probe::sync_probe_lifecycle(&app_handle).await;
                }

                // 若开启了开机自启静默启动，隐藏窗口
                let settings = commands::settings::settings_get_internal(&app_handle);
                if settings.start_minimized {
                    system::tray::hide_main_window(&app_handle);
                }
            });

            // 启动后台流量监控
            core::traffic_monitor::start_monitor(app.handle().clone());

            // 启动后台订阅自动静默更新调度器
            commands::subscription::start_auto_update_scheduler(app.handle().clone());

            // 启动系统代理守护（30s 一拍，外部应用篡改代理设置时自动恢复；
            // 冲突仲裁由期望状态标记承担，见 system::proxy_guard 模块注释）
            system::proxy_guard::start_guard(app.handle().clone());

            Ok(())

        })

        .build(tauri::generate_context!())
        .expect("Tauri 构建失败")
        .run(move |app_handle, event| {
            if let tauri::RunEvent::Exit = event {
                log::info!("[app] 程序正在退出，清理网络代理...");
                // 静默关闭 + 静默还原原配置字段（不弹 macOS 密码框，避免阻塞退出）
                system::sysproxy::cleanup_system_proxy_on_exit(app_handle);
                // 测试内核只剩两个平面各持一份（探测面 / 重平面），下面两个
                // shutdown 就是全部退出清理；曾在此额外 stop 一个游离的
                // TestCoreManager 实例，它从未 .manage、也没有生产者，是对空
                // 实例的 no-op，注释却宣称"清理短命测试内核"（已删）
                let settings = commands::settings::settings_get_internal(app_handle);

                // 健康守卫与负载均衡轮换：停止循环（其依赖的主实例此时尚未停止）
                probe::stop_guard_and_lb(app_handle);

                // 测试内核与代理进程退出清理：统一注入 1.5s 硬超时并发回收，防止子进程管道假死导致退出卡顿
                {
                    let probe = probe_scheduler_for_exit.clone();
                    let plane = throughput_plane_for_exit.clone();
                    let is_service = settings.core.run_mode == "service";
                    let sidecar_manager = app_handle.state::<std::sync::Arc<SidecarManager>>().inner().clone();

                    tauri::async_runtime::block_on(async move {
                        let _ = tokio::time::timeout(std::time::Duration::from_millis(1500), async {
                            tokio::join!(
                                async { probe.shutdown().await; },
                                async { plane.stop().await; },
                                async {
                                    if is_service {
                                        let _ = system::service_control::stop_service();
                                    } else {
                                        #[cfg(target_os = "windows")]
                                        {
                                            let _ = system::service_control::stop_direct_tun_task().await;
                                        }
                                        let _ = sidecar_manager.stop_silent().await;
                                    }
                                }
                            );
                        }).await;
                    });
                }

                log::info!("[app] 退出清理完成，安全终止主进程");
                std::process::exit(0);
            }
        });
}
