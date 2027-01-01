/**
 * 批量任务进度状态机单测
 *
 * 覆盖三条批量任务（吞吐量测速 / 解锁检测）的前端状态机：
 * 启动即铺出 0/total 进度（否则底部进度条连同取消按钮会在首批探测期间缺席）、
 * 取消后忽略在途事件、终止事件统一复位。
 */
import { describe, it, expect, vi, beforeEach } from "vitest";
import { createPinia, setActivePinia } from "pinia";

/** 后端进度事件回调的捕获位（mock 内注入，测试内手动触发） */
const hub = vi.hoisted(() => ({
  unlockProgressCb: null as null | ((p: any) => void),
  speedProgressCb: null as null | ((p: any) => void),
  latencyProgressCb: null as null | ((p: any) => void),
  probeLatencySyncCb: null as null | ((updates: Record<string, number>) => void),
}));

vi.mock("@/composables/useToast", () => ({
  useToast: () => ({
    error: vi.fn(),
    success: vi.fn(),
    info: vi.fn(),
    warning: vi.fn(),
  }),
}));

vi.mock("@/api/ipc/proxy", () => ({
  getProxyGroups: vi.fn(async () => ({ success: true, data: [] })),
  getGroupNodes: vi.fn(async () => ({ success: true, data: [] })),
  selectGroupNode: vi.fn(async () => ({ success: true })),
  setProxyMode: vi.fn(async () => ({ success: true })),
  getProxyMode: vi.fn(async () => ({ success: true, data: "rule" })),
  updateGroupConfig: vi.fn(async () => ({ success: true })),
  getPipelineStatus: vi.fn(async () => ({ success: true, data: null })),
  closeProxiedConnections: vi.fn(async () => ({ success: true })),
}));

vi.mock("@/api/ipc/unlock", () => ({
  runUnlockCheckSingle: vi.fn(),
  runUnlockCheckBatch: vi.fn(async () => ({ success: true })),
  cancelUnlockCheckBatch: vi.fn(async () => ({ success: true })),
  getLatestUnlockResults: vi.fn(async () => ({ success: true, data: [] })),
  listenUnlockCheckProgress: vi.fn(async (cb: (p: any) => void) => {
    hub.unlockProgressCb = cb;
    return () => {};
  }),
}));

vi.mock("@/api/ipc/speedtest", () => ({
  runLatencyTest: vi.fn(async () => ({ success: true, data: {} })),
  runSingleThroughputTest: vi.fn(),
  runBatchSpeedTest: vi.fn(async () => ({ success: true })),
  cancelBatchSpeedTest: vi.fn(async () => ({ success: true })),
  cancelLatencyTest: vi.fn(async () => ({ success: true })),
  getSpeedTestResults: vi.fn(async () => ({ success: true, data: {} })),
  getLatencyResults: vi.fn(async () => ({ success: true, data: { "boot-node": 88 } })),
  listenSpeedTestProgress: vi.fn(async (cb: (p: any) => void) => {
    hub.speedProgressCb = cb;
    return () => {};
  }),
  listenLatencyTestProgress: vi.fn(async (cb: (p: any) => void) => {
    hub.latencyProgressCb = cb;
    return () => {};
  }),
  listenProbeLatencySync: vi.fn(async (cb: (updates: Record<string, number>) => void) => {
    hub.probeLatencySyncCb = cb;
    return () => {};
  }),
}));

const { useUnlockStore } = await import("@/stores/unlock.store");
const { useSpeedtestStore } = await import("@/stores/speedtest.store");
const { runLatencyTest } = await import("@/api/ipc/speedtest");

beforeEach(() => {
  setActivePinia(createPinia());
});

describe("批量解锁检测进度", () => {
  it("启动瞬间即有 0/total 进度，事件到达后推进", async () => {
    const store = useUnlockStore();
    await store.init();

    const started = store.startBatchCheck("proxy", ["a", "b", "c"]);
    expect(store.isBatchChecking).toBe(true);
    expect(store.batchProgress).toMatchObject({ current_index: 0, total: 3 });
    await started;

    hub.unlockProgressCb!({ current_index: 1, total: 3, current_node: "a" });
    expect(store.batchProgress?.current_index).toBe(1);
  });

  it("取消后冻结在途事件并由终止事件复位", async () => {
    const store = useUnlockStore();
    await store.init();
    await store.startBatchCheck("proxy", ["a", "b"]);
    hub.unlockProgressCb!({ current_index: 1, total: 2, current_node: "a" });

    await store.cancelBatch();
    expect(store.batchCancelled).toBe(true);

    hub.unlockProgressCb!({ current_index: 2, total: 2, current_node: "b" });
    // 进度冻结在取消瞬间（卡片改显"取消中"），取消按钮保持锁定直到终止事件
    expect(store.batchProgress?.current_index).toBe(1);
    expect(store.isBatchChecking).toBe(true);

    hub.unlockProgressCb!({ current_index: 2, total: 2, current_node: "" });
    expect(store.isBatchChecking).toBe(false);
    expect(store.batchProgress).toBe(null);
    expect(store.batchCancelled).toBe(false);
  });

  it("启动即把全部待测节点标为检测中，逐条结果撤掉、终止清剩余", async () => {
    const store = useUnlockStore();
    await store.init();
    await store.startBatchCheck("proxy", ["a", "b", "c"]);
    expect([...store.checkingNodes].sort()).toEqual(["a", "b", "c"]);

    hub.unlockProgressCb!({
      current_index: 1,
      total: 3,
      current_node: "a",
      result: { node_tag: "a" },
    });
    expect(store.unlockMap.a).toBeTruthy();
    expect(store.checkingNodes.has("a")).toBe(false);
    expect(store.checkingNodes.has("b")).toBe(true);

    // c 未出结果（被后端过滤/取消）：终止事件兜底清掉
    hub.unlockProgressCb!({ current_index: 3, total: 3, current_node: "" });
    expect(store.checkingNodes.size).toBe(0);
  });
});

