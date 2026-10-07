/**
 * ClashWS secret 触发点回归
 *
 * 覆盖两条：secret 拉取失败不得留下空串缓存；构建 WS URL 时若 secret 仍缺失，
 * 必须就地触发一次补齐。旧实现只在模块加载时预热一次，预热失败后 cachedSecret
 * 永远为 null，此后三条通道每次重连都裸着出去（clash_api 启用鉴权时全部 401）。
 */
import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";

const hub = vi.hoisted(() => ({
  invokeCmds: [] as string[],
  urls: [] as string[],
  sockets: [] as any[],
  impl: null as null | ((cmd: string, callIndex: number) => Promise<any>),
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string) => {
    const callIndex = hub.invokeCmds.push(cmd);
    if (!hub.impl) return { success: true, data: "SECRET-FALLBACK" };
    return hub.impl(cmd, callIndex);
  }),
}));

vi.mock("@/stores/settings.store", () => ({
  useSettingsStore: () => ({ settings: { clash_api_port: 9090 } }),
}));

class FakeWebSocket {
  static readonly CLOSED = 3;
  static readonly OPEN = 1;
  readyState = 0;
  onopen: ((ev?: any) => void) | null = null;
  onmessage: ((ev?: any) => void) | null = null;
  onclose: ((ev?: any) => void) | null = null;
  onerror: ((ev?: any) => void) | null = null;
  constructor(url: string) {
    hub.urls.push(url);
    hub.sockets.push(this);
  }
  close(): void {}
}

const failLastSocket = async (delayMs: number) => {
  hub.sockets.at(-1)!.onclose?.({});
  await vi.advanceTimersByTimeAsync(delayMs);
};

describe("clash-ws secret", () => {
  beforeEach(() => {
    vi.resetModules();
    vi.useFakeTimers();
    vi.stubGlobal("WebSocket", FakeWebSocket);
    hub.invokeCmds = [];
    hub.urls = [];
    hub.sockets = [];
    hub.impl = null;
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("预热失败后每次重连都重试补齐，最终带上 token", async () => {
    let resolved = 0;
    hub.impl = async (_cmd, callIndex) => {
      // 第 1 次模拟后端未就绪；第 2 次起返回真 secret
      if (callIndex === 1) throw new Error("core 尚未启动");
      resolved = callIndex;
      return { success: true, data: `SECRET-${callIndex}` };
    };

    const { subscribeTraffic } = await import("@/api/clash-ws");
    subscribeTraffic(() => {});

    // 第 1 次连接：无 token，但取 URL 就触发了补齐（不再只有模块加载那一次）
    expect(hub.urls[0]).not.toContain("token=");
    expect(hub.invokeCmds).toEqual(["core_get_clash_secret"]);
    await vi.advanceTimersByTimeAsync(0);

    // 401 断开 → 退避重连：secret 仍未就绪（失败没被缓存成空串），必须再取一次
    await failLastSocket(1_000);
    expect(hub.urls[1]).not.toContain("token=");
    expect(hub.invokeCmds.length).toBe(2);
    await vi.advanceTimersByTimeAsync(0);
    expect(resolved).toBe(2);

    // secret 已就绪：下一次重连的 URL 带 token
    await failLastSocket(1_500);
    expect(hub.urls[2]).toContain("token=SECRET-2");
  });

  it("后端返回 success=false 时不缓存空串", async () => {
    hub.impl = async (_cmd, callIndex) =>
      callIndex === 1 ? { success: false, error: "未就绪" } : { success: true, data: "SECRET-2" };

    const { subscribeTraffic } = await import("@/api/clash-ws");
    subscribeTraffic(() => {});
    await vi.advanceTimersByTimeAsync(0);

    await failLastSocket(1_000);
    // 旧实现此处会把空串写入缓存并永久短路后续取数，第二次 invoke 不会发生
    expect(hub.invokeCmds.length).toBe(2);
    await vi.advanceTimersByTimeAsync(0);

    await failLastSocket(1_500);
    expect(hub.urls[2]).toContain("token=SECRET-2");
  });
});
