<template>
  <div
    class="semantic-rule-card glass-effect"
    :class="[record.type, record.riskLevel]"
    @click="$emit('select', record)"
  >
    <!-- 左侧：应用图标与主体信息 -->
    <div class="card-left">
      <div class="app-icon-wrap" :title="record.process || record.appDisplayName">
        <img
          v-if="getNativeAppIcon(record.processPath)"
          :src="getNativeAppIcon(record.processPath)!"
          class="real-native-icon"
          alt=""
        />
        <span v-else-if="isEmojiIcon(record.appIcon)" class="semantic-emoji-icon">{{ record.appIcon }}</span>
        <BaseIcon v-else :name="record.appIcon || 'Cpu'" :size="18" class="semantic-app-icon" />
      </div>


      <div class="main-info">
        <div class="title-row">
          <span class="app-name">{{ record.appDisplayName }}</span>
          <span v-if="record.isLanClient && record.sourceIP" class="lan-source-tag" title="局域网设备来源 IP">
            LAN · {{ record.sourceIP }}
          </span>
          <span class="domain-name" :title="record.domain">{{ record.domain }}</span>
          <span class="port-tag" v-if="record.port">:{{ record.port }}</span>
        </div>

        <div class="semantic-desc">
          {{ record.semanticDesc }}
        </div>

        <!-- 标签徽章流 -->
        <div class="badges-row">
          <!-- 左下角：实际出口节点名称标签 -->
          <span
            class="node-badge"
            :class="record.type"
            :title="outboundTooltip"
          >
            <BaseIcon
              :name="record.type === 'direct' ? 'Zap' : record.type === 'blocked' ? 'ShieldAlert' : 'Server'"
              :size="10"
            />
            <span class="node-badge-text">{{ actualNodeName }}</span>
          </span>
          <span
            v-for="(b, idx) in record.securityBadges"
            :key="idx"
            class="security-badge"
            :class="getBadgeClass(b)"
          >
            {{ b }}
          </span>
          <span
            class="rule-badge"
            v-if="record.ruleMatched"
            :title="ruleTooltip"
          >
            {{ ruleBadgeLabel }}
          </span>
          <!-- 实时速率徽章：活跃传输时展示，融入徽章流保持行高完全稳定 -->
          <span class="speed-badge" v-if="hasSpeed" title="当前连接实时传输速率">
            <span class="speed-text down">↓ {{ formatSpeed(record.download_speed || 0) }}</span>
            <span class="speed-text up">↑ {{ formatSpeed(record.upload_speed || 0) }}</span>
          </span>
        </div>
      </div>
    </div>

    <!-- 右侧：出站链路、一键收录与流量速率元数据 -->
    <div class="card-right">
      <div class="right-top-row">
        <button
          v-if="canCaptureDomain"
          type="button"
          class="quick-capture-btn"
          :title="`一键收录 ${record.domain} 到自定义分流规则组`"
          @click.stop="$emit('capture-domain', record)"
        >
          <BaseIcon name="Plus" :size="11" />
          <span>收录</span>
        </button>
        <div class="outbound-pill" :class="record.type" :title="outboundTooltip">
          <span class="outbound-icon">
            <BaseIcon v-if="record.type === 'direct'" name="Zap" :size="12" />
            <BaseIcon v-else-if="record.type === 'blocked'" name="ShieldAlert" :size="12" />
            <BaseIcon v-else name="Send" :size="12" />
          </span>
          <span class="outbound-name">{{ outboundDisplayName }}</span>
        </div>
      </div>

      <div class="traffic-metrics" v-if="record.download_bytes > 0 || record.upload_bytes > 0">
        <span class="traffic-text down">↓ {{ formatBytes(record.download_bytes) }}</span>
        <span class="traffic-text up">↑ {{ formatBytes(record.upload_bytes) }}</span>
      </div>

      <span class="time-stamp">{{ record.timestamp }}</span>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed } from "vue";
import BaseIcon from "@/components/common/BaseIcon.vue";
import { formatBytes, formatSpeed } from "@/utils/format";
import type { SemanticAuditRecord } from "@/utils/semantic-translator";
import { isEmojiIcon } from "@/utils/process-helper";
import { getNativeAppIcon } from "@/utils/app-icon-cache";
import { useProxyStore } from "@/stores/proxy.store";
import {
  resolveConnectionNodeName,
  resolveOutboundStrategyName,
  formatForwardChain,
} from "@/utils/connection-route";
import { groupDisplayName } from "@/utils/region";

const props = defineProps<{
  record: SemanticAuditRecord;
}>();

const proxyStore = useProxyStore();

defineEmits<{
  (e: "select", record: SemanticAuditRecord): void;
  (e: "capture-domain", record: SemanticAuditRecord): void;
}>();

/** 仅对带有效域名（非纯 IPv4/IPv6）的连接显示一键收录入口 */
const canCaptureDomain = computed(() => {
  const d = (props.record.domain || "").trim();
  if (!d || !d.includes(".") || d.includes(":")) return false;
  return !/^\d{1,3}(\.\d{1,3}){3}$/.test(d);
});

