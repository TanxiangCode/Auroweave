# 根因分析：PROXY 组内手选节点后被自动切回 auto

- 日期：2026-10-19（排查） / 修复同日
- 影响版本：v0.9.2
- 日志证据：`~/Library/Logs/com.auroweave.app/Auroweave_2026-10-19_12-44-54.log`

## 现象

代理节点页面手动在 PROXY 组内选择某个节点后，隔一会儿（约 1 分钟量级）选择
被自动改回 `auto`，反复手选反复被切回。

## 根因链（三级，全部有日志实证）

### 1. 直接原因：守卫把顶层 PROXY 组切回 auto，且不尊重用户手选

健康守卫（`ActiveHealthGuard`）每 1s 解析用户**真实生效链路**
（`proxy` → 地区组/auto → 叶子）并实测叶子延迟。叶子连续 2 次探测失败
（或 30s 窗口失败率 ≥40%）即触发 `failover()`：

- `guard.rs` 4c 分支：宿主组非被控组、地区组内又找不到健康成员时，执行
  `PUT /proxies/proxy → auto`（`guard.rs:select_node(root_group, selector_group)`）。
- 该分支**没有任何用户手选保护**——`proxy_select_node` 成功后
  `notify_user_selection` 只在 `group_tag == "auto"`（被控组）时记录 pin
  （`scheduler.rs` 旧实现），PROXY 组 / 地区组的手选不留任何痕迹。

于是「用户手选 X → 守卫探到 X 失败 → 顶层静默切回 auto」。前端 15s 轮询
`refreshGroups` 把 `now=auto` 同步进 UI，用户看到「跳回 auto」。

**今日日志实证**（`[guard] ... 顶层 proxy -> auto`，共 8 次）：

```
09:21:21 / 09:21:58 / 09:22:16 / 09:22:21 / 09:22:37 / 09:22:43 / 09:23:34
  [guard] proxy 无健康候选，顶层 proxy -> auto，交由优选接管（连续 2 次探测失败）
09:30:41
  [guard] SG-auto 无健康候选，顶层 proxy -> auto，交由优选接管（连续 2 次探测失败）
```

### 2. 为什么守卫总是「找不到健康候选」而落到 4c：探测表陈旧化

守卫 4b 从探测表（`ProbeTable`）找地区组内的健康成员，AutoSelector 从
探测表与被控组取交集选点。今天 12:44 之前起，两者同时失效：

```
[selector] Hold：可选集为空（探测成员 67 与内核组成员 260 无交集）   ← 全天持续
```

探测表只有 **67 个节点**，而内核 auto 组有 **260 个**（SKYLUMO 加速器，
262 节点过滤后 260），且**交集为空**。

**发臭起点（09:25 实录）**：用户把 SKYLUMO 从备用态激活为活跃订阅 →

```
09:24:57  [subscription] 刷新订阅: 4cdbb80d-…（SKYLUMO，备用态，仅更新缓存）
09:25:08  [test-core] 测试内核已停止并回收
09:25:08  [subscription] ClashAPI 已就绪 / 已将节点集交由探测面
09:25:09  [subscription] 探测面刷新失败（不影响代理可用性）:
           sing-box 进程错误: 测试端口自 40040 起连续 12 段均不可用，
           末次不可用端口 40046 (Address already in use)
09:25:10+ [probe] 常驻内核自愈重启失败（本轮探测照旧，下轮重试）: 同上
           （直至 10:51:23 共 69 次，冲突端口 40046→40063→40067 不断漂移）
```

`refresh()` 的顺序是 `ensure_running()` → `reset_to()`：拉起常驻测试
内核失败 → 整个刷新在 `reset_to` **之前**中止 → 节点表永远停留在旧订阅
的 67 个节点。内核配置却已重建为 260 节点。从此：

- AutoSelector：`可选集 = 探测成员(67) ∩ 内核 auto 组成员(260) = ∅` → 永久 Hold；
- 守卫 4b：从陈旧表里找不到当前地区组的健康成员 → 必然落到 4c；
- 日志里「交由优选接管」是空话——优选整场静默失效。

### 3. 为什么 40040 段冲突后无法自愈：探测面只有一个候选段

