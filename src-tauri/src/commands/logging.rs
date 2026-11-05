/// IPC 命令 — 日志管理（读取 / 清理）
/// 作者: TanXiang
///
/// 日志目录统一使用 crate::get_log_dir()（= get_data_root()/logs），
/// 与 lib.rs 中 tauri-plugin-log 的写入目录保持一致。
/// Windows 为 %ProgramData%\Auroweave\logs，macOS 为 ~/Library/Application Support/Auroweave/logs。
use crate::error::ApiResponse;
use std::fs;

/// 读取主程序日志（最近 N 行，默认 500 行）
#[tauri::command]
pub async fn log_read_app(lines: Option<usize>) -> ApiResponse<String> {
    let limit = lines.unwrap_or(500);
    let log_path = crate::get_log_dir().join("auroweave.log");
    if !log_path.exists() {
        return ApiResponse::ok(String::new());
    }
    match fs::read_to_string(&log_path) {
        Ok(content) => {
            // 返回最后 N 行
            let all_lines: Vec<&str> = content.lines().collect();
            let start = all_lines.len().saturating_sub(limit);
            ApiResponse::ok(all_lines[start..].join("\n"))
        }
        Err(e) => ApiResponse::err(format!("读取主程序日志失败: {}", e), 500),
    }
}

/// 定位最新的系统服务日志文件（优先匹配按天轮转的 `service_yyyyMMdd.log`，回退 `service.log`）
pub fn resolve_latest_service_log(log_dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut dated_logs: Vec<std::path::PathBuf> = std::fs::read_dir(log_dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.starts_with("service_") && name.ends_with(".log"))
        })
        .collect();
    dated_logs.sort();
    if let Some(latest) = dated_logs.pop() {
        if latest.exists() {
            return Some(latest);
        }
    }
    let legacy = log_dir.join("service.log");
    legacy.exists().then_some(legacy)
}

/// 读取系统服务日志（最近 N 行，默认 500 行）
#[tauri::command]
pub async fn log_read_service(lines: Option<usize>) -> ApiResponse<String> {
    let limit = lines.unwrap_or(500);
    let Some(log_path) = resolve_latest_service_log(&crate::get_log_dir()) else {
        return ApiResponse::ok(String::new());
    };
    match fs::read_to_string(&log_path) {
        Ok(content) => {
            // 返回最后 N 行
            let all_lines: Vec<&str> = content.lines().collect();
            let start = all_lines.len().saturating_sub(limit);
            ApiResponse::ok(all_lines[start..].join("\n"))
        }
        Err(e) => ApiResponse::err(format!("读取服务日志失败: {}", e), 500),
    }
}

/// 读取内核 sing-box 日志文件（最近 N 行，默认 500 行）
/// 日志来源：sidecar stdout/stderr 分流写入的 logs/singbox.log（含轮转 .old）
#[tauri::command]
pub async fn log_read_kernel(lines: Option<usize>) -> ApiResponse<String> {
    let limit = lines.unwrap_or(500);
    let log_path = crate::get_log_dir().join("singbox.log");
    if !log_path.exists() {
        return ApiResponse::ok(String::new());
    }
    match fs::read_to_string(&log_path) {
        Ok(content) => {
            let all_lines: Vec<&str> = content.lines().collect();
            let start = all_lines.len().saturating_sub(limit);
            ApiResponse::ok(all_lines[start..].join("\n"))
        }
        Err(e) => ApiResponse::err(format!("读取内核日志失败: {}", e), 500),
    }
}


/// 清空所有日志文件（主程序、服务、内核）
#[tauri::command]
pub async fn log_clear_all() -> ApiResponse<()> {
    log::info!("[logging] 用户请求清空所有日志文件");
    let log_dir = crate::get_log_dir();
    let mut files = vec![
        log_dir.join("auroweave.log"),
        log_dir.join("service.log"),
        log_dir.join("singbox.log"),
        log_dir.join("singbox.log.old"),
    ];
    if let Ok(entries) = fs::read_dir(&log_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.starts_with("service_") && name.ends_with(".log"))
            {
                files.push(p);
            }
        }
    }
    let mut errors: Vec<String> = Vec::new();
    for path in &files {
        if path.exists() {
            if let Err(e) = fs::write(path, "") {
                errors.push(format!("{:?}: {}", path.file_name().unwrap_or_default(), e));
            } else {
                log::info!("[logging] 已清空日志文件: {:?}", path.file_name().unwrap_or_default());
            }
        }
    }
    if errors.is_empty() {
        ApiResponse::ok(())
    } else {
        ApiResponse::err(format!("部分日志清空失败: {}", errors.join("; ")), 500)
    }
}
