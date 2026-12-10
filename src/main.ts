/**
 * Auroweave 前端入口
 * 作者: TanXiang
 */
import { createVaporApp, vaporInteropPlugin, type VaporComponent } from "vue";
import { createPinia } from "pinia";
import router from "@/router";
import App from "./App.vue";

// Design Tokens（必须最先加载）
import "@/styles/tokens.css";
// 全局公共样式（依赖 tokens.css 变量，须在 tokens 之后加载）
import "@/styles/common.css";
import "@/styles/panel.css";
import "@/styles/layout.css";

import { attachConsole, error as logError, warn as logWarn } from "@tauri-apps/plugin-log";

// 仅在开发环境下自动将 Rust 日志绑定到 Webview Console
if (import.meta.env.DEV) {
  attachConsole().catch((err) => console.error("绑定 Tauri 日志控制台失败:", err));
}

// 蒸汽模式（Vapor Mode）：应用以无虚拟 DOM 运行时挂载。
// vaporInteropPlugin 必须最先安装：开启 vdom ↔ vapor 双向互操作与对应
// tree-shaking 分支，使 vapor 组件树可以承载第三方 vdom 组件
// （如 lucide-vue-next 图标），反之亦然。
// 根组件已由 vite 的 features.vapor 编译为 vapor 组件；当前 RC 阶段的
// vue-tsc 仍按 vdom 推导 SFC 默认导出类型（Volar 尚未闭环 vapor 导出类型），
// 故此处对根组件做一次显式收窄断言，运行时语义不变。
const app = createVaporApp(App as unknown as VaporComponent);
app.use(vaporInteropPlugin);

// ==================== 全局错误兜底 ====================
// 未捕获的渲染层异常：console 留痕 + 尽力转发到 Tauri 日志（plugin-log 可用时），
// 避免错误被 Vue 静默吞掉导致难以排查
app.config.errorHandler = (err, _instance, info) => {
  const detail = err instanceof Error ? `${err.name}: ${err.message}\n${err.stack}` : String(err);
  console.error(`[Vue ErrorHandler] ${info}:`, err);
  logError(`[Vue] ${info}: ${detail}`).catch(() => {
    // plugin-log 不可用（如纯浏览器环境）时仅保留 console 记录
  });
};

// 未处理的 Promise 拒绝：警告级记录（大量场景为可容忍的竞态拒绝）
window.addEventListener("unhandledrejection", (event) => {
  const reason = event.reason instanceof Error ? `${event.reason.name}: ${event.reason.message}` : String(event.reason);
  console.warn("[UnhandledRejection]", event.reason);
  logWarn(`[UnhandledRejection] ${reason}`).catch(() => {});
});

app.use(createPinia());
app.use(router);

app.mount("#app");
