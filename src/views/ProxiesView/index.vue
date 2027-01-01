<script setup lang="ts">
/**
 * 代理节点视图 — 主入口
 * 作者: TanXiang
 *
 * 职责：布局拼装、状态绑定、Hook 协调
 * 业务逻辑全部委托至各子组件与 Hook
 */
import { onMounted, onUnmounted, onActivated, onDeactivated, ref, computed, watch } from "vue";
import { useProxyStore } from "@/stores/proxy.store";
import { useSpeedtestStore } from "@/stores/speedtest.store";
import { useUnlockStore } from "@/stores/unlock.store";
import { useSettingsStore } from "@/stores/settings.store";
import { useToast } from "@/composables/useToast";
import { useConfirm } from "@/composables/useConfirm";
import { applyRegionExclusions } from "@/api/ipc/subscription";
import SvgIcon from "@/components/common/SvgIcon.vue";
import BatchTaskDock from "@/components/speedtest/BatchTaskDock.vue";

// 子组件
import GroupSidebar from "./components/GroupSidebar.vue";
import NodeToolbar from "./components/NodeToolbar.vue";
import NodeListPanel from "./components/NodeListPanel.vue";
import BatchSpeedConfirmModal from "./components/BatchSpeedConfirmModal.vue";
import UnlockBatchConfirmModal from "./components/UnlockBatchConfirmModal.vue";
import GroupEditModal from "./components/GroupEditModal.vue";
import RegionManageModal from "./components/RegionManageModal.vue";

// Hooks
import { useProxyGroups } from "./hooks/useProxyGroups";
import { useNodeFilter } from "./hooks/useNodeFilter";
import { useSpeedtestActions } from "./hooks/useSpeedtestActions";
import { useUnlockActions } from "./hooks/useUnlockActions";
import { useRegionRules } from "./hooks/useRegionRules";
import { groupDisplayName } from "@/utils/region";
import { ruleHasUnlockMatch } from "@/utils/custom-group-rule";

// Store 实例（用于模板直接读取批量测速进度等全局状态）
const proxyStore = useProxyStore();
const speedtestStore = useSpeedtestStore();
const unlockStore = useUnlockStore();
const settingsStore = useSettingsStore();
const toast = useToast();

// ==================== Hook 初始化 ====================

const {
  groups, loading, selectedGroupTag,
  systemGroups, regionGroups, customGroups, isCustomGroup,
  isSelectorGroup, routingGroupTags, rawNodes, currentGroup,
  initSelectedGroup, handleGroupSelect,
} = useProxyGroups();

const {
  searchText, sortConfig, sortLabels, unlockFilter, hideTimedOut,
  displayNodes, setSortConfig, clearSearch,
  pinnedSet, togglePinned,
} = useNodeFilter(rawNodes);

const {
  showConfirmModal, batchEstimate,
  handleNodeSelect, handleRunLatency,
  handleSingleLatency, handleSingleSpeed,
  confirmBatchSpeedTest,
} = useSpeedtestActions({
  selectedGroupTag,
  targetNodes: displayNodes,
  isSelectorGroup,
});

const {
  showUnlockModal, unlockBatchEstimate,
  handleSingleUnlockCheck, confirmBatchUnlockCheck,
} = useUnlockActions({
  selectedGroupTag,
  targetNodes: displayNodes,
});

const {
  showRegionModal,
  openRegionModal,
  closeRegionModal,
  editRuleByTag,
} = useRegionRules();

// ==================== 地区分组手动删除 ====================
const confirm = useConfirm();

async function requestRegionDelete(tag: string) {
  if (!tag) return;
  const ok = await confirm.ask({
    title: "删除地区分组",
    message: `确定删除地区分组「${groupDisplayName(tag)}」吗？重建后该组不再生成，可在自定义区域管理中恢复。`,
    confirmText: "删除",
    level: "danger",
  });
  if (!ok) return;

  const cur = settingsStore.settings.region_group_exclusions ?? [];
  if (cur.includes(tag)) return;
  const res = await applyRegionExclusions([...cur, tag]);
  if (res.success) {
    settingsStore.settings.region_group_exclusions = [...cur, tag];
    toast.success("地区分组已删除", "配置已重建，可在自定义区域管理中恢复");
    if (selectedGroupTag.value === tag) {
      selectedGroupTag.value = "proxy";
    }
    await proxyStore.fetchGroups();
    if (selectedGroupTag.value === "proxy") {
      await proxyStore.fetchGroupNodes("proxy");
    }
  } else {
    toast.error("删除失败", res.error || "未知异常");
  }
}

