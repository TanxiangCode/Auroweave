<template>
  <div
    class="node-card"
    :class="[
      layoutMode,
      {
        active: isActive,
        testing: isTesting || isLatencyTesting,
        'non-selectable': !isSelectable
      }
    ]"
    @click="onCardClick"
  >
    <!-- 头部/左侧: 协议标签、节点名称、选中标识 -->
    <div class="node-main-info">
      <div class="node-badge-title">
        <span class="protocol-badge" :title="nodeType">{{ getProtocolBadge(nodeType) }}</span>
        <span class="node-title" :title="nodeTag">{{ displayTag }}</span>
      </div>

      <!-- 选择指示器 -->
      <div class="select-badge-wrapper">
        <template v-if="isActive">
          <div v-if="isSelectable" class="active-check-circle" title="当前选中出站节点">
            <SvgIcon name="check" :size="11" />
          </div>
          <span v-else class="auto-active-badge" title="当前自动测速优选出口">自动优选</span>
        </template>
      </div>
    </div>

    <!-- 底部/右侧: 延迟、带宽与测速操作 -->
    <div class="node-metrics-bar">
      <div class="metrics-left">
        <!-- 延迟指示器 -->
        <div class="latency-box" :style="{ color: latencyColor }">
          <span class="latency-dot" :style="{ backgroundColor: latencyColor }"></span>
          <span class="latency-text">
            {{ latency === undefined ? '未测' : (latency === -1 || latency === 0 ? '超时' : `${latency}ms`) }}
          </span>
        </div>

        <!-- 吞吐量带宽：0 同样是有效测速结论（失败），不能静默隐藏 -->
        <div
          v-if="speedBps !== undefined"
          class="speed-box"
          :class="{ failed: speedBps <= 0 }"
          :title="speedBps > 0 ? `历史下行测速结果: ${formatThroughputCompact(speedBps)}` : '最近一次下行测速失败（0 B/s）'"
        >
          <SvgIcon name="wifi" :size="10" />
          <span>{{ speedBps > 0 ? formatThroughputCompact(speedBps) : '失败' }}</span>
        </div>

        <!-- AI 服务解锁徽章（G=Gemini C=Claude O=ChatGPT；title 展示服务名+状态） -->
        <div
          v-if="unlockBadges.length > 0"
          class="unlock-badges"
          :title="unlockTitle"
        >
          <span
            v-for="b in unlockBadges"
            :key="b.key"
            class="unlock-badge"
            :style="{ color: b.color, borderColor: b.color }"
          >{{ b.badge }}</span>
        </div>
      </div>

      <!-- 快捷操作按钮组 -->
      <div class="card-actions">
        <!-- 置顶收藏星标 -->
        <button
          class="card-action-btn pin-btn"
          :class="{ pinned: isPinned }"
          :title="isPinned ? '取消置顶收藏' : '置顶收藏（排序时恒排最前）'"
          @click.stop="$emit('toggle-pin', nodeTag)"
        >
          <BaseIcon name="Star" :size="12" />
        </button>

        <button
          class="card-action-btn ping-btn"
          :class="{ active: isLatencyTesting }"
          :disabled="isLatencyTesting || latencyBatchLocked"
          title="单个节点延迟测试"
          @click.stop="$emit('test-latency', nodeTag)"
        >
          <span v-if="isLatencyTesting" class="spin-icon"><BaseIcon name="RefreshCw" :size="12" class="spin" /></span>
          <SvgIcon v-else name="bolt" :size="11" />
        </button>

        <button
          class="card-action-btn speed-btn"
          :class="{ active: isTesting }"
          :disabled="isTesting || speedBatchLocked"
          title="单个节点下行测速"
          @click.stop="$emit('test-speed', nodeTag)"
        >
          <span v-if="isTesting" class="spin-icon"><BaseIcon name="RefreshCw" :size="12" class="spin" /></span>
          <SvgIcon v-else name="wifi" :size="11" />
        </button>

        <!-- AI 服务解锁检测（独立测试内核零打扰，失败降级切换出口） -->
        <button
          class="card-action-btn unlock-btn"
          :class="{ active: isUnlockChecking }"
          :disabled="isUnlockChecking || unlockBatchLocked"
          title="AI 服务解锁检测（Gemini/Claude/ChatGPT + 出口 IP），在独立测试内核中进行，不影响当前网络"
          @click.stop="$emit('check-unlock', nodeTag)"
        >
          <span v-if="isUnlockChecking" class="spin-icon"><BaseIcon name="RefreshCw" :size="12" class="spin" /></span>
          <BaseIcon v-else name="Sparkles" :size="12" />
        </button>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
