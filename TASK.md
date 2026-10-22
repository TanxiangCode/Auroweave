# TASK.md — Auroweave 主任务追踪

> 最后更新：2026-09-05
> 各模块详细计划见 [`plans/`](plans/) 目录

---

## 当前状态总览

| 模块 | 名称 | 状态 | 里程碑 | 详细计划 |
|---|---|---|---|---|
| A | 技术预研 | 🔄 进行中 | M0 | [plan-A-research.md](plans/plan-A-research.md) |
| B | 基础骨架与代理闭环 | ✅ 已完成 | M1 | [plan-B-core-proxy.md](plans/plan-B-core-proxy.md) |
| C | 实时状态与快捷交互 | ✅ 已完成 | M2 | [plan-C-realtime.md](plans/plan-C-realtime.md) |
| D | 规则合并与内核管理 | ✅ 已完成 | M2 | [plan-D-rules.md](plans/plan-D-rules.md) |
| E | 智能测速与负载均衡 | ✅ 已完成 | M3 | [plan-E-speedtest.md](plans/plan-E-speedtest.md) |
| F | Routing · App-Matrix | ✅ 已完成 | M4 | [plan-F-routing.md](plans/plan-F-routing.md) |
| G | Audit 语义化看板 | ✅ 已完成 | M4 | [plan-G-audit.md](plans/plan-G-audit.md) |
| H | 设置页面九大面板 | ✅ 已完成 | M5 | [plan-H-settings.md](plans/plan-H-settings.md) |
| I | 联调、测试与打包 | ✅ 已完成 | M5 | [plan-I-release.md](plans/plan-I-release.md) |
| J | Routing · 拓扑画布 | 🔵 低优先级 | M7 | [plan-J-topology.md](plans/plan-J-topology.md) |
| K | 视觉设计系统 | ✅ 已完成 | M2 | [plan-K-visual.md](plans/plan-K-visual.md) |
| L | 数据与安全架构升级 | ✅ 已完成 | M6 | 流量持久化与 IPC Token 加密 |
| M | 迭代路线图（打磨与深化） | ⏳ 待开始 | M8+ | [plan-M-iteration-roadmap.md](plans/plan-M-iteration-roadmap.md) |

**图例**：✅ 已完成 / 🔄 进行中 / ⏳ 待开始 / 🔵 低优先级（可选）/ ❌ 阻塞

---

## 里程碑进度

### ✅ M0 — 骨架（已完成 2026-07-04）
- Git 提交：`2368e3c` — `chore: init project scaffold`
- 交付物：工程骨架、Design Tokens、类型系统、Store、路由、Rust 命令骨架

### ✅ M1 — 代理闭环（已完成 2026-07-04）
- **目标**：导入真实机场订阅 → 成功翻墙
- **交付物**：sidecar 生命周期管理、Clash/V2ray/Singbox 订阅多格式解析器、ConfigBuilder 动态配置生成器、ClashAPI HTTP 客户端、订阅与代理节点前端交互界面、**全局控制胶囊 (ControlCapsule) 与无边框窗口控制基础层 (K-2/K-3 提前交付)**

### ✅ M2 — 基础体验完整（已完成 2026-07-04）
- **目标**：命令框、实时网速、配置备份回滚、完整视觉系统与面板转场
- **交付物**：Spotlight 命令框 (`CommandPalette.vue` / `Ctrl+Space` 呼出)、WebSocket 实时网速推送 (`clash-ws.ts`)、SpeedChart Canvas 流量趋势图 (`SpeedChart.vue`)、全局 Toast 提示 (`Toast.vue`)、FluidWave 能量核旋转波纹绑定 (`FluidWave.vue`)、`config.backup.json` 自动备份与侧载拉起失败自动回滚。