`test_core.rs::spawn` 的端口预检以 1000 为步长扫描候选基址，但探测面
被约束 `candidate >= 41040(吞吐段)` 即 break——实际只有 40040 一个候选。
40040 段被占用（残留监听者/上一实例端口未释放）时无处可漂移，每次刷新
必然失败，节点表永久陈旧。

## 修复内容（src-tauri，3 个文件）

### A. 手选保护泛化到所有分组（对治根因 1）

- `probe/selector.rs`：`user_pin: Option<(String, i64)>` →
  `user_pins: HashMap<group_tag, (node_tag, at)>`；`notify_user_selection`
  接收 `group_tag`，任意组的手选都记录；新增 `is_pinned(group, node, now)`。
  auto 组的 `last_switch_at/last_current` 语义保持不变（仅被控组写入）。
- `probe/scheduler.rs`：`notify_user_selection` 不再限定 auto，透传任意组；
  新增 `is_user_pinned` 查询。
- `probe/guard.rs`：
  - 4c（顶层回退 auto）前查询 `is_pinned(root_group, root_now)`，驻留窗口
    （hold_ms，默认 5min）内**禁止**静默重指顶层，返回
    `GuardOutcome::UserPinned` 并 WARN 留痕；
  - 4b（地区组内切换）前查询 `is_pinned(host, leaf)`：仅间歇性失败
    （窗口失败率判据）不得覆盖手选；连续失败（确认死亡）放行，但切换不
    离开用户选择的组；
  - `run_once` 失败分支区分 `confirmed_dead`（连续失败）与窗口判据，传入
    `failover`；
  - 新增纯函数 `root_group_now(path)` / `switch_exempt_by_pin(...)` 便于单测。

### B. 探测面端口段漂移 + 端口映射修正（对治根因 2/3）

- `core/test_core.rs`：探测面候选段步长由固定 1000 改为
  `max(TEST_CORE_BATCH_SIZE, count)`（按本批宽度排布，段间天然不重叠），
  并新增上界 `candidate + count <= 吞吐段起点`（同时修复了旧实现允许
  探测面越过 41040 与吞吐段重叠的潜在缺陷）。262 节点时候选从 1 个
  （40040）扩展到 4 个（40040/40302/40564/40826）。
- `probe/scheduler.rs`：
  - `refresh()` 端口映射由硬编码 `PROBE_PLANE_PORT_BASE + i` 改为
    `ensure_running()` 返回的**实际基址 + i**（旧实现一旦漂移即全部探测
    打到死端口）；
  - 自愈重启（`run_once`）发现基址漂移时按同序重建 `port_of` 并 WARN 留痕。

## 验证

- `cargo check --lib` 通过；
- `cargo test --lib`：**262 passed / 0 failed**；
- 新增回归测试：
  - `selector::pin_is_scoped_to_group_and_node`（pin 按组按节点生效、过期失效）
  - `selector::pin_on_region_group_recorded_independently`（多组 pin 互不干扰）
  - `selector::manual_selection_on_auto_still_arms_last_switch`（auto 语义不回退）
  - `guard::root_group_now_*`（顶层当前选择推导）
  - `guard::intermittent_failure_never_overrides_user_pin`（间歇失败不越手选）

## 行为变化说明（对用户）

1. PROXY 组/地区组内手选的节点，5 分钟驻留窗口内不会再被守卫静默切回
   auto；窗口过后若节点仍确认死亡，才允许回退（给用户留出反应时间）。
2. 手选节点**确认死亡**（连续 2 次失败）时：地区组内转移到同组健康节点
   （保持地区意图）；顶层裸节点保持不动并告警，由用户决定下一步。
3. 订阅切换导致的探测面刷新若遇端口冲突，现在会漂移到空闲段并自动重建
   端口映射，优选/守卫不再因节点表陈旧而整场失效。

## 遗留事项 / 后续建议

1. 09:25 冲突时占据 40040 段的监听者身份未能事后确认（应用已退出）；
   建议在 `spawn` 失败路径补充 `lsof` 式的占用者信息输出，便于下次秒定位。
2. `subscription_refresh` 对探测面失败仅 WARN「不影响代理可用性」——实际
   会影响优选/守卫，建议升级为显式告警（前端 toast + 诊断页）。
3. 守卫 4c 的日志文案「交由优选接管」在优选失效时会误导排障，已在修复
   路径中区分；可考虑把 PipelineStatus 的 `managing_effective` 接到弹窗。
