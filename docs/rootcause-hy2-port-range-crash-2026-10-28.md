# Hysteria2 端口跳跃非标格式引发内核启动崩溃事故复盘

**日期**: 2026-10-28  
**责任模块**: `src-tauri/src/core/parser/`, `src-tauri/src/core/config_builder.rs`, `src-tauri/src/core/test_core.rs`  
**事故影响**: 切换含短横线端口范围（`mport=30000-40000`）的机场订阅后，sing-box 核心校验失败立即退出（退出码 1），TUN 模式与系统代理均无法正常启动。

---

## 一、现象与错误日志

用户在 2026-10-28 11:35 切换到“SKYLUMO加速器”订阅后，应用提示内核拉起失败并触发自动回滚：

```log
[2026-10-28][11:35:12][INFO][auroweave_lib::commands::subscription] [subscription] 切换订阅聚合开关: 4cdbb80d-f95a-4d0d-8f71-83fd5286cbb9 (exclusive=true)
[2026-10-28][11:35:12][INFO][auroweave_lib::commands::settings] [settings] 已重建 config.json，已配置端口并包含 TUN 节点: true
[2026-10-28][11:35:13][ERROR][auroweave_lib::system::startup] [app] macOS 启动 sing-box TUN 失败: sing-box 进程错误: sing-box 启动后立即退出，退出码: Some(1)
详情: FATAL[0000] create service: initialize outbound[48]: bad port range: 30000-40000
```

测试内核也由于配置校验失败无法启动：
```log
[2026-10-28][11:35:16][WARN][auroweave_lib::probe] [probe] 探测面刷新失败（不影响代理可用性）: sing-box 进程错误: 测试内核启动后立即退出（配置校验失败或二进制异常）
```

---

## 二、根因定位

### 1. 产生问题的节点
在 `config.backup.json` 中，第 48 个 outbound（`🇨🇳 台湾-住宅家宽-hy2`）配置如下：
```json
{
  "type": "hysteria2",
  "tag": "🇨🇳 台湾-住宅家宽-hy2",
  "server": "hinet-tw.9999231.xyz",
  "server_ports": [
    "30000-40000"
  ],
  "password": "...",
  "tls": { ... }
}
```

### 2. 生态格式与 sing-box 规范冲突
- **外部生态**：在很多机场的 V2Ray/Hysteria2 节点链接中，端口跳跃参数常沿用短横线习惯：`mport=30000-40000`。
- **原解析逻辑**：`v2ray.rs` 仅简单通过 `v.split(',')` 切割并透传，生成了 `server_ports: ["30000-40000"]`。
- **sing-box 官方规范**：sing-box 1.11+ 的 `server_ports` 字段只支持冒号分隔的区间格式（`"2080:3000"`）或单端口区间（`"port:port"`）。遇非标短横线 `-` 或非区间单端口时，Go 内核内部解析器直接报错 `bad port range: %s` 并 panic/exit(1)。

---

## 三、修复方案与防御体系

遵循 **DRY（Don't Repeat Yourself）原则** 与 **分层纵深防御**：

### 1. 抽象公共规范化与清洗组件
在 `src-tauri/src/core/parser/mod.rs` 中提取公共函数：
- `normalize_server_ports<I, S>(inputs: I) -> Option<Vec<String>>`：
  - 范围格式转换：支持将 `"30000-40000"` 与 `"2080:3000"` 统一归一化为标准的 `"30000:40000"`；
  - 单端口转区间：将单个端口 `"8080"` 转换为区间 `"8080:8080"`，满足 sing-box 校验；
  - 排序与边界校验：两端端口必须在合法范围 `1..=65535` 内，自动调整起始与终止顺序；
  - 脏数据过滤：非法字符/溢出项丢弃并记录警告，若所有项均非法则返回 `None`。
- `sanitize_outbound_server_ports(raw_json: &mut serde_json::Value, fallback_port: Option<u16>)`：
  - 自动将 `hysteria`/`hysteria2` 的 `server_ports` 规范化；
  - 移除互斥的 `server_port`；
  - 若所有端口非法导致清洗后为空，安全移除 `server_ports` 并回退至 `fallback_port`。

### 2. 全链路防御覆盖
- **订阅解析层**：
  - `v2ray.rs`：解析 `mport` 时调用 `normalize_server_ports`，生成 `ParsedOutbound` 时调用 `sanitize_outbound_server_ports`。
  - `clash.rs`：解析 Mihomo `ports` 字段时自动支持字符串、数字列表、区间混合并调用 `normalize_server_ports`。
  - `singbox.rs`：解析外部原生 sing-box json 时进行防御清洗。
- **配置构建层**：
  - `config_builder.rs`：在生成主配置 `config.json` 的遍历阶段调用 `sanitize_outbound_server_ports`。
  - `test_core.rs`：在构建轻平面测试内核配置 `config_test_*.json` 时同步调用 `sanitize_outbound_server_ports`。

---

## 四、验证结果

1. **Rust 单元测试**：
   - 增加真实 SKYLUMO 故障节点测试 `test_parse_hy2_hyphen_port_hopping_normalized`，验证 `mport=30000-40000` 规范化为 `30000:40000`；
   - 增加 Clash `ports: '30000-40000'` 及数字列表 `ports: [2080, '3000-3010']` 测试；
   - 增加 ConfigBuilder 端到端生成测试；
   - 全部 368 项 Rust 单元测试与 35 项解析器测试 100% 通过。
2. **内核兼容性验证**：
   - 使用 `sing-box check` 验证归一化后的配置，校验 0 错误通过。
