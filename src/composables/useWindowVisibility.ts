/**
 * Composable — useWindowVisibility
 *
 * 统一追踪应用主窗口的可见性（跨平台单例）：
 * - 结合原生 Page Visibility API (`document.hidden`)
 * - 结合 Tauri 后端托盘隐藏/恢复广播事件 (`app-window-visibility`)
 *   解决 Windows WebView2 下 `window.hide()` 关到托盘后 `document.hidden`
 *   不一定会变为 true、导致 WebGL/Canvas 动画后台空转的问题
 * - 自动在 `<html>` 上维护 `.window-hidden` 类，供全局 CSS 一键暂停无限动画
 */
import { ref, readonly } from "vue";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

const isWindowVisible = ref(typeof document !== "undefined" ? !document.hidden : true);
let initialized = false;
let unlistenBackend: UnlistenFn | null = null;

function applyVisibility(visible: boolean) {
  if (isWindowVisible.value !== visible) {
    isWindowVisible.value = visible;
  }
  if (typeof document !== "undefined") {
    document.documentElement.classList.toggle("window-hidden", !visible);
  }
}

function initWindowVisibility() {
  if (initialized || typeof window === "undefined") return;
  initialized = true;

  applyVisibility(!document.hidden);

  document.addEventListener("visibilitychange", () => {
    applyVisibility(!document.hidden);
  });

  // 兜底：通过全局热键或任务栏恢复聚焦时确保可见状态同步
  window.addEventListener("focus", () => {
    if (!document.hidden) {
      applyVisibility(true);
    }
  });

  // 监听 Rust 后端显式广播的窗口显隐状态（托盘隐藏/显示、窗口聚焦恢复）
  listen<boolean>("app-window-visibility", (event) => {
    applyVisibility(Boolean(event.payload));
  })
    .then((fn) => {
      unlistenBackend = fn;
    })
    .catch(() => {
      // 纯浏览器预览模式下无 Tauri 事件桥，静默回退到 document.visibilitychange
    });
}

export function useWindowVisibility() {
  initWindowVisibility();
  return {
    isWindowVisible: readonly(isWindowVisible),
  };
}

/** 仅供测试或热重载清理使用 */
export function disposeWindowVisibility() {
  unlistenBackend?.();
  unlistenBackend = null;
  initialized = false;
}