/** 批量恢复被删除的地区分组（自定义区域管理弹窗内触发） */
async function restoreRegionGroups(tags: string[]) {
  if (tags.length === 0) return;
  const tagSet = new Set(tags);
  const cur = settingsStore.settings.region_group_exclusions ?? [];
  const next = cur.filter((t) => !tagSet.has(t));
  const res = await applyRegionExclusions(next);
  if (res.success) {
    settingsStore.settings.region_group_exclusions = next;
    toast.success(
      tags.length > 1 ? `已恢复 ${tags.length} 个地区分组` : "地区分组已恢复",
      "配置已重建"
    );
    await proxyStore.fetchGroups();
  } else {
    toast.error("恢复失败", res.error || "未知异常");
  }
}

/** 恢复单个被删除的地区分组 */
async function restoreRegionGroup(tag: string) {
  await restoreRegionGroups([tag]);
}

/** 含 unlock 匹配的规则名集合（GroupSidebar 时效提示用） */
const unlockRuleNames = computed(() =>
  proxyStore.customGroupRules
    .filter((r) => r.enabled && ruleHasUnlockMatch(r))
    .map((r) => r.name)
);

// ==================== 视图模式 (Grid 网格 / List 列表) ====================
const viewMode = ref<"grid" | "list">(
  (localStorage.getItem("auroweave_proxies_view_mode") as "grid" | "list") || "grid"
);

function handleToggleViewMode(mode: "grid" | "list") {
  viewMode.value = mode;
  localStorage.setItem("auroweave_proxies_view_mode", mode);
}

// ==================== 分组配置编辑（逻辑简单，内联管理） ====================

const showGroupEditModal = ref(false);
const editingGroupTag = ref("");
const editingGroupType = ref("");
const editingGroupConfig = ref<Record<string, any>>({});

/** 打开分组配置编辑弹窗 */
function openGroupEdit(groupTag: string) {
  const group = groups.value.find((g) => g.tag === groupTag);
  if (!group) return;
  editingGroupTag.value = groupTag;
  editingGroupType.value = group.type;
  const saved = settingsStore.settings.group_configs?.[groupTag];
  editingGroupConfig.value = {
    profile: saved?.profile ?? "",
    interval: saved?.interval ? (saved.interval % 60 === 0 ? (saved.interval / 60) + "m" : saved.interval + "s") : (group as any).interval || "3m",
    tolerance: saved?.tolerance ?? (group as any).tolerance ?? 50,
    url: saved?.url || (group as any).url || "https://www.gstatic.com/generate_204",
  };
  showGroupEditModal.value = true;
}


/** 保存分组配置（调用 IPC 持久化，失败不关闭弹窗） */
async function saveGroupConfig() {
  const tag = editingGroupTag.value;
  if (!tag) return;
  const cfg = editingGroupConfig.value;
  try {
    const res = await proxyStore.updateGroupConfig(tag, {
      profile: cfg.profile || undefined,
      interval: cfg.interval,
      tolerance: cfg.tolerance,
      url: cfg.url,
    });
    if (res.success) {
      await settingsStore.fetchSettings();
      toast.success("分组配置已更新");
      showGroupEditModal.value = false;
    } else {
      toast.error("保存分组配置失败", res.error || "未知错误");
    }
  } catch (e) {
    toast.error("保存分组配置失败", e instanceof Error ? e.message : String(e));
  }
}

// ==================== 定位当前节点 ====================

/** 递归追溯策略组的叶子物理节点 */
function resolveLeafNodeTag(startTag: string, allGroups: Array<{ tag: string; now?: string }>): string {
  let curr = startTag;
  let depth = 0;
  while (depth < 6 && curr) {
    const sub = allGroups.find((g) => g.tag === curr);
    if (sub && sub.now && sub.now !== curr) {
      curr = sub.now;
      depth++;
    } else {
      break;
    }
  }
  return curr;
}

