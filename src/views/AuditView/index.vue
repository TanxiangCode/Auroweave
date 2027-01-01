<script setup lang="ts">
/**
 * 安全审核与连接审计看板 — 主入口
 * 作者: TanXiang
 *
 * 职责：全景仪表盘、多维过滤流控、三重视图协同与溯源抽屉交互
 */
import { ref, computed } from "vue";
import { useConnectionStore } from "@/stores/connection.store";
import { useProxyStore } from "@/stores/proxy.store";
import { useSettingsStore } from "@/stores/settings.store";
import { useConnectionAudit } from "./hooks/useConnectionAudit";
import BaseIcon from "@/components/common/BaseIcon.vue";
import AuditOverviewBanner from "@/components/audit/AuditOverviewBanner.vue";
import AuditFilterToolbar, { type AuditSortMode } from "@/components/audit/AuditFilterToolbar.vue";
import SemanticRuleCard from "@/components/audit/SemanticRuleCard.vue";
import QuickCaptureRuleModal from "@/components/audit/QuickCaptureRuleModal.vue";
import ConnectionTable from "@/components/audit/ConnectionTable.vue";
import ConnectionDetailDrawer from "@/components/audit/ConnectionDetailDrawer.vue";
import RawLogStream from "@/components/audit/RawLogStream.vue";
import ConnectivityPanel from "@/components/audit/ConnectivityPanel.vue";
import type { SemanticAuditRecord } from "@/utils/semantic-translator";
import { resolveConnectionNodeName } from "@/utils/connection-route";
import { formatSpeed } from "@/utils/format";

const connectionStore = useConnectionStore();
const proxyStore = useProxyStore();
const settingsStore = useSettingsStore();
const {
  isPaused,
  activeRecords,
  allRecords,
  handleCloseConnection,
  handleCloseAllConnections,
  handleCloseFilteredConnections,
  clearHistory,
} = useConnectionAudit();

// 视图与过滤状态
const viewMode = ref<"semantic" | "table" | "raw" | "connectivity">("semantic");
const searchQuery = ref("");
const statusFilter = ref<"all" | "proxied" | "direct" | "blocked" | "lan">("all");
const protocolFilter = ref<"all" | "tcp" | "udp">("all");
// 悬停自动暂停开关（默认关闭，由用户自主开启）
const autoPauseOnHover = ref(false);
// 手动暂停标志：用户点击暂停按钮后，鼠标离开不再自动恢复
const manuallyPaused = ref(false);
// 历史会话显示开关：默认关闭（仅展示活跃连接），勾选后附加历史记录
const showHistory = ref(false);
// 排序方式（语义流/明细表共用）：default 保持原有"活跃优先+最新在前"顺序
const sortMode = ref<AuditSortMode>("default");
// 升降序切换：作用于 time/traffic/domain 排序键（default 模式下忽略）
const sortAscending = ref(false);

function handleTogglePause() {
  // 点击"暂停/恢复"按钮时切换手动暂停标志
  manuallyPaused.value = !isPaused.value;
  isPaused.value = !isPaused.value;
}

// 选中的单条连接（详情抽屉）
const selectedRecord = ref<SemanticAuditRecord | null>(null);

// 活跃连接 ID 集合
const activeIdSet = computed(() => new Set(activeRecords.value.map((r) => r.id)));

/** 判断记录是否属于局域网相关连接（外部局域网设备接入 或 访问内网目标） */
function isLanRecord(r: SemanticAuditRecord): boolean {
  return Boolean(r.isLanClient || r.category === "局域网");
}

/** 当前作用域内（受活跃/历史开关控制）的局域网连接数量 */
const lanCount = computed(() => {
  const scope = showHistory.value ? allRecords.value : activeRecords.value;
  return scope.filter(isLanRecord).length;
});

/** 局域网接入设备实时汇总（按来源 IP 聚合活跃连接） */
const lanClientSummary = computed(() => {
  const map = new Map<string, { ip: string; count: number; downloadSpeed: number; uploadSpeed: number }>();
  for (const r of activeRecords.value) {
    if (!r.isLanClient || !r.sourceIP) continue;
    const prev = map.get(r.sourceIP);
    if (prev) {
      prev.count++;
      prev.downloadSpeed += r.download_speed || 0;
      prev.uploadSpeed += r.upload_speed || 0;
    } else {
      map.set(r.sourceIP, {
        ip: r.sourceIP,
        count: 1,
        downloadSpeed: r.download_speed || 0,
        uploadSpeed: r.upload_speed || 0,
      });
    }
  }
  return Array.from(map.values()).sort((a, b) => b.count - a.count);
});

