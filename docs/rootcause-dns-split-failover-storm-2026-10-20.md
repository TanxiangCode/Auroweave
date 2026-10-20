# 根因分析：节点域名解析分裂引发的守卫故障转移风暴（Google 无法访问）

- 日期：2026-10-20（排查） / 修复同日
- 影响版本：v0.9.2 / v0.9.3（DNS 规则缺陷与版本无关，两个 DoH 未收录机场域名即触发）
- 日志证据：`~/Library/Logs/com.auroweave.app/Auroweave.log`（10-20 11:59:32~12:02:49）、
  `~/Library/Application Support/Auroweave/logs/singbox.log`、`data/stats.dat`

## 现象

2026-10-20 11:59 启动新版（0.9.3）并开启代理后，Google 完全无法访问；
日志显示 11:59:54~12:01:00 的 66 秒内守卫连续触发约 30 次故障转移
（每个节点切过去都「连续 2 次探测失败」）。

## 根因链

### 1. 订阅内容：节点服务器域名全部是 `*.zf-all.9999231.xyz`

SKYLUMO 订阅 268 个节点中，266 个真实节点的服务器域名是
`<随机8字符>.zf-all.9999231.xyz:1001/2001/...`（机场高频轮换的动态域名），
另 2 个是 `1.1.1.1:8888` 的公告节点。该订阅 10-19 09:25 自动更新后
内容未变（10-20 12:01:32 自动更新重试拉取失败，raw 缓存未刷新）。

### 2. DNS 分裂：DoH 收录不了，运营商递归才有

对这些域名的实测（10-20 12:2x）：

| 解析器 | 结果 |
|---|---|
| 电信 61.139.2.69（系统 DNS） | **10-20 12:02 前可解析**（探测面全程 235/262 健康的直接原因） |
| 阿里 223.5.5.5 DoH / UDP | NXDOMAIN |
| 1.12.12.12 DoH | NXDOMAIN |
| Google 8.8.8.8 DoH | NXDOMAIN |
| 10-20 12:02:30 之后（含电信） | 全部 NXDOMAIN（机场轮换后彻底死亡） |

内核日志实证：**从 10-19 10:15:09 起**，主实例对每个节点域名的解析都是
`lookup <域名>: exchange4: NXDOMAIN`（`singbox.log`，全天 3964 条），
即主内核从订阅切换当晚起就拨不通任何节点。

### 3. 主内核 DNS 规则没有 local 逃生门（应用侧缺陷）

`ConfigBuilder::build_dns_rules` 对节点服务器域名的解析链只有：

```
evaluate → bootstrap(223.5.5.5 DoH)
  NXDOMAIN/SERVFAIL → bootstrap-backup(1.12.12.12 DoH)
  respond / 兜底 route → bootstrap
```

注释里写明「不用 local：运营商递归不可靠」——但本机场的域名
**只存在于运营商递归**。两个 DoH 全部 NXDOMAIN 时链在 `respond`
终止，永远不会问系统 DNS。于是：

- 探测面（test-core，`domain_resolver: local` 走系统 DNS）：节点全绿；
- 主内核（两个 DoH）：一个节点都拨不通。

**探测面与主实例的 DNS 真相源分裂**，优选/守卫拿着「健康」的候选表，
切过去全部拨号失败 → 每次 emergency 切换后 2 秒又被守卫判死 →
66 秒 30 次故障转移风暴 → 用户流量全程死在 DNS → Google 无法访问。

这不是 0.9.3 pin 修复引入的：风暴的种子（DNS 分裂）10-19 10:15 即存在；
0.9.3 修复探测面端口段冲突后节点表恢复完整（262 节点），只是让优选
能持续选到「表上健康、实际拨不通」的候选，把切换频率放大了。

### 4. 订阅自愈被隧道锁死

12:01:32 自动更新触发重拉订阅，抓取走应用自身 mixed 端口（坏掉的隧道），
raw 缓存未刷新（mtime 仍为 10-19 09:25）。而订阅站点域名
`skylumo.com` **直连可达**（实测 HTTP 200 / 2.09s）。

## 修复内容

### A. DNS 解析链补 local 回退（`core/config_builder.rs`）

节点服务器域名链与主根域通配链（`9999231.xyz` 等）在双 DoH 负答后
增加 `route → local`（系统/运营商递归），链尾再 respond：

```
evaluate → bootstrap → NXDOMAIN/SERVFAIL → bootstrap-backup
  → 仍 NXDOMAIN/SERVFAIL → local ← 新增
  → respond → 兜底 route → bootstrap
```

local 答案被污染时表现为拨号失败，与现状等同，无回归风险。
主根域通配链同步 evaluate 化并补 local 回退（覆盖机场轮换出的、
尚未进入订阅快照的新子域）。

### B. 订阅抓取直连回退（`commands/subscription.rs`）

抓取失败（典型场景：自身代理端口故障）时以 `.no_proxy()` 客户端
直连重试一次。HTTPS 证书校验保证无中间人注入风险。打破
「节点全死 → 抓不了新订阅 → 永远全死」的死循环。

### C. 测试

- `test_build_dns_rules_v2_enabled_with_geoip`：更新链结构断言
  （5+1 → 7+7 条），钉住 NXDOMAIN/SERVFAIL 两条 local 回退；
- `test_config_builder_dns_and_fake_node_filtering`：domain 规则
  5 → 7 条、新增 local 回退与通配链 local 回退断言；
- 全量 `cargo test --lib` 263 passed / 0 failed。

## 行为变化

1. 机场域名只被运营商递归收录时，主内核现在能解析并拨通节点
   （修复前两个 DoH 未收录即全盘皆输，伴随守卫故障转移风暴）。
2. 订阅刷新在代理隧道故障时自动回退直连，节点全死的场景可自愈。

## 遗留事项

1. 本事故中机场在 10-20 ~12:02 轮换掉了全部旧域名——升级后需
   **刷新一次订阅**（自动更新失败后的重试或手动刷新）获取新节点，
   否则任何 DNS 修复都无节点可拨。
2. 守卫 emergency 切换频率可考虑加全局冷却（本次 66 秒 30 次），
   节点批量死亡时降低连接重建对用户的干扰。
3. 探测面与主实例的 DNS 真相源分裂是架构性隐患：探测面健康 ≠ 主实例
   可达。后续可让守卫的连续失败反写探测表（死亡标记），避免优选
   继续推送「表上健康、实际拨不通」的候选。