/** 当前分组内应该定位的高亮节点 tag（精确支持子组递归与虚拟/物理回退） */
const targetLocateNodeTag = computed(() => {
  const all = groups.value;
  const currentNow = currentGroup.value?.now;

  // 1. 若当前组直接选中节点存在且在当前过滤列表中
  if (currentNow && displayNodes.value.some((n) => n.tag === currentNow)) {
    return currentNow;
  }

  // 2. 若当前组 now 是子策略组（如 auto、HK-auto 等），追溯其物理叶子节点
  if (currentNow) {
    const leaf = resolveLeafNodeTag(currentNow, all);
    if (leaf && displayNodes.value.some((n) => n.tag === leaf)) {
      return leaf;
    }
  }

  // 3. 自定义组（虚拟视图或真实组未选）回退至主选择器 proxy 的工作节点
  if (isCustomGroup.value || selectedGroupTag.value.startsWith("custom-")) {
    const proxyNow = all.find((g) => g.tag === "proxy")?.now;
    if (proxyNow) {
      if (displayNodes.value.some((n) => n.tag === proxyNow)) {
        return proxyNow;
      }
      const proxyLeaf = resolveLeafNodeTag(proxyNow, all);
      if (proxyLeaf && displayNodes.value.some((n) => n.tag === proxyLeaf)) {
        return proxyLeaf;
      }
    }
  }

  // 4. 兜底扫描当前展示列表中是否有 is_active 为 true 的节点
  const activeNode = displayNodes.value.find((n) => n.is_active);
  if (activeNode) {
    return activeNode.tag;
  }

  return "";
});

/** 当前分组内是否有选中节点（定位按钮可用性） */
const hasActiveNode = computed(() => !!targetLocateNodeTag.value);

/** 定位：滚动到当前选中节点卡片并高亮闪烁一拍 */
function handleLocateActive() {
  const tag = targetLocateNodeTag.value;
  if (!tag) {
    toast.warning("当前节点不在展示列表中", "可能已被搜索或筛选条件排除，试试清除过滤");
    return;
  }
  // NodeListPanel 内卡片带 data-node-tag 标记（因插槽容器可能为 display:contents，必须滚动实际卡片元素）
  const el = document.querySelector<HTMLElement>(`[data-node-tag="${CSS.escape(tag)}"]`);
  if (!el) {
    toast.warning("未找到该节点元素", "可能已被过滤条件排除，试试清除搜索或筛选");
    return;
  }
  const card = el.classList.contains("node-card") ? el : (el.querySelector<HTMLElement>(".node-card") ?? el);
  card.scrollIntoView({ behavior: "smooth", block: "center" });
  card.classList.add("locate-flash");
  setTimeout(() => card.classList.remove("locate-flash"), 1200);
}

// ==================== 事件协调 ====================

/** 分组切换：清除搜索 + 调用 Hook */
async function onGroupSelect(groupTag: string) {
  clearSearch();
  await handleGroupSelect(groupTag);
}

// ==================== 生命周期 ====================

/** 定期刷新分组状态（更新 URLTest 组的 now 字段）的定时器 */
let groupRefreshTimer: ReturnType<typeof setInterval> | null = null;
/** 防止同一激活周期内 onMounted 与 onActivated 重复执行 */
let isProxiesActive = false;

/** 手动刷新分组、节点池及解锁结果，保持自定义组与真实组最新同步 */
async function handleManualRefresh() {
  await proxyStore.refreshAfterAction({
    groupTag: selectedGroupTag.value || undefined,
    refreshUnlock: true,
    refetchNodes: true,
  });
}

