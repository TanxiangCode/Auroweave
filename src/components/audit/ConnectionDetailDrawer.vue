<template>
  <div v-if="record" class="drawer-overlay">
    <div class="drawer-panel glass-effect">
      <!-- 头部 -->
      <div class="drawer-header">
        <div class="header-main">
          <span class="app-icon">
            <img
              v-if="getNativeAppIcon(record.processPath)"
              :src="getNativeAppIcon(record.processPath)!"
              class="drawer-real-icon"
              alt=""
            />
            <template v-else-if="isEmojiIcon(record.appIcon)">{{ record.appIcon }}</template>
            <BaseIcon v-else :name="record.appIcon || 'Cpu'" :size="26" />
          </span>
          <div class="header-titles">
            <h3>{{ record.appDisplayName }}</h3>
            <span class="header-sub" :title="record.domain">{{ record.domain }}</span>
          </div>
        </div>

        <div class="header-right">
          <span class="status-badge" :class="isActive ? 'online' : 'closed'">
            {{ isActive ? ' 活跃连接' : ' 历史会话' }}
          </span>
          <button class="btn-close" @click="$emit('close')"><BaseIcon name="X" :size="14" /></button>
        </div>
      </div>

      <!-- 抽屉主体 -->
      <div class="drawer-body">
        <!-- 语义解说区 -->
        <div class="semantic-box" :class="record.type">
          <div class="semantic-title-row">
            <span class="box-icon-wrap" :class="record.type">
              <BaseIcon v-if="record.type === 'direct'" name="Zap" :size="15" />
              <BaseIcon v-else-if="record.type === 'blocked'" name="ShieldAlert" :size="15" />
              <BaseIcon v-else name="Send" :size="15" />
            </span>
            <span class="box-title">{{ record.semanticTitle }}</span>
          </div>
          <p class="box-desc">{{ formattedSemanticDesc }}</p>
          <div class="box-badges">
            <span v-for="(b, idx) in record.securityBadges" :key="idx" class="badge">
              {{ b }}
            </span>
          </div>
        </div>

        <!-- 转发链路可视化 -->
        <div class="section">
          <div class="section-title">分流路由拓扑链</div>
          <div class="chain-flow">
            <template v-for="(step, sIdx) in topologySteps" :key="sIdx">
              <span v-if="sIdx > 0" class="arrow-right">→</span>
              <div class="node-step" :class="{ highlight: step.highlight }">
                <span class="step-icon">
                  <template v-if="sIdx === 0 && isEmojiIcon(record.appIcon)">{{ record.appIcon }}</template>
                  <BaseIcon v-else :name="step.icon" :size="12" />
                </span>
                <span class="step-name" :title="step.title || step.label">{{ step.label }}</span>
              </div>
            </template>
          </div>
        </div>

        <!-- 元数据网格 -->
        <div class="section">
          <div class="section-title">详细网络元数据</div>
          <div class="metadata-grid">
            <!-- 块1: 连接 ID -->
            <div class="meta-item">
              <div class="meta-item-header">
                <span class="meta-label">连接 ID</span>
                <button class="btn-copy-action" title="复制连接 ID" @click="copyText(record.id)">
                  <BaseIcon name="Copy" :size="11" />
                </button>
              </div>
              <span class="meta-val mono" :title="record.id">{{ record.id }}</span>
            </div>

            <!-- 块2: 目标主机 / IP -->
            <div class="meta-item">
              <div class="meta-item-header">
                <span class="meta-label">目标主机 / IP</span>
                <button class="btn-copy-action" title="复制目标主机" @click="copyText(record.domain)">
                  <BaseIcon name="Copy" :size="11" />
                </button>
              </div>
              <span class="meta-val mono" :title="record.domain">{{ record.domain }}</span>
            </div>

            <!-- 块3: 实际出口节点 (突出高亮) -->
            <div class="meta-item egress-card">
              <div class="meta-item-header">
                <span class="meta-label">实际出口节点</span>
                <button class="btn-copy-action" title="复制出口节点名称" @click="copyText(actualEgressNode)">
                  <BaseIcon name="Copy" :size="11" />
                </button>
              </div>
              <div class="egress-val-row">
                <BaseIcon
                  :name="record.type === 'direct' ? 'Zap' : record.type === 'blocked' ? 'ShieldAlert' : 'Server'"
                  :size="13"
                  class="egress-icon"
                  :class="record.type"
                />
                <span class="meta-val egress-name" :title="actualEgressNode">{{ actualEgressNode }}</span>
              </div>
            </div>

            <!-- 块4: 出站策略 / 分流规则 -->
            <div class="meta-item">
              <div class="meta-item-header">
                <span class="meta-label">出站策略 / 规则</span>
                <button class="btn-copy-action" title="复制出站策略与规则" @click="copyText(`${record.outbound} (${record.ruleMatched})`)">
                  <BaseIcon name="Copy" :size="11" />
                </button>
              </div>
              <span class="meta-val mono" :title="`${record.outbound} (规则: ${record.ruleMatched})`">
                {{ record.outbound }} <span class="rule-hint">({{ record.ruleMatched }})</span>
              </span>
            </div>

            <!-- 块5: 来源地址 (本机/局域网设备) -->
            <div v-if="record.sourceIP" class="meta-item">
              <div class="meta-item-header">
                <span class="meta-label">
                  来源地址
                  <span v-if="record.isLanClient" class="lan-meta-badge">局域网设备</span>
                </span>
                <button
                  class="btn-copy-action"
                  title="复制来源地址"
                  @click="copyText(`${record.sourceIP}${record.sourcePort ? ':' + record.sourcePort : ''}`)"
                >
                  <BaseIcon name="Copy" :size="11" />
                </button>
              </div>
              <span class="meta-val mono">{{ record.sourceIP }}{{ record.sourcePort ? `:${record.sourcePort}` : '' }}</span>
            </div>

            <!-- 块6: 目标解析 IP -->
            <div v-if="record.destinationIP" class="meta-item">
              <div class="meta-item-header">
                <span class="meta-label">目标解析 IP</span>
                <button class="btn-copy-action" title="复制目标解析 IP:端口" @click="copyText(`${record.destinationIP}:${record.port}`)">
                  <BaseIcon name="Copy" :size="11" />
                </button>
              </div>
              <span class="meta-val mono">{{ record.destinationIP }}:{{ record.port }}</span>
            </div>

            <!-- 块6: 网络协议与端口 -->
            <div class="meta-item">
              <div class="meta-item-header">
                <span class="meta-label">网络协议</span>
                <button class="btn-copy-action" title="复制协议与端口" @click="copyText(`${(record.network || 'TCP').toUpperCase()}:${record.port}`)">
                  <BaseIcon name="Copy" :size="11" />
                </button>
              </div>
              <span class="meta-val">{{ (record.network || 'TCP').toUpperCase() }} (Port: {{ record.port }})</span>
            </div>

            <div class="meta-item">
              <span class="meta-label">下行数据量</span>
              <span class="meta-val text-cyan">↓ {{ formatBytes(record.download_bytes) }}</span>
            </div>

            <div class="meta-item">
              <span class="meta-label">上行数据量</span>
              <span class="meta-val text-purple">↑ {{ formatBytes(record.upload_bytes) }}</span>
            </div>

            <div class="meta-item">
              <span class="meta-label">会话起始时间</span>
              <span class="meta-val">{{ new Date(record.start).toLocaleString('zh-CN') }}</span>
            </div>

            <div class="meta-item">
              <span class="meta-label">持续时长</span>
              <span class="meta-val">{{ getDuration(record.start) }}</span>
            </div>

            <!-- 块11: 可执行文件绝对路径 (全宽完整项) -->
            <div v-if="record.processPath" class="meta-item full-width">
              <div class="meta-item-header">
                <span class="meta-label">可执行文件绝对路径</span>
                <button class="btn-copy-action" title="复制可执行文件绝对路径" @click="copyText(record.processPath)">
                  <BaseIcon name="Copy" :size="11" />
                </button>
              </div>
              <div class="path-text mono" :title="record.processPath">{{ record.processPath }}</div>
            </div>
          </div>
        </div>
      </div>

      <!-- 快速添加分流规则内嵌弹层 -->
      <div v-if="showQuickRuleModal" class="quick-rule-popover glass-effect">
        <div class="popover-header">
          <span class="popover-title">一键添加分流规则</span>
          <button class="btn-close-sm" @click="showQuickRuleModal = false"><BaseIcon name="X" :size="12" /></button>
        </div>
        <div class="popover-body">
          <div class="form-group-sm">
            <label>规则类型</label>
            <select v-model="quickRuleForm.rule_type" class="input-sm">
              <option value="domain_suffix">域名后缀通配 (domain_suffix)</option>
              <option value="domain">精准完整域名 (domain)</option>
              <option value="ip_cidr">IP 地址段 (ip_cidr)</option>
            </select>
          </div>
          <div class="form-group-sm">
            <label>匹配目标</label>
            <input v-model="quickRuleForm.payload" type="text" class="input-sm" />
            <div
              v-if="quickRuleForm.rule_type === 'domain_suffix' && suggestedParentDomain"
              class="quick-domain-suggestion"
            >
              <button
                v-if="quickRuleForm.payload !== suggestedParentDomain"
                type="button"
                class="btn-domain-suggestion"
                @click="quickRuleForm.payload = suggestedParentDomain!"
              >
                建议通配主域: <strong>{{ suggestedParentDomain }}</strong>
              </button>
              <button
                v-else-if="record && record.domain.trim() !== suggestedParentDomain"
                type="button"
                class="btn-domain-suggestion"
                @click="quickRuleForm.payload = record.domain.trim()"
              >
                还原完整子域: <strong>{{ record.domain.trim() }}</strong>
              </button>
            </div>
          </div>
          <div class="form-group-sm">
            <label>分流出站策略</label>
            <select v-model="quickRuleForm.outbound_tag" class="input-sm">
              <option value="proxy">代理转发 (proxy)</option>
              <option value="direct">本地直连 (direct)</option>
              <option value="block">安全拦截 (block)</option>
            </select>
          </div>
        </div>
        <div class="popover-footer">
          <button class="btn-sm cancel" @click="showQuickRuleModal = false">取消</button>
          <button class="btn-sm submit" :disabled="isSavingRule" @click="handleSaveQuickRule">
            {{ isSavingRule ? '保存中...' : '确认添加' }}
          </button>
        </div>
      </div>

      <!-- 底部快捷动作 -->
      <div class="drawer-footer">
        <button
          class="btn-footer-action secondary"
          title="为此域名或 IP 一键添加自定义分流规则"
          @click="openQuickRuleModal"
        >
          <BaseIcon name="Plus" :size="12" /> 一键添加分流规则
        </button>

        <button
          v-if="record.process"
          class="btn-footer-action primary"
          title="将该应用添加到 App-Matrix 进程路由规则"
          @click="handleAddAppMatrix(record.process)"
        >
          进程分流
        </button>

        <button
          v-if="isActive"
          class="btn-footer-action danger"
          title="立即切断此网络连接"
          @click="handleClose(record.id)"
        >
          切断连接
        </button>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { ref, reactive, computed } from "vue";