function toggleLanIpFilter(ip: string) {
  searchQuery.value = searchQuery.value.trim() === ip ? "" : ip;
}

// 过滤后的记录列表
// 性能：/connections WS 每秒推全量快照触发本 computed 重算——无任何过滤
// 条件时短路返回原引用，跳过整表 filter 链与数组重建
const filteredRecords = computed(() => {
  const noStatus = statusFilter.value === "all";
  const noProtocol = protocolFilter.value === "all";
  const noSearch = !searchQuery.value.trim();
  const showAll = showHistory.value;
  if (noStatus && noProtocol && noSearch && showAll) {
    return allRecords.value;
  }

  let list = allRecords.value;

  // 0. 活跃/历史开关：关闭时仅保留活跃连接
  if (!showAll) {
    list = list.filter((r) => activeIdSet.value.has(r.id));
  }

  // 1. 状态胶囊过滤
  if (!noStatus) {
    if (statusFilter.value === "lan") {
      list = list.filter(isLanRecord);
    } else {
      list = list.filter((r) => r.type === statusFilter.value);
    }
  }

  // 2. 协议过滤
  if (!noProtocol) {
    list = list.filter((r) => (r.network || "tcp").toLowerCase() === protocolFilter.value);
  }

  // 3. 关键词多维搜索 (进程名 / 来源IP / 域名 / IP / 规则 / 策略 / 实际节点)
  const q = searchQuery.value.trim().toLowerCase();
  if (q) {
    list = list.filter((r) => {
      const nodeName = resolveConnectionNodeName(r, proxyStore.groups).toLowerCase();
      return (
        r.domain.toLowerCase().includes(q) ||
        r.appDisplayName.toLowerCase().includes(q) ||
        r.process.toLowerCase().includes(q) ||
        r.outbound.toLowerCase().includes(q) ||
        r.ruleMatched.toLowerCase().includes(q) ||
        nodeName.includes(q) ||
        (r.sourceIP && r.sourceIP.toLowerCase().includes(q)) ||
        (r.chains && r.chains.some((c) => c.toLowerCase().includes(q))) ||
        (r.destinationIP && r.destinationIP.includes(q))
      );
    });
  }

  return list;
});

// 排序：叠加在过滤链之后。default 保持原顺序零开销（直接返回过滤结果）；
// 其余模式浅拷贝后排序，避免每拍 WS 快照 mutate 原数组
const sortedRecords = computed(() => {
  const list = filteredRecords.value;
  if (sortMode.value === "default") return list;

  const dir = sortAscending.value ? 1 : -1;
  const sorted = [...list];
  switch (sortMode.value) {
    case "time-desc":
    case "time-asc":
      // start 为连接建立时间戳；缺值（0）排末尾避免污染时间序
      sorted.sort((a, b) =>
        (a.start || 0) === (b.start || 0) ? 0 : (a.start || 0) < (b.start || 0) ? -1 : 1
      );
      if (dir === -1) sorted.reverse();
      break;
    case "speed-desc": {
      const speedOf = (r: SemanticAuditRecord) => (r.download_speed || 0) + (r.upload_speed || 0);
      sorted.sort((a, b) => speedOf(a) - speedOf(b));
      if (dir === -1) sorted.reverse();
      break;
    }
    case "traffic-desc": {
      const trafficOf = (r: SemanticAuditRecord) => (r.download_bytes || 0) + (r.upload_bytes || 0);
      sorted.sort((a, b) => trafficOf(a) - trafficOf(b));
      if (dir === -1) sorted.reverse();
      break;
    }
    case "domain-asc":
      sorted.sort((a, b) => a.domain.localeCompare(b.domain, "zh-Hans-CN"));
      if (dir === -1) sorted.reverse();
      break;
  }
  return sorted;
});

const captureTarget = ref<SemanticAuditRecord | null>(null);
const closeConfirmVisible = ref(false);

