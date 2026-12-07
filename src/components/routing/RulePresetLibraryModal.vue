<template>
  <div v-if="visible" class="preset-modal-overlay" @click.self="$emit('close')">
    <div class="preset-modal-card glass-effect">
      <!-- 头部 -->
      <div class="preset-modal-header">
        <div class="header-title-group">
          <BaseIcon name="Layers" :size="16" class="header-icon" />
          <div>
            <h3>常用规则组预设库</h3>
            <p class="header-sub">选择目标出站策略或自定义节点组后，可一键添加或载入编辑微调</p>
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
            placeholder="搜索预设名称、域名或描述（如 github、gemini、netflix）..."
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

      <!-- 分类筛选胶囊 -->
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
            :class="{ added: existingRuleNames.has(preset.name) }"
          >
            <div class="preset-card-top">
              <div class="preset-name-row">
                <span class="preset-name">{{ preset.label }}</span>
                <span class="preset-count-badge">{{ preset.payloads.length }} 项</span>
              </div>
              <span v-if="existingRuleNames.has(preset.name)" class="preset-added-badge">
                <BaseIcon name="Check" :size="10" /> 已添加
              </span>
            </div>

            <p class="preset-desc">{{ preset.description }}</p>

            <div class="preset-domains-preview">
              <span
                v-for="domain in preset.payloads.slice(0, 4)"
                :key="domain"
                class="domain-chip"
              >
                {{ domain }}
              </span>
              <span v-if="preset.payloads.length > 4" class="domain-more">
                +{{ preset.payloads.length - 4 }}
              </span>
            </div>

            <div class="preset-card-actions">
              <button
                type="button"
                class="btn-preset-edit"
                title="带入规则编辑器中继续调整域名"
                @click="$emit('load-to-editor', { preset, outboundTag: targetOutbound })"
              >
                <BaseIcon name="Edit2" :size="12" /> 载入编辑
              </button>
              <button
                type="button"
                class="btn-preset-add"
                title="直接添加到自定义分流规则并热重载"
                @click="$emit('quick-add', { preset, outboundTag: targetOutbound })"
              >
                <BaseIcon name="Plus" :size="12" /> 一键添加
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { ref, computed } from "vue";
import BaseIcon from "@/components/common/BaseIcon.vue";
import OutboundSelector from "./OutboundSelector.vue";
import {
  CUSTOM_RULE_PRESETS,
  CUSTOM_RULE_PRESET_CATEGORIES,
  type CustomRulePreset,
  type CustomRulePresetCategory,
} from "@/utils/custom-rule-payload";

defineProps<{
  visible: boolean;
  existingRuleNames: Set<string>;
}>();

defineEmits<{
  (e: "close"): void;
  (e: "quick-add", payload: { preset: CustomRulePreset; outboundTag: string }): void;
  (e: "load-to-editor", payload: { preset: CustomRulePreset; outboundTag: string }): void;
}>();

const searchQuery = ref("");
const activeCategory = ref<"all" | CustomRulePresetCategory>("all");
const targetOutbound = ref("proxy");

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
        p.label.toLowerCase().includes(q) ||
        p.name.toLowerCase().includes(q) ||
        p.description.toLowerCase().includes(q) ||
        p.payloads.some((d) => d.toLowerCase().includes(q))
    );
  }
  return list;
});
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
</style>
