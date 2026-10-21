# 根因分析：测速路径与用户路径解析到不同入口 IP（同节点 App 261.4KB/s vs fast.com 37Mbps）

- 日期：2026-10-20（排查） / 修复同日
- 影响版本：v0.9.4 及以前全部版本（test-core 自诞生起即覆盖解析器）
- 日志证据：`~/Library/Logs/com.auroweave.app/Auroweave.log`（10-20 14:40:57~14:41:06）、
  `data/stats.dat`（speedtest_history 表）、`config/config.json`

## 现象

节点「🇺🇸 美国-全解锁1-hy2-002」：App 内单体测速下载 **261.4 KB/s（≈2.1 Mbps）**，
用户手选同一节点用 fast.com 实测 **37 Mbps**，相差约 18 倍。

伴随的系统性症状（stats.dat 近 24h 753 条测速记录）：

| 指标 | 数值 |
|---|---|
| `upload_bps = 0` 占比 | **753 / 753（100%）** |
| `download_bps = 0` 占比 | 738 / 753 |
| 全天最大下载 | 634 KB/s（≈5 Mbps， reality-001 节点） |

即：所有节点的上传永远测不出，下载普遍极低——不是单节点波动，是测试路径的系统性失真。

## 根因链

### 1. 节点服务器域名是多地域 anycast 式部署，A 记录分列 5 国

实测 `cr2hovu6.zf-fast.9999231.xyz`（hy2-002 的服务器域名）：

| IP | 位置 | 服务商 |
|---|---|---|
| 129.159.253.53 | 德国 法兰克福 | Oracle |
| 84.8.144.189 | 英国 伦敦 | Oracle |
| 152.70.148.144 | 美国 凤凰城 | Oracle |
| 130.110.12.158 | 意大利 米兰 | Oracle |
| 140.245.52.173 | 新加坡 | Oracle |

**连哪个 IP，就是连哪个国家的入口**，路由质量天差地别。

### 2. test-core 把出站解析器统一覆盖为 local，与主实例分裂

- 主实例：`ConfigBuilder` 阶段1 给每个节点出站补 `domain_resolver: "bootstrap"`
  （阿里 DoH 223.5.5.5，config.json 实证）。用户流量经此路径——fast.com 走这里。
- test-core（批量/单体测速、解锁检测、探测面）：`build_test_config` 一律覆盖
  `domain_resolver: "local"`（系统 DNS）。App 测速走这里。

两个解析器答案顺序不同（10-20 实测同域名）：

| 解析器 | 首选 IP | 入口 |
|---|---|---|
| 系统 DNS（电信 61.139.2.69，local 走这条） | 130.110.12.158 | **米兰** |
| 阿里 DoH（bootstrap） | 140.245.52.173 | **新加坡** |

国内线路新加坡入口通常远优于米兰入口。**App 测速量的是米兰入口，用户用的是
新加坡入口**——同一直连节点（hy2 协议、同一套出站 raw_json），跑到不同的
服务端集群，18 倍差距的全部来源。

日志实证（14:40:57 单体测速）：test-core 起于 42040 端口，下载 GitHub 源
完整走下 42040；1.68MB 的 ripgrep tarball 传输 ~6.6s → 267,671 B/s（与
stats.dat 记录分毫不差）——测量链路本身没算错，错在它测的是另一条路。

### 3. 上传 100% 失败是并列的端点级问题

`speed.cloudflare.com/__up` 在所有节点出口（机房 IP）连接级失败（753/753 为 0），
而直连同端点 200 正常、httpbin.org/post 经节点出口实测 200 可达。CF 对机房
IP 的风控（或机场封堵）让上行恒显示 0。此前上传失败只打统一文案
「网络错误（区别于真实 0 带宽）」，真实错误被丢弃，无法区分 CF 风控与机场封端口。

### 与 10-20 DNS 分裂事故的同构性

