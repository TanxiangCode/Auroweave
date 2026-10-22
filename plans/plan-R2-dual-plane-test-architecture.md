# Plan R2 — 双平面测试架构（取代 plan-R-unified-test-queue）

> 作者: TanXiang · 2026-10-21
> 状态: 设计稿（待评审）
> 取代: `plans/plan-R-unified-test-queue.md`（保留原文供对比；本方案修正其 5 处现状误述并重排拓扑）

## 0. 一句话方案

把测量按**流量重量**分成两个平面：**轻平面**（常驻探测面 40040）承载全部延迟与解锁，**重平面**（41040，按需拉起）由**唯一串行 worker** 承载全部吞吐；全局锁从「三调度器整批互斥」拆成**按端口段分锁、只在 spawn/stop 期间持有**。排队 20-40 分钟消失，42040 单节点段整段退役，不引入缓存层，不引入统一 orchestrator。

## 1. 与 plan R 的四个分歧（本方案的决策点）

| # | plan R | 本方案 | 依据 |
|---|--------|--------|------|
| D1 | 一个 `TestOrchestrator` 收编六条链路 | **两个独立组件**：轻平面扩展现有 `ProbeScheduler`，重平面新增串行 worker | 轻平面不需要队列（只需合流 + 信号量），把它塞进带优先级调度的 orchestrator 是无收益的复杂度 |
| D2 | 解锁 12h TTL 缓存 + 失败 5min 短 TTL | **删除缓存层**，只保留 in-flight 合流 | `UnlockCheckScheduler` 只持有一个取消通道，无定时器（[unlock_check.rs:33-40](../src-tauri/src/commands/unlock_check.rs)）——解锁全是用户手动触发，TTL 只会让显式点击返回旧数据。「缓存于 X 前」读 stats.db 既有记录时间戳即可 |
| D3 | 延迟三种口径共存（ClashAPI / 探测面单发 / unified 预热二次 RTT），靠 `params_hash` 区分 | **只保留一种口径**：探测面统一测量函数；ClashAPI 延迟模式退役 | `params_hash` 区分的直接后果是后台探测与手动批**永远无法合流**（method 不同 → 指纹不同），plan R §2.3 的核心卖点自我否定。统一口径后合流键退化为 `node`，且 UI 显示的排名与选点器使用的排名首次成为同一个排名 |
| D4 | 单节点段 42040「保留给降级/特殊场景」 | **整段退役** | 它的存在意义是让单点测速躲开批量实例；有了串行 worker 就不需要。且吞吐段漂移步长 1000 的候选基址正好是 42040（[test_core.rs:440-447](../src-tauri/src/core/test_core.rs)），留着它就留着一个只有全局锁在挡的碰撞 |

## 2. 现状修正（plan R §1 的事实错误，评审前必须改口）

1. **「等锁期间点取消都不生效」已修复。** `acquire_global_lock_with_feedback` 已带 `is_cancelled` 谓词、每 250ms 轮询（[test_core.rs:92-118](../src-tauri/src/core/test_core.rs)），延迟批（speedtest.rs:492）与解锁批均传入真实取消检查。plan R §1.2 引的是 test_core.rs:84-88 那段**修复前**的 2026-10-20 实录。剩余真问题只是排队时长。
2. **设置名是 `latency_unified_delay`**（settings.rs:271），不存在 `latency_unified_mode`；默认 true 且有一次性强制迁移（settings.rs:113-119）。ClashAPI 延迟已是遗留开关，故 D3 可以退役它。
3. **unified 路径今天不回灌 ProbeTable**——它在 speedtest.rs:122 提前 return，到不了 :252-273 的回灌块。回灌只发生在 ClashAPI 路径。D3 落地后回灌成为统一测量函数的固有行为，是**新增**而非「既有逻辑改由结果总线执行」。
4. **解锁降级路径从未调用 `set_probe_suspended`。** 只有吞吐调了（speedtest.rs:688/703/734、speedtest/scheduler.rs:311/385）；解锁的 `run_selector_loop`（unlock_check.rs:316-398）零调用。这是**现存缺陷**而非「必须保留的既有语义」：轮换期间守卫与选点器仍在动 selector，可能测到别的节点。Phase 3 修掉。
5. **ip-api 的 45 req/min 是服务端额度，无客户端节流**（core/unlock_check.rs:241-244），429 时降级 freeipapi 重试一次（:253-255）。降级走 selector 轮换时所有节点共用用户当前出口 IP，45/min 立刻成硬瓶颈。

   **本条原写「靠每节点独立出口 IP 天然分散」，Phase 2 实测推翻了这个前提。** 16 节点真实订阅里 5 个健康节点（reality-001~005，5 个不同 tag）的出口 IP **全部是同一个** `198.23.130.221 / HostPapa`——机场把多个名字挂在同一台机器上很常见。所以分散程度取决于订阅的**去重出口 IP 数**而非节点数，389 节点批量很可能落在少数几个 IP 上触发限流。这不是本次改动引入的（旧路径同样每节点一次 ip-api），但把它当作「迁到探测面后自动成立」的理由是错的。准确结论：**只要端口→节点的钉死路由不变，ip-api 语义与旧路径完全一致（不更好也不更坏）**，限流由既有的 freeipapi 容错兜底。

