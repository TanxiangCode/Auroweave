//! 双平面验收：吞吐测量期间，延迟与解锁不得排队
//! 作者: TanXiang
//!
//! 这是 plans/plan-R2-dual-plane-test-architecture.md 的**最终验收**——它要证明的
//! 不是某个函数正确，而是整个重构的目的达成：
//!
//! 旧架构里吞吐批量测速整批持有 `TEST_CORE_GLOBAL_LOCK` 20-40 分钟，期间的
//! 解锁批与延迟批只能干等。重构后吞吐独占重平面（41040 段，串行），延迟与解锁
//! 走常驻轻平面（40040 段），二者**物理上分处两个进程**，不再有互斥可言。
//!
//! 本用例因此同时钉三件事：
//!
//! 1. 两个平面的端口段不重叠（段边界没被漂移破坏）
//! 2. 重平面时隙被占用期间，轻平面的延迟测量与解锁检测照常完成（排队消失）
//! 3. 吞吐任务持有重平面时隙期间正常跑完并释放，轻平面不受其生命周期牵连
//!
//! 运行（**须先退出 Auroweave 应用**：`TestCoreManager::spawn` 内部会按
//! `config_test_` 前缀回收游离内核，登记表是进程内静态的，测试进程看不到
//! 应用已实例的 pid，会把应用的内核实为孤儿杀掉）：
//!
//! ```text
//! cargo test --manifest-path src-tauri/Cargo.toml --test dual_plane_acceptance \
//!   -- --ignored --nocapture
//! ```
use std::time::{Duration, Instant};

use auroweave_lib::core::parser::ParsedOutbound;
use auroweave_lib::core::test_core::{PROBE_PLANE_PORT_BASE, THROUGHPUT_PORT_BASE};
use auroweave_lib::core::unlock_check::{check_current_exit, UnlockCheckParams, UnlockService};
use auroweave_lib::probe::scheduler::{ProbeConfig, ProbeOutcome, ProbeScheduler};
use auroweave_lib::speedtest::plane::ThroughputPlane;
use std::sync::Arc;

fn load_nodes(n: usize) -> Vec<ParsedOutbound> {
    auroweave_lib::commands::subscription::collect_active_outbounds()
        .unwrap_or_default()
        .into_iter()
        .filter(|node| auroweave_lib::core::parser::is_valid_proxy_node(node))
        .take(n)
        .collect()
}

