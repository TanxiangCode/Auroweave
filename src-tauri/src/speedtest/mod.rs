/// Auroweave 智能测速模块
/// 作者: TanXiang
pub mod throughput;
pub mod scheduler;
pub mod plane;

use serde::{Deserialize, Serialize};
use std::fs;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThroughputResult {
    pub download_bps: u64,
    pub upload_bps: u64,
    pub tested_at: i64,
    #[serde(skip)]
    pub(crate) network: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchProgress {
    pub current_index: usize,
    pub total: usize,
    pub current_node: String,
    pub result: Option<ThroughputResult>,
}

/// 有效吞吐读数判定：下载与上传都为 0 即「没测出来」，不是节点真实带宽。
///
/// 0 bps 写进历史库会被当成该节点真实的下行速率，污染吞吐曲线与「按速度」
/// 排序；推给探测表又会让失败节点拿到速度分。批量主路径、队尾补测、selector
/// 降级与单点命令共用这一个判据（历史实现四处各写一遍，改一处漏三处）。
pub(crate) fn is_valid_throughput(res: &ThroughputResult) -> bool {
    res.download_bps > 0 || res.upload_bps > 0
}

/// 仅持久化与联动有效的吞吐测速结果（判定见 [`is_valid_throughput`]）。
///
/// 数据库写入含 fsync，经 `spawn_blocking` 落地，避免阻塞 async worker。
/// 返回写库任务句柄：批量路径不需等待（写完即写，进度事件不等 fsync），
/// 单点命令需要 await——旧实现是同步写，调用方拿到返回值时记录已在库里。
pub(crate) fn record_valid_result(
    app: &tauri::AppHandle,
    tag: &str,
    res: &ThroughputResult,
) -> Option<tokio::task::JoinHandle<()>> {
    if !is_valid_throughput(res) || res.network != crate::probe::scheduler::network_epoch() {
        return None;
    }
    let (dl, ul) = (res.download_bps, res.upload_bps);
    let db_tag = tag.to_string();
    let write = tokio::task::spawn_blocking(move || {
        crate::core::stats_db::add_speedtest_record(&db_tag, dl, ul, None);
    });
    crate::probe::on_throughput_measured(app, tag.to_string(), dl, res.tested_at, res.network);
    Some(write)
}

/// 从 settings.json 中安全地读取本地代理端口与 ClashAPI 端口，不存在则返回默认 (8890, 9090)
///
/// 注意：必须从 `crate::get_config_dir()`（统一数据根目录）读取，
/// 与 `commands::settings::settings_get_internal` 保持同一路径，
/// 严禁使用 Tauri 的 `app_config_dir()`（其按 bundle identifier 解析，与实际写入路径不一致）。
pub fn get_configured_ports(_app_handle: &tauri::AppHandle) -> (u16, u16) {
    let path = crate::get_config_dir().join("settings.json");
    if path.exists() {
        if let Ok(content) = fs::read_to_string(&path) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&content) {
                let m = val.get("mixed_port").and_then(|p| p.as_u64()).unwrap_or(8890).min(65535) as u16;
                let c = val.get("clash_api_port").and_then(|p| p.as_u64()).unwrap_or(9090).min(65535) as u16;
                return (m, c);
            }
        }
    }
    (8890, 9090)
}

/// 从 settings.json 中安全地读取本地代理端口，不存在则返回默认端口 8890
pub fn get_mixed_port(app_handle: &tauri::AppHandle) -> u16 {
    get_configured_ports(app_handle).0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(dl: u64, ul: u64) -> ThroughputResult {
        ThroughputResult {
            download_bps: dl,
            upload_bps: ul,
            tested_at: 0,
            network:0,
        }
    }

    #[test]
    fn all_zero_result_is_not_valid_throughput() {
        // 「没测出来」不等于「0 带宽」：不得写历史库、不得推探测权重
        assert!(!is_valid_throughput(&result(0, 0)));
    }

    #[test]
    fn partial_or_full_readings_are_valid() {
        assert!(is_valid_throughput(&result(1024, 0)));
        assert!(is_valid_throughput(&result(0, 512)));
        assert!(is_valid_throughput(&result(9_000_000, 3_000_000)));
    }
}