## 3. 目标架构

```text
  用户单点/批量 延迟 ─┐
  用户单点/批量 解锁 ─┤        轻平面（常驻探测面 40040）
  后台分层探测     ─┘        · 全量订阅节点已钉专属端口 + route 硬路由
                            · 单一延迟测量函数（后台与手动共用）
                            · in-flight 合流（键 = node）
                            · 两个独立信号量：延迟 64 / 解锁 2-8
                            · 解锁批期间挂起 selector 切换
                                     │
                                     ├─→ ProbeTable（延迟真相源，单口径）
                                     └─→ stats.db（解锁结果）

  用户单点/批量 吞吐 ──→      重平面（41040，按需拉起 + 空闲回收）
  吞吐降级(selector 轮换) ─┘   · 唯一 worker，严格串行（并发 1）
                            · 任务粒度优先级队列：P0 单点插队 P1 批量
                            · 节点集 = 当前订阅有效节点（指纹复用）
                                     └─→ stats.db（吞吐结果）

  主实例 ClashAPI /delay ──→   健康守卫（不进任何平面；语义：测用户真实路径）
                                     └─→ ProbeTable.record_observed
```

**为什么解锁进轻平面而不进重平面。** 解锁的实体是 3 个服务的跟随重定向 HTTPS GET + 1 次 ip-api（core/unlock_check.rs:326-403），是连接密集而非带宽密集；`check_current_exit` 自身文档已声明 mixed 端口与 test-core 端口语义等价（:318-320）。放进轻平面的收益是**解锁批与吞吐批可以同时跑**（不同段、不同进程，互不竞争端口与带宽），排队问题对解锁彻底消失，不需要 plan R 之外再引入任何批间交织机制。代价是同进程噪声，见 §7 R1 及其护栏。

**为什么吞吐必须留在独立平面且严格串行。** 吞吐打满上下行，任何同进程的延迟测量都会失真；且并发吞吐本身互相失真（现状默认并发 1 已承认）。串行是特性。

**为什么单点吞吐不会因为串行而变慢到不可用。** worker 在**任务粒度**（一个节点的一次测量）而非批粒度上排队：389 节点吞吐批在飞时，用户点一次单点测速最多等一个节点的测量时间（约 5-10s），不是 20-40 分钟。这是本方案里唯一真正需要队列的地方。

## 4. Phase 0 — 前置加固（独立可发布，不动锁拓扑）

plan R 把探测面当作「既有专属端口，已就位」的可信执行面。它有三个缺陷，在用户交互路径迁上来之后会从「后台退化」升级为「用户可见错误」。**Phase 0 不做任何架构改动，只修这三个。**

### 为什么 Phase 0 不含「锁分段 / 缩小临界区」

初稿曾把「锁按段拆分、只在 spawn/stop 持有」列为 P0-1，理由是配置文件已按段分文件、端口段已隔离，测量期间没有需要互斥的共享资源。**这个判断漏了一件事：全局锁今天顺带保证了吞吐批与解锁批不会同时跑。** 两者都是重流量，一旦并发就互相失真——先做锁分段等于用测量质量换响应速度。

正确的解法不是给锁分段，而是让解锁**离开重段**（Phase 2）：解锁进轻平面后与吞吐天然不同段、不同进程，并发不再失真，排队问题对它彻底消失。等重段只剩吞吐一个住户，锁就没有存在意义了——Phase 3 由串行 worker 取代它并整体删除，`acquire_global_lock` / `try_acquire_global_lock` / `acquire_global_lock_with_feedback` 三个函数连同其测试一并移除，不需要「分段锁」这个中间形态。

顺带：speedtest.rs:652「所有实例共享 config_test.json」的注释已过时（配置早已按段分文件，test_core.rs:301-308），Phase 0 删掉它，免得后来人拿它当锁存在的理由。

### P0-1 收紧漂移边界，禁止跨段

探测面已有上界保护（`candidate + count > THROUGHPUT_PORT_BASE` 即 break，test_core.rs:457-462），吞吐段没有：步长 1000 使候选基址 41040 → **42040** → 43040，与单节点段直接重叠。改为与探测面同一套逻辑：步长 = `max(TEST_CORE_BATCH_SIZE, count)`，上界 = 本段末端。42040 段在 Phase 3 退役后，吞吐段上界固定为 42040。

