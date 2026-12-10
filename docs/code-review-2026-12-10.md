# 最近提交评审（2026-12-10）

- **评审对象**：`main` 分支最近 6 个提交（`8a1bd26` → `6e3f878`）
- **评审日期**：2026-12-10
- **评审视角**：代码层面（并发/锁序/生命周期/口径一致性/可测试性）＋ 业务层面（用户可感知的行为、误判成本、配置能否被内核加载）
- **结论**：6 个提交的方向与根因判断**都成立**，实测证据与修复手段对得上（尤其吞吐并发、同服务器打散、DNS 备用腿异构三项）；发现 **2 处真缺陷**（取消信号被吞、远端 DoH 可打崩整份配置）、**3 处口径/守卫缺口**、**1 处平台相关的坏测试**，均已在本次修复并补测。另有 3 项建议保持观察（见第 4 节）。

---

## 1. 提交评定

| 提交 | 主题 | 代码层面 | 业务层面 |
|---|---|---|---|
| `8a1bd26` | 节点列表键级更新 / 视口渲染 / 后台动画 | ✅ 成立：`latencyMap`、`throughputMap` 按键赋值、`Set` 不再整表重建，Vue 属性级依赖成立；`content-visibility` 从 `display:contents` 插槽移到卡片根是正确的修正 | ✅ 300+ 节点批量测延迟的卡顿与内存尖峰这是主因，收益直接 |
| `cbc51d7` | Vue 3.6 RC + Vapor Mode | ⚠️ 可接受但有代价：见 2.5 | ⚠️ 属"提前上车"，需要冒烟（见第 4 节） |
| `c8cc353` | 吞吐并发流预算 / 源散列 / 队尾补测 | ✅ 根因判断正确（节点并发 × 流数 = 同时建连数）；❗队尾补测存在取消失效（已修） | ✅ "并发 4 大面积失败、改 1 全通"的现场症状被真正解释 |
| `4518a87` | `core::diversify` 同服务器打散 | ✅ 算法正确、确定性、退化安全；⚠️ 文档把保证写强了（已修） | ✅ 订阅内同地区节点常共用同台中转，顺序切块等于自己打自己 |
| `4b0bebd` | unlock 计时埋点 + DNS scheme/备用腿 | ✅ bootstrap 侧 scheme→type 映射正确；❗远端 DoH 未同步（已修） | ✅ 223/1.12 后端同源的实测观察很关键；备用腿换裸 UDP + 换厂商是对症 |
| `6e3f878` | CHANGELOG / ignore | ✅ | ✅ |

---

## 2. 发现的问题（均已修复，含回归用例）

### 2.1 【真缺陷】队尾补测吞掉取消信号

`src-tauri/src/speedtest/scheduler.rs`（`c8cc353` 引入）

取消走 `tokio::sync::mpsc`，**消息是一次性消耗品**。旧实现里三层嵌套各自探测：

```rust
for chunk in chunks {            if rx.try_recv().is_ok() { ... } }   // 块循环
  while join_next {              if rx.try_recv().is_ok() { ... } }   // 块内结果
for chunk in retry_chunks {      if rx.try_recv().is_ok() { break } } // 队尾补测
     select! { _ = rx.recv() => break, ... }
```

块循环把消息取走后，补测循环再 `try_recv` 只能得到 `Empty`，于是**用户点了取消，补测队列仍会以 2 并发 × 3s 跑完整批 0 读数节点**。358 节点量级下这是分钟级拖延；而补测的语义恰恰是"用户等不及想看结果"的场景。

修复：统一闩锁 `poll_cancel(rx, &mut cancelled)` ——`try_recv` / `recv` 只负责置标志，所有层级只读标志；内层 `break` 后补外层退出判定。回归用例 `cancel_latch_keeps_cancelled_after_message_is_consumed`。

### 2.2 【真缺陷】远端 DoH 误填 scheme 会打崩整份配置

`src/views/panels/DnsPanel.vue` + `src-tauri/src/core/config_builder.rs`（`4b0bebd` 引入）