import BaseIcon from "@/components/common/BaseIcon.vue";
import { formatBytes } from "@/utils/format";
import { useRouter } from "vue-router";
import type { SemanticAuditRecord } from "@/utils/semantic-translator";
import { isEmojiIcon } from "@/utils/process-helper";
import { getNativeAppIcon } from "@/utils/app-icon-cache";
import { addCustomRule, extractParentDomain, type CustomRuleItem } from "@/api/ipc/routing";
import { useToast } from "@/composables/useToast";
import { useProxyStore } from "@/stores/proxy.store";
import {
  resolveConnectionNodeName,
  resolveOutboundStrategyName,
} from "@/utils/connection-route";

const props = defineProps<{
  record: SemanticAuditRecord | null;
  isActive: boolean;
}>();

const emit = defineEmits<{
  (e: "close"): void;
  (e: "disconnect", id: string): void;
}>();

const router = useRouter();
const toast = useToast();
const proxyStore = useProxyStore();

/** 计算当前连接最终生效的实际物理节点名称 */
const actualEgressNode = computed(() => {
  if (!props.record) return "";
  if (props.record.type === "direct") return "本地直连 (Direct)";
  if (props.record.type === "blocked") return "规则阻断 (Block)";
  return resolveConnectionNodeName(props.record, proxyStore.groups);
});