describe("批量延迟测试进度", () => {
  it("完成后清进度，迟到事件只回填结果而不会复活 Dock", async () => {
    const store = useSpeedtestStore();
    await store.init();

    let resolveLatency: ((value: { success: boolean; data: Record<string, number> }) => void) | null = null;
    vi.mocked(runLatencyTest).mockImplementationOnce(
      () => new Promise((resolve) => { resolveLatency = resolve; })
    );

    const testing = store.testLatency("proxy", ["a", "b"]);
    expect(store.latencyBatchProgress).toMatchObject({ current_index: 0, total: 2 });

    hub.latencyProgressCb!({ current_index: 1, total: 2, current_node: "a", delay: 0 });
    expect(store.latencyMap.a).toBe(0);
    expect(store.latencyBatchProgress?.current_index).toBe(1);

    hub.latencyProgressCb!({ current_index: 2, total: 2, current_node: "", delay: 0 });
    expect(store.latencyBatchProgress).toBe(null);

    // 模拟前端保护性超时/迟到事件：不能再创建底部进度卡。
    hub.latencyProgressCb!({ current_index: 2, total: 2, current_node: "b", delay: 123 });
    expect(store.latencyMap.b).toBe(123);
    expect(store.latencyBatchProgress).toBe(null);

    resolveLatency!({ success: true, data: { a: 0, b: 123 } });
    await testing;
    expect(store.isTestingLatency).toBe(false);
  });

  it("启动即把全部待测节点标为测延迟中，逐条结果撤掉对应节点", async () => {
    const store = useSpeedtestStore();
    await store.init();

    let resolveLatency: ((value: { success: boolean; data: Record<string, number> }) => void) | null = null;
    vi.mocked(runLatencyTest).mockImplementationOnce(
      () => new Promise((resolve) => { resolveLatency = resolve; })
    );

    const testing = store.testLatency("proxy", ["a", "b", "c"]);
    expect([...store.testingLatencyNodes].sort()).toEqual(["a", "b", "c"]);

    hub.latencyProgressCb!({ current_index: 1, total: 3, current_node: "a", delay: 42 });
    expect(store.latencyMap.a).toBe(42);
    expect(store.testingLatencyNodes.has("a")).toBe(false);
    expect(store.testingLatencyNodes.has("c")).toBe(true);

    hub.latencyProgressCb!({ current_index: 3, total: 3, current_node: "", delay: 0 });
    resolveLatency!({ success: true, data: { a: 42 } });
    await testing;
    expect(store.testingLatencyNodes.size).toBe(0);
  });

  it("进度事件以键级写入而非整体替换 map/Set（大列表渲染粒度防回归）", async () => {
    const store = useSpeedtestStore();
    await store.init();

    let resolveLatency: ((value: { success: boolean; data: Record<string, number> }) => void) | null = null;
    vi.mocked(runLatencyTest).mockImplementationOnce(
      () => new Promise((resolve) => { resolveLatency = resolve; })
    );

    const testing = store.testLatency("proxy", ["a", "b"]);
    const mapRefBefore = store.latencyMap;
    const setRefBefore = store.testingLatencyNodes;

    hub.latencyProgressCb!({ current_index: 1, total: 2, current_node: "a", delay: 77 });
    // 键级赋值：容器引用不变，只有订阅了对应 tag 的卡片被触发重渲染；
    // 旧实现整体替换 map/Set，会让 300+ 节点列表随每次进度事件全量 patch（卡顿/内存放大主因）
    expect(store.latencyMap).toBe(mapRefBefore);
    expect(store.testingLatencyNodes).toBe(setRefBefore);
    expect(store.latencyMap.a).toBe(77);

    hub.latencyProgressCb!({ current_index: 2, total: 2, current_node: "", delay: 0 });
    resolveLatency!({ success: true, data: { a: 77, b: 88 } });
    await testing;
    expect(store.latencyMap).toBe(mapRefBefore);
    expect(store.latencyMap.b).toBe(88);
  });

  it("取消后冻结在途事件，终止事件统一复位", async () => {
    const store = useSpeedtestStore();
    await store.init();

    let resolveLatency: ((value: { success: boolean; data: Record<string, number> }) => void) | null = null;
    vi.mocked(runLatencyTest).mockImplementationOnce(
      () => new Promise((resolve) => { resolveLatency = resolve; })
    );

    store.latencyMap.b = 93;
    const testing = store.testLatency("proxy", ["a", "b"]);
    hub.latencyProgressCb!({ current_index: 1, total: 2, current_node: "a", delay: 10 });
    await store.cancelLatencyBatch();
    expect(store.latencyBatchCancelled).toBe(true);

    hub.latencyProgressCb!({ current_index: 2, total: 2, current_node: "b", delay: 0 });
    expect(store.latencyBatchProgress?.current_index).toBe(1);

    hub.latencyProgressCb!({ current_index: 2, total: 2, current_node: "", delay: 0 });
    expect(store.latencyBatchCancelled).toBe(false);
    expect(store.latencyBatchProgress).toBe(null);

    resolveLatency!({ success: true, data: { a: 10, b: 0 } });
    await testing;
    expect(store.latencyMap.b).toBe(93);
  });

  it("重叠请求的旧事件、旧批尾及控制面故障均不覆盖较新结果", async () => {
    const store = useSpeedtestStore();
    await store.init();
    let finish!: (v: any) => void;
    vi.mocked(runLatencyTest).mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    const old = store.testLatency("proxy", ["a", "b"]);
    const oldId = vi.mocked(runLatencyTest).mock.calls.at(-1)![2];
    vi.mocked(runLatencyTest).mockResolvedValueOnce({ success: true, data: { a: 30 } });
    await store.testLatency("proxy", ["a"]);
    hub.latencyProgressCb!({ request_id: oldId, current_index: 1, total: 2, current_node: "a", delay: 0 });
    finish({ success: true, data: { a: 0 } });
    await old;
    expect(store.latencyMap.a).toBe(30);
    vi.mocked(runLatencyTest).mockRejectedValueOnce(new Error("IPC"));
    await expect(store.testLatency("proxy", ["a"])).rejects.toThrow("IPC");
    expect(store.latencyMap.a).toBe(30);
  });
});

