<script setup lang="ts">
/**
 * 订阅中心 (一级核心视图)
 * 作者: TanXiang
 *
 * 功能特色：
 * - 订阅源全景卡片流展示（支持 Clash / Sing-box / V2Ray 多协议格式）
 * - 流量与账户看板（已用/总量极光进度条、剩余天数、临期预警）
 * - 多源导入（URL 远程导入 / 本地配置文件 / 剪贴板一键聚合）
 * - 订阅属性编辑与高级配置（自定义 UA、定时更新周期）
 * - 单个快速切换、刷新、编辑、删除与一键批量安全更新
 */
import { ref, computed, onMounted } from "vue";
import { storeToRefs } from "pinia";
import { useSubscriptionStore } from "@/stores/subscription.store";
import { useSettingsStore } from "@/stores/settings.store";
import { useToast } from "@/composables/useToast";
import { useConfirm } from "@/composables/useConfirm";
import { formatBytes, resolveAutoUpdateMinutes, formatAutoUpdateLabel } from "@/utils/format";
import BaseIcon from "@/components/common/BaseIcon.vue";
import SubscriptionImportModal from "./components/SubscriptionImportModal.vue";
import SubscriptionEditModal from "./components/SubscriptionEditModal.vue";
import SubscriptionInspectModal from "./components/SubscriptionInspectModal.vue";
import type { Subscription } from "@/types";

const subStore = useSubscriptionStore();
const settingsStore = useSettingsStore();
const toast = useToast();

const { subscriptions } = storeToRefs(subStore);
const togglingDnsAutoUpdate = ref(false);
const autoUpdateOnDnsFail = computed(() => Boolean(settingsStore.settings.auto_update_on_dns_fail));

/** 切换「节点域名失效时自动更新订阅」开关 */
async function handleToggleDnsAutoUpdate() {
  if (togglingDnsAutoUpdate.value) return;
  togglingDnsAutoUpdate.value = true;
  const next = !autoUpdateOnDnsFail.value;
  try {
    const res = await settingsStore.updateSettings({ auto_update_on_dns_fail: next });
    if (res.success) {
      toast.success(
        next ? "已开启域名失效自动更新" : "已关闭域名失效自动更新",
        next
          ? "每 5 分钟巡检活跃订阅节点域名，解析大量失败时将自动刷新订阅"
          : "已停止基于节点域名解析失败的自动刷新"
      );
    }
  } finally {
    togglingDnsAutoUpdate.value = false;
  }
}

/** 正在操作中的订阅 ID 集合（支持多卡片同时显示 spinner） */
const operatingIds = ref<Set<string>>(new Set());
const batchUpdating = ref(false);
/** 批量更新进度：正在更新第 n 个 / 共 total 个（仅计远程订阅） */
const batchProgress = ref<{ current: number; total: number } | null>(null);
const showImportModal = ref(false);
const showEditModal = ref(false);
const showInspectModal = ref(false);
const currentEditingSub = ref<Subscription | null>(null);
const currentInspectSub = ref<Subscription | null>(null);

/** 标记某订阅为操作中 */
function markOperating(id: string) {
  operatingIds.value = new Set(operatingIds.value).add(id);
}

/** 解除某订阅的操作中状态 */
function unmarkOperating(id: string) {
  const next = new Set(operatingIds.value);
  next.delete(id);
  operatingIds.value = next;
}

function handleOpenInspect(sub: Subscription) {
  currentInspectSub.value = sub;
  showInspectModal.value = true;
}

onMounted(async () => {
  await Promise.all([
    subStore.fetchAll(),
    settingsStore.loaded ? Promise.resolve() : settingsStore.fetchSettings(),
  ]);
});

/** 统计总节点数 */
const totalNodeCount = computed(() => {
  return subscriptions.value.reduce((acc, cur) => acc + (cur.node_count || 0), 0);
});