/** 计算命中的出站策略组名称 */
const actualStrategyName = computed(() => {
  if (!props.record) return "";
  return resolveOutboundStrategyName(props.record, proxyStore.groups);
});

/** 动态计算语义解说中的具体出口节点 */
const formattedSemanticDesc = computed(() => {
  if (!props.record) return "";
  const desc = props.record.semanticDesc || "";
  if (actualEgressNode.value && props.record.type === "proxied") {
    return desc.replace(/经\s*\[.*?\]\s*节点/, `经 [${actualEgressNode.value}] 节点`);
  }
  return desc;
});

/** 完整的动态拓扑链列表 */
const topologySteps = computed(() => {
  if (!props.record) return [];
  const rec = props.record;
  const steps: Array<{ label: string; icon: string; highlight?: boolean; title?: string }> = [];

  // 第 1 步：发起应用
  steps.push({
    label: rec.appDisplayName || rec.process || "应用",
    icon: rec.appIcon || "Cpu",
    title: rec.processPath || rec.appDisplayName,
  });

  // 第 2 步：命中分流规则
  steps.push({
    label: rec.ruleMatched || "分流规则",
    icon: "GitFork",
    title: rec.rulePayload ? `${rec.ruleMatched} (${rec.rulePayload})` : rec.ruleMatched,
  });

  // 第 3 步：出站方式
  if (rec.type === "direct") {
    steps.push({
      label: "直连 (Direct)",
      icon: "Zap",
      highlight: true,
      title: "出站方式: 本地直连",
    });
  } else if (rec.type === "blocked") {
    steps.push({
      label: "安全阻断",
      icon: "ShieldAlert",
      highlight: true,
      title: "出站方式: 规则阻断",
    });
  } else {
    // 代理出站策略组
    steps.push({
      label: actualStrategyName.value || rec.outbound || "proxy",
      icon: "Send",
      title: `出站策略组: ${actualStrategyName.value || rec.outbound}`,
    });
    // 实际物理节点
    if (actualEgressNode.value && actualEgressNode.value !== actualStrategyName.value) {
      steps.push({
        label: actualEgressNode.value,
        icon: "Server",
        highlight: true,
        title: `最终出口节点: ${actualEgressNode.value}`,
      });
    }
  }

  // 最终目的端
  steps.push({
    label: rec.domain,
    icon: "Globe",
    title: `目标地址: ${rec.domain}${rec.port ? ':' + rec.port : ''}`,
  });

  return steps;
});