/**
 * 策略组节点卡片组件 (支持 Grid / List 视图)
 * 作者: TanXiang
 */
import { computed } from "vue";
import { useSpeedtestStore } from "@/stores/speedtest.store";
import { useSettingsStore } from "@/stores/settings.store";
import {
  useUnlockStore,
  getEnabledUnlockServiceEntries,
  unlockStatusColor,
} from "@/stores/unlock.store";
import type { UnlockStatus, UnlockServiceId } from "@/types";
import BaseIcon from "@/components/common/BaseIcon.vue";
import SvgIcon from "@/components/common/SvgIcon.vue";
// 测速结果为字节/秒（字段名 download_bps 为历史误称），按 1024 进制 KB/s 展示
import { formatThroughputCompact } from "@/utils/format";
// 地区组/系统组 tag → 中文友好名（"US-auto" → "美国 · 自动优选"；普通节点原样）
import { groupDisplayName } from "@/utils/region";

const props = withDefaults(
  defineProps<{
    nodeTag: string;
    nodeType: string;
    isActive?: boolean;
    latency?: number;
    speedBps?: number;
    isSelectable?: boolean;
    layoutMode?: "grid" | "list";
    /** 是否置顶收藏（星标高亮） */
    isPinned?: boolean;
  }>(),
  {
    isActive: false,
    isSelectable: true,
    layoutMode: "grid",
    isPinned: false,
  }
);

const emit = defineEmits<{
  (e: "select", tag: string): void;
  (e: "test-latency", tag: string): void;
  (e: "test-speed", tag: string): void;
  (e: "toggle-pin", tag: string): void;
  (e: "check-unlock", tag: string): void;
}>();

/** 展示名：地区组显示中文，普通节点/自定义组原样返回 */
const displayTag = computed(() => groupDisplayName(props.nodeTag));

/**
 * 延迟/带宽数据源的回退优先级：
 * - 显式传入 prop（SpeedtestView 单节点场景，数据来自本组件外部计算）优先；
 * - 未传时订阅全局 store（ProxiesView 300+ 节点大列表场景）。
 *
 * 为什么卡片要自己订阅 store：列表把 `map[tag]` 放在父组件 v-for 里读取时，
 * 每次进度事件整体替换 map 都会让父 render effect 失效 → 整个列表 patch。
 * 改为卡片内按 tag 键级订阅后，一次进度事件只重渲染对应那一张卡。
 */
const storeLatency = computed(() => speedtestStore.latencyMap[props.nodeTag]);
const latency = computed(() =>
  props.latency !== undefined ? props.latency : storeLatency.value,
);
const storeSpeedBps = computed(
  () => speedtestStore.throughputMap[props.nodeTag]?.download_bps,
);
const speedBps = computed(() =>
  props.speedBps !== undefined ? props.speedBps : storeSpeedBps.value,
);

function onCardClick() {
  if (props.isSelectable) {
    emit("select", props.nodeTag);
  }
}

const speedtestStore = useSpeedtestStore();
const settingsStore = useSettingsStore();
const unlockStore = useUnlockStore();

// 解锁徽章：仅展示设置中已启用的站点胶囊（空数组 = 全部启用）
const unlockBadges = computed(() => {
  const rec = unlockStore.unlockMap[props.nodeTag];
  if (!rec || !rec.services) return [];
  const enabledEntries = getEnabledUnlockServiceEntries(
    settingsStore.settings.unlock_services_enabled
  );
  const out: { key: string; badge: string; color: string; label: string }[] = [];
  for (const [id, meta] of enabledEntries) {
    const status = rec.services[id] as UnlockStatus | undefined;
    out.push({
      key: id,
      badge: meta.badge,
      color: unlockStatusColor(status),
      label: meta.label,
    });
  }
  return out;
});