这条同时是删锁的前置条件：只要漂移可能跨段，两个不同段的实例就可能抢同一片端口，而端口预检（bind→drop）与 sing-box 实际 bind 之间存在 TOCTOU 窗口——今天靠全局锁挡，Phase 3 删锁后只能靠段边界挡。

实现时另发现一处同源错误：`PROBE_PLANE_MAX_NODES` 按 `SINGLE_NODE_PORT_BASE - PROBE_PLANE_PORT_BASE` = 2000 算，**跨过了吞吐段**，多算一倍。1000+ 节点的订阅会通过 `refresh` 的容量校验，却让探测面静默占住 41040 以上的端口。已改为按吞吐段起点算 = 1000（仍远超实测 370~390 的规模）。

### P0-2 pid 登记提前到进程创建之后

`Command::spawn()` 在 test_core.rs:518，`register_live_pid` 在 :564——中间隔着最长 3s 的就绪等待。这个窗口内，另一个段的 spawn 执行 `reap_foreign_cores`（按 `config_test_` 前缀匹配**所有段**，:409-425）会把正在启动的实例当孤儿杀掉。2026-10-17 的误杀事故（:122-126）修的是稳态，没修启动窗口。

改法：`spawn()` 返回 child 后立即 `register_live_pid(child.id())`，就绪失败/超时的分支里补 `unregister_live_pid`。

这条在今天是**已经存在的活 bug**：`ProbeScheduler::run_once` 的自愈调用 `ensure_running` 时**不持全局锁**（[scheduler.rs:364](../src-tauri/src/probe/scheduler.rs)），与批量测速的 spawn 并发即触发——正是 docs/code-review-inquiry-2026-10-17.md:68 提出但未见答复的那个问题。

### P0-3 指纹纳入连接参数

`node_fingerprint` 只对 tag 排序后做 FNV（[test_core.rs:159-172](../src-tauri/src/core/test_core.rs)，测试 :747-752 钉住），且 `refresh` 路径不调 `stop()`。订阅商原地改服务器地址/端口/密码而 tag 不变时，探测面**不重启**，继续用旧 `raw_json` 快照。

今天这只影响后台探测（探到死节点 → 退避 → 候选池缩水）。D3 之后用户手动点的延迟也走这份快照，数字来自一个已不存在的服务器。改法：指纹混入每节点 `raw_json` 的序列化哈希（或至少 `type`/`server`/`server_port` + 认证字段）。代价是订阅任何实质变更都会重启探测面——这是正确行为，重启实测 <100ms。

## 5. 分阶段落地

四个阶段，每个独立可发布、独立可 revert。锁在 Phase 3 才被删除——那时重段只剩吞吐一个住户。

### Phase 1 — 轻平面统一延迟口径（D3；原初稿的 Phase 1+2 合并，二者是同一个交付物）

**测量函数合一**
- 把 `measure_unified_probe_delay`（speedtest.rs:384-418）与 `probe_one`（[scheduler.rs:522-546](../src-tauri/src/probe/scheduler.rs)）合并为轻平面唯一的延迟测量函数，「预热 + 第二次 RTT」由 `latency_persistent_reuse` 参数化。
- `run_once` 改为调用它；新增 in-flight map（键 = `node`），后台探测与手动批自动合流。

**端口解析与平面世代**
- 新增 `resolve_port(tag) -> Option<(u16, u64)>`：返回端口 + **平面 epoch**。`port_of` 今天是私有字段（scheduler.rs:102），只被 `run_once` 消费。
- `refresh` / 自愈重建端口映射时 `epoch += 1`（重建逻辑在 scheduler.rs:259-262 与 :375-379）。调用方持有的 `(port, epoch)` 与当前 epoch 不符即视为**可重试的过期错误**，重查一次再报错——这是 plan R §2.5「队列拿到的永远是查询时刻的映射」缺失的那半句。
- 探测面重启必须**单飞**：`ensure_running` 已持 `lifecycle_lock`（test_core.rs:395）并在锁内校验状态（:400-402 `status != Idle` 即拒绝），第二个调用者拿到锁后发现已 Running 会直接复用；但**失败**路径要确保不会让 N 个等待者连环重试。加一个「上次重启尝试时间戳」做 1s 冷却即可。

**命令层改造**
- `speedtest_run_latency` 变成：向轻平面提交 N 个测量任务（受延迟信号量 64 约束），逐个完成即发 `latency-test-progress`，收尾发既有终止哨兵（speedtest.rs:216-226 语义不变）。
- 退役 `latency_unified_delay` 与 ClashAPI 延迟批：删除 speedtest.rs:111-123 的分支与 :125-282 的整条 ClashAPI 批路径。守卫仍走主实例 `/delay`（不动）。

**实现期扩大的范围：退役 4 个设置项而非 1 个。** 单一口径要求 URL / 超时 / 并发也必须是平面级参数——只要手动批能自带这三项，它和后台探测就仍是两种测量，合流依然命中不了。故 `latency_test_url`、`latency_test_timeout_ms`、`latency_test_concurrency` 与 `latency_unified_delay` 一并退役，只保留 `latency_persistent_reuse`（改为平面级开关，同时作用于后台探测与手动批）。

