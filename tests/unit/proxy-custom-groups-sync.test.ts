/**
 * proxy.store 自定义分组自动同步回归测试
 * 作者: TanXiang
 *
 * 验证：
 * 1. refreshGroups 能感知组内 proxies 成员列表变动，自动重拉已缓存节点列表（含 custom-* 与 proxy）；
 * 2. fetchGroups({ forceRefreshNodes: true }) 会联动重拉 proxy 节点池与已缓存组，供 custom:* 虚拟组即时更新；
 * 3. unlockStore.unlockMap 更新后，applyCustomGroups 能实时匹配出新的解锁节点集合。
 */
import { describe, it, expect, vi, beforeEach } from "vitest";
import { reactive } from "vue";
import { createPinia, setActivePinia } from "pinia";
import type { ProxyGroup, ProxyNode } from "@/types";

const mockState = vi.hoisted(() => ({
  groups: [] as ProxyGroup[],
  nodesByGroup: {} as Record<string, ProxyNode[]>,
  unlockMap: {} as Record<string, any>,
}));

vi.mock("@/api/ipc/proxy", () => ({
  getProxyGroups: vi.fn(async () => ({
    success: true,
    data: mockState.groups.map((g) => ({ ...g, proxies: [...g.proxies] })),
  })),
  getGroupNodes: vi.fn(async (groupTag: string) => ({
    success: true,
    data: (mockState.nodesByGroup[groupTag] ?? []).map((n) => ({ ...n })),
  })),
  selectGroupNode: vi.fn(async () => ({ success: true })),
  setProxyMode: vi.fn(async () => ({ success: true })),
  getProxyMode: vi.fn(async () => ({ success: true, data: "rule" })),
  updateGroupConfig: vi.fn(async () => ({ success: true })),
  closeAllConnections: vi.fn(async () => ({ success: true })),
  closeProxiedConnections: vi.fn(async () => ({ success: true })),
  getPipelineStatus: vi.fn(async () => ({ success: true, data: null })),
}));

vi.mock("@/composables/useToast", () => ({
  useToast: () => ({ error: vi.fn(), success: vi.fn(), info: vi.fn(), warning: vi.fn() }),
}));

vi.mock("@/stores/unlock.store", () => ({
  useUnlockStore: () => ({
    get unlockMap() {
      return mockState.unlockMap;
    },
    refreshResults: vi.fn(async () => {}),
  }),
}));

vi.mock("@/stores/settings.store", () => ({
  useSettingsStore: () => ({
    settings: { custom_group_rules: [], proxy_mode: "rule", group_configs: {} },
    fetchSettings: vi.fn(async () => {}),
    updateSettings: vi.fn(async () => ({ success: true })),
  }),
}));