### ✅ M3 — 智能测速与负载均衡（已完成 2026-07-04）
- **目标**：多档测速引擎、串行批量调度、测速大厅与节点卡片交互
- **交付物**：Rust 流式 HTTP 吞吐量测速引擎 (`throughput.rs`)、串行批量调度器 (`scheduler.rs` / `speedtest-progress` 事件)、Pinia 测速 Store (`speedtest.store.ts`)、`NodeCard.vue` 独立延迟与速度响应按钮、`SpeedtestView.vue` 测速大厅与流量预估确认 Modal。

### ✅ M4 — 分流矩阵与语义化审计看板（已完成 2026-07-04）
- **目标**：进程级分流矩阵 (App-Matrix) 与 语义化 Audit 安全审计看板
- **交付物**：Rust 系统进程枚举 (`process.rs`)、`routing.rs` 进程规则持久化、`OutboundSelector.vue` 出站选择菜单、`AppMatrixList.vue` 进程路由矩阵、`semantic-translator.ts` 规则归一翻译器、`SemanticRuleCard.vue` 规则卡片、`RawLogStream.vue` 极客内核日志流、`AuditView.vue` 统计与动态时间流。

### ✅ M5 — 设置页面九大面板与发布打包（已完成 2026-07-04）
- **目标**：完成九大分类设置面板、性能模式全局动效降级、反向精准锚定与全量打包发布
- **交付物**：九大分类设置面板 (`General`, `Subscription`, `RouteMode`, `Dns`, `Tun`, `Automation`, `Hotkey`, `Privacy`, `Advanced`)、`data-perf-mode="reduced"` 性能模式总开关、`vitest` 单元测试用例集、`v0.1.0` 生产环境全量编译。

### ✅ M6 — 数据与安全架构升级（已完成 2026-07-16）
- **目标**：实现核心流量追踪的持久化，应用程序流量耗费统计，以及跨端通信的安全加固。
- **交付物**：基于 `rusqlite` 的 SQLite 本地数据库持久化引擎（`traffic_hourly`与应用表）、`traffic_monitor.rs` 独立循环采集进程、AES-GCM 加密的守护进程令牌（`ipc_token.bin`），以及真实流量驱动的 `StatsView` 动态柱状图和排行榜。

### 🔄 M7 — sing-box 1.14.0 升级与专项审查（2026-09-03 ~ 09-05 已交付，收尾中）
- **目标**：升级 sing-box 至 1.14.0 正式版并消化其新能力；专项审查 UI 一致性与全链路性能。
- **交付物**：协议面补齐（TUIC/Snell/hysteria/multiplex/端口跳跃）、DNS/TUN 1.14 能力落地
  （optimistic/timeout/neighbor_domain/dns_mode）、P0 缺口清偿（多订阅聚合/到期通知/自启/全局热键/
  mDNS/规则集强更/测速历史/日志落盘/置顶收藏/代理守护/连通检测）、模式审计修复（DNS 模式门控/
  PATCH 假成功防护）、性能优化（内核拉起 1.5s→230ms 实测）、UI bug 修复（InspectModal 裸奔/
  拓扑 now 字段）与三线视觉统一（卡片/开关/Tab）。
- **审查背书**：UI 一致性 18 项发现、性能 12 项发现、1.14 能力分级清单、16 项性能健康确认。

### ⏳ M8 — 打磨冲刺（M1 一致性长尾清偿，见 plan-M-iteration-roadmap.md）
- **目标**：UI 一致性审查剩余机械项清偿（强调色 token 化 79 处/页面头部统一/空态组件抽取）。
- **验收**：grep 硬编码色归零、双主题目检通过、formatBytes 单源化。

### ⏳ M9 — 性能深水区（M2 虚拟滚动/转换缓存/客户端单例/测速细节，见 plan-M-iteration-roadmap.md）
- **目标**：大列表虚拟化、语义转换缓存、ClashAPI 快照合并、测速链路微优化。

