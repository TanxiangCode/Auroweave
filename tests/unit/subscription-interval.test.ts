/**
 * 订阅自动更新周期工具与事件同步单元测试
 * 作者: TanXiang
 */
import { describe, it, expect, vi, beforeEach } from "vitest";
import { createPinia, setActivePinia } from "pinia";
import {
  resolveAutoUpdateMinutes,
  formatAutoUpdateLabel,
  MIN_AUTO_UPDATE_MINUTES,
  MAX_AUTO_UPDATE_MINUTES,
  DEFAULT_AUTO_UPDATE_MINUTES,
} from "@/utils/format";

const listenMock = vi.fn();
const getSubscriptionsMock = vi.fn();

vi.mock("@tauri-apps/api/event", () => ({
  listen: (...args: unknown[]) => listenMock(...args),
}));

vi.mock("@/api/ipc/subscription", () => ({
  getSubscriptions: (...args: unknown[]) => getSubscriptionsMock(...args),
  importSubscription: vi.fn(),
  importContentSubscription: vi.fn(),
  updateSubscriptionMeta: vi.fn(),
  deleteSubscription: vi.fn(),
  deleteAllSubscriptions: vi.fn(),
  refreshSubscription: vi.fn(),
  activateSubscription: vi.fn(),
}));

describe("订阅自动更新周期工具与同步", () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    listenMock.mockReset();
    getSubscriptionsMock.mockReset();
  });

  it("优先使用分钟字段并在缺失时回退兼容小时字段", () => {
    expect(resolveAutoUpdateMinutes(null)).toBe(DEFAULT_AUTO_UPDATE_MINUTES);
    expect(resolveAutoUpdateMinutes({ auto_update_interval_hours: 6 })).toBe(360);
    expect(
      resolveAutoUpdateMinutes({
        auto_update_interval_hours: 12,
        auto_update_interval_minutes: 30,
      })
    ).toBe(30);
    expect(
      resolveAutoUpdateMinutes({
        auto_update_interval_hours: 12,
        auto_update_interval_minutes: 0,
      })
    ).toBe(0);
    expect(resolveAutoUpdateMinutes({ auto_update_interval_minutes: 1 })).toBe(
      MIN_AUTO_UPDATE_MINUTES
    );
    expect(resolveAutoUpdateMinutes({ auto_update_interval_minutes: 999999 })).toBe(
      MAX_AUTO_UPDATE_MINUTES
    );
  });

  it("正确格式化分钟、整小时与混合时长描述", () => {
    expect(formatAutoUpdateLabel(0)).toBe("自动更新已关闭");
    expect(formatAutoUpdateLabel(30)).toBe("每 30 分钟更新");
    expect(formatAutoUpdateLabel(60)).toBe("每 1 小时更新");
    expect(formatAutoUpdateLabel(120)).toBe("每 2 小时更新");
    expect(formatAutoUpdateLabel(90)).toBe("每 1 小时 30 分钟更新");
  });

  it("监听到 subscriptions-updated 事件后自动拉取最新订阅列表", async () => {
    const callbacks = new Map<string, () => Promise<void> | void>();
    listenMock.mockImplementation(async (event: string, cb: () => Promise<void> | void) => {
      callbacks.set(event, cb);
      return () => {};
    });
    getSubscriptionsMock.mockResolvedValueOnce({
      success: true,
      data: [
        {
          id: "sub-1",
          name: "测试订阅",
          url: "https://example.com",
          format: "v2ray",
          auto_update_interval_minutes: 30,
          last_updated: 1794885000000,
        },
      ],
    });

    const { useSubscriptionStore } = await import("@/stores/subscription.store");
    const store = useSubscriptionStore();
    await store.initEventListeners();

    const handler = callbacks.get("subscriptions-updated");
    expect(handler).toBeTypeOf("function");
    await handler?.();

    expect(getSubscriptionsMock).toHaveBeenCalledTimes(1);
    expect(store.subscriptions[0]?.auto_update_interval_minutes).toBe(30);
  });
});
