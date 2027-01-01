//! 负载均衡管理器 —— balance 组的应用侧出口轮换
//! 作者: TanXiang
//!
//! 背景（2026-10-17）：sing-box 无原生 LB 出站（分组类仅 Selector/URLTest，
//! 官方文档 v1.14.3；Hiddify 的 `balancer` 出站来自其内核 fork，原版直接
//! 拒绝加载——hiddify-app #2104 `unknown load balance strategy`）。因此
//! 负载均衡以应用侧定时轮换实现：每 interval 在 balance 组的健康成员间
//! round-robin 切换选中出口。轮换只影响新连接（balance 组
//! `interrupt_exist_connections: false`），长连接保持在原节点。
//!
//! 与其他组件的关系：
//! - 健康守卫仍负责节点真死时的立即转移（LB 每轮跳过探测失败成员）；
//! - 批量测速 selector 轮换期间 LB 挂起（复用 selector suspension 标志）；
//! - LB 开启时 balance 组内手选会被下一次轮换覆盖，关闭即恢复纯手动。
use crate::core::clash_api::ClashApiClient;
use log::{debug, info, warn};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use tokio::sync::RwLock;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// 管理器 tick：轮换到期检查粒度（间隔下限 10s，tick 5s 足够精确）
const TICK_MS: u64 = 5_000;

/// 轮换目标选择（纯函数，可单测）
///
/// 消除数字游标在健康列表伸缩时的漂移：
/// 1. 若当前节点在健康列表中，直接顺推至下一位（环绕）；
/// 2. 若当前节点不在健康列表（如当前为 auto 或节点已失效），尝试以上次轮换记忆寻位顺推；
/// 3. 均未命中则兜底选择健康列表首位。
/// 单节点池且当前已是该节点、或列表为空时返回 None（无处可轮）。
pub fn rotate_by_tag(
    healthy: &[String],
    current: &str,
    last_rotated: Option<&str>,
) -> Option<String> {
    let len = healthy.len();
    if len == 0 {
        return None;
    }
    if len == 1 {
        return if healthy[0] == current {
            None
        } else {
            Some(healthy[0].clone())
        };
    }

    // 1. 优先以 current 寻位
    if let Some(pos) = healthy.iter().position(|t| t == current) {
        return Some(healthy[(pos + 1) % len].clone());
    }

    // 2. current 不在健康列表时，以上次轮换记录寻位顺推
    if let Some(last) = last_rotated {
        if let Some(pos) = healthy.iter().position(|t| t == last) {
            return Some(healthy[(pos + 1) % len].clone());
        }
    }

    // 3. 兜底返回第一个健康节点
    Some(healthy[0].clone())
}

/// 负载均衡配置（小结构体，用 std 同步锁：update_config 需在持有外部槽位锁时
/// 同步调用，避免跨 await 的 Send 问题）
#[derive(Debug, Clone)]
pub struct LoadBalanceConfig {
    pub enabled: bool,
    pub interval_ms: i64,
}

/// 负载均衡管理器：balance 组出口轮换
///
/// 生命周期镜像 GuardSlot 模式：ensure_pipeline 缺位补建、常驻循环、
/// 退出钩子停止。配置可由 `load_balance_apply` 命令就地热更新。
pub struct LoadBalanceManager {
    cfg: std::sync::RwLock<LoadBalanceConfig>,
    table: Arc<RwLock<super::table::ProbeTable>>,
    client: ClashApiClient,
    /// 批量测速 selector 轮换期间 LB 挂起（复用同一 suspension 标志）
    selector: Arc<super::selector::AutoSelector>,
    /// 上次成功轮换或外部选择的目标 tag（替代容易漂移的数字游标）
    last_rotated: std::sync::RwLock<Option<String>>,
    last_switch_at: AtomicI64,
    loop_started: AtomicBool,
    stopped: AtomicBool,
}

impl LoadBalanceManager {
    pub fn new(
        cfg: LoadBalanceConfig,
        table: Arc<RwLock<super::table::ProbeTable>>,
        selector: Arc<super::selector::AutoSelector>,
    ) -> Self {
        Self {
            cfg: std::sync::RwLock::new(cfg),
            table,
            client: ClashApiClient::new(None),
            selector,
            last_rotated: std::sync::RwLock::new(None),
            // 初始化为当前时间，给应用冷启动完整的稳定观察期，避免启动 5s 内强切
            last_switch_at: AtomicI64::new(now_ms()),
            loop_started: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        }
    }

    /// 外部选择协同感知（用户在 balance 组手选或守卫 4b 组内容灾）：
    /// 重置计时器，赋予完整周期的静默观察期，消除瞬时双重切换与覆盖
    pub fn notify_external_selection(&self, node_tag: &str) {
        let now = now_ms();
        self.last_switch_at.store(now, Ordering::Relaxed);
        let mut mem = self.last_rotated.write().unwrap_or_else(|e| e.into_inner());
        *mem = Some(node_tag.to_string());
        info!("[lb] 感知到外部选择 {}，重置轮换倒计时", node_tag);
    }