### 🔵 M10+ — 深水区能力（M3 各项独立立项，见 plan-M-iteration-roadmap.md）
- 规则集远程订阅化 / DNS evaluate 体系 / 配置编辑器（JSON Schema）/ 订阅面板收敛 / i18n（决策点）

### 🔵 M11+ — 测试内核实例模式（解锁检测零打扰改造，见 plan-N-test-core.md）
- 目标：批量解锁检测从 selector 轮换升级为独立 test-core 实例（N 入站/N 出站/inbound 路由钉死），用户流量零打扰；selector 路径降级为 fallback。
- **✅ 已完成（2026-09-07）**：N-1~N-5 全交付，含吞吐测速迁移；实测 dns.servers FATAL 修正；全局互斥 + 单节点端口避让。

### 🔵 M12 — 优化专项（plan-N 后沉淀期，见 plan-O-optimization.md）
- 目标：三服务并行探测腰斩单节点耗时；ip 429 容错；历史数据 90 天保留期 + 订阅删除联动；判据设置 UI；i18n 决策清偿；大节点量虚拟化实测决策。
- 定位：优化为主、必要新增为辅；无架构改动，每项独立可验收。
- **✅ 已完成（2026-09-07）**：O-1~O-8 全部交付；M2-1/M2-4/M3-5 三个悬置尾巴以数据关闭。

### 🔵 M13 — 智能分流 v2（DNS evaluate/respond 响应级分流，见 plan-P-smart-routing-v2.md）
- 目标：分流判定从 geosite 域名名单制升级为解析结果归属制（evaluate 本地 DNS → 答案命中 geoip-cn 则 respond 采纳）；UI 仅暴露预设开关。
- 实测预验证：规则链三形态过 1.14.0 check（含 rule_set 复用项目 geoip-cn.srs）；rule_set 引用合法使 CN 判定零新增数据依赖。

### 🔵 M14 — 配置编辑器（JSON Schema 校验 + 安全写回，见 plan-Q-config-editor.md）
- 目标：高级用户手改 config.json 的安全网——Q1 schema 导出 + $schema 注入（半天）；Q2 内置编辑器 + check 拦截 + 备份写回（2~3 天，分期交付）。
- 关键决策：内置校验只走 JSON 语法 + sing-box check 双层（砍 jsonschema crate）；check 不过绝不写回。

---

## 模块执行批次（依赖关系纠正）

> ⚠️ **批次依赖修正规则**：无边框窗口设置（`decorations: false`）与窗口控制胶囊（`ControlCapsule`）属于硬绑定关系，不得后置于视觉装饰模块，已在 M1 阶段作为基础 Chrome 交付。

```
批次 1（基础设施与核心闭环）
  ├── 模块 A：技术预研
  ├── 模块 K（子任务 K-1 K-2 K-3 K-6）：Design Tokens + 无边框窗口控制胶囊/Chrome + 微交互规范 [已完成]
  └── 模块 B：基础骨架与代理闭环（核心通路） [已完成]

批次 2（M1 完成后并行推进）
  ├── 模块 C：实时状态与快捷交互 (Spotlight 命令框 / 实时网速)
  ├── 模块 D：规则合并与内核管理 (配置备份 / 唤醒重连)
  └── 模块 K（子任务 K-4 K-5 K-7）：能量核高级光效 + 设置面板 View Transitions/FLIP 转场

批次 3（C/D/K 完成后并行）
  ├── 模块 E：智能测速与负载均衡
  ├── 模块 F：Routing · App-Matrix
  └── 模块 G：Audit 语义化看板

批次 4
  └── 模块 H：设置页面九大面板

批次 5（所有功能完成后）
  └── 模块 I：联调、测试与打包发布

批次 6（可选，v1.0 发布后）
  └── 模块 J：Routing · 拓扑画布
```

---

## 当前活跃任务

### 🔴 最高优先级

#### [A-2] sing-box 1.14.0 工具链验证
- 下载 sing-box 1.14.0 二进制
- 验证 ClashAPI 接口格式
- 验证 `loadbalance` 出站 JSON 格式

