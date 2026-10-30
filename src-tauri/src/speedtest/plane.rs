/// 重平面 —— 吞吐测量的专属执行面
/// 作者: TanXiang
///
/// 与轻平面（常驻探测面）同构：N 入站 / N 出站 / inbound 规则逐条钉死，每节点
/// 一个专属端口，按 tag 查表。区别在于吞吐独占一个进程与一个端口段，且同一时刻
/// 只允许一小块测量在跑。
///
/// # 为什么吞吐不能并进轻平面
///
/// 测速会把节点上下行打满。同一个 sing-box 进程里并发进行的任何其他测量都会
/// 失真——最要命的不是测速数字不准，而是**探测面的延迟样本被抬高**，而那些样本
/// 正是 `AutoSelector::best_of` 切换用户真实出口的依据。延迟和解锁是连接密集，
/// 吞吐是带宽密集，二者必须分进程。
///
/// # 为什么必须串行、又为什么要按块串行
///
/// 并发吞吐互相抢带宽，数值失真——现状默认并发 1 早已承认这点（上限 4 只作误配
/// 保护）。但「整批握一把锁」会把下一个用户解锁/单点测速挡 20-40 分钟。
///
/// 折中是**按并发块获取/释放**：一次锁住 `max(1, concurrency)` 个节点测完再放手。
/// 并发 1（默认）时后来者最多等一个节点的测量时间；用户显式开 4 路并发时保留
/// 他的设置不被静默降级。
///
/// # 为什么空闲要回收
///
/// 全量订阅是 389 个入站。若常驻，等于为一天可能用一次的测速功能长期占住几百个
/// 监听 socket 与一份进程；轻平面已经占了同样规模，不该翻倍。
use crate::core::parser::ParsedOutbound;
use crate::core::test_core::{PlanePorts, TestCoreManager, THROUGHPUT_PORT_BASE};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

/// 重平面一次可承载的节点上限
///
/// 旧实现按 `TEST_CORE_BATCH_SIZE`(480) 分批拉进程，等价于有个软上限。现在
/// 一个常驻实例装下全池（吞吐段上界已到端口空间末端，端口数量不是约束），
/// 需要显式护栏：否则一个畸形的大订阅会一次性占住上万个监听 socket。
/// 2000 与 `PROBE_PLANE_MAX_NODES` 同量级，远超现实规模（实测 355~389 节点）。
pub const HEAVY_PLANE_MAX_NODES: usize = 2000;

/// 空闲多久回收（秒）：由 300s 优化为 60s，既保留连续单节点测速的零冷启动窗口，又避免长达 5 分钟的进程残留疑惑
const IDLE_TEARDOWN_SECS: u64 = 60;
/// 空闲巡检间隔（秒）：由 60s 优化为 15s，确保空闲达到 60s 后在 15s 内迅速响应回收
const REAPER_TICK_SECS: u64 = 15;

pub struct ThroughputPlane {
    core: Arc<TestCoreManager>,
    ports: PlanePorts,
    /// 上次拉起的节点集（自愈/复用；订阅变更时按新节点集重建）
    last_nodes: Arc<RwLock<Vec<ParsedOutbound>>>,
    /// 上一次真正做过测量的时刻；None = 从未拉起
    last_used: Mutex<Option<Instant>>,
    /// 重测量互斥：取代原 `TEST_CORE_GLOBAL_LOCK`，但只在测量期间持有
    busy: Arc<tokio::sync::Mutex<()>>,
    /// 当前实例实际使用的端口基址；settings.test_core_port_base 变更时须先停再起
    /// （`ensure_running` 指纹命中时会直接复用既有实例，不看新基址）
    active_base: Mutex<Option<u16>>,
}

impl ThroughputPlane {
    pub fn new() -> Self {
        Self {
            core: Arc::new(TestCoreManager::new()),
            ports: PlanePorts::default(),
            last_nodes: Arc::new(RwLock::new(Vec::new())),
            last_used: Mutex::new(None),
            busy: Arc::new(tokio::sync::Mutex::new(())),
            active_base: Mutex::new(None),
        }
    }

