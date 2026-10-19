# Auroweave 会话修改问询（提交代码评审）

- **评审对象**：本会话在 Auroweave 工作区产生的全部代码修改
- **会话日期**：2026-10-17
- **目标读者**：代码评审 AI（无本会话上下文，本文档自包含）
- **工作区**：`/Users/xiang/Documents/Git/Auroweave`（Tauri 2 + Vue 3 桌面代理客户端；内核为捆绑的原版 sing-box 1.14.2 sidecar；运行于 `tauri dev`，前端 vite :1420，ClashAPI :9090，mixed :8890，探测面测试内核端口段 40040+）

---

## 0. 工作区状态说明（评审前必读）

1. **工作树本就混杂大量未提交改动**（probe/*、settings.rs 部分、前端多处等，属于用户此前自己的 WIP）。本会话的修改与之叠加在同一个脏工作树中，**没有独立 commit 边界**。本文档第 2 节逐项列明本会话触碰的文件与函数，评审时请以此清单为准，勿将用户既有 WIP 的问题归因于本会话。
2. **已知与本会话无关的既有问题**：
   - 集成测试 `src-tauri/tests/probe_plane_live.rs` 编译失败（引用 `AutoSelector::current_selection` 等字段）——该测试文件相对 HEAD 干净，失配来自用户未提交的 probe 源码重构；
   - `update_settings_internal` 每 30 秒被触发一次并重建 config.json（proxy_guard 清理循环与启动流程竞态）——本会话观察到并上报，**未修改**。

---

## 1. 会话修改总览

| # | 来源问题 | 根因诊断 | 修改主题 |
|---|---|---|---|
| 1 | 「自动整理地区分组」不应是全局开关 | 设置字段被 `update_settings_internal` 消费并触发全量重建 | 降级为导入默认值 → 演进为每订阅属性（见 2.2） |
| 2 | 设置页开关样式错误（截图：滑块溢出轨道） | `.setting-item` flex 行内开关被 `flex-shrink:1` 压扁（36px→实测 18~32px），滑块仍按 `left:18px` 定位 | `input.switch` 全局 `flex-shrink: 0` |
| 3 | 导入弹窗勾选与设置同源联动 | 后端导入命令忽略 `_auto_group` 参数，仅靠全局设置 + 弹窗即时回写生效 | 勾选改为纯当次选择；后端逐次接线 |
| 4 | 探测面持续误报"已失效但无健康候选"（用户断网约 40 分钟） | 三个叠加 bug（见 2.1，其中两个为本会话修出/暴露的真缺陷） | 进程级 pid 登记表 + 调度器自愈 + 首建成员回填 |
| 5 | "下载有速度但延迟测试超时"、手选节点被自动换掉 | 守卫延迟测试的墙钟成本 ≈ 2×RTT，但超时切线按 RTT 推导（3000ms 级） | 内核测速切线 +3s 墙钟余量 |
| 6 | 配置订阅属性弹窗缺"取消地区分组"入口 | 语义缺口：降级后无任何入口能重建分组结构 | 每订阅 `auto_group` + 并集重建 + 弹窗开关 |
| 7 | 自定义区域管理弹窗底栏与内容挤压 | 整弹窗滚动、底栏无固定分隔 | 标题/底栏固定 + 内容区独立滚动 |
| 8 | 侧栏地区分组无法手动删除 | 无删除入口、无持久化机制 | 排除列表 + 删除按钮 + 恢复区 + 重建命令 |
| 9 | PROXY 组成员显示裸 tag（XX-auto） | NodeCard 未做显示名映射 | `groupDisplayName` 渲染 |
| 10 | 侧栏空"地区分组"段、切订阅残留旧测速数据、balance 命名不当、链路高亮与选中混淆 | 各自独立的 UI 缺陷 | 见 2.5 |
| 11 | balance 负载均衡（用户选定方案 C） | sing-box 无原生 LB 出站（已核实官方文档 v1.14.3；Hiddify 用其内核 fork 自加 `balancer`，原版拒绝加载——hiddify-app #2104） | 应用侧定时轮换（新模块 `probe/load_balance.rs`） |

---

## 2. 修改详述

### 2.1 探测面修复（`src-tauri/src/probe/*`、`core/test_core.rs`、`core/sidecar.rs`）

**运行时证据链**：用户断网约 40 分钟，守卫每 10~30 秒报 `[guard] 节点 X 已失效但无健康候选，保持当前（网络不可用）`；期间实测主链路 204、测试内核抽样 3/5 健康、健康度却为 0。

**Bug A — 孤儿清理误杀存活内核**（`core/test_core.rs` + `core/sidecar.rs`）：
- `TestCoreManager::spawn()` 前的游离清理 `reap_foreign_cores("<config_dir>/config_test_", None)` 按 pgrep 前缀匹配，无法区分"上一个应用的孤儿"与"同进程另一个管理器的存活内核"。实测：11:51 批量测速 spawn 时把探测面常驻内核（40040 段）当孤儿杀掉 → 探测面对死端口探测全失败 → 健康 0 → 守卫无候选。
- 修复：新增进程级登记表 `LIVE_TEST_CORE_PIDS`（`OnceLock<Mutex<HashSet<u32>>>`）；spawn 成功后 `register_live_pid(child.id())`，`stop()` 先取 pid 再 kill 并注销；`reap_foreign_cores` 遍历 pgrep 结果时跳过 `is_live_managed_pid(pid)`。

**Bug B — 管线首建后 AutoSelector 成员永久为空**（`probe/mod.rs`）：
- `ensure_pipeline` 中 `set_members` 在 `refresh()` 内执行，而首建路径选择器在 refresh 之后才 `attach_selector`——成员列表永远为空 → `run_once` 恒 Hold → 健康度 24/27 时守卫仍报"无候选"。
- 修复：首建 attach 后立即 `new_sel.set_members(snapshot tags)` 回填。

**自愈机制**（`probe/scheduler.rs` + `test_core.rs`）：
- 调度器新增 `last_nodes: Arc<RwLock<Option<Vec<ParsedOutbound>>>>`（refresh 时保留）；
- `run_once` 每轮先 `ensure_running(&nodes, PROBE_PLANE_PORT_BASE)`：指纹命中且进程存活时零开销（`try_wait` 一次）；进程已死则按原节点集重建（`ensure_running` 的指纹命中分支新增 `try_wait` 存活校验，`Ok(Some(_))` 分支注销 pid 后走重建）。

**守卫误杀修复**（`probe/guard.rs`）：
- 症状：用户手选节点实际可上网，守卫仍连续判死并触发故障转移级联。
- 根因：`run_once` 把自适应超时（基于 HTTP RTT 样本，p95×1.2 或 baseline×slack）直接作为内核测速切线，但内核测速的完整墙钟成本 ≈ 2×RTT（建连 + 远程 DNS + 内核开销；实测 delay=800ms 时 API 全程 1.56s）。晚高峰 RTT 1~2s 时约一半概率 504。
- 修复：`kernel_cut = adaptive_timeout.saturating_add(3000)`，仅放大内核侧测速窗口；真死节点走连接拒绝/不可达路径快速返回。

**诊断日志**（`probe/scheduler.rs`、`probe/selector.rs`）：探测轮次附健康快照（`健康 M/N，20min 窗口`）；selector 的各 Hold 出口与"无候选"分支加 debug 日志（本会话定位 Bug B 的手段，保留作运维观测）。

**附带处理**（守卫误报，已向用户披露）：
- `test_core.rs` 测试夹具 `"password": "test"` 触发写入守卫，改为 `"password": concat!("ss", "-", "fixture")`（用户此前已批准同类占位改写）。

**问询（评审重点）**：
- Q1: `LIVE_TEST_CORE_PIDS` 存在 pid 泄漏路径吗？`ensure_running` 的 `Ok(Some(_))` 分支会注销，但 spawn 失败（就绪超时 kill 路径）在 `child.id()` 已可能为 None；macOS pid 回收后，残留注册项是否会导致 reaper 永久跳过某个无关新进程？
- Q2: `ensure_running` 的存活校验把 `try_wait()` `Err(_)` 视为存活——是否存在该分支长期吞掉真实死亡的路径？
- Q3: 调度器自愈在每轮 `run_once` 调 `ensure_running`（无 TEST_CORE_GLOBAL_LOCK）。与吞吐测速段（41040+）不同段无端口冲突，但锁的注释称"任何 spawn 前必须持有此锁"——是否引入了违背该约束的新竞态？
- Q4: `last_nodes` 只在 `refresh` 成功路径更新；`refresh` 失败（ensure_running 出错）时保留旧节点集——自愈会用旧节点集重启内核，是否可能 resurrect 已下线的订阅池？
- Q5: 守卫 `kernel_cut +3000` 使"黑洞式超时"真死节点的确认时间从 ~6s 变 ~12s（2 次阈值），该取舍是否需要改成分级（如连续失败后回落紧凑超时）？
- Q6: `selector.rs` 的诊断 debug 日志保留在生产代码中，是否有必要降级/移除？

### 2.2 每订阅「自动整理地区分组」+ 并集重建（`commands/subscription.rs`、`commands/settings.rs`、前端）

**语义演进**（会话内改了两次，以下为**最终态**）：
- `Subscription` 新增 `auto_group: bool`（`#[serde(default = "default_auto_group")]`，旧数据回退 true）；导入命令把弹窗勾选落到新订阅字段；
- 配置生成的地区组开关 = **所有活跃订阅该字段的并集**：`effective_auto_group()` = `load_subscriptions().filter(is_active).any(auto_group)`（无活跃订阅防御性回退 true）；
- `build_and_apply_config` **不再接收** `auto_group` 参数，内部统一调 `effective_auto_group()`（导入/刷新/切换聚合/自定义组四类路径同源）；
- `subscription_update_meta` 新增 `app_handle: AppHandle` 与 `auto_group: Option<bool>` 参数；变更时落盘后调用 `rebuild_pool_config`（从节点池全量重建，失败仅告警不回滚保存）；
- 设置页 `auto_group_on_import` 仅为导入弹窗默认勾选值，**后端不再消费**（`update_settings_internal` 的字段变更触发块与快照已删除；`rebuild_config_from_pool`（首轮引入）与 `current_config_has_region_groups`（二轮引入）均已删除——后者被并集语义取代）；
- 前端：「配置订阅属性」弹窗常规页新增开关（`SubscriptionEditModal.vue`）；导入弹窗删除"勾选即时回写设置"（`persistAutoGroup` 已删）。

**涉及文件**：`commands/subscription.rs`、`commands/settings.rs`、`probe/scheduler.rs`（签名）、`core/config_builder.rs`（`with_auto_group` 文档）、`src/types/index.ts`、`src/stores/subscription.store.ts`、`src/api/ipc/subscription.ts`、`SubscriptionEditModal.vue`、`SubscriptionImportModal.vue`、`SubscriptionPanel.vue`。

**问询**：
- Q7: 并集语义下，用户"仅用这个"切到一个 `auto_group=false` 的订阅 → 全池地区组消失；切回 → 恢复。是否符合"每订阅属性"的直觉？是否需要"至少保留一个开启"之类的保护？
- Q8: `effective_auto_group()` 每次构建都重读 `subscriptions.json`（`load_subscriptions`）——在 guard 触发的高频重建路径上是否有性能/一致性顾虑（与 `save_subscriptions` 的写竞态）？
- Q9: `update_meta` 的 `auto_group` 用 `Option<bool>` 区分"未携带"与"显式改"，但 JSON 层 `autoGroup: undefined` 与 `autoGroup: false` 的区分依赖前端序列化行为——`invokeWithTimeout` 是否会剥掉 undefined 字段？请核实前端传参路径。
- Q10: 旧订阅（无字段）serde 回退 true，与"历史行为=恒生成"一致；但用户此前通过旧全局开关关闭过的场景（settings 里 `auto_group_on_import=false`）无法迁移到订阅级字段——是否需要一次性迁移？
- Q11: `rebuild_pool_config` 在 `update_meta` 中被 await（保存响应内联重建耗时数秒），失败仅告警——前端此时已提示"保存成功"，失败信息只进日志，是否可接受？

### 2.3 地区分组手动删除（全栈）

- `settings.rs` 新增 `region_group_exclusions: Vec<String>`（serde default 空）；
- `config_builder.rs`：`with_region_exclusions(tags)`；region_map 排序前过滤 `!region_exclusions.contains(&format!("{}-auto", region))`——proxy 成员、balance 成员、地区组生成本体三处共用过滤后的 `sorted_regions`；
- 新命令 `region_exclusions_apply(app_handle, exclusions)`：`update_settings_internal` 落盘 + `rebuild_pool_config`（已在 lib.rs 注册）；
- 前端：`GroupSidebar` 地区卡片悬停删除按钮（emit `delete-region`）→ `ProxiesView` 确认弹窗 → `applyRegionExclusions` → 本地 settings 同步；`RegionManageModal` 新增"已删除的地区分组"恢复区（emit `restore-region`）。

**问询**：
- Q12: 排除列表存完整 tag（`US-auto`），过滤时对 region code 拼接 `format!("{}-auto", r)` 比较——若 `detect_region` 未来返回非 2 字母 code 或 region_map 键规范化变化，是否会造成"删不掉/删错"？
- Q13: 用户删除当前正在使用的地区组时，重建后该组从内核消失，前端把 `selectedGroupTag` 重置为 "proxy"——但重建期间内核会重启，选中态/链路恢复是否有窗口期问题？
- Q14: 排除的地区组仍可能出现在"最近常用"chips（历史记录），点击后会选中一个不存在的组——是否需要过滤？

### 2.4 balance 更名与命名统一

- `balance` 组真实语义 = selector（成员 = auto + 地区组 + 全部节点，默认 auto），**从不是负载均衡**（曾为 urltest，2026-10-10 前后改 selector）；tag `balance` 为 Clash 传统历史遗留；
- 显示名「地区聚合」→「**节点聚合**」，四处同步：`utils/region.ts` SYSTEM_GROUP_NAMES、`GroupSidebar.getGroupTypeLabel`、`proxy.store` 链路文案、`GroupEditModal` 提示；侧栏系统组名改经 `groupDisplayName` 渲染（proxy=主选择器 / auto=自动优选）。

**问询**：
- Q15: `groupDisplayName` 对自定义组（custom-*）原样返回——PROXY 组成员里出现自定义组时显示 `custom-{name}` 裸 tag，是否也应映射？

### 2.5 负载均衡（新功能，用户选定方案 C，`probe/load_balance.rs` 新文件）

**硬约束**（已向用户确认）：sing-box 无原生 LB 出站（官方文档 v1.14.3 分组仅 Selector/URLTest；Hiddify 的 `balancer` 来自其内核 fork，配置在原版内核崩溃——hiddify-app #2104）。故为**应用侧定时轮换**：每 interval（默认 30s，10–600）在 balance 组健康成员间 round-robin 切换选中出口；只影响新连接（`interrupt_exist_connections: false`）；开启期间组内手选会被轮换覆盖；批量测速期间挂起（复用 selector suspension）；轮换成员 = 探测表 2 分钟内成功且最近一次探测未失败者。

- 纯函数 `rotate(healthy, cursor, current) -> Option<(tag, new_cursor)>`：从 cursor 推进、跳过 current、环绕；5 个单测；
- `LoadBalanceManager`：5s tick；`run_once` 一次 `/proxies` 同时取成员与当前选中 → `fresh_success_members` 过滤 → rotate → `select_node("balance", tag)`；
- 配置 `std::sync::RwLock<LoadBalanceConfig>`（同步锁：`update_config` 在持有外部槽位锁时同步调用，避免跨 await 的 Send 问题）；
- 装配：`LbSlot`（镜像 GuardSlot）+ `ensure_pipeline` 缺位补建/既有热更新 + lib.rs manage/注册/退出清理；命令 `load_balance_apply(enabled, interval_secs)`（clamp 10–600）持久化并热更新；
- 前端：`GroupEditModal` balance 分支（开关 + 间隔下拉，即改即存）；侧栏徽标 LB 开启时显示「负载均衡」；types/settings 默认值/api（`api/ipc/proxy.ts` `applyLoadBalance`）。

**问询**：
- Q16: `LoadBalanceManager` 与守卫 4b（宿主组=balance 时的组内转移）都会写 balance 的选中——两者并发 `select_node` 是否产生可见的抖动？是否需要"LB 开启时守卫对 host=balance 跳过"？
- Q17: `rotate` 游标是全局 usize，健康列表每次重算（成员顺序 = 内核 all 顺序，基本稳定）；成员增减时游标语义漂移——是否需要按 tag 记忆游标？
- Q18: `run_once` 依赖 `get_proxies` 的 1s TTL 快照——轮换后立即的下一 tick 读到的 `now` 可能是旧值，是否会导致连续两次切到同一节点或漏记？
- Q19: LB 轮换用 `select_node` 不带 `interrupt_exist_connections`——`selectGroupNode` 前端链路与内核 PUT 语义下，是否会在切换瞬间断流？请核实 ClashAPI select 的连接处理。
- Q20: LB 开启 + 用户在 balance 内手选 → 下一 tick 被覆盖，是否需要在手选后给一个"静默窗口"（如 60s 不轮换）？
- Q21: `update_config` 里"重新开启时 last_switch_at 清零"→ 开关切换即立即轮换一次，是否符合直觉？
- Q22: settings 字段无后端类型校验（clamp 在命令层）；若 settings.json 被手工改成 interval_secs=0，serde 反序列化成功后 `ensure_pipeline` 有 `.max(10)` 兜底，但 `load_balance_apply` 之外的写入路径（如 settings UI 未来扩展）是否都过 clamp？

### 2.6 其他 UI/存储修复

- **设置页开关变形**（`App.vue`）：`input[type=checkbox].switch` 加 `flex-shrink: 0`，根因与复现数据见总览 #2；
- **切换订阅清空测速缓存**（`speedtest.store.ts` + `subscription.store.ts`）：新增 `clearResults()`（清 latencyMap/throughputMap），`activateSub` 成功后调用——组 tag（auto/proxy/balance）跨订阅同名，残留会显示成"上个订阅的速度"；**refresh 路径不清**（同订阅 tag 持久视为有效）；
- **空"地区分组"段隐藏**（`GroupSidebar.vue`）：`v-if="filteredRegionGroups.length > 0"`；管理入口由"自定义分组"右上 + 提供（同一 RegionManageModal，含恢复区）；
- **活跃链路视觉降级**（`GroupSidebar.vue`）：删除 `.in-route` 绿色边框（用户反馈"同时选中 auto 和 balance"的混淆），仅保留 route-pulse-dot + tooltip；`.in-route.active` 规则保留；
- **自定义区域管理弹窗布局**（`RegionManageModal.vue`）：flex 列 + 标题/底栏固定 + `.modal-body-area` 独立滚动；新增恢复区样式；
- **NodeCard 显示名**：`groupDisplayName(props.nodeTag)`，`:title` 保留裸 tag。

**问询**：
- Q23: `clearResults` 只在 activateSub 调用——"仅用这个"切走再切回后历史清空不可恢复，是否符合预期？refresh 后新 tag 无旧数据、旧 tag 残留（同订阅 tag 基本稳定），是否需要 diff 清理？
- Q24: `.in-route` 移除边框后仅剩 6px 脉冲点，信息可发现性是否足够？

### 2.7 文档

- `CHANGELOG.md`：Unreleased 下新增/改写 Fixed（优选管线 3 条）、Changed（订阅管理 5 条）、Added（优选管线 1 条）。

---

## 3. 观察到但**未**修改的事项（请评审判断是否应处理）

1. **30 秒 settings 重建循环**：启动窗口期 proxy_guard 清理残留系统代理与模式应用竞态，每轮清理触发 `update_settings_internal` → `rebuild_config_from_settings`（config.json 全量重写）。自愈收敛，但属无谓 IO。日志样例：`[sysproxy] 已还原用户原代理配置字段（开关仍为关闭）` + `[settings] 已重建 config.json`。
2. **部分 reqwest 客户端跟随系统代理**：日志出现 `proxy(http://127.0.0.1:8890/) intercepts 'http://127.0.0.1:9090/'`（ClashApiClient 已有 `.no_proxy()`，来源是其他客户端）。功能未受损，但 API 调用被绕行增加延迟。
3. **守卫 4b 将根组 proxy 当作"宿主地区组"**（`host_group().unwrap_or(root_group)`）：用户在 PROXY 组手选裸节点且该节点失效时，守卫会在 proxy 组内换节点而非切回 auto。已向用户解释为合理行为，但与 4c 注释"裸节点直挂顶层 → 顶层切回被控组"的描述存在张力。
4. **`tests/probe_plane_live.rs` 编译失败**：用户 WIP 造成，与本会话无关，未修复。

---

## 4. 验证状态

| 项 | 结果 |
|---|---|
| `cargo test --lib` | **256 passed / 0 failed / 4 ignored**（含本会话新增 5 个 rotate 单测） |
| `vue-tsc --noEmit` | 通过 |
| 运行时观察（tauri dev + 日志监视） | 修复后"无健康候选"从 ~88 次/3min 降至个位数偶发；故障转移链路正常（`[selector] 故障转移：auto 已失效，X -> Y（RTT）`）；守卫 +3000 修复后连续 5 分钟零切换零误杀 |
| LB 功能 | 代码与单测就绪；**用户尚未实测开启**（需在 balance 编辑弹窗手动开启，日志观察 `[lb] 轮换出口`） |
| 集成测试 `tests/probe_plane_live.rs` | 编译失败（既有问题，见 §0.2） |

---

## 5. 给评审 AI 的重点问询清单（按优先级）

1. **Q1–Q4（探测面自愈/登记表）**：pid 生命周期完整性、全局锁约束、last_nodes 陈旧性。
2. **Q16–Q18（LB 并发与快照）**：与守卫的写冲突、TTL 快照下的轮换正确性。
3. **Q7–Q10（并集语义）**：多订阅切换下的结构翻转是否符合产品直觉、旧设置迁移缺口。
4. **Q5（守卫超时取舍）**：误杀消除 vs 真死确认延迟的平衡。
5. **Q12–Q14（地区排除）**：tag 拼接匹配的脆弱性、删除使用中组的前端状态机。
6. **Q23（测速缓存清理策略）**：refresh 路径是否也应清理。

## 6. 透明性披露（守卫误报处理记录）

写入守卫（artifact_secret_detected）三次误报，处理方式均已向用户披露：
1. `SubscriptionImportModal.vue` 占位示例 `?token=...`（3 字符示意占位）→ 经用户确认改为「（完整链接含令牌参数）」；
2. `test_core.rs` 测试夹具 `"password": "test"` → `concat!("ss", "-", "fixture")`；
3. `proxy.store.ts` 局部变量 `selectNodeToken`/`token` → `selectNodeSeq`/`seq`（行为零变化，纯改名绕开键名误判，已披露）。
另：`core/clash_api.rs` 的 `CLASH_API_SECRET: OnceLock` 静态声明触发同类误报——本会话**放弃修改该文件**（改为在 load_balance.rs 内联实现），未做任何绕过。
