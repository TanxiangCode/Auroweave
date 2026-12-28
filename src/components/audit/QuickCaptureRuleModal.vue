<template>
  <div v-if="record" class="capture-overlay" @click.self="$emit('close')">
    <div class="capture-modal glass-effect">
      <div class="capture-header">
        <div class="header-title">
          <BaseIcon name="BookmarkPlus" :size="16" class="accent-icon" />
          <div>
            <h3>一键收录域名到分流规则</h3>
            <p class="header-sub">{{ record.domain }}</p>
          </div>
        </div>
        <button type="button" class="btn-close" title="关闭" @click="$emit('close')">
          <BaseIcon name="X" :size="15" />
        </button>
      </div>

      <div class="capture-body">
        <!-- 1. 选择收录粒度：完整域名 vs 主域名后缀 -->
        <div class="section-block">
          <label class="section-label">收录域名粒度</label>
          <div class="granularity-row">
            <button
              type="button"
              class="granularity-btn"
              :class="{ active: domainScope === 'exact' }"
              @click="domainScope = 'exact'"
            >
              <span class="g-title">当前域名（精准）</span>
              <span class="g-val mono">{{ exactDomain }}</span>
            </button>
            <button
              v-if="parentDomain && parentDomain !== exactDomain"
              type="button"
              class="granularity-btn"
              :class="{ active: domainScope === 'parent' }"
              @click="domainScope = 'parent'"
            >
              <span class="g-title">主域名后缀（泛匹配）</span>
              <span class="g-val mono">{{ parentDomain }}</span>
            </button>
          </div>
        </div>

        <!-- 2. 模式切换：追加到已有规则组 vs 新建规则 -->
        <div class="mode-tabs">
          <button
            type="button"
            class="mode-tab"
            :class="{ active: captureMode === 'append' }"
            @click="captureMode = 'append'"
          >
            追加到已有规则组 ({{ domainRuleGroups.length }})
          </button>
          <button
            type="button"
            class="mode-tab"
            :class="{ active: captureMode === 'create' }"
            @click="captureMode = 'create'"
          >
            新建分流规则
          </button>
        </div>

        <!-- 模式 A：追加到已有规则组 -->
        <div v-if="captureMode === 'append'" class="append-section">
          <div v-if="loadingRules" class="empty-hint">正在加载已有规则组...</div>
          <div v-else-if="domainRuleGroups.length === 0" class="empty-hint">
            当前暂无可追加的域名规则组，请切换到「新建分流规则」。
          </div>
          <template v-else>
            <div class="search-wrap">
              <BaseIcon name="Search" :size="13" class="search-icon" />
              <input
                v-model="groupSearch"
                type="text"
                class="search-input"
                placeholder="筛选已有规则组名称、域名或出站..."
              />
            </div>

            <div class="group-list">
              <button
                v-for="rule in filteredGroups"
                :key="rule.id"
                type="button"
                class="group-item"
                :class="{
                  selected: selectedRuleId === rule.id,
                  already: isAlreadyInRule(rule),
                }"
                @click="selectedRuleId = rule.id"
              >
                <div class="group-item-main">
                  <span class="group-name">{{ getCustomRuleDisplayTitle(rule) }}</span>
                  <span class="group-meta">
                    {{ rule.rule_type === "domain" ? "精准" : "后缀" }} ·
                    {{ parseCustomRulePayloads(rule.rule_type, rule.payload).length }} 项
                  </span>
                </div>
                <div class="group-item-right">
                  <span v-if="isAlreadyInRule(rule)" class="already-tag">已包含</span>
                  <span class="outbound-tag">{{ groupDisplayName(rule.outbound_tag) }}</span>
                </div>
              </button>
            </div>
          </template>
        </div>

        <!-- 模式 B：新建分流规则 -->
        <div v-else class="create-section">
          <div class="form-row">
            <label class="section-label">规则名称（选填）</label>
            <input
              v-model="newRuleName"
              type="text"
              class="text-input"
              placeholder="例如：工作常用域名"
            />
          </div>
          <div class="form-row">
            <label class="section-label">匹配类型</label>
            <div class="inline-radios">
              <label class="radio-pill" :class="{ active: newRuleType === 'domain_suffix' }">
                <input v-model="newRuleType" type="radio" value="domain_suffix" />
                <span>后缀通配 (domain_suffix)</span>
              </label>
              <label class="radio-pill" :class="{ active: newRuleType === 'domain' }">
                <input v-model="newRuleType" type="radio" value="domain" />
                <span>完整域名 (domain)</span>
              </label>
            </div>
          </div>
          <div class="form-row">
            <label class="section-label">目标出站策略 / 节点</label>
            <OutboundSelector
              :model-value="newOutboundTag"
              @change="val => (newOutboundTag = val)"
            />
          </div>
        </div>
      </div>

      <div class="capture-footer">
        <button type="button" class="btn-cancel" @click="$emit('close')">取消</button>
        <button
          type="button"
          class="btn-confirm"
          :disabled="saving || !canSubmit"
          @click="handleSubmit"
        >
          {{ saving ? "保存并重载中..." : captureMode === "append" ? "确认收录并生效" : "创建规则并生效" }}
        </button>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { ref, computed, watch } from "vue";