三点 supporting 判断：① 探测 URL 并非失去入口，`group_configs["auto"].url` 一直喂 `ProbeConfig.url`，面板上那个字段的副标题「与探测面健康检测的探测端点」本来就是错的（它只作用于手动批）；② `latency_test_timeout_ms` 默认 5000，而探测面按实测调优为 8000（注释明写「5000ms 会把大量慢但可用的节点判死」）——保留这个旋钮等于保留一个把节点测死的入口；③ `latency_test_concurrency` 默认 20 若接进平面会把后台并发从 64 降到 20，全量扫描慢 3 倍。`AppSettings` 未标 `deny_unknown_fields`，存量 settings.json 里的这四个键被静默忽略（已加钉子测试）。
- 回灌：测量成功后由**同一处**写 ProbeTable（`record_success`）+ stats.db，取代 speedtest.rs:252-273 那段只在旧路径生效的回灌。
- 取消沿用 `LATENCY_CANCELLED` 原子标志，检查点：入队前、取到信号量后、每个节点测量前。
- `current_index` 继续由后端发**绝对值**（现状 `current_index.min(total)`），合流命中的节点同样推进计数——前端零改动。这条要在实现时实测确认前端是取绝对值而非自增。
- **不做新鲜度跳过。** plan R §2.4 的 30s 窗口与 Active 60s / Standby 120s（scheduler.rs:86-90）不匹配：绝大多数节点超窗，跳过几乎不生效；窗口调大则用户点「测延迟」看到 2 分钟前的数字。真正的重复是「同时刻两链路测同一节点」，由 in-flight 合流解决，不需要缓存。

口径迁移影响：`stats.dat` 回填的历史样本是旧口径，但 `restore_from` 的宽限是 `fresh_ms × 10` = 20 分钟（scheduler.rs:281），升级后 20 分钟内自然换血。方案不需要额外处理，但发布说明要提一句「升级后前 20 分钟延迟数字可能混合新旧口径」。

#### 实现期发现：探测面把 502 节点记成健康（既有缺陷，已修）

合并两个测量函数时必须二选一：`probe_one` 不判状态码（注释理由：「不同节点对探测 URL 可能返回 204 也可能返回 3xx，判状态码会把可用节点误判为失败」），旧 unified 判 `is_success()`。取证结果**推翻了「不判状态码」**：

```text
16 节点真实订阅实测（2026-10-21）：11 个节点稳定返回 502 Bad Gateway
  加拿大1~10-测试-极速-全解锁  → 502
  美国-全解锁1-hy2-001         → 502
  美国-全解锁1-reality-001~005 → 204
```

502 是 sing-box 的 mixed 入站在**建不起出站会话**时的应答——节点这一跳根本没通，不是目标站点的问题。旧判据给这 11 个节点记 `record_success` 并报出 126~5413ms 的延迟，等于把死节点喂进 `AutoSelector.best_of` 的候选池。这不是合并引入的，探测面一直如此；只是手动批此前用 `is_success()` 判对了，两边不一致。

**采用判据：只把 5xx 当失败（`FailureClass::Unreachable`，快速退避、不立即重试），2xx/3xx/4xx 视为可达。** 保留 `probe_one` 不误杀重定向节点的既有结论（4xx 说明请求确实被送到了源站），同时堵住 502 假阳性。预热就 5xx 时不再测第二次，死节点只花一个 timeout。

修复后重跑对照：新旧两条路径的**成功集合完全一致**（5/5，502 节点双方都判失败）；数值离散由网络抖动主导（同一节点旧值两次实测 5067 → 2625ms），无系统性偏移。样本仅 5 组、延迟量级 1~5s，不足以检出小幅系统偏差——这是本条取证的已知局限。

**预期用户可见变化**：候选池会缩小（502 节点正确地退出），延迟列表里此前显示具体毫秒数的一批节点会变成失败。这是修 bug，不是回归。

### Phase 2 — 解锁收编
- 批量与单点解锁改经轻平面 `resolve_port(tag)` 取端口。**注意端口映射方式变化**：现状解锁是按「批内有效节点序号」位置映射（`base + port_seq`，unlock_check.rs:198-209，无效节点不推进序号），轻平面是按**全量节点枚举序**映射（scheduler.rs:259-262）。必须改为按 tag 查表，不能沿用位置算式。
- 解锁信号量独立于延迟（2-8，比现状 clamp 上限 16 更保守，见 §7 R1）。
- **解锁批全程 `set_suspended(true)`**（复用 speedtest.rs:611-618 的既有机制），结束/失败/取消都必须恢复。理由见 §7 R1。同时补上 selector 轮换降级路径缺失的挂起（§2 修正 4）。
- 降级路径（池外节点，unlock_check.rs:251-277）保持 selector 轮换，但加**单许可信号量**：两个轮换绝不并发（轮换会改用户真实出口）。
- 去掉整批锁与自拉 test-core。解锁结果继续写 stats.db（`add_unlock_records_batch`），UI「缓存于 X 前」读 `get_latest_unlock_per_node` 的既有时间戳。