#### [B-2] sing-box 下载脚本
- `scripts/download-sidecar.ps1`（Windows）
- `scripts/download-sidecar.sh`（macOS）
- SHA256 校验

#### [B-1] Sidecar 完整实现
- 使用 `tokio::process::Command` 真实拉起子进程
- 崩溃检测 + 自动重启

---

## 提交节点规划

每个里程碑完成时触发一次 Git 提交，消息格式：

| 里程碑 | 提交消息 |
|---|---|
| M0 骨架 | ✅ `chore: init project scaffold (M1-骨架提交)` |
| M1 代理闭环 | `feat(core): complete proxy pipeline end-to-end (M1)` |
| M2 基础体验 | `feat(ui): realtime traffic, command palette, visual system (M2)` |
| M3 测速 | `feat(speedtest): complete speed test engine (M3)` |
| M4 分流审计 | `feat(routing+audit): App-Matrix and semantic audit dashboard (M4)` |
| M5 发布 | `chore(release): prepare v0.1.0 production release (M5)` |
| M6 拓扑 | `feat(routing): topology canvas for advanced multi-hop (M6)` |

中间的**阶段性提交**（不限于里程碑）也会发生，在功能子模块完成时触发，使用 Conventional Commits 格式。

---

## 技术债务记录

> 在快速推进过程中主动记录，防止遗忘