/** 徽章组 title：服务名=状态汇总（仅展示已启用站点），含出口 IP 归属地 */
const unlockTitle = computed(() => {
  const rec = unlockStore.unlockMap[props.nodeTag];
  if (!rec || !rec.services) return "";
  const statusLabel: Record<string, string> = {
    yes: "可用",
    no: "地区封锁",
    risky: "部分可用/风控",
    failed: "不可达",
  };
  const enabledEntries = getEnabledUnlockServiceEntries(
    settingsStore.settings.unlock_services_enabled
  );
  const parts = enabledEntries.map(([id, meta]) => {
    const st = rec.services?.[id as UnlockServiceId];
    return `${meta.label}: ${st ? statusLabel[st] ?? st : "未测"}`;
  });
  if (rec.country_code) parts.push(`出口: ${rec.country_code}`);
  // 胶囊颜色本身不带时间：不加这一项，用户无法区分 5 分钟前与 3 周前的结果。
  // 用**绝对时刻**而不是「X 前」：本组件是 computed，响应式依赖只有 unlockMap，
  // 没有时钟源——相对时间会一直冻结在求值那一刻，直到该节点再次被检测，
  // 而这正是这项提示要消除的歧义。
  if (Number.isFinite(rec.tested_at) && rec.tested_at > 0) {
    parts.push(`检测于 ${new Date(rec.tested_at).toLocaleString("zh-CN")}`);
  }
  return parts.join(" · ");
});

/** 本卡片是否处于该任务的批次队列中：批次占用期锁住对应按钮，
 *  避免单节点请求与批次抢占同一测试内核/出口轮换 */
const speedBatchLocked = computed(() => speedtestStore.isBatchTesting);
const latencyBatchLocked = computed(() => !!speedtestStore.latencyBatchProgress);
const unlockBatchLocked = computed(() => unlockStore.isBatchChecking);

/** 转圈态：本节点在该任务的在测集合中（测延迟批量会一次性登记全部排队节点）。
 *  测速与解锁检测的 test-core 路径只在节点完成时发事件，没有可靠的
 *  「本节点在飞」信号，故这两类批量期间只做上面的按钮锁定，不逐个转圈。 */
const isTesting = computed(() => speedtestStore.testingNodes.has(props.nodeTag));
const isLatencyTesting = computed(() => speedtestStore.testingLatencyNodes.has(props.nodeTag));
const isUnlockChecking = computed(() => unlockStore.checkingNodes.has(props.nodeTag));
// 颜色跟随内部合并后的延迟值（prop 优先、store 兜底），不能只读 props——
// 大列表场景 prop 不再下传，否则颜色恒为“未测”灰
const latencyColor = computed(() => getLatencyColor(latency.value));

function getProtocolBadge(type: string): string {
  const t = type.toLowerCase();
  if (t.includes("vmess")) return "VM";
  if (t.includes("vless")) return "VL";
  if (t.includes("trojan")) return "TJ";
  if (t.includes("shadowsocks") || t.includes("ss")) return "SS";
  if (t.includes("hysteria")) return "HY";
  if (t.includes("tuic")) return "TC";
  if (t.includes("wireguard")) return "WG";
  if (t.includes("direct")) return "DR";
  if (t.includes("block")) return "BL";
  if (t.includes("dns")) return "DS";
  return "PR";
}

function getLatencyColor(ms?: number): string {
  if (ms === undefined) return "var(--text-tertiary)"; // 未测试: 灰色
  if (ms === -1 || ms === 0) return "var(--accent-red)"; // 超时/错误: 红色
  if (ms < 100) return "var(--accent-green)"; // < 100ms: 极速 (翠绿)
  if (ms < 200) return "var(--accent-cyan)"; // 100 ~ 200ms: 良好 (青蓝)
  if (ms < 350) return "var(--accent-orange)"; // 200 ~ 350ms: 中等 (琥珀橙)
  if (ms < 600) return "#f97316"; // 350 ~ 600ms: 偏慢 (深橙)
  return "var(--accent-red)"; // >= 600ms: 高延迟 (红色)
}
</script>