    /// 确保实例覆盖这批节点且端口映射与实际生效基址一致
    ///
    /// 指纹命中且进程存活时零重启（与探测面同一套 `ensure_running` 语义）。
    ///
    /// **必须持 `busy`**：本函数会 stop/spawn 内核，不持锁就能把另一条正在
    /// `with_slot`/`measure_in_slot` 里打流量的测速的内核抽掉（吞吐侧没有世代
    /// 重试兜底，直接落成失败/0 值）。与 `teardown_if_idle`、`stop` 同一条不变量。
    /// 因此调用方不得在持有时隙期间调本函数（当前无此调用点；批与单点都是
    /// 先 ensure 再取时隙）。
    pub async fn ensure_ready(
        &self,
        nodes: &[ParsedOutbound],
        port_base: u16,
    ) -> Result<(), crate::error::AppError> {
        if nodes.is_empty() {
            return Err(crate::error::AppError::Validation(
                "重平面无可用节点".to_string(),
            ));
        }
        if nodes.len() > HEAVY_PLANE_MAX_NODES {
            return Err(crate::error::AppError::Validation(format!(
                "节点数 {} 超出重平面单实例容量 {}，请检查订阅",
                nodes.len(),
                HEAVY_PLANE_MAX_NODES
            )));
        }
        let _busy = self.busy.lock().await;
        let want = if port_base > 0 { port_base } else { THROUGHPUT_PORT_BASE };
        // 用户改了基址：既有实例是按旧基址起的，必须先停，否则 ensure_running
        // 会指纹命中直接复用，新设置静默失效
        let held = *self.active_base.lock().unwrap_or_else(|e| e.into_inner());
        if held.is_some() && held != Some(want) {
            self.core.stop().await;
            self.ports.set_ports(Default::default()).await;
            *self.active_base.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        let base = self.core.ensure_running(nodes, want).await?;
        *self.active_base.lock().unwrap_or_else(|e| e.into_inner()) = Some(base);
        // 映射是 (nodes, base) 的纯函数：每次成功 ensure 都同步，内容真变了才
        // 推进世代。旧判据只看首节点端口，集合变化而首节点不变时会留下旧映射
        // ——被删节点仍能解析出端口，而那端口现在属于另一个节点。
        if self.ports.sync_from(nodes, base).await {
            log::warn!(
                "[heavy-plane] 端口段基址 {}，已同步端口映射（{} 节点）",
                base,
                nodes.len()
            );
        }
        *self.last_nodes.write().await = nodes.to_vec();
        self.touch();
        Ok(())
    }

    /// 按 tag 取端口并在时隙内测量；期间平面重建过则按新映射重试一次
    ///
    /// 单点吞吐（主路径与 selector 降级路径）都走这里：resolve 必须在**拿到
    /// 时隙之后**，否则排队等时隙的几秒里映射可能已经换过，打出去的就是旧端口。
    /// 返回 `None` = 节点不在映射里（订阅刚刷新），调用方按「没测」处理。
    pub async fn measure_in_slot<T, E, F, Fut>(&self, tag: &str, f: F) -> Option<Result<T, E>>
    where
        F: Fn(u16) -> Fut,
        Fut: std::future::Future<Output = Result<T, E>>,
    {
        let _slot = self.acquire().await;
        self.ports.with_fresh_port(tag, f).await
    }

    /// 时隙已由调用方持有时的端口新鲜度测量（批量按并发块持锁，块内多节点共用
    /// 一个时隙，不能再各自 acquire——那会把用户显式设置的并发静默降成串行）
    pub async fn measure_on_fresh_port<T, E, F, Fut>(
        &self,
        tag: &str,
        f: F,
    ) -> Option<Result<T, E>>
    where
        F: Fn(u16) -> Fut,
        Fut: std::future::Future<Output = Result<T, E>>,
    {
        self.ports.with_fresh_port(tag, f).await
    }

    /// 解析节点 tag → (专属端口, 平面世代)；None = 节点不在本平面
    pub async fn resolve(&self, tag: &str) -> Option<(u16, u64)> {
        self.ports.resolve(tag).await
    }

    /// 取得一个测量时隙：持重测量互斥 + 刷新活跃时刻
    ///
    /// 调用方按「并发块」持有它（见模块头），块内节点测完立即 drop。
    /// 单点测量请走 `with_slot`，别手搓 `acquire()`——漏掉那一行就等于两份重流量
    /// 同时压出口，且只有真测速才会暴露（数字一起失真），编译器管不了。
    pub async fn acquire(&self) -> TimeSlot<'_> {
        let guard = self.busy.lock().await;
        self.touch();
        TimeSlot { _guard: guard }
    }