// 激活初始化：拉取分组与节点数据、初始化测速/解锁 store 并启动 15s 静默轮询。
// 兼容 Vue 3.6 Vapor + RouterView KeepAlive 互操作下首次挂载不触发 onActivated 的情况。
async function activateProxiesView() {
  if (isProxiesActive) return;
  isProxiesActive = true;

  const storesInit = Promise.all([
    speedtestStore.init(),
    unlockStore.init(),
  ]).catch(() => {});

  try {
    await proxyStore.fetchGroups();
  } catch (e) {
    console.warn("进入代理页拉取分组失败:", e);
  }
  try {
    await initSelectedGroup();
  } catch (e) {
    console.warn("进入代理页初始化选中分组失败:", e);
  }
  await storesInit;

  if (!isProxiesActive) return;
  if (groupRefreshTimer) clearInterval(groupRefreshTimer);
  groupRefreshTimer = setInterval(async () => {
    const ok = await proxyStore.refreshGroups();
    if (!ok || groups.value.length === 0) return;
    const tag = selectedGroupTag.value;
    if (!tag || (!tag.startsWith("custom:") && !proxyStore.nodeMap.has(tag))) {
      await initSelectedGroup().catch(() => {});
    }
  }, 15000);
}

function deactivateProxiesView() {
  isProxiesActive = false;
  if (groupRefreshTimer) {
    clearInterval(groupRefreshTimer);
    groupRefreshTimer = null;
  }
}

onMounted(() => {
  proxyStore.loadCustomGroupRules();
  void proxyStore.initEventListeners();
  void activateProxiesView();
});

onActivated(() => {
  void activateProxiesView();
});

// 分组列表从空恢复（如内核重启后后台事件拉回分组）且尚未选中分组时，自动补全初始化
watch(
  () => groups.value.length,
  (len) => {
    if (len > 0 && !selectedGroupTag.value) {
      void initSelectedGroup().catch(() => {});
    }
  }
);

onDeactivated(deactivateProxiesView);
onUnmounted(deactivateProxiesView);
</script>

<template>
  <div class="proxies-view">
    <!-- 页面标题由全局顶栏 routeTitle 提供（Windows 无边框自绘标题栏同样常驻显示），
         内容区不再重复渲染标题与副标题 -->

    <!-- 双栏布局区域 -->
    <div v-if="groups.length > 0" class="proxies-layout">
      <!-- 左栏：分组选择器 -->
      <GroupSidebar
        :system-groups="systemGroups"
        :region-groups="regionGroups"
        :custom-groups="customGroups"
        :custom-rules-count="proxyStore.customGroupRules.length"
        :unlock-rule-names="unlockRuleNames"
        :recent-groups="proxyStore.recentGroups"
        :selected-group-tag="selectedGroupTag"
        :routing-group-tags="routingGroupTags"
        @select="onGroupSelect"
        @edit-group="openGroupEdit"
        @manage-regions="openRegionModal"
        @edit-rule="editRuleByTag"
        @delete-region="requestRegionDelete"
      />

      <!-- 右栏：节点内容区 -->
      <main class="nodes-content glass-effect">
        <!-- 工具栏 -->
        <NodeToolbar
          :group-tag="selectedGroupTag"
          :node-count="rawNodes.length"
          :filtered-count="displayNodes.length"
          :is-filtering="!!searchText.trim() || !!unlockFilter || hideTimedOut"
          :search-text="searchText"
          :sort-config="sortConfig"
          :sort-labels="sortLabels"
          :view-mode="viewMode"
          :is-testing-latency="speedtestStore.isTestingLatency"
          :is-batch-speed-testing="speedtestStore.isBatchTesting"
          :is-unlock-checking="unlockStore.isBatchChecking"
          :unlock-filter="unlockFilter"
          :hide-timed-out="hideTimedOut"
          :has-active-node="hasActiveNode"
          @update:search-text="searchText = $event"
          @update:unlock-filter="unlockFilter = $event"
          @update:hide-timed-out="hideTimedOut = $event"
          @update-sort="setSortConfig"
          @toggle-view-mode="handleToggleViewMode"
          @run-latency="handleRunLatency"
          @show-batch-modal="showConfirmModal = true"
          @show-unlock-modal="showUnlockModal = true"
          @locate-active="handleLocateActive"
          @refresh="handleManualRefresh"
        />

        <!-- 节点列表 -->
        <NodeListPanel
          :nodes="displayNodes"
          :raw-count="rawNodes.length"
          :loading="loading"
          :search-text="searchText"
          :unlock-filter="unlockFilter"
          :hide-timed-out="hideTimedOut"
          :is-selectable="isSelectorGroup"
          :layout-mode="viewMode"
          :fetch-error="proxyStore.error"
          :pinned-set="pinnedSet"
          @select="handleNodeSelect"
          @test-latency="handleSingleLatency"
          @test-speed="handleSingleSpeed"
          @check-unlock="handleSingleUnlockCheck"
          @toggle-pin="togglePinned"
          @refresh-groups="handleManualRefresh"
        />
      </main>
    </div>

    <!-- 异常或空状态 -->
    <div v-else class="state-tip-full">
      <SvgIcon name="proxies" :size="48" class="empty-icon" />
      <p>未检测到运行中的代理节点组。</p>
      <p class="sub-tip">请确保 Sing-box 后台核心已成功启动且配置导入正确。</p>
      <button class="btn-retry" @click="handleManualRefresh">
        <SvgIcon name="refresh" :size="12" class="icon-gap" />
        重试刷新
      </button>
    </div>

    <!-- 批量任务聚合吸底 Dock（自适应横向并排，支持测延迟、测速与解锁检测，总高度锁定） -->
    <BatchTaskDock />

    <!-- 弹窗区 -->
    <BatchSpeedConfirmModal
      :visible="showConfirmModal"
      :group-tag="selectedGroupTag"
      :node-count="batchEstimate.count"
      :estimate-minutes="batchEstimate.minutes"
      :estimate-mb="batchEstimate.mb"
      @close="showConfirmModal = false"
      @confirm="confirmBatchSpeedTest"
    />

    <UnlockBatchConfirmModal
      :visible="showUnlockModal"
      :group-tag="selectedGroupTag"
      :node-count="unlockBatchEstimate.count"
      :estimate-minutes="unlockBatchEstimate.minutes"
      @close="showUnlockModal = false"
      @confirm="confirmBatchUnlockCheck"
    />

    <GroupEditModal
      :visible="showGroupEditModal"
      :group-tag="editingGroupTag"
      :group-type="editingGroupType"
      :config="editingGroupConfig"
      @close="showGroupEditModal = false"
      @save="saveGroupConfig"
    />

    <RegionManageModal
      :visible="showRegionModal"
      :excluded-groups="settingsStore.settings.region_group_exclusions ?? []"
      @close="closeRegionModal"
      @restore-region="restoreRegionGroup"
      @restore-regions="restoreRegionGroups"
    />
  </div>