/** 当前筛选范围内仍处于活跃状态的连接 ID 列表 */
const filteredActiveIds = computed(() =>
  filteredRecords.value
    .filter((r) => activeIdSet.value.has(r.id))
    .map((r) => r.id)
);

/** 当前是否应用了搜索/状态/协议筛选 */
const hasActiveFilter = computed(
  () =>
    Boolean(searchQuery.value.trim()) ||
    statusFilter.value !== "all" ||
    protocolFilter.value !== "all"
);

function openCloseConfirm() {
  if (activeRecords.value.length === 0) return;
  closeConfirmVisible.value = true;
}

async function confirmCloseAll() {
  closeConfirmVisible.value = false;
  await handleCloseAllConnections();
}

async function confirmCloseFiltered() {
  const ids = [...filteredActiveIds.value];
  closeConfirmVisible.value = false;
  await handleCloseFilteredConnections(ids);
}

function handleSelectRecord(record: SemanticAuditRecord) {
  selectedRecord.value = record;
}

function handleCaptureDomain(record: SemanticAuditRecord) {
  captureTarget.value = record;
}

function handleMouseEnter() {
  if (autoPauseOnHover.value && !manuallyPaused.value) {
    isPaused.value = true;
  }
}

function handleMouseLeave() {
  // 手动暂停时不被悬停逻辑自动恢复
  if (autoPauseOnHover.value && !manuallyPaused.value) {
    isPaused.value = false;
  }
}
</script>