同一提交把 `normalizeDohInput` 的提示统一改成"可用 `udp://` 等前缀指定承载"，但该函数同时服务**远端 DoH** 字段，而后端 `canonical_remote_doh_server_value` 固定 `"type": "https"` 并把 host 原样写进 `server`：

```
用户填 udp://119.29.29.29 → server: "udp:"（旧 normalize 只看 https:// http://）
→ sing-box DNS server 非法 → 内核拒载整份 config.json → 代理起不来
```

即"前端放行 + 后端不认"的典型口径漂移，代价是应用不可用。

修复：
- 前端承载白名单按用途区分（`bootstrap`: `udp`/`tcp`/`https`；`remote`: 仅 `https`），文案同步；
- 后端 `normalize_doh_host` 用 `split_dns_scheme` 兜底剥离任意 scheme（最坏退化为 https host，不再产生非法 `server`）；
- `split_dns_scheme` 不再要求 host 非空，`udp://` 这类残缺值回退默认而不是变成 `server: "udp://"`；
- 地址规整逻辑收敛到 `src/utils/dns-address.ts` + 单测（6 例），与后端同口径。

### 2.3 【口径缺口】"0 读数不落库/不推权重"被判了四处

`c8cc353` 把主路径的落库加上了 `download>0 || upload>0` 守卫，注释写着"与 selector 路径、单点命令 `record_valid_throughput` 同口径"——但实现是**复制**了判定与副作用（`on_throughput_measured` + `persist_one`），连同补测路径一共 4 份。这类判据一旦漂移，症状是"某个入口的失败节点被记成 0 bps 并占据『按速度』排序"，很难在事后定位。

修复：收敛为 `speedtest::{is_valid_throughput, record_valid_result}`，主路径/补测/selector 降级/单点命令复用；单点命令 `await` 写库任务，保持"命令返回时记录已在库"的时序（批量路径不等 fsync）。

### 2.4 【可测试性/守卫】流预算与打散保证没有被测住

- `batch_streams = (8 / concurrency).clamp(2, 4)` 嵌在 `run_batch` 里，无单测。抽出纯函数 `batch_download_streams` + 预算常量，用例覆盖 1/2/3/4/32 并断言"并发 × 流数 ≤ 预算"。
- `diversify` 的文档写着"只要不同 server 数 ≥ w，窗口内即两两不同"，这**不成立**：组大小不均时（A×1、B×1、C×5），组耗尽后同组节点必然相邻。已改准确定性表述，并加 `uneven_groups_spread_until_exhausted` 把真实行为钉住（防止后来者按错误注释优化）。

### 2.5 【平台相关】一个长期红的测试

`commands::subscription::tests::test_read_local_subscription_file_security` 在 Windows 上必红：`/nonexistent/...` 不带盘符，`Path::is_absolute()` 判为相对路径，断言死在"缺少绝对路径"分支而非"不存在"分支。已按平台构造路径，`cargo test` 在 Windows 恢复全绿。

### 2.6 【代码卫生】`void ref` 反模式

`cbc51d7` 为过 `noUnusedLocals`，给 `listRef` / `canvasContainerRef` / `textareaRef` 加了 `useTemplateRef` + `void x;`。这三个 ref 在脚本与模板中**都没有消费者**（真正需要元素的是 LogConsole 的 `logViewer`，由 hook 读取滚动），属于死代码。已删除 ref 与 `void`；`logViewer` 的 `void` 保留（它确实是模板锚点）。

---

## 3. 本次改动清单

