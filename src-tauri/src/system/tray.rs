use std::sync::Mutex;
use tauri::{
    menu::{CheckMenuItem, CheckMenuItemBuilder, MenuBuilder, MenuItemBuilder, PredefinedMenuItem, SubmenuBuilder},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager,
};
use tauri_plugin_opener::OpenerExt;
use tracing::info;
use crate::commands::settings::settings_get_internal;

pub const TRAY_ID: &str = "auroweave-tray";

pub const MENU_ID_SHOW_WINDOW: &str = "show_window";
pub const MENU_ID_OPEN_SETTINGS: &str = "open_settings";
pub const MENU_ID_INBOUND_SYSTEM: &str = "inbound_system";
pub const MENU_ID_INBOUND_TUN: &str = "inbound_tun";
pub const MENU_ID_INBOUND_NONE: &str = "inbound_none";
pub const MENU_ID_MODE_RULE: &str = "mode_rule";
pub const MENU_ID_MODE_GLOBAL: &str = "mode_global";
pub const MENU_ID_MODE_DIRECT: &str = "mode_direct";
pub const MENU_ID_COPY_TERMINAL_CMD: &str = "copy_terminal_cmd";
pub const MENU_ID_OPEN_CONFIG_DIR: &str = "open_config_dir";
pub const MENU_ID_RESTART_KERNEL: &str = "restart_kernel";
pub const MENU_ID_QUIT_APP: &str = "quit_app";

/// 托盘动态状态菜单项句柄集合（用于实时同步勾选状态）
#[derive(Clone)]
struct TrayMenuControls {
    inbound_system_item: CheckMenuItem<tauri::Wry>,
    inbound_tun_item: CheckMenuItem<tauri::Wry>,
    inbound_none_item: CheckMenuItem<tauri::Wry>,
    mode_rule_item: CheckMenuItem<tauri::Wry>,
    mode_global_item: CheckMenuItem<tauri::Wry>,
    mode_direct_item: CheckMenuItem<tauri::Wry>,
}

static TRAY_MENU_CONTROLS: Mutex<Option<TrayMenuControls>> = Mutex::new(None);

/// 计算当前生效的流量接管三态模式（"system" | "tun" | "none"）
fn resolve_current_inbound_mode(app_handle: &AppHandle) -> &'static str {
    let settings = settings_get_internal(app_handle);
    if settings.tun_enabled || settings.inbound_mode == "tun" {
        "tun"
    } else if settings.inbound_mode == "none" {
        "none"
    } else {
        "system"
    }
}

/// 同步托盘右键菜单中所有勾选项的实时状态（系统代理、TUN 模式、分流模式）
pub fn sync_tray_menu_state(app_handle: &AppHandle) {
    let controls = {
        let guard = TRAY_MENU_CONTROLS.lock().unwrap_or_else(|p| p.into_inner());
        guard.clone()
    };
    if let Some(controls) = controls {
        let settings = settings_get_internal(app_handle);
        let inbound = resolve_current_inbound_mode(app_handle);
        let mode = settings.proxy_mode.as_str();

        let _ = controls.inbound_system_item.set_checked(inbound == "system");
        let _ = controls.inbound_tun_item.set_checked(inbound == "tun");
        let _ = controls.inbound_none_item.set_checked(inbound == "none");

        let _ = controls.mode_rule_item.set_checked(mode == "rule");
        let _ = controls.mode_global_item.set_checked(mode == "global");
        let _ = controls.mode_direct_item.set_checked(mode == "direct");
    }
}