    /// 就地热更新配置（`load_balance_apply` 命令调用）
    pub fn update_config(&self, enabled: bool, interval_ms: i64) {
        let mut cfg = self.cfg.write().unwrap_or_else(|e| e.into_inner());
        if cfg.enabled != enabled && enabled {
            // 重新开启时以开启时刻作为 T0 计时原点，等待一个完整周期后轮换
            self.last_switch_at.store(now_ms(), Ordering::Relaxed);
        }
        cfg.enabled = enabled;
        cfg.interval_ms = interval_ms.max(10_000);
        info!(
            "[lb] 配置更新: {}（间隔 {}s）",
            if enabled { "开启" } else { "关闭" },
            cfg.interval_ms / 1000
        );
    }

    /// 停止轮换循环（退出钩子）
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }

    /// 执行一轮轮换检查。返回是否实际切换。
    async fn run_once(&self) -> bool {
        let cfg = self.cfg.read().unwrap_or_else(|e| e.into_inner()).clone();
        if !cfg.enabled {
            return false;
        }
        if self.selector.is_suspended() {
            return false;
        }
        let now = now_ms();
        let last = self.last_switch_at.load(Ordering::Relaxed);
        if last != 0 && now - last < cfg.interval_ms {
            return false;
        }

        // 一次 /proxies 同时取成员与当前选中（带 1s TTL 快照）
        let ticket = self.client.ticket();
        let Some(proxies) = self.client.get_proxies().await.ok() else {
            return false;
        };
        let Some(node) = proxies.get("proxies").and_then(|p| p.get("balance")) else {
            return false;
        };
        let Some(all) = node.get("all").or_else(|| node.get("outbounds")) else {
            return false;
        };
        let Some(arr) = all.as_array() else {
            return false;
        };
        let members: Vec<String> = arr
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect();
        let current = node
            .get("now")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        if members.len() < 2 {
            return false;
        }
        let fresh_ms = self.selector.config().await.fresh_ms;
        let healthy: Vec<String> = {
            let t = self.table.read().await;
            t.fresh_success_members(&members, now, fresh_ms)
        };
        let last_rotated_tag = self
            .last_rotated
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(tag) = rotate_by_tag(&healthy, &current, last_rotated_tag.as_deref()) else {
            debug!(
                "[lb] 无可轮换目标（健康 {}/{}，当前 {}）",
                healthy.len(),
                members.len(),
                current
            );
            return false;
        };

        let policy = self.selector.config().await;
        if self
            .selector
            .check_path(
                &self.client,
                &tag,
                &policy.probe_url,
                policy.preflight_timeout_ms,
                false,
            )
            .await
            .is_err()
            || self.selector.is_suspended()
        {
            return false;
        }
        match self
            .client
            .commit(
                ticket,
                "balance",
                Some(&current),
                None,
                &tag,
                crate::core::clash_api::Cleanup::Preserve,
            )
            .await
        {
            Ok(_) => {
                let mut mem = self.last_rotated.write().unwrap_or_else(|e| e.into_inner());
                *mem = Some(tag.clone());
                self.last_switch_at.store(now, Ordering::Relaxed);
                info!("[lb] 轮换出口: {} -> {}", current, tag);
                true
            }
            Err(e) => {
                warn!("[lb] 轮换到 {} 失败: {}", tag, e);
                false
            }
        }
    }

    /// 常驻轮换循环（幂等：ensure_pipeline 重复调用安全）
    pub fn spawn_loop(self: &Arc<Self>) {
        if self.loop_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            while !this.stopped.load(Ordering::Relaxed) {
                let _ = this.run_once().await;
                tokio::time::sleep(std::time::Duration::from_millis(TICK_MS)).await;
            }
            info!("[lb] 轮换循环退出");
        });
    }
}

#[cfg(test)]
mod tests {
    use super::rotate_by_tag;

    fn tags(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn rotate_advances_and_skips_current() {
        let h = tags(&["a", "b", "c"]);
        // 当前 a -> 推进到 b
        assert_eq!(rotate_by_tag(&h, "a", None), Some("b".into()));
        // 当前 b -> 推进到 c
        assert_eq!(rotate_by_tag(&h, "b", None), Some("c".into()));
        // 当前 c -> 环绕回 a
        assert_eq!(rotate_by_tag(&h, "c", None), Some("a".into()));
    }

    #[test]
    fn rotate_none_when_single_member_is_current() {
        let h = tags(&["a"]);
        assert_eq!(rotate_by_tag(&h, "a", None), None);
    }

    #[test]
    fn rotate_none_when_empty() {
        assert_eq!(rotate_by_tag(&[], "a", None), None);
    }

    #[test]
    fn rotate_current_not_in_healthy_uses_last_rotated() {
        // 当前节点 dead 不在健康列表，按 last_rotated = "a" 顺推到 "b"
        let h = tags(&["a", "b", "c"]);
        assert_eq!(rotate_by_tag(&h, "dead", Some("a")), Some("b".into()));
    }

    #[test]
    fn rotate_current_and_last_not_in_healthy_defaults_first() {
        // 当前节点与上次记录均不在健康列表，兜底选择健康列表首位
        let h = tags(&["x", "y"]);
        assert_eq!(rotate_by_tag(&h, "dead", Some("z")), Some("x".into()));
    }
}