#[tokio::test]
#[ignore = "需要真实 sing-box 二进制、已导入订阅，且应用未运行"]
async fn throughput_slot_does_not_block_latency_or_unlock() {
    let candidates = load_nodes(40);
    if candidates.is_empty() {
        eprintln!("跳过：订阅无有效节点");
        return;
    }
    let url = "http://www.gstatic.com/generate_204".to_string();

    // ---- 轻平面：探测面常驻 ----
    let light = Arc::new(ProbeScheduler::new(ProbeConfig {
        url: url.clone(),
        timeout_ms: 6_000,
        ..ProbeConfig::default()
    }));
    light.refresh(candidates.clone(), false).await.expect("轻平面拉起失败");
    let plane = light.plane();

    // 先筛出可达节点再用。本订阅前若干个节点稳定返回 502（见
    // docs/rootcause-probe-502-counted-healthy-2026-10-21.md），拿死节点做
    // 并发验收只会得到「全是 0/失败」，证明不了任何结论。
    let mut nodes: Vec<ParsedOutbound> = Vec::new();
    for node in &candidates {
        if nodes.len() >= 2 {
            break;
        }
        if let Some(ProbeOutcome::Success(rtt)) = plane
            .measure_node(&node.tag, &url, Duration::from_millis(6_000), true)
            .await
        {
            eprintln!("筛得可达节点 {}（{}ms）", node.tag, rtt);
            nodes.push(node.clone());
        }
    }
    if nodes.is_empty() {
        eprintln!("跳过：{} 个候选节点无一可达", candidates.len());
        light.shutdown().await;
        return;
    }

    // ---- 重平面：吞吐专属 ----
    let heavy = Arc::new(ThroughputPlane::new());
    heavy.ensure_ready(&nodes, 0).await.expect("重平面拉起失败");

    // 1. 端口段必须不重叠：这是删掉全局锁后唯一的跨段安全依据
    let mut light_ports = Vec::new();
    let mut heavy_ports = Vec::new();
    for node in &nodes {
        light_ports.push(plane.resolve_port(&node.tag).await.expect("轻平面端口缺失").0);
        heavy_ports.push(heavy.resolve(&node.tag).await.expect("重平面端口缺失").0);
    }
    assert!(
        light_ports.iter().all(|p| *p >= PROBE_PLANE_PORT_BASE && *p < THROUGHPUT_PORT_BASE),
        "轻平面端口越出探测面段: {:?}",
        light_ports
    );
    assert!(
        heavy_ports.iter().all(|p| *p >= THROUGHPUT_PORT_BASE),
        "重平面端口侵入探测面段: {:?}",
        heavy_ports
    );
    let overlap: Vec<u16> = light_ports
        .iter()
        .filter(|p| heavy_ports.contains(p))
        .copied()
        .collect();
    assert!(overlap.is_empty(), "两平面端口重叠: {:?}", overlap);
    eprintln!(
        "端口段隔离确认：轻 {}..{} / 重 {}..{}",
        light_ports[0],
        light_ports[light_ports.len() - 1],
        heavy_ports[0],
        heavy_ports[heavy_ports.len() - 1]
    );

    let target = nodes[0].tag.clone();
    let target_port = light_ports[0];
    // 3. 占满重平面时隙（一次真实吞吐测量），期间并发跑轻平面的延迟与解锁
    let heavy_for_task = heavy.clone();
    let dl_port = heavy_ports[0];
    let throughput = tokio::spawn(async move {
        let _slot = heavy_for_task.acquire().await;
        auroweave_lib::speedtest::throughput::run_single_throughput_test_with_url(
            "throughput-holder",
            5, // 5 秒：给轻平面测量留出明确的并发窗口
            dl_port,
            "https://github.com/BurntSushi/ripgrep/releases/download/15.2.0/ripgrep-15.2.0-aarch64-apple-darwin.tar.gz",
            false,
            0,
        )
        .await
    });

    // 等时隙真的被占住（否则并发窗口不成立）
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!throughput.is_finished(), "吞吐测量提前结束，并发窗口不成立");

    let t0 = Instant::now();
    let latency = {
        let plane2 = plane.clone();
        let tag = target.clone();
        let url2 = url.clone();
        tokio::spawn(async move {
            plane2.measure_node(&tag, &url2, Duration::from_millis(6_000), true)
                .await
        })
    };
    let unlock = {
        tokio::spawn(async move {
            check_current_exit(
                target_port,
                &[UnlockService::Chatgpt],
                true,
                &UnlockCheckParams::default(),
            )
            .await
        })
    };

    let latency_outcome = latency.await.unwrap();
    let unlock_outcome = unlock.await.unwrap();
    let concurrent_elapsed = t0.elapsed();

    assert!(
        matches!(latency_outcome, Some(ProbeOutcome::Success(_))),
        "吞吐时隙被占用期间，延迟测量应照常完成，实际: {:?}",
        latency_outcome
    );
    assert!(
        unlock_outcome.is_ok(),
        "吞吐时隙被占用期间，解锁检测应照常完成，实际: {:?}",
        unlock_outcome.err()
    );
    // **无阈值判据**：光看耗时会被解锁检测本身的花费干扰（一次 ChatGPT
    // 服务页 + ip-api 就要几秒），4s/5s 这类线都是拍出来的。真正的证据是
    // 「两个结果到手时吞吐任务还在跑」——若轻平面被重平面时隙挡住，此刻
    // 吞吐必然已结束（它会先释放时隙）。
    assert!(
        !throughput.is_finished(),
        "吞吐任务已结束，无法证明并发：轻平面测量疑似排在重平面时隙之后"
    );
    eprintln!(
        "并发确认：延迟 {:?}、解锁 ok，此时吞吐任务仍在运行（轻平面耗时 {:?}）",
        latency_outcome, concurrent_elapsed
    );

    // 4. 吞吐任务必须在释放时隙后正常结束（不 panic、不挂死）。
    //    数值只打印不断言：非零吞吐已由 plane.rs 的
    //    heavy_plane_serves_batch_and_single_serially 覆盖，而本节点能否从
    //    测速 URL 下载到东西是机房 IP 风控一类的**环境属性**，不该让架构
    //    验收测试对它敏感（实测 hy2-003 延迟 217ms 可达、下载却为 0）。
    let res = throughput
        .await
        .expect("吞吐任务 panic")
        .expect("吞吐测量报错——时隙释放后任务必须正常收尾");
    eprintln!(
        "吞吐结束（与轻平面测量并发进行）：下载 {:.2} Mbps / 上传 {:.2} Mbps",
        res.download_bps as f64 / 1e6,
        res.upload_bps as f64 / 1e6
    );

    light.shutdown().await;
    heavy.stop().await;
}