/** 是否具备瞬时速率 */
const hasSpeed = computed(() => (props.record.download_speed || 0) > 0 || (props.record.upload_speed || 0) > 0);

/** 实际物理出口节点名称（展示在左下角节点标签） */
const actualNodeName = computed(() =>
  resolveConnectionNodeName(props.record, proxyStore.groups)
);

/** 出站策略显示名称（展示在右上角策略胶囊） */
const outboundDisplayName = computed(() =>
  resolveOutboundStrategyName(props.record, proxyStore.groups)
);

/** 完整转发链 Tooltip 提示 */
const outboundTooltip = computed(() => {
  const rec = props.record;
  if (rec.type === "direct") return "直连流量 (Direct)";
  if (rec.type === "blocked") return "规则阻断连接";
  const ordered = formatForwardChain(rec.chains, proxyStore.groups);
  if (ordered.length > 1) {
    return `转发链路: ${ordered.map(groupDisplayName).join(" → ")}`;
  }
  return `出站节点: ${actualNodeName.value}`;
});

/** 完整规则提示（悬停查看未精简原文） */
const ruleTooltip = computed(() => {
  const raw = props.record.ruleMatched || "";
  return props.record.rulePayload ? `${raw} (${props.record.rulePayload})` : raw;
});

/** 将冗长的 sing-box 规则精简为紧凑徽章文本（去掉重复的 => route(...) 并折叠多域名列表） */
const ruleBadgeLabel = computed(() => {
  const raw = (props.record.ruleMatched || "").trim();
  if (!raw) return "";
  // 去掉尾部已由出站胶囊展示的 => route(...)
  const withoutRoute = raw.replace(/\s*=>\s*route\([^)]*\)\s*$/i, "").trim();
  const bracketMatch = withoutRoute.match(/^([a-z0-9_.-]+)=\[(.+)\]$/i);
  if (bracketMatch) {
    const key = bracketMatch[1];
    const body = bracketMatch[2].trim();
    const hasMore = body.endsWith("...");
    const cleanBody = hasMore ? body.slice(0, -3).trim() : body;
    const parts = cleanBody.split(/\s+/).filter(Boolean);
    if (parts.length === 0) return key;
    return parts.length > 1 || hasMore ? `${key}: ${parts[0]}…` : `${key}: ${parts[0]}`;
  }
  return withoutRoute;
});

function getBadgeClass(badge: string): string {
  if (badge.includes("TLS") || badge.includes("加密") || badge.includes("防护")) return "safe";
  if (badge.includes("直连") || badge.includes("穿透")) return "direct";
  if (badge.includes("广告") || badge.includes("拦截") || badge.includes("明文")) return "danger";
  return "default";
}
</script>

<style scoped>
.semantic-rule-card {
  flex-shrink: 0; /* 防止 flex 容器压缩行高（记录较多时被压成横线） */
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 14px;
  padding: 10px 14px;
  background: var(--surface-inset);
  border: 1px solid var(--border-subtle);
  border-radius: 12px;
  cursor: pointer;
  transition: all 0.2s cubic-bezier(0.4, 0, 0.2, 1);
  position: relative;
  overflow: hidden;
  /* 核心修复：锁定卡片最小高度与防压缩，防止多条目时被压扁 */
  flex-shrink: 0;
  min-height: 64px;
  box-sizing: border-box;
}

.semantic-rule-card:hover {
  background: var(--surface-hover);
  border-color: var(--border-strong);
  transform: translateY(-1px);
  box-shadow: 0 4px 16px rgba(0, 0, 0, 0.25);
}

.semantic-rule-card.proxied {
  border-left: 3px solid var(--accent-cyan-vivid);
}
.semantic-rule-card.direct {
  border-left: 3px solid var(--accent-green);
}
.semantic-rule-card.blocked {
  border-left: 3px solid var(--status-danger);
}

.card-left {
  display: flex;
  align-items: center;
  gap: 12px;
  flex: 1;
  min-width: 0;
}

.app-icon-wrap {
  width: 36px;
  height: 36px;
  border-radius: 9px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 18px;
  flex-shrink: 0;
}

.semantic-emoji-icon {
  font-size: 18px;
  line-height: 1;
  user-select: none;
}

.real-native-icon {
  width: 22px;
  height: 22px;
  object-fit: contain;
  flex-shrink: 0;
  border-radius: 4px;
}

.main-info {
  display: flex;
  flex-direction: column;
  gap: 3px;
  min-width: 0;
  flex: 1;
}

.title-row {
  display: flex;
  align-items: baseline;
  gap: 6px;
  flex-wrap: wrap;
}

.app-name {
  font-size: 13px;
  font-weight: 600;
  color: var(--text-primary);
}