/// 将文本写入操作系统系统剪贴板
fn copy_to_clipboard(text: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        use std::io::Write;
        let mut child = std::process::Command::new("pbcopy")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("启动 pbcopy 失败: {}", e))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes()).map_err(|e| format!("写入剪贴板失败: {}", e))?;
        }
        let status = child.wait().map_err(|e| format!("等待 pbcopy 退出失败: {}", e))?;
        if !status.success() {
            return Err("pbcopy 执行失败".to_string());
        }
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        use std::io::Write;
        let mut child = std::process::Command::new("clip")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("启动 clip 失败: {}", e))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes()).map_err(|e| format!("写入剪贴板失败: {}", e))?;
        }
        let status = child.wait().map_err(|e| format!("等待 clip 退出失败: {}", e))?;
        if !status.success() {
            return Err("clip 执行失败".to_string());
        }
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use std::io::Write;
        let mut cmd = std::process::Command::new("wl-copy");
        let spawned = cmd.stdin(std::process::Stdio::piped()).spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(_) => {
                std::process::Command::new("xclip")
                    .args(["-selection", "clipboard"])
                    .stdin(std::process::Stdio::piped())
                    .spawn()
                    .map_err(|e| format!("启动剪贴板工具失败: {}", e))?
            }
        };
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes()).map_err(|e| format!("写入剪贴板失败: {}", e))?;
        }
        let _ = child.wait();
        Ok(())
    }
}

