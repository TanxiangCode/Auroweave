# Changelog

本文档遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.0.0/) 规范，
版本号遵循 [Semantic Versioning](https://semver.org/lang/zh-CN/)（0.x 阶段：
`0.y.0` = 功能/架构演进，`0.y.z` = 缺陷修复与调整）。

> **关于版本历史的说明（2026-09-27 补全）**
>
> 本仓库此前**从未打过 git tag**，且 `0.1.1` 之后的 202 个提交一直没有进入 CHANGELOG，
> 导致「manifest 版本号」长期停留在 `0.1.0`，而实际交付已远超该版本。
> 本次依据 `TASK.md` 的里程碑记录（M6~M14）、`plans/` 的模块计划，以及
> 全量 265 条提交的时间聚类，重建了 `0.2.0` ~ `0.7.0` 的版本边界，
> 并按各版本最后交付日期补打了 `v0.1.0` ~ `v0.7.0` 共 7 个 tag。
>
> 需要明确的是：**`0.2.0` ~ `0.7.0` 的版本号与 tag 是按提交聚类重建的
> "应有发布点"，并非历史上真实执行过的发版**（当时无 tag 可证）。
> 若你更希望按其他粒度切分，改标题后重打 tag 即可，
> 记得同步 `npm run version:set -- <x.y.z>`。
>
> 同时把版本号从 8 处收敛为 2 处真源（`package.json` 与 `Cargo.toml`
> 的 `[workspace.package]`），其余全部自动派生，详见 `CONTRIBUTING.md`。

---

## [Unreleased]

### Added
- **系统代理模式自动同步 GitHub Git 代理**：新增通用设置开关（默认开启），开启系统代理时自动配置 GitHub 专属 Git 代理并在关闭或异常恢复时自动撤销，保留用户手动配置的原值。
- **安全审计「全部切断」范围确认弹窗**：点击安全审计页「全部切断」时弹出范围确认框，支持在「仅切断当前筛选范围」与「切断全部活跃连接」之间按需选择。
- **WebSocket 长连接质量诊断与本机连接时间线**：在连通性检查页新增受控 WSS 诊断工具（支持本地回环协议自检、当前 vs 备选快速检查、90s/300s 静默与心跳双分支长连接检查、脱敏报告导出）及最近 30 分钟本机连接时间线（零公网流量，记录内核实例、换网、分组切换与连接清理事件），只做诊断归因、不自动切组且不污染通用选路统计。

### Fixed
- **自定义分组改名联动更新分流规则与失效提示**：重命名自定义分组时按稳定 `id` 自动同步更新 `custom-rules.json` 与 `app-rules.json` 中的 `custom-*` 出站引用并在重建 `config.json` 前生效（支持设置回滚）；出站选择器新增「已失效」告警状态与提示，避免规则指向不存在的分组或节点时静默失效。

## [0.13.0] - 2027-01-01

### 默认选路和故障恢复

- 远程订阅定时刷新时，若只有成批随机域名前缀变化且代理连接仍在传输，先将下载结果留在内存，等空闲或到达等待上限后应用。手动刷新和域名失效刷新不等待。
- 新安装使用两家 HTTPS 节点解析服务，自动模式只对不同的 HTTPS 上游启用并行。保留已有的明文备用地址，设置页可一键改用默认 HTTPS 备用。
- 节点入口双栈默认根据本机 IPv6 路由启用，保留原有布尔开关。全局优选默认自适应，根据近期有效样本逐渐计入首试失败和多次慢响应。分组默认继承全局策略。
- 紧急预检中，当至少两条候选路径明确失败，允许在同一时限内从本组递补，最多检查六个候选。控制接口失败不会触发递补。
- 连通性对比的直连请求禁用自动代理。检测结果只描述测试站点的出口，避免把出口 IP 相同误判为其他应用直连。

## [0.12.0] - 2027-01-01

### 连接质量与恢复

- 取消、未派发、映射变动和过期测量不再写入失败状态。分离轻量探测、主实例建连和 HTTPS 校验，按实际完成顺序更新。
- 主实例与两个测试实例统一节点解析。新增仅主、自动、主备并行及可选 TCP 入口双栈。默认仅对不同地址的双 HTTPS 上游启用并行。
- 内核启动前检查配置，接管前检查控制接口鉴权和 SOCKS5 握手。服务与本地启动共享检查，订阅回滚报告实际恢复结果。
- 按组并行预检并复核切换。紧急预检可提前返回，清理只处理切换前属于本组旧出口的连接。新安装默认保留健康长连接。
- 支持全局与自动分组独立选择交互、下载和实时会话排序。默认观察模式保留原有评分。记录首试校准误差与重试恢复数，换网或唤醒后优先复验当前节点和独立备用。

## [0.11.0] - 2026-12-28

### Added（自建 SRS 规则集、安全审计一键收录与双平台自动发布）

- **自建 `.srs` 规则集编译流水线与客户端 `rule_set` 支持**（`rulesets/src/*.json`、`scripts/build_rulesets.py`、`.github/workflows/build-rulesets.yml`、`src-tauri/src/core/config_builder.rs`、`src-tauri/src/commands/routing.rs`、`src-tauri/src/commands/subscription.rs`、`src/components/routing/`）：
  - 将 50 组预设规则统一收敛至仓库真源 `rulesets/src/*.json` 与 `rulesets/catalog.json`，**彻底删除前端写死的 329 条硬编码域名/IP**；提交变更或每日定时由 GitHub Actions 编译 `.srs` 与 `manifest.json` 推送到独立孤儿分支 `rulesets` 并刷新 jsDelivr CDN 缓存；
  - 双平台打包时自动编译最新 `.srs` 随安装包内置（`src-tauri/bundled-rulesets/` → `rulesets/`）；客户端首次启用预置规则集时自动从内置资源离线兜底初始化，联网后每 24 小时自动从远端更新；
  - 自定义分流规则新增 `rule_set` 类型，支持填写预置规则集短名（如 `gemini`、`openai`）或任意 `https://...srs` 链接，预设库弹窗全面切换为预置 SRS 一键/批量订阅。
- **安全审计卡片「一键收录域名到自定义规则组」**（`src/components/audit/SemanticRuleCard.vue`、`src/components/audit/QuickCaptureRuleModal.vue`、`src/views/AuditView/index.vue`）：
  - 为每条带真实域名的连接卡片新增「+ 收录」快捷入口，支持切换当前精准域名或提取主域名后缀（`extractParentDomain`），一键去重追加到已有自定义域名规则组或新建规则组，保存后自动重载内核生效。
- **GitHub Actions 双平台自动打包与发布**（`.github/workflows/release.yml`）：
  - 扩展发布工作流为 **macOS arm64 + Windows x64** 双平台并行构建，自动生成包含 `darwin-aarch64` 与 `windows-x86_64` 的统一 `latest.json` 并从 `CHANGELOG.md` 提取当期变更说明发布 GitHub Release；
  - macOS CI 构建强制采用 ad-hoc 签名（`APPLE_SIGNING_IDENTITY: "-"`），不依赖或嵌入任何个人 Apple 开发者证书或个人信息。
- **分流规则集 24 小时后台自动更新**（`src-tauri/src/commands/subscription.rs`）：
  - 应用层 `start_auto_update_scheduler` 新增内置 `geosite-cn.srs` / `geoip-cn.srs` 与自定义 `.srs` 的 24h 陈旧度巡检、原子下载与指数退避重试，更新后自动重建配置并刷新界面时间显示。
- **首页能量核心 3D WebGL 视觉升级**（`src/components/dashboard/EnergyCore.vue`、`src/views/DashboardView/index.vue`）：
  - 升级为 340px 多维声波光弦 WebGL 3D 动效，配等大上下行悬浮速率 HUD，并针对 Windows WebView2 / macOS WKWebView 补齐 `webglcontextlost` 自动重建与优雅降级，消除白块/哭脸占位。

### Fixed（稳定性、探测守卫与界面修复）

- **重平面批量测速期间死节点无法自动切换**（`src-tauri/src/core/probe/`、`src-tauri/src/core/speedtest/scheduler.rs`）：
  - 新增 `switching_suspend()` 守卫与 `run_emergency_failover()` 紧急故障转移，防止重平面批量测速挂起期间健康守卫被完全锁死在失效节点上。
- **Vue 3.6 Vapor + `<KeepAlive>` 首次挂载不触发 `onActivated` 导致页面空白**（`src/views/`）：
  - 补齐首挂激活初始化逻辑，修复首次切入分流/审计/节点等页面偶发空白问题。
- **Gemini 预设域名补齐与安全审计规则标签精简**（`src/utils/custom-rule-payload.ts`、`src/components/audit/SemanticRuleCard.vue`）：
  - Gemini 预设新增 `www.googleapis.com`；审计卡片规则徽章精简冗余 `=> route(...)` 并限制单行省略宽度。

### Changed（解锁检测引擎同步 2026-12 官方政策与上游判据）

- **Gemini 地区分级同步 2026-12 全球免费 Tasks 放开政策**（`src-tauri/src/core/unlock_check.rs`）：
  - Google 于 2026-12-02/03 将免费 Gemini Tasks 放开至全球 190+ 支持地区，原 6 国白名单（US/JP/KR/CA/AU/IN）切换为「封禁区（7 国 → No）+ Tasks 合规排除区（EEA 30 国 + UK + CH + NG，共 33 国 → Risky）+ 其余支持地区（含 SG/TW/HK/MO 等 → Yes）」；
  - 补齐 `viewer session` 转义引号匹配、封禁名单与 `edHLke` + `XgpeRd` 双正向标记矛盾时的 `Risky` 交叉验证，以及 `/sorry/` Bot 盾触发时联动 `policies.google.com` 核验出口是否落在封禁区。
- **ChatGPT iOS 客户端探测修复 403 误降级**（`src-tauri/src/core/unlock_check.rs`）：
  - 对齐 `sinspired/subs-check-pro`（2026-12-14 `b17ebb3`），识别 `ios.chat.openai.com/` 根路径返回的 `{"type":"dc","cf_details":"...request is not allowed. please try again later."}` 为预期正向信号（即使 HTTP 403 也不再误判为仅 Web 可用 `Risky`），并补齐移动端请求头及 `cookie_requirements` 的 HTTP 451 / 空体校验。
- **Claude / YouTube / Netflix / Disney+ / Copilot 判据全面加固**（`src-tauri/src/core/unlock_check.rs`）：
  - **Claude**：同步 Anthropic 2026-11-12 官方 Supported Regions 清单，清单外有效地区码（如 VE/XK）标为 `Risky`；`cdn-cgi/trace` 改为按行解析 `loc=` 避免子串误命中，并兼容 HTTP 451；
  - **YouTube Premium**：移除过宽的 `youtube premium` 产品名匹配以消除未开通页假阳性，仅认 `ad-free` / `spunlimited` 能力标记，并校验 `final_url` 域名与 `google.cn` / `/sorry/` 跳转；
  - **Netflix**：保留非自制剧（81280792）+ 自制剧（70143836）双探以区分全解锁与仅自制剧，叠加正文不可用文案（`Oh no!` 等）、片名关键字与 `/title/{id}` 落点校验消除 HTTP 200 假阳性；
  - **Disney+**：区分 HTTP 451 / 明确地理封锁文案（`No`）与无地理标记的普通 403 WAF 拦截（`Risky`），补齐 `Accept` / `Accept-Language` 请求头；
  - **Copilot**：改为 `/c/api/user` 优先探测（返回有效 `id` + 两位 `regionCode` 单请求直通 `Yes`），未直通时再回退主页并校验 Cloudflare 拦截页；通用 `BROWSER_UA` 升至 Chrome 131。

### Added（分流预设库与规则管理）

- **分流规则预设库扩至 50 组 / 329 项**（原 21 组 / 175 项，`src/utils/custom-rule-payload.ts`）：
  - 补齐遗漏：Gemini 组新增 Antigravity 与登录认证相关 `antigravity.google`、`antigravity.google.com`、
    `oauth2.googleapis.com`、`accounts.google.com`、`businessaicode.googleapis.com`、
    `robinfrontend-pa.googleapis.com`、`robin-pa.googleapis.com`、
    `signaler-pa.googleapis.com`、`signaler-pa.clients6.google.com`；Google 组补各地区域名与
    `googlemail.com`、`google.ru`；YouTube 组补 Data API；Docker 组补 `dockerstatic.com`、
    `cgr.dev`、`public.ecr.aws`；Cloudflare 组补 `cloudflarestorage.com`、`trycloudflare.com`；
    Microsoft 组补 `office.net`、`aka.ms`、`microsoft365.com`、`outlook.com`、`hotmail.com`、
    `onenote.com`；包仓库组补 `nodejs.org`、`repo1.maven.org`、`nuget.org`、`rubygems.org`、
    `packagist.org`、`gradle.org`、`unpkg.com`、`cdn.jsdelivr.net`、`esm.sh`。
  - 新增分类预设：xAI / Copilot / 其他 AI 平台、GitLab & Bitbucket、Stack Overflow、JetBrains、
    Twitch / TikTok / Prime Video / Max、Reddit / Meta / LinkedIn / Bluesky & Mastodon、
    PlayStation / Xbox / Nintendo / Riot / 暴雪战网 / PC 游戏平台、Notion / Slack / Zoom /
    Atlassian / Dropbox / Apple / Adobe / Figma & Canva & Miro。
  - 去除跨预设完全重复条目：`ghcr.io` 仅留 GitHub 组，`ggpht.com` 仅留 YouTube 组。
  - 新增 `ip_cidr` 类型预设「Telegram IP 段」（官方 14 条 IPv4/IPv6 网段，
    来源 `https://core.telegram.org/resources/cidr.txt`），覆盖按 IP 直连的 MTProto 流量。
  - 新增 `isValidCidrEntry` 校验函数与单测；`computePresetOverlaps` 支持 `ip_cidr` 规则按条目精确重叠统计。
  - `ip_cidr` 规则补保存/导入校验：前端提交前提示首个非法条目，后端 `validate_custom_rule`
    逐条校验 CIDR（与内核 `netip.ParsePrefix` 一致），避免坏网段进入 `config.json` 导致内核拒载整份配置。
- **预设库交互**：卡片支持展开查看全部域名、显示与已有规则的重叠项数与命中规则名、
  多选/全选当前列表后批量添加（一次 `routing_save_custom_rules` 落盘，只重建与重载一次内核）；
  “已添加”改为按同类型且包含预设全部条目判定，不再只看名称；添加按钮防重复点击。
- **自定义规则支持上移/下移调整匹配优先级**（未搜索/未筛选时可用，保存走 `routing_save_custom_rules`），
  列表头部标注“按列表顺序匹配，靠前优先”。

### Fixed（探测与守卫）

- **健康守卫降频与故障转移风暴熔断**（`probe::guard`）：稳态探测间隔 1s → 10s
  （主实例 `/delay` 冷建连由约 40~60 次/分钟降至约 5 次/分钟，降低短连接 QoS 压力）；
  疑似失败复探固定 2s，不再随稳态间隔放大，真死确认速度不受降频影响；
  连续判死阈值 2 → 3 次，容忍高丢包时段的单次 TCP/TLS 重传抖动。
- **新增组级故障转移熔断**：60s 内实际切换 ≥4 次即判定为切换风暴并熔断 120s，
  期间保持当前出口、暂停切换与存量连接清理（失效判定与节点表退避记录照常），
  避免整组不健康时无限轮换并反复切断用户连接（2026-12-01 实录：`custom-Gemini可用`
  子组全天 2971 次故障转移，每 7~11s 一次、每次切断 13~19 条活跃连接）。
- **轻平面/主实例交叉校验，延长确认而非豁免切换**：当前节点在新鲜窗口内仍有成功
  探测记录且已有轻平面热连接样本时，主实例连续判死阈值翻倍（3 → 6 次）并暂停窗口
  失败率判据，消除「轻平面测得通、主实例却连续判死」造成的误切换；延长确认后仍连续
  失败则照常故障转移，避免在主实例真实路径坏死时困守死节点。

### Fixed（吞吐测速并发）

- **批量吞吐并发 4 大面积 0 读数修复**（`speedtest::scheduler` / `speedtest::throughput`）：
  实测并发 4 时很多节点测试失败、改 1 后几乎全通。根因是每节点内部固定 4 条
  下载流，与节点级并发相乘（4×4=16 路同时建连）打满机场出口与测速源导致首包
  超时，且测速源熔断（阈值 3、冷却 120s）会被并发快速打满、放大成整批失败；
  起点时间随机在并发齐射时也高概率撞同一源。修复：
  - 批量并发 >1 时按总预算压缩每节点下载流（节点并发 × 流数 ≤ 8），用户显式设置
    的节点并发不被静默降级（2~4 流仍足以克服单流拥塞窗口爬坡）
  - 测速源起点由时间随机改为按节点 tag 稳定散列，批内各节点分散到不同源
  - 源熔断阈值 3 → 6、冷却 120s → 90s，避免并发首包超时误熔断拖垮全批
  - 批尾对首轮 0 读数节点以 2 并发复测一轮（对齐延迟批队尾补测语义），成功才
    覆盖 0 值并补写历史库与探测权重
  - 顺手统一口径：主路径 0 bps 读数不再写历史库/推探测权重（原实现与单点命令、
    selector 降级路径不一致，会污染吞吐曲线与「按速度」排序）
- **同服务器并发打散**（`core::diversify`，吞吐批与延迟批共用）：订阅内同地区
  节点常连续排列且共用同一台中转，顺序切并发块会让一整块撞同一台机器。现在
  两处批量入口都先按 `server` 分组轮转交错（确定性、不引入随机），使任意并发
  窗口内同服务器节点最少化——不同 server 数不少于并发数、且每组节点数也不少于
  并发数时，窗口内即两两不同服务器；组内节点耗尽后物理上无法避免，算法把冲突
  降到最低。局限：泛解析随机前缀解析到同 IP 的场景按域名分不开。

### Changed（DNS 解析）

- **节点域名备用解析器升级为 UDP 承载的异构上游**（`core::config_builder`、`commands::settings`）：2026-12-10 实录 `*.szf-node.552213.xyz` 间歇 NXDOMAIN——主用 223.5.5.5 DoH 报负答时，同 IP 的 UDP 入口与 114 均能正常解析；且实测 223/1.12 两台 DoH 对同一域名返回完全相同的应答组（后端同源），备用腿对冲价值弱。现在 bootstrap/backup 地址支持 scheme 前缀（`udp://` / `https://` / `tcp://` / `tls://` / `quic://` / `h3://`，缺省 https 兼容存量），默认 backup 改为 `udp://114.114.114.114`（厂商+通道双异构）；设置页同步支持输入 scheme 并在校验中保留前缀，旧默认值 `1.12.12.12` 由一次性迁移自动升级。

### Fixed（评审修复：批量吞吐取消与落库口径）

- **队尾补测吞掉取消信号**（`speedtest::scheduler`）：取消信号走 mpsc，消息是一次性
  消耗品——块循环取走后，补测循环再 `try_recv` 只会拿到 `Empty`，于是用户点了取消
  仍会把整批 0 读数节点以 2 并发跑完（358 节点量级可再拖数分钟）。改为统一闩锁
  `poll_cancel`：`try_recv` / `recv` 只负责置标志，嵌套各层一律只读标志，内层
  `break` 后补上外层退出判定；附回归单测。
- **有效读数判据四处各写一遍**（`speedtest::{is_valid_throughput, record_valid_result}`）：
  主路径、队尾补测、selector 降级、单点命令原本各自复制「全 0 读数不落库、不推
  探测权重」的判定，改一处漏三处的风险是实存的。收敛为单一实现；单点命令 await
  写库任务，保持「命令返回时记录已在库」的既有时序（批量路径不等 fsync）。
- **批量流预算换算提炼为纯函数并补单测**（`batch_download_streams`）：并发
  1/2/3/4 → 每节点 4/4/2/2 条流，且 1~4 档均满足「并发 × 流数 ≤ 8」的预算约束。

### Fixed（评审修复：DNS 地址口径）

- **远端 DoH 误填 scheme 会打崩整份配置**：远端字段与 bootstrap 共用校验、提示也
  写着可用 `udp://`，但后端 `canonical_remote_doh_server_value` 固定 `type: https`，
  `udp://119.29.29.29` 会整体写进 `server` → 内核拒载**整份**配置（应用起不来）。
  现在远端只接受加密承载（前端白名单 + 明确文案），后端 `normalize_doh_host` 也
  兜底剥离任意 scheme，最坏退化为 https host。
- **承载白名单收敛为 `udp` / `tcp` / `https`**：`tls://` `quic://` `h3://` 填 IP 时
  没有可用的 TLS `server_name`（SNI 与证书不匹配，握手必然失败），设置页又没收
  该字段，故不对用户开放；手改 settings.json 仍按原语义映射。
- **空 host 不再被当成 host 写进配置**：`udp://` 这类残缺输入此前会退化为
  `server: "udp:"`，现在前后端一致拒绝/回退默认值；另外主备同址判重先剥离
  scheme 再比较，被拒的备用地址会回滚输入框（此前输入框会停在一个没落盘的值上）。
- **地址规整逻辑收敛到 `src/utils/dns-address.ts`**（含单测）：前端白名单与后端
  `split_dns_scheme` 同口径，避免两侧各写一套正则慢慢漂移。

---

## [0.10.0] — 2026-11-25

> **核心演进**：全球 Anycast 稳态吞吐测速引擎、测速加权自动优选与全托管分组动态优选、多服务流媒体解锁升级、接管三态与审计实时速率、订阅定时与本地内核演进至 sing-box 1.14.4。

### Added（优选、测速与解锁）

- **全球 Anycast 稳态测速引擎与错峰补测**（`speedtest::throughput` / `probe`）：
  - 升级下载测速默认源与多源轮换，传输计时从首包到达起算，消除慢节点首包等待导致的吞吐偏小；新增测速结果快照与连通性预检，有速度却无延迟的节点自动错峰补测恢复
- **自动优选支持吞吐测速加权与全托管分组跟随**（`probe::table` / `probe::selector`）：
  - 综合近期稳定延迟中位数（最近 5 次成功样本，底层仍保留 32 样本供自适应超时计算）与近 7 天吞吐速率对数权重（最高 40% 延迟折扣，低速/0 速轻度惩罚）计算等效评分，选点对外仍呈现真实 RTT
  - `AutoSelector` 动态跟随顶层 `proxy` 指向的托管优选组（`auto`、`*-auto` 地区组及 `group_type == "urltest"` 的自定义策略组），修复切到地区组或自定义优选组后只故障转移、不主动优选更快节点的问题
- **流媒体解锁检测升级与按设置过滤**（`core::unlock_check`）：
  - 升级 Gemini / Netflix 检测判据，新增 Copilot 第七服务探测，仅针对设置中启用的解锁服务执行探测与渲染，减少冗余请求
- **探测面按需拉起与自动休眠**（`probe`）：
  - 纯手动单节点模式且未开负载均衡时自动休眠回收常驻测试内核；切回托管策略组或触发手动批量测试时按需无感唤醒

### Added（UI/UX、审计与订阅）

- **接管模式三态与审计实时速率**（`system` / `AuditView`）：
  - 接管模式新增「仅代理」三态并展示端点 IP 与端口；安全审计语义流与明细表新增实时速率徽章与按速率升降序排序，展开实际出口物理节点并支持一键加规则
  - 托盘右键菜单新增流量接管二级菜单与实用工具，优化 macOS 状态栏网速定宽排版
- **自定义策略组中文前缀与实时联动**（`ProxiesView` / `SettingsView`）：
  - 自定义策略组名称中文化为「自定义-」，打通解锁与测速场景下的实时联动刷新，常驻自定义分组新增入口；节点排序新增「按速度」
- **地区组显示中文名与多项界面修复**：
  - 侧边栏与工具栏将 ISO 3166 地区代码映射为中文地区名；修复筛选弹窗半透明透底、设置页开关被压扁、表单下拉框高度不齐及定位滚动问题
- **订阅更新间隔自定义与导入策略完善**（`commands::subscription`）：
  - 支持分钟/小时级自定义自动更新间隔，禁止为未激活订阅调度后台更新，接入失败阶梯退避；新增「导入时自动加入聚合」开关（默认关闭）及「仅用这个」排他切换按钮
  - 「自动整理地区分组」降级为导入弹窗默认值，不再因修改设置触发全量配置重建

### Changed（内核与构建）

- **sing-box 内核对齐至 1.14.4**：同步官方配置文档与 Windows/macOS 下载校验路径，DNS 解析链修复 sing-box 1.14 节点域名三级解析链提前截断问题，规范化 Hysteria2 端口跳跃范围防止内核崩溃
- **构建与打包收敛**：Windows 安装包构建目标限定为 NSIS，完善一键打包安装脚本与历史内核自动规范化清理，关闭日志 ANSI 转义并跳过无变化配置重启

### Fixed（探测、守卫与稳定性）

- **统一健康守卫与轻平面的冷热延迟口径，防止 0 速污染与窗口漂移**（`probe::guard` / `probe::table` / `probe::load_balance` / `speedtest`）：
  - 健康守卫主实例实测的冷连接 RTT 仅刷新节点存活态与 Active 层，仅在节点尚无轻平面热连接基线时保底回填，不再污染热连接 `rtt_samples` 或推迟轻平面探测节奏；前端增量同步优先推送表中统一口径延迟
  - `stable_rtt()` 收敛为最近 5 个样本的中位数，消除历史高延迟样本长期锁死排名的问题
  - 单节点测速与批量降级测速失败的 `0 bps` 不再落盘或覆盖 `ProbeTable` 既有正速度权重；`LoadBalanceManager` 健康窗口改为动态同步 `AutoSelector` 的 `fresh_ms`
- **探测参数适配与并发竞态收敛**（`probe::scheduler` / `guard`）：
  - 合并冷启动探测平面初始化并确保首次启动从 `stats.dat` 恢复历史探测与测速记录；修复探测调度与故障转移并发竞态并收敛冷握手误杀阈值，仅在故障转移时定向清理失效出站连接
  - 锁死主选择器手选意图禁止静默回退 `auto`（原手选节点物理下线时自愈切回并清除 Pin），全失效自动分组支持按最久未失败顺序兜底轮换
- **修复剪贴板/文件导入重复条目、应用重启孤儿内核与测速并发风暴**：修正本地订阅路径安全校验、TUN 模式下订阅抓取死锁、控制台黑框弹出及日志双写等问题

### Added（UI/UX）

- **节点排序新增「按速度」**：按吞吐测速下载速率排序（↑ = 最快在前），
  未测速节点排最后、测过但失败的次之，权重语义与延迟排序一致
- **修复筛选弹窗半透明透底**：`.filter-popover` 引用的 `--bg-surface-elevated`
  令牌从未在 tokens.css 定义，回退到半透明 `--layer-1`（60% 不透明）导致
  浮层透出下方内容。已在暗/亮两套主题补上实色令牌（#18181b / #ffffff），
  下拉选项列表同步改为实色
- **地区组显示中文名**：侧边栏与工具栏原显示裸 tag（AE-auto / CA-auto），
  新增 `utils/region.ts`（ISO 3166 代码 → 中文名，与后端 detect_region 输出
  对齐；中国港澳台按属地表述），地区组显示为"阿联酋"、工具栏标题为
  "阿联酋 · 自动优选"，系统组映射为主选择器/自动优选/地区聚合
- **表单下拉框统一规格**：`select.form-input` 旧样式直接复用文本框类——
  原生 select 不响应垂直 padding 且带系统默认箭头，与相邻文本框高度/观感
  不一致。现统一定高 32px、自定义箭头、悬停描边；自定义区域管理弹窗同步
  放宽（480px、规则行内间距与图标按钮加大）
- **「自动整理地区分组」降级为导入默认项，不再全局生效**：`ConfigBuilder::with_auto_group(false)`
  仍跳过 {region}-auto 生成（proxy/balance 成员同步剔除），但该开关只作为**导入弹窗
  勾选的默认值**——设置页改动不再触发配置重建（删除原「字段变更 → 全量重建」触发
  块与 `rebuild_config_from_pool`），导入命令的 `auto_group` 参数由被忽略改为真实
  接线（仅当次导入生效，不回写设置）；刷新/切换聚合/自定义组等非导入路径的全量
  重建以现有 config.json 是否含地区组为准（保留现有结构），不再读该设置。
  `auto_group_on_import` 补 `serde(default)` 修复旧配置缺字段反序列化失败
- **修复设置页开关被压扁变形**：`.setting-item` 为 flex 行，左侧说明文字较长时行内
  溢出，固定 36×20 的胶囊开关因默认 `flex-shrink:1` 被压缩（实测可压到约 20px），
  滑块仍按 `left:18px` 定位导致大幅溢出轨道。全局为 `input[type="checkbox"].switch`
  加 `flex-shrink: 0`

### Added（订阅管理）

- **「导入时自动加入聚合」设置，默认关闭——导入即备用，支持一键单订阅切换**：
  - 新设置 `import_auto_aggregate`（默认 `false`，设置 → 订阅管理）：关闭时 URL /
    剪贴板 / 本地文件导入的订阅均为「备用」状态，不参与节点聚合，需在订阅中心
    手动「加入聚合」或「仅用这个」后生效；开启则维持旧行为（导入即聚合）。
    未加入聚合时导入不重建 config.json（聚合结果不变），导入操作也不再依赖
    内核是否运行
  - 订阅卡片新增「仅用这个」按钮（排他切换）：目标订阅置活、其余订阅全部移出
    聚合，节点池只含目标订阅；目标已是唯一活跃订阅时为幂等空操作。多订阅
    「加入聚合」 additive 语义保持不变
  - `subscription_refresh` 不再对备用订阅自动置活（旧逻辑在无活跃订阅时把被
    刷新订阅强行拉进节点池）；备用订阅刷新仅更新内容缓存与元数据
  - 导入成功提示区分状态：备用态附「加入聚合/仅用这个后生效」指引
- **修复剪贴板/本地文件导入产生重复订阅条目**：`subscription_import_content`
  预写订阅列表后，最终持久化又 `load_subscriptions()` 并重复 push，导致
  subscriptions.json 出现同一 id 的两条记录（前端卡片显示两份、v-for 键重复）；
  现基于导入前快照追加，与 URL 导入一致

### Fixed（订阅管理）

- **探测参数适配慢节点，候选池不再慢性饥饿**（`probe::scheduler`）：
  单节点探测超时 5s → 8s（实测首包 0.6~6s，5s 把大量慢而可用的节点
  判死并打入退避）；Standby 间隔 300s → 120s 与 fresh_ms 对齐——
  间隔大于新鲜度窗口时任何时刻仅约 40% 健康节点有新鲜数据，表现为
  「候选 10/57」常年不动、故障转移「无健康候选」
- **内核重启不再反复开关系统代理**（`system::startup`）：apply_core_mode
  的残留清理过去把"开关开着且指向我们的端点"也当残留关掉再重开——每次
  订阅切换白付 2-4s networksetup 往返还平添断网窗口（切换 6s 里 4s 耗在
  此）。目标态继续持有代理时跳过该清理；端口变更/字段态残留仍照常清理
- **修复测速结果严重偏小（分母含首包等待）**（`speedtest::throughput`）：
  `measure_download` 的计时器在发起请求前就开始走，首包等待（慢节点
  可达 4-6s）全数计入分母——首包 4s + 传输 1s 传 100KB 的真实 100KB/s
  被报成 20KB/s（2026-10-16 实录：SKYLUMO 订阅首包 0.6~6s，无一节点
  幸免，用户观感"全部只有几 KB"）。现传输计时从**首包到达**起算，
  上报稳态吞吐率
- **修复选点器对非 auto 组成员发 PUT 被内核 400 拒绝**（`probe::selector`）：
  探测面成员来自聚合解析结果，可能包含被 ConfigBuilder 排除出 auto 组的
  tag（公告/伪节点如 SKYLUMO.CC——.cc 结尾被判伪；保留名冲突）。紧急
  回退选中它们时 PUT 被 400 拒绝 → 误报"无健康候选"。现在每轮经同一次
  GET /proxies 取内核真实成员列表，候选集 = 探测面成员 ∩ 真实组成员
- **切换聚合不再每次网络拉取订阅**（`subscription_activate`）：加入聚合 /
  仅用这个改用本地 raw 缓存（导入/刷新时已落盘），切换即时完成；仅缓存
  缺失或解析失败才回退网络。内容更新由显式「刷新」负责

- **修复应用重启/重装后旧内核孤儿化导致的一系列故障**（`sidecar` / `test_core`）：
  安装脚本 `pkill`（SIGTERM）关闭旧应用时 Tauri 不运行退出清理，已拉起的
  sing-box 内核被孤儿化（PPID=1），继续占用 cache.db 文件锁与 ClashAPI 端口。
  新实例的 SidecarManager 没有其句柄——`stop()` 空操作；`start()` 拉起的新
  内核因 cache.db 锁冲突 FATAL（`initialize cache-file: timeout`），而
  「ClashAPI 就绪探测」连上的是**孤儿进程**的端口 → 误判启动成功 → 整个
  会话与一个不受控的陈旧内核对话（订阅切换"成功"但不生效、守卫拿着陈旧
  节点反复故障转移）。现在 start()/spawn() 前按命令行匹配串
  （主内核 = config.json 全路径；测试内核 = `<配置目录>/config_test_` 前缀）
  清理游离 sing-box 并等待端口释放；stop_silent()（退出/停机）同样补刀
- **故障转移不再困守已确认失效的节点**（`probe::table` / `selector` /
  `guard`）：旧行为在当前节点失效且无「新鲜」（120s）健康候选时直接
  Hold——候选池稍枯竭用户就 100% 断网（日志「已失效但无健康候选，保持
  当前」）。新增 `emergency_candidate`：无新鲜候选时按「陈旧成功
  （10×新鲜度宽限）> 从未探测」两级回退，已知死亡节点一律排除；
  应急切换仍不受驻留期/增益阈值约束

- **订阅操作与内核启动解耦，未启动也能导入/切换聚合**（问题 1/3）
  - `build_and_apply_config` 原无条件调用 `apply_core_mode_with_fallback`：直连模式下
    走 `finalize_direct_release`，其系统代理关闭一旦失败（无 TCC 授权 / 第三方代理
    占用）即返回 Err，整个订阅操作被回滚——"未启动就添加失败"；该失败路径还会
    `spawn_core_only` 把内核拉起来——"必须启动 sing-box 才能操作"的观感来源
  - 现仅在 `core_query_running` 为真（内核确实在运行）时才重启内核应用新配置；
    未运行时配置落盘即返回，内核下次启动自然生效；系统代理同步统一交给
    `apply_core_mode_with_fallback`，不再重复 networksetup 往返
  - rule-set 下载改 `tokio::join!` 并发：两个远程源各自独立超时，串行会把冷缓存
    场景耗时放大到 2×timeout（jsdelivr 不可达时约 20s）
- **订阅卡片节点数改为自身计数，不再显示聚合总数**（问题 5）
  - `subscription_import` / `subscription_refresh` / `subscription_activate` /
    `subscription_import_content` 四处曾把 `build_and_apply_config` 返回的聚合
    总数写进被操作订阅的 `node_count`，导致卡片显示其他订阅的节点量（"SKYLUMO
    卡片节点数变成了新订阅的数量"）；现均改为本订阅自身过滤后的节点数
  - `subscription_get_all` 增加自愈：有 raw 缓存的订阅按自身解析结果重算
    `node_count`，历史脏数据下次读取即修正
- **订阅卡片 hover 不再上移，修复首行上边框被裁切**（问题 4）：
  `.subscription-card:hover` / `.active:hover` 移除 `translateY(-2px)`——
  卡片处于 `overflow-y: auto` 滚动容器内，上移会把首行卡片上边框顶出可视区
- **Toast 提示不再被弹窗遮挡**（问题 2）：`.toast-container` z-index 9999 → 100001，
  高于全局 `.modal-backdrop`（99999）与 CommandPalette（10000）——此前与订阅
  弹窗同为 9999，弹窗 Teleport 到 body 后 DOM 顺序靠后而遮盖失败提示

- **修复局域网订阅源永远刷不动（macOS 本地网络门 + adhoc 签名）**
  （`subscription::fetch_and_parse` / `scripts/build-install`）：内网源
  `http://10.10.55.2:8299/...` 自 2026-10-21 起每次刷新必败
  `No route to host (os error 65)`，而同机 `curl` 打同一 URL 稳定 200——
  差异只在发起进程。macOS 15+ 的「本地网络」隐私门拒绝 App 访问局域网时，
  把 `connect()` 合成为 EHOSTUNREACH，措辞像在说路由不通，会把人支去排查
  路由器。此前 2026-10-21 加的跳代理（`no_proxy`）是必要条件但不充分：
  设置里开关显示「已允许」仍照拒，因为产物是 adhoc/linker-signed、身份为
  每次构建换一次的 `auroweave-<hash>`，内核 AMFI 报 `has no CMS blob`，
  TCC 无法把授权绑到当前二进制上。现本机 `build:install` 自动从钥匙串取
  `Apple Development` 身份注入 `APPLE_SIGNING_IDENTITY`（CI 不注入，发版
  产物维持原样），补 `src-tauri/Info.plist` 的 `NSLocalNetworkUsageDescription`
  让弹窗有准确文案；新增 `lan_denied_hint`：私网源命中该错误时直接给出
  「去系统设置允许 / 用稳定身份重新构建」的可执行提示

### Added（优选管线）

- **「节点聚合」（balance）负载均衡**：sing-box 无原生 LB 出站（官方文档
  v1.14.3 分组仅 Selector/URLTest；Hiddify 的 balancer 来自其内核 fork，
  原版直接拒绝加载——hiddify-app #2104），因此以应用侧定时轮换实现：
  开启后每间隔（默认 30s，10–600 可调）在 balance 组的健康成员间
  round-robin 切换选中出口，轮换只影响新连接。设置入口在 balance 组的
  编辑弹窗，默认关闭；开启期间组内手选会被下一次轮换覆盖。节点真死时
  健康守卫仍立即转移，批量测速期间 LB 挂起

### Fixed（优选管线）

- **守卫延迟测试墙钟余量不足，晚高峰连续误杀可用节点**（2026-10-17 用户
  反馈：手选节点实际可上网却被自动换掉、来回切换）：自适应超时基于
  HTTP RTT 样本，但内核测速的完整墙钟成本 ≈ 2×RTT（建连 + 远程 DNS +
  内核开销，实测 delay=800ms 时 API 全程 1.56s）。RTT 上界直接当内核
  超时切线，晚高峰 RTT 普遍 1~2s 时一半概率 504 → 连续 2 次即判死。
  修复：内核侧测速切线增加 +3s 墙钟余量，真死节点（连接拒绝/不可达）
  仍快速返回，不影响故障转移及时性
- **批量测速把自动故障转移彻底打断**（TestCoreManager 孤儿清理误伤，
  2026-10-17 实录：用户断网约 40 分钟）：spawn 前的游离清理按
  `config_test_` 前缀 pgrep 匹配，分不清「上一个应用的孤儿」与「本进程
  另一个管理器的存活内核」——批量测速 spawn 时把探测面常驻内核当孤儿
  杀掉，探测面对死端口探测全失败，健康归零，守卫反复报「已失效但无
  健康候选，保持当前」。修复：spawn 的子进程 pid 登记到进程级登记表，
  reaper 跳过在册 pid（跨启动孤儿清理能力不变）；探测调度器每轮先做
  内核存活校验（ensure_running 指纹命中零开销），死亡则按原节点集自愈
  重建
- **探测管线首建后 AutoSelector 成员为空，故障转移永不发生**：
  ensure_pipeline 的 set_members 在 refresh 内执行，而首建时选点器尚
  不存在、事后才 attach——成员列表永久为空 → run_once 恒 Hold →
  健康度明明 24/27 守卫却报「无健康候选」。修复：首建后从节点表回填
  成员
- 现象备注：批量测速期间「下载有速度、延迟测试超时」为测速与延迟探测
  共享测试内核的资源竞争，属预期；探测自愈修复后不再被放大为永久故障

### Changed（订阅管理）

- **「自动整理地区分组」改为每订阅属性**：`Subscription` 新增
  `auto_group`（导入时取弹窗勾选），「配置订阅属性」弹窗可改并立即从
  节点池重建；配置生成的地区组开关取**所有活跃订阅该字段的并集**
  （任一开启即生成）；设置页同名开关仅为导入弹窗默认勾选值
- **地区分组可手动删除**：代理页侧栏地区分组卡片悬停显示删除按钮
  （确认弹窗），删除持久化（`settings.region_group_exclusions`），
  ConfigBuilder 跳过生成（proxy/balance 成员同步剔除）；「自定义区域
  管理」弹窗新增「已删除的地区分组」恢复区
- **地区组名中文化**：NodeCard 经 `groupDisplayName` 渲染，PROXY 等组内
  节点卡片不再显示裸 tag（"US-auto" → "美国 · 自动优选"）
- **自定义区域管理弹窗布局**：改为标题/底栏固定 + 内容区独立滚动，
  底部按钮不再与规则卡片挤在一起
- **代理页侧栏体验细节**（2026-10-17 反馈）：地区分组为空（auto_group
  关闭）时整段隐藏；切换订阅后清空测速缓存（组 tag 跨订阅同名，残留
  会显示成「上个订阅的速度」）；侧栏主策略组名称中文化（主选择器/
  自动优选/节点聚合）；balance 由「地区聚合」更名「节点聚合」以贴合
  其聚合 auto + 各地区组 + 全部节点的语义；活跃链路成员不再用绿色
  边框标记（与「选中」态混淆），仅保留链路脉冲点

### Changed（工具链）

- **`build:install` release 构建缓存清理改为显式 opt-in**：release 产物
  （`deps`/`build`/`bundle` 等）实测占 2.5G+，安装完成即可弃。清理需显式
  `--clean`（npm script 默认携带），`--keep-release`/`--no-clean` 保留；清理失败
  不影响安装结果，下次 release 构建将全量重编
- **`build:install` 自动注入更新产物签名私钥**：修复 `tauri build` 因缺少
  `TAURI_SIGNING_PRIVATE_KEY` 在更新产物签名步骤失败（"A public key has been
  found, but no private key"）导致安装被连带跳过的问题。环境变量已配置时尊重
  现状，否则自动使用本机 `~/.tauri/auroweave.key`（无密码）并显式声明空密码，
  避免交互索要密码挂住构建
- **`build:install` 打包链后段失败不再阻断安装**：`tauri build` 的打包顺序是
  先出 `.app`/安装包、再打 dmg、再出更新产物，后段失败（如 dmg 的 hdiutil
  卡死）过去会直接中止整条命令，安装步骤被白白跳过（表现为「macOS 下
  build:install 不拷贝」）。现按构建起始时间甄别产物新旧，只要本次构建已
  产出可安装产物即告警继续；仅有上次残留时照旧报错

### Changed（测量架构 · 双平面）

- **六条测试链路收编为两个平面，「批量测速挡住宿主功能」的 20-40 分钟排队消失**
  （`speedtest::plane`、`probe::scheduler`、`commands/unlock_check`，
  详见 plans/plan-R2-dual-plane-test-architecture.md）：吞吐是带宽密集、必须独占
  进程串行跑；延迟与解锁是连接密集（每服务一次跟随重定向的 HTTPS GET + 一次
  ip-api），与后台探测同属常驻探测面职责。吞吐独占**重平面**（41040 段、常驻、
  空闲 300s 自动回收、按 tag 查专属端口），延迟与解锁走**轻平面**（40040 段）。
  实测验收（`tests/dual_plane_acceptance.rs`）：重平面时隙被一次 5 秒吞吐测量
  占用期间，轻平面延迟 Success(2050ms) 与解锁检测在 5.91s 内完成，**此时吞吐
  仍在运行**；两平面端口实测不重叠（轻 40050..40051 / 重 41040..41041）。
  吞吐下载数值只打印不断言——某节点机房 IP 能否从测速源下载到东西是环境属性
  （实测一节点延迟 217ms 可达而下载为 0），非零吞吐另有专测覆盖
- **删除 `TEST_CORE_GLOBAL_LOCK` 及三个 `acquire_global_lock*` 辅助函数**
  （`core/test_core.rs`）：锁的本意只是防并发 spawn 抢同一片端口（临界区应为
  spawn/stop，最长 3s），但三个批量调度器都把它扩成整批生命周期，
  于是「3 秒临界区」被放大成「节点数 × 单节点耗时」。吞吐是**唯一**残留的
  重段住户，锁失去意义。删锁后的端口安全改由四条不变量共同保证：段漂移天花板
  不越界、每段仅一个管理器实例（`lifecycle_lock` 串行 spawn/stop）、pid 在
  就绪等待**之前**登记、订阅参数变更进指纹
- **42040 单节点端口段退役、`single_node_port_base()` 删除**：单点吞吐的
  「躲开批量实例」职责已由共用常驻实例承担。吞吐段上方不再有本应用住户，
  漂移天花板改为端口空间末端；探测面仍封顶在 41040
- **吞吐串行改为「按并发块获取/释放时隙」**：批量每测完 `concurrency` 个节点
  即放手，后来的单点测速最多等一个块而非整批。刻意不按节点取放——那会把用户
  显式设置的 `speedtest_test_concurrency` 2-4 路并发静默降级成串行
- **延迟测量统一为一种口径**（`probe::scheduler::measure_latency`）：此前后台
  探测走单次冷连接 GET、手动批走「预热 + 第二次 RTT」、ClashAPI 又是内核侧
  第三种，三者是不可比较的测量。合并后 in-flight 合流才第一次真正生效
  （实测 8 个并发请求 → 底层恰好 2 个 HTTP 请求 = 1 次测量），UI 显示的延迟
  排名与选点器使用的排名首次成为同一个排名。合流窗口只覆盖测量期间，
  **不是缓存**——第二次点击照旧重新测量，有专测钉住

### Fixed（测量架构）

- **修复探测面把 502 死节点记成健康延迟，并喂进自动优选候选池**
  （`probe::scheduler::classify_status`）：`probe_one` 沿用「只判能否拿到响应、
  不比对状态码」，其理由针对的是 3xx 重定向，推广到一律不判就把 5xx 整类
  网关级失败一并放过——而 502 正是 sing-box mixed 入站**建不起出站会话**时的
  应答，本地到节点这一跳根本没通。实测 120 节点抽样里 12 个（10%）稳定返回
  502，却被记 `record_success` 并报出 126~5413ms 延迟，`best_of` 据此可能把
  用户出口切到对任何 HTTP 请求都回 502 的节点上。现判据为**只把 5xx 当失败**
  （归类 `Unreachable`，快速退避、不立即重试），2xx/3xx/4xx 仍算可达
  （4xx 说明请求确实送到了源站）。预热就 5xx 时不再测第二次。
  详见 docs/rootcause-probe-502-counted-healthy-2026-10-21.md
- **修复端口段漂移后跨段抢占**（`core/test_core.rs::segment_ceiling`）：原实现
  只有探测面有上界保护，吞吐段步长 1000 使候选基址 41040 → **42040** 正好压
  在单节点段上，此前只有全局锁在挡这个碰撞。步长统一为 `max(480, count)`
  使候选段按本批宽度排布、天然不重叠
- **修复启动窗口内的测试内核误杀**：`register_live_pid` 原先在最长 3s 的就绪
  等待**之后**才执行，这期间另一段的 spawn 会按 `config_test_` 前缀回收游离
  内核，把**正在启动**的实例当成上个应用留下的孤儿杀掉。2026-10-17 的误杀
  事故修的是稳态（已就绪的常驻内核），没修启动窗口；而探测面自愈调用
  `ensure_running` 时不持全局锁，与批量测速并发即触发
  （正面回答了 docs/code-review-inquiry-2026-10-17.md:68 提出的问题）
- **修复订阅原地改参数时探测面继续测旧服务器**（`node_fingerprint`）：指纹只
  算 tag，订阅商改了服务器地址/端口/密码而 tag 不变时探测面不重启，继续用旧
  `raw_json` 快照。此前只影响后台探测；用户手动延迟/解锁搬上这个平面之后，
  数字会来自一个已不存在的服务器。旧注释把这种情况推给「刷新路径显式 stop
  的职责」，但 `refresh` 从未 stop
- **修复 `PROBE_PLANE_MAX_NODES` 跨段多算一倍**（2000 → 1000）：容量按
  `SINGLE_NODE_PORT_BASE - PROBE_PLANE_PORT_BASE` 计算，跨过吞吐段多算一倍，
  1000+ 节点的订阅会通过 `refresh` 容量校验却让探测面静默占住吞吐段端口
- **修复单点解锁/测速的 selector 降级失败后不回滚用户出口**
  （`commands/unlock_check`）：原先对检测结果用 `?` 直接上抛，`restored` 随
  作用域析构，**用户被留在被测节点上**。吞吐单点路径早有处理，解锁漏了
- **修复解锁降级轮换期间不挂起自动切换与守卫**（`commands/unlock_check`）：
  `run_selector_loop` 与单点轮换路径原先一次都没调 `set_probe_suspended`
  （吞吐路径有调）——轮换会临时改用户真实出口，这期间守卫对临时选中的坏节点
  测失败会触发伪故障转移，选点器也会把正在测的节点切走导致结果张冠李戴。
  现整批挂起并新增 `rotation_lock` 单许可，保证吞吐降级与解锁降级这两个
  都会改用户出口的轮换永不重叠
- **修复重平面空闲巡检在启动期 panic**（`speedtest::plane::spawn_idle_reaper`）：
  它内部用裸 `tokio::spawn`，而 tauri 的 `setup` 闭包本身不在 tokio 运行时上下文
  里，于是 panic `there is no reactor running`；又因它处在 AppKit 的不可 unwind
  回调中，直接 abort —— 应用启动即崩。2026-10-21 曾把调用点挪进 `setup`
  （commit 66afbe0）判定为已修，**实际未修**：崩的位置换了，原因没变。现改用
  `tauri::async_runtime::spawn`（自带全局运行时，调用位置不再敏感）。
  这条只有真实拉起应用才能抓到——`cargo check` 与 299 条 `--lib` 测试全绿
- **更正 `docs/ARCHITECTURE.md` 的内核版本决策**：原文称「锁定 1.14.0，版本号
  写入 `constants.ts` 和 `sidecar.rs`」，三项均与代码不符：随包内核是 **1.14.2**
  （唯一声明处 `scripts/download-singbox.ts` 的 `VERSION`），`constants.ts` 与
  `core/sidecar.rs` 里没有任何版本号，且运行时**故意不做精确版本匹配**——
  `core_paths::resolve_core_binary` 按修改时间取最新，以支持应用内热升级
  （`commands/singbox_update.rs`）。真正的约束在配置生成侧：`config_builder.rs`
  按 1.14 的 schema 生成 config，内核升到更高大版本时新的弃用警告会实际影响启动
- **新增无运行时上下文用例钉住启动崩溃**（`speedtest::plane::reaper_smoke`）：
  原先的 `idle_reaper_starts_and_completes_a_sweep` 是 `#[tokio::test]`，进去时
  当前线程已有 reactor——正是**掩盖**这个 bug 的条件。补的
  `idle_reaper_starts_without_a_current_runtime` 用普通 `#[test]`（无 reactor，
  与 `setup` 闭包上下文一致）；反向验证过：把 `async_runtime::spawn` 改回裸
  `tokio::spawn` 后它以与线上完全相同的 panic 失败，而原 `#[tokio::test]` 仍通过

### Removed（设置项）

- **退役 4 个延迟测量设置**：`latency_unified_delay`、`latency_test_url`、
  `latency_test_timeout_ms`、`latency_test_concurrency`。单一口径要求 URL /
  超时 / 并发都必须是平面级参数——只要手动批能自带这三项，它与后台探测就仍是
  两种测量，合流照样命中不了。三条支撑判断：① 探测 URL 并未失去入口，
  `group_configs["auto"].url` 一直喂 `ProbeConfig.url`，而面板那一项的副标题
  声称「与探测面健康检测的探测端点」其实一直是错的（它只作用于手动批）；
  ② 超时默认 5000 与探测面按实测调优的 8000 冲突，本轮 120 节点实测
  p90=3461ms / max=6749ms，保留 5000 这个旋钮等于保留一个把两成健康节点
  测死的入口；③ 并发默认 20 若接进平面会把后台既有 64 降级、全量扫描慢 3 倍。
  保留 `latency_persistent_reuse` 并升级为平面级开关（同时作用于后台探测与
  手动批）。`AppSettings` 未标 `deny_unknown_fields`，存量 settings.json 里的
  这些键被静默忽略，有钉子测试钉住
- **删除随之失效的旧实现**：整条 ClashAPI 延迟批路径、`run_unified_latency_test`、
  `measure_unified_probe_delay`、`is_transient_delay_error`、
  `migrated_unified_delay_v1` 迁移块、`ClashApiClient::get_node_delay` 与
  `DelayTestError::to_app_error`

### Fixed（自动切换与故障转移）

- **批量解锁不再让故障转移停摆 2-3 分钟**（`probe::selector::Suspend`）：上一版
  把「挂起」做成一个 bool，解锁批为挡住测量噪声污染选点输入，整个批量期间连
  健康守卫一起停掉——但守卫走主实例测用户真实路径，对独立测试内核的噪声本就
  免疫，停摆它等于让用户在这几分钟里失去故障转移。现拆为两级：`Switching` 只挡
  自动优选切换（解锁/测速主路径），`Full` 连守卫一起挡（仅 selector 轮换降级
  使用，那时用户出口被真实改动）。生效级别取所有在飞请求的**最大值**、句柄
  drop 即自动解除，因此吞吐降级持有的 `Full` 不会被同时进行的解锁批降级成
  `Switching`，反之解除一方也不会把另一方一起抹掉
- **补上单点解锁 selector 轮换路径缺失的挂起**（`commands/unlock_check`）：该路径
  此前完全不挂起，这期间守卫会对刚被临时选中的被测节点测失败并触发伪故障转移，
  自动优选也会把正在测的节点切走

### Added（可观测性）

- **解锁徽章 tooltip 增「检测于 X 前」**（`utils/format::formatTimeAgo`）：
  G/C/O 三枚胶囊的颜色本身不带时间信息，用户无法区分 5 分钟前与 3 周前的
  检测结果。>30 天改给绝对日期（「50 天前」仍让人以为在近期）；未来时间戳
  与非法值返回空串由调用方省略，绝不输出「-3 分钟前」这类看起来像数据的垃圾

### Fixed（代码评审修复）

- **Rust 测试进入发布闸门**：`release.yml` 的构建作业原先只跑 `npm run test:unit`
  （vitest），311 条 Rust 用例——双平面、端口世代、分级挂起、解锁这些判据的全部
  覆盖——完全不在发布流程里。现新增 `npm run test:rust`（`cargo test --workspace`）
  作为 CI 步骤；跑完整 workspace 而不是只 `--lib`，这样 `src-tauri/tests/` 里那些
  实机用例至少被**编译**（`probe_plane_live.rs` 整文件编译不过而无人察觉就是先例）。
  同轮补 `npm run test:live` 作为实机用例的唯一入口，并在 CONTRIBUTING 写明它的
  前置条件：应用必须没在运行，否则这些用例的 `ensure_running` 会按生产标记把
  正在运行的应用的测试内核清理掉
- **合并出口还原判据**（`core/egress_rotation::restore_egress`）：吞吐批量降级、
  吞吐单点降级、解锁降级三处各写了一遍「还原原选中节点」，而这里正是历史上
  「用户被留在被测节点上」的缺陷点。**解锁那两处原本连重试都没有**——一次
  PUT 失败就把用户留在被测节点上，现已共用同一判据（失败重试一次 + 两次失败
  显式告警 + 空值不写）
- **`speedtest/plane.rs` 的测试模块名收敛**：本轮重构里我自己造出
  `live_evidence` / `slot_smoke` / `reaper_smoke` 三个名字，同类用例三种叫法；
  现统一为 `tests`（默认可跑）+ `live`（`#[ignore]` 实机），约定写进 CONTRIBUTING
- **修复 tag↔端口错位（两类，都不报错）**（`core/test_core.rs`）：端口是按
  `nodes` **下标**分配的（`build_test_config` 的 `base + i`），而
  ① `node_fingerprint` 原先排序后计算=**顺序无关**，订阅商重排节点时
  `ensure_running` 判定"没变"而复用旧内核，刷新路径却按新序同步映射——分叉之后
  每个换过位置的节点的延迟/解锁/吞吐数字都来自**另一个节点**，并直接驱动选点器
  切错出口；② 漂移判据 `needs_rebuild` 只看**首节点**端口，集合变化而首节点
  不变时（删掉靠后的节点、加新节点）映射完全不重建，被删节点仍能解析出端口
  （那端口现在属于别人）。现指纹改顺序敏感，判据换成 `PlanePorts::sync_from`
  的整表比对（内容真变了才推进世代，否则每秒一次的 ensure 会把在飞任务全部误判
  过期），轻平面 refresh/ensure_plane 与重平面 ensure_ready 三处全部走它。
  `fingerprint_is_order_independent_and_change_sensitive` 这条钉子**断言反了**，
  已改名 `fingerprint_is_order_sensitive_and_change_sensitive` 并补上重排断言
- **修复重平面 `ensure_ready` 不持时隙锁**（`speedtest/plane.rs`）：它会
  stop/spawn 内核，却不持 `busy`——批量测速起始时能把另一条正在 `with_slot`
  里打流量的单点测速的内核抽掉。与同文件 `teardown_if_idle`/`stop` 已经遵守的
  不变量本是一致的，只有这条漏了
- **世代过期重试补齐到全部四条链路**（`PlanePorts::with_fresh_port` 一处实现）：
  此前只有轻平面延迟做了重试，**解锁批、单点解锁、批量吞吐、单点吞吐**四处都把
  `_epoch` 丢弃——平面在测量期间重建，就被记成「三个服务全 Failed」或
  「0 bps」并落库。单点吞吐还多一个洞：端口是在**取时隙之前**解析的，排队等
  时隙的那几秒里映射可能已换过；现在 resolve 移到时隙内部（`measure_in_slot`），
  批量块内用 `measure_on_fresh_port`（时隙由块持有，不能逐节点再取，否则用户
  设的 2-4 路并发被静默降成串行）
- **测速失败不再写成一条 0 bps 历史**（`speedtest/scheduler.rs`）：批量单节点结局
  拆成 `Measured / Failed / Vanished` 三态。失败仍进内存缓存（前端的「测过但
  失败」标记依赖 0 值），但不写 `stats_db`——历史库里一条 0 bps 会被当成该节点
  真实的下行速率，污染吞吐曲线与「按速度」排序。降级路径的「还差谁」也改按
  **本批**处理集合判定，不再用跨批次常驻的 `results_cache`（上一批测过的节点
  这一批即使已从平面消失也会被当成"已测"而跳过降级）
- **挂起接口只保留 RAII 一种**（`probe/selector.rs`、`probe/mod.rs`）：删除
  `set_suspended(bool)` 与 `MANUAL_SLOT`。布尔语义要求每个提前 return 与 panic
  路径都记得写回 false——吞吐降级路径上有两个 return，漏一次就是自动优选与
  健康守卫**永久停摆**。现在两条降级路径（吞吐、解锁）共用
  `probe::full_suspend(app)` 返回的句柄，函数签名本身就是提醒
- **挂起完全解除后补一轮观察**（`probe/selector.rs::run_once`）：批量解锁/测速
  期间探测仍在跑，同进程其他节点的延迟样本被一起抬高，而挂起只挡住「批内」的
  切换——批一结束下一轮就会拿污染后的排名做不可逆动作。现在最后一个持有者
  drop 时标记解除，下一次选点直接 Hold 并把驻留期（300s > 新鲜窗口 120s）重新
  上弦，等全池用干净数据重探一轮；故障转移不受影响（`decide` 里 emergency 先返回）
- **后台探测把「没测到」与「节点失败」分开**（`probe/scheduler.rs::run_once`）：
  `measure_node` 返回 None（节点已从映射消失）原先统一压成
  `Failure(Unreachable)` 记进表，触发指数退避——与同一函数里 20 行之前刻意用
  `record_manual_failure`（不退避）的理由直接矛盾，一次重建就能把好节点的退避
  时钟推起来。现在 None 与任务 panic/取消都走不退避的分支，并且不再因为
  JoinError 丢失 tag 而无法记账
- **解锁并发不再叠加在探测预算之上**（`commands/unlock_check.rs`）：每个任务先取
  批内许可（尊重用户设置的 `unlock_test_concurrency`，clamp 2-16），再取探测面的
  **进程预算**。此前是后台 64 路 + 解锁 16 路挤同一个 sing-box 进程，而延迟样本
  是选点器的输入——计划里「解锁压到 2-8」那条护栏在实施时被砍，这里以另一种
  方式补回，且不动用户的设置值
- **前端三处**：① 解锁徽章 tooltip 改显示**绝对时刻**并删除 `formatTimeAgo`——
  它在 computed 里取 `Date.now()`，而依赖只有 `unlockMap`，没有时钟源，
  「检测于 5 分钟前」会一直冻结到该节点下次被检测，恰好是这项提示要消除的歧义；
  ② 测速面板的只读行不再谎报默认值（写的是退役时代的 180 秒，探测面 Standby
  实际 120 秒），常量改名 `DEFAULT_PROBE_STANDBY_INTERVAL_SEC` 并注明真源，
  同时删除零消费者的 `DEFAULT_LATENCY_TEST_URL` / `DEFAULT_LATENCY_TEST_TOLERANCE_MS`；
  ③ 保存设置时剔除已退役的 4 个延迟设置与 `migrated_unified_delay_v1`——原先
  "保留磁盘上全部已有键"的合并规则会让它们永久驻留在 settings.json 里
- **删除 `lib.rs` 里从未 `.manage`、也没有生产者的 `TestCoreManager` 实例**：
  退出钩子对它的 `stop()` 是对空实例的 no-op，注释却宣称"清理短命测试内核"。
  测试内核现在只有两个平面各持一份，退出清理已由那两个 shutdown 覆盖；
  同时更正 `test_core.rs` 里「调用方按 base + index 映射端口」与
  `TEST_CORE_BATCH_SIZE` 两处已失真语义

### Fixed（测试与文档）

- **三条「只能实机验」的技术债落成可跑用例**（TD-06/07/08）：
  ① `foreign_core_reaper_spares_registered_pids_only` 用 `exec -a` 造假内核
  （argv[0] 含 `sing-box` 与带唯一后缀的 `<配置目录>/config_test_`），启动窗口
  误杀的跳过判据第一次在 CI 里跑到，且不会碰到本机任何真内核；
  ② 自愈冷却判据从 `ensure_plane` 抽成 `HealGate`（冷却时长为字段，测试用毫秒
  级跑真），3 条用例覆盖期内拒绝/期满放行/成功清零/并发不累积；
  ③ 单点吞吐两条路径都改走 `plane.with_slot(\|\| …)`，「忘了占时隙」从需要接线
  断言变成拿不到入口，配套不重叠与活跃时刻 2 条用例不再依赖二进制
- **关闭 TD-10（按需小子集不做）**：355 节点池冷启动实测装全池 148~176ms、
  装 1 节点 123~236ms，耗时由就绪探测轮询主导、与入站数量无关；改小子集不省
  时间，还会让单点↔批量交替因指纹变化反复重启。数据写进单点主路径注释
- **关闭 TD-12「`npm run lint` 是坏的」这条记录**：实测不成立。`eslint.config.js`
  早在 commit `e10af72` 就已落地，仓库没有 `.eslintrc.*`；`npx eslint .` 返回
  **0 error / 131 warning**（`vue/attributes-order` 一类风格项，118 条可 `--fix`）。
  前端一直有 lint 覆盖，此前的结论来自未复验的旧记录
- **修好 `src-tauri/tests/probe_plane_live.rs` 的既存编译失败**：该文件在本次
  改动之前就无法编译（`HealthGuardConfig` 已有 `root_group`/`window_*` 四个
  字段而构造处未给；且调用了不存在的 `AutoSelector::current_selection`），
  因此 `cargo test` 全目标一直是红的、只能跑 `--lib`——也正因从未被执行，
  它的腐坏无人察觉。修后 3 条实机用例全部真跑通：357 节点常驻探测面
  179ms 就绪、节点集未变时重复 refresh 10.4ms 零重启、357/357 端口可连、
  守卫 DEAD→GOOD 故障转移 223ms 且向内核核对已切换


## [0.9.4] — 2026-10-20

> **修复节点域名解析分裂导致的全局断网**：机场节点域名只被运营商递归收录、
> 两个直连 DoH 全天 NXDOMAIN 时，主内核节点全拨不通并陷入守卫故障转移
> 风暴（66 秒 30 次切换）。DNS 解析链补 local 回退，订阅抓取补直连回退。

### Fixed

- **节点服务器域名解析链补 local 回退，修复 DoH 未收录机场域名时的全局断网**
  （`core/config_builder.rs`）
  - 根因链（2026-10-20 实录）：SKYLUMO 订阅 266 个节点的服务器域名是
    `*.zf-all.9999231.xyz` 高频轮换域名，只存在于运营商递归——探测面
    （local）全程 235/262 健康，而 223.5.5.5/1.12.12.12 两个直连 DoH 从
    10-19 10:15 起对全部域名返回 NXDOMAIN（内核日志全天 3964 条
    `lookup <域名>: exchange4: NXDOMAIN`）。主内核 DNS 链只有 DoH 没有
    local 逃生门，一个节点都拨不通；优选/守卫拿着「表上健康」的候选不停
    emergency 切换，66 秒内 30 次故障转移，用户流量全程死在 DNS
  - 修复：节点域名链与主根域通配链（`9999231.xyz` 等，覆盖轮换出的新子域）
    在双 DoH 负答（NXDOMAIN/SERVFAIL）后增加 `route → local`（系统/运营商
    递归），链尾再 respond；通配链同步 evaluate 化让 match_response 链能
    检查 DoH 应答。local 答案被污染时表现为拨号失败，与现状等同，无回归
  - 根因报告：`docs/rootcause-dns-split-failover-storm-2026-10-20.md`

- **订阅抓取补直连回退，打破「节点全死 → 抓不了新订阅」死循环**
  （`commands/subscription.rs`）
  - 抓取默认走应用自身 mixed 端口；节点全拨不通时抓取必败——
    10-20 12:01:32 自动更新重试即因此失败，raw 缓存停留在 10-19 09:25
    的旧内容（机场彼时已轮换域名）。而订阅站点直连可达（skylumo.com
    实测 HTTP 200）
  - 修复：抓取失败时以 `no_proxy()` 客户端直连重试一次，HTTPS 证书校验
    保证无注入风险

## [0.9.3] — 2026-10-20

> **手选节点不再被静默切回 auto**：修复 PROXY 组/地区组内手动选择节点后，
> 被健康守卫故障转移静默覆盖为 `auto` 的问题（当日日志八连发实录）；
> 并修复探测面端口段冲突导致节点表陈旧化、优选整场静默失效的次级故障。

### Fixed

- **PROXY 组手选节点不再被守卫自动切回 auto**（`probe/selector.rs` `probe/scheduler.rs` `probe/guard.rs`）
  - 根因链：守卫每 1s 实测生效链路叶子，连续 2 次失败即触发 `failover()`；其
    4c 分支（「地区组全灭 / 裸节点直挂顶层」）直接 `PUT /proxies/proxy → auto`，
    且**无任何手选保护**——`notify_user_selection` 旧实现只对被控组 `auto`
    记录 pin，PROXY 组与地区组的手选不留痕迹。用户手选 X → 守卫探到 X 失败
    → 顶层静默切回 auto，前端 15s 轮询同步显示「跳回 auto」
  - 日志实证（2026-10-19 09:21~09:30 共 8 次）：
    `[guard] proxy 无健康候选，顶层 proxy -> auto，交由优选接管（连续 2 次探测失败）`
  - 修复：user_pin 泛化为按组记录（`HashMap<group_tag, (node, at)>`），
    `proxy_select_node` 成功后任意组的手选都登记；守卫 failover 增加两层
    手选门控——4c 顶层回退在驻留窗口（hold_ms，默认 5min）内**一律禁止**；
    4b 地区组内切换仅「确认死亡」（连续失败判据）可越权，间歇性失败
    （窗口失败率判据）不得覆盖手选。新增 `GuardOutcome::UserPinned` 与
    `confirmed_dead` 判据传递，守卫切换成功后作废对应组的旧 pin
  - 根因报告：`docs/rootcause-manual-node-revert-to-auto-2026-10-19.md`

- **探测面端口段冲突后节点表不再永久陈旧**（`core/test_core.rs` `probe/scheduler.rs`）
  - 根因链：09:25 订阅切换（SKYLUMO 激活）后探测面常驻内核因 40040 段被占
    （`Address already in use`，冲突端口 40046→40063→40067 漂移，自愈重试
    69 次均失败）刷新失败——`refresh()` 的 `ensure_running() → reset_to()`
    顺序使整次刷新在建表前中止，节点表永久停留在旧订阅的 67 个节点，与内核
    260 成员零交集：AutoSelector 全天 `Hold：可选集为空`，守卫 4b 也永远找不到
    健康候选，只能反复落到 4c「切回 auto」
  - 修复：探测面端口预检候选段步长由固定 1000 改为 `max(480, 本批 count)`
    （按批宽排布、段间不重叠，262 节点时候选从 1 个扩到 4 个），并新增上界
    `candidate + count <= 吞吐段起点`（同时消除旧实现允许探测面越过 41040
    与吞吐段重叠的潜在缺陷）；`refresh()` 与自愈重启的端口映射改用
    `ensure_running()` 返回的**实际基址**（旧实现硬编码 40040，一旦漂移全部
    探测打到死端口），漂移时按同序重建 `port_of` 并 WARN 留痕

### Changed

- 守卫 4b/4c 故障转移切换成功后调用 `selector.clear_pin(group)`：被切换组的
  手选 pin 记录的选择已不存在，保留会在后续匹配中误导判断

## [0.9.2] — 2026-10-10

> **批量任务反馈与测速健壮性**：批量解锁/测速的进度改到逐节点，吸底进度区修掉
> 浅色模式下的暗色残留，并处理掉当日运行日志暴露出的三处问题。界面版本号不再写死。

### Fixed

- **批量解锁检测进度改逐节点上报，吸底 Dock 配色主题化**（`8880208`）
  - `unlock_check` 主路径原把整批结果攒进 `batch_results`，等 JoinSet 排空且
    `core_manager.stop()` 之后才逐条 emit。`TEST_CORE_BATCH_SIZE` 已从 32 提到 480
    （一轮装得下整个订阅），攒批发因此从「等 32 个节点」变成「等整轮跑完」——367
    节点在收尾前前端零更新。现改为 `join_next` 循环内每节点完成即发，与吞吐测速同型
  - 吞吐测速与解锁批量启动时不铺节点级状态，旧结果在整批期间顶着「已完成」的观感
    （延迟批量早有 `testingLatencyNodes`，另两条缺）。三条链路统一为：点击即把本批
    tags 铺进 `testingNodes`/`checkingNodes`，每条结果事件撤掉对应节点，终止事件兜底
    清未出结果的（被后端过滤的公告/失效节点），启动失败两分支回滚
  - `BatchTaskDock` 背景引用的 `--bg-surface-glass` 在 tokens.css 深浅两套里都没有
    定义，恒命中硬编码的 `rgba(18,18,20,0.85)` 回退，浅色主题下整条吸底区仍是暗色。
    改用 `--layer-2` + `--blur-panel`（卡片本体是 `--layer-1`，差一档才分得开层次）
  - `plan_batches` 与 `unlock.store` 注释里的「32/批」按 480 现状更正

- **test-core 端口预检带出 OS 错误，测速首包超时单独收口**（`939faff`）
  - `check_ports_free` 只回 bool，调用方据此把任何 bind 失败一概说成「测试端口被
    占用」。改为 `port_conflict` 返回 `(端口, OS 错误)` 并写进失败信息；预检从「一次
    占住 count 个监听 fd」改为逐端口 bind→放；偏移搜索由 3 段扩到 12 段 × 2 轮
    （第二轮前等 200ms）——超出即整批降级 selector 轮换，代价是切用户出口
  - 下载/上传「等响应头」一步单独收在 `duration+1` 秒：到本地 mixed 端口的 TCP 连接
    是瞬成的，卡住的一定是节点出站，原先每个源都白等满 client 的 `duration+5` 整体
    超时，死节点一轮 4 源实测 31s/节点，批量并发 1 时按订阅规模线性放大
  - `speedtest_run_latency` 的 `dscacheutil` 刷新改走 `spawn_blocking`：其内部是
    `Command::output()` 同步等子进程退出，直接在 async 命令里调用会占住 tokio worker

### Changed

- **界面版本号改为构建期派生**（`8bbca48`）：`src/router/index.ts` 的首页标题曾写死
  `Auroweave v0.1.0`，此后真源一路走到 0.9.x 而界面无感——`npm run version:check`
  只比对 manifest 与锁文件，看不见前端字符串。现由 vite `define` 注入
  `__APP_VERSION__`（构建期读 `package.json`），并补 `tests/unit/app-version.test.ts`
  钉住这条不变量
- **`CONTRIBUTING.md` 版本号规范补明**：修复类改动与版本号迭代必须落在**同一次提交**，
  不留到发版再补（本轮 0.9.2 就是两个 fix 提交漏升版后补的）

## [0.9.1] — 2026-10-07

> **0.9.0 之后的稳定性修复**：自动切换、内核生命周期与节点管理界面三组缺陷修复，
> 加一轮复盘补修的六处「机制到位、触发点缺失」。

### Fixed

- **自动切换稳定性：手选保护、pin 节流、切换互斥、管线补建**（`6cf508c`）
  - 手动选点不再在一两个 tick 内被优选覆盖：`proxy_select_node` 通知 `AutoSelector`
    记录用户 pin，驻留期（`hold_ms`）内常规优选不得越过，仅故障转移可越过；
    `decide` 在当前节点缺少新鲜结果时改判 Hold——旧行为是「有候选就切」
  - pin 节流：仅当内核当前选择发生变化时才 `pin_active`（立即探测新选择），稳态走
    `touch_active` 只维持 Active 层不归零到期时间——此前当前节点被 1Hz 探测
    （60 倍配额）且每 tick 全量拉 `/proxies`，构成自持循环
  - `run_once` 全程持 `switch_lock`：探测 tick 与守卫故障转移并发进入时不再双重 PUT 连切
  - `ensure_pipeline` 幂等入口：启动阶段 refresh 失败后，由订阅刷新与 settings 分组配置
    变化补齐调度循环/选点器/守卫——此前自动切换会整场静默失效直到重启应用；
    refresh 改为「先 `ensure_running` 后 `reset_to`」，拉起失败不再把新节点全部打入指数退避
  - 守卫区分 ClashAPI 不可达（`DelayTestError::Transport`，跳过、不计失败、不写表）
    与节点失败（按 504/503 映射 `FailureClass`）；`NoCandidate` 仅在状态变化时告警
  - 测速隔离：单节点/批量测速走 selector 降级路径时挂起 `AutoSelector` 与守卫，
    还原失败重试一次；手动测延迟失败改记 `record_manual_failure`（不进退避）
  - 抗抖动选点：`best_of` 与当前节点取值改用近期样本中位数（`stable_rtt`），
    抖动节点的单次离群低值不再夺得最优
  - 「分组测速设置」的 interval/tolerance/url 经 `pipeline_configs_from_settings`
    首次真正被消费（此前 UI 有入口、后端不消费）；`ClashApiClient` base_url 动态化，
    改端口后选点器与守卫立即生效

- **内核生命周期与配置层：崩溃自愈、原子写、remote DoH 强制项**（`2d2a527`）
  - 崩溃自愈：sidecar 退出监听检测到非主动停机的退出后按 1s/4s/16s 有限次退避自动重启
    （复用最近配置路径，`intentional_stop` 防误重启，用尽后交由 proxy_guard 收敛）——
    旧实现只把状态置回 Stopped，用户「无声无息失去代理」
  - 服务模式同型 supervisor：`crates/auroweave-svc` 的 CoreManager 补生命周期串行锁，
    并发 `RELOAD_CONFIG` 不再双 spawn/状态说谎；服务模式不再依赖 GUI 兜底
  - Windows：`stop_direct_tun_task` 移出 run_mode 分支判断之前（该函数按进程名强杀
    aurodaemon/sing-box，无条件调用等于每次变更先杀系统服务）；服务 IPC 就绪等待放宽；
    TUN 计划任务超时降级前先清场防双内核；服务模式失败回退增加自动恢复
  - remote DoH 强制项：`canonical_remote_doh_server_value` 共享 helper，server 为域名时
    自动补 `domain_resolver`（依据 `docs/sing-box_docs/dns/server/https.md`），URL 形态
    自动剥离；`ConfigBuilder::build` 与 `rebuild_config_from_settings` 同源
  - `auto` 组 `interrupt_exist_connections: true`：故障转移后挂在死节点上的存量连接
    立即重建，不再等 TCP 超时（手动组保持 false）
  - `settings_save` 改按配置内容哈希判定是否重启内核——字段白名单曾漏掉 DNS/分组等字段，
    导致「改了静默不生效」
  - 订阅链路 config.json 改原子写且序列化失败即报错（旧实现 `unwrap_or_default` 可写入
    `null`）；IPC 客户端加整体超时（GET 10s / RELOAD 30s），守护循环不再被服务端 hang 冻结

- **节点管理界面与 WebSocket 通道稳定性**（`cd79e95`）
  - `proxy.store` 的 `fetchGroups` 补 catch：IPC 超时不再炸断 `onActivated` 链——这正是
    15s 轮询定时器未创建、后续初始化全部被跳过的根源；`refreshGroups` 仅在结构或 `now`
    变化时换血，消除每 15s 的全量重算与 RegExp 空跑；RegExp/关键词匹配预编译出节点循环
  - `subscription.store` 导入/刷新/激活后清缓存并按原缓存键补拉节点，订阅变更后
    `custom:*` 虚拟分组不再渲染陈旧节点池
  - `ProxiesView` 的 `onActivated` 逐段兜底；切组失败回滚选中分组，不再显示误导性
    「暂无可用节点」
  - `speedtest.store` 以 `initDone` 哨兵等待未完成的 init（监听注册须先于 invoke），
    已完成时不让出微任务以保住 0/total 进度同步契约；测速操作补错误 toast 与收尾保护
  - `DnsPanel` 的 DoH 地址输入做规整校验（URL 形态剥离、IPv6 兼容），主备同址提示后
    不再继续保存

- **复盘补修：六处「机制到位、触发点缺失」**
  - `clash-ws`：secret 拉取失败此前只有模块加载那一次预热，此后三条 WS 每次重连都裸着
    出去（启用鉴权时全部 401）。现在构建 WS URL 时若 secret 仍缺失就地触发补齐，且
    `success=false` 不再把空串写入缓存（空串会让 `!== null` 短路所有后续重试）
  - `proxy.store`：`selectNode` 的序列号守卫此前写在 `await fetchGroupNodes()` 之后，而
    `fetchGroupNodes` 内部已无条件写过 Map，过期回拉照样覆盖乐观状态、闪回依旧。
    过期判定移到写入点
  - `probe::ensure_pipeline`：选点器已存在时提前 return，跳过了守卫补建——「守卫按需
    补建」只在选点器新建那一路成立。两条路径现在都走到；并加入口锁，避免订阅刷新与
    settings 保存并发各建一个选点器（守卫槽里会留下被弃用的那个，其 `switch_lock`、
    手选 pin、挂起标志与在跑的选点器脱钩）
  - `sidecar`：崩溃监督器此前只在取 `lifecycle_lock` **之前**查 `intentional_stop`，
    而 `stop_silent` 正是持该锁置位——退避窗口内的主动停机会被复活（拿到锁后只复查
    status，而主动停机后的 status 同样是 Stopped，区分不了两种来源）。现在锁内复查
  - `sidecar`：重启额度改为**跨崩溃事件**计数、内核活满 300s 才复位（与 svc 侧同型）。
    旧计数只在单次事件内有效，「拉起→几秒再崩」的循环每轮都能拿满 1s/4s/16s 重试
  - Windows 残留清理：`stop_direct_tun_task` 读 `svc.pid`/`singbox.pid`，但全仓没有
    写入方，恒退化为按进程名子串强杀——服务模式宿主同为 `AuroDaemon.exe`，等于把用户
    正在用的系统服务打死且不会自复位。现在提权计划任务模式（`run-task`）落这两个
    PID 文件并在正常收尾时清除；读取侧先校验该 PID 当前镜像名（PID 文件天然滞后且
    Windows 会复用 PID），按名兜底时排除 SCM 服务宿主，服务在跑时不按名强杀 sing-box

### Tests

- 新增 `tests/unit/clash-ws-secret.test.ts`（secret 补齐触发点与非空 token 最终带出）、
  `tests/unit/proxy-select-node.test.ts`（过期回拉被丢弃 / 未超越的回拉正常写回）、
  `src-tauri/src/probe/mod.rs` 内 `pipeline_config_tests`（分组设置到探测面与选点面的
  映射、tolerance/interval 夹紧、空 URL 保默认、只有 auto 组有落点）
- 基线：`cargo test --workspace` 228 passed / 7 ignored，`vitest` 12 文件 60 用例，
  `vue-tsc --noEmit` 无错误

## [0.9.0] — 2026-09-29

> **探测面重构与系统代理正确性修复**：把节点延迟收敛为唯一真相源，
> 消除冗余探测对用户流量的争抢；同时修掉三处会导致「整机断网」或
> 「代理永不还原」的严重缺陷。本版本首次真正发布 Release，
> 应用内自更新自此可用（此前 tag 齐全但无 Release，`latest.json` 404，
> updater 静默判定为「已是最新」）。

### Fixed

- **节点优选效率与网络稳定性重构**（370 节点规模实测驱动）

  问题根因：8 个 urltest 策略组每轮发出 **805 次探测**（唯一节点仅 370，冗余 54%），
  且所有组 `interval` 相等 → 每 180s 一次探测脉冲。探测经**主实例**出站发出，与用户
  流量争抢连接资源，实测 `singbox.log` 出现 **338 次**
  `outbound/urltest[auto]: failed to create session: context deadline exceeded`
  （每次 15.2s，github.com / bing.com 等真实域名）。同时前端批量优选因「所有失败统一
  退避 400ms 重试一次」而耗时翻倍，**7 天未跑完一次**。

  实测依据（sing-box 1.14.2 / macOS-arm64，372 节点真实订阅）：
  - 常驻探测面 372 节点启动 **145ms**、全部 372 个专属端口就绪；节点集未变时
    指纹命中 **1.5ms** 零重启（旧 `TEST_CORE_BATCH_SIZE=32` 需拉起 12 次进程）
  - 64 并发探测期间主实例 mixed 端口响应 **112ms**（探测与用户流量彻底隔离）
  - `OTHER` 地区组占比 **79.3% → 3.2%**，地区组 7 → 33

  具体改动：
  - **`auto` / 地区组 / 自定义组由 `urltest` 降级为 `selector`**，内核不再发任何
    健康检查，探测量归零。选点改由应用侧 `AutoSelector` 依据节点表经 ClashAPI 下发；
    `store_selected` 随 `cache_file.enabled` 默认生效（实测切换后重启内核仍保持选择），
    故断网暗窗不因降级而变长
  - **新增独立探测面**（常驻 test-core，端口段 40040+）：与数据面物理隔离，
    分层间隔（Active 60s / Standby 300s）+ 哈希抖动 + 指数退避（上限 1h），
    取代原先「每轮全量重测」——消除探测脉冲是本次收益的根
  - **新增健康守卫**：每 1s 经主实例 `GET /proxies/{node}/delay` 检测**当前节点**
    （用户真实路径），连续 2 次失败即触发故障转移。实测端到端 **223ms** 完成
    `DEAD → GOOD` 并经内核确认
  - 修正**失败不清延迟**的缺陷：此前节点失效后仍携带旧 `rtt` 参与评选并被持续选为
    最优，故障转移完全不触发
  - 区分**常规优选与故障转移**：后者绕过驻留期与增益阈值——迟滞只该管「两个健康
    节点比谁快」，不该管「当前节点是否还活着」
  - **失败按分类退避**：仅 TLS 类瞬态错误立即重试；超时/不可达/DNS 属确定性失败，
    直接判失败交由探测面按分类退避，消除「超时重试仍超时」的耗时翻倍
  - **探测超时改为按节点自适应**：全局固定超时无法区分「节点已死」与「节点天生慢」——
    实测 1756 样本（p50=802 / p90=1402 / p99=2390 / max=2975ms）下，
    取 1500ms 误杀 6.4%，取 5000ms 虽零误杀却让每个高速节点的故障检测多等 3 秒。
    改为 `timeout = clamp(3 × 节点自身 RTT, 2000ms, 6000ms)`，并叠加：
    · 全局 EWMA 先验（α=1/16 + 单次最多抬升 1/3 的封顶）为「从未探测过的新节点」
      提供初始基线——α 取 1/16 而非 1/4，因单次离群观测在 1/4 下会把先验
      从 800 拉到 2850（+256%），会让整批新节点集体用错超时
    · 连续失败时收紧 1 倍（失效节点往往立即失败，无需等满余量）
  - **上下界由 fleet 中位数 × 比例导出，而非写死毫秒数**——这是「换一家机场
    也能自适应」的关键：绝对值只对采样时那一家有效。fleet 50ms → floor 100ms
    （快节点快速判定）；fleet 800ms → floor 1600ms（慢节点不被自身速度误杀）
  - **自动区分「天生慢」与「抖动大」**（`LatencyProfile`，中位数 + p95 离散度，
    非均值——均值会被离群点拉高把抖动误读成慢）：
    · 天生慢（稳定地慢）→ 放宽上限，否则会被系统性误杀
    · 抖动大（中位快、偶尔冲高）→ 维持严格倍数，固定余量挡不住离群抖动
    · 每个节点维护最近 8 个成功样本自行判定，用户无需配置任何参数
    · 实测本机 203 个节点：Stable 152 / Jittery 50 / RelativelySlow 1
    · 样本不足 5 个时不下结论（`Unknown`），保守用基准倍数——宁可少优化，
      也不能在信息不足时做错误判断
  - **样本累积 + 经验分位数替代固定倍数**（「用得越久越准」的落点）：
    · 每节点环形缓冲 8 → **32** 个样本。经验分位数的分辨率由样本量决定：
      8 个样本时 p95 实际等于最大值，一个离群点就顶满超时。实测本机 341
      节点样本数 p50=5 / max=13，从未达到 20，故此前任何分位数推导都不可靠
    · 样本**持久化**到 `probe_state.rtt_samples`（新增列，ALTER 兼容既有库）。
      若只留内存，用户每次重启都退回「样本不足」，永远无法收敛
    · 样本 ≥20 时改用 **经验 p95 × 1.2** 替代固定 3×median。实测 203 节点
      中 `3×median / 经验p95` 的中位数为 1.78——固定 3 倍对 87% 的节点都
      过于宽松，意味着白等：巴西节点 p95=1371ms 却要等 2682ms 才判失效。
      门槛取 20 而非更小：经验分位数的分辨率由样本量决定，n<20 时 p95 索引
      恰落在最大值位置（n=12 → 索引 11 = max），等于「拿单个离群样本当下限」，
      比固定倍数更不稳；20 是 p95 首次取得真实分辨率的位置。样本不足 20 个时
      继续走固定倍数（经验分位数不可信时保守优先）
    · 边界由 fleet 中位数 × 比例导出，另有 500ms 绝对兜底，防止超时塌缩
    · **全部阈值改用相对量纲，不含任何绝对毫秒常数**。早期版本用
      「中位 > 1500ms 算慢」「floor = 2000ms」等绝对值，是照某一个机场的样本
      反推的：欧洲订阅（median 50ms）会因 floor=2000ms 而让 50ms 的节点白等 4s，
      「慢」分支则永远不触发。现改为
      `jitter = (p95−median)/median`（无量纲）与
      `rel_slow = median / fleet_median`（与订阅整体对比），
      上下界由 `fleet_median × 比例` 导出。实测三种订阅：
      欧洲快线 500ms / 本机订阅 2400ms / 跨太平洋专线 4500ms
  - 探测超时 / 退避基准改由用户在「分组测速设置」的 interval 配置驱动
    （Active 层固定 60s 不接受覆盖）
  - **节点表持久化**（新增 `probe_state` 表）：重启后不必全量重探
  - **地区识别修复**：原仅识别 6 国，372 节点中 295 个（79.3%）落入无地理意义的
    `OTHER`；改为数据驱动的国旗 + 中文关键词 + 英文 token 三级匹配。注意本订阅用
    🇨🇳 前缀标注港台节点，故中文关键词须优先于国旗
  - **订阅刷新不再串行触发 8 组测速**（实测耗时 23s，且阻塞在「网络已重载、组尚未
    选出节点」的窗口——正是用户感知「恢复网络慢」的时段）
  - **不再触发内核组级补偿重选**：前端刚探完 370 节点后又让内核全量重探一次，
    探测量翻倍
  - **组 tag 不再当节点测**：对 selector/urltest 等组取 delay 得到的是「组当前所选
    节点」的延迟，写库后被当成该节点结果（历史库中确实出现过 `auto` / `SG-auto`
    两条组 tag 记录），后端新增兜底过滤
  - 修复测试用 sing-box 进程在断言失败时泄漏（清理前移至断言之前）

### Changed

- 端口布局拆为三段互不重叠：探测面 `40040+` / 吞吐测速 `41040+` / 单节点 `42040+`。
  原三者共用 40040，常驻探测面会与短命吞吐测速抢端口；测试配置文件亦按段分离，
  避免互相覆盖节点集
- 侧栏地区分组识别由「type 为 urltest」改为「tag 以 `-auto` 结尾」——所有组降级为
  selector 后，按 type 判定会导致地区分组从侧栏整体消失

### Added

- **`npm run build:install`**：一条命令完成「打包 + 安装到当前系统」，
  Windows / macOS / Linux 自动分流（NSIS `/S` 静默提权 / 覆盖
  `/Applications` 并去 quarantine / apt·rpm·AppImage）
- **`npm run version:check` / `version:set`**：版本号治理工具。
  版本号从 8 处散落收敛为 2 处真源（`package.json` 与 `Cargo.toml` 的
  `[workspace.package]`），`tauri.conf.json` 改为直接读 `../package.json`，
  成员 crate 用 `version.workspace = true` 继承

### Fixed（工具链）

- **`build:install` 产物目录定位错误**：脚本原硬编码
  `src-tauri/target/release/bundle`，但本仓根 `Cargo.toml` 是 workspace，
  cargo 把 target 统一放在**仓库根**的 `target/release/bundle`。
  结果 `--skip-build` 在有真实产物时仍报「未找到 Auroweave.app」并以
  exit 1 退出——该脚本自 0.8.0 引入起就从未在真实产物上跑通过
  （当时仅用 `/tmp` 沙箱假 bundle 验证，恰好掩盖了路径错误）。
  改为以 `cargo metadata` 的 `target_directory` 为准
- **CI 产物路径同步修正**：`release.yml` 的 `BUNDLE` 同样指向
  `src-tauri/target/...`，在 workspace 布局下取不到产物
- **自更新静默失效**：tag 齐全（v0.1.0~v0.8.0）但**从未真正创建 Release**，
  `releases/latest/download/latest.json` 返回 404，updater 插件据此判定
  「无更新」——用户点击检查永远显示「已是最新」且不报错。
  另修正 updater endpoint 指向改名前的旧仓库地址

---

## [0.8.0] — 2026-09-27

> **升级 Tauri 2.12 并实现软件自更新**：接入 `tauri-plugin-updater` +
> `plugin-process`，设置端新增「应用版本与自动更新」卡片，
> 支持检查新版本、签名校验、下载进度与重启生效全流程。

### Added

- **软件自更新闭环**：设置 →「高级与内核」→「应用版本与自动更新」可检查
  Auroweave 新版本并一键下载安装。阶段机
  `idle → checking → downloading → installing → ready → 重启`，
  下载进度实时显示（拿不到 Content-Length 时隐藏百分比，避免"已下 20MB 进度 0%"）。
- **更新签名校验**：生成 minisign 密钥对，公钥写入 `plugins.updater.pubkey`，
  更新包签名不通过则拒绝落盘。私钥存放于 `~/.tauri/auroweave.key`（不入库）。
- 设置端新增「应用版本与自动更新」卡片与侧栏下载角标（面板切走后仍可见进度）。
- 新增 `appUpdate.store.ts`（应用级单例，切 tab/切页进度不丢）、
  `api/appUpdate.ts`（插件封装层）、`AppUpdateInfo` 类型。
- 新增 16 项自更新状态机单测，覆盖"已是最新/发现新版本/网络失败/下载失败/
  待重启不自动重启/chunked 传输百分比为 null/无句柄时拒绝下载"等路径。

### Changed

- **Tauri 升级至 2.12.0**（CLI 2.11.4 → 2.12.0，`tauri` crate 2.11.5 → 2.12.0，
  `tauri-build` 2.6.3 → 2.7.0），并新增 `tauri-plugin-updater` 2.13.0、
  `tauri-plugin-process` 2.4.0。
- updater 配置从 v1 的 `bundle.updater` 迁到 v2 的 `plugins.updater`
  （前者在新版 `tauri-utils` 中已无对应字段，会直接导致构建失败）。
- `bundle.createUpdaterArtifacts` 由 `"v1_signed"` 改为 `true`
  （该字段只接受布尔或 `"v1Compatible"`，产出 v2 已签名产物）。
- 自更新改为"所见即所装"：`checkAppUpdate` 同时返回展示信息与插件 Update 句柄，
  安装时原样传回，不再二次 `check()`，避免"确认 0.8.0 却装上 0.8.1"。

### Fixed

- 补齐 `updater:default` 与 `process:allow-restart` 权限声明：
  缺少时 `check()` 会被 ACL 拒绝、安装完成后无法重启。
- 下载进度跑满后自动转入"正在安装"阶段：此前 `installing` 只存在于类型
  与计算属性中、`setStage` 从未被调用，UI 会一直停在"下载 100%"，
  用户以为卡死而重复点击（安装包动辄数十 MB）。
- 未检查更新或已 `reset()` 时发起安装会明确失败，不再复用上一次的
  Update 句柄下载用户已放弃的版本。

---

## [0.7.0] — 2026-09-27

> **代理接管正确性与内核 1.14.2**：系统性修复系统代理接管的"假成功/误关/断网"问题，
> 完成 sing-box 1.14.2 适配与内核路径收敛，并补齐一键打包安装与版本号治理工具链。

### Added

- **`npm run build:install`**：一条命令完成「打包 + 安装到当前系统」，按平台自动分流
  （Windows：NSIS `/S` 静默安装并自动 UAC 提权，无 NSIS 时退到 MSI `msiexec /qn`；
  macOS：关闭运行中实例后覆盖 `/Applications/Auroweave.app` 并清除隔离属性；
  Linux：`apt-get` / `dpkg` / `rpm`，无包管理器产物时 AppImage 落到 `~/.local/bin`）。
  支持 `--skip-build` 仅重装上一次产物。见 `scripts/build-install.ts`。
- **版本号治理工具链**：`npm run version:check` 校验 8 处版本号（`package.json` /
  `package-lock.json` ×2 / `tauri.conf.json` / 两个 `Cargo.toml` / `Cargo.lock` ×2）
  是否漂移，`npm run version:set -- <x.y.z>` 一次性写入并回读校验。
  以 `package.json` 为唯一真源。见 `scripts/version-sync.ts`。
- 节点出站开启 TCP Fast Open；`dns.cache_capacity` 提升至 4096（内核默认仅 1024）；
  嗅探器限定为 http/tls/quic/dns 四种（默认全开 11 种）。
- 新增 3 项回归测试守护内核升级与 `balance` 组优化不被回退。

### Changed

- **内核升级至 sing-box 1.14.2**（1.14.0 → 1.14.2，含 77 个修复提交）。
  与本项目直接相关的包括：策略组内 UDP 域名目的地丢失、DNS 去重未遵循查询超时、
  隐式默认 DNS/出站跳过初始化阶段、FakeIP reset 缺 bucket、损坏 cache 文件崩溃、
  HTTP sniffer 把 IP 字面量误存为域名、早期握手未透传策略组、读循环空转。
  全部为零配置变更的向后兼容修复。
- `balance` 组由 `urltest` 改为 `selector`（原与 `auto` 成员完全相同却重复发健康检查，
  每轮探测请求 1175 → 805 次，降幅 31.5%），语义调整为「地区聚合」。
- 内核日志级别 `info` → `warn`；日志写入改为长连接文件句柄，轮转检查降频至每 256 行一次。
- sing-box 二进制路径收敛为唯一真源（`core_paths::resolve_core_binary`）；
  内核版本查询附带提权状态，统一 `getSingboxVersion` 单一真源。
- 全站替换硬编码颜色为 design tokens 并修正令牌误用；Canvas 图表改用正确取色方式。

### Fixed

- **关闭代理后整机断网**：关闭代理未清理 `127.0.0.1` 代理残留，导致整机无网络出口。
- **系统代理"假成功"**：开启/关闭路径缺少回读校验，命令返回成功但系统代理实际未生效；
  接管前未快照用户原代理配置，关闭时无法还原字段。
- **误关用户自有代理**：守护自动清理前缺少代理归属判定，会关掉非本应用写入的代理。
- **TUN 接管双开窗口**：TUN 接管后未强制关闭系统代理，导致双实例同时生效。
- **节点域名解析绕过 `dns.rules`**：`route.default_domain_resolver` 在 sing-box 1.14 中
  会使出站解析固定绑定单一 DNS transport 并跳过全部规则匹配，导致 dns.rules 中的
  节点域名主备对冲链从未生效。改为每个出站显式携带 `domain_resolver`
  （节点 → bootstrap 直连 DoH，direct → local），并移除该 route 字段。
- **应用级流量统计全部记为 Unknown**：内核仅在存在 process 规则时才做进程搜索，
  App-Matrix 为空时 ClashAPI `processPath` 恒为空串。显式开启 `route.find_process`。
- **服务模式下内核在线升级完全不可用**：`bin/` 被 installer 以 SDDL 锁为只读，
  GUI 进程无写权限。新增 `apply-core` 子命令由服务提权落盘，沿用 updater 同等安全强度
  （源路径白名单 + 复制后 SHA-256 复验防 TOCTOU + 文件名自生成 + 成功后回收历史内核）。
- 下载脚本的 `AbortSignal.timeout` 是整段请求总时限，80MB 内核包在偏慢网络下必然超时；
  改为空闲超时并支持断点续传与重试。
- 内核级配置校验测试不再硬编码版本号（漏改会静默跳过校验），改为复用
  `core_paths::resolve_core_binary`，找不到内核时显式失败而非跳过。
- 修正聚合状态的多选语义、批量任务状态与测速结果展示、自定义/地区分组样式不一致。

---

## [0.6.0] — 2026-09-26

> **DNS 1.14 规范化与设置体系收敛**：按 sing-box 1.14 规范重构 DNS 链路并落地 Fake-IP 双模式，
> 设置中心完成面板拆分与样式复用，测速与节点列表交互重做。

### Added

- **Fake-IP / 真实 IP 双模式**：DnsPanel 新增模式切换器与即时持久化，默认 `198.18.0.0/15`；
  开启 `cache_file.store_fakeip` 持久化映射至 `cache.db`。
- **多源测速与统一延迟统计**：多测速源接入，延迟口径统一。
- **内核升级进度上报**：真实百分比与阶段显示在按钮上，切页/切 tab 不丢失进度。
- 节点工具栏整合，批量任务按可见节点执行；批量任务补按钮锁定、取消反馈与进度占位。
- 订阅原始数据 Base64 解码明文化，自定义分组规则即时重载。
- 新增「首页显示」设置面板（统计胶囊显隐）；补全缺失设置项并修复深链高亮。

### Changed

- **按 sing-box 1.14 规范重构 DNS 链路**：依据 `default server cannot be fakeip` 约束，
  保持 `dns.final` 指向 remote，通过 `dns.rules` 规则尾部接入 fakeip 路由分发。
- 设置中心抽离独立测速与解锁面板，复用快捷键/测速/设置面板通用样式，补齐主题令牌。
- 审计连接监控与悬停暂停交互增强，路由分流组件与公共样式优化。
- 节点列表、工具栏交互与分组及区域规则管理重做。
- 自定义真实组挂到 `proxy` 主组策略组区，并在配置重建后同步分组。
- `TaskDock` 重构为自适应泊坞栏。

### Fixed

- **内核重载后 DNS 缓存残留导致节点连通性故障**：开启 fakeip 持久化根治，
  并新增 `flush_system_dns_cache` 支持轻量安全清理 macOS 本地 DNS 缓存。
- **代理回环死锁**：节点域名对冲链注入 `disable_cache` 并增加直连兜底。
- **macOS TUN 模式 TCC 权限与 Dock 图标问题**；优化 Clash API 连接池复用。
- 解析器补充 sing-box 节点与 VLESS Reality 校验；保持生成配置引用有效。
- 暴露配置重建失败（此前静默失败）；订阅详情预览改为反映真实运行配置。
- 托盘双排网速显示稳定化；自定义分组与地区分组样式统一。

---

## [0.5.0] — 2026-09-21

> **M13/M14 智能分流 v2 与配置编辑器**：分流判定从 geosite 域名名单制升级为解析结果归属制，
> 并为高级用户手改 `config.json` 提供带校验与安全写回的内置编辑器。

### Added

- **M13 智能分流 v2（plan-P）**：DNS `evaluate`/`respond` 响应级分流——
  向国内 DNS 发查询并按答案 IP 归属（`match_response` + `geoip-cn`）决定直连或走代理，
  判断依据从"域名归属"（静态滞后）变为"解析结果归属"（动态实时）。DnsPanel 仅暴露预设开关。
- **M14 配置编辑器（plan-Q）**：
  - Q1：导出 JSON Schema 并在配置生成三路径统一注入 `$schema`，
    用户在外部编辑器（VS Code + JSON Schema 插件）即得字段级补全与校验。
  - Q2：内置编辑器，保存前双重校验（JSON 语法 + `sing-box check`），
    L1/L3 双重校验 + 安全写回 + 纯重启链，**check 不过绝不写回**。
- AdvancedPanel 新增「导出 JSON Schema」入口。
- 判据设置 UI 补全；解锁检测排序键与筛选片（补提交 v1 UI 批次遗漏文件）。

### Changed

- 上下行并行测速开关（O-6）：单节点耗时约减半，默认关闭以保精度。
- `sing-box schema` 产出 444KB Draft 2020-12 schema，含全部 14 个顶层配置段与完整 `$defs`，
  且反映当前构建实际包含的功能（比官方在线 schema 更贴合本地裁剪构建）。

### Fixed

- 吞吐测速迁至 test-core 实例，默认串行保数值、零打扰。

---

## [0.4.0] — 2026-09-08

> **M11/M12 零打扰架构与优化专项**：批量解锁检测从 selector 轮换升级为独立
> test-core 实例（N 入站/N 出站/inbound 路由钉死），用户流量全程零打扰；
> 随后以优化专项收尾三源遗留。

### Added

- **AI 服务解锁检测 v1**：判据分类器 + 检测引擎 + `unlock_history` 持久化；
  NodeCard 服务徽章、批量入口、排序筛选。
- **解锁检测 v2**：自定义分组 unlock 匹配 + 虚拟分组展示链路。
- **test-core 测试内核实例（plan-N，N-1~N-5）**：拉起短生命周期第二 sing-box 进程，
  配置 N 入站 + N 出站 + N 条 inbound 路由规则，每个被测节点分得专属本地端口，
  端口流量被规则钉死到对应节点出站——主实例、主 selector、用户流量全程零打扰，
  测试结束杀掉 test-core 一切归零。含吞吐测速迁移。
- 优化专项（plan-O，O-1~O-8）：三服务并行探测腰斩单节点耗时、429 容错、
  历史数据 90 天保留期 + 订阅删除联动。

### Changed

- 大列表虚拟化、语义转换结果缓存（每秒 2400 次正则降为指纹命中复用）、
  `/proxies` 快照缓存、测速攒批、托盘节流。
- `BatchProgressCard` 共享组件抽取；EmptyState 统一空态组件 + Toast emoji 清除。
- 单位与格式单源化（`formatBytes`）。

### Fixed

- **解锁检测批量期间用户流量被带着轮换出口**：长连接服务因 IP 跳变被踢下线，
  体感"能上网但很不稳"——由 test-core 架构根治。
- 实测修正 test-core `dns.servers` 配置导致的 FATAL；全局互斥 + 单节点端口避让。
- 节点速率 8 倍数值偏差（后端值实为字节/秒）。
- 语义缓存命中时流量计数冻结首拍；测速历史趋势表误含纯延迟行、延迟攒批非单事务。
- 全站 UI glyph 清零 + EmptyState 硬编码色 token 化。

---

## [0.3.0] — 2026-09-05

> **M7/M8/M9：sing-box 1.14.0 升级与专项审查**：升级内核并消化新能力，
> 系统性清偿 P0 功能缺口、审计修复模式矩阵缺陷、做全链路性能优化与 UI 一致性长尾。

### Added

- **sing-box 升级至 1.14.0 正式版**，启用 `store_dns` 持久化（重启后域名解析无需冷启动）。
- **协议面补齐**：TUIC / Snell / hysteria 解析、multiplex、hy2 端口跳跃 1.14 新参数透传、
  原生 AnyTLS 解析与伪节点智能过滤。
- **DNS/TUN 1.14 能力落地**：`optimistic` 缓存、查询超时、可配置 DoH、
  TUN `dns_mode` 显式化、mDNS 局域网域名解析（`neighbor_domain`）。
- **P0 缺口清偿**：
  - 多订阅同时启用（激活互斥改为聚合开关）、订阅到期与流量阔达 macOS 系统通知。
  - 开机自启真实落地（`tauri-plugin-autostart`）、全局快捷键真实注册、
    DNS/TUN 设置面板可配置化。
  - 规则集手动强制更新与缓存状态展示、测速结果历史持久化（SQLite，重启不丢）。
  - 内核 sing-box 日志文件持久化（2MB 轮转）、节点置顶收藏（星标恒排最前）。
  - **系统代理守护**：外部篡改自动恢复，期望状态仲裁防打架。
  - **连通性与出口检测**：双路径探测判定流量走向与直连泄漏。
- 规则集远程订阅化（`remote` + `initial_path`，内核自动更新）。
- 全局确认弹窗统一：9 处原生 `confirm()` 替换为玻璃风格 `ConfirmDialog`。
- 首页新增当前节点延迟、出口 IP 归属地国旗；流量图配色统一。

### Changed

- **内核拉起 1.5s → 230ms**（实测）；SQLite 启用 WAL 模式 + `settings.json` mtime 缓存。
- 订阅面板双入口收敛，修复语义漂移。
- 内置区域扩充至 56 个并增加按洲划分；主策略组增加负载均衡、分组配置编辑、
  自定义区域管理。

### Fixed

- **加固 Windows 服务安全链**，阻断本地提权到 SYSTEM 的完整攻击面。
- **引入原子写入与持久化锁基础设施**（`fs_utils`：`atomic_write` 临时文件 + rename、
  `acquire_persist_lock` 全局串行化读-改-写），杜绝崩溃时半写损坏；
  CSP 由 `null` 改为严格白名单，关闭 XSS 缓解缺口。
- **热重载假成功与测速错位**；补进程死亡检测与鉴权。
- **模式×代理组合矩阵缺陷**：DNS 模式门控、PATCH 假成功防护、双开告警。
- **TUN+rule 模式下谷歌不可访问**：添加 `prefer_ipv4` 策略。
- `rule-set` 的 `download_detour` 由 `proxy` 改为 `direct`，解决启动死循环。
- 订阅导入双路径互斥残留清除，多订阅语义全线一致。
- 拓扑画布当前节点显示错误（`selector` 应取 `now` 而非 `proxies[0]`）。
- InspectModal 25 处失效 Tailwind 类重写为项目 modal 体系；连通检测失败补 toast 反馈。

---

## [0.2.0] — 2026-08-22

> **macOS 平台化与代码结构治理**：打通 macOS 全链路（系统代理 / TUN / 数据目录 / 窗口），
> 并把四个千行级巨型组件拆分为模块化目录。

### Added

- **macOS 跨平台系统代理设置**（`sysproxy`），含 macOS TUN 提权流程优化。
- **Lucide 矢量图标体系与 `BaseIcon` 组件**，重构进程指纹与语义翻译规则。
- **原生托盘快捷菜单**、7.3pt 双排实时网速、全站 Emoji 规范化；
  AppKit 原生应用图标提取与托盘右键原生排版图标恢复。
- **独立订阅中心视图**（全屏极光），集成多源导入、流量看板与属性编辑模态框；
  后端支持 `User-Info` 流量解析、正则清洗与后台定时静默更新。
- 设置中心新增 **Sing-box 内核在线热升级**与配置项补全。
- 订阅配置三维多端查看器与节点列表联动。
- 能量核动画改为小米充电动画风格（彗星光带旋转）。

### Changed

- **巨型文件模块化拆分**（本轮最大工程债清偿）：
  `ProxiesView` 1268 行 → 主入口 180 行 + 6 组件 + 4 Hook + 1 数据文件；
  `TunPanel` 857 行、`DashboardView` 789 行、`StatsView` 669 行、
  `PrivacyPanel` 同样拆分目录化，样式全量替换为 design tokens。
- 控制胶囊提升订阅中心为一级入口，完成全站路由与快捷命令联动。
- 应用分流矩阵支持原生系统图标优先渲染；增强分流规则中心（自定义域名规则 +
  交互式拓扑画布）；重构安全审计中心（语义化流、悬停暂停、进程深度识别）。
- 首页流量图重构为经典对称上下双向镜像波形图。
- 全面接入 `BaseIcon` 矢量图标体系（设置中心各面板、节点分组徽章、测速大厅、审计页）。
- 页面切换添加 KeepAlive 缓存，避免状态丢失。

### Fixed

- **macOS 数据根目录改为用户级路径**，避免权限拒绝。
- **macOS 六大 UI 与逻辑问题**；重写红绿灯组件（渲染实际按钮、移除遮挡标题的设置按钮）。
- 修复 macOS 下 sing-box 二进制匹配失败与下载名称错误。
- **消除全部 Rust 编译器警告**；托盘主线程调度防闪退。
- 能量核旋转只转背景环、内容保持静止，消除 360 度回弹；`conic-gradient` 背景可见。
- 默认混合代理端口由 7890 改为 8890。
- `AuroDaemon.exe` 资源移至 Windows 平台专属配置，`auroweave-svc` 加跨平台条件编译守卫。
- 多订阅管理、节点排序与自定义分组；修复订阅导入后列表不刷新与重复添加。
- WebSocket 重连旧连接事件冲突；内核启动自动重连。

---

## [0.1.1] — 2026-07-16

> **架构与安全升级**：全面重构了真实的流量持久化追踪与跨端安全交互机制。

### Added
- **应用级流量监控**：引入 Rust 后台独立循环采集，精准记录指定进程的网络消耗，并在 `GeneralPanel` 添加了专属开关保护隐私。
- **SQLite 持久化**：引入跨平台真实数据存储机制，历史流量按小时聚合入库，避免高频 I/O。
- **真实流量可视化**：`StatsView` 大盘已接入底层 SQLite 真实数据，支持年/月/日维度动态柱状图切换，新增“近 24 小时应用程序流量消耗排行榜”。

### Changed
- **目录隔离与重命名**：核心数据文件不再散乱存放在根缓存目录，已统一归置到 `Auroweave/data/` 专属目录。其中旧版流量数据库已重命名为 `stats.dat`。
- **安全加固 (AES-GCM)**：彻底废除明文 `token.txt` 设计，Tauri 客户端与系统服务层的鉴权 Token 现已重构为采用内建静态密钥 + 动态随机数加密的二进制文件 `ipc_token.bin`。

### Fixed
- **Tokio Panic 修复**：修复了在应用初始化阶段直接调用 `tokio::spawn` 导致的 `there is no reactor running` 崩溃，替换为 Tauri 标准生命周期的 `async_runtime::spawn`。
- **编译错误修复**：将 `rusqlite` 版本降级锁定至 `0.31.0`，彻底解决了由于底层 `libsqlite3-sys` 版本更新引入 `cfg_select` 不稳定特性所导致的编译器报错 (`error[E0658]`)。
- 修复了若干 Rust `serde` 蛇形与驼峰命名引起的告警。

---

## [0.1.0] — 2026-07-04

> **Auroweave v0.1.0 正式版全量交付（M0~M5）**：从零初始化工程骨架，
> 完成全链路翻墙代理、Spotlight 命令框、测速大厅、App-Matrix 进程分流与安全审计看板。

### Added
- **M0 骨架里程碑**：初始化提交 `chore: init project scaffold`。
- **M5 里程碑**：完成设置页面九大面板与发布打包 (Nine Settings Panels & Production Release)
- 九大分类设置面板组件（`General`, `Subscription`, `RouteMode`, `Dns`, `Tun`, `Automation`, `Hotkey`, `Privacy`, `Advanced`）
- `data-perf-mode="reduced"` 性能模式总开关（一键取消模糊滤镜与低配 GPU 降级）
- 反向精准高亮锚定（从 Routing 页点击高亮跳转至拓扑开关）
- 前端 Vitest 单元测试集（`semantic-translator.test.ts` / `speed-formatter.test.ts`）
- **M4 里程碑**：完成 App-Matrix 应用矩阵与语义化 Audit 看板 (App-Matrix & Semantic Audit Engine)
- `process.rs` Rust 进程枚举器与 `routing.rs` IPC 规则持久化服务
- `AppMatrixList.vue` 进程级出站分流绑定矩阵（搜索过滤与已自定义规则筛选）
- `OutboundSelector.vue` 统一出站选择下拉组件
- `semantic-translator.ts` 规则翻译映射器（自然语言归一解毒）
- `SemanticRuleCard.vue` 语义化安全审计时间流卡片
- `RawLogStream.vue` Sing-box 极客原始日志流查看器（日志级别高亮与自动滚动）
- `AuditView.vue` 安全审计看板主舞台（真实连接数统计 banner 与动态时间流）
- **M3 里程碑**：完成智能测速引擎与负载均衡 (Speed Test Engine & Load Balancer)
- `throughput.rs` Rust 限定时长流式 HTTP 分块下载与上传吞吐量测速引擎
- `scheduler.rs` 串行批量测速调度器（结合 `speedtest-progress` Tauri Event 实时进度推送与取消令牌）
- `speedtest.store.ts` Pinia 测速 Store，实现延迟与速率多维度缓存管理
- `NodeCard.vue` 节点卡片组件增加独立 `⚡延迟` 与 `📶测速` 响应按钮及动态 spinner 动画
- `SpeedtestView.vue` 智能测速大厅（一键批量测试、串行进度显示、预计时间与流量消耗确认 Modal）
- **M2 里程碑**：完成实时状态、Spotlight 命令框、内核自愈与能量核光效绑定 (Realtime & Interactive Engine)
- `CommandPalette.vue` Spotlight 全局快捷命令框（支持 `Ctrl+Space` 呼出、节点/模式/功能模糊搜索与键盘导航）
- `SpeedChart.vue` Canvas 实时网速历史趋势双线图（下载/上传实时平滑描绘）
- `Toast.vue` 全局消息通知组件与 `useToast` Composable
- `clash-ws.ts` WebSocket /traffic 与 /connections 自动重连与 Sing-box 数据归一化
- `connection.store.ts` EMA 指数移动平均平滑网速（`α=0.15`）与 60 点采样队列
- `FluidWave.vue` 能量核旋转频次与光晕强弱动态绑定 `smoothDownloadSpeed`
- `subscription.rs` 在保存配置前自动备份 `config.backup.json`，并支持侧载启动失败自动回滚
- **M1 里程碑**：完成代理核心闭环（Core Proxy Pipeline）
- `scripts/download-sidecar.ps1` & `scripts/download-sidecar.sh` 跨平台 sing-box 1.14.0 二进制下载提取脚本
- Rust 多格式订阅解析器（支持 Clash YAML, V2Ray Base64/URI, Singbox JSON, Hysteria2, AnyTLS）
- `ConfigBuilder` 动态配置生成器（地区识别、urltest 自动分组、DNS & ClashAPI 监听生成）
- `ClashApiClient` HTTP 客户端（与 127.0.0.1:9090 对接）
- `SidecarManager` sing-box 子进程生命周期异步管理器（启动/停止/唤醒重连）
- 订阅导入 UI：`SettingsView.vue` 内置多格式订阅解析导入与管理
- 代理节点 UI：`ProxiesView.vue` 支持分组切换与节点点击选择


### Changed
- `.gitignore` 覆盖完整 Rust 构建产物、sidecar 二进制、平台缓存
- `package.json` 改名为 `auroweave`，添加 lint / test 脚本
- `vite.config.ts` 添加 `@` 路径别名 + vitest 配置
- `tsconfig.json` 添加 `@` 路径别名映射
- `tauri.conf.json` 窗口尺寸统一为 960×640，产品名改为 Auroweave
- `Cargo.toml` 添加 tokio / reqwest / sysinfo / tracing / thiserror 依赖

---

[Unreleased]: https://github.com/TanxiangCode/Auroweave/compare/v0.9.4...HEAD
[0.9.4]: https://github.com/TanxiangCode/Auroweave/compare/v0.9.3...v0.9.4
[0.9.3]: https://github.com/TanxiangCode/Auroweave/compare/v0.9.2...v0.9.3
[0.9.2]: https://github.com/TanxiangCode/Auroweave/compare/v0.9.1...v0.9.2
[0.9.1]: https://github.com/TanxiangCode/Auroweave/compare/v0.9.0...v0.9.1
[0.9.0]: https://github.com/TanxiangCode/Auroweave/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/TanxiangCode/Auroweave/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/TanxiangCode/Auroweave/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/TanxiangCode/Auroweave/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/TanxiangCode/Auroweave/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/TanxiangCode/Auroweave/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/TanxiangCode/Auroweave/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/TanxiangCode/Auroweave/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/TanxiangCode/Auroweave/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/TanxiangCode/Auroweave/releases/tag/v0.1.0