.domain-name {
  font-size: 12px;
  color: var(--text-secondary);
  font-family: monospace;
  max-width: 380px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.port-tag {
  font-size: 11px;
  color: var(--text-tertiary);
  font-family: monospace;
}

.lan-source-tag {
  font-size: 10px;
  font-weight: 600;
  font-family: monospace;
  padding: 1px 5px;
  border-radius: 4px;
  color: #f59e0b;
  background: rgba(245, 158, 11, 0.12);
  border: 1px solid rgba(245, 158, 11, 0.28);
}

.semantic-desc {
  font-size: 11.5px;
  color: var(--text-secondary);
  line-height: 1.35;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 520px;
}

.badges-row {
  display: flex;
  align-items: center;
  gap: 5px;
  flex-wrap: wrap;
}

.security-badge, .rule-badge {
  font-size: 10px;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--surface-raised);
  border: 1px solid var(--border-subtle);
  color: var(--text-secondary);
  white-space: nowrap;
}

.rule-badge {
  max-width: 180px;
  overflow: hidden;
  text-overflow: ellipsis;
}

.node-badge {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 10.5px;
  font-weight: 600;
  padding: 1px 6px;
  border-radius: 4px;
  max-width: 240px;
  border: 1px solid var(--border-subtle);
  background: var(--surface-raised);
  color: var(--text-primary);
}

.node-badge-text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.node-badge.proxied {
  color: var(--accent-cyan-vivid);
  background: color-mix(in srgb, var(--accent-cyan-vivid) 10%, transparent);
  border-color: color-mix(in srgb, var(--accent-cyan-vivid) 26%, transparent);
}

.node-badge.direct {
  color: var(--accent-green);
  background: rgba(16, 185, 129, 0.1);
  border-color: rgba(16, 185, 129, 0.24);
}

.node-badge.blocked {
  color: var(--status-danger);
  background: color-mix(in srgb, var(--status-danger) 10%, transparent);
  border-color: color-mix(in srgb, var(--status-danger) 24%, transparent);
}

.security-badge.safe {
  color: var(--accent-cyan-vivid);
  background: color-mix(in srgb, var(--accent-cyan-vivid) 8%, transparent);
  border-color: color-mix(in srgb, var(--accent-cyan-vivid) 20%, transparent);
}

.security-badge.direct {
  color: var(--accent-green);
  background: rgba(16, 185, 129, 0.08);
  border-color: rgba(16, 185, 129, 0.2);
}

.security-badge.danger {
  color: var(--status-danger);
  background: color-mix(in srgb, var(--status-danger) 8%, transparent);
  border-color: color-mix(in srgb, var(--status-danger) 20%, transparent);
}

.card-right {
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 4px;
  flex-shrink: 0;
}

.outbound-pill {
  display: flex;
  align-items: center;
  gap: 4px;
  padding: 2px 7px;
  border-radius: 5px;
  font-size: 11px;
  font-weight: 600;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
}

.outbound-pill.proxied {
  color: var(--accent-cyan-vivid);
  border-color: color-mix(in srgb, var(--accent-cyan-vivid) 25%, transparent);
  background: color-mix(in srgb, var(--accent-cyan-vivid) 8%, transparent);
}

.outbound-pill.direct {
  color: var(--accent-green);
  border-color: rgba(16, 185, 129, 0.25);
  background: rgba(16, 185, 129, 0.08);
}

.outbound-pill.blocked {
  color: var(--status-danger);
  border-color: color-mix(in srgb, var(--status-danger) 25%, transparent);
  background: color-mix(in srgb, var(--status-danger) 8%, transparent);
}

.traffic-metrics {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 10px;
  font-variant-numeric: tabular-nums;
}

.speed-badge {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 10px;
  padding: 1px 6px;
  border-radius: 4px;
  background: var(--surface-raised);
  border: 1px solid var(--border-subtle);
  font-variant-numeric: tabular-nums;
  font-weight: 500;
}

.speed-badge .speed-text.down { color: var(--accent-cyan-vivid); }
.speed-badge .speed-text.up { color: var(--accent-purple); }

.traffic-text.down { color: var(--accent-cyan-vivid); }
.traffic-text.up { color: var(--accent-purple); }

.time-stamp {
  font-size: 10px;
  color: var(--text-tertiary);
}

.right-top-row {
  display: flex;
  align-items: center;
  gap: 6px;
}

.quick-capture-btn {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  padding: 2px 7px;
  border-radius: 6px;
  border: 1px solid var(--border-normal);
  background: var(--surface-raised);
  color: var(--text-secondary);
  font-size: 10.5px;
  cursor: pointer;
  opacity: 0.72;
  transition: all 0.15s ease;
  white-space: nowrap;
}

.semantic-rule-card:hover .quick-capture-btn,
.quick-capture-btn:hover {
  opacity: 1;
  border-color: var(--accent-primary, #38bdf8);
  color: var(--accent-primary, #38bdf8);
  background: rgba(56, 189, 248, 0.1);
}
</style>