/// 根据操作系统生成适配终端的代理导出命令
fn generate_terminal_proxy_cmd(port: u16) -> String {
    #[cfg(target_os = "windows")]
    {
        format!(
            "$env:http_proxy=\"http://127.0.0.1:{0}\"; $env:https_proxy=\"http://127.0.0.1:{0}\"; $env:all_proxy=\"socks5://127.0.0.1:{0}\"",
            port
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        format!(
            "export http_proxy=http://127.0.0.1:{0} https_proxy=http://127.0.0.1:{0} all_proxy=socks5://127.0.0.1:{0}",
            port
        )
    }
}

/// 托盘设置 TTL 缓存：避免每次流量刷新（最高频 1s/次）都重读 settings.json
///
/// 结构: (show_tray_speed 是否显示, clash_api_port 端口, 缓存写入时刻)
static TRAY_SETTINGS_CACHE: Mutex<Option<(bool, u16, std::time::Instant)>> = Mutex::new(None);

/// 上一次状态栏渲染参数缓存，用于避免相同网速下的冗余重绘
/// 结构: (up_bps, down_bps, is_active, show_tray_speed)
static LAST_TRAY_RENDER_STATE: Mutex<Option<(u64, u64, bool, bool)>> = Mutex::new(None);

/// 清除托盘设置缓存和渲染状态缓存（供配置保存后即时生效）
pub fn invalidate_tray_settings_cache() {
    let mut cache = TRAY_SETTINGS_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *cache = None;
    let mut state = LAST_TRAY_RENDER_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *state = None;
}

/// TTL 缓存有效期：30 秒（设置变更最多延迟 30 秒反映到托盘，换来高频路径免读盘）
const TRAY_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// 读取托盘所需设置（show_tray_speed + clash_api_port），带 30s TTL 缓存
fn tray_settings_cached(app_handle: &AppHandle) -> (bool, u16) {
    let mut cache = TRAY_SETTINGS_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((show, port, at)) = cache.as_ref() {
        if at.elapsed() < TRAY_CACHE_TTL {
            return (*show, *port);
        }
    }
    let settings = settings_get_internal(app_handle);
    let fresh = (settings.show_tray_speed, settings.clash_api_port);
    *cache = Some((fresh.0, fresh.1, std::time::Instant::now()));
    fresh
}

/// 初始化系统托盘与右键菜单
pub fn setup_tray(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    let settings = settings_get_internal(app);
    let initial_mode = settings.proxy_mode.as_str();

    // 1. 窗口与设置入口
    let show_item = MenuItemBuilder::with_id(MENU_ID_SHOW_WINDOW, "显示主窗口").build(app)?;
    let settings_item = MenuItemBuilder::with_id(MENU_ID_OPEN_SETTINGS, "偏好设置...").build(app)?;

    // 2. 流量接管三态与分流模式二级子菜单
    let current_inbound = resolve_current_inbound_mode(app);
    let inbound_system = CheckMenuItemBuilder::with_id(MENU_ID_INBOUND_SYSTEM, "系统代理")
        .checked(current_inbound == "system")
        .build(app)?;
    let inbound_tun = CheckMenuItemBuilder::with_id(MENU_ID_INBOUND_TUN, "TUN 虚拟网卡")
        .checked(current_inbound == "tun")
        .build(app)?;
    let inbound_none = CheckMenuItemBuilder::with_id(MENU_ID_INBOUND_NONE, "仅代理 (不接管系统)")
        .checked(current_inbound == "none")
        .build(app)?;

    let inbound_submenu = SubmenuBuilder::new(app, "流量接管")
        .item(&inbound_system)
        .item(&inbound_tun)
        .item(&inbound_none)
        .build()?;

    let mode_rule = CheckMenuItemBuilder::with_id(MENU_ID_MODE_RULE, "规则分流")
        .checked(initial_mode == "rule")
        .build(app)?;
    let mode_global = CheckMenuItemBuilder::with_id(MENU_ID_MODE_GLOBAL, "全局代理")
        .checked(initial_mode == "global")
        .build(app)?;
    let mode_direct = CheckMenuItemBuilder::with_id(MENU_ID_MODE_DIRECT, "直接连接")
        .checked(initial_mode == "direct")
        .build(app)?;

    let mode_submenu = SubmenuBuilder::new(app, "分流模式")
        .item(&mode_rule)
        .item(&mode_global)
        .item(&mode_direct)
        .build()?;

    // 保存菜单勾选控制器引用以供动态刷新
    {
        let mut controls = TRAY_MENU_CONTROLS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *controls = Some(TrayMenuControls {
            inbound_system_item: inbound_system.clone(),
            inbound_tun_item: inbound_tun.clone(),
            inbound_none_item: inbound_none.clone(),
            mode_rule_item: mode_rule.clone(),
            mode_global_item: mode_global.clone(),
            mode_direct_item: mode_direct.clone(),
        });
    }

    // 3. 常用运维与快捷工具
    let copy_cmd_item = MenuItemBuilder::with_id(MENU_ID_COPY_TERMINAL_CMD, "复制终端代理命令").build(app)?;
    let open_dir_item = MenuItemBuilder::with_id(MENU_ID_OPEN_CONFIG_DIR, "打开配置目录").build(app)?;
    let restart_item = MenuItemBuilder::with_id(MENU_ID_RESTART_KERNEL, "重启内核服务").build(app)?;

    // 4. 退出选项
    let quit_item = MenuItemBuilder::with_id(MENU_ID_QUIT_APP, "退出 Auroweave").build(app)?;

    let separator1 = PredefinedMenuItem::separator(app)?;
    let separator2 = PredefinedMenuItem::separator(app)?;
    let separator3 = PredefinedMenuItem::separator(app)?;

    let menu = MenuBuilder::new(app)
        .item(&show_item)
        .item(&settings_item)
        .item(&separator1)
        .item(&inbound_submenu)
        .item(&mode_submenu)
        .item(&separator2)
        .item(&copy_cmd_item)
        .item(&open_dir_item)
        .item(&restart_item)
        .item(&separator3)
        .item(&quit_item)
        .build()?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("Auroweave - 下一代极简跨平台代理客户端")
        .show_menu_on_left_click(false);

    // 加载专属托盘图标 (macOS 模板图标自适应明暗菜单栏)
    let icon_bytes = include_bytes!("../../icons/tray-icon.png");
    if let Ok(img) = tauri::image::Image::from_bytes(icon_bytes) {
        builder = builder.icon(img).icon_as_template(true);
    } else if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }

    let _tray = builder
        .on_menu_event(|app_handle, event| {
            let id = event.id.as_ref();
            match id {
                MENU_ID_SHOW_WINDOW => {
                    show_main_window(app_handle);
                }
                MENU_ID_OPEN_SETTINGS => {
                    show_main_window(app_handle);
                    if let Some(window) = app_handle.get_webview_window("main") {
                        let _ = window.eval("window.location.hash = '#/settings'");
                    }
                }
                MENU_ID_MODE_RULE => {
                    let handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = crate::commands::proxy::proxy_set_mode(handle.clone(), "rule".to_string()).await;
                        sync_tray_menu_state(&handle);
                    });
                }
                MENU_ID_MODE_GLOBAL => {
                    let handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = crate::commands::proxy::proxy_set_mode(handle.clone(), "global".to_string()).await;
                        sync_tray_menu_state(&handle);
                    });
                }
                MENU_ID_MODE_DIRECT => {
                    let handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = crate::commands::proxy::proxy_set_mode(handle.clone(), "direct".to_string()).await;
                        sync_tray_menu_state(&handle);
                    });
                }
                MENU_ID_INBOUND_SYSTEM => {
                    let handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        info!("[tray] 切换流量接管为系统代理 (system)");
                        let res = crate::commands::settings::inbound_mode_set(
                            handle.clone(),
                            "system".to_string(),
                            None,
                        ).await;
                        if res.success {
                            info!("[tray] 系统代理接管模式切换完成");
                        } else {
                            info!(
                                "[tray] 系统代理接管模式切换失败: {}",
                                res.error.as_deref().unwrap_or("未知错误")
                            );
                        }
                        sync_tray_menu_state(&handle);
                    });
                }
                MENU_ID_INBOUND_TUN => {
                    let handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        info!("[tray] 切换流量接管为 TUN 虚拟网卡 (tun)");
                        let res = crate::commands::settings::inbound_mode_set(
                            handle.clone(),
                            "tun".to_string(),
                            None,
                        ).await;
                        if res.success {
                            info!("[tray] TUN 虚拟网卡模式切换完成");
                        } else {
                            info!(
                                "[tray] TUN 虚拟网卡模式切换失败: {}",
                                res.error.as_deref().unwrap_or("未知错误")
                            );
                        }
                        sync_tray_menu_state(&handle);
                    });
                }
                MENU_ID_INBOUND_NONE => {
                    let handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        info!("[tray] 切换流量接管为仅代理 (none)");
                        let res = crate::commands::settings::inbound_mode_set(
                            handle.clone(),
                            "none".to_string(),
                            None,
                        ).await;
                        if res.success {
                            info!("[tray] 仅代理模式切换完成");
                        } else {
                            info!(
                                "[tray] 仅代理模式切换失败: {}",
                                res.error.as_deref().unwrap_or("未知错误")
                            );
                        }
                        sync_tray_menu_state(&handle);
                    });
                }
                MENU_ID_COPY_TERMINAL_CMD => {
                    let (port, _) = crate::speedtest::get_configured_ports(app_handle);
                    let cmd = generate_terminal_proxy_cmd(port);
                    match copy_to_clipboard(&cmd) {
                        Ok(_) => info!("[tray] 终端代理命令已复制到剪贴板: {}", cmd),
                        Err(e) => info!("[tray] 复制终端代理命令失败: {}", e),
                    }
                }
                MENU_ID_OPEN_CONFIG_DIR => {
                    let config_dir = crate::get_config_dir();
                    let path_str = config_dir.to_string_lossy().to_string();
                    if let Err(e) = app_handle.opener().open_path(path_str, None::<&str>) {
                        info!("[tray] 打开配置目录失败: {}", e);
                    }
                }
                MENU_ID_RESTART_KERNEL => {
                    let handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = crate::system::startup::apply_core_mode_with_fallback(&handle).await;
                        info!("[tray] 内核服务已手动触发重启");
                        sync_tray_menu_state(&handle);
                    });
                }
                MENU_ID_QUIT_APP => {
                    info!("[tray] 用户点击退出应用");
                    app_handle.exit(0);
                }
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, event| {
            match event {
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } => {
                    show_main_window(tray.app_handle());
                }
                TrayIconEvent::Click {
                    button: MouseButton::Right,
                    ..
                } => {
                    sync_tray_menu_state(tray.app_handle());
                }
                _ => {}
            }
        })
        .build(app)?;

    info!("[tray] 系统托盘初始化完成");
    start_tray_traffic_ticker(app.clone());

    Ok(())
}