/** 当前活跃订阅（多订阅聚合：取第一个活跃项用于标题展示） */
const activeSub = computed(() => {
  return subscriptions.value.find((s) => s.is_active) || null;
});

/** 活跃订阅数量（多订阅聚合语义） */
const activeCount = computed(() => {
  return subscriptions.value.filter((s) => s.is_active).length;
});

/** 格式化更新时间 */
function formatTime(ts?: number | null): string {
  if (!ts) return "从未更新";
  const d = new Date(ts);
  const now = new Date();
  const diffMin = Math.floor((now.getTime() - d.getTime()) / 60000);
  if (diffMin < 1) return "刚刚更新";
  if (diffMin < 60) return `${diffMin} 分钟前`;
  const diffHours = Math.floor(diffMin / 60);
  if (diffHours < 24) return `${diffHours} 小时前`;
  return `${d.getMonth() + 1}/${d.getDate()} ${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

/** 格式化自动更新周期文案 */
function getAutoUpdateText(sub: Subscription): string {
  if (sub.source_type === "clipboard") return "剪贴板静态导入";
  return formatAutoUpdateLabel(resolveAutoUpdateMinutes(sub));
}

/** 计算流量百分比 */
function getTrafficPercentage(sub: Subscription): number {
  if (!sub.user_info || !sub.user_info.total_bytes || sub.user_info.total_bytes <= 0) {
    return 0;
  }
  const used = (sub.user_info.upload_bytes || 0) + (sub.user_info.download_bytes || 0);
  const pct = Math.round((used / sub.user_info.total_bytes) * 100);
  return Math.min(100, Math.max(0, pct));
}

/** 计算剩余天数 */
function getRemainingDays(expireTimestamp?: number | null): string {
  if (!expireTimestamp || expireTimestamp <= 0) return "长期有效";
  const nowSec = Math.floor(Date.now() / 1000);
  const diffSec = expireTimestamp - nowSec;
  if (diffSec <= 0) return "已到期";
  const days = Math.ceil(diffSec / 86400);
  return `剩余 ${days} 天`;
}

/** 获取来源标签文案与图标 */
function getSourceBadge(sub: Subscription) {
  if (sub.source_type === "clipboard") {
    return { label: "剪贴板", icon: "ClipboardList" };
  }
  if (sub.source_type === "local_file") {
    return { label: "本地文件", icon: "FileUp" };
  }
  return { label: (sub.format || "URL").toUpperCase(), icon: "Globe" };
}

/** 切换订阅聚合开关（多订阅语义：已激活→移出聚合，未激活→加入聚合）
 *
 * @param exclusive 排他切换（「仅用这个」）：目标置活、其余全部移出，
 * 节点池只含目标订阅——单订阅用户的"切换到某个订阅"一键操作
 */
async function handleActivate(id: string, exclusive = false) {
  const target = subscriptions.value.find((s) => s.id === id);
  const wasActive = target?.is_active ?? false;
  markOperating(id);
  try {
    const res = await subStore.activateSub(id, exclusive);
    if (res.success) {
      if (exclusive) {
        toast.success("已切换为仅用此订阅", `${target?.name ?? ""} 的节点已单独生效，其他订阅已移出聚合`);
      } else if (wasActive) {
        toast.success("已移出聚合", "节点列表已重建，其他活跃订阅不受影响");
      } else {
        toast.success("已加入聚合", `当前共 ${activeCount.value} 个订阅参与节点聚合`);
      }
    } else {
      toast.error(
        exclusive ? "切换失败" : wasActive ? "移出失败" : "加入失败",
        res.error || "配置应用异常"
      );
    }
  } finally {
    unmarkOperating(id);
  }
}

/** 刷新单个订阅 */
async function handleRefresh(id: string) {
  markOperating(id);
  try {
    const res = await subStore.refreshSub(id);
    if (res.success) {
      toast.success("订阅刷新成功", `当前节点数: ${res.data?.node_count || 0}`);
    } else {
      toast.error("刷新失败", res.error || "网络拉取超时，已保留原配置");
    }
  } finally {
    unmarkOperating(id);
  }
}

/** 一键更新全部订阅 */
async function handleBatchUpdateAll() {
  if (subscriptions.value.length === 0 || batchUpdating.value) return;
  batchUpdating.value = true;
  let successCount = 0;
  let failCount = 0;

  // 仅远程订阅需要网络刷新，剪贴板订阅跳过
  const remoteSubs = subscriptions.value.filter((s) => s.source_type !== "clipboard");
  batchProgress.value = { current: 0, total: remoteSubs.length };

  try {
    for (const sub of remoteSubs) {
      batchProgress.value = { current: successCount + failCount + 1, total: remoteSubs.length };
      markOperating(sub.id);
      try {
        const res = await subStore.refreshSub(sub.id);
        if (res.success) {
          successCount++;
        } else {
          failCount++;
        }
      } finally {
        unmarkOperating(sub.id);
      }
    }
  } finally {
    batchUpdating.value = false;
    batchProgress.value = null;
  }

  if (failCount === 0) {
    toast.success("批量更新完成", `成功刷新全量 ${successCount} 个远程订阅`);
  } else {
    toast.warning("批量更新完毕", `成功: ${successCount}，失败: ${failCount} (已保留原节点)`);
  }
}

/** 打开编辑弹窗 */
function handleOpenEdit(sub: Subscription) {
  currentEditingSub.value = sub;
  showEditModal.value = true;
}

/** 删除订阅 */
async function handleDelete(sub: Subscription) {
  const confirmed = await useConfirm().ask({
    title: "删除订阅",
    message: `确定要删除订阅「${sub.name}」吗？此操作不可恢复。`,
    confirmText: "删除",
    level: "danger",
  });
  if (!confirmed) return;
  markOperating(sub.id);
  try {
    const res = await subStore.removeSub(sub.id);
    if (res.success) {
      toast.success("已删除订阅", sub.name);
    } else {
      toast.error("删除失败", res.error || "未知错误");
    }
  } finally {
    unmarkOperating(sub.id);
  }
}
</script>

<template>
  <div class="subscriptions-view-container">
    <!-- 顶部状态栏与操作工具条
         页面标题由全局顶栏 routeTitle 提供（Windows 无边框自绘标题栏同样常驻显示），
         此处仅保留统计徽章与操作按钮 -->
    <header class="subscriptions-header glass-effect">
      <div class="header-left">
        <!-- 统计徽章群 -->
        <div class="stats-badges">
          <div class="stat-badge">
            <span class="badge-label">已导入订阅</span>
            <span class="badge-value">{{ subscriptions.length }}</span>
          </div>
          <div class="stat-badge">
            <span class="badge-label">节点总规模</span>
            <span class="badge-value cyan">{{ totalNodeCount }}</span>
          </div>
          <div class="stat-badge" v-if="activeSub">
            <span class="badge-label">当前生效</span>
            <span class="badge-value green" :title="activeSub.name">{{ activeSub.name }}</span>
          </div>
        </div>
      </div>

      <!-- 右侧操作栏 -->
      <div class="header-actions">
        <button
          type="button"
          role="switch"
          :aria-checked="autoUpdateOnDnsFail"
          :disabled="togglingDnsAutoUpdate"
          class="dns-auto-switch"
          :class="{ active: autoUpdateOnDnsFail }"
          @click="handleToggleDnsAutoUpdate"
          title="开启后每 5 分钟巡检活跃远程订阅的节点域名解析，当解析失败达到阈值（≥3 个且占比 ≥30%，或少量域名全部失败）且本机网络正常时自动刷新对应订阅（30 分钟冷却防抖）"
        >
          <span class="switch-track">
            <span class="switch-thumb"></span>
          </span>
          <span class="switch-label">域名失效自动更新</span>
        </button>

        <button
          class="btn-action primary"
          @click="showImportModal = true"
        >
          <BaseIcon name="PlusCircle" :size="14" />
          <span>导入新订阅</span>
        </button>

        <button
          class="btn-action secondary"
          :disabled="batchUpdating || subscriptions.length === 0"
          @click="handleBatchUpdateAll"
          title="并发拉取并更新所有远程订阅源"
        >
          <BaseIcon name="RefreshCw" :size="14" :class="{ spin: batchUpdating }" />
          <span>{{
            batchUpdating && batchProgress
              ? `正在更新 ${batchProgress.current}/${batchProgress.total}...`
              : batchUpdating
                ? "正在批量更新..."
                : "一键更新全部"
          }}</span>
        </button>
      </div>
    </header>

    <!-- 订阅卡片网格列表 -->
    <main class="subscriptions-main">
      <!-- 空状态 -->
      <div v-if="subscriptions.length === 0" class="empty-state-card glass-effect">
        <div class="empty-icon-wrap">
          <BaseIcon name="Rss" :size="48" color="color-mix(in srgb, var(--accent-cyan-vivid) 40%, transparent)" />
        </div>
        <h3>尚未导入任何订阅</h3>
        <p>支持导入远程 URL、剪贴板节点集合以及本地 Clash YAML / sing-box JSON 文件</p>
        <button class="btn-import-empty" @click="showImportModal = true">
          <BaseIcon name="PlusCircle" :size="15" />
          <span>立即导入第一个订阅</span>
        </button>
      </div>

      <!-- 订阅卡片网格 -->
      <div v-else class="subscriptions-grid">
        <div
          v-for="sub in subscriptions"
          :key="sub.id"
          class="subscription-card glass-effect"
          :class="{ active: sub.is_active, operating: operatingIds.has(sub.id) }"
        >
          <!-- 卡片头部：名称、来源格式与状态 -->
          <div class="card-header">
            <div class="sub-title-group">
              <span class="sub-name" :title="sub.name">{{ sub.name }}</span>
              <span class="format-badge">
                <BaseIcon :name="getSourceBadge(sub).icon" :size="10" />
                <span>{{ getSourceBadge(sub).label }}</span>
              </span>
            </div>
            <div class="sub-status-group">
              <span v-if="sub.is_active" class="active-tag">
                <span class="pulse-dot"></span>
                当前生效
              </span>
              <span v-else class="standby-tag">备用</span>
            </div>
          </div>

          <!-- 卡片中部：流量极光进度条 (若存在 user_info) -->
          <div class="traffic-section" v-if="sub.user_info && sub.user_info.total_bytes">
            <div class="traffic-header">
              <span class="traffic-label">
                <BaseIcon name="Activity" :size="12" />
                已用 {{ formatBytes((sub.user_info.upload_bytes || 0) + (sub.user_info.download_bytes || 0)) }} / {{ formatBytes(sub.user_info.total_bytes) }}
              </span>
              <span class="traffic-percent">{{ getTrafficPercentage(sub) }}%</span>
            </div>
            <div class="progress-bar-track">
              <div
                class="progress-bar-fill"
                :style="{ width: `${getTrafficPercentage(sub)}%` }"
                :class="{
                  warning: getTrafficPercentage(sub) > 80 && getTrafficPercentage(sub) <= 90,
                  danger: getTrafficPercentage(sub) > 90
                }"
              ></div>
            </div>
            <div class="traffic-footer">
              <span class="expire-time">
                <BaseIcon name="Calendar" :size="11" />
                {{ getRemainingDays(sub.user_info.expire_timestamp) }}
              </span>
              <span class="traffic-subtext">
                ↑ {{ formatBytes(sub.user_info.upload_bytes ?? 0) }} · ↓ {{ formatBytes(sub.user_info.download_bytes ?? 0) }}
              </span>
            </div>
          </div>

          <!-- 默认基础元数据 -->
          <div class="card-meta-row" v-else>
            <div class="meta-item">
              <BaseIcon name="Radio" :size="13" />
              <span>{{ sub.node_count || 0 }} 个节点</span>
            </div>
            <div class="meta-item">
              <BaseIcon name="Clock" :size="13" />
              <span>{{ formatTime(sub.last_updated) }}</span>
            </div>
            <div class="meta-item">
              <BaseIcon name="RefreshCw" :size="12" />
              <span>{{ getAutoUpdateText(sub) }}</span>
            </div>
          </div>

          <!-- 卡片底部操作栏 -->
          <div class="card-footer">
            <div class="meta-brief" v-if="sub.user_info">
              <BaseIcon name="Radio" :size="12" />
              <span>{{ sub.node_count || 0 }} 节点 · {{ formatTime(sub.last_updated) }} · {{ getAutoUpdateText(sub) }}</span>
            </div>
            <div class="sub-url-hint" v-else :title="sub.url">
              {{ sub.url }}
            </div>

            <div class="action-buttons">
              <!-- 聚合开关按钮（多订阅：未激活→加入聚合，已激活→移出聚合） -->
              <button
                v-if="!sub.is_active"
                class="btn-card-action activate"
                :disabled="operatingIds.has(sub.id)"
                @click="handleActivate(sub.id)"
                title="加入节点聚合（与其他活跃订阅合并生成配置）"
              >
                <BaseIcon name="Check" :size="13" />
                <span>加入聚合</span>
              </button>
              <!-- 排他切换：仅用这个订阅（其余全部移出聚合） -->
              <button
                v-if="!sub.is_active"
                class="btn-card-action only-this"
                :disabled="operatingIds.has(sub.id)"
                @click="handleActivate(sub.id, true)"
                title="仅用这个订阅：其他订阅将全部移出聚合，节点池只含本订阅"
              >
                <BaseIcon name="Crosshair" :size="13" />
              </button>
              <button
                v-else
                class="btn-card-action deactivate"
                :disabled="operatingIds.has(sub.id)"
                @click="handleActivate(sub.id)"
                title="从节点聚合中移除（其他活跃订阅保留）"
              >
                <BaseIcon name="X" :size="13" />
                <span>移出聚合</span>
              </button>

              <!-- 刷新按钮 (仅远程订阅支持刷新) -->
              <button
                v-if="sub.source_type !== 'clipboard'"
                class="btn-card-action refresh"
                :disabled="operatingIds.has(sub.id)"
                @click="handleRefresh(sub.id)"
                title="从云端拉取更新"
              >
                <BaseIcon name="RefreshCw" :size="13" :class="{ spin: operatingIds.has(sub.id) }" />
              </button>

              <!-- 查看完整配置按钮 -->
              <button
                class="btn-card-action inspect"
                @click="handleOpenInspect(sub)"
                title="查看清洗前/后完整配置与节点详情"
              >
                <BaseIcon name="Code" :size="13" />
              </button>

              <!-- 编辑按钮 -->
              <button
                class="btn-card-action edit"
                @click="handleOpenEdit(sub)"
                title="编辑订阅属性与自定义 UA"
              >
                <BaseIcon name="Settings2" :size="13" />
              </button>

              <!-- 删除按钮 -->
              <button
                class="btn-card-action delete"
                :disabled="operatingIds.has(sub.id)"
                @click="handleDelete(sub)"
                title="删除此订阅"
              >
                <BaseIcon name="Trash2" :size="13" />
              </button>
            </div>
          </div>
        </div>
      </div>
    </main>

    <!-- 导入模态框 -->
    <SubscriptionImportModal
      v-model:visible="showImportModal"
      @success="subStore.fetchAll"
    />

    <!-- 编辑模态框 -->
    <SubscriptionEditModal
      v-model:visible="showEditModal"
      :subscription="currentEditingSub"
      @success="subStore.fetchAll"
    />

    <!-- 订阅配置深度查看器模态框 (全平台多端适配) -->
    <SubscriptionInspectModal
      v-model:visible="showInspectModal"
      :subscription="currentInspectSub"
    />
  </div>
</template>

<style scoped>
.subscriptions-view-container {
  display: flex;
  flex-direction: column;
  height: 100%;
  padding: 16px 20px;
  gap: 16px;
  overflow: hidden;
  box-sizing: border-box;
}

/* 顶部导航 Header */
.subscriptions-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 14px 18px;
  border-radius: 14px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  flex-shrink: 0;
}

.header-left {
  display: flex;
  align-items: center;
  gap: 24px;
  min-width: 0;
}

.stats-badges {
  display: flex;
  align-items: center;
  gap: 8px;
}

.stat-badge {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 4px 10px;
  border-radius: 8px;
  background: var(--surface-raised);
  border: 1px solid var(--border-subtle);
  font-size: 11px;
}

.badge-label {
  color: var(--text-tertiary);
}

.badge-value {
  font-weight: 600;
  color: var(--text-primary);
}

.badge-value.cyan {
  color: var(--accent-cyan-vivid);
}

.badge-value.green {
  color: var(--accent-green);
  max-width: 120px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.header-actions {
  display: flex;
  align-items: center;
  gap: 10px;
}

.dns-auto-switch {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 6px 12px;
  border-radius: 8px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  color: var(--text-secondary);
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  transition: all 0.2s ease;
}

.dns-auto-switch:hover:not(:disabled) {
  background: var(--surface-hover);
  color: var(--text-primary);
}

.dns-auto-switch.active {
  border-color: color-mix(in srgb, var(--accent-cyan-vivid) 55%, transparent);
  color: var(--text-primary);
}

.dns-auto-switch:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}

.switch-track {
  position: relative;
  width: 28px;
  height: 16px;
  border-radius: 999px;
  background: var(--border-normal);
  transition: background 0.2s ease;
  flex-shrink: 0;
}

.dns-auto-switch.active .switch-track {
  background: var(--accent-cyan-vivid);
}

.switch-thumb {
  position: absolute;
  top: 2px;
  left: 2px;
  width: 12px;
  height: 12px;
  border-radius: 50%;
  background: #ffffff;
  transition: transform 0.2s ease;
}

.dns-auto-switch.active .switch-thumb {
  transform: translateX(12px);
}

.btn-action {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 7px 14px;
  border-radius: 8px;
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
  transition: all 0.2s ease;
  border: 1px solid transparent;
}

.btn-action.primary {
  background: linear-gradient(135deg, color-mix(in srgb, var(--accent-cyan-vivid) 85%, transparent) 0%, rgba(79, 172, 254, 0.85) 100%);
  color: var(--text-on-cyan-grad);
  box-shadow: 0 4px 12px color-mix(in srgb, var(--accent-cyan-vivid) 20%, transparent);
}

.btn-action.primary:hover {
  filter: brightness(1.1);
  transform: translateY(-1px);
}

.btn-action.secondary {
  background: var(--surface-raised);
  border-color: var(--border-normal);
  color: var(--text-primary);
}

.btn-action.secondary:hover:not(:disabled) {
  background: var(--surface-hover);
  color: var(--text-primary);
}

.btn-action:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

/* 主体网格卡片区 */
.subscriptions-main {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding-right: 4px;
}

.subscriptions-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(360px, 1fr));
  gap: 14px;
}

.subscription-card {
  display: flex;
  flex-direction: column;
  gap: 12px;
  padding: 16px;
  border-radius: 14px;
  background: var(--surface-raised);
  border: 1px solid var(--border-subtle);
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
  position: relative;
}

/* hover 必须写在 .active 之后（或用同等特异度），
   否则 .active 会因源码顺序靠后而覆盖掉 hover 反馈，激活卡悬浮时毫无反应。
   注意：不做 translateY 位移——卡片处于 overflow-y:auto 滚动容器内，
   上移会把首行卡片的上边框裁出可视区（问题：鼠标悬浮时上边框被遮挡）。 */
.subscription-card:hover {
  background: var(--surface-hover);
  border-color: var(--border-strong);
}

.subscription-card.active {
  border-color: color-mix(in srgb, var(--accent-cyan-vivid) 40%, transparent);
  background: radial-gradient(circle at top right, color-mix(in srgb, var(--accent-cyan-vivid) 6%, transparent) 0%, var(--surface-inset) 100%);
  box-shadow: 0 6px 20px color-mix(in srgb, var(--accent-cyan-vivid) 8%, transparent);
}

/* 激活卡的悬浮态：保留青色语义色，只加深描边 */
.subscription-card.active:hover {
  border-color: var(--accent-cyan-vivid);
}

.card-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
}

.sub-title-group {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.sub-name {
  font-size: 14px;
  font-weight: 600;
  color: var(--text-primary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.format-badge {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 9.5px;
  font-weight: 700;
  padding: 2px 6px;
  border-radius: 4px;
  background: var(--surface-hover);
  color: var(--text-secondary);
  letter-spacing: 0.5px;
}

.sub-status-group {
  flex-shrink: 0;
}

.active-tag {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11px;
  font-weight: 600;
  color: var(--accent-cyan-vivid);
  padding: 3px 8px;
  border-radius: 6px;
  background: color-mix(in srgb, var(--accent-cyan-vivid) 12%, transparent);
  border: 1px solid color-mix(in srgb, var(--accent-cyan-vivid) 25%, transparent);
}

.pulse-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--accent-cyan-vivid);
  box-shadow: 0 0 8px var(--accent-cyan-vivid);
  animation: pulseDot 2s infinite ease-in-out;
}

@keyframes pulseDot {
  0%, 100% { transform: scale(0.9); opacity: 0.7; }
  50% { transform: scale(1.3); opacity: 1; }
}

.standby-tag {
  font-size: 10.5px;
  color: var(--text-tertiary);
}

/* 流量进度条区域 */
.traffic-section {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 10px 12px;
  border-radius: 10px;
  background: var(--surface-inset);
  border: 1px solid var(--border-subtle);
}

.traffic-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  font-size: 11px;
}

.traffic-label {
  display: flex;
  align-items: center;
  gap: 5px;
  color: var(--text-secondary);
  font-weight: 500;
}

.traffic-percent {
  font-weight: 700;
  color: var(--accent-cyan-vivid);
}

.progress-bar-track {
  height: 5px;
  border-radius: 3px;
  background: var(--surface-hover);
  overflow: hidden;
}

.progress-bar-fill {
  height: 100%;
  border-radius: 3px;
  background: linear-gradient(90deg, var(--accent-cyan-vivid) 0%, var(--accent-blue) 100%);
  transition: width 0.4s ease;
}

.progress-bar-fill.warning {
  background: linear-gradient(90deg, var(--status-warning) 0%, var(--accent-orange) 100%);
}

.progress-bar-fill.danger {
  background: linear-gradient(90deg, var(--accent-orange) 0%, var(--status-danger) 100%);
}

.traffic-footer {
  display: flex;
  justify-content: space-between;
  align-items: center;
  font-size: 10px;
  color: var(--text-tertiary);
}

.expire-time {
  display: flex;
  align-items: center;
  gap: 4px;
}

/* 无流量基础信息 */
.card-meta-row {
  display: flex;
  gap: 16px;
  font-size: 11.5px;
  color: var(--text-secondary);
}

.meta-item {
  display: flex;
  align-items: center;
  gap: 6px;
}

/* 卡片底部操作栏 */
.card-footer {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding-top: 6px;
  border-top: 1px solid var(--border-subtle);
}

.meta-brief {
  display: flex;
  align-items: center;
  gap: 5px;
  font-size: 10.5px;
  color: var(--text-tertiary);
}

.sub-url-hint {
  font-size: 10.5px;
  color: var(--text-tertiary);
  max-width: 180px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.action-buttons {
  display: flex;
  align-items: center;
  gap: 6px;
  /* 窄卡片（或 URL 提示较长）时按钮换行而非溢出裁切 */
  flex-wrap: wrap;
  justify-content: flex-end;
  row-gap: 6px;
}

.btn-card-action {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 5px 9px;
  border-radius: 6px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  color: var(--text-secondary);
  font-size: 11px;
  cursor: pointer;
  transition: all 0.15s ease;
}

.btn-card-action:hover:not(:disabled) {
  background: var(--surface-hover);
  color: var(--text-primary);
}

.btn-card-action.activate {
  background: color-mix(in srgb, var(--accent-cyan-vivid) 10%, transparent);
  border-color: color-mix(in srgb, var(--accent-cyan-vivid) 30%, transparent);
  color: var(--accent-cyan-vivid);
}

.btn-card-action.activate:hover:not(:disabled) {
  background: color-mix(in srgb, var(--accent-cyan-vivid) 20%, transparent);
  color: var(--text-primary);
}

/* 移出聚合按钮：弱化的红调，区别于删除（红色实感） */
.btn-card-action.deactivate {
  background: var(--surface-raised);
  border-color: var(--border-strong);
  color: var(--text-secondary);
}

/* 仅用这个（排他切换）：紫色强调，区别于加入聚合（青）与删除（红） */
.btn-card-action.only-this {
  background: color-mix(in srgb, var(--accent-purple) 10%, transparent);
  border-color: color-mix(in srgb, var(--accent-purple) 30%, transparent);
  color: var(--accent-purple);
}

.btn-card-action.only-this:hover:not(:disabled) {
  background: color-mix(in srgb, var(--accent-purple) 20%, transparent);
  color: var(--text-primary);
}

.btn-card-action.deactivate:hover:not(:disabled) {
  background: rgba(255, 77, 79, 0.08);
  border-color: rgba(255, 77, 79, 0.25);
  color: var(--accent-red);
}

.btn-card-action.delete:hover:not(:disabled) {
  background: rgba(255, 77, 79, 0.15);
  border-color: rgba(255, 77, 79, 0.3);
  color: var(--status-danger);
}

/* 空状态卡片 */
.empty-state-card {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  padding: 60px 20px;
  border-radius: 16px;
  background: var(--surface-inset);
  border: 1px dashed var(--border-normal);
  text-align: center;
}

.empty-icon-wrap {
  margin-bottom: 16px;
}

.empty-state-card h3 {
  margin: 0 0 6px 0;
  font-size: 16px;
  color: var(--text-primary);
}

.empty-state-card p {
  margin: 0 0 20px 0;
  font-size: 12px;
  color: var(--text-tertiary);
}

.btn-import-empty {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 9px 18px;
  border-radius: 8px;
  background: linear-gradient(135deg, color-mix(in srgb, var(--accent-cyan-vivid) 90%, transparent) 0%, rgba(79, 172, 254, 0.9) 100%);
  color: var(--text-on-cyan-grad);
  font-size: 13px;
  font-weight: 600;
  border: none;
  cursor: pointer;
  transition: all 0.2s ease;
  box-shadow: 0 4px 14px color-mix(in srgb, var(--accent-cyan-vivid) 25%, transparent);
}

.btn-import-empty:hover {
  filter: brightness(1.1);
  transform: translateY(-1px);
}

.spin {
  animation: spin 1s linear infinite;
}

@keyframes spin {
  from { transform: rotate(0deg); }
  to { transform: rotate(360deg); }
}
</style>
