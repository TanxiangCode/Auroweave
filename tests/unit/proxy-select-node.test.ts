/**
 * selectNode 过期回拉守卫回归
 *
 * 连点两个节点时，先发起的那次回拉即使后到，也不得覆盖后一次选择的乐观状态
 * （否则右侧节点列表会闪回旧节点）。旧实现的 token 比对写在 `await
 * fetchGroupNodes()` 之后，而 fetchGroupNodes 内部已经无条件写过 Map，
 * 守卫形同虚设。
 */
import { describe, it, expect, vi, beforeEach } from "vitest";
import { createPinia, setActivePinia } from "pinia";
import type { ProxyNode } from "@/types";

const queue = vi.hoisted(() => ({ scripts: [] as any[] }));

vi.mock("@/api/ipc/proxy", () => ({
  getProxyGroups: vi.fn(async () => ({
    success: true,
    data: [{ tag: "auto", type: "selector", proxies: ["n1", "n2"], now: "n1" }],
  })),
  getGroupNodes: vi.fn(() => queue.scripts.shift()),
  selectGroupNode: vi.fn(async () => ({ success: true })),
  setProxyMode: vi.fn(async () => ({ success: true })),
  getProxyMode: vi.fn(async () => ({ success: true, data: "rule" })),
  updateGroupConfig: vi.fn(async () => ({ success: true })),
  closeAllConnections: vi.fn(async () => ({ success: true })),
  closeProxiedConnections: vi.fn(async () => ({ success: true })),
}));

vi.mock("@/composables/useToast", () => ({
  useToast: () => ({ error: vi.fn(), success: vi.fn(), info: vi.fn(), warning: vi.fn() }),
}));

vi.mock("@/stores/unlock.store", () => ({
  useUnlockStore: () => ({ clearCache: vi.fn(), results: {} }),
}));

vi.mock("@/stores/settings.store", () => ({
  useSettingsStore: () => ({
    settings: { custom_group_rules: [], proxy_mode: "rule", group_configs: {} },
  }),
}));

function deferred<T>() {
  let resolve!: (v: T) => void;
  const p = new Promise<T>((r) => {
    resolve = r;
  });
  return { p, resolve };
}

const nodesWithActive = (activeTag: string) => ({
  success: true,
  data: [
    { tag: "n1", type: "ss", is_active: activeTag === "n1" },
    { tag: "n2", type: "vmess", is_active: activeTag === "n2" },
  ] as ProxyNode[],
});

const tick = () => new Promise((r) => setTimeout(r, 0));

describe("proxy.store selectNode", () => {
  beforeEach(() => {
    vi.resetModules();
    queue.scripts = [];
    const mem = new Map<string, string>();
    vi.stubGlobal("localStorage", {
      getItem: (k: string) => mem.get(k) ?? null,
      setItem: (k: string, v: string) => void mem.set(k, String(v)),
      removeItem: (k: string) => void mem.delete(k),
    });
  });

  it("先发起的回拉后到时被丢弃，保留后一次选择", async () => {
    const { useProxyStore } = await import("@/stores/proxy.store");
    setActivePinia(createPinia());
    const store = useProxyStore();

    queue.scripts = [Promise.resolve(nodesWithActive("n1"))];
    await store.fetchGroups();
    await store.fetchGroupNodes("auto");

    const late = deferred<any>();
    const latest = deferred<any>();
    queue.scripts = [late.p, latest.p];

    // A：先点 n2，其回拉故意晚到
    const a = store.selectNode("auto", "n2");
    await tick();
    // B：随后点 n1，回拉先到
    const b = store.selectNode("auto", "n1");
    await tick();

    latest.resolve(nodesWithActive("n1"));
    await b;
    late.resolve(nodesWithActive("n2"));
    await a;

    const activeTags = (store.nodeMap.get("auto") ?? [])
      .filter((n) => n.is_active)
      .map((n) => n.tag);
    expect(activeTags).toEqual(["n1"]);
  });

  it("未被超越的回拉正常写回", async () => {
    const { useProxyStore } = await import("@/stores/proxy.store");
    setActivePinia(createPinia());
    const store = useProxyStore();

    queue.scripts = [Promise.resolve(nodesWithActive("n1"))];
    await store.fetchGroups();
    await store.fetchGroupNodes("auto");

    const d = deferred<any>();
    queue.scripts = [d.p];
    const a = store.selectNode("auto", "n2");
    await tick();
    d.resolve(nodesWithActive("n2"));
    await a;

    const activeTags = (store.nodeMap.get("auto") ?? [])
      .filter((n) => n.is_active)
      .map((n) => n.tag);
    expect(activeTags).toEqual(["n2"]);
  });
});