| ID | 描述 | 所属模块 | 紧急度 |
|---|---|---|---|
| TD-01 | 订阅解析器暂不支持 SingBox JSON 格式的部分字段（待完善） | B | 中 |
| TD-02 | Windows UWP 应用进程路径为空时，App-Matrix 列表中不显示（待处理） | F | 低 |
| TD-03 | 语义化翻译映射表仅覆盖最常见规则，用户自定义规则复杂时依赖兜底文案 | G | 低 |
| TD-04 | 测速服务器 `fast.com` 需解析其内部 API（非直接 HTTP 下载），实现稍复杂 | E | 低 |
| TD-05 | **已修（2026-10-21）**：挂起拆为 `Suspend::{Off,Switching,Full}`，级别取在飞请求最大值、句柄 drop 即解除。解锁主路径只 `Switching`（挡优选、守卫继续工作），selector 轮换降级升 `Full`（连守卫一起挡）。顺带补上单点解锁轮换此前完全没有挂起的缺口。剩余观察：`Switching` 期间若被测节点恰是用户当前出口，解锁流量理论上仍可能让守卫测到慢响应；双判据（连续 2 次 / 窗口失败率≥40% 且样本≥5）下风险低 | E/B | 低（观察） |
| TD-06 | **已补自动化覆盖（2026-10-22）**：`foreign_core_reaper_spares_registered_pids_only` 用 `exec -a` 造假内核（argv[0] 含 `sing-box` 与 `<配置目录>/config_test_<唯一后缀>`），两级判据全程为真而被杀对象只是用例自己的进程——绕开了「拿真实内核验会杀掉正在运行的应用实例」这条原先的否决理由。正对照（未登记→必被杀）先行，标记匹配不上就会失败，不许空跑通过。残余：`spawn()` 里「登记早于就绪等待」仍是代码顺序约束，靠两处失败分支的 `unregister_live_pid` 配对维持 | E | 低 |
| TD-07 | **已补门的覆盖（2026-10-22）**：冷却判据从 `ensure_plane` 抽成 `HealGate`（冷却时长改字段，测试用毫秒级跑真），3 条用例覆盖「期内拒绝／期满放行／成功立即清零／并发失败不累积」。**真失败分支在进程内不可测**——`ensure_running` 一进来就按生产标记做游离清理，测试进程会杀掉正在运行的应用的测试内核；这条比原先记录的「构造成本高」更硬，属结构性不可测，只能靠假进程验门 + 实启动验分支 | E | 低 |
| TD-08 | **已按结构消除（2026-10-22）**：单点两条路径（重平面主路径、selector 降级路径）都改走 `plane.with_slot(\|\| …)`，时隙由平面自己持有，调用方拿不到「不占时隙就测速」的入口；配套 2 条用例（不重叠 + 取时隙即刷新活跃时刻）不再需要二进制。批量按并发块仍用 `acquire()`，那是真要跨块持有的场景 | E | 低 |
| TD-09 | **已量化、结论是不做节流**（2026-10-21）：48 个可达节点只落在 11 个去重出口 IP（最热被 9 节点共用），但 45 是**每分钟**额度、批量耗时会摊开——355 节点/并发 8 约 19 次/分、余量 2.4 倍。边界在并发拉到上限 16 时约 37 次/分。若将来出现 429 频发，优先降 clamp 上限而不是造按-IP 节流器（调用前不知道出口 IP）。实测数据已写进 `fetch_egress_info` 注释 | E | 低（观察） |
| TD-10 | **已量化、结论是不改**（2026-10-22 实测）：355 节点池冷启动，装全池 148~176ms、装 1 节点 123~236ms——耗时由 sing-box 就绪探测轮询主导，**与入站数量无关**，按需小子集一点时间都不省；而单点↔批量交替会让指纹反复变化、每次重启，改了更差。数据写进 `commands/speedtest.rs` 单点主路径注释 | E | 关闭 |
| TD-11 | **`docs/ARCHITECTURE.md` 模块树长期失真**（本次已修）：曾列出 8 个不存在的路径且完全未提 `probe/` 子系统。文档无构建期校验，同类失真会再次累积——**预言当轮即兑现**：本次新写的「决策 #3 sing-box 版本锁定」也是错的（称锁定 1.14.0 且版本号写入 `constants.ts`/`sidecar.rs`，实际随包 1.14.2、两处都没有版本号、运行时按 mtime 取最新以配合应用内热升级），已按代码实况重写。根因是文档内容没有可执行的校验，凭印象写就失真 | I | 低 |
| TD-12 | **已失效（2026-10-22 实测推翻）**：`npm run lint` 从来没坏——`eslint.config.js` 早在 commit `e10af72` 落地，仓库里不存在 `.eslintrc.*`。实测 `npx eslint .` = **0 error / 131 warning**（全是 `vue/attributes-order` 一类风格项，118 条可 `--fix`）。此前的「坏了」记录来自未复验的旧结论，已据此关闭 | I | 关闭 |
| TD-13 | **裸 `tokio::spawn` 在 tauri `setup` 同步段会 abort 整个应用**（2026-10-22 实启动抓到）：`speedtest/plane.rs` 的空闲巡检已修并有用例钉住（普通 `#[test]` 里无 reactor，与 setup 上下文一致；反向验证过裸 spawn 必 panic）。残余：仓库另有 20+ 处裸 `tokio::spawn`（`sidecar.rs`、`startup.rs`、`throughput.rs`、`subscription.rs` 等），它们安全的前提是**调用链已在运行时内**，这一点没有编译期或测试期保证；将来任何一处被同步入口直接调用就会复现同类启动崩溃。约定：同步入口（setup / 生命周期回调 / 非 async 命令壳）起后台任务一律 `tauri::async_runtime::spawn` | E | 中 |
| TD-14 | **批量测速的派发窗口仍无直测**（2026-10-22 评审）：`speedtest/scheduler.rs` 335 行、0 条用例——有界派发、取消优先于补位、按并发块持放时隙这三条判据写在 `#[tauri::command]` 需要的 `AppHandle` 里，单测要伪造整个 Tauri 状态。互斥与"resolve 必须在时隙内"这两条已改由 `plane.rs` 的 `with_slot`/`measure_in_slot` 用例覆盖（不需要二进制），剩下的窗口逻辑没覆盖 | E | 中 |
| TD-15 | **`rotate → measure → restore` 只合并了还原那半**（2026-10-22 评审）：三处降级路径的"还原并重试一次"合成为 `egress_rotation::restore_egress`（顺带补上解锁降级缺的那次重试——原先一次 PUT 失败就把用户留在被测节点上）。「切过去」那半仍三份各写：批量路径的 `original_now` 是整批级、单点路径要先"找出包含该节点的 selector 组"，合进一个函数要把进度事件与取消语义一起搬进去，收益不抵风险 | E/B | 低 |
| TD-16 | **测试模块命名只统一了本轮造出的那一处**（2026-10-22 评审）：`speedtest/plane.rs` 原有 `live_evidence`/`slot_smoke`/`reaper_smoke` 三个自造名字，已收敛成 `tests` + `live`。约定写进 CONTRIBUTING（默认可跑→`mod tests`，需真内核→`mod live`），但 `throughput.rs`、`commands/singbox_update.rs`、`probe/scheduler.rs` 的实机用例仍混在 `mod tests` 里——搬动是纯机械 churn，且 `#[ignore]` 标记本身已经能被 `npm run test:live` 全量捞到 | I | 低 |
| TD-17 | **Rust 侧一条既存 unused import 告警**（`system/sysproxy.rs:1009` 的 `parse_autoproxy_state`）：非本轮引入，但 CI 现在跑 `cargo test --workspace`，日志里会稳定出现。清它需要确认那个测试模块确实不引用 | I | 低 |

