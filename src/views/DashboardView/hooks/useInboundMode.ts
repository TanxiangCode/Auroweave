/**
 * 流量接管三态切换 Hook
 * 作者: TanXiang
 *
 * 职责：管理「仅代理」(none) /「系统代理」(system) /「TUN 虚拟网卡」(tun) 之间的切换
 */
import { computed, type Ref } from "vue";
import { useProxyStore } from "@/stores/proxy.store";
import { useSettingsStore } from "@/stores/settings.store";
import { useToast } from "@/composables/useToast";
import { useConfirm } from "@/composables/useConfirm";
import { invoke } from "@tauri-apps/api/core";
import { info as logInfo, error as logError, warn as logWarn } from "@tauri-apps/plugin-log";
import type { ApiResponse } from "@/types";
import { inboundModeSet } from "@/api/ipc/settings";

interface UseInboundModeOptions {
  proxyActive: Ref<boolean>;
  operating: Ref<boolean>;
}

export type InboundMode = "none" | "system" | "tun";

/**
 * 流量接管三态切换 Hook
 *
 * @param options - 依赖注入：代理激活状态与操作标志
 */
export function useInboundMode(options: UseInboundModeOptions) {
  const { proxyActive, operating } = options;
  const proxyStore = useProxyStore();
  const settingsStore = useSettingsStore();
  const toast = useToast();
  const confirm = useConfirm();

  /** 流量接管三态读写双向绑定 */
  const inboundMode = computed<InboundMode>({
    get() {
      if (settingsStore.settings.inbound_mode) {
        return settingsStore.settings.inbound_mode;
      }
      return settingsStore.settings.tun_enabled ? "tun" : "none";
    },
    set(val: InboundMode) {
      if (operating.value) return;

      // 切换到“仅代理 / 不接管”(none) 时检查 Allow LAN
      if (val === "none" && !settingsStore.settings.allow_lan) {
        operating.value = true;
        (async () => {
          try {
            const confirmed = await confirm.ask({
              title: "开启局域网共享 (Allow LAN)",
              message: "「仅代理」模式主要用于手动指定 IP 与端口进行连接。为允许局域网设备或虚拟机正常连入代理，需要开启局域网共享。是否现在为您开启并切换？",
              confirmText: "开启并切换",
              level: "normal",
            });

            if (!confirmed) {
              toast.info("已取消切换", "未开启局域网共享，保持当前接管模式");
              operating.value = false;
              return;
            }

            // 用户确认：开启局域网共享
            settingsStore.settings.allow_lan = true;
            await settingsStore.updateSettings({ allow_lan: true });
            toast.success("已开启局域网共享", "代理端口现已允许局域网连接");
            await executeModeSwitch(val);
          } catch (err) {
            logError(`[DashboardView] 检查 Allow LAN 弹窗异常: ${err}`);
            operating.value = false;
          }
        })();
        return;
      }

      operating.value = true;
      executeModeSwitch(val);
    },
  });

  async function executeModeSwitch(val: InboundMode) {
    logInfo(`[DashboardView] 用户点击切换网络接管模式为: ${val}`);

    const originalInbound = settingsStore.settings.inbound_mode || (settingsStore.settings.tun_enabled ? "tun" : "none");
    const originalTun = settingsStore.settings.tun_enabled;
    const isTun = val === "tun";

    // 乐观更新
    settingsStore.settings.inbound_mode = val;
    settingsStore.settings.tun_enabled = isTun;

    setTimeout(async () => {
      try {
        const proxyMode = settingsStore.settings.proxy_mode === "direct" ? "rule" : null;

        if (!proxyActive.value) {
          logInfo(`[DashboardView] 代理未激活，仅持久化设置 inbound_mode = ${val}, tun_enabled = ${isTun}`);
          await inboundModeSet(val, proxyMode ?? undefined);
          return;
        }

        if (val === "none") {
          logInfo("[DashboardView] 切换为「仅代理」模式，卸载 TUN 并释放系统代理...");
          const res = await inboundModeSet(val, proxyMode ?? undefined);
          if (res.success) {
            if (proxyMode) {
              settingsStore.settings.proxy_mode = proxyMode;
              proxyStore.$patch({ proxyMode });
            }
            toast.success("已切换为「仅代理」模式", "系统代理与 TUN 已释放，仅保留端口代理");
          } else {
            settingsStore.settings.inbound_mode = originalInbound;
            settingsStore.settings.tun_enabled = originalTun;
            toast.error("切换模式失败", res.error || "未知异常");
          }
        } else if (val === "system") {
          logInfo("[DashboardView] 切换为普通系统代理模式，正在卸载 TUN...");
          const res = await inboundModeSet(val, proxyMode ?? undefined);
          if (res.success) {
            if (proxyMode) {
              settingsStore.settings.proxy_mode = proxyMode;
              proxyStore.$patch({ proxyMode });
            }
            toast.success("已切换为「系统代理」模式", "整机网络已通过系统代理接管");
          } else {
            settingsStore.settings.inbound_mode = originalInbound;
            settingsStore.settings.tun_enabled = originalTun;
            toast.error("切换系统代理失败", res.error || "未知异常");
          }
        } else if (val === "tun") {
          logInfo("[DashboardView] 切换为 TUN 虚拟网卡模式...");
          const res = await inboundModeSet(val, proxyMode ?? undefined);
          if (!res.success) {
            const isMac = navigator.userAgent.toLowerCase().includes("mac");
            if (isMac) {
              logWarn(`[DashboardView] macOS TUN 启动失败: ${res.error}`);
              toast.error("TUN 模式启动失败", `${res.error ?? "未知错误"}（已自动回退为原模式）`);
              settingsStore.settings.inbound_mode = originalInbound;
              settingsStore.settings.tun_enabled = originalTun;
              return;
            }
            // Windows: 提示安装静默提权服务
            logWarn(`[DashboardView] 启动 TUN 失败: ${res.error}，提示用户一键提权安装服务...`);
            const confirmInstall = await confirm.ask({
              title: "需要管理员权限",
              message: "启用 TUN 虚拟网卡需要管理员权限来安装静默提权组件。是否允许程序执行一键安装？(此后开启 TUN 将永久免弹窗免重启)",
              confirmText: "一键安装",
              level: "normal",
            });
            if (confirmInstall) {
              logInfo("[DashboardView] 用户同意提权安装服务，开始调用 service_install...");
              const installRes: ApiResponse = await invoke("service_install");
              if (installRes.success) {
                logInfo("[DashboardView] 服务安装成功，重新尝试启动 TUN...");
                const retryRes = await inboundModeSet(val, "rule");
                if (retryRes.success) {
                  logInfo("[DashboardView] 重试启动 TUN 成功");
                  settingsStore.settings.inbound_mode = "tun";
                  settingsStore.settings.tun_enabled = true;
                  settingsStore.settings.proxy_mode = "rule";
                  proxyStore.$patch({ proxyMode: "rule" });
                  toast.success("TUN 模式已启用", "网络流量已由虚拟网卡接管");
                  return;
                } else {
                  logError(`[DashboardView] 服务安装后，重试启动 TUN 依然失败: ${retryRes.error}`);
                }
              } else {
                logError(`[DashboardView] 提权服务安装失败: ${installRes.error}`);
              }
            }
            logWarn("[DashboardView] 启动 TUN 失败，静默回滚乐观状态");
            settingsStore.settings.inbound_mode = originalInbound;
            settingsStore.settings.tun_enabled = originalTun;
            return;
          }
          logInfo("[DashboardView] 启动 TUN 成功");
          if (proxyMode) {
            settingsStore.settings.proxy_mode = proxyMode;
            proxyStore.$patch({ proxyMode });
          }
          toast.success("TUN 模式已启用", "网络流量已由虚拟网卡全局接管");
        }
      } catch (e: unknown) {
        logError(`[DashboardView] 切换接管模式发生致命错误: ${e instanceof Error ? e.message : e}`);
        settingsStore.settings.inbound_mode = originalInbound;
        settingsStore.settings.tun_enabled = originalTun;
      } finally {
        operating.value = false;
      }
    }, 50);
  }

  return { inboundMode };
}