<style scoped>
.node-card {
  position: relative;
  background: var(--layer-1);
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-md);
  cursor: pointer;
  /* 只过渡真正会变的属性：`transition: all` 会让延迟数字/颜色等任意变化
     也走过渡曲线，批量刷新时凭空多出大量动画帧 */
  transition:
    background-color var(--duration-fast) cubic-bezier(0.16, 1, 0.3, 1),
    border-color var(--duration-fast) cubic-bezier(0.16, 1, 0.3, 1),
    box-shadow var(--duration-fast) cubic-bezier(0.16, 1, 0.3, 1),
    transform var(--duration-fast) cubic-bezier(0.16, 1, 0.3, 1);
  user-select: none;
  overflow: hidden;
}

.node-card:hover {
  background: var(--layer-2);
  border-color: var(--border-normal);
  transform: translateY(-2px);
  box-shadow: 0 4px 12px rgba(0, 0, 0, 0.15);
}

.node-card.non-selectable {
  cursor: default;
}

.node-card.non-selectable:hover {
  transform: none;
}

.node-card.active {
  border-color: var(--accent-blue);
  background: var(--accent-blue-glow);
  box-shadow: 0 0 12px rgba(79, 140, 255, 0.2);
}

.node-card.non-selectable.active {
  border-color: var(--accent-cyan);
  background: var(--accent-cyan-glow);
  box-shadow: 0 0 12px var(--accent-cyan-glow);
}

/* ==================== Grid 网格布局形态 ==================== */
.node-card.grid {
  display: flex;
  flex-direction: column;
  justify-content: space-between;
  padding: 10px 12px;
  min-height: 76px;
  gap: 8px;
  /* 视口外卡片跳过 layout/paint（300+ 节点滚动流畅性的关键）。
     注意：必须写在**自身生成盒子**的卡片根上——外层 .node-slot 是
     display:contents（不生成盒子），写在那里完全不生效。
     contain-intrinsic-size 保留占位高度，避免滚动条跳动。 */
  content-visibility: auto;
  contain-intrinsic-size: auto 90px;
}

.node-card.grid .node-main-info {
  display: flex;
  align-items: center;
  justify-content: space-between;
  width: 100%;
  gap: 8px;
}

.node-card.grid .node-badge-title {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1;
}

