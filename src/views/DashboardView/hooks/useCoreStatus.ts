/**
 * 内核运行状态轮询 Hook
 * 作者: TanXiang
 *
 * 职责：定时轮询 sing-box 内核运行状态，管理 KeepAlive 下的生命周期
 * 当检测到内核从停止变为运行时，主动触发 WebSocket 重连以恢复实时数据流
 * 在应用启动时显示"启动中"中间状态，避免从灰色待机直接跳变为已连接
 */
import { type Ref, onActivated, onDeactivated, onMounted, onUnmounted } from "vue";
import { useProxyStore } from "@/stores/proxy.store";
import { useSettingsStore } from "@/stores/settings.store";
import { invoke } from "@tauri-apps/api/core";
import { info as logInfo, error as logError } from "@tauri-apps/plugin-log";
import { reconnectAll, setProxyActiveStatus } from "@/api/clash-ws";
import { useToast } from "@/composables/useToast";
import type { ApiResponse } from "@/types";


interface UseCoreStatusOptions {
  proxyActive: Ref<boolean>;
  coreStarting: Ref<boolean>;
  operating: Ref<boolean>;
  /** 乐观更新保护窗口截止时间戳（toggle 操作后 10 秒内轮询不覆盖 proxyActive） */
  recentToggleUntil?: Ref<number>;
}

/**
 * 内核运行状态轮询 Hook
 *
 * @param options - 依赖注入：代理激活状态、启动中标志、操作标志、乐观更新保护窗口
 */
export function useCoreStatus(options: UseCoreStatusOptions) {
  const { proxyActive, coreStarting, operating, recentToggleUntil } = options;
  const proxyStore = useProxyStore();
  const settingsStore = useSettingsStore();
  const toast = useToast();

  let statusTimer: ReturnType<typeof setInterval> | null = null;
  /** 记录上一次的内核运行状态，用于检测 0→1 变化并触发 WebSocket 重连 */
  let wasRunning = false;
  /** 应用启动后自动启动的防抖计数器，避免频繁的状态切换 */
  let startupPollCount = 0;
  /** 已检测到首次启动完成 */
  let startupCompleted = false;
  /** 启动超时提示是否已弹出过（只 toast 一次） */
  let startupTimeoutToasted = false;

  /** 轮询内核运行状态 */
  async function checkRunningStatus() {
    if (operating.value) return; // 在变更过程中避免覆盖乐观状态
    try {
      const runningRes: ApiResponse<boolean> = await invoke("core_query_running");
      if (runningRes.success) {
        const isRunning = runningRes.data ?? false;

        // 直连模式下无需拉起内核，立即退出启动态
        if (!startupCompleted && settingsStore.settings.proxy_mode === "direct") {
          startupCompleted = true;
          if (coreStarting.value) {
            coreStarting.value = false;
            logInfo("[DashboardView] 当前为直连模式，无需启动内核，退出启动中状态");
          }
        }

        // 应用启动阶段：如果代理模式不是 direct，显示"正在启动"中间状态
        if (!startupCompleted && !isRunning) {
          startupPollCount++;

          // 首次轮询且配置不是 direct 模式时，说明后端正在自动拉起 sing-box
          if (startupPollCount === 1 && settingsStore.settings.proxy_mode !== "direct") {
            coreStarting.value = true;
            logInfo("[DashboardView] 应用启动中，内核正在拉起，显示启动中状态...");
            return;
          }

          // 超过约30秒（10次轮询 × 3秒）还未启动，认为启动失败
          if (startupPollCount > 10 && settingsStore.settings.proxy_mode !== "direct") {
            logInfo("[DashboardView] 启动超时，保持待机状态");
            startupCompleted = true;
            coreStarting.value = false;
            if (!startupTimeoutToasted) {
              startupTimeoutToasted = true;
              toast.warning("内核启动超时", "请检查日志或手动重试开启代理");
            }
          }
        }

        // 检测到内核从停止变为运行（包含首次启动与后续重载重启），主动重连 WS 并同步分组
        if (isRunning && !wasRunning) {
          if (!startupCompleted) {
            startupCompleted = true;
            coreStarting.value = false;
          }
          logInfo("[DashboardView] 检测到内核已就绪，触发 WebSocket 重连");
          reconnectAll();
          void proxyStore.fetchGroups();
        }

        // 乐观更新保护窗口：toggle 操作后 10 秒内，轮询结果不覆盖 proxyActive，
        // 避免内核尚未确认前被旧状态回写
        const inToggleWindow =
          !!recentToggleUntil && recentToggleUntil.value > Date.now();
        if (!inToggleWindow) {
          proxyActive.value = isRunning;
        }
        setProxyActiveStatus(isRunning);
        wasRunning = isRunning;
      }

    } catch (e: unknown) {
      console.error("轮询内核状态异常:", e);
    }
  }

  /** 防止同一激活周期内 onMounted 与 onActivated 重复触发 */
  let isActive = false;

  async function activate() {
    if (isActive) return;
    isActive = true;

    if (!settingsStore.loaded) {
      await settingsStore.fetchSettings();
    }
    void proxyStore.fetchGroups();

    try {
      await checkRunningStatus();
      const statusText = coreStarting.value
        ? "启动中"
        : proxyActive.value
          ? "运行中"
          : "未运行";
      logInfo(`[DashboardView] 激活同步核心运行状态: ${statusText}`);
    } catch (e: unknown) {
      proxyActive.value = false;
      coreStarting.value = false;
      logError(`[DashboardView] 获取核心运行状态异常: ${e instanceof Error ? e.message : e}`);
    }

    if (!isActive) return;
    if (statusTimer) clearInterval(statusTimer);
    statusTimer = setInterval(checkRunningStatus, 3000);
  }

  function deactivate() {
    isActive = false;
    if (statusTimer) {
      clearInterval(statusTimer);
      statusTimer = null;
    }
  }

  // Vue 3.6 Vapor + RouterView KeepAlive 互操作下首次挂载未必触发 onActivated，
  // 必须同时在 onMounted 与 onActivated 幂等激活
  onMounted(() => {
    void activate();
  });

  onActivated(() => {
    void activate();
  });

  onDeactivated(deactivate);
  onUnmounted(deactivate);

  return { checkRunningStatus };
}
