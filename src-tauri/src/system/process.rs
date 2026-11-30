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

/// 本地已安装或手动选择的应用程序信息
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledAppInfo {
    /// 应用展示名（如 "Visual Studio Code" / "Telegram"）
    pub name: String,
    /// 供 sing-box process_name 匹配使用的实际进程名（如 "studio" / "Telegram" / "chrome.exe"）
    pub process_name: String,
    /// 应用程序包或可执行文件完整路径
    pub exe_path: String,
    /// 原生应用图标 PNG Base64（可选）
    pub icon_base64: Option<String>,
}

#[cfg(target_os = "macos")]
extern "C" {
    fn macos_get_app_icon_base64(exe_path: *const std::os::raw::c_char) -> *mut std::os::raw::c_char;
    fn macos_pick_application_path() -> *mut std::os::raw::c_char;
    fn macos_read_app_bundle_meta(app_bundle_path: *const std::os::raw::c_char) -> *mut std::os::raw::c_char;
    fn macos_free_string(ptr: *mut std::os::raw::c_char);
}

#[cfg(target_os = "macos")]
fn macos_read_bundle_meta(app_dir: &std::path::Path) -> Option<(Option<String>, Option<String>)> {
    let path_str = app_dir.to_str()?;
    let c_path = std::ffi::CString::new(path_str).ok()?;
    unsafe {
        let res_ptr = macos_read_app_bundle_meta(c_path.as_ptr());
        if res_ptr.is_null() {
            return None;
        }
        let raw = std::ffi::CStr::from_ptr(res_ptr)
            .to_str()
            .ok()
            .map(|s| s.to_string());
        macos_free_string(res_ptr);
        let raw = raw?;
        let mut parts = raw.splitn(2, '\t');
        let exec = parts
            .next()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let display = parts
            .next()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Some((exec, display))
    }
}

/// 从 XML plist 文本中解析指定 key 对应的首个 `<string>` 值
pub fn parse_xml_plist_string_value(xml: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{}</key>", key);
    let key_idx = xml.find(&needle)?;
    let after_key = &xml[key_idx + needle.len()..];
    // 跳过 key 与 value 之间的空白与注释，仅取紧随其后的标签
    let trimmed = after_key.trim_start();
    let rest = trimmed.strip_prefix("<string>")?;
    let end_idx = rest.find("</string>")?;
    let raw_val = rest[..end_idx].trim();
    if raw_val.is_empty() {
        return None;
    }
    let decoded = raw_val
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'");
    let final_val = decoded.trim().to_string();
    if final_val.is_empty() {
        None
    } else {
        Some(final_val)
    }
}

