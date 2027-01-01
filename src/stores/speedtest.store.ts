/**
 * Pinia Store — 智能测速
 * 作者: TanXiang
 */
import { defineStore } from "pinia";
import { ref } from "vue";
import type { ThroughputResult } from "@/types";
import {
  runLatencyTest,
  runSingleThroughputTest,
  runBatchSpeedTest,
  cancelBatchSpeedTest,
  cancelLatencyTest,
  getSpeedTestResults,
  getLatencyResults,
  listenSpeedTestProgress,
  listenLatencyTestProgress,
  listenProbeLatencySync,
  type BatchProgressPayload,
} from "@/api/ipc/speedtest";
import {
  THROUGHPUT_TEST_DURATION_SEC,
  THROUGHPUT_TEST_CHUNK_BYTES,
  LATENCY_TEST_TIMEOUT_MS,
} from "@/constants";
import { useToast } from "@/composables/useToast";

export const useSpeedtestStore = defineStore("speedtest", () => {
  // 延迟测速结果映射 nodeTag -> ms
  const latencyMap = ref<Record<string, number>>({});
  // 吞吐量测速结果映射 nodeTag -> ThroughputResult
  const throughputMap = ref<Record<string, ThroughputResult>>({});

  /** 测延迟或测速结束后通知 proxyStore 同步刷新策略组与已缓存节点列表 */
  function notifyProxyStoreRefresh(): void {
    void import("@/stores/proxy.store")
      .then(({ useProxyStore }) => useProxyStore().refreshGroups({ forceRefetchCached: true }))
      .catch(() => {});
  }

  /** 切换订阅后清空测速缓存：节点池已换，旧订阅的延迟/吞吐对新池无意义
   *  （组 tag 如 auto/proxy 跨订阅同名，残留会显示成「上个订阅的速度」） */
  function clearResults() {
    latencyMap.value = {};
    throughputMap.value = {};
  }

  /** 精准淘汰已失效节点的测速缓存（订阅刷新/节点变动后调用） */
  function pruneResults(validTags: Set<string>) {
    const nextLatency: Record<string, number> = {};
    for (const [tag, val] of Object.entries(latencyMap.value)) {
      if (validTags.has(tag)) nextLatency[tag] = val;
    }
    latencyMap.value = nextLatency;

    const nextThroughput: Record<string, ThroughputResult> = {};
    for (const [tag, val] of Object.entries(throughputMap.value)) {
      if (validTags.has(tag)) nextThroughput[tag] = val;
    }
    throughputMap.value = nextThroughput;
  }

  // 正在独立测速的节点 Tag
  const testingNodes = ref<Set<string>>(new Set());
  // 正在独立测试延迟的节点 Tag
  const testingLatencyNodes = ref<Set<string>>(new Set());
  // 是否正在进行批量/全局延迟测试（并发计数归零时才为 false）
  const isTestingLatency = ref(false);
  // 批量测延迟进度
  const latencyBatchProgress = ref<BatchProgressPayload | null>(null);
  // 用户已请求取消，等待后端终止事件统一收尾
  const latencyBatchCancelled = ref(false);

  // 批量吞吐量测速状态
  const isBatchTesting = ref(false);
  const batchProgress = ref<BatchProgressPayload | null>(null);

  // 用户已请求取消但后端尚未确认（终止事件未到）
  const batchCancelled = ref(false);

  // 并发延迟测试计数：支持多批次同时进行
  let activeLatencyTests = 0;
  let latencySequence = 0;
  let activeLatencyBatch: number | undefined;
  const latencyOwners = new Map<string, number>();
  const cancelledRequests = new Set<number>();

  // 批量测速预铺 loading 的节点快照：终止事件/启动失败据此清理
  let activeBatchTags: string[] = [];

  function clearBatchTestingNodes() {
    if (activeBatchTags.length === 0) return;
    // 直接删键：Vue 3 对 Set 的 delete 只触发订阅了对应 key 的副作用，
    // 整表重建会让所有读 iteration 的组件跟着重算
    activeBatchTags.forEach((tag) => testingNodes.value.delete(tag));
    activeBatchTags = [];
  }

  // 初始化监听
  let unlistenProgress: (() => void) | null = null;
  let unlistenLatencyProgress: (() => void) | null = null;
  let unlistenProbeLatencySync: (() => void) | null = null;

  // init() 幂等哨兵：并发调用共享同一 Promise，防止重复注册事件监听
  let initPromise: Promise<void> | null = null;

  /** 从后端重新同步持久化/内存测速结果；当前会话已收到的数据优先保留。 */
  async function syncThroughputResults() {
    try {
      const res = await getSpeedTestResults();
      if (res.success && res.data) {
        throughputMap.value = { ...res.data, ...throughputMap.value };
      }
    } catch {
      // 结果事件已实时写入；同步失败不应影响任务完成状态。
    }
  }

  /** 监听注册完成哨兵：testLatency/startBatchTest 据此区分「已完成（不让出
   * 微任务，保住 0/total 进度同步出现）」与「进行中（必须等待）」 */
  let initDone = false;

  async function init() {
    if (initPromise) {
      // init 进行中：必须等监听注册完成后才能 invoke（否则进度事件丢失）
      if (!initDone) await initPromise;
      return initPromise;
    }
    initPromise = (async () => {
      const [res, latencyRes] = await Promise.all([
        getSpeedTestResults(),
        getLatencyResults().catch(() => ({ success: false, data: undefined })),
      ]);
      if (res.success && res.data) {
        throughputMap.value = { ...res.data, ...throughputMap.value };
      }
      if (latencyRes.success && latencyRes.data) {
        // 当前会话已手动测过的节点优先保留，用后端快照补齐其余节点
        latencyMap.value = { ...latencyRes.data, ...latencyMap.value };
      }

      if (!unlistenProgress) {
        unlistenProgress = await listenSpeedTestProgress((payload) => {
          // 终止事件：后端在批次结束（完成或取消）时发送
          // current_index === total 且 current_node 为空串的哨兵事件
          const isTerminal =
            payload.current_index === payload.total &&
            payload.total > 0 &&
            !payload.current_node;

          if (isTerminal) {
            // 终止事件统一复位一切状态（正常完成或取消），并从持久层补齐可能错过的结果。
            isBatchTesting.value = false;
            batchCancelled.value = false;
            batchProgress.value = null;
            clearBatchTestingNodes();
            void syncThroughputResults();
            notifyProxyStoreRefresh();
            return;
          }

          // 取消等待期：忽略普通进度事件，等终止事件统一收尾，
          // 防止后端未及时停止时 UI 卡在"测速中"
          if (batchCancelled.value) return;

          batchProgress.value = payload;
          // 注意：最后一个节点的"开始测速"事件同样满足 current_index === total，
          // 因此不能仅凭 index 判断批次结束，需依赖终止事件
          isBatchTesting.value = payload.current_index <= payload.total;
          if (payload.result && payload.current_node) {
            // 键级赋值：只有订阅了该 tag 的卡片重渲染；整体替换 map 会让
            // 整个节点列表随每次进度事件全量 patch
            throughputMap.value[payload.current_node] = payload.result;
            // 该节点已出结果，撤掉它预铺的 loading（其余待测节点保持转圈）
            testingNodes.value.delete(payload.current_node);
          }
        });
      }

      if (!unlistenLatencyProgress) {
        unlistenLatencyProgress = await listenLatencyTestProgress((payload) => {
          const id = payload.request_id;
          if (id != null && payload.current_node && latencyOwners.get(payload.current_node) !== id) return;
          if (id != null && !payload.current_node && id !== activeLatencyBatch) return;
          if (id != null && cancelledRequests.has(id) && payload.current_node) return;
          if (id === null && activeLatencyTests > 0) return;
          const isTerminal =
            payload.current_index === payload.total &&
            payload.total > 0 &&
            !payload.current_node;

          if (isTerminal) {
            latencyBatchProgress.value = null;
            latencyBatchCancelled.value = false;
            notifyProxyStoreRefresh();
            return;
          }

          // 单节点测试或已结束批次也会走同一事件流；没有活动批量进度时只回填结果，
          // 绝不能让迟到事件重新创建底部 Dock。
          // current_index > 0 守卫：真实结果事件的序号从 1 起（record_latency_result
          // 先递增再发）；后端等锁期间的「排队中」事件序号为 0，不是任何节点的
          // 延迟，不能写进 latencyMap（2026-10-20）。
          if (payload.current_node && payload.current_index > 0 && payload.delay >= 0 && !latencyBatchCancelled.value) {
            // 键级赋值：300+ 节点批量测延迟时，进度事件高频到达，
            // 整体替换 map 会连带整个列表重渲染（卡顿主因）
            latencyMap.value[payload.current_node] = payload.delay;
            // 出结果的节点即刻撤掉预铺 loading，未测节点继续转圈
            testingLatencyNodes.value.delete(payload.current_node);
          }

          const activeBatch = latencyBatchProgress.value;
          if (!activeBatch || latencyBatchCancelled.value) return;

          // 过滤吞吐联动单点补测事件（total === 1），避免覆盖正在进行的批量延迟进度条
          if (payload.total > 1 || activeBatch.total === 1) {
            latencyBatchProgress.value = {
              current_index: payload.current_index,
              total: payload.total,
              current_node: payload.current_node,
            };
          }
        });
      }

      if (!unlistenProbeLatencySync) {
        unlistenProbeLatencySync = await listenProbeLatencySync((updates) => {
          if (!updates || typeof updates !== "object") return;
          for (const [tag, ms] of Object.entries(updates)) {
            if (!tag || typeof ms !== "number" || ms < 0) continue;
            // 正在手动测延迟中的节点跳过静默回填，防止覆盖刚清掉准备转圈的「未测」状态
            if (testingLatencyNodes.value.has(tag)) continue;
            // 键级赋值：后台探测同步是整表更新，但只在值真变化时才写
            if (latencyMap.value[tag] !== ms) {
              latencyMap.value[tag] = ms;
            }
          }
        });
      }
      initDone = true;
    })().catch((e) => {
      // 初始化失败不应缓存失败的 Promise，允许下次重试
      initDone = false;
      initPromise = null;
      throw e;
    });
    return initPromise;
  }

  /** 延迟测试 (支持单个或多个节点，支持多批次并发) */
  async function testLatency(groupTag: string, nodeTags: string[]) {
    // 监听必须先于 invoke 注册，避免页面刚激活便立即点击时漏掉整批结果事件。
    // initDone=false（从未 init 或 init 仍在注册监听）时等待落定；
    // 已完成时不让出微任务——保住「调用即出现 0/total 进度」的同步契约。
    if (!initDone) await init();

    // 记录本批次 tags 快照：并发场景下 finally 只删自己批次的节点，
    // 避免批次 A 结束时误删批次 B 仍在测试中的标记
    const batchTags = [...nodeTags];

    const requestId = ++latencySequence;
    // 保留上次观测值。加载态单独显示，缺测和取消不会清空健康记录。
    for (const tag of batchTags) latencyOwners.set(tag, requestId);
    if (batchTags.length > 1) {
      activeLatencyBatch = requestId;
      latencyBatchCancelled.value = false;
    }

    activeLatencyTests++;
    isTestingLatency.value = true;
    batchTags.forEach((tag) => testingLatencyNodes.value.add(tag));
    testingLatencyNodes.value = new Set(testingLatencyNodes.value);

    // 批量测试（大于1个节点）时，初始化批量进度条
    if (batchTags.length > 1) {
      latencyBatchProgress.value = {
        current_index: 0,
        total: batchTags.length,
        current_node: "正在准备测延迟...",
      };
    }

    try {
      const res = await runLatencyTest(groupTag, nodeTags, requestId);
      if (res.success && res.data && !cancelledRequests.has(requestId)) {
        // 已通过事件回填的节点可能有更新的后台观测，批尾只补漏。
        for (const [tag, delay] of Object.entries(res.data)) {
          if (latencyOwners.get(tag) === requestId && testingLatencyNodes.value.has(tag)) {
            latencyMap.value[tag] = delay;
          }
        }
      }
      return res;
    } finally {
      cancelledRequests.delete(requestId);
      for (const tag of batchTags) {
        if (latencyOwners.get(tag) !== requestId) continue;
        latencyOwners.delete(tag);
        testingLatencyNodes.value.delete(tag);
      }
      if (activeLatencyBatch === requestId) {
        activeLatencyBatch = undefined;
        latencyBatchProgress.value = null;
        latencyBatchCancelled.value = false;
      }
      activeLatencyTests--;
      if (activeLatencyTests <= 0) {
        activeLatencyTests = 0; // 容错：异常路径下防止负数
        isTestingLatency.value = false;
        latencyBatchProgress.value = null;
        latencyBatchCancelled.value = false;
      }
    }
  }

  /** 取消批量延迟测试 */
  async function cancelLatencyBatch() {
    latencyBatchCancelled.value = true;
    const id = activeLatencyBatch;
    if (id != null) cancelledRequests.add(id);
    const res = await cancelLatencyTest();
    if (!res.success && activeLatencyBatch === id) {
      latencyBatchCancelled.value = false;
      if (id != null) cancelledRequests.delete(id);
    }
    return res;
  }

  /** 单节点吞吐量测试 */
  async function testSingleThroughput(nodeTag: string) {
    testingNodes.value.add(nodeTag); // Set.add 自身即响应式，无需整表重建

    // 2026-10-20：启动即清旧值——重测时旧结果不再顶着"已完成"观感
    delete throughputMap.value[nodeTag];

    try {
      const res = await runSingleThroughputTest(nodeTag);
      if (res.success && res.data) {
        throughputMap.value[nodeTag] = res.data;
        notifyProxyStoreRefresh();
      }
      return res;
    } finally {
      testingNodes.value.delete(nodeTag);
    }
  }

  /** 开始批量吞吐量测速 */
  async function startBatchTest(groupTag: string, nodeTags: string[]) {
    // 无条件等待未完成的 init（同 testLatency）：initPromise 非空 ≠ 监听已注册
    if (!initDone) await init();
    isBatchTesting.value = true;
    batchCancelled.value = false;
    // 点击即把本批全部节点标为测速中：旧结果不再顶着"已完成"的观感，
    // 之后每收到一条结果事件撤掉对应节点（终止事件兜底清剩余）
    activeBatchTags = [...nodeTags];
    activeBatchTags.forEach((tag) => testingNodes.value.add(tag));
    // 2026-10-20：启动即清除本批旧测速结果（同 testLatency 语义）——
    // 旧速度值/失败标记不残留，未出结果的节点显示转圈而非上一轮数字。
    // 逐键删除而非整表替换，避免全列表重渲染
    activeBatchTags.forEach((tag) => {
      delete throughputMap.value[tag];
    });
    // 立即铺一条 0/total 进度：批次首个节点结束前后端不发事件，
    // 留空会让进度条（连带取消按钮）在整批首轮探测期间缺席
    batchProgress.value = {
      current_index: 0,
      total: nodeTags.length,
      current_node: "正在准备测速...",
    };
    try {
      const res = await runBatchSpeedTest(groupTag, nodeTags);
      // Rust 端 run_batch 为 fire-and-forget：invoke 结果仅反映"启动是否成功"。
      // 启动失败（reject 或 success=false）时后端没有批次在跑，直接复位即可；
      // 启动成功后 isBatchTesting 由终止事件复位。
      if (!res.success) {
        isBatchTesting.value = false;
        batchProgress.value = null;
        clearBatchTestingNodes();
        useToast().error("批量测速启动失败", res.error ?? "请确认 Sing-box 核心是否在运行。");
      }
      return res;
    } catch (e) {
      // invoke 本身抛错（超时/后端异常）→ 批次未启动，复位并提示
      isBatchTesting.value = false;
      batchProgress.value = null;
      clearBatchTestingNodes();
      useToast().error("批量测速启动失败", "与后端通信异常，请稍后重试。");
      throw e;
    }
  }

  /** 取消批量测速 */
  async function cancelBatch() {
    // 立即标记取消，终止事件到达前忽略进度事件；
    // isBatchTesting 等状态由后端终止事件统一复位
    batchCancelled.value = true;
    const res = await cancelBatchSpeedTest();
    if (!res.success) {
      // 取消指令未送达后端：回滚取消标记，恢复进度接收
      batchCancelled.value = false;
    }
    return res;
  }

  return {
    latencyMap,
    throughputMap,
    clearResults,
    pruneResults,
    testingNodes,
    testingLatencyNodes,
    isTestingLatency,
    latencyBatchProgress,
    latencyBatchCancelled,
    isBatchTesting,
    batchProgress,
    batchCancelled,
    init,
    testLatency,
    cancelLatencyBatch,
    testSingleThroughput,
    startBatchTest,
    cancelBatch,
    THROUGHPUT_TEST_DURATION_SEC,
    THROUGHPUT_TEST_CHUNK_BYTES,
    LATENCY_TEST_TIMEOUT_MS,
  };
});