describe("批量吞吐量测速进度", () => {
  it("启动瞬间即有 0/total 进度，终止事件复位", async () => {
    const store = useSpeedtestStore();
    await store.init();

    const started = store.startBatchTest("proxy", ["a", "b"]);
    expect(store.isBatchTesting).toBe(true);
    expect(store.batchProgress).toMatchObject({ current_index: 0, total: 2 });
    await started;

    hub.speedProgressCb!({ current_index: 2, total: 2, current_node: "" });
    expect(store.isBatchTesting).toBe(false);
    expect(store.batchProgress).toBe(null);
  });

  it("启动即把全部待测节点标为测速中，结果事件逐条撤掉", async () => {
    const store = useSpeedtestStore();
    await store.init();
    await store.startBatchTest("proxy", ["a", "b"]);
    expect([...store.testingNodes].sort()).toEqual(["a", "b"]);

    hub.speedProgressCb!({
      current_index: 1,
      total: 2,
      current_node: "a",
      result: { download_bps: 1024, upload_bps: 512, tested_at: 0 },
    });
    expect(store.throughputMap.a?.download_bps).toBe(1024);
    expect(store.testingNodes.has("a")).toBe(false);
    expect(store.testingNodes.has("b")).toBe(true);

    hub.speedProgressCb!({ current_index: 2, total: 2, current_node: "" });
    expect(store.testingNodes.size).toBe(0);
  });
});

describe("后台探测延迟静默同步", () => {
  it("初始化回填延迟快照，且后台事件静默同步但不覆盖正在手测的节点", async () => {
    const store = useSpeedtestStore();
    await store.init();

    // 初始化应自动从 getLatencyResults 同步快照
    expect(store.latencyMap["boot-node"]).toBe(88);

    // 正在手动测延迟的节点 "a" 不应被后台推送覆盖；普通节点 "c" 与超时节点 "d" 应正常同步
    let resolveLatency: (v: any) => void;
    vi.mocked(runLatencyTest).mockImplementationOnce(
      () => new Promise((r) => { resolveLatency = r; })
    );
    const testing = store.testLatency("proxy", ["a"]);
    await Promise.resolve();
    expect(store.testingLatencyNodes.has("a")).toBe(true);

    hub.probeLatencySyncCb!({ a: 999, c: 120, d: 0 });
    expect(store.latencyMap.a).toBeUndefined();
    expect(store.latencyMap.c).toBe(120);
    expect(store.latencyMap.d).toBe(0);

    resolveLatency!({ success: true, data: { a: 45 } });
    await testing;
    expect(store.latencyMap.a).toBe(45);
  });
});