/// 从任意本地应用路径（macOS `.app` bundle 或可执行文件）解析 `InstalledAppInfo`
pub fn resolve_app_from_path(path: &std::path::Path) -> Result<InstalledAppInfo, String> {
    let raw_str = path.to_string_lossy();
    if raw_str.trim().is_empty() || !path.exists() {
        return Err("所选应用路径不存在".to_string());
    }

    let is_app_bundle = path.is_dir()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("app"));

    if is_app_bundle {
        let app_stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "无法识别应用程序名称".to_string())?;

        let mut exec_name: Option<String> = None;
        let mut display_name: Option<String> = None;

        #[cfg(target_os = "macos")]
        if let Some((native_exec, native_display)) = macos_read_bundle_meta(path) {
            exec_name = native_exec;
            display_name = native_display;
        }

        if exec_name.is_none() || display_name.is_none() {
            let plist_path = path.join("Contents").join("Info.plist");
            if let Ok(xml) = std::fs::read_to_string(&plist_path) {
                if exec_name.is_none() {
                    exec_name = parse_xml_plist_string_value(&xml, "CFBundleExecutable");
                }
                if display_name.is_none() {
                    display_name = parse_xml_plist_string_value(&xml, "CFBundleDisplayName")
                        .or_else(|| parse_xml_plist_string_value(&xml, "CFBundleName"));
                }
            }
        }

        // 若 Info.plist 未给出可执行文件名，则回退扫描 Contents/MacOS 目录首个常规非隐藏文件
        if exec_name.is_none() {
            let macos_dir = path.join("Contents").join("MacOS");
            if let Ok(entries) = std::fs::read_dir(&macos_dir) {
                let mut candidates: Vec<String> = entries
                    .flatten()
                    .filter_map(|entry| {
                        let p = entry.path();
                        if !p.is_file() {
                            return None;
                        }
                        let name = p.file_name()?.to_str()?.to_string();
                        if name.starts_with('.') {
                            return None;
                        }
                        Some(name)
                    })
                    .collect();
                candidates.sort();
                exec_name = candidates.into_iter().next();
            }
        }

        let process_name = exec_name.unwrap_or_else(|| app_stem.clone());
        let name = display_name.unwrap_or(app_stem);
        let candidate_exe = path.join("Contents").join("MacOS").join(&process_name);
        let exe_path = if candidate_exe.exists() {
            candidate_exe.to_string_lossy().to_string()
        } else {
            path.to_string_lossy().to_string()
        };
        let icon_base64 = get_native_app_icon(&exe_path);

        return Ok(InstalledAppInfo {
            name,
            process_name,
            exe_path,
            icon_base64,
        });
    }

    if path.is_dir() {
        return Err("请选择应用程序或可执行文件，而非普通文件夹".to_string());
    }

    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "无法获取可执行文件名".to_string())?;

    let display = if file_name.to_ascii_lowercase().ends_with(".exe") && file_name.len() > 4 {
        file_name[..file_name.len() - 4].to_string()
    } else {
        file_name.clone()
    };
    let exe_path = path.to_string_lossy().to_string();
    let icon_base64 = get_native_app_icon(&exe_path);

    Ok(InstalledAppInfo {
        name: display,
        process_name: file_name,
        exe_path,
        icon_base64,
    })
}

/// 弹出系统原生文件选择窗口手动挑选本地应用，用户取消时返回 `Ok(None)`
pub fn pick_local_application() -> Result<Option<InstalledAppInfo>, String> {
    #[cfg(target_os = "macos")]
    {
        let picked = unsafe {
            let ptr = macos_pick_application_path();
            if ptr.is_null() {
                None
            } else {
                let s = std::ffi::CStr::from_ptr(ptr)
                    .to_str()
                    .ok()
                    .map(|v| v.to_string());
                macos_free_string(ptr);
                s
            }
        };
        return match picked {
            Some(p) if !p.trim().is_empty() => {
                resolve_app_from_path(std::path::Path::new(p.trim())).map(Some)
            }
            _ => Ok(None),
        };
    }

    #[cfg(target_os = "windows")]
    {
        let script = "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
            Add-Type -AssemblyName System.Windows.Forms; \
            $d = New-Object System.Windows.Forms.OpenFileDialog; \
            $d.Title = '选择应用程序'; \
            $d.Filter = '应用程序 (*.exe)|*.exe|所有文件 (*.*)|*.*'; \
            if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { Write-Output $d.FileName }";
        let mut cmd = std::process::Command::new("powershell");
        cmd.args(["-NoProfile", "-STA", "-Command", script]);
        hide_window(&mut cmd);
        let out = cmd
            .output()
            .map_err(|e| format!("拉起系统文件选择框失败: {}", e))?;
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if stdout.is_empty() {
            return Ok(None);
        }
        return resolve_app_from_path(std::path::Path::new(&stdout)).map(Some);
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = std::process::Command::new("zenity")
            .args(["--file-selection", "--title=选择应用程序"])
            .output()
        {
            if out.status.success() {
                let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return if path.is_empty() {
                    Ok(None)
                } else {
                    resolve_app_from_path(std::path::Path::new(&path)).map(Some)
                };
            }
            return Ok(None);
        }
        if let Ok(out) = std::process::Command::new("kdialog")
            .args(["--getopenfilename", ".", "--title", "选择应用程序"])
            .output()
        {
            if out.status.success() {
                let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return if path.is_empty() {
                    Ok(None)
                } else {
                    resolve_app_from_path(std::path::Path::new(&path)).map(Some)
                };
            }
            return Ok(None);
        }
        return Err("当前桌面环境未安装文件选择器，请直接手动输入进程名".to_string());
    }

    #[allow(unreachable_code)]
    Ok(None)
}