<template>
  <div class="audit-view">
    <!-- 页面标题由全局顶栏 routeTitle 提供（Windows 无边框自绘标题栏同样常驻显示），
         内容区不再重复渲染标题与副标题 -->

    <!-- 顶部紧凑全景指标看板与流控 -->
    <AuditOverviewBanner
      :active-count="activeRecords.length"
      :proxied-count="connectionStore.stats.today_proxied"
      :direct-count="connectionStore.stats.today_direct"
      :blocked-count="connectionStore.stats.today_blocked"
      :download-speed="connectionStore.formatSpeed(connectionStore.rawDownloadSpeed)"
      :upload-speed="connectionStore.formatSpeed(connectionStore.rawUploadSpeed)"
      :is-paused="isPaused"
      @toggle-pause="handleTogglePause"
      @close-all="openCloseConfirm"
      @clear-history="clearHistory"
    />

    <!-- 多维过滤工具栏
         第一行：视图 Tab + 事件统计（所有视图常驻）
         第二行：搜索/状态/协议过滤 + 排序方式（仅语义流/明细表显示，raw/connectivity 整行隐藏） -->
    <AuditFilterToolbar
      v-model:search-query="searchQuery"
      v-model:status-filter="statusFilter"
      v-model:protocol-filter="protocolFilter"
      v-model:view-mode="viewMode"
      v-model:auto-pause-on-hover="autoPauseOnHover"
      v-model:sort-mode="sortMode"
      v-model:sort-ascending="sortAscending"
      v-model:show-history="showHistory"
      :total-count="allRecords.length"
      :match-count="filteredRecords.length"
      :lan-count="lanCount"
      :is-paused="isPaused"
    />

    <!-- 局域网接入设备与状态概览条（仅语义流/明细表且存在局域网设备或选中局域网筛选时展示） -->
    <div
      v-if="(viewMode === 'semantic' || viewMode === 'table') && (lanClientSummary.length > 0 || statusFilter === 'lan')"
      class="lan-summary-bar glass-effect"
    >
      <template v-if="lanClientSummary.length > 0">
        <span class="lan-summary-title">
          <BaseIcon name="Network" :size="13" />
          局域网接入设备 ({{ lanClientSummary.length }})
        </span>
        <div class="lan-chips">
          <button
            v-for="dev in lanClientSummary"
            :key="dev.ip"
            class="lan-chip"
            :class="{ active: searchQuery.trim() === dev.ip }"
            :title="`点击聚焦设备 ${dev.ip} 的连接（再次点击取消）`"
            @click="toggleLanIpFilter(dev.ip)"
          >
            <span class="lan-chip-ip">{{ dev.ip }}</span>
            <span class="lan-chip-meta">{{ dev.count }} 连接</span>
            <span v-if="dev.downloadSpeed > 0 || dev.uploadSpeed > 0" class="lan-chip-speed">
              ↓{{ formatSpeed(dev.downloadSpeed) }}
            </span>
          </button>
        </div>
      </template>
      <span v-else class="lan-empty-hint">
        <BaseIcon name="Info" :size="13" />
        <template v-if="settingsStore.settings.allow_lan">
          已开启允许局域网连接（端口 {{ settingsStore.settings.mixed_port }}），当前暂无外部局域网设备活跃会话；系统代理模式下本机访问局域网默认绕过代理，仅在 TUN 模式下进入审计。
        </template>
        <template v-else>
          当前未开启「允许局域网连接」（可在设置 → 常规中开启），其他局域网设备暂无法接入本机代理；系统代理模式下本机访问局域网默认绕过代理。
        </template>
      </span>
    </div>

    <!-- 主展示区 (flex: 1 撑满剩余高度) -->
    <main class="audit-main">
      <!-- 视图 1：智能语义流 -->
      <div
        v-if="viewMode === 'semantic'"
        class="semantic-feed-container"
        @mouseenter="handleMouseEnter"
        @mouseleave="handleMouseLeave"
      >
        <div v-if="sortedRecords.length === 0" class="empty-feed glass-effect">
          {{ allRecords.length === 0 ? '尚无网络会话记录，发起请求或浏览网页时将实时显示...' : '未找到符合过滤条件的网络连接' }}
        </div>

        <div v-else class="feed-list">
          <SemanticRuleCard
            v-for="rec in sortedRecords"
            :key="rec.id"
            :record="rec"
            @select="handleSelectRecord"
            @capture-domain="handleCaptureDomain"
          />
        </div>
      </div>

      <!-- 视图 2：连接拓扑明细表 -->
      <ConnectionTable
        v-else-if="viewMode === 'table'"
        :records="sortedRecords"
        :active-id-set="activeIdSet"
        @select="handleSelectRecord"
        @close="handleCloseConnection"
      />

      <!-- 视图 3：底层内核原始日志 -->
      <RawLogStream v-else-if="viewMode === 'raw'" />

      <!-- 视图 4：连通性与出口检测 -->
      <ConnectivityPanel v-else />
    </main>

    <!-- 连接详情与溯源抽屉 -->
    <ConnectionDetailDrawer
      :record="selectedRecord"
      :is-active="selectedRecord ? activeIdSet.has(selectedRecord.id) : false"
      @close="selectedRecord = null"
      @disconnect="handleCloseConnection"
    />

    <!-- 一键收录域名到自定义分流规则弹窗 -->
    <QuickCaptureRuleModal
      :record="captureTarget"
      @close="captureTarget = null"
    />

    <!-- 切断活跃连接范围确认弹窗 -->
    <Teleport to="body">
      <div
        v-if="closeConfirmVisible"
        class="close-confirm-overlay"
        @click.self="closeConfirmVisible = false"
      >
        <div class="close-confirm-dialog glass-effect" role="dialog" aria-modal="true">
          <div class="close-confirm-header">
            <span class="close-confirm-icon">
              <BaseIcon name="AlertTriangle" :size="18" />
            </span>
            <div class="close-confirm-title-group">
              <h4>选择切断连接范围</h4>
              <p>
                当前共有 <strong>{{ activeRecords.length }}</strong> 条活跃连接
                <template v-if="hasActiveFilter">
                  ，筛选范围内共 <strong>{{ filteredActiveIds.length }}</strong> 条活跃连接
                </template>
              </p>
            </div>
          </div>

          <div class="close-confirm-actions">
            <button
              class="confirm-btn cancel"
              @click="closeConfirmVisible = false"
            >
              取消
            </button>
            <button
              class="confirm-btn filtered"
              :disabled="filteredActiveIds.length === 0"
              @click="confirmCloseFiltered"
            >
              切断筛选范围 ({{ filteredActiveIds.length }})
            </button>
            <button
              class="confirm-btn danger"
              :disabled="activeRecords.length === 0"
              @click="confirmCloseAll"
            >
              切断全部 ({{ activeRecords.length }})
            </button>
          </div>
        </div>
      </div>
    </Teleport>
  </div>
</template>