describe("proxy.store 自定义分组联动刷新", () => {
  beforeEach(() => {
    vi.resetModules();
    const mem = new Map<string, string>();
    vi.stubGlobal("localStorage", {
      getItem: (k: string) => mem.get(k) ?? null,
      setItem: (k: string, v: string) => void mem.set(k, String(v)),
      removeItem: (k: string) => void mem.delete(k),
    });
    mockState.unlockMap = reactive({});
    mockState.groups = [
      { tag: "proxy", type: "selector", proxies: ["custom-Gemini可用", "n1", "n2"], now: "custom-Gemini可用" },
      { tag: "custom-Gemini可用", type: "selector", proxies: ["n1"], now: "n1" },
    ];
    mockState.nodesByGroup = {
      proxy: [
        { tag: "custom-Gemini可用", type: "Selector", is_active: true },
        { tag: "n1", type: "VLESS", is_active: false },
        { tag: "n2", type: "AnyTLS", is_active: false },
      ],
      "custom-Gemini可用": [{ tag: "n1", type: "VLESS", is_active: true }],
    };
  });

  it("refreshGroups 在自定义组成员变化时自动重拉已缓存节点列表", async () => {
    const { useProxyStore } = await import("@/stores/proxy.store");
    setActivePinia(createPinia());
    const store = useProxyStore();

    await store.fetchGroups();
    await store.fetchGroupNodes("proxy");
    await store.fetchGroupNodes("custom-Gemini可用");
    expect(store.nodeMap.get("custom-Gemini可用")?.map((n) => n.tag)).toEqual(["n1"]);

    // 模拟解锁后 custom-Gemini可用 新增成员 n2（分组 tag 不变，仅成员数组变化）
    mockState.groups = [
      { tag: "proxy", type: "selector", proxies: ["custom-Gemini可用", "n1", "n2"], now: "custom-Gemini可用" },
      { tag: "custom-Gemini可用", type: "selector", proxies: ["n1", "n2"], now: "n2" },
    ];
    mockState.nodesByGroup["custom-Gemini可用"] = [
      { tag: "n1", type: "VLESS", is_active: false },
      { tag: "n2", type: "AnyTLS", is_active: true },
    ];

    await store.refreshGroups();
    expect(store.nodeMap.get("custom-Gemini可用")?.map((n) => n.tag)).toEqual(["n1", "n2"]);
    expect(store.nodeMap.get("custom-Gemini可用")?.find((n) => n.tag === "n2")?.is_active).toBe(true);
  });

  it("fetchGroups({ forceRefreshNodes: true }) 强制补拉 proxy 池并触发虚拟 unlock 自定义组重算", async () => {
    const { useProxyStore } = await import("@/stores/proxy.store");
    setActivePinia(createPinia());
    const store = useProxyStore();

    store.customGroupRules = [
      {
        id: "r1",
        name: "Gemini虚拟组",
        enabled: true,
        match_type: "unlock",
        group_type: "virtual",
        keywords: [],
        pattern: "",
        protocols: [],
        unlock: { service: "gemini", status: "yes" },
        order: 0,
      },
    ];

    await store.fetchGroups({ forceRefreshNodes: true });
    expect(store.nodeMap.get("proxy")?.length).toBe(3);

    // 初始仅 n1 解锁，随后 n2 解锁更新
    mockState.unlockMap["n1"] = { node_tag: "n1", services: { gemini: "yes" } };
    const matchedV1 = store.applyCustomGroups(store.nodeMap.get("proxy") ?? []);
    expect(matchedV1.get("Gemini虚拟组")?.map((n) => n.tag)).toEqual(["n1"]);

    mockState.unlockMap["n2"] = { node_tag: "n2", services: { gemini: "yes" } };
    const matchedV2 = store.applyCustomGroups(store.nodeMap.get("proxy") ?? []);
    expect(matchedV2.get("Gemini虚拟组")?.map((n) => n.tag)).toEqual(["n1", "n2"]);
  });

  it("applyCustomGroups 支持多选匹配方式(AND/OR)与多选解锁服务/状态，并兼容旧单选", async () => {
    const { useProxyStore } = await import("@/stores/proxy.store");
    setActivePinia(createPinia());
    const store = useProxyStore();

    const pool: ProxyNode[] = [
      { tag: "日本-VLESS", type: "VLESS", is_active: false },
      { tag: "日本-Trojan", type: "Trojan", is_active: false },
      { tag: "香港-VLESS", type: "VLESS", is_active: false },
    ];
    mockState.unlockMap["日本-VLESS"] = {
      node_tag: "日本-VLESS",
      services: { gemini: "yes", netflix: "risky" },
    };
    mockState.unlockMap["日本-Trojan"] = {
      node_tag: "日本-Trojan",
      services: { gemini: "yes", netflix: "yes" },
    };
    mockState.unlockMap["香港-VLESS"] = {
      node_tag: "香港-VLESS",
      services: { gemini: "no", netflix: "yes" },
    };

    store.customGroupRules = [
      {
        id: "multi-and",
        name: "日区双解锁",
        enabled: true,
        match_type: "keyword",
        match_types: ["keyword", "unlock"],
        match_logic: "all",
        group_type: "virtual",
        keywords: ["日本"],
        pattern: "",
        protocols: [],
        unlock: {
          service: "gemini",
          status: "yes",
          services: ["gemini", "netflix"],
          statuses: ["yes", "risky"],
          service_mode: "all",
        },
        order: 0,
      },
      {
        id: "multi-or",
        name: "VLESS或奈飞全解锁",
        enabled: true,
        match_type: "protocol",
        match_types: ["protocol", "unlock"],
        match_logic: "any",
        group_type: "virtual",
        keywords: [],
        pattern: "",
        protocols: ["vless"],
        unlock: {
          service: "netflix",
          status: "yes",
          services: ["netflix"],
          statuses: ["yes"],
          service_mode: "all",
        },
        order: 1,
      },
    ];

    const grouped = store.applyCustomGroups(pool);
    expect(grouped.get("日区双解锁")?.map((n) => n.tag)).toEqual([
      "日本-VLESS",
      "日本-Trojan",
    ]);
    expect(grouped.get("VLESS或奈飞全解锁")?.map((n) => n.tag)).toEqual([
      "香港-VLESS",
    ]);
  });

  it("支持批量新增、批量启停与批量删除自定义分组规则", async () => {
    const { useProxyStore } = await import("@/stores/proxy.store");
    setActivePinia(createPinia());
    const store = useProxyStore();

    await store.addCustomGroupRulesBatch([
      {
        name: "香港",
        enabled: true,
        match_type: "keyword",
        match_types: ["keyword"],
        keywords: ["HK"],
        pattern: "",
        protocols: [],
        order: 0,
      },
      {
        name: "日本",
        enabled: true,
        match_type: "keyword",
        match_types: ["keyword"],
        keywords: ["JP"],
        pattern: "",
        protocols: [],
        order: 1,
      },
    ]);
    expect(store.customGroupRules.map((r) => r.name)).toEqual(["香港", "日本"]);

    const ids = store.customGroupRules.map((r) => r.id);
    expect(new Set(ids).size).toBe(2);

    await store.setCustomGroupRulesEnabledBatch([ids[0]], false);
    expect(store.customGroupRules[0].enabled).toBe(false);
    expect(store.customGroupRules[1].enabled).toBe(true);

    await store.deleteCustomGroupRulesBatch(ids);
    expect(store.customGroupRules).toHaveLength(0);
  });
});
