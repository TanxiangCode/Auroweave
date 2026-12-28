<template>
  <div v-if="visible" class="preset-modal-overlay" @click.self="$emit('close')">
    <div class="preset-modal-card glass-effect">
      <!-- 头部 -->
      <div class="preset-modal-header">
        <div class="header-title-group">
          <BaseIcon name="Layers" :size="16" class="header-icon" />
          <div>
            <h3>预置规则集库 (SRS)</h3>
            <p class="header-sub">安装包内置最新预置规则集（离线可用），联网后每 24 小时自动同步云端更新</p>
          </div>
        </div>
        <button class="btn-close" title="关闭" @click="$emit('close')">
          <BaseIcon name="X" :size="15" />
        </button>
      </div>

      <!-- 搜索 + 目标出站绑定控制行 -->
      <div class="preset-controls-row">
        <div class="preset-search-box">
          <BaseIcon name="Search" :size="14" class="search-icon" />
          <input
            v-model="searchQuery"
            type="text"
            placeholder="搜索规则集名称、标识或描述（如 github、gemini、netflix）..."
          />
          <button v-if="searchQuery" class="btn-clear-input" @click="searchQuery = ''">
            <BaseIcon name="X" :size="12" />
          </button>
        </div>

        <div class="target-outbound-wrap">
          <span class="target-label">目标出站</span>
          <OutboundSelector
            :model-value="targetOutbound"
            @change="val => (targetOutbound = val)"
          />
        </div>
      </div>

      <!-- 分类筛选胶囊 + 当前列表全选 -->
      <div class="category-capsules">
        <button
          v-for="cat in CUSTOM_RULE_PRESET_CATEGORIES"
          :key="cat.id"
          type="button"
          class="cat-capsule"
          :class="{ active: activeCategory === cat.id }"
          @click="activeCategory = cat.id"
        >
          {{ cat.label }} ({{ countByCategory(cat.id) }})
        </button>
        <button
          type="button"
          class="cat-select-all"
          :disabled="selectablePresets.length === 0"
          @click="toggleSelectAll"
        >
          {{ allSelected ? "取消全选" : "全选当前列表" }}
        </button>
      </div>

      <!-- 预设卡片网格 -->
      <div class="preset-grid-wrap">
        <div v-if="filteredPresets.length === 0" class="preset-empty">
          未找到匹配的预设规则组
        </div>

        <div v-else class="preset-grid">
          <div
            v-for="preset in filteredPresets"
            :key="preset.id"
            class="preset-card"
            :class="{ added: addedMap.get(preset.id), selected: selection.has(preset.id) }"
          >
            <div class="preset-card-top">
              <div class="preset-name-row">
                <button
                  type="button"
                  class="preset-select-btn"
                  :class="{ checked: selection.has(preset.id) }"
                  :disabled="addedMap.get(preset.id)"
                  :title="addedMap.get(preset.id) ? '该规则组已在列表中' : selection.has(preset.id) ? '取消选择' : '选择该规则组'"
                  @click="toggleSelect(preset)"
                >
                  <BaseIcon :name="selection.has(preset.id) ? 'Check' : 'Square'" :size="13" />
                </button>
                <span class="preset-name">{{ preset.label }}</span>
                <span class="preset-count-badge">{{ preset.item_count }} 项</span>
              </div>
              <span v-if="addedMap.get(preset.id)" class="preset-added-badge">
                <BaseIcon name="Check" :size="10" /> 已添加
              </span>
            </div>

            <p class="preset-desc">{{ preset.description }}</p>

            <div class="preset-domains-preview">
              <span class="domain-chip">{{ preset.id }}.srs</span>
              <span class="domain-chip">{{ preset.source_rule_type === 'ip_cidr' ? 'IP 网段集' : '域名规则集' }}</span>
              <span class="domain-chip">24h 自动更新</span>
            </div>

            <div class="preset-card-actions">
              <button
                type="button"
                class="btn-preset-add"
                :disabled="addedMap.get(preset.id) || isBusy(preset.id)"
                :title="addedMap.get(preset.id) ? '该规则集已添加，可直接在列表中调整出站或顺序' : '添加此预置 SRS 规则集并立即生效（自动更新）'"
                @click="$emit('quick-add', { preset, outboundTag: targetOutbound })"
              >
                <BaseIcon name="Plus" :size="12" />
                {{ isBusy(preset.id) ? "添加中..." : addedMap.get(preset.id) ? "已添加" : "一键添加" }}
              </button>
            </div>
          </div>
        </div>
      </div>

      <!-- 批量选择操作条 -->
      <div v-if="selectedPresets.length > 0" class="preset-bulk-bar">
        <span class="bulk-info">
          已选 <strong>{{ selectedPresets.length }}</strong> 个规则集，共
          {{ selectedPresets.reduce((sum, p) => sum + p.item_count, 0) }} 项规则 → {{ targetOutbound }}
        </span>
        <div class="bulk-actions">
          <button type="button" class="btn-bulk-clear" @click="clearSelection">清空选择</button>
          <button
            type="button"
            class="btn-bulk-add"
            :disabled="isBusy('bulk')"
            @click="handleBulkAdd"
          >
            <BaseIcon name="Plus" :size="12" />
            {{ isBusy("bulk") ? "添加中..." : `批量添加 ${selectedPresets.length} 组` }}
          </button>
        </div>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { ref, computed, watch } from "vue";