<style scoped>
.audit-view {
  padding: var(--space-4) var(--space-5);
  height: 100%;
  overflow: hidden;
  display: flex;
  flex-direction: column;
  gap: 10px;
  box-sizing: border-box;
}

.audit-main {
  flex: 1;
  min-height: 0;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}

.semantic-feed-container {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
  overflow: hidden;
}

.feed-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  overflow-y: auto;
  flex: 1;
  min-height: 0;
  padding-right: 2px;
}

.empty-feed {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  color: var(--text-tertiary);
  font-size: 13px;
  border-radius: 12px;
  border: 1px dashed var(--border-normal);
}

.lan-summary-bar {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  padding: 7px 12px;
  border-radius: 10px;
  background: var(--surface-inset);
  border: 1px solid rgba(245, 158, 11, 0.25);
  flex-shrink: 0;
}

.lan-summary-title {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11.5px;
  font-weight: 600;
  color: #f59e0b;
  white-space: nowrap;
}

.lan-chips {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 6px;
}

.lan-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 3px 8px;
  border-radius: 6px;
  font-size: 11px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  color: var(--text-secondary);
  cursor: pointer;
  transition: all 0.15s;
}

.lan-chip:hover {
  background: var(--surface-hover);
  color: var(--text-primary);
}

.lan-chip.active {
  background: rgba(245, 158, 11, 0.14);
  border-color: #f59e0b;
  color: #f59e0b;
}

.lan-chip-ip {
  font-family: monospace;
  font-weight: 600;
}

.lan-chip-meta {
  font-size: 10.5px;
  opacity: 0.85;
}

.lan-chip-speed {
  font-family: monospace;
  font-size: 10.5px;
  color: var(--traffic-down);
}

.lan-empty-hint {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 11.5px;
  color: var(--text-secondary);
  line-height: 1.4;
}

.close-confirm-overlay {
  position: fixed;
  inset: 0;
  z-index: 1200;
  display: flex;
  align-items: center;
  justify-content: center;
  background: rgba(0, 0, 0, 0.55);
  backdrop-filter: blur(4px);
}

.close-confirm-dialog {
  width: min(440px, calc(100vw - 32px));
  padding: 20px 22px;
  border-radius: 14px;
  background: var(--surface-elevated, var(--bg-secondary));
  border: 1px solid var(--border-normal);
  box-shadow: 0 18px 48px rgba(0, 0, 0, 0.4);
  display: flex;
  flex-direction: column;
  gap: 18px;
}

.close-confirm-header {
  display: flex;
  align-items: flex-start;
  gap: 12px;
}

.close-confirm-icon {
  width: 34px;
  height: 34px;
  border-radius: 10px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  background: rgba(245, 158, 11, 0.14);
  color: #f59e0b;
}

.close-confirm-title-group h4 {
  margin: 0 0 6px;
  font-size: 15px;
  font-weight: 600;
  color: var(--text-primary);
}

.close-confirm-title-group p {
  margin: 0;
  font-size: 13px;
  line-height: 1.5;
  color: var(--text-secondary);
}

.close-confirm-title-group strong {
  color: var(--text-primary);
  font-weight: 600;
}

.close-confirm-actions {
  display: flex;
  justify-content: flex-end;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.confirm-btn {
  padding: 7px 14px;
  border-radius: 8px;
  font-size: 12.5px;
  font-weight: 500;
  border: 1px solid transparent;
  cursor: pointer;
  transition: all 0.16s ease;
}

.confirm-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.confirm-btn.cancel {
  background: var(--surface-inset);
  border-color: var(--border-normal);
  color: var(--text-secondary);
}

.confirm-btn.cancel:hover:not(:disabled) {
  color: var(--text-primary);
  border-color: var(--border-strong, var(--border-normal));
}

.confirm-btn.filtered {
  background: rgba(245, 158, 11, 0.14);
  border-color: rgba(245, 158, 11, 0.35);
  color: #f59e0b;
}

.confirm-btn.filtered:hover:not(:disabled) {
  background: rgba(245, 158, 11, 0.24);
}

.confirm-btn.danger {
  background: rgba(239, 68, 68, 0.16);
  border-color: rgba(239, 68, 68, 0.38);
  color: #ef4444;
}

.confirm-btn.danger:hover:not(:disabled) {
  background: rgba(239, 68, 68, 0.26);
}
</style>