---

## 文档清单

| 文件 | 用途 | 状态 |
|---|---|---|
| [README.md](README.md) | 项目主页 | ✅ 已创建 |
| [CHANGELOG.md](CHANGELOG.md) | 版本变更记录 | ✅ 已创建 |
| [CONTRIBUTING.md](CONTRIBUTING.md) | 贡献规范 | ✅ 已创建 |
| [TASK.md](TASK.md) | 本文件，主任务追踪 | ✅ 已创建 |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | 架构总览 | ✅ 已创建 |
| [plans/plan-A-research.md](plans/plan-A-research.md) | 模块 A 详细计划 | ✅ 已创建 |
| [plans/plan-B-core-proxy.md](plans/plan-B-core-proxy.md) | 模块 B 详细计划 | ✅ 已创建 |
| [plans/plan-C-realtime.md](plans/plan-C-realtime.md) | 模块 C 详细计划 | ✅ 已创建 |
| [plans/plan-D-rules.md](plans/plan-D-rules.md) | 模块 D 详细计划 | ✅ 已创建 |
| [plans/plan-E-speedtest.md](plans/plan-E-speedtest.md) | 模块 E 详细计划 | ✅ 已创建 |
| [plans/plan-F-routing.md](plans/plan-F-routing.md) | 模块 F 详细计划 | ✅ 已创建 |
| [plans/plan-G-audit.md](plans/plan-G-audit.md) | 模块 G 详细计划 | ✅ 已创建 |
| [plans/plan-H-settings.md](plans/plan-H-settings.md) | 模块 H 详细计划 | ✅ 已创建 |
| [plans/plan-I-release.md](plans/plan-I-release.md) | 模块 I 详细计划 | ✅ 已创建 |
| [plans/plan-J-topology.md](plans/plan-J-topology.md) | 模块 J 详细计划 | ✅ 已创建 |
| [plans/plan-K-visual.md](plans/plan-K-visual.md) | 模块 K 详细计划 | ✅ 已创建 |
| docs/research/权限预研报告.md | 权限预研（模块A输出） | ⏳ 待产出 |
| docs/research/sing-box兼容性说明.md | sing-box 版本兼容（模块A输出） | ⏳ 待产出 |
| docs/research/竞品体验报告.md | 竞品分析（模块A输出） | ⏳ 待产出 |
| docs/research/测速服务器方案.md | 测速方案（模块A输出） | ⏳ 待产出 |