/// 显示并聚焦主窗口
pub fn show_main_window(app_handle: &AppHandle) {
    #[cfg(target_os = "macos")]
    {
        use objc2::AnyThread;
        use objc2_app_kit::{NSApplication, NSImage};
        use objc2_foundation::NSData;

        // 恢复 macOS 程序坞图标可见
        let _ = app_handle.set_activation_policy(tauri::ActivationPolicy::Regular);
        // Accessory→Regular 切回后 macOS 会重建 Dock tile：打包版从 Info.plist
        // 取图标，dev/裸二进制（无 Info.plist CFBundleIconFile）此时显示通用
        // exec 图标——主动重设 NSApplication 图标（与 tauri.conf bundle.icon 同源）。
        // sharedApplication 需主线程标记：托盘菜单/按钮事件回调均在主事件循环线程
        if let Some(mtm) = objc2::MainThreadMarker::new() {
            let icon = include_bytes!("../../icons/128x128.png");
            unsafe {
                let data = NSData::dataWithBytes_length(
                    icon.as_ptr() as *const core::ffi::c_void,
                    icon.len(),
                );
                if let Some(img) = NSImage::initWithData(NSImage::alloc(), &data) {
                    NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&img));
                }
            }
        }
    }

    if let Some(window) = app_handle.get_webview_window("main") {
        // Windows WebView2 恢复合成器可见态（与 hide_main_window 配对，不冻结 JS/WebSocket）
        #[cfg(target_os = "windows")]
        let _ = window.with_webview(|wv| unsafe {
            let _ = wv.controller().SetIsVisible(true);
        });
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
    let _ = app_handle.emit("app-window-visibility", true);
}

