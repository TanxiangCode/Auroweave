/// 主实例出口轮换互斥
/// 作者: TanXiang
///
/// 「临时把用户的 selector 组切到被测节点、测完还原」是吞吐与解锁共同的降级路径。
/// 两个轮换并发会互相踩用户出口，且各自的「还原原选择」互相覆盖——**最后还原的
/// 那个赢**，用户可能被永久留在另一个批次的被测节点上。
///
/// 单许可、跨批量与单点共用。持锁期间应同时 `set_probe_suspended(true)`，
/// 否则自动优选会在驻留期过后把正在测的节点切走。
use std::sync::OnceLock;
use tokio::sync::Mutex;

pub fn rotation_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}