**实现期调整（与上文原稿的偏差）**

- **并发上限留在命令层，没进平面。** 原稿说「解锁信号量独立于延迟（2-8）」。实际：`UnlockCheckScheduler` 只有取消通道、没有定时器，**解锁只有命令层一个消费者**，把预算放进平面反而要运行期改信号量容量。同时原稿的 2-8 会静默覆盖用户已持久化的 `unlock_test_concurrency`（clamp 2-16）——不改用户设置更重要，故保留 2-16 并由其驱动批内并发。R1 的护栏因此只剩「挂起 selector」这一层，而那本来就是最有效的一层。
- **挂起范围扩到整批（主路径 + 降级路径），单一入口单一出口。** 降级路径原本漏挂起（§2 修正 4），现在补上；主路径挂起是为了挡住「平面噪声 → best_of 切换用户出口」这个不可逆动作。代价：**解锁批期间（389 节点 / 并发 8 ≈ 2-3 分钟）没有自动故障转移与守卫**——与吞吐批已有的 20-40 分钟挂起同性质、时长更短。若要收窄需要给 selector 增加「只挡切换、不挡守卫」的第二面标志，本次未做。
- **新增 `rotation_lock()` 单许可互斥**：批量降级与单点降级都会临时改用户真实出口，两个轮换并发会互相踩出口、且各自的「还原原选择」互相覆盖（最后还原的那个赢，用户可能被留在被测节点上）。
- **修掉一个历史缺陷**：`check_single_via_selector` 原先用 `check_current_exit(...).await?` 上抛错误，`restored` 随作用域析构，**检测一旦失败用户就被留在被测节点上**。改为先还原再返回。
- UI 时间显示落地为 `formatTimeAgo`（纯函数 + 8 条 vitest），挂在解锁徽章 tooltip 上（「检测于 5 分钟前」，>30 天给绝对日期）。
- 取证：轻平面钉死端口 40050-40054 上实测解锁全链路（跟随重定向的 HTTPS + ip-api）通过，5 个健康节点均返回真实结果（ChatGPT=Yes / Claude=Yes / US / 198.23.130.221 / HostPapa）；11 个 502 死节点如预期跳过。

### Phase 3 — 吞吐收编（重平面 + 串行 worker）+ 删除全局锁 ✅ 已落地

**实现期调整（与下文原稿的偏差）**

- **没有做「优先级队列」。** 原稿写「两级优先级队列（P0 交互单点 / P1 用户批量）」。实际用
  一把时隙锁 + **按并发块获取/释放** 就够了：批量每测完一块（默认 1 个节点）就放手，
  后来的单点排在当前块之后而非整批之后——实测互斥排队 300ms 量级，而不是 20-40 分钟。
  批次本身 `run_batch` 开头就 `self.cancel()` 掉上一轮，同时最多只有一个批量，
  优先级队列没有第二个竞争者可排。**新增组件从 `speedtest/worker.rs` 缩成 `speedtest/plane.rs`
  一个结构**，没有队列、没有 batch_id、没有任务状态机。
- **并发块而非逐节点**：逐节点取放锁会把用户显式设置的 `speedtest_test_concurrency`
  2-4 路并发静默降级成串行。按块（块大小 = concurrency）既保留该设置又保证互斥。
- **锁序固定为 `rotation_lock` → 重平面时隙**，吞吐降级与解锁降级两处代码同序，
  不构成环形等待。单点主路径只取时隙、不取轮换锁，因此不存在反向路径。
- **`rotation_lock` 提到 `core/egress_rotation.rs`** 成为吞吐/解锁共用的一个许可
  （原先只 unlock 模块内私有；两条降级路径改的是同一个用户出口，必须互斥）。
- **新增 `HEAVY_PLANE_MAX_NODES = 2000` 容量护栏**：原实现按 480/批拉进程，等价于
  有软上限；改成常驻单实例装全池后需要显式上界，否则畸形大订阅会一次占住上万个
  监听 socket。超界直接报错走降级。
- 用户设置的 `settings.test_core_port_base` 变更时先 stop 再起
  （`ensure_running` 指纹命中会直接复用旧实例、不看新基址，否则新设置静默失效）。