docs/rootcause-dns-split-failover-storm-2026-10-20.md 的「遗留事项 3」：
*探测面与主实例的 DNS 真相源分裂是架构性隐患*。本次是同一根因的另一面：
上次分裂导致「表上健康、实际拨不通」（探测面 local vs 主实例 DoH），
本次分裂导致「测得慢、实际快」（test-core local vs 主实例 bootstrap）。

## 修复内容

### A. test-core 解析链与主实例对齐（`core/test_core.rs`）

`build_test_config` 新增 `bootstrap_doh` / `bootstrap_backup_doh` 参数（spawn
时从 settings 透传，与主实例同地址防漂移）：

- 节点出站：保留 raw_json 自带的 `domain_resolver`，缺失时补 `bootstrap`
  （与 ConfigBuilder 阶段1 对主实例的处理逐字一致），不再一律覆盖 local；
- dns.servers：bootstrap → bootstrap-backup → local 三服务器，身份同主实例；
- dns.rules：`build_dns_rules(server_domains, false, false, false, false)`
  ——节点域名主备对冲链（双 DoH 负答回退 local 的运营商递归逃生门）与主实例
  同构，机场域名「只存在于运营商递归」的场景（10-20 实录）不会回归；
- direct 兜底出站保持 `domain_resolver: local`（与主实例 direct 同语义）。

### B. 上传端点兜底与真实错误日志（`speedtest/throughput.rs`）

- 上传端点链：CF `__up` 为主，**httpbin.org/post 兜底**；
- `upload_via` 返回三态：`Measured`（测出）/ `Unreachable`（首包超时=出口
  不可达，不换源，给死节点省一个 wait）/ `Rejected(原因)`（连上但被拒，
  如 CF 403 风控——换源）+ 真实状态码/错误进入日志；
- 批量死节点的最坏上传耗时不变（Unreachable 立即收手）。

### C. 测试（`cargo test --lib`：270 passed / 0 failed）

- `test_config_resolution_chain_matches_main_instance`：钉住出站补
  bootstrap、dns 三服务器身份、节点域名 evaluate→bootstrap 链、
  NXDOMAIN→local 逃生门、主根域通配链——本次根因的回归钉子；
- `test_config_custom_bootstrap_doh_passes_through`：自定义 DoH 透传；
- `test_config_preserves_explicit_domain_resolver`：订阅显式指定时不被覆盖；
- `test_config_empty_and_ip_servers_skip_domain_chain`：IP 字面量不注入域名链；
- `upload_attempt_unreachable_when_egress_black_holes` / 
  `upload_attempt_rejected_carries_status_code` / 
  `upload_fallback_chain_covers_cloudflare_rejection`：上传三态换源逻辑。

## 行为变化

1. 测速/解锁检测/探测面与用户流量解析节点服务器域名时走**同一条解析链**，
   测得的入口 IP 与用户实际使用的入口一致——测速数字向 fast.com 靠拢。
2. 上行在 CF 被封的出口下可经 httpbin 测出真实值，不再恒 0；失败原因
   （状态码/网络错误原文）进入日志，两种封禁形态可区分。

## 遗留事项

1. **DNS 答案轮换**：即便同解析器，test-core 与主实例在不同时刻解析仍可能
   落到不同 IP（TTL 60s、多记录轮换）。彻底同 IP 需要解析结果共享/钉住，
   属下一阶段；同解析器已消除系统性偏差（本地 vs 阿里 DoH 的顺序差）。
2. **测速源目的地差异**：GitHub release CDN 与 fast.com CDN 路由不同，
   同入口下两者仍会有差距；默认源可评估换成更靠近国内线路的 CDN。
3. 批量测速串行（并发默认 1）+ 解锁批排在测速后等全局锁导致的
   「解锁进度条不动」问题（10-20 已定位在 test-core 全局锁粒度），
   与本文修复独立，待专项处理。
