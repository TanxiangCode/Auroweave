/// 主实例出口轮换互斥
/// 作者: TanXiang
///
/// 「临时把用户的 selector 组切到被测节点、测完还原」是吞吐与解锁共同的降级路径。
/// 两个轮换并发会互相踩用户出口，且各自的「还原原选择」互相覆盖——**最后还原的
/// 那个赢**，用户可能被永久留在另一个批次的被测节点上。
///
/// 单许可、跨批量与单点共用。持锁期间应同时挂起自动优选与健康守卫
/// （`probe::full_suspend`，RAII 句柄），否则优选会在驻留期过后把正在测的节点
/// 切走，守卫还会对临时选中的坏节点触发伪故障转移。
use crate::core::clash_api::ClashApiClient;
use std::sync::OnceLock;
use tokio::sync::Mutex;

pub fn rotation_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// 把 selector 组还原到轮换前的选中节点
///
/// 这条曾经有三份手写实现（吞吐批量降级、吞吐单点降级、解锁降级）。判据完全
/// 一样——**还原失败重试一次，两次都失败必须显式告警**——而它正是「用户被永久
/// 留在被测节点上」这个历史缺陷的所在，复制三遍等于修一处漏两处。
///
/// `original_now` 为空表示轮换前根本没读到选中值（内核异常窗口），此时**不做
/// 任何写动作**：往组里 PUT 一个猜的值比留在被测节点更糟。
///
/// 调用方负责持 `rotation_lock` 与挂起句柄：它们的作用域比单个节点的测量更大，
/// 收进本函数会让批量路径每测一个节点就放一次锁、彼此插队。
pub async fn restore_egress(
    client: &ClashApiClient,
    group_tag: &str,
    original_now: &str,
    context: &str,
) {
    if original_now.is_empty() || client.interrupted() {
        return;
    }
    if let Err(e) = client.select_node(group_tag, original_now).await {
        log::warn!("[rotation] {}：还原节点选择失败（重试一次）: {}", context, e);
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if let Err(e2) = client.select_node(group_tag, original_now).await {
            log::error!(
                "[rotation] {}：还原两次失败，用户可能停留在被测节点: {}",
                context,
                e2
            );
        }
    }
}