/// 扫描本地已安装应用程序列表（用于「添加应用」速选列表）
pub fn get_installed_apps() -> Vec<InstalledAppInfo> {
    let mut apps: Vec<InstalledAppInfo> = Vec::new();
    let mut seen_proc_names: std::collections::HashSet<String> = std::collections::HashSet::new();

    #[cfg(target_os = "macos")]
    {
        let mut roots = vec![std::path::PathBuf::from("/Applications")];
        if let Ok(home) = std::env::var("HOME") {
            roots.push(std::path::PathBuf::from(home).join("Applications"));
        }
        roots.push(std::path::PathBuf::from("/System/Applications"));

        let mut push_bundle = |bundle_path: &std::path::Path| {
            if let Ok(info) = resolve_app_from_path(bundle_path) {
                if seen_proc_names.insert(info.process_name.clone()) {
                    apps.push(info);
                }
            }
        };

        for root in roots {
            let Ok(entries) = std::fs::read_dir(&root) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let is_app = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("app"));
                if is_app {
                    push_bundle(&path);
                } else if let Ok(sub_entries) = std::fs::read_dir(&path) {
                    // 仅再向下探测 1 层目录（如 /Applications/Utilities）
                    for sub in sub_entries.flatten() {
                        let sub_path = sub.path();
                        if sub_path.is_dir()
                            && sub_path
                                .extension()
                                .and_then(|e| e.to_str())
                                .is_some_and(|e| e.eq_ignore_ascii_case("app"))
                        {
                            push_bundle(&sub_path);
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        let mut roots: Vec<std::path::PathBuf> = Vec::new();
        for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Ok(val) = std::env::var(env_key) {
                roots.push(std::path::PathBuf::from(val));
            }
        }
        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            roots.push(std::path::PathBuf::from(local_app).join("Programs"));
        }

        let is_noisy_exe = |file_lower: &str| {
            ["unins", "setup", "update", "crash", "helper", "elevat"]
                .iter()
                .any(|kw| file_lower.contains(kw))
        };

        let mut collect_dir = |dir: &std::path::Path, depth: u8| {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return Vec::new();
            };
            let mut sub_dirs = Vec::new();
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    if depth < 2 {
                        sub_dirs.push(p);
                    }
                    continue;
                }
                let is_exe = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
                if !is_exe {
                    continue;
                }
                let lower = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if is_noisy_exe(&lower) {
                    continue;
                }
                if let Ok(info) = resolve_app_from_path(&p) {
                    if seen_proc_names.insert(info.process_name.to_ascii_lowercase()) {
                        apps.push(info);
                    }
                }
            }
            sub_dirs
        };

        for root in roots {
            let level1 = collect_dir(&root, 1);
            for sub in level1 {
                let _ = collect_dir(&sub, 2);
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        let mut dirs = vec![std::path::PathBuf::from("/usr/share/applications")];
        if let Ok(home) = std::env::var("HOME") {
            dirs.push(std::path::PathBuf::from(home).join(".local/share/applications"));
        }
        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) != Some("desktop") {
                    continue;
                }
                let Ok(content) = std::fs::read_to_string(&p) else {
                    continue;
                };
                let mut in_entry = false;
                let mut no_display = false;
                let mut name: Option<String> = None;
                let mut exec_raw: Option<String> = None;
                for line in content.lines() {
                    let trimmed = line.trim();
                    if trimmed.starts_with('[') {
                        in_entry = trimmed == "[Desktop Entry]";
                        continue;
                    }
                    if !in_entry || trimmed.starts_with('#') {
                        continue;
                    }
                    if let Some(v) = trimmed.strip_prefix("NoDisplay=") {
                        if v.trim().eq_ignore_ascii_case("true") {
                            no_display = true;
                        }
                    } else if name.is_none() {
                        if let Some(v) = trimmed.strip_prefix("Name=") {
                            let val = v.trim();
                            if !val.is_empty() {
                                name = Some(val.to_string());
                            }
                        }
                    } else if exec_raw.is_none() {
                        if let Some(v) = trimmed.strip_prefix("Exec=") {
                            let val = v.trim();
                            if !val.is_empty() {
                                exec_raw = Some(val.to_string());
                            }
                        }
                    }
                }
                if no_display {
                    continue;
                }
                if let (Some(disp), Some(exec_cmd)) = (name, exec_raw) {
                    let first_token = exec_cmd
                        .trim_start_matches('"')
                        .split(['"', ' '])
                        .find(|s| !s.is_empty())
                        .unwrap_or("");
                    let proc_name = std::path::Path::new(first_token)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if !proc_name.is_empty() && seen_proc_names.insert(proc_name.clone()) {
                        apps.push(InstalledAppInfo {
                            name: disp,
                            process_name: proc_name,
                            exe_path: first_token.to_string(),
                            icon_base64: None,
                        });
                    }
                }
            }
        }
    }

    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    apps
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