</template>

<style scoped>
.proxies-view {
  padding: var(--space-5);
  height: 100%;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}

.proxies-layout {
  display: flex;
  gap: var(--space-4);
  /* flex:1 填满剩余高度；批量进度条出现在底部时自动让出空间
     （原 height:100% 会把进度条挤出视口） */
  flex: 1;
  min-height: 0;
  overflow: hidden;
}

/* 右栏：节点内容区 */
.nodes-content {
  flex: 1;
  display: flex;
  flex-direction: column;
  padding: var(--space-5);
  overflow: hidden;
}

/* 批量测速进度条 */
.batch-progress-card {
  padding: var(--space-3) var(--space-4);
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  flex-shrink: 0;
}

.btn-cancel {
  align-self: flex-end;
  background: transparent;
  border: none;
  color: var(--accent-red);
  font-size: var(--text-xs);
  cursor: pointer;
}

/* 异常与空状态 */
.state-tip-full {
  flex: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  color: var(--text-secondary);
  gap: var(--space-3);
}

.empty-icon {
  color: var(--text-tertiary);
}

.sub-tip {
  font-size: var(--text-xs);
  color: var(--text-tertiary);
}

.btn-retry {
  display: flex;
  align-items: center;
  padding: var(--space-2) var(--space-4);
  background: var(--accent-blue-glow);
  border: 1px solid var(--accent-blue);
  border-radius: var(--radius-sm);
  color: var(--accent-blue);
  cursor: pointer;
  transition: all var(--duration-fast);
}

.btn-retry:hover {
  background: var(--accent-blue);
  color: var(--text-on-accent);
}

.icon-gap {
  margin-right: 4px;
}
</style>