const showQuickRuleModal = ref(false);
const isSavingRule = ref(false);
const suggestedParentDomain = ref<string | null>(null);
const quickRuleForm = reactive<{
  rule_type: CustomRuleItem["rule_type"];
  payload: string;
  outbound_tag: string;
}>({
  rule_type: "domain_suffix",
  payload: "",
  outbound_tag: "proxy",
});

async function openQuickRuleModal() {
  if (!props.record) return;
  const target = props.record.domain.trim();
  const isIp = /^(\d{1,3}\.){3}\d{1,3}$/.test(target) || target.includes(":");
  
  suggestedParentDomain.value = null;
  quickRuleForm.rule_type = isIp ? "ip_cidr" : "domain_suffix";
  quickRuleForm.payload = isIp && !target.includes("/") ? `${target}/32` : target;
  quickRuleForm.outbound_tag = props.record.type === "blocked" ? "block" : props.record.type === "direct" ? "direct" : "proxy";
  showQuickRuleModal.value = true;

  if (!isIp) {
    try {
      const res = await extractParentDomain(target);
      if (res.success && res.data && res.data.toLowerCase() !== target.toLowerCase()) {
        suggestedParentDomain.value = res.data;
      }
    } catch {
      suggestedParentDomain.value = null;
    }
  }
}

async function handleSaveQuickRule() {
  if (!quickRuleForm.payload.trim()) {
    toast.warning("请输入分流匹配目标");
    return;
  }
  isSavingRule.value = true;
  try {
    const newRule: CustomRuleItem = {
      id: Date.now().toString(36) + Math.random().toString(36).slice(2, 6),
      rule_type: quickRuleForm.rule_type,
      payload: quickRuleForm.payload.trim(),
      outbound_tag: quickRuleForm.outbound_tag,
      enabled: true,
      description: `来自网络审计: ${props.record?.appDisplayName || props.record?.domain || '快捷添加'}`,
    };
    const res = await addCustomRule(newRule);
    if (res.success) {
      toast.success("分流规则已添加", `目标: ${newRule.payload} -> ${newRule.outbound_tag}`);
      showQuickRuleModal.value = false;
    } else {
      toast.error("添加分流规则失败", res.error || "未知错误");
    }
  } catch (err) {
    toast.error("保存失败", err instanceof Error ? err.message : String(err));
  } finally {
    isSavingRule.value = false;
  }
}

