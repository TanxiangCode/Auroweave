# Auroweave 架构总览

> 作者: TanXiang | 最后更新: 2026-07-04

---

## 目录

- [整体架构](#整体架构)
- [前端架构](#前端架构)
- [后端架构](#后端架构)
- [通信机制](#通信机制)
- [数据流图](#数据流图)
- [关键设计决策](#关键设计决策)

---

## 整体架构

```
┌─────────────────────────────────────────────────────────┐
│                   Vue 3 + TS 前端界面                     │
│  Dashboard │ Proxies │ Routing │ Audit │ Settings        │
│  ┌─────────────────────────────────────────────────────┐│
│  │  Pinia Stores  │  Vue Router  │  Composables        ││
│  └────────────────────┬────────────────────────────────┘│
└───────────────────────┼─────────────────────────────────┘
                        │
         ┌──────────────┴──────────────┐
         │  控制轨（低频安全操作）        │  数据轨（高频实时流）
         │  Tauri IPC Commands          │  本地 WebSocket
         │  invoke("xxx", args)         │  ws://127.0.0.1:9090
         └──────────────┬──────────────┘
                        │
┌───────────────────────┴─────────────────────────────────┐
│              Tauri 2.0 后台 (Rust)                       │
│  commands/  │  core/  │  speedtest/  │  network/        │
│  - 参数校验与调用编排                                      │
│  - 系统提权与 TUN 网络接管                                 │
│  - 进程名/应用路径审计（sysinfo）                          │
│  - 节点测速调度（串行）                                    │
│  - 连接计数统计                                           │
└──────────────────────────────────────────────────────────┘
                        │
                        │  子进程管理（sidecar）
                        ▼
┌──────────────────────────────────────────────────────────┐
│              Sing-box 核心进程 (Go, 随包 1.14.2)         │
│  - 流量转发与 L7 嗅探                                     │
│  - 二进制规则匹配 (.srs)                                  │
│  - 内置独立 DNS 路由引擎                                  │
│  - ClashAPI 兼容 HTTP/WebSocket 接口（端口 9090）         │
└──────────────────────────────────────────────────────────┘
```

---

## 前端架构

### 目录职责

```
src/
├── api/                  # 外部通信层（组件绝对不直接穿透此层）
│   ├── ipc/              # Tauri invoke() 封装，按领域拆分
│   └── clash-ws.ts       # WebSocket 订阅封装（流量/连接/日志三路）
├── composables/          # 纯逻辑复用（无 UI 依赖）
│   ├── useReducedMotion  # 动效降级统一判断
│   ├── useFluidWave      # 能量核流体动画驱动
│   ├── useHotkey         # 全局热键绑定
│   └── useMorphTransition # 设置面板变形转场
├── components/           # 可复用 UI 组件
│   ├── chrome/           # 无边框窗口控制层
│   ├── command-palette/  # Spotlight 命令框
│   ├── proxy/            # 节点卡片、测速按钮
│   ├── routing/          # AppMatrixList / TopologyCanvas
│   ├── audit/            # 语义化规则卡片 / 原始日志流
│   └── charts/           # 网速曲线图表
├── stores/               # Pinia 领域状态（与 UI 解耦）
├── views/                # 五个页面级视图（仅负责组合组件）
├── styles/
│   └── tokens.css        # Design Tokens（全局唯一颜色/圆角/动效来源）
├── types/                # 全局 TS 类型（数据契约）
├── constants.ts          # 应用级常量（禁止魔法值散落）
└── router/               # 路由配置
```

### 状态管理原则

| 状态类型 | 存放位置 |
|---|---|
| 跨组件共享的数据 | Pinia Store |
| 单组件内部 UI 状态 | `ref` / `reactive` |
| 从父到子的配置 | `props` |
| 跨层级的事件 | Pinia Action 或 `provide/inject` |

### 组件通信规范

```
组件 → Store Action → IPC 封装层 → Tauri invoke() → Rust
                    ↑
              禁止跨越此边界直接调用
```

---

## 后端架构

### 模块职责

以下与 `src-tauri/src/` 实际目录一一对应（2026-10-21 校对；此前曾列出
`speedtest/latency.rs`、`core/connection_counter.rs`、`network/`、`automation/`、
`update/` 等 8 个不存在的路径，且完全未提 `probe/` 子系统）。

```
src-tauri/src/
├── lib.rs                    # Tauri Builder 入口：manage 状态、注册命令/插件、setup 与 Exit 清理
├── main.rs                   # Binary 入口
├── core_paths.rs             # 统一数据根目录解析（禁用 bundle id 推导，见约定）
├── error.rs                  # 统一 AppError + ApiResponse<T>
├── fs_utils.rs               # 原子写（配置/缓存落盘唯一入口）
│
├── commands/                 # IPC 入口层（参数校验 + 编排，不写业务逻辑）
│   ├── proxy.rs              # 代理节点与分组操作（选节点 → 回写手选 pin）
│   ├── subscription.rs       # 订阅导入/刷新/删除、聚合、地区分组
│   ├── settings.rs           # AppSettings 读写 + 一次性迁移（apply_settings_migrations）
│   ├── speedtest.rs          # 延迟批量/吞吐单点/吞吐批量 + 取消 + 进度事件
│   ├── unlock_check.rs       # AI 服务解锁检测（批量 + 单点）
│   ├── routing.rs            # 规则路由与 App-Matrix、拓扑数据
│   ├── stats.rs              # Audit 页流量/应用统计查询与清理
│   ├── config_editor.rs      # 高级：config.json 直读直写（多级校验 + 备份）
│   ├── logging.rs            # 日志面板与清空
│   └── singbox_update.rs     # 内核版本检查与更新进度
│
├── core/                     # 核心业务逻辑（不依赖 tauri::State）
│   ├── sidecar.rs            # 主内核（sing-box 数据面）生命周期：拉起/重启/游离回收
│   ├── test_core.rs          # 测试内核（控制面）：N 入站/N 出站钉死配置生成、
│   │                         #   PlanePorts 端口映射与世代、段漂移与预检、存活 pid 登记
│   ├── config_builder.rs     # config.json 生成与规则合并（含 DNS 解析链，与 test-core 同链）
│   ├── clash_api.rs          # Sing-box ClashAPI 客户端（/proxies /delay /connections）
│   ├── parser/               # 订阅解析：clash / singbox / v2ray → 统一 ParsedOutbound
│   ├── stats_db.rs           # 本地 SQLite：流量历史、应用追踪、测速/解锁/探测状态
│   ├── traffic_monitor.rs    # 流量与应用级采集循环
│   ├── unlock_check.rs       # 解锁检测引擎（按出口判定 Gemini/Claude/ChatGPT + ip-api）
│   ├── egress_rotation.rs    # 主实例出口轮换互斥（吞吐降级与解锁降级共用一个许可）
│   └── ipc_client.rs         # Windows 系统服务具名管道客户端
│
├── probe/                    # 轻平面：延迟唯一真相源 + 优选 + 故障转移
│   ├── mod.rs                # ensure_pipeline（启动/订阅刷新/设置保存幂等补建管线）
│   ├── scheduler.rs          # ProbePlane（端口映射 + in-flight 合流 + 并发预算）+
│   │                         #   分层/抖动/退避调度循环、measure_latency 统一测量口径
│   ├── table.rs              # ProbeTable：Active/Standby/Cooling 三层、FailureClass 退避、
│   │                         #   32 样本经验 p95 超时与最近 5 样本中位数稳定延迟（选点输入）+ 吞吐测速加权评分
│   ├── selector.rs           # AutoSelector：按表动态跟随托管优选组（auto / *-auto / urltest 型自定义组）、
│   │                         #   驻留窗口、用户手选 pin、紧急回退、挂起标志
│   ├── guard.rs              # ActiveHealthGuard：测**用户真实生效出口**（主实例），
│   │                         #   连续失败 + 窗口失败率双判据，路径感知故障转移
│   └── load_balance.rs       # balance 组应用侧出口轮换
│
├── speedtest/                # 重平面：吞吐测量
│   ├── plane.rs              # ThroughputPlane：常驻（空闲回收）吞吐专属内核 + 时隙串行
│   ├── scheduler.rs          # 串行批量测速调度 + selector 轮换降级
│   └── throughput.rs         # 单节点吞吐测量引擎（HTTP/HTTPS 流式，含上传换源容错）
│
└── system/                   # 平台原生 API 封装
    ├── sysproxy.rs           # 系统代理设置/备份/还原（macOS 批量脚本 + shell 转义）
    ├── tray.rs               # 菜单栏（macOS）/ 托盘（Windows）
    ├── autostart.rs          # 开机自启注册状态同步
    ├── startup.rs            # 启动序列（内核模式 → 系统代理 → 管线）
    ├── service_control.rs    # Windows 服务安装/启停
    ├── job.rs                # Windows Job Object（父死子随）
    ├── process.rs            # 进程审计与 App-Matrix 识别
    ├── proxy_guard.rs        # 代理残留检测与恢复
    └── subscription_alert.rs # 订阅到期/流量告警
```

### 测量双平面（轻平面 / 重平面）

所有「对一个节点做一次测量」的能力分布在两个物理隔离的 sing-box 实例上，
各自独立端口段、独立配置文件（`config_test_{base}.json`）：

| | 轻平面 `probe::ProbePlane` | 重平面 `speedtest::ThroughputPlane` |
|---|---|---|
| 端口段 | 40040 起，封顶 41040 | 41040 起 |
| 生命周期 | 应用启动即常驻，订阅变更才重建 | 首次使用时拉起，空闲 300s 自动回收 |
| 承载 | 后台分层探测、手动延迟批量/单点、解锁检测（批量/单点） | 吞吐测速（批量 + 单点） |
| 并发 | 信号量 64，**后台与手动批共用同一预算** | 严格串行，按并发块获取/释放时隙 |
| 为什么 | 连接密集的 HTTP 测量：复用同一套钉死端口即可，无需自己的内核 | 吞吐会打满上下行，同进程内任何其他测量都会失真 |

**为什么必须分进程**：探测面的延迟样本是 `AutoSelector::best_of` 的唯一输入，
而它决定把用户的真实出口切到哪个节点。若吞吐与探测同进程，一次批量测速就会
污染选点依据——这不是「测速数字不准」而是「用户被切到不该切的节点」。

**为什么必须串行**：并发吞吐互相抢带宽，数值失真（默认并发 1 是物理约束不是保守
配置）。但互斥粒度是「一个并发块」而非「整批」——旧实现整批持有
`TEST_CORE_GLOBAL_LOCK` 20-40 分钟，把后来的解锁批与单点测速全部挡住。

**跨段安全**（原全局锁删除后的替代约束）：① `segment_ceiling()` 使漂移不越段；
② 每段仅一个管理器实例，`spawn`/`stop` 由其 `lifecycle_lock` 串行；
③ pid 在就绪等待**之前**登记，使另一段的游离回收不误杀启动窗口内的实例；
④ 端口预检 bind→drop 与 sing-box 实际 bind 之间的 TOCTOU 窗口只在同段内有害，
而②已覆盖。

### 错误处理规范

```rust
// ✅ 正确
pub async fn fetch_data() -> Result<Data, AppError> {
    let data = some_io().await.map_err(AppError::from)?;
    Ok(data)
}

// ❌ 禁止
pub async fn fetch_data() -> Data {
    some_io().await.unwrap()  // 生产代码中禁止
}
```

---

## 通信机制

### 双轨分离

| 轨道 | 协议 | 用途 | 特点 |
|---|---|---|---|
| **控制轨** | Tauri IPC (`invoke`) | 切换节点、导入订阅、修改设置 | 低频、有返回值、有错误处理 |
| **数据轨** | WebSocket（直连 sing-box） | 实时流量、连接列表、日志 | 高频、单向推送、需断线重连 |

### WebSocket 数据流

```
sing-box ClashAPI
  ├── ws://127.0.0.1:9090/traffic     → TrafficSnapshot（每秒推送）
  ├── ws://127.0.0.1:9090/connections → Connection[]（变化时推送）
  └── ws://127.0.0.1:9090/logs        → 原始日志行（实时流）
```

### IPC 命令命名规范

```
格式：模块_动作（snake_case，全英文）

示例：
  proxy_get_groups        代理分组列表查询
  proxy_select_node       切换节点
  speedtest_run_single    单节点测速
  subscription_import     导入订阅
  settings_save           保存设置
```

---

## 数据流图

### 订阅导入流程

```
用户输入 URL
    ↓
Vue 组件 → subscriptionStore.importSub()
    ↓
src/api/ipc/subscription.ts → importSubscription()
    ↓
Tauri invoke("subscription_import")
    ↓
Rust commands/subscription.rs → subscription_import()
    ↓
HTTP 拉取订阅内容（reqwest，30s 超时）
    ↓
本地解析节点（Clash/V2ray/Sing-box/Mihomo 格式）
    ↓
core/config_builder.rs → 生成 config.json（本地，无上传）
    ↓
core/sidecar.rs → 热重载 sing-box
    ↓
ApiResponse<Subscription> 返回前端
    ↓
subscriptionStore 更新本地状态
```

### 实时流量渲染流程

```
sing-box WebSocket /traffic
    ↓ 推送 TrafficSnapshot
clash-ws.ts subscribeTraffic()
    ↓ EMA 平滑
connection.store.ts → smoothDownloadSpeed
    ↓ 响应式绑定
useFluidWave.ts → rotationDeg（rAF 驱动）
    ↓
DashboardView 能量核 CSS 动画
```

---

## 关键设计决策

### 1. 双主题 Token 独立设计

浅色主题不是深色主题的简单「减淡」，而是单独设计的完整 Token 集合。磨砂玻璃效果在浅色背景下视觉上有独立考量（减少模糊强度、调整边框对比度）。

### 2. 性能模式双入口

装饰性动效降级同时响应两个信号：
- 系统级 `prefers-reduced-motion`（无障碍）
- 软件内「性能模式」开关（低配设备主动选择）

两者通过 `useReducedMotion()` Composable 统一判断，任一为真即降级。

### 3. sing-box 内核版本：随包固定、运行时取最新

随包内核是 **1.14.2**，唯一声明处为 `scripts/download-singbox.ts` 的 `VERSION` 常量（构建脚本下载并放入 `sidecar-bin/<platform>/`）。

运行时**不做精确版本匹配**：`core_paths::resolve_core_binary` 在候选目录里收集所有 `sing-box*` 本体，按修改时间取最新。原因是应用内有内核在线升级与热替换（`commands/singbox_update.rs`），升级后的二进制落在数据目录 `bin/`，必须能覆盖随包版本；同时历史遗留命名（`sing-box`、`sing-box-1.13.x`）也要继续可用。

真正的约束在**配置生成侧**：`config_builder.rs` 按 1.14 的 schema 生成 config（`route.default_domain_resolver` 缺失即拒载、`download_detour` 已弃用等），内核升级到更高大版本时新的弃用警告会实际影响启动，需实测而非假设版本锁定来兜底。

### 4. macOS 签名降级策略

v1.0 暂无 Apple Developer 证书，采用 adhoc 自签 + 用户引导（`xattr -cr`）方案。证书申请后通过 CI notarization 步骤升级，不影响功能开发进度。

### 5. UI 与逻辑分离（移动端预留）

所有核心 Composable 和 Rust IPC 命令层不依赖桌面端特有 API（无边框窗口、系统托盘等均封装在独立模块），为未来移动端（Tauri Mobile）接入预留接口。

### 6. 连接统计真实性保障

Audit 页的统计数字来自 Rust 端真实采集：`core/traffic_monitor.rs` 周期抓取 →
`core/stats_db.rs` 落 SQLite → `commands/stats.rs` 出图（实时连接数走
`core/clash_api.rs` 的 `/connections`）。**绝不使用前端摆设的假数字**——
「绝对透明」是 Auroweave 的核心卖点之一，假数据会严重损害产品可信度。

> 计划书与旧版本文档里的 `core/connection_counter.rs` 是设想阶段命名，
> **该文件从未存在**，口径已落到上述三个模块。

### 7. 测量口径唯一化

「测一个节点的延迟」在系统里有两类调用者（后台分层探测、用户手动批）。**它们必须是
同一个函数、同一套参数**，否则产生两个不可比的数字：

- in-flight 合流失效——方法不同即不同测量，两个并发请求合不到一起；
- `ProbeTable` 混入两种口径的样本，而 `best_of` 直接比裸 RTT，于是 UI 显示的
  延迟排名与选点器实际使用的排名永久分裂。

因此 URL / 超时 / 并发 / 是否复用预热连接全部是**平面级参数**（`ProbeConfig`），
调用方不得自带；用户侧只保留「第二次 RTT 是否复用预热连接」一个开关。
超时 8000ms 与并发 64 是按实测调优的固定值（120 节点抽样 p50=1201ms、
p90=3461ms、max=6749ms），不提供把节点测死的入口。

### 8. 状态码判据：只把 5xx 当失败

探测 URL 返回什么状态码不决定节点是否可用——3xx 说明这一跳通了，4xx 说明请求
确实送到了源站；一律判 `is_success()` 会把可用节点误判为失败。但**不能一概不判**：
502 是 sing-box mixed 入站建不起出站会话的应答，属节点级硬失败。
判据收敛为 `classify_status`：仅 5xx 记 `FailureClass::Unreachable`。
详见 docs/rootcause-probe-502-counted-healthy-2026-10-21.md。