import BaseIcon from "@/components/common/BaseIcon.vue";
import OutboundSelector from "./OutboundSelector.vue";
import {
  CUSTOM_RULE_PRESETS,
  CUSTOM_RULE_PRESET_CATEGORIES,
  isPresetAdded,
  type CustomRulePreset,
  type CustomRulePresetCategory,
  type ExistingCustomRuleLike,
} from "@/utils/custom-rule-payload";

const props = defineProps<{
  visible: boolean;
  existingRules: ExistingCustomRuleLike[];
  busyKeys?: Set<string>;
}>();

const emit = defineEmits<{
  (e: "close"): void;
  (e: "quick-add", payload: { preset: CustomRulePreset; outboundTag: string }): void;
  (e: "bulk-add", payload: { presets: CustomRulePreset[]; outboundTag: string }): void;
}>();

const searchQuery = ref("");
const activeCategory = ref<"all" | CustomRulePresetCategory>("all");
const targetOutbound = ref("proxy");
const selection = ref<Set<string>>(new Set());

watch(
  () => props.visible,
  (open) => {
    if (!open) {
      selection.value = new Set();
    }
  }
);

const addedMap = computed(() => {
  const map = new Map<string, boolean>();
  for (const preset of CUSTOM_RULE_PRESETS) {
    map.set(preset.id, isPresetAdded(preset, props.existingRules));
  }
  return map;
});

function isBusy(key: string): boolean {
  return props.busyKeys?.has(key) ?? false;
}

function countByCategory(catId: "all" | CustomRulePresetCategory): number {
  if (catId === "all") return CUSTOM_RULE_PRESETS.length;
  return CUSTOM_RULE_PRESETS.filter((p) => p.category === catId).length;
}

const filteredPresets = computed(() => {
  let list = CUSTOM_RULE_PRESETS;
  if (activeCategory.value !== "all") {
    list = list.filter((p) => p.category === activeCategory.value);
  }
  const q = searchQuery.value.trim().toLowerCase();
  if (q) {
    list = list.filter(
      (p) =>
        p.id.toLowerCase().includes(q) ||
        p.label.toLowerCase().includes(q) ||
        p.name.toLowerCase().includes(q) ||
        p.description.toLowerCase().includes(q)
    );
  }
  return list;
});

/** 当前列表中可勾选的预设（排除已添加项） */
const selectablePresets = computed(() =>
  filteredPresets.value.filter((p) => !addedMap.value.get(p.id))
);

const allSelected = computed(
  () =>
    selectablePresets.value.length > 0 &&
    selectablePresets.value.every((p) => selection.value.has(p.id))
);

const selectedPresets = computed(() =>
  CUSTOM_RULE_PRESETS.filter((p) => selection.value.has(p.id) && !addedMap.value.get(p.id))
);

function toggleSelect(preset: CustomRulePreset) {
  if (addedMap.value.get(preset.id)) return;
  const next = new Set(selection.value);
  if (next.has(preset.id)) next.delete(preset.id);
  else next.add(preset.id);
  selection.value = next;
}

function toggleSelectAll() {
  const next = new Set(selection.value);
  if (allSelected.value) {
    for (const p of selectablePresets.value) next.delete(p.id);
  } else {
    for (const p of selectablePresets.value) next.add(p.id);
  }
  selection.value = next;
}

function clearSelection() {
  selection.value = new Set();
}

function handleBulkAdd() {
  if (selectedPresets.value.length === 0) return;
  emit("bulk-add", {
    presets: selectedPresets.value,
    outboundTag: targetOutbound.value,
  });
}
</script>

<style scoped>
.preset-modal-overlay {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.7);
  backdrop-filter: blur(10px);
  z-index: 10000;
  display: flex;
  align-items: center;
  justify-content: center;
}

.preset-modal-card {
  width: 760px;
  max-width: 92vw;
  max-height: 86vh;
  display: flex;
  flex-direction: column;
  background: var(--surface-deep);
  border: 1px solid var(--border-normal);
  border-radius: 14px;
  box-shadow: 0 24px 56px rgba(0, 0, 0, 0.72);
  overflow: hidden;
  animation: presetPopIn 0.2s cubic-bezier(0.4, 0, 0.2, 1);
}