#[cfg(test)]
mod tests {
    use super::{parse_xml_plist_string_value, resolve_app_from_path};

    fn unique_temp_dir(label: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "auroweave_process_test_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).expect("创建临时测试目录失败");
        dir
    }

    #[test]
    fn parse_xml_plist_string_value_handles_standard_and_entities() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>studio</string>
    <key>CFBundleDisplayName</key>
    <string>Foo &amp; Bar &lt;Dev&gt;</string>
    <key>EmptyKey</key>
    <string>   </string>
</dict>
</plist>"#;
        assert_eq!(
            parse_xml_plist_string_value(xml, "CFBundleExecutable").as_deref(),
            Some("studio")
        );
        assert_eq!(
            parse_xml_plist_string_value(xml, "CFBundleDisplayName").as_deref(),
            Some("Foo & Bar <Dev>")
        );
        assert_eq!(parse_xml_plist_string_value(xml, "EmptyKey"), None);
        assert_eq!(parse_xml_plist_string_value(xml, "MissingKey"), None);
    }

    #[test]
    fn resolve_app_from_path_reads_bundle_executable_and_display_name() {
        let root = unique_temp_dir("bundle_plist");
        let app_dir = root.join("Android Studio.app");
        let contents = app_dir.join("Contents");
        let macos_dir = contents.join("MacOS");
        std::fs::create_dir_all(&macos_dir).unwrap();

        let plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDisplayName</key>
    <string>Android Studio</string>
    <key>CFBundleExecutable</key>
    <string>studio</string>
</dict>
</plist>"#;
        std::fs::write(contents.join("Info.plist"), plist).unwrap();
        let bin_path = macos_dir.join("studio");
        std::fs::write(&bin_path, b"#!/bin/sh\n").unwrap();

        let resolved = resolve_app_from_path(&app_dir).expect("应成功解析 .app bundle");
        assert_eq!(resolved.process_name, "studio");
        assert_eq!(resolved.name, "Android Studio");
        assert_eq!(resolved.exe_path, bin_path.to_string_lossy());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_app_from_path_falls_back_to_macos_binary_when_plist_missing() {
        let root = unique_temp_dir("bundle_fallback");
        let app_dir = root.join("MyTool.app");
        let macos_dir = app_dir.join("Contents").join("MacOS");
        std::fs::create_dir_all(&macos_dir).unwrap();
        std::fs::write(macos_dir.join(".DS_Store"), b"").unwrap();
        let bin_path = macos_dir.join("custom-bin");
        std::fs::write(&bin_path, b"").unwrap();

        let resolved = resolve_app_from_path(&app_dir).expect("应回退读取 Contents/MacOS 文件");
        assert_eq!(resolved.process_name, "custom-bin");
        assert_eq!(resolved.name, "MyTool");
        assert_eq!(resolved.exe_path, bin_path.to_string_lossy());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_app_from_path_handles_exe_file_and_rejects_plain_dir() {
        let root = unique_temp_dir("exe_and_dir");
        let exe_file = root.join("Telegram.exe");
        std::fs::write(&exe_file, b"").unwrap();

        let resolved = resolve_app_from_path(&exe_file).expect("应解析 .exe 可执行文件");
        assert_eq!(resolved.process_name, "Telegram.exe");
        assert_eq!(resolved.name, "Telegram");
        assert_eq!(resolved.exe_path, exe_file.to_string_lossy());

        let plain_dir = root.join("NotAnApp");
        std::fs::create_dir_all(&plain_dir).unwrap();
        assert!(resolve_app_from_path(&plain_dir).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }
}