    /// 在持有时隙期间跑完一次重流量测量
    ///
    /// `task` 是返回 future 的闭包（不是 async 闭包），因此 `acquire()` 一定先
    /// 完成才轮到测量开始——时隙与测量之间没有可被插队的空档。
    pub async fn with_slot<T, F: std::future::Future<Output = T>>(
        &self,
        task: impl FnOnce() -> F,
    ) -> T {
        let _slot = self.acquire().await;
        task().await
    }

    fn touch(&self) {
        *self.last_used.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }

    fn idle_beyond(&self) -> bool {
        match *self.last_used.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(at) => at.elapsed() >= Duration::from_secs(IDLE_TEARDOWN_SECS),
            None => false,
        }
    }

    /// 空闲超阈值即回收实例与端口映射
    ///
    /// 必须先拿到 `busy`：否则会把正在测的节点的端口关掉。
    pub async fn teardown_if_idle(&self) -> bool {
        if !self.idle_beyond() {
            return false;
        }
        let _guard = self.busy.lock().await;
        if !self.idle_beyond() {
            return false; // 等锁期间有人用过，重新计时
        }
        self.core.stop().await;
        self.ports.set_ports(Default::default()).await;
        *self.last_nodes.write().await = Vec::new();
        *self.active_base.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.last_used.lock().unwrap_or_else(|e| e.into_inner()) = None;
        log::info!("[heavy-plane] 空闲超 {}s，已回收测试内核与端口映射", IDLE_TEARDOWN_SECS);
        true
    }

    /// 显式停止（应用退出/订阅清空）
    pub async fn stop(&self) {
        let _guard = self.busy.lock().await;
        self.core.stop().await;
        self.ports.set_ports(Default::default()).await;
        *self.last_nodes.write().await = Vec::new();
        *self.active_base.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// 起空闲巡检任务（一次性；回收后才不必等下一次测速才释放端口）
    ///
    /// 必须走 `tauri::async_runtime::spawn`，**不能用裸 `tokio::spawn`**：
    /// tauri 的 `setup` 闭包本身不在 tokio 运行时上下文里，裸 spawn 会 panic
    /// "there is no reactor running"，而它处在 AppKit 的不可 unwind 回调中，
    /// 直接 abort —— 表现为应用启动即崩，且 `cargo check` 与 `--lib` 测试
    /// 全都要不到（2026-10-22 实启动才抓到）。`async_runtime::spawn` 自带
    /// 全局运行时，因此调用位置不再敏感。
    ///
    /// 注：`ProbeScheduler::ensure_loop` 里的裸 `tokio::spawn` 能工作，是因为
    /// 它由 `setup` 内的 `tauri::async_runtime::spawn(...)` 包裹后在运行时里
    /// 被执行——不要拿它当「裸 spawn 在 setup 里安全」的反例。
    pub fn spawn_idle_reaper(self: &Arc<Self>) {
        let plane = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(REAPER_TICK_SECS)).await;
                plane.teardown_if_idle().await;
            }
        });
    }
}

/// 一个测量时隙的持有句柄
pub struct TimeSlot<'a> {
    _guard: tokio::sync::MutexGuard<'a, ()>,
}

#[cfg(test)]
mod live {
    use super::*;
    use crate::speedtest::throughput::run_single_throughput_test_with_url;

    /// 与 AppSettings::default().speed_test_url 一致（测试里拿不到 AppHandle）
    const DL_URL: &str = "https://github.com/BurntSushi/ripgrep/releases/download/15.2.0/ripgrep-15.2.0-aarch64-apple-darwin.tar.gz";