### 原稿（保留备查）
- 新增 `speedtest/worker.rs`：单 worker、严格串行、两级优先级队列（P0 交互单点 / P1 用户批量）、`batch_id` 聚合取消。
- 重平面节点集 = 当前订阅有效节点，指纹命中即复用实例（同探测面机制），**空闲 5 分钟回收**（避免为一次单点测速常驻 389 入站）。
- 单点吞吐与批量吞吐都进同一 worker → 天然互斥，`42040` 段与 `single_node_port_base()`（test_core.rs:51-59）一并删除。
- 单点降级路径（speedtest.rs:683-734，selector 轮换 + 主实例 mixed 端口）**同样进 worker 队列**：它抢的是用户真实带宽，若绕过 worker 就会出现「批量吞吐 + 单点降级」同时压用户出口，两个数字一起失真，且期间 `set_probe_suspended(true)` 把守卫和选点全挂起——用户断网都发现不了。这是 plan R §2.5「42040 保留给降级」留下的洞。
- **此时重段只剩吞吐一个住户，删除 `TEST_CORE_GLOBAL_LOCK`** 及 `acquire_global_lock` / `try_acquire_global_lock` / `acquire_global_lock_with_feedback` 三个函数与其测试（test_core.rs:65-118, :932-958），以及 6 处调用点。互斥由「单 worker + 段内漂移边界（P0-1）+ 早期 pid 登记（P0-2）」共同保证。
- 排队反馈改为 worker 队列的「前面还有 N 个任务」，比「等待其他批量任务让出测试内核」更准确。

### Phase 4 — 回归 + 文档
- §6 测试矩阵；docs/ 根因报告聚焦两件事：**为什么整批持锁必然伪串行**、**为什么延迟必须单口径**（否则 UI 排名与选点排名永久分裂）。

## 6. 回归测试矩阵（落地后覆盖情况）

| 用例 | 断言 | 覆盖 |
|------|------|------|
| 漂移不越段 | 吞吐段起始端口被占 → 候选基址 + count 恒 ≤ 段上界，绝不落入 42040（钉住 P0-1） | ✅ `drift_ceiling_never_crosses_into_next_segment` + `probe_plane_capacity_stops_at_throughput_segment` |
| 解锁与吞吐可并行 | 解锁批（轻平面）与吞吐批（重平面）同时在飞 → 两者都完成、轻平面不被重平面时隙挡住 | ✅ `tests/dual_plane_acceptance.rs`（**架构验收**）：延迟+解锁在 5.91s 完成，**此刻吞吐任务仍在运行**；端口段实测轻 40050..40051 / 重 41040..41041 不重叠；吞吐自身测出非零（下载 0.01 / 上传 0.18 Mbps）。判据不用耗时阈值——解锁本身就要几秒，任何「几秒」线都是拍出来的；「结果到手时对方还在跑」是无阈值的事实 |
| 启动窗口不被误杀 | A 段实例处于「已 spawn 未就绪」状态时 B 段执行 spawn → A 的 pid 不被 reaper 回收（钉住 P0-2） | ❌ **不自动化**。在测试里跑 `reap_foreign_cores` 会按 `config_test_` 前缀杀掉**正在运行的应用**的测试内核——登记表是进程内静态的，测试进程看不到应用实例的 pid。这条只能靠 `spawn()` 内「登记在就绪等待之前」的代码顺序保证，两个失败分支都配了 `unregister_live_pid` |
| 平面重启单飞 | N 个并发任务同时发现平面死亡 → `ensure_running` 只触发一次重启 | ⚠️ **代码已实现（1s 冷却），无自动化用例**：需要一个可持续失败的 `resolve_binary_path`/端口预检才能进失败分支，注入代价高于价值 |
| 单点降级也串行 | 批量吞吐在飞 + 单点吞吐走 selector 降级 → 两者不同时压用户出口 | ⚠️ 互斥机制本身已测（`heavy_plane_serves_batch_and_single_serially` 第 2 段排队 300ms、`rotation_lock_is_exclusive`）；缺的只是「降级那行确实调用了 `plane.acquire()`」的接线断言，要伪造整个 Tauri 命令状态 |
| 指纹覆盖参数变更 | tag 集不变、server 地址变 → 指纹变化 → 探测面重启（钉住 P0-3） | ✅ `fingerprint_is_order_independent_and_change_sensitive`（断言已反转）+ `fingerprint_covers_param_change_inside_raw_json` + `fingerprint_is_stable_across_raw_json_key_order`（preserve_order 哨兵） |
| in-flight 合流 | 同一 node 并发 N 次延迟请求 → 底层测量恰好 1 次，N 个等待者拿到同一结果 | ✅ `concurrent_measure_node_coalesces_into_one_measurement`（8 并发 → 2 个 HTTP 请求）+ `coalescing_window_is_not_a_cache`（串行第二次必须重测） |
| 口径统一（**阻塞发布**） | 迁移前后同一批节点的延迟分布无系统性偏移 | ✅ 实测取证 + 结论写入根因报告；过程中发现并修掉 502 判据缺陷 |
| 状态判据 | 5xx 记失败且不测第二次；2xx/3xx/4xx 视为可达；失败带 FailureClass | ✅ `gateway_5xx_is_a_node_failure` + `non_5xx_status_is_still_reachable` + `failure_keeps_its_classification` |
| epoch 过期重试 | 任务持有 `(port, epoch)` 期间平面重建 → 识别过期 → 按新映射重试一次；世代未变时不得重试 | ✅ `stale_epoch_retries_once_on_the_new_mapping`（黑洞端口制造跨越重建的测量）+ `failure_without_epoch_change_is_not_retried` + `set_ports_advances_epoch_so_callers_can_detect_stale_mapping` |
| 解锁期间选点挂起 | 解锁批在飞时 `AutoSelector.run_once` 返回 `Hold`；批结束（含取消/失败）后恢复 | ✅ `suspended_selector_holds_and_touches_nothing` + `suspend_flag_defaults_off`（selector.rs 此前**完全没有**这两条覆盖）。「批结束必恢复」由单一入口/出口结构保证，未见断言 |
| 轮换不重叠 | 吞吐降级与解锁降级不得同时改用户出口 | ✅ `rotation_lock_is_exclusive`（两路降级现共用 `core/egress_rotation` 一个许可） |
| 吞吐时隙互斥 | 时隙被占用时第二个请求必须排队 | ✅ `heavy_plane_serves_batch_and_single_serially` 第 2 段（实测排队 300ms，`#[ignore]` 需二进制）；`oversized_pool_is_rejected_before_spawning` 钉容量护栏 |
| 整批取消 | 批任务取消 → 未开始任务作废、在飞任务自然收尾、终止哨兵事件必达 | ✅ 部分：`unlock_one_drops_queued_work_when_cancelled`、`measure_node_returns_none_for_unmapped_node`。哨兵必达沿用既有前端用例（vitest `batch-task-progress`） |
| 手选保护不回归 | 吞吐/解锁轮换期间 `set_probe_suspended` 生效、结束后恢复 | ✅ selector 30+ 既有测试全绿 |
| 守卫独立 | 守卫仍走主实例 `/delay` 并写 `record_observed`，不进任何平面 | ✅ guard 未被改动，其既有用例全绿 |
| 重平面端到端 | 端口落在吞吐段、健康节点测出非零吞吐、stop 后映射清空 | ✅ `heavy_plane_serves_batch_and_single_serially`（实测 41040-41051、非零 2/12） |
| 轻平面端到端 | 真实订阅拉起、按 tag 取端口、测出延迟分布 | ✅ `live_probe_plane_latency_distribution`（实测 p50 1104ms） |

