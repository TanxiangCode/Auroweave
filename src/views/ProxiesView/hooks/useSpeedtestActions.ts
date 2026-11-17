/**
 * 测速操作 Hook
 * 作者: TanXiang
 *
 * 职责：管理延迟测试、吞吐量测试、批量测速等操作
 */
import { ref, computed, type Ref, type ComputedRef } from "vue";
import { useProxyStore } from "@/stores/proxy.store";
import { useSpeedtestStore } from "@/stores/speedtest.store";
import { useToast } from "@/composables/useToast";
import { bytesToMB } from "@/utils/format";
import type { ProxyNode } from "@/types";
import { getLatencyTestNodeTags } from "../utils/proxy-page";

interface UseSpeedtestActionsOptions {
  selectedGroupTag: Ref<string>;
  /** 当前筛选/排序后实际可见的节点集合 */
  targetNodes: ComputedRef<ProxyNode[]>;
  /** 当前分组是否为可手动选择的策略组 */
  isSelectorGroup: ComputedRef<boolean>;
}

/**
 * 测速操作 Hook
 *
 * @param options - 依赖注入：分组标签、当前可见节点、是否可选择
 */
export function useSpeedtestActions(options: UseSpeedtestActionsOptions) {
  const proxyStore = useProxyStore();
  const speedtestStore = useSpeedtestStore();
  const toast = useToast();

  const { selectedGroupTag, targetNodes, isSelectorGroup } = options;

  /** 批量测速确认弹窗 */
  const showConfirmModal = ref(false);

  /** 选择节点（切换出口） */
  async function handleNodeSelect(nodeTag: string) {
    if (!selectedGroupTag.value) return;
    if (!isSelectorGroup.value) {
      toast.warning("不支持切换", "该策略组为自动或非手动选择类型，无法手动指定节点。");
      return;
    }
    try {
      // 若当前处于 custom:* 虚拟筛选组视图，点击节点直接切换主选择器 proxy 的出站
      const isVirtualCustom = selectedGroupTag.value.startsWith("custom:");
      const isRealCustom = selectedGroupTag.value.startsWith("custom-");
      const targetGroup = isVirtualCustom ? "proxy" : selectedGroupTag.value;

      const res = await proxyStore.selectNode(targetGroup, nodeTag);
      if (res && res.success) {
        // 自定义真实策略组（如 Selector 类型）仅更新该子策略组内部节点，不影响主出站，依规不提示“节点已切换”
        if (!isRealCustom) {
          toast.success("节点已切换", `当前出站: ${nodeTag}`);
        }
      } else {
        toast.error("切换节点失败", res?.error || "未知错误");
      }
    } catch (e) {
      // IPC 超时/异常：旧实现未捕获，完成提示与错误提示都不会出现
      toast.error("切换节点失败", e instanceof Error ? e.message : String(e));
    }
  }

  /** 测延迟 / 测速后统一刷新分组及节点缓存，保持自定义分组与排序筛选状态同步 */
  async function refreshGroupsAndCurrentNodes() {
    await proxyStore
      .refreshAfterAction({ groupTag: selectedGroupTag.value || undefined })
      .catch(() => {});
  }

  /** 批量延迟测试 */
  async function handleRunLatency() {
    if (!selectedGroupTag.value) return;
    toast.info("正在并发测试延迟...");
    // 批量操作以当前筛选后的可见节点为目标；隐藏超时后不会再测试已隐藏节点。
    const tags = getLatencyTestNodeTags(targetNodes.value);

    if (tags.length === 0) {
      toast.warning("该策略组内没有可供测试的真实节点");
      return;
    }

    try {
      await speedtestStore.testLatency(selectedGroupTag.value, tags);
    } catch (e) {
      // testLatency 失败时 rethrow（节点已标 -1、UI 状态已在 finally 收尾），
      // 但 hook 层必须兜住：否则完成 toast 不弹、收尾刷新不执行、
      // 只有控制台 unhandled rejection
      toast.error("延迟测试失败", e instanceof Error ? e.message : String(e));
      return;
    }

    await refreshGroupsAndCurrentNodes();

    const success = tags.filter(
      (tag) => (speedtestStore.latencyMap[tag] ?? 0) > 0
    ).length;
    toast.success("延迟测试完成", `有效响应: ${success} / 总计: ${tags.length}`);
  }

  /** 单节点延迟测试 */
  async function handleSingleLatency(nodeTag: string) {
    if (!selectedGroupTag.value) return;
    try {
      await speedtestStore.testLatency(selectedGroupTag.value, [nodeTag]);
    } catch (e) {
      toast.error("延迟测试失败", e instanceof Error ? e.message : String(e));
      return;
    }
    await refreshGroupsAndCurrentNodes();
  }

  /** 单节点吞吐量测试 */
  async function handleSingleSpeed(nodeTag: string) {
    toast.info("开始节点吞吐量测试", `正在测试: ${nodeTag}`);
    let res;
    try {
      res = await speedtestStore.testSingleThroughput(nodeTag);
    } catch (e) {
      toast.error("测速失败", e instanceof Error ? e.message : String(e));
      return;
    }
    await refreshGroupsAndCurrentNodes();
    if (res.success && res.data) {
      if (res.data.download_bps > 0) {
        const mbps = bytesToMB(res.data.download_bps);
        toast.success("单节点测速完成", `${nodeTag}: ${mbps} MB/s`);
      } else {
        toast.error("测速源不可用", `${nodeTag} 延迟可达，但所有下载测速源均未返回有效数据`);
      }
    } else {
      toast.error("测速失败", res.error);
    }
  }

  /** 确认批量测速 */
  async function confirmBatchSpeedTest() {
    showConfirmModal.value = false;
    if (!selectedGroupTag.value) return;
    const tags = targetNodes.value.map((n) => n.tag);
    if (tags.length === 0) {
      toast.warning("该策略组内没有可测速的节点");
      return;
    }
    await speedtestStore.startBatchTest(selectedGroupTag.value, tags);
    toast.info("已启动批量串行测速任务");
  }

  /** 批量测速预估信息 */
  const batchEstimate = computed(() => {
    const count = targetNodes.value.length;
    const minutes = Math.ceil(
      (count * speedtestStore.THROUGHPUT_TEST_DURATION_SEC) / 60
    );
    const mb = Math.ceil(
      count * (speedtestStore.THROUGHPUT_TEST_CHUNK_BYTES / (1024 * 1024))
    );
    return { count, minutes, mb };
  });

  return {
    // 状态
    showConfirmModal,
    batchEstimate,
    // 方法
    handleNodeSelect,
    handleRunLatency,
    handleSingleLatency,
    handleSingleSpeed,
    confirmBatchSpeedTest,
  };
}