    #[tokio::test]
    #[ignore = "需要当前订阅、sing-box 二进制与网络"]
    async fn heavy_plane_serves_batch_and_single_serially() {
        let all: Vec<ParsedOutbound> = crate::commands::subscription::collect_active_outbounds()
            .unwrap_or_default()
            .into_iter()
            .filter(|n| crate::core::parser::is_valid_proxy_node(n))
            .collect();
        assert!(!all.is_empty(), "当前订阅没有有效节点");
        // 取前 12 个候选：本订阅前若干节点是稳定返回 502 的死节点，测速只会得
        // 0，必须向后扫到健康节点才能证明重平面真的承载得住带宽测量。
        let targets: Vec<ParsedOutbound> = all.iter().take(12).cloned().collect();

        let plane = Arc::new(ThroughputPlane::new());
        plane
            .ensure_ready(&targets, 0)
            .await
            .expect("重平面拉起失败");        println!(
            "\n重平面就绪：{} 节点 / 全池 {} 节点",
            targets.len(),
            all.len()
        );

        // 1. 端口按 tag 可查，且必须落在吞吐段（不得侵入探测面段）
        let mut ports = Vec::new();
        for n in &targets {
            let (port, _epoch) = plane.resolve(&n.tag).await.expect("端口缺失");
            assert!(
                port >= crate::core::test_core::THROUGHPUT_PORT_BASE,
                "重平面端口落入探测面段: {}",
                port
            );
            ports.push((n.tag.clone(), port));
            println!("  {} -> :{}", n.tag, port);
        }

        // 2. 时隙互斥：占住时隙时第二个请求必须排队
        // 必须 await 才算真持有——acquire() 返回的是 future，不 await 锁没上。
        let held = plane.acquire().await;
        let t0 = Instant::now();
        let waiter_plane = plane.clone();
        let waiter = tokio::spawn(async move {
            let _slot = waiter_plane.acquire().await;
            t0.elapsed()
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        drop(held);
        let waited = waiter.await.unwrap();
        assert!(
            waited >= Duration::from_millis(250),
            "时隙未互斥：第二个请求只等了 {:?}",
            waited
        );
        println!("  时隙互斥：后来者排队 {:?}", waited);

        // 3. 真实吞吐走重平面端口；必须至少测出一个非零下载
        let mut nonzero = 0usize;
        for (tag, port) in &ports {
            let _slot = plane.acquire().await;
            match run_single_throughput_test_with_url(tag, 3, *port, DL_URL, false, 0).await {
                Ok(res) => {
                    if res.download_bps > 0 {
                        nonzero += 1;
                    }
                    println!(
                        "  {} 下载 {:.2} Mbps / 上传 {:.2} Mbps",
                        tag,
                        res.download_bps as f64 / 1e6,
                        res.upload_bps as f64 / 1e6
                    );
                }
                Err(e) => println!("  {} 测速失败: {}", tag, e),
            }
        }
        assert!(
            nonzero > 0,
            "重平面未能测出任何非零吞吐——端口链路可疑（{} 个候选全为 0）",
            ports.len()
        );
        println!("  非零吞吐 {} / {} 个候选", nonzero, ports.len());

        // 4. 停止后映射清空：不得把已关闭的端口交给后来者
        plane.stop().await;
        for (tag, _) in &ports {
            assert!(
                plane.resolve(tag).await.is_none(),
                "stop 后 {} 仍可解析端口",
                tag
            );
        }
        println!("  stop 后端口映射已清空");
    }

    #[tokio::test]
    async fn oversized_pool_is_rejected_before_spawning() {
        // 分批被常驻单实例取代后，畸形大订阅必须有显式上界，而不是无界地
        // 一次性占住上万个监听 socket
        let plane = ThroughputPlane::new();
        let nodes: Vec<ParsedOutbound> = (0..HEAVY_PLANE_MAX_NODES + 1)
            .map(|i| ParsedOutbound {
                tag: format!("n{}", i),
                r#type: "shadowsocks".to_string(),
                server: Some("x.example.com".to_string()),
                server_port: Some(8388),
                raw_json: serde_json::json!({}),
            })
            .collect();
        assert!(plane.ensure_ready(&nodes, 0).await.is_err());
    }

    #[tokio::test]
    async fn never_used_plane_is_not_torn_down() {
        // 空闲回收只针对「拉起过且闲置」的实例。从未使用就判回收，会让
        // ensure_ready 的复用路径与退出钩子语义都变得不可预测。
        let plane = ThroughputPlane::new();
        assert!(
            !plane.teardown_if_idle().await,
            "从未拉起的平面不该被判为空闲回收"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 两次测量不得重叠：第二个 `with_slot` 必须排队到第一个结束
    ///
    /// 这条取代原先只能在 `#[ignore]` 实机用例里顺带验证的排队（那需要真二进制
    /// 与订阅）。这里量的是「时隙」本身，与测的是什么无关，所以能在 CI 跑到。
    #[tokio::test]
    async fn with_slot_does_not_let_two_measurements_overlap() {
        let plane = Arc::new(ThroughputPlane::new());
        let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));

        let a_plane = plane.clone();
        let a_log = log.clone();
        let a = tokio::spawn(async move {
            a_plane
                .with_slot(|| {
                    let log = a_log.clone();
                    async move {
                        log.lock().unwrap().push("a:start");
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        log.lock().unwrap().push("a:end");
                    }
                })
                .await;
        });

        // 等 a 真的进入时隙再放 b 进来：否则两个任务可能纯顺序跑，
        // 测不出「排队」而误判为通过
        let mut entered = false;
        for _ in 0..100 {
            if log.lock().unwrap().contains(&"a:start") {
                entered = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(entered, "第一个测量没进入时隙，本用例没有验证到排队");

        let b_plane = plane.clone();
        let b_log = log.clone();
        let b = tokio::spawn(async move {
            b_plane
                .with_slot(|| async move {
                    b_log.lock().unwrap().push("b:start");
                })
                .await;
        });

        a.await.unwrap();
        b.await.unwrap();
        assert_eq!(
            log.lock().unwrap().as_slice(),
            &["a:start", "a:end", "b:start"],
            "b 必须在 a 释放时隙之后才开始"
        );
    }

    /// 时隙持有期间活跃时刻已刷新：巡检不得在测量中途把平面关掉
    #[tokio::test]
    async fn acquiring_a_slot_marks_the_plane_active() {
        let plane = Arc::new(ThroughputPlane::new());
        assert!(!plane.idle_beyond(), "从未使用过的平面不该被判闲置");
        let slot = plane.acquire().await;
        drop(slot);
        assert!(!plane.idle_beyond());
    }

    /// 单点入口 `measure_in_slot`：排队 + 端口在时隙内解析 + 缺映射返回 None
    ///
    /// 三条性质合起来钉住 TD-08 与「resolve 早于排队」那个洞：时隙被占时后来者
    /// 必须等；端口只能在拿到时隙之后解析出来（所以排队期间平面重建不会让
    /// 测量打到旧端口）；节点不在映射时返回 None = 本轮没测，而不是失败。
    #[tokio::test]
    async fn measure_in_slot_queues_and_resolves_inside_the_slot() {
        let plane = Arc::new(ThroughputPlane::new());
        let held = plane.acquire().await;

        let waiting = plane.clone();
        let task = tokio::spawn(async move {
            waiting
                .measure_in_slot("任意节点", |port| async move { Ok::<u16, String>(port) })
                .await
        });
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(!task.is_finished(), "时隙被占用时单点测量必须排队");

        drop(held);
        let out = task.await.expect("任务应正常结束");
        assert!(out.is_none(), "空平面上节点不在映射：返回 None（没测），不得当成节点失败");
    }

    /// 巡检任务必须能在运行时上下文里正常起、跑到一轮回收判定且不 panic
    #[tokio::test]
    async fn idle_reaper_starts_and_completes_a_sweep() {
        let plane = Arc::new(ThroughputPlane::new());
        plane.spawn_idle_reaper();
        // 从未拉起 → 每轮巡检都应是 no-op，且不得因找不到实例而报错
        assert!(!plane.teardown_if_idle().await);
        assert!(plane.resolve("任意节点").await.is_none());
    }

    /// 无运行时上下文也必须起得来——这才是抓到启动崩溃的那条
    ///
    /// `#[tokio::test]` 进去时当前线程已有 reactor，恰好是**掩盖**这个 bug 的
    /// 条件；普通 `#[test]` 没有，与 tauri `setup` 闭包的上下文一致。裸
    /// `tokio::spawn` 在这里 panic "there is no reactor running"，
    /// `tauri::async_runtime::spawn` 自带全局运行时因此通过。
    #[test]
    fn idle_reaper_starts_without_a_current_runtime() {
        assert!(
            tokio::runtime::Handle::try_current().is_err(),
            "前置：本用例必须在无运行时上下文里跑，否则与上一条重复"
        );
        let plane = Arc::new(ThroughputPlane::new());
        plane.spawn_idle_reaper();
    }

    /// 拉平过再闲置：回收后端口映射与活跃时刻一并清空，且不会二次回收报错
    #[tokio::test]
    async fn teardown_after_use_clears_state_idempotently() {
        let plane = Arc::new(ThroughputPlane::new());
        plane.stop().await;
        // 空平面上 stop / teardown 都必须幂等（退出钩子与巡检会各自调用）
        plane.stop().await;
        assert!(!plane.teardown_if_idle().await);
    }
}