| 文件 | 改动 |
|---|---|
| `src-tauri/src/speedtest/mod.rs` | 新增 `is_valid_throughput` / `record_valid_result`（判据+落库+探测权重单一实现）+ 2 例单测 |
| `src-tauri/src/speedtest/scheduler.rs` | 取消闩锁 `poll_cancel` 贯穿块/结果/补测三层；补测内层取消后退出外层；`batch_download_streams` 抽函数；落库改走共享实现；删除 `persist_one`；3 例单测 |
| `src-tauri/src/speedtest/throughput.rs` | `source_start_index` 补充"可为分散用途、不作持久化键"的说明 |
| `src-tauri/src/commands/speedtest.rs` | `record_valid_throughput` 委托共享实现并 `await` 写库 |
| `src-tauri/src/core/config_builder.rs` | `normalize_doh_host` 剥离任意 scheme；`split_dns_scheme` 允许空 host；注释同步新默认值 |
| `src-tauri/src/core/diversify.rs` | 修正"窗口内两两不同"的前提条件；新增组大小不均用例 |
| `src-tauri/src/core/test_core.rs` | 新增 `test_remote_doh_strips_any_scheme_prefix`（5 种输入 + detour 保持） |
| `src-tauri/src/commands/settings.rs` | 新增 DNS 备用腿迁移用例（只改旧默认值，用户自定义不动、标记必置位） |
| `src-tauri/src/commands/subscription.rs` | 修复 Windows 下恒红的本地订阅用例 |
| `src/utils/dns-address.ts`（新） | 地址规整与承载白名单（与后端同口径） |
| `tests/unit/dns-address.test.ts`（新） | 6 例：白名单、path 剥离、空 host、明文拒绝、同址判重、空串回退 |
| `src/views/panels/DnsPanel.vue` | 远端只收 https 且文案说清；备用解析器被拒时回滚输入框；复用工具函数 |
| `src/types/index.ts` | bootstrap 字段注释同步白名单 |
| `CommandPalette.vue` / `TopologyCanvas.vue` / `ConfigEditorModal.vue` | 删除死 ref 与 `void` 反模式 |
| `CHANGELOG.md` | 补 Unreleased 条目；修正打散算法的保证表述 |

---

## 4. 建议保持观察（本次未改）

1. **Vapor Mode 缺冒烟覆盖**：单测跑的是 vdom 编译（`features: { vapor: mode !== "test" }`），而线上跑 vapor 编译，`vue-tsc` 的 `vueCompilerOptions.vapor` 又是第三种视角。`<RouterView>` + `<Transition mode="out-in">` + `<KeepAlive :max="8">` 这套组合只在真机路径上走一遍，建议发版前手动过一遍路由切换/转场/组件重挂载，并关注 `useFluidWave` 的 `onActivated/onDeactivated` 在新运行时的触发时机。
2. **上传并发未计入流预算**：预算只约束下载流（`并发 × 下载流 ≤ 8`）；`speedtest_include_upload` + `parallel_updown` 打开时，每节点另有 3 路上传 worker，总并发会超过预算口径。若日后仍观察到并发场景上传超时，应把上传 worker 数一并纳入预算。
3. **打散只按 `server` 域名**：泛解析随机前缀解析到同一 IP 的订阅分不开（模块注释已声明）。若后续出现"打散后仍整块失败"，按解析 IP 分组的收益才值得投入。
4. **`legacy-peer-deps=true` 是全局开关**：它会让**所有** peer 冲突静默通过，而不只是 vue 3.6 RC 的那些。建议 Vue 3.6 stable 落地后立刻删掉，或改用 `overrides` 精准放开。

---

## 5. 验证

| 项目 | 命令 | 结果 |
|---|---|---|
| Rust 单测 | `cargo test -p auroweave --lib` | **449 passed / 0 failed / 5 ignored**（本次前为 447 passed + 1 failed） |
| 前端单测 | `npx vitest run` | 18 files / **97 passed**（新增 6 例） |
| 类型检查 | `npx vue-tsc --noEmit` | exit 0 |
| 生产构建 | `npx vite build` | 成功（Vapor 编译） |
| Lint | `npx eslint` | 环境缺 `vue-eslint-parser`（`legacy-peer-deps` 安装遗留），未能执行，与本次改动无关 |

> 说明：本机 Git Bash 环境的 PATH 把 `/usr/bin/link.exe`（coreutils）排在 MSVC `link.exe` 之前，且缺 Windows SDK 的 `LIB`，因此 `cargo test` 必须经 `vcvars64.bat` 初始化环境后才能链接，否则报 `missing operand` / `LNK1181: 无法打开输入文件 wininet.lib`。这属于环境问题，不是仓库问题。