@keyframes presetPopIn {
  from { opacity: 0; transform: scale(0.96); }
  to { opacity: 1; transform: scale(1); }
}

.preset-modal-header {
  padding: 16px 20px;
  display: flex;
  justify-content: space-between;
  align-items: center;
  border-bottom: 1px solid var(--border-normal);
  flex-shrink: 0;
}

.header-title-group {
  display: flex;
  align-items: center;
  gap: 10px;
}

.header-icon {
  color: var(--accent-cyan-vivid);
}

.preset-modal-header h3 {
  margin: 0;
  font-size: 15px;
  font-weight: 700;
  color: var(--text-primary);
}

.header-sub {
  margin: 2px 0 0;
  font-size: 11.5px;
  color: var(--text-tertiary);
}

.btn-close {
  background: transparent;
  border: none;
  color: var(--text-tertiary);
  cursor: pointer;
  padding: 4px;
  border-radius: 6px;
}

.btn-close:hover {
  color: var(--text-primary);
  background: var(--surface-raised);
}

.preset-controls-row {
  padding: 12px 20px 8px;
  display: flex;
  align-items: center;
  gap: 12px;
  flex-wrap: wrap;
  flex-shrink: 0;
}

.preset-search-box {
  flex: 1;
  min-width: 220px;
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 6px 11px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  border-radius: 8px;
}

.preset-search-box:focus-within {
  border-color: color-mix(in srgb, var(--accent-cyan-vivid) 45%, transparent);
}

.search-icon {
  color: var(--text-tertiary);
  flex-shrink: 0;
}

.preset-search-box input {
  flex: 1;
  background: transparent;
  border: none;
  outline: none;
  color: var(--text-primary);
  font-size: 12px;
}

.btn-clear-input {
  background: transparent;
  border: none;
  color: var(--text-tertiary);
  cursor: pointer;
  display: inline-flex;
  align-items: center;
}

.target-outbound-wrap {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}

.target-label {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-secondary);
  white-space: nowrap;
}

.category-capsules {
  padding: 4px 20px 10px;
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
  border-bottom: 1px solid var(--border-subtle);
  flex-shrink: 0;
}

.cat-capsule {
  padding: 4px 10px;
  border-radius: 999px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  color: var(--text-secondary);
  font-size: 11px;
  cursor: pointer;
  transition: all 0.15s;
}

.cat-capsule:hover {
  background: var(--surface-hover);
  color: var(--text-primary);
}

.cat-capsule.active {
  background: color-mix(in srgb, var(--accent-cyan-vivid) 14%, transparent);
  border-color: var(--accent-cyan-vivid);
  color: var(--accent-cyan-vivid);
  font-weight: 600;
}

.preset-grid-wrap {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 14px 20px 20px;
}

.preset-empty {
  text-align: center;
  padding: 48px 16px;
  font-size: 13px;
  color: var(--text-tertiary);
}

.preset-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 12px;
}

@media (max-width: 640px) {
  .preset-grid {
    grid-template-columns: 1fr;
  }
}

.preset-card {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 12px 14px;
  border-radius: 10px;
  background: var(--surface-inset);
  border: 1px solid var(--border-subtle);
  transition: border-color 0.15s, background 0.15s;
}

.preset-card:hover {
  background: var(--surface-hover);
  border-color: var(--border-strong);
}

.preset-card.added {
  border-color: rgba(16, 185, 129, 0.35);
}

