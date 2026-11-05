use std::sync::Mutex;
use tauri::{
    menu::{MenuBuilder, MenuItemBuilder, PredefinedMenuItem, SubmenuBuilder},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager,
};
use tracing::info;
use crate::commands::settings::settings_get_internal;

pub const TRAY_ID: &str = "auroweave-tray";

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
    let show_item = MenuItemBuilder::with_id("show_window", "显示主界面").build(app)?;
    let settings_item = MenuItemBuilder::with_id("open_settings", "偏好设置...").build(app)?;

    // 代理模式切换子菜单
    let mode_rule = MenuItemBuilder::with_id("mode_rule", "规则分流 (Rule)").build(app)?;
    let mode_global = MenuItemBuilder::with_id("mode_global", "全局代理 (Global)").build(app)?;
    let mode_direct = MenuItemBuilder::with_id("mode_direct", "大陆直连 (Direct)").build(app)?;

    let mode_submenu = SubmenuBuilder::new(app, "代理分流模式")
        .item(&mode_rule)
        .item(&mode_global)
        .item(&mode_direct)
        .build()?;

    // 系统代理与 TUN 切换
    // 菜单项是"翻转"语义（开→关→开），文案不能写死"开启"，否则与实际行为不符
    let sysproxy_item = MenuItemBuilder::with_id("toggle_sysproxy", "切换系统代理 (System Proxy)").build(app)?;
    let restart_item = MenuItemBuilder::with_id("restart_kernel", "重启内核服务 (Restart Core)").build(app)?;

    let quit_item = MenuItemBuilder::with_id("quit_app", "退出 Auroweave (Quit)").build(app)?;


    let separator1 = PredefinedMenuItem::separator(app)?;
    let separator2 = PredefinedMenuItem::separator(app)?;
    let separator3 = PredefinedMenuItem::separator(app)?;

    let menu = MenuBuilder::new(app)
        .item(&show_item)
        .item(&settings_item)
        .item(&separator1)
        .item(&mode_submenu)
        .item(&sysproxy_item)
        .item(&separator2)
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
                "show_window" => {
                    show_main_window(app_handle);
                }
                "open_settings" => {
                    show_main_window(app_handle);
                    if let Some(window) = app_handle.get_webview_window("main") {
                        let _ = window.eval("window.location.hash = '#/settings'");
                    }
                }
                "mode_rule" => {
                    let handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = crate::commands::proxy::proxy_set_mode(handle, "rule".to_string()).await;
                    });
                }
                "mode_global" => {
                    let handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = crate::commands::proxy::proxy_set_mode(handle, "global".to_string()).await;
                    });
                }
                "mode_direct" => {
                    let handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = crate::commands::proxy::proxy_set_mode(handle, "direct".to_string()).await;
                    });
                }
                "toggle_sysproxy" => {
                    // 菜单切换语义：读取当前系统代理状态后翻转（开→关→开），
                    // 而非旧实现的"点击永远是开启"。
                    //
                    // 开启分支必须先确认内核存活（F4）：系统代理指向
                    // 127.0.0.1:<mixed_port> 而无人监听 = 整机断网。旧实现
                    // 直接写代理，回读只看"注册表/networksetup 说开着"就报成功，
                    // 于是内核没跑也显示"已开启"，用户毫无提示地断网。
                    // 拒绝开启优于开了再被守护 30s 后悄悄关掉——后者是对用户
                    // 显式操作的静默回滚，且全程无反馈。
                    let currently_enabled = crate::system::sysproxy::get_system_proxy_status();
                    let target_enabled = !currently_enabled;
                    let handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        if target_enabled {
                            let (port, _) = crate::speedtest::get_configured_ports(&handle);
                            let running = crate::commands::settings::core_query_running(
                                handle.clone(),
                            )
                            .await
                            .data
                            .unwrap_or(false);
                            if !running {
                                info!(
                                    "[tray] 内核未运行，拒绝开启系统代理（否则 127.0.0.1:{} 无人监听会导致整机断网）",
                                    port
                                );
                                return;
                            }
                            match crate::system::sysproxy::set_system_proxy_with_backup(
                                &handle, true, port,
                            ) {
                                Ok(_) => info!("[tray] 系统代理已开启: port={}", port),
                                Err(e) => info!("[tray] 开启系统代理失败: {}", e),
                            }
                        } else {
                            match crate::system::sysproxy::set_system_proxy_with_backup(
                                &handle, false, 0,
                            ) {
                                Ok(_) => info!("[tray] 系统代理已关闭"),
                                Err(e) => info!("[tray] 关闭系统代理失败: {}", e),
                            }
                        }
                    });
                }
                "restart_kernel" => {
                    let handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = crate::system::startup::apply_core_mode_with_fallback(&handle).await;
                        info!("[tray] 内核已手动重启");
                    });
                }
                "quit_app" => {
                    info!("[tray] 用户点击退出应用");
                    app_handle.exit(0);
                }
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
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
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// 隐藏主窗口（并根据设置决定是否隐藏 macOS 程序坞图标）
pub fn hide_main_window(app_handle: &AppHandle) {
    if let Some(window) = app_handle.get_webview_window("main") {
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
        format_speed_compact, format_speed_slot, format_status_bar_speed, TRAY_SPEED_SLOT_WIDTH,
    };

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


