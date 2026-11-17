/// 系统进程枚举与状态读取
/// 作者: TanXiang
///
/// 使用 sysinfo crate 获取进程列表。性能注意：
/// 使用 System::new() + refresh_processes() 而非 System::new_all()，
/// 避免采集不必要的 CPU/内存/磁盘信息。
use serde::{Deserialize, Serialize};
use sysinfo::System;

pub const PROCESS_NAME_DAEMON: &str = "aurodaemon";
pub const PROCESS_NAME_SINGBOX: &str = "sing-box";

/// Windows 创建子进程时不分配控制台窗口标志
#[cfg(target_os = "windows")]
pub const CREATE_NO_WINDOW: u32 = 0x08000000;

/// 为 std::process::Command 附加隐藏窗口标志（Windows 下生效）
pub fn hide_window(cmd: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// 为 tokio::process::Command 附加隐藏窗口标志（Windows 下生效）
pub fn hide_window_tokio(cmd: &mut tokio::process::Command) -> &mut tokio::process::Command {
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// 高效检查指定进程名的进程是否存活
///
/// 仅刷新进程列表，不采集 CPU/内存等额外信息，性能优于 System::new_all()
pub fn check_processes_running(keywords: &[&str]) -> std::collections::HashMap<String, bool> {
    let mut sys = System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All);
    
    let mut results = std::collections::HashMap::new();
    for kw in keywords {
        results.insert(kw.to_string(), false);
    }
    
    for process in sys.processes().values() {
        let name = process.name().to_string_lossy().to_lowercase();
        for kw in keywords {
            if name.contains(&kw.to_lowercase()) {
                results.insert(kw.to_string(), true);
            }
        }
    }
    
    results
}

/// 快捷检查单一进程是否存活
pub fn is_process_running(keyword: &str) -> bool {
    *check_processes_running(&[keyword]).get(keyword).unwrap_or(&false)
}

/// 根据可执行文件名强制结束进程 (Windows Only)
///
/// 注意：taskkill /F /IM 按名称全局匹配，会杀掉系统内所有同名进程（包括其他用户
/// 启动的无关实例）。仅应作为无法获取 PID 时的最后手段，优先使用 force_kill_by_pid。
#[cfg(target_os = "windows")]
pub fn force_kill_process(exe_name: &str) -> bool {
    log::warn!("[process] 按名称全局强杀进程 {}（最后手段，建议优先按 PID 终止）", exe_name);

    let mut cmd = std::process::Command::new("taskkill");
    cmd.args(["/F", "/IM", exe_name]);
    hide_window(&mut cmd);

    cmd.status().map(|s| s.success()).unwrap_or(false)
}

/// 按 PID 精确强制结束指定进程 (Windows Only)
///
/// 相比按名称强杀，PID 精确匹配不会误杀其他无关同名进程。
/// 返回 false 表示进程可能已退出或 PID 无效。
#[cfg(target_os = "windows")]
pub fn force_kill_by_pid(pid: u32) -> bool {
    let mut cmd = std::process::Command::new("taskkill");
    cmd.args(["/F", "/PID", &pid.to_string()]);
    hide_window(&mut cmd);

    cmd.status().map(|s| s.success()).unwrap_or(false)
}

/// 查找指定名称（不含 .exe 后缀，大小写不敏感）进程的 PID 列表
///
/// 用于把"按名强杀"升级为"按 PID 精确终止"。
#[cfg(target_os = "windows")]
pub fn find_pids_by_name(exe_name: &str) -> Vec<u32> {
    let keyword = exe_name.trim_end_matches(".exe").to_lowercase();
    let mut sys = System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All);
    sys.processes()
        .iter()
        .filter(|(_, p)| p.name().to_string_lossy().to_lowercase().contains(&keyword))
        .map(|(pid, _)| pid.as_u32())
        .collect()
}

/// 判断某 sing-box 进程是否属于当前应用的探测面/测速/解锁测试内核
///
/// 提权守护进程在重启/停止主内核时绝不能把本进程自己拉起的 `config_test_*.json`
/// 测试内核当作主内核误判仍在运行或误杀。
#[cfg(target_os = "windows")]
fn is_test_core_process(pid: u32, proc_: &sysinfo::Process) -> bool {
    if crate::core::test_core::is_live_managed_pid(pid) {
        return true;
    }
    proc_
        .cmd()
        .iter()
        .any(|arg| arg.to_string_lossy().to_lowercase().contains("config_test_"))
}

/// 查找主内核 sing-box 进程的 PID（显式排除测试内核）
#[cfg(target_os = "windows")]
pub fn find_main_singbox_pids() -> Vec<u32> {
    let keyword = PROCESS_NAME_SINGBOX.to_lowercase();
    let mut sys = System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All);
    sys.processes()
        .iter()
        .filter(|(pid, p)| {
            let pid_u32 = pid.as_u32();
            p.name().to_string_lossy().to_lowercase().contains(&keyword)
                && !is_test_core_process(pid_u32, p)
        })
        .map(|(pid, _)| pid.as_u32())
        .collect()
}