### 三条未自动化覆盖项的处置

- **启动窗口不被误杀**：主动**不做**。在测试里调 `reap_foreign_cores` 会按
  `config_test_` 前缀杀掉正在运行的应用自己的测试内核——登记表是**进程内静态**
  的，测试进程看不到应用实例的 pid。写这个测试的代价是让 `cargo test --ignored`
  变成一件会破坏用户环境的事，不可接受。改由代码顺序保证（登记在就绪等待之前，
  两个失败分支各配 `unregister_live_pid`）。
- **平面重启单飞**：冷却已实现，但要触发它需要注入一个持续失败的
  `resolve_binary_path` 或占满 12 个候选段，构造成本高于这条 6 行守卫的价值。
- **单点降级也串行**：互斥机制与轮换锁都已各自有测试，缺的仅是降级那一行的
  接线断言，要伪造整个 Tauri 命令状态。手工验证路径：批量测速跑起来后立刻
  点一个池外节点单点测速，观察两者是否串行推进。

### 6.1 评审后的更正（2026-10-22）

上表有三行**当时写得太满**，代码评审（三个审计方向 + 逐条回代码复核）之后已修复，
记录如下以免下一轮又照表相信：

- **「epoch 过期重试 ✅」只覆盖延迟一条链路**。解锁批、单点解锁、批量吞吐、
  单点吞吐四处都把 `_epoch` 丢弃——平面在测量期间重建就被记成「三服务全 Failed」
  或「0 bps」并落库。现判据合成一处 `PlanePorts::with_fresh_port`，四条链路都走它。
- **「单点降级也串行 ⚠️」的根因判错了**。不是"缺接线断言、要伪造 Tauri 状态"，
  而是接口给了忘记持锁的自由：现在单点只能经 `measure_in_slot` 测量，时隙由平面
  持有、端口在时隙**内部**解析，`resolve` 早于排队的洞一并消掉；用例
  `measure_in_slot_queues_and_resolves_inside_the_slot` 不需要二进制就能跑。
- **表里完全没有「tag↔端口错位」这一行**，而它是最严重的一个：端口按 `nodes`
  下标分配，`node_fingerprint` 却顺序无关，且漂移判据只看首节点端口。两类分叉
  都不报错，只是数字来自别的节点。§4 Phase 0 当时把「指纹纳入连接参数」当作
  完备加固，**漏了顺序这一维**——见 CHANGELOG「代码评审修复」段。