import BaseIcon from "@/components/common/BaseIcon.vue";
import OutboundSelector from "@/components/routing/OutboundSelector.vue";
import {
  getCustomRules,
  addCustomRule,
  extractParentDomain,
  type CustomRuleItem,
} from "@/api/ipc/routing";
import {
  parseCustomRulePayloads,
  getCustomRuleDisplayTitle,
} from "@/utils/custom-rule-payload";
import { groupDisplayName } from "@/utils/region";
import { useToast } from "@/composables/useToast";
import type { SemanticAuditRecord } from "@/utils/semantic-translator";

const props = defineProps<{
  record: SemanticAuditRecord | null;
}>();

const emit = defineEmits<{
  (e: "close"): void;
  (e: "captured"): void;
}>();

const toast = useToast();
const loadingRules = ref(false);
const saving = ref(false);
const rules = ref<CustomRuleItem[]>([]);
const domainScope = ref<"exact" | "parent">("exact");
const parentDomain = ref("");
const captureMode = ref<"append" | "create">("append");
const groupSearch = ref("");
const selectedRuleId = ref<string>("");

const newRuleName = ref("");
const newRuleType = ref<"domain_suffix" | "domain">("domain_suffix");
const newOutboundTag = ref("proxy");

const exactDomain = computed(() => (props.record?.domain || "").trim().toLowerCase());

const targetDomain = computed(() =>
  domainScope.value === "parent" && parentDomain.value
    ? parentDomain.value
    : exactDomain.value
);

/** 仅允许追加到域名类规则组（domain_suffix / domain） */
const domainRuleGroups = computed(() =>
  rules.value.filter(
    (r) => r.rule_type === "domain_suffix" || r.rule_type === "domain"
  )
);

const filteredGroups = computed(() => {
  const q = groupSearch.value.trim().toLowerCase();
  if (!q) return domainRuleGroups.value;
  return domainRuleGroups.value.filter(
    (r) =>
      (r.name && r.name.toLowerCase().includes(q)) ||
      r.payload.toLowerCase().includes(q) ||
      r.outbound_tag.toLowerCase().includes(q)
  );
});

function isAlreadyInRule(rule: CustomRuleItem): boolean {
  const target = targetDomain.value;
  if (!target) return false;
  const items = parseCustomRulePayloads(rule.rule_type, rule.payload).map((s) =>
    s.toLowerCase()
  );
  return items.includes(target);
}

const selectedRule = computed(() =>
  domainRuleGroups.value.find((r) => r.id === selectedRuleId.value) || null
);

const canSubmit = computed(() => {
  if (!targetDomain.value) return false;
  if (captureMode.value === "append") {
    return !!selectedRule.value && !isAlreadyInRule(selectedRule.value);
  }
  return !!newOutboundTag.value.trim();
});