/// 精确检查计划任务提权模式下的 `AuroDaemon` 与主 `sing-box` 是否仍在运行
///
/// 返回 `(daemon_alive, main_singbox_alive)`：
/// - 优先按调用前读取到的 `svc.pid` / `singbox.pid` 精确核对，避免把探测面测试内核
///   （`config_test_*.json`）或 SCM 服务宿主误判为任务模式未退出；
/// - 若无 PID 记录则按名排查时同样排除 SCM 服务宿主与测试内核。
#[cfg(target_os = "windows")]
pub fn check_direct_tun_processes_alive(
    tracked_daemon_pid: Option<u32>,
    tracked_sb_pid: Option<u32>,
    protected_service_pid: Option<u32>,
) -> (bool, bool) {
    let mut sys = System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All);

    let daemon_kw = PROCESS_NAME_DAEMON.to_lowercase();
    let daemon_alive = match tracked_daemon_pid {
        Some(pid) if Some(pid) != protected_service_pid => sys
            .processes()
            .iter()
            .find(|(p, _)| p.as_u32() == pid)
            .map(|(_, proc_)| proc_.name().to_string_lossy().to_lowercase().contains(&daemon_kw))
            .unwrap_or(false),
        _ => sys.processes().iter().any(|(pid, proc_)| {
            Some(pid.as_u32()) != protected_service_pid
                && proc_.name().to_string_lossy().to_lowercase().contains(&daemon_kw)
        }),
    };

    let sb_kw = PROCESS_NAME_SINGBOX.to_lowercase();
    let sb_alive = match tracked_sb_pid {
        Some(pid) => sys
            .processes()
            .iter()
            .find(|(p, _)| p.as_u32() == pid)
            .map(|(_, proc_)| {
                proc_.name().to_string_lossy().to_lowercase().contains(&sb_kw)
                    && !is_test_core_process(pid, proc_)
            })
            .unwrap_or(false),
        None => sys.processes().iter().any(|(pid, proc_)| {
            let pid_u32 = pid.as_u32();
            proc_.name().to_string_lossy().to_lowercase().contains(&sb_kw)
                && !is_test_core_process(pid_u32, proc_)
        }),
    };

    (daemon_alive, sb_alive)
}

/// 校验指定 PID 当前的镜像名是否包含关键词（不含 .exe 后缀，大小写不敏感）
///
/// PID 文件天然滞后：计划任务被 `schtasks /end` 打断时守护进程没机会清理文件，
/// 而 Windows 会复用 PID。按 PID 强杀前先验名，避免把文件里的旧 PID 打到
/// 一个已经换人的无辜进程上。
#[cfg(target_os = "windows")]
pub fn pid_matches_name(pid: u32, keyword: &str) -> bool {
    let keyword = keyword.trim_end_matches(".exe").to_lowercase();
    let mut sys = System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All);
    sys.processes()
        .iter()
        .find(|(p, _)| p.as_u32() == pid)
        .map(|(_, proc_)| {
            proc_.name().to_string_lossy().to_lowercase().contains(&keyword)
        })
        .unwrap_or(false)
}

/// 查询 Windows 服务宿主进程的 PID（服务未安装/未运行时为 None）
///
/// 服务模式与提权计划任务模式跑的是同一个 `AuroDaemon.exe`，按进程名强杀会
/// 连带杀掉 SCM 托管的服务宿主（SYSTEM 权限，taskkill 之后服务被打成
/// stopped 且不会自复位）。这里取其 PID 供调用方**排除**。
///
/// 走 `sc queryex` 而非 `QueryServiceStatusEx`：与模块内既有的 schtasks/taskkill
/// 调用方式一致，且不引入新的 FFI 结构体。
#[cfg(target_os = "windows")]
pub fn service_host_pid(service_name: &str) -> Option<u32> {
    let mut cmd = std::process::Command::new("sc");
    cmd.args(["queryex", service_name]);
    hide_window(&mut cmd);
    let out = cmd.output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    // 形如 `        PID : 1234`（中文系统同样保留 "PID" 标签）；未运行时为 0
    let line = text
        .lines()
        .find(|l| l.to_ascii_uppercase().contains("PID"))?;
    let pid = line
        .split(|c: char| !c.is_ascii_digit())
        .find(|t| !t.is_empty())?
        .parse::<u32>()
        .ok()?;
    (pid > 0).then_some(pid)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemProcess {
    pub pid: u32,
    pub name: String,
    pub exe_path: String,
    pub icon_base64: Option<String>,
}

#[cfg(target_os = "macos")]
extern "C" {
    fn macos_get_app_icon_base64(exe_path: *const std::os::raw::c_char) -> *mut std::os::raw::c_char;
    fn macos_free_string(ptr: *mut std::os::raw::c_char);
}

/// 提取指定进程的原生系统图标 (PNG Base64)
pub fn get_native_app_icon(_exe_path: &str) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        if _exe_path.is_empty() {
            return None;
        }
        let c_path = std::ffi::CString::new(_exe_path).ok()?;
        unsafe {
            let res_ptr = macos_get_app_icon_base64(c_path.as_ptr());
            if !res_ptr.is_null() {
                let s = std::ffi::CStr::from_ptr(res_ptr).to_str().ok().map(|s| s.to_string());
                macos_free_string(res_ptr);
                return s;
            }
        }
    }
    None
}

/// 获取当前系统活跃应用进程列表
///
/// 仅刷新进程列表，过滤系统基底进程（PID < 100），按名称去重排序。
pub fn get_active_processes() -> Vec<SystemProcess> {
    let mut sys = System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All);

    let mut list = Vec::new();

    for (pid, process) in sys.processes() {
        let pid_u32 = pid.as_u32();
        // 过滤系统基底进程
        if pid_u32 < 100 {
            continue;
        }

        let name = process.name().to_string_lossy().to_string();
        let exe_path = process.exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();

        if !name.is_empty() {
            let icon_base64 = get_native_app_icon(&exe_path);
            list.push(SystemProcess {
                pid: pid_u32,
                name,
                exe_path,
                icon_base64,
            });
        }
    }

    // 按进程名排序并去重
    list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    list.dedup_by(|a, b| a.name.eq_ignore_ascii_case(&b.name));

    list
}