.preset-card-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.preset-name-row {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.preset-name {
  font-size: 13px;
  font-weight: 700;
  color: var(--text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.preset-count-badge {
  font-size: 10px;
  font-weight: 600;
  padding: 1px 6px;
  border-radius: 999px;
  color: var(--accent-cyan-vivid);
  background: color-mix(in srgb, var(--accent-cyan-vivid) 12%, transparent);
  border: 1px solid color-mix(in srgb, var(--accent-cyan-vivid) 26%, transparent);
  flex-shrink: 0;
}

.preset-added-badge {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  font-size: 10px;
  font-weight: 600;
  padding: 1px 6px;
  border-radius: 4px;
  color: var(--accent-green);
  background: rgba(16, 185, 129, 0.12);
  border: 1px solid rgba(16, 185, 129, 0.25);
  flex-shrink: 0;
}

.preset-desc {
  margin: 0;
  font-size: 11.5px;
  color: var(--text-tertiary);
  line-height: 1.4;
}

.preset-domains-preview {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px;
}

.domain-chip {
  font-size: 10.5px;
  font-family: monospace;
  padding: 1px 6px;
  border-radius: 4px;
  background: var(--surface-raised);
  border: 1px solid var(--border-subtle);
  color: var(--text-secondary);
}

.domain-more {
  font-size: 10.5px;
  color: var(--text-tertiary);
  padding: 0 4px;
}

.preset-card-actions {
  margin-top: auto;
  padding-top: 4px;
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 8px;
}

.btn-preset-edit,
.btn-preset-add {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 5px 10px;
  border-radius: 6px;
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
  transition: all 0.15s;
}

.btn-preset-edit {
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  color: var(--text-secondary);
}

.btn-preset-edit:hover {
  color: var(--text-primary);
  border-color: var(--border-strong);
}

.btn-preset-add {
  background: color-mix(in srgb, var(--accent-cyan-vivid) 16%, transparent);
  border: 1px solid color-mix(in srgb, var(--accent-cyan-vivid) 35%, transparent);
  color: var(--accent-cyan-vivid);
}

.btn-preset-add:hover {
  background: var(--accent-cyan-vivid);
  color: var(--text-on-cyan-grad);
}

.cat-select-all {
  margin-left: auto;
  padding: 4px 10px;
  border-radius: 999px;
  background: transparent;
  border: 1px dashed var(--border-normal);
  color: var(--text-tertiary);
  font-size: 11px;
  cursor: pointer;
  transition: all 0.15s;
}

.cat-select-all:hover:not(:disabled) {
  color: var(--accent-cyan-vivid);
  border-color: var(--accent-cyan-vivid);
}

.cat-select-all:disabled {
  opacity: 0.4;
  cursor: not-allowed;
}

.preset-select-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 2px;
  background: transparent;
  border: none;
  color: var(--text-tertiary);
  cursor: pointer;
  border-radius: 4px;
  flex-shrink: 0;
}

.preset-select-btn:hover:not(:disabled) {
  color: var(--accent-cyan-vivid);
  background: var(--surface-raised);
}

.preset-select-btn.checked {
  color: var(--accent-cyan-vivid);
}

.preset-select-btn:disabled {
  opacity: 0.35;
  cursor: not-allowed;
}

.preset-card.selected {
  border-color: var(--accent-cyan-vivid);
  background: color-mix(in srgb, var(--accent-cyan-vivid) 6%, var(--surface-inset));
}

.domain-more-btn {
  font-size: 10.5px;
  color: var(--accent-cyan-vivid);
  background: transparent;
  border: none;
  padding: 0 4px;
  cursor: pointer;
}

.domain-more-btn:hover {
  text-decoration: underline;
}

.preset-overlap-warn {
  display: flex;
  align-items: flex-start;
  gap: 5px;
  padding: 5px 8px;
  border-radius: 6px;
  font-size: 10.5px;
  line-height: 1.4;
  color: var(--status-warning, #fbbf24);
  background: color-mix(in srgb, var(--status-warning, #fbbf24) 9%, transparent);
  border: 1px solid color-mix(in srgb, var(--status-warning, #fbbf24) 22%, transparent);
}

.preset-overlap-warn .lucide-icon,
.preset-overlap-warn svg {
  flex-shrink: 0;
  margin-top: 1px;
}

.preset-bulk-bar {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 10px 20px;
  border-top: 1px solid var(--border-normal);
  background: var(--surface-deep);
}

.bulk-info {
  font-size: 12px;
  color: var(--text-secondary);
}

.bulk-info strong {
  color: var(--accent-cyan-vivid);
}

.bulk-actions {
  display: flex;
  align-items: center;
  gap: 8px;
}

.btn-bulk-clear {
  padding: 5px 10px;
  border-radius: 6px;
  background: transparent;
  border: 1px solid var(--border-normal);
  color: var(--text-secondary);
  font-size: 11.5px;
  cursor: pointer;
}

.btn-bulk-clear:hover {
  color: var(--text-primary);
  border-color: var(--border-strong);
}

.btn-bulk-add {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 5px 12px;
  border-radius: 6px;
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
  background: var(--accent-cyan-vivid);
  border: 1px solid var(--accent-cyan-vivid);
  color: var(--text-on-cyan-grad);
}

.btn-bulk-add:disabled,
.btn-preset-add:disabled,
.btn-preset-edit:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.btn-preset-add:disabled:hover {
  background: color-mix(in srgb, var(--accent-cyan-vivid) 16%, transparent);
  color: var(--accent-cyan-vivid);
}
.srs-mode-toggle {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 5px 10px;
  border-radius: 8px;
  border: 1px solid var(--border-normal);
  background: var(--surface-inset);
  color: var(--text-secondary);
  font-size: 12px;
  white-space: nowrap;
  cursor: pointer;
  user-select: none;
}

.srs-mode-toggle:hover {
  border-color: var(--accent-primary, #38bdf8);
  color: var(--text-primary);
}

.srs-mode-toggle input {
  accent-color: var(--accent-primary, #38bdf8);
  cursor: pointer;
}
</style>
