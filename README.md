<div align="center">

<img src="design/auroweave-icon.svg" width="84" height="84" alt="Auroweave" />

# ✦ Auroweave

**下一代极简跨平台代理客户端**

[![Platform](https://img.shields.io/badge/Platform-Windows%20%7C%20macOS-lightgrey)](https://github.com/TanxiangCode/Auroweave)
[![Tauri](https://img.shields.io/badge/Tauri-2.0-orange)](https://tauri.app)
[![Vue](https://img.shields.io/badge/Vue-3.x-green)](https://vuejs.org)
[![Sing-box](https://img.shields.io/badge/sing--box-1.14.4-purple)](https://sing-box.sagernet.org)

*专为开发者与网络极客打造 — 极简至上 · 绝对透明 · 本地安全*

[下载与安装](#下载与安装) ·
[功能特性](#功能特性) ·
[预置规则集](#预置规则集) ·
[从源码构建](#从源码构建) ·
[更新日志](CHANGELOG.md) ·
[开源协议](LICENSE)

</div>

---

## 项目简介

**Auroweave** 是一款基于 **Tauri 2 + Vue 3.6 + sing-box** 原生打造的跨平台代理客户端，面向 **macOS (Apple Silicon)** 与 **Windows (x64)**。

项目围绕 sing-box 1.14+ 原生能力重新设计，将智能健康监测、自动更新规则集、语义化连接审计、3D 实时速率视觉与本地零上传订阅处理融为一体，让代理状态透明可控、长期稳定免维护。

---

## 下载与安装

前往仓库右侧 **Releases** 页面下载对应平台的最新安装包：

| 平台 | 安装包 | 说明 |
| --- | --- | --- |
| **macOS (Apple Silicon)** | `Auroweave_*.dmg` / `Auroweave.app.tar.gz` | 拖入「应用程序」即可；安装包已内置最新预置 `.srs` 规则集 |
| **Windows (x64)** | `Auroweave_*_x64-setup.exe` | NSIS 安装向导，支持常规运行及可选 Windows 服务模式（TUN 提权） |

> **macOS 首次打开提示**：CI 构建统一采用开源 ad-hoc 签名（不含个人 Apple 开发者证书与公证）。首次启动若系统提示「已损坏」或「无法验证开发者」，在终端执行一次以下命令解除隔离属性即可：
> ```bash
> xattr -cr /Applications/Auroweave.app
> ```

安装完成后，可在 **设置 → 高级与内置 → 应用版本与自动更新** 中直接检查并一键升级应用本体与 sing-box 内核。

---

## 核心理念

| 理念 | 说明 |
| --- | --- |
| **极简至上** | 轻量常驻系统托盘，高频操作通过全局快捷面板一键直达 |
| **绝对透明** | 分流命中、DNS 解析、出站链路与连接审计全流程语义化呈现，打破黑盒 |
| **本地安全** | 订阅解析、规则合并与 SQLite 流量统计 100% 本地完成，绝不上传节点凭证 |

---

## 功能特性

- **3D 能量核心看板**：实时网速驱动的 3D 声波光弦动效与上下行悬浮速率面板，点击圆环即可一键启停全局代理
- **三种代理模式**：系统代理 / TUN 全接管 / 混合模式自由切换，开启前自动校验内核状态，关闭时完整还原原系统代理配置
- **预置规则集（SRS）**：开箱内置 50 组常用分流规则集，支持自定义订阅外部 `.srs` 规则集并按日自动更新
- **语义化安全审计 & 一键收录**：将连接日志自动翻译为可读时间流，支持在连接卡片上点击 **「+ 收录」** 一键提取精准域名或主域名后缀加入自定义规则组
- **健康监测与智能故障转移**：持续监控当前节点可用性，按延迟自适应超时、防止异常频繁切换，并在测速期间及时切走失效节点
- **多维度测速与解锁检测**：延迟、下载、上传三档并发测速，内置 Gemini、ChatGPT、Claude、Netflix、Disney+、YouTube Premium、Copilot 等主流服务真实解锁探测
- **应用级分流（App-Matrix）**：按进程精确绑定独立出站节点，本地 SQLite 持续记录应用级真实流量统计
- **本地多格式订阅转换**：原生兼容 Clash / Mihomo / V2Ray / sing-box 订阅，支持多订阅聚合、过滤与定时静默刷新

---

## 预置规则集

Auroweave 内置 50 组常用分流规则集（涵盖 AI、开发与云、流媒体、社交通讯、游戏与办公），随安装包内置离线可用，联网后每 24 小时自动同步最新规则，无需等待客户端发版：

- **规则维护**：规则定义位于 `rulesets/src/*.json`（标准 sing-box `version: 2` 格式），欢迎通过 PR 补充或修正域名
- **自动编译分发**：合并变更至 `main` 或每日定时由 GitHub Actions 自动编译为二进制 `.srs` 发布至 `rulesets` 分支并刷新缓存

---

## 技术栈

| 层次 | 技术选型 |
| --- | --- |
| **前端** | Vue 3.6 (Composition API / Vapor) + TypeScript + Vite 6 + Pinia + Vue Router 4 |
| **视觉与样式** | WebGL 3D 动效 + Tailwind CSS 3 + Design Tokens（深浅双主题 CSS 变量） |
| **桌面框架** | Tauri 2 (Rust Workspace) |
| **代理内核** | sing-box 1.14.4（sidecar 模式 + 内置远程/本地 `.srs` 规则集） |
| **系统与数据** | Rust `sysinfo` 进程审计、`tracing` 日志、SQLite 本地流量库、AES-GCM 令牌加密 |
| **自动化与测试** | Vitest + `cargo test` + GitHub Actions（双平台打包发布 + SRS 自动编译） |

---

## 从源码构建

### 环境要求

- **Node.js** 22+
- **Rust** 1.90+（stable，通过 [rustup](https://rustup.rs) 安装）
- **Python** 3.10+（仅编译预置 `.srs` 规则集时需要，无第三方依赖）
- **Windows**：Visual Studio C++ 构建工具（MSVC + Windows SDK）
- **macOS**：Xcode Command Line Tools

### 本地开发

```bash
# 1. 克隆仓库并安装前端依赖
git clone https://github.com/TanxiangCode/Auroweave.git
cd Auroweave
npm install

# 2. 下载 sing-box 内核（sidecar-bin/ 不入库，运行前必执行）
npm run download:sing-box

# 3. 启动桌面开发环境（或仅运行 npm run dev 调试纯前端）
npm run tauri dev
```

### 本地打包与一键安装

```bash
npm run build:installer                  # 仅打包（产物位于仓库根 target/release/bundle/）
npm run build:install                    # 自动识别当前平台并完成打包与安装
npm run build:install -- --skip-build    # 跳过编译，直接安装上一次构建产物
npm run build:install -- --keep-release  # 安装后保留 target/release 缓存
```

> **Windows 服务模式（可选）**：需要开机自启与 TUN 提权时，可执行 `npm run build:svc` 构建守护进程 `AuroDaemon.exe`，`npm run uninstall:svc` 卸载服务。

---

## 项目结构

```text
Auroweave/
├── rulesets/                   # 预置分流规则集源（50 组 sing-box v2 JSON + catalog.json）
├── src/                        # 前端源码（Vue 3.6 + TypeScript）
├── src-tauri/                  # 后端源码（Rust / Tauri 2，含命令、内核、探测、测速与系统集成）
├── crates/auroweave-svc/       # Windows 守护进程 AuroDaemon（服务模式）
├── scripts/                    # 内核下载、版本校验、SRS 编译与一键安装脚本
├── .github/workflows/          # 双平台自动发版与 SRS 规则集自动编译流水线
├── tests/unit/                 # 前端单元测试（Vitest）
├── CHANGELOG.md                # 版本变更记录
├── CONTRIBUTING.md             # 贡献指南、版本号与发版规范
└── LICENSE                     # MIT 开源协议
```

---

## 贡献与规范

欢迎提交 Issue 与 Pull Request！参与开发前请先阅读 [CONTRIBUTING.md](CONTRIBUTING.md)，核心约定包括：

- 遵循 [Conventional Commits](https://www.conventionalcommits.org)（英文前缀 + 中文描述）
- 功能交付与缺陷修复须同步更新 `CHANGELOG.md` 与版本号（使用 `npm run version:check` 校验）
- 禁止组件直接调用 `invoke()`（统一走 `src/api/ipc/`）；Rust 业务逻辑禁止裸露 `unwrap()`

---

## 致谢与协议

- [Sing-box](https://sing-box.sagernet.org) —— 高性能通用代理内核
- [Tauri](https://tauri.app) —— 轻量跨平台桌面应用框架
- MetaCubeX `meta-rules-dat` —— 社区 `geosite-cn` / `geoip-cn` 规则集

本项目基于 [MIT License](LICENSE) 开源。仅用于合法网络调试、科研学习与个人隐私保护，请严格遵守所在地区法律法规。

© 2026 TanXiang · 仓库 [TanxiangCode/Auroweave](https://github.com/TanxiangCode/Auroweave)