.node-card.grid .node-title {
  font-size: var(--text-xs);
  font-weight: var(--weight-bold);
  color: var(--text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.node-card.grid .node-metrics-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  border-top: 1px solid var(--border-subtle);
  padding-top: 6px;
  min-width: 0;
  width: 100%;
  gap: 6px;
}

.node-card.grid .metrics-left {
  gap: 5px;
  min-width: 0;
  flex: 1 1 auto;
  overflow: hidden;
}

.node-card.grid .card-actions {
  gap: 3px;
  flex-shrink: 0;
}

.node-card.grid .card-action-btn {
  width: 20px;
  height: 20px;
}

.node-card.grid .speed-box {
  max-width: 72px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

/* ==================== List 紧凑行布局形态 ==================== */
.node-card.list {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 8px 14px;
  gap: 16px;
  content-visibility: auto;
  contain-intrinsic-size: auto 40px;
}

.node-card.list:hover {
  transform: translateX(2px);
}

.node-card.list .node-main-info {
  display: flex;
  align-items: center;
  gap: 12px;
  min-width: 0;
  flex: 1;
}

.node-card.list .node-badge-title {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1;
}

.node-card.list .node-title {
  font-size: var(--text-xs);
  font-weight: var(--weight-medium);
  color: var(--text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.node-card.list .node-metrics-bar {
  display: flex;
  align-items: center;
  gap: 14px;
  flex-shrink: 0;
}

/* ==================== 通用元素样式 ==================== */
.protocol-badge {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 18px;
  font-size: 10px;
  font-weight: var(--weight-bold);
  border-radius: var(--radius-xs);
  background: var(--layer-3);
  color: var(--text-secondary);
  border: 1px solid var(--border-subtle);
  font-family: var(--font-mono);
  flex-shrink: 0;
}

.node-card.active .protocol-badge {
  background: var(--accent-blue);
  color: var(--text-on-accent);
  border-color: transparent;
}

.node-card.non-selectable.active .protocol-badge {
  background: var(--accent-cyan);
  color: var(--text-on-cyan-grad);
  border-color: transparent;
}

.select-badge-wrapper {
  display: flex;
  align-items: center;
  flex-shrink: 0;
}

.active-check-circle {
  width: 18px;
  height: 18px;
  background: var(--accent-blue);
  color: var(--text-primary);
  border-radius: 50%;
  display: flex;
  align-items: center;
  justify-content: center;
  box-shadow: 0 0 6px var(--accent-blue);
}

.auto-active-badge {
  font-size: 9px;
  padding: 1px 5px;
  background: var(--accent-cyan-glow);
  color: var(--accent-cyan);
  border: 1px solid var(--accent-cyan);
  border-radius: var(--radius-xs);
  font-weight: var(--weight-bold);
}

.metrics-left {
  display: flex;
  align-items: center;
  gap: 10px;
}

.latency-box {
  display: flex;
  align-items: center;
  gap: 5px;
  font-size: 11px;
  font-weight: var(--weight-medium);
  font-family: var(--font-mono);
}

.latency-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  flex-shrink: 0;
}

.speed-box {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  font-size: 10px;
  color: var(--accent-cyan);
  font-family: var(--font-mono);
  background: color-mix(in srgb, var(--accent-cyan-vivid) 8%, transparent);
  padding: 1px 4px;
  border-radius: var(--radius-xs);
}

.speed-box.failed {
  color: var(--accent-red);
  background: var(--accent-red-glow);
}

/* AI 服务解锁徽章组（G/C/O 三胶囊，颜色按状态） */
.unlock-badges {
  display: inline-flex;
  align-items: center;
  gap: 3px;
}

.unlock-badge {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 16px;
  height: 15px;
  padding: 0 3px;
  font-size: 9px;
  font-weight: var(--weight-bold);
  font-family: var(--font-mono);
  border: 1px solid currentColor;
  border-radius: var(--radius-xs);
  opacity: 0.95;
}

.card-actions {
  display: flex;
  align-items: center;
  gap: 4px;
}

.card-action-btn {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  border-radius: var(--radius-xs);
  border: 1px solid var(--border-subtle);
  background: var(--layer-2);
  color: var(--text-tertiary);
  cursor: pointer;
  transition: all var(--duration-fast);
}

.card-action-btn:hover:not(:disabled) {
  background: var(--layer-3);
  color: var(--text-primary);
  border-color: var(--border-normal);
}

.card-action-btn.ping-btn:hover:not(:disabled) {
  color: var(--accent-orange);
  border-color: var(--accent-orange);
}

/* 置顶收藏星标：常态弱化，激活金色高亮 */
.card-action-btn.pin-btn {
  color: var(--text-tertiary);
}

.card-action-btn.pin-btn:hover:not(:disabled) {
  color: var(--status-warning);
  border-color: var(--status-warning);
}

.card-action-btn.pin-btn.pinned {
  color: var(--status-warning);
  border-color: color-mix(in srgb, var(--status-warning) 45%, transparent);
  background: color-mix(in srgb, var(--status-warning) 8%, transparent);
}

.card-action-btn.speed-btn:hover:not(:disabled) {
  color: var(--accent-cyan);
  border-color: var(--accent-cyan);
}

.card-action-btn.unlock-btn:hover:not(:disabled) {
  color: var(--accent-green);
  border-color: var(--accent-green);
}

.card-action-btn.unlock-btn.active {
  color: var(--accent-green);
  border-color: var(--accent-green);
}

.card-action-btn:disabled {
  opacity: 0.6;
  cursor: not-allowed;
}

.spin-icon {
  display: inline-block;
  animation: spin 1s linear infinite;
  font-size: 10px;
}

@keyframes spin {
  from { transform: rotate(0deg); }
  to { transform: rotate(360deg); }
}
</style>


<style>
/* 定位高亮闪烁（ProxiesView「定位」按钮运行时添加类，须全局样式） */
.locate-flash {
  animation: locate-flash-anim 1.2s ease;
}

@keyframes locate-flash-anim {
  0% { box-shadow: 0 0 0 0 var(--accent-cyan-glow); border-color: var(--accent-cyan); }
  30% { box-shadow: 0 0 14px 3px var(--accent-cyan-glow); border-color: var(--accent-cyan); }
  100% { box-shadow: 0 0 0 0 transparent; }
}
</style>