/// 隐藏主窗口（并根据设置决定是否隐藏 macOS 程序坞图标）
pub fn hide_main_window(app_handle: &AppHandle) {
    // 先通知前端暂停 WebGL/Canvas/CSS 动画，再隐藏窗口
    let _ = app_handle.emit("app-window-visibility", false);
    if let Some(window) = app_handle.get_webview_window("main") {
        // Windows 下 window.hide() 不一定触发 WebView2 的 document.hidden，
        // 显式置 IsVisible(false) 可让 Chromium 合成器休眠（JS 与 WebSocket 保持运行）
        #[cfg(target_os = "windows")]
        let _ = window.with_webview(|wv| unsafe {
            let _ = wv.controller().SetIsVisible(false);
        });
        let _ = window.hide();
    }

    #[cfg(target_os = "macos")]
    {
        let settings = settings_get_internal(app_handle);
        if settings.hide_dock_on_close {
            // 隐藏程序坞图标，转为纯托盘后台常驻模式
            let _ = app_handle.set_activation_policy(tauri::ActivationPolicy::Accessory);
        }
    }
}

#[cfg(target_os = "macos")]
extern "C" {
    fn macos_set_tray_attributed_title(text: *const std::os::raw::c_char);
}

/// 状态栏双排标题中单行速率槽位宽度：5 字符数值 + 1 字符空格 + 4 字符单位（如 KB/s、 B/s）= 10 字符。
#[cfg_attr(not(test), allow(dead_code))]
const TRAY_SPEED_SLOT_WIDTH: usize = 10;