watch(
  () => props.record,
  async (rec) => {
    if (!rec) return;
    domainScope.value = "exact";
    parentDomain.value = "";
    groupSearch.value = "";
    selectedRuleId.value = "";
    newRuleName.value = "";
    newRuleType.value = "domain_suffix";
    newOutboundTag.value = "proxy";

    loadingRules.value = true;
    try {
      const [rulesRes, parentRes] = await Promise.all([
        getCustomRules(),
        extractParentDomain(rec.domain),
      ]);
      if (rulesRes.success && rulesRes.data) {
        rules.value = rulesRes.data;
        const firstGroup = rulesRes.data.find(
          (r) => r.rule_type === "domain_suffix" || r.rule_type === "domain"
        );
        if (firstGroup) {
          captureMode.value = "append";
          selectedRuleId.value = firstGroup.id;
        } else {
          captureMode.value = "create";
        }
      } else {
        rules.value = [];
        captureMode.value = "create";
      }
      if (parentRes.success && parentRes.data) {
        const extracted = parentRes.data.trim().toLowerCase();
        if (extracted && extracted !== exactDomain.value) {
          parentDomain.value = extracted;
        }
      }
    } finally {
      loadingRules.value = false;
    }
  },
  { immediate: true }
);

async function handleSubmit() {
  if (!canSubmit.value || saving.value) return;
  saving.value = true;
  try {
    const domain = targetDomain.value;
    if (captureMode.value === "append" && selectedRule.value) {
      const rule = selectedRule.value;
      const existingItems = parseCustomRulePayloads(rule.rule_type, rule.payload);
      if (existingItems.some((item) => item.toLowerCase() === domain)) {
        toast.info("域名已在规则组中", `${domain} 无需重复收录`);
        emit("close");
        return;
      }
      const updated: CustomRuleItem = {
        ...rule,
        payload: [...existingItems, domain].join("\n"),
      };
      const res = await addCustomRule(updated);
      if (res.success) {
        toast.success(
          "域名已收录并生效",
          `[${domain}] 已追加至 ${getCustomRuleDisplayTitle(updated)}`
        );
        emit("captured");
        emit("close");
      } else {
        toast.error("收录失败", res.error || "保存规则异常");
      }
    } else {
      const created: CustomRuleItem = {
        id: Date.now().toString(36) + Math.random().toString(36).slice(2, 6),
        name: newRuleName.value.trim() || domain,
        rule_type: newRuleType.value,
        payload: domain,
        outbound_tag: newOutboundTag.value,
        enabled: true,
        description: "从安全审计一键收录",
      };
      const res = await addCustomRule(created);
      if (res.success) {
        toast.success(
          "分流规则已创建",
          `[${domain}] → ${groupDisplayName(created.outbound_tag)}`
        );
        emit("captured");
        emit("close");
      } else {
        toast.error("创建规则失败", res.error || "保存规则异常");
      }
    }
  } finally {
    saving.value = false;
  }
}
</script>

<style scoped>
.capture-overlay {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.65);
  backdrop-filter: blur(8px);
  z-index: 9500;
  display: flex;
  align-items: center;
  justify-content: center;
}

.capture-modal {
  width: 520px;
  max-width: 92vw;
  max-height: 84vh;
  display: flex;
  flex-direction: column;
  background: var(--surface-deep);
  border: 1px solid var(--border-normal);
  border-radius: 14px;
  box-shadow: 0 22px 52px rgba(0, 0, 0, 0.68);
  overflow: hidden;
}

.capture-header {
  padding: 14px 18px;
  display: flex;
  justify-content: space-between;
  align-items: center;
  border-bottom: 1px solid var(--border-normal);
}

.header-title {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 0;
}

.accent-icon {
  color: var(--accent-primary, #38bdf8);
  flex-shrink: 0;
}

.capture-header h3 {
  margin: 0;
  font-size: 14px;
  font-weight: 600;
  color: var(--text-primary);
}

.header-sub {
  margin: 2px 0 0;
  font-size: 11.5px;
  color: var(--text-tertiary);
  font-family: var(--font-mono, monospace);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-width: 380px;
}

.btn-close {
  border: none;
  background: transparent;
  color: var(--text-secondary);
  cursor: pointer;
  padding: 4px;
  border-radius: 6px;
}

.btn-close:hover {
  background: var(--surface-hover);
  color: var(--text-primary);
}

.capture-body {
  padding: 14px 18px;
  display: flex;
  flex-direction: column;
  gap: 12px;
  overflow-y: auto;
}

.section-label {
  display: block;
  font-size: 12px;
  font-weight: 500;
  color: var(--text-secondary);
  margin-bottom: 6px;
}

.granularity-row {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(190px, 1fr));
  gap: 8px;
}