function copyText(text: string) {
  navigator.clipboard.writeText(text);
  toast.success("已复制到剪贴板", text);
}

function getDuration(startTime: number): string {
  if (!startTime) return "0s";
  const sec = Math.max(0, Math.floor((Date.now() - startTime) / 1000));
  if (sec < 60) return `${sec}s`;
  const min = Math.floor(sec / 60);
  const remainSec = sec % 60;
  return `${min}分 ${remainSec}秒`;
}

function handleAddAppMatrix(processName: string) {
  emit("close");
  router.push({ path: "/routing", query: { search: processName } });
}

function handleClose(id: string) {
  emit("disconnect", id);
  emit("close");
}
</script>

<style scoped>
.drawer-overlay {
  position: fixed;
  top: 48px;
  left: 0;
  right: 0;
  bottom: 0;
  background: rgba(0, 0, 0, 0.55);
  backdrop-filter: blur(8px);
  z-index: 9000;
  display: flex;
  justify-content: flex-end;
  animation: fadeIn 0.2s ease;
}


.drawer-panel {
  width: 520px;
  max-width: 90vw;
  height: 100%;
  background: var(--surface-deep);
  border-left: 1px solid var(--border-normal);
  display: flex;
  flex-direction: column;
  box-shadow: -10px 0 40px rgba(0, 0, 0, 0.5);
  animation: slideIn 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}

@keyframes slideIn {
  from { transform: translateX(100%); }
  to { transform: translateX(0); }
}

@keyframes fadeIn {
  from { opacity: 0; }
  to { opacity: 1; }
}

.drawer-header {
  padding: 16px 20px;
  display: flex;
  justify-content: space-between;
  align-items: center;
  border-bottom: 1px solid var(--border-normal);
}

.header-main {
  display: flex;
  align-items: center;
  gap: 12px;
  min-width: 0; /* 允许标题区整体收缩，为右侧状态徽章让位 */
}