/// 刷新托盘网速显示核心逻辑
pub fn update_tray_speed_display(app_handle: &AppHandle, up_bps: u64, down_bps: u64, is_active: bool) {
    // 使用 TTL 缓存读取（show_tray_speed, 端口），避免高频读盘
    let (show_tray_speed, _) = tray_settings_cached(app_handle);

    // 状态去重：若速率数值、激活状态和显示配置均未改变，直接跳过，零开销消灭冗余重绘
    {
        let mut last_state = LAST_TRAY_RENDER_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((l_up, l_down, l_active, l_show)) = *last_state {
            if l_up == up_bps && l_down == down_bps && l_active == is_active && l_show == show_tray_speed {
                return;
            }
        }
        *last_state = Some((up_bps, down_bps, is_active, show_tray_speed));
    }

    if let Some(tray) = app_handle.tray_by_id(TRAY_ID) {
        if show_tray_speed && is_active {
            let title_text = format_status_bar_speed(up_bps, down_bps);

            #[cfg(target_os = "macos")]
            {
                // macOS 下禁止调用 tray.set_title(...)！
                // Tauri 底层实现会先调用系统 [button setTitle:...] 用 14pt 默认大字体撑大按钮，
                // 接着异步富文本又将其缩回，引发剧烈闪烁和图标跳动。
                // 此处完全由原生 macos_set_tray_attributed_title 原子维护 NSAttributedString 并锁定定宽。
                let c_text = std::ffi::CString::new(title_text).unwrap_or_default();
                unsafe {
                    macos_set_tray_attributed_title(c_text.as_ptr());
                }
            }

            #[cfg(not(target_os = "macos"))]
            {
                let _ = tray.set_title(Some(&title_text));
            }

            let tooltip_text = format!(
                "Auroweave · 实时网速\n↑ {}\n↓ {}",
                format_speed_compact(up_bps),
                format_speed_compact(down_bps)
            );
            let _ = tray.set_tooltip(Some(tooltip_text));
        } else {
            #[cfg(target_os = "macos")]
            {
                // 清除原生富文本标题并恢复状态栏正方形单图标宽度
                let c_empty = std::ffi::CString::new("").unwrap_or_default();
                unsafe {
                    macos_set_tray_attributed_title(c_empty.as_ptr());
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = tray.set_title::<&str>(None);
            }
            let _ = tray.set_tooltip(Some("Auroweave - 下一代极简跨平台代理客户端"));
        }
    }
}

/// 格式化 macOS 状态栏双排标题。
///
/// 上行在第一行、下行在第二行；使用纤细优雅的系统箭头 ↑/↓；
/// 每行固定格式：箭头(1) + 空格(1) + 速率槽位(10) = 12 字符。
/// 搭配 SF Pro Light 等宽数字字体，上下行绝对垂直居中对齐，排版极致细腻。
fn format_status_bar_speed(up_bps: u64, down_bps: u64) -> String {
    format!(
        "↑ {}\n↓ {}",
        format_speed_slot(up_bps),
        format_speed_slot(down_bps)
    )
}

/// 将速率格式化为固定 10 字符的状态栏槽位：`{number:>5} {unit:<4}`（或 0 时为 ` 0.00  B/s`）。
/// 例如：` 0.00  B/s`、`  512  B/s`、` 1.50 KB/s`、` 21.9 KB/s`、`  100 KB/s`、` 5.00 MB/s`。
fn format_speed_slot(bytes_per_sec: u64) -> String {
    if bytes_per_sec == 0 {
        return " 0.00  B/s".to_string();
    }
    let mut value = bytes_per_sec as f64;
    let mut unit = " B/s";
    for next_unit in ["KB/s", "MB/s", "GB/s", "TB/s", "PB/s", "EB/s"] {
        if value < 1024.0 {
            break;
        }
        value /= 1024.0;
        unit = next_unit;
    }

    if unit == " B/s" {
        format!("{:>5}  B/s", bytes_per_sec)
    } else {
        let rounded_tenths = (value * 10.0).round() / 10.0;
        if rounded_tenths < 10.0 {
            format!("{:>5.2} {}", value, unit)
        } else if rounded_tenths < 100.0 {
            format!("{:>5.1} {}", rounded_tenths, unit)
        } else {
            format!("{:>5.0} {}", value, unit)
        }
    }
}

/// Tooltip 使用的完整紧凑网速格式（带空格和 `/s`）。
fn format_speed_compact(bytes_per_sec: u64) -> String {
    if bytes_per_sec < 1024 {
        format!("{bytes_per_sec} B/s")
    } else if bytes_per_sec < 1024 * 1024 {
        let kb = bytes_per_sec as f64 / 1024.0;
        if kb < 100.0 {
            format!("{kb:.1} KB/s")
        } else {
            format!("{kb:.0} KB/s")
        }
    } else if bytes_per_sec < 1024 * 1024 * 1024 {
        let mb = bytes_per_sec as f64 / (1024.0 * 1024.0);
        if mb < 100.0 {
            format!("{mb:.1} MB/s")
        } else {
            format!("{mb:.0} MB/s")
        }
    } else {
        let gb = bytes_per_sec as f64 / (1024.0 * 1024.0 * 1024.0);
        format!("{gb:.2} GB/s")
    }
}

/// 前端 WebSocket 流量直通更新 IPC 命令
#[tauri::command]
pub fn tray_update_traffic(app_handle: AppHandle, up: u64, down: u64, active: Option<bool>) {
    let is_active = active.unwrap_or(true);
    update_tray_speed_display(&app_handle, up, down, is_active);
}

/// 实时网速后台长连接轮询器（独立于前端视窗的双重保障）
fn start_tray_traffic_ticker(app_handle: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let client =
            crate::core::clash_api::build_loopback_client(std::time::Duration::from_secs(3600));

        loop {
            // 端口读取走 TTL 缓存，避免长连接重试循环反复读盘
            let (_, port) = tray_settings_cached(&app_handle);
            let url = format!("http://127.0.0.1:{}/traffic", port);

            // 连接长连接 stream
            if let Ok(mut resp) = client.get(&url).send().await {
                let mut buffer = String::new();
                // 1秒节流：与内核 traffic 流节奏自然同步，配合状态去重实现 0 闪烁低负载刷新
                let mut last_update = std::time::Instant::now() - std::time::Duration::from_secs(10);
                while let Ok(Some(chunk)) = resp.chunk().await {
                    if let Ok(text) = std::str::from_utf8(&chunk) {
                        buffer.push_str(text);
                        while let Some(pos) = buffer.find('\n') {
                            let line = buffer[..pos].trim().to_string();
                            buffer = buffer[pos + 1..].to_string();

                            if !line.is_empty() {
                                #[derive(serde::Deserialize)]
                                struct TrafficItem {
                                    up: u64,
                                    down: u64,
                                }
                                if let Ok(traffic) = serde_json::from_str::<TrafficItem>(&line) {
                                    if last_update.elapsed() >= std::time::Duration::from_millis(1000) {
                                        last_update = std::time::Instant::now();
                                        update_tray_speed_display(&app_handle, traffic.up, traffic.down, true);
                                    }
                                }
                            }
                        }
                    }
                }
            }


            // 若连接断开，等待 2 秒后重试
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{
        format_speed_compact, format_speed_slot, format_status_bar_speed,
        generate_terminal_proxy_cmd, TRAY_SPEED_SLOT_WIDTH,
    };

    #[test]
    fn test_generate_terminal_proxy_cmd() {
        let cmd = generate_terminal_proxy_cmd(7890);
        #[cfg(target_os = "windows")]
        assert!(cmd.contains("7890") && cmd.contains("$env:http_proxy"));
        #[cfg(not(target_os = "windows"))]
        assert!(cmd.contains("7890") && cmd.contains("export http_proxy=http://127.0.0.1:7890"));
    }

    #[test]
    fn status_bar_speed_uses_fixed_direction_order() {
        assert_eq!(
            format_status_bar_speed(512, 1536),
            "↑   512  B/s\n↓  1.50 KB/s"
        );
        assert_eq!(
            format_status_bar_speed(0, 12 * 1024 * 1024),
            "↑  0.00  B/s\n↓  12.0 MB/s"
        );
    }

    #[test]
    fn status_bar_speed_slots_switch_units_without_changing_width() {
        let samples = [
            0,
            1,
            1023,
            1024,
            10 * 1024,
            1024 * 1024,
            1024 * 1024 * 1024,
            u64::MAX,
        ];

        for bytes_per_sec in samples {
            assert_eq!(
                format_speed_slot(bytes_per_sec).chars().count(),
                TRAY_SPEED_SLOT_WIDTH,
                "unexpected slot width for {bytes_per_sec}"
            );
        }

        assert_eq!(format_speed_slot(0), " 0.00  B/s");
        assert_eq!(format_speed_slot(1536), " 1.50 KB/s");
        assert_eq!(format_speed_slot(5 * 1024 * 1024), " 5.00 MB/s");
        assert_eq!(format_speed_slot(102_390), "  100 KB/s");
        assert_eq!(format_speed_slot(100 * 1024), "  100 KB/s");
        assert_eq!(format_speed_slot(3 * 1024 * 1024 * 1024), " 3.00 GB/s");
        assert_eq!(format_speed_slot(u64::MAX), " 16.0 EB/s");
    }

    #[test]
    fn tooltip_speed_keeps_readable_units() {
        assert_eq!(format_speed_compact(0), "0 B/s");
        assert_eq!(format_speed_compact(1536), "1.5 KB/s");
        assert_eq!(format_speed_compact(5 * 1024 * 1024), "5.0 MB/s");
    }
}