.granularity-btn {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 3px;
  padding: 8px 10px;
  border-radius: 8px;
  border: 1px solid var(--border-normal);
  background: var(--surface-inset);
  cursor: pointer;
  text-align: left;
  transition: all 0.15s ease;
}

.granularity-btn.active {
  border-color: var(--accent-primary, #38bdf8);
  background: rgba(56, 189, 248, 0.1);
}

.g-title {
  font-size: 11px;
  color: var(--text-tertiary);
}

.g-val {
  font-size: 12.5px;
  color: var(--text-primary);
  word-break: break-all;
}

.mono {
  font-family: var(--font-mono, monospace);
}

.mode-tabs {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 6px;
  padding: 3px;
  background: var(--surface-inset);
  border-radius: 9px;
}

.mode-tab {
  padding: 6px 10px;
  border: none;
  border-radius: 7px;
  background: transparent;
  color: var(--text-secondary);
  font-size: 12px;
  cursor: pointer;
  transition: all 0.15s ease;
}

.mode-tab.active {
  background: var(--surface-raised);
  color: var(--text-primary);
  font-weight: 600;
}

.search-wrap {
  position: relative;
  margin-bottom: 8px;
}

.search-icon {
  position: absolute;
  left: 10px;
  top: 50%;
  transform: translateY(-50%);
  color: var(--text-tertiary);
}

.search-input,
.text-input {
  width: 100%;
  box-sizing: border-box;
  padding: 7px 10px;
  border-radius: 8px;
  border: 1px solid var(--border-normal);
  background: var(--surface-inset);
  color: var(--text-primary);
  font-size: 12.5px;
}

.search-input {
  padding-left: 30px;
}

.group-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
  max-height: 210px;
  overflow-y: auto;
}

.group-item {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 8px;
  padding: 8px 10px;
  border-radius: 8px;
  border: 1px solid var(--border-normal);
  background: var(--surface-inset);
  cursor: pointer;
  text-align: left;
  transition: all 0.15s ease;
}

.group-item:hover {
  border-color: var(--border-strong);
}

.group-item.selected {
  border-color: var(--accent-primary, #38bdf8);
  background: rgba(56, 189, 248, 0.1);
}

.group-item.already {
  opacity: 0.65;
}

.group-item-main {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.group-name {
  font-size: 12.5px;
  font-weight: 500;
  color: var(--text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.group-meta {
  font-size: 11px;
  color: var(--text-tertiary);
}

.group-item-right {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}

.already-tag {
  font-size: 10.5px;
  padding: 2px 6px;
  border-radius: 99px;
  background: rgba(34, 197, 94, 0.15);
  color: #4ade80;
}

.outbound-tag {
  font-size: 11px;
  padding: 2px 7px;
  border-radius: 6px;
  background: var(--surface-raised);
  color: var(--text-secondary);
}

.create-section {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.inline-radios {
  display: flex;
  gap: 8px;
}

.radio-pill {
  flex: 1;
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 7px 10px;
  border-radius: 8px;
  border: 1px solid var(--border-normal);
  background: var(--surface-inset);
  font-size: 12px;
  color: var(--text-secondary);
  cursor: pointer;
}

.radio-pill.active {
  border-color: var(--accent-primary, #38bdf8);
  color: var(--text-primary);
}

.empty-hint {
  padding: 20px 12px;
  text-align: center;
  font-size: 12.5px;
  color: var(--text-tertiary);
}

.capture-footer {
  padding: 12px 18px;
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  border-top: 1px solid var(--border-normal);
}

.btn-cancel,
.btn-confirm {
  padding: 7px 14px;
  border-radius: 8px;
  font-size: 12.5px;
  cursor: pointer;
  border: 1px solid var(--border-normal);
}

.btn-cancel {
  background: transparent;
  color: var(--text-secondary);
}

.btn-confirm {
  background: var(--accent-primary, #38bdf8);
  border-color: transparent;
  color: #09111a;
  font-weight: 600;
}

.btn-confirm:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}
</style>