.app-icon {
  font-size: 28px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.drawer-real-icon {
  width: 32px;
  height: 32px;
  object-fit: contain;
  flex-shrink: 0;
  border-radius: 6px;
}

.header-titles {
  min-width: 0;
}

.header-titles h3 {
  margin: 0;
  font-size: 16px;
  font-weight: 700;
  color: var(--text-primary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.header-sub {
  font-size: 11px;
  color: var(--text-tertiary);
  font-family: monospace;
  display: block;
  max-width: 100%;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.header-right {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-shrink: 0;
}

.status-badge {
  font-size: 11px;
  padding: 3px 8px;
  border-radius: 6px;
  font-weight: 600;
  /* 域名过长时由左侧 header-titles 收缩让位，徽章本体永不折行压扁 */
  white-space: nowrap;
  flex-shrink: 0;
}

.status-badge.online {
  background: rgba(16, 185, 129, 0.15);
  color: var(--accent-green);
  border: 1px solid rgba(16, 185, 129, 0.3);
}

.status-badge.closed {
  background: var(--surface-hover);
  color: var(--text-tertiary);
}

.btn-close {
  background: transparent;
  border: none;
  color: var(--text-tertiary);
  font-size: 16px;
  cursor: pointer;
  padding: 4px;
}

.btn-close:hover {
  color: var(--text-primary);
}

.drawer-body {
  flex: 1;
  padding: 20px;
  overflow-y: auto;
  overflow-x: hidden;
  display: flex;
  flex-direction: column;
  gap: 20px;
}

.semantic-box {
  padding: 14px 16px;
  border-radius: 12px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
}

.semantic-box.proxied { border-left: 4px solid var(--accent-cyan-vivid); }
.semantic-box.direct { border-left: 4px solid var(--accent-green); }
.semantic-box.blocked { border-left: 4px solid #f87171; }

.semantic-title-row {
  display: flex;
  align-items: center;
  gap: 10px;
  font-size: 14px;
  font-weight: 600;
  color: var(--text-primary);
  margin-bottom: 6px;
}

.box-icon-wrap {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 24px;
  height: 24px;
  border-radius: 6px;
  flex-shrink: 0;
}

.box-icon-wrap.proxied {
  background: color-mix(in srgb, var(--accent-cyan-vivid) 15%, transparent);
  color: var(--accent-cyan-vivid);
}

.box-icon-wrap.direct {
  background: rgba(16, 185, 129, 0.15);
  color: var(--accent-green);
}

.box-icon-wrap.blocked {
  background: rgba(239, 68, 68, 0.15);
  color: #f87171;
}

.box-desc {
  font-size: 12px;
  color: var(--text-secondary);
  line-height: 1.5;
  margin: 0 0 10px 0;
}

.box-badges {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
}

.box-badges .badge {
  font-size: 10px;
  padding: 2px 6px;
  background: var(--surface-raised);
  border-radius: 4px;
  color: var(--text-secondary);
}

.section-title {
  font-size: 13px;
  font-weight: 600;
  color: var(--text-primary);
  margin-bottom: 10px;
}

.chain-flow {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 10px 12px;
  background: var(--surface-inset);
  border: 1px solid var(--border-subtle);
  border-radius: 10px;
  overflow-x: auto;
  scrollbar-width: thin;
  scrollbar-color: var(--border-subtle) transparent;
}

.chain-flow::-webkit-scrollbar {
  height: 4px;
}

.chain-flow::-webkit-scrollbar-thumb {
  background: var(--border-subtle);
  border-radius: 2px;
}

.node-step {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 5px 9px;
  background: var(--surface-raised);
  border: 1px solid var(--border-subtle);
  border-radius: 8px;
  font-size: 11px;
  white-space: nowrap;
  max-width: 150px;
  flex-shrink: 0;
}

.node-step .step-name {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.node-step.highlight {
  background: color-mix(in srgb, var(--accent-cyan-vivid) 15%, transparent);
  border: 1px solid color-mix(in srgb, var(--accent-cyan-vivid) 35%, transparent);
  color: var(--accent-cyan-vivid);
  font-weight: 600;
}

.arrow-right {
  color: var(--text-tertiary);
  font-size: 10px;
  flex-shrink: 0;
}

.metadata-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 12px;
  min-width: 0;
}

.meta-item {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 8px 12px;
  background: var(--surface-inset);
  border: 1px solid var(--border-subtle);
  border-radius: 8px;
  position: relative;
  min-width: 0;
  overflow: hidden;
}

.egress-card {
  border-color: color-mix(in srgb, var(--accent-cyan-vivid) 35%, transparent);
  background: color-mix(in srgb, var(--accent-cyan-vivid) 6%, var(--surface-inset));
}

.egress-val-row {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.egress-name {
  font-weight: 600;
  color: var(--accent-cyan-vivid);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.egress-icon.proxied { color: var(--accent-cyan-vivid); }
.egress-icon.direct { color: var(--accent-green); }
.egress-icon.blocked { color: #f87171; }

.rule-hint {
  font-size: 10px;
  color: var(--text-tertiary);
  font-family: inherit;
  font-weight: normal;
}

.meta-item-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: 2px;
}

.btn-copy-action {
  background: transparent;
  border: 1px solid transparent;
  border-radius: 4px;
  padding: 2px 4px;
  cursor: pointer;
  color: var(--text-tertiary);
  display: flex;
  align-items: center;
  justify-content: center;
  transition: all 0.2s;
}

.btn-copy-action:hover {
  background: var(--surface-raised);
  border-color: var(--border-subtle);
  color: var(--accent-cyan-vivid);
}

.lan-meta-badge {
  display: inline-block;
  margin-left: 5px;
  padding: 0 5px;
  border-radius: 4px;
  font-size: 9.5px;
  font-weight: 600;
  color: #f59e0b;
  background: rgba(245, 158, 11, 0.14);
  border: 1px solid rgba(245, 158, 11, 0.3);
}

.meta-item.full-width {
  grid-column: span 2;
}

.meta-label {
  font-size: 10px;
  color: var(--text-tertiary);
}

.meta-val-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}

.meta-val {
  font-size: 12px;
  color: var(--text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.meta-val.mono {
  font-family: monospace;
}

.path-text {
  font-size: 11px;
  word-break: break-all;
  overflow-wrap: anywhere;
  white-space: normal;
  line-height: 1.45;
  user-select: text;
  color: var(--text-secondary);
}

.btn-copy {
  background: transparent;
  border: none;
  cursor: pointer;
  font-size: 11px;
  opacity: 0.6;
}

.btn-copy:hover {
  opacity: 1;
}

.text-cyan { color: var(--accent-cyan-vivid); }
.text-purple { color: var(--accent-purple); }

.quick-rule-popover {
  margin: 0 20px 14px 20px;
  padding: 14px;
  border-radius: 10px;
  border: 1px solid var(--border-normal);
  background: var(--surface-raised);
  animation: fadeIn 0.2s ease;
}

.popover-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  margin-bottom: 12px;
}

.popover-title {
  font-size: 12px;
  font-weight: 600;
  color: var(--accent-cyan-vivid);
}

.btn-close-sm {
  background: transparent;
  border: none;
  color: var(--text-tertiary);
  cursor: pointer;
}

.form-group-sm {
  margin-bottom: 8px;
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.form-group-sm label {
  font-size: 10px;
  color: var(--text-secondary);
}

.input-sm {
  padding: 6px 8px;
  border-radius: 6px;
  font-size: 11px;
  background: var(--surface-inset);
  border: 1px solid var(--border-subtle);
  color: var(--text-primary);
  outline: none;
}

.input-sm option {
  background-color: var(--bg-surface-elevated, #18181b);
  color: var(--text-primary);
}

.input-sm:focus {
  border-color: var(--accent-cyan-vivid);
}

.quick-domain-suggestion {
  margin-top: 4px;
}

.btn-domain-suggestion {
  background: var(--surface-inset);
  border: 1px dashed var(--accent-cyan-vivid);
  color: var(--accent-cyan-vivid);
  font-size: 10px;
  border-radius: 4px;
  padding: 3px 8px;
  cursor: pointer;
  text-align: left;
  transition: all 0.2s;
}

.btn-domain-suggestion:hover {
  background: var(--surface-raised);
}

.popover-footer {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 10px;
}

.btn-sm {
  padding: 5px 12px;
  border-radius: 6px;
  font-size: 11px;
  cursor: pointer;
  border: 1px solid transparent;
}

.btn-sm.cancel {
  background: transparent;
  border-color: var(--border-subtle);
  color: var(--text-secondary);
}

.btn-sm.submit {
  background: var(--accent-cyan-vivid);
  color: var(--text-on-cyan-grad);
  font-weight: 600;
}

.btn-sm.submit:disabled {
  opacity: 0.6;
  cursor: not-allowed;
}

.drawer-footer {
  padding: 14px 20px;
  border-top: 1px solid var(--border-normal);
  display: flex;
  gap: 10px;
}

.btn-footer-action {
  flex: 1;
  padding: 10px;
  font-size: 12px;
  font-weight: 600;
  border-radius: 8px;
  border: none;
  cursor: pointer;
  transition: all 0.2s;
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
}

.btn-footer-action.secondary {
  background: color-mix(in srgb, var(--accent-green) 18%, transparent);
  color: var(--accent-green);
  border: 1px solid color-mix(in srgb, var(--accent-green) 35%, transparent);
}

.btn-footer-action.secondary:hover {
  background: var(--accent-green);
  color: #fff;
}

.btn-footer-action.primary {
  background: color-mix(in srgb, var(--accent-cyan-vivid) 18%, transparent);
  color: var(--accent-cyan-vivid);
  border: 1px solid color-mix(in srgb, var(--accent-cyan-vivid) 35%, transparent);
}

.btn-footer-action.primary:hover {
  background: var(--accent-cyan-vivid);
  color: var(--text-on-cyan-grad);
}

.btn-footer-action.danger {
  background: color-mix(in srgb, var(--accent-red) 18%, transparent);
  color: var(--accent-red);
  border: 1px solid rgba(239, 68, 68, 0.35);
}

.btn-footer-action.danger:hover {
  background: var(--accent-red);
  color: var(--text-primary);
}
</style>