另有两处本轮刻意没做：`rotate → measure → restore` 只合并了「还原」那半
（三处的「切过去」作用域不同，合并要把进度与取消语义一起搬进去）；批量派发的
窗口/取消优先逻辑仍无直测（判据在需要 `AppHandle` 的命令层里）。都记在
TASK.md 的 TD-14 / TD-15。

## 7. 风险与取舍

**R1 — 解锁流量进轻平面会污染驱动选点的延迟样本。** 噪声不止于「同节点」：探测面是单个 sing-box 进程扛全量入站，解锁的跟随重定向 HTTPS + body 读取抢的是该进程的 CPU 与事件循环，会让**其他节点**的样本一起虚高。而这些样本正是 `AutoSelector.best_of` 的输入（[selector.rs:388-403](../src-tauri/src/probe/selector.rs)）——噪声会直接驱动用户真实出口切换。

护栏（三层，都在 Phase 3 落地）：① 解锁信号量压到 2-8（低于现状 clamp 上限 16）；② **解锁批全程挂起 selector 切换**——选点器是唯一会对延迟样本做不可逆动作（改用户出口）的消费者，挂起它就把噪声的影响面限制在「UI 显示的数字偏高」；③ 守卫免疫（走主实例），故障转移能力不受影响。plan R §5.1 给的理由「延迟决策从来不是单样本驱动」只覆盖守卫，不覆盖选点器。

> **2026-10-22 评审后的两处更正**：
> ① 被实施时砍掉了（不动用户设置的 clamp 2-16 更重要），砍掉之后 ② 也**并不
> 完备**——挂起只挡住「批内」的切换，批一结束下一轮就会拿批内污染的排名做不可逆
> 动作。补法：最后一个挂起持有者 drop 时标记「刚解除」，下一次 `run_once` 直接
> Hold 并把驻留期（300s > 新鲜窗口 120s）重新上弦，等全池用干净数据重探一轮；
> 故障转移不受影响。并发叠加则改由「每个解锁任务除了批内许可，还要取探测面的
> 进程预算」来挡，两条许可顺序固定（批内 → 进程），既不叠 80 路并发也不动用户设置。
> ③ 的"守卫免疫"在 TD-05 拆两级之后才真正成立（主路径只 `Switching`，守卫继续跑）。

**R2 — 退役 ClashAPI 延迟模式会移除一个用户可见设置。** `latency_unified_delay` 默认 true 且已被强制迁移，实际用户极少。保留它的代价是延迟永久双口径、合流永久失效、UI 排名与选点排名永久分裂。**取舍：移除。** 「测用户真实路径的延迟」这个需求由守卫的 `record_observed`（主实例实测，[table.rs:521-533](../src-tauri/src/probe/table.rs)）继续满足，且它只针对当前选中节点，不会全表混口径。

**R3 — 轻平面从后台组件升格为用户交互关键路径。** 它死亡时今天用户无感（1s tick 自愈），Phase 1 之后会导致在飞的延迟/解锁批失败。缓解：epoch 过期识别 + 重试一次 + 降级（延迟无降级可言，直接报错并提示；解锁走 selector 轮换）。重启单飞与 1s 冷却防止连环重启风暴。

**R4 — ProbeTable 仍有两种口径共存。** 探测面 `record_success` 与守卫 `record_observed`。这是**有意保留**的：守卫测的是主实例（用户真实路径），注释已声明其更权威。`stable_rtt` 的 32 窗口中位数（≥4 样本生效，[table.rs:441](../src-tauri/src/probe/table.rs) / :615）对单个异口径样本免疫，且守卫只写当前选中节点一个，混入范围有界。不给样本加 basis 列——那是一次表结构迁移，收益不抵成本。

**R5 — 迁移期不留双轨开关。** 每个 Phase 独立可回滚靠的是 git revert 而非运行时开关；四条链路各挂一个 settings 开关等于四处双轨代码 + 测试矩阵翻倍，是纯负债。**不设开关。**

## 8. 明确不做

- 守卫进任何平面（语义：测用户真实路径，必须主实例）。
- 吞吐并发化（数值失真，串行是特性）。
- 解锁/延迟 TTL 缓存层（D2：无后台解锁调度器，缓存无服务对象）。
- 延迟新鲜度跳过窗口（Phase 2：与探测节奏不匹配，收益不兑现）。
- 统一 orchestrator / 优先级感知的后台让路（D1：轻平面用信号量 FIFO 足够——手动批最长约 10-50s 收尾，后台探测最多延迟一个周期，`pin_active` 的 60s 节奏最多错过一次）。
- 跨会话持久化 in-flight 状态（重启即冷，ProbeTable/stats.db 已有持久层）。
- ProbeTable 加 basis 列（R4）。
