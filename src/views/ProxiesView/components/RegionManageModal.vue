<script setup lang="ts">
import BaseIcon from "@/components/common/BaseIcon.vue";
/**
 * 自定义区域管理弹窗
 * 作者: TanXiang
 *
 * 包含：规则列表（含多选批量操作）、规则编辑/新增表单（匹配方式/内置区域/协议/解锁均支持多选模式）、
 * 已删除地区分组恢复（含多选批量恢复）
 */
import { useProxyStore } from "@/stores/proxy.store";
import { useRegionRules } from "../hooks/useRegionRules";
import { builtinRegionGroups, type BuiltinRegion } from "../utils/builtin-regions";
import { UNLOCK_SERVICE_META } from "@/stores/unlock.store";
import {
  COMMON_PROTOCOL_OPTIONS,
  MATCH_TYPE_OPTIONS,
  UNLOCK_STATUS_OPTIONS,
  getEffectiveMatchLogic,
  getEffectiveMatchTypes,
  getEffectiveUnlockServiceMode,
  getEffectiveUnlockServices,
  getEffectiveUnlockStatuses,
  matchTypeShortLabel,
} from "@/utils/custom-group-rule";
import type { GroupMatchType, MatchCombineLogic, UnlockServiceId, UnlockStatus } from "@/types";
import { ref, computed, watch } from "vue";
import SvgIcon from "@/components/common/SvgIcon.vue";
import { groupDisplayName } from "@/utils/region";

const props = defineProps<{
  visible: boolean;
  /** 被手动删除的地区分组 tag 列表（可恢复） */
  excludedGroups?: string[];
}>();

const emit = defineEmits<{
  close: [];
  "restore-region": [groupTag: string];
  "restore-regions": [groupTags: string[]];
}>();

const excluded = computed(() => props.excludedGroups ?? []);

const proxyStore = useProxyStore();
const {
  editingRule,
  isNewRule,
  addNewRule,
  editRule,
  cancelEdit,
  applyBuiltinRegion,
  batchCreateBuiltinRegions,
  saveRule,
  deleteRule,
  batchDeleteRules,
  batchSetRulesEnabled,
} = useRegionRules();

// ==================== 表单多选状态 ====================

/** 匹配方式是否处于多选模式 */
const matchTypeMultiMode = ref(false);
/** 内置区域快捷填充是否处于多选模式 */
const builtinMultiMode = ref(false);
/** 内置区域多选已选列表（按选择顺序保留） */
const selectedBuiltinRegions = ref<BuiltinRegion[]>([]);
/** 记录多选自动生成的区域名称，避免覆盖用户手动修改的名称 */
const lastAutoRegionName = ref("");
/** 快捷填充分洲：当前激活的洲 */
const activeContinent = ref(builtinRegionGroups[0]?.continent ?? "");

const activeContinentRegions = computed(() => {
  return builtinRegionGroups.find((g) => g.continent === activeContinent.value)?.regions ?? [];
});

/** 当前编辑规则生效的匹配方式列表 */
const effectiveMatchTypes = computed<GroupMatchType[]>(() => {
  if (!editingRule.value) return [];
  return getEffectiveMatchTypes(editingRule.value);
});

/** 当前编辑规则的多条件组合逻辑 */
const effectiveMatchLogic = computed<MatchCombineLogic>(() => {
  if (!editingRule.value) return "all";
  return getEffectiveMatchLogic(editingRule.value);
});

/** 当前编辑规则生效的解锁服务列表 */
const effectiveUnlockServices = computed<UnlockServiceId[]>(() => {
  return getEffectiveUnlockServices(editingRule.value?.unlock);
});

/** 当前编辑规则生效的解锁期望状态列表 */
const effectiveUnlockStatuses = computed<UnlockStatus[]>(() => {
  return getEffectiveUnlockStatuses(editingRule.value?.unlock);
});

/** 当前编辑规则的解锁多服务组合逻辑 */
const effectiveUnlockServiceMode = computed<MatchCombineLogic>(() => {
  return getEffectiveUnlockServiceMode(editingRule.value?.unlock);
});

/** 当前协议列表小写集合（用于高亮常用协议胶囊） */
const selectedProtocolSet = computed(() => {
  const list = editingRule.value?.protocols ?? [];
  return new Set(list.map((p) => p.trim().toLowerCase()).filter(Boolean));
});

/** 重置表单内部临时多选状态 */
function resetFormTempState() {
  builtinMultiMode.value = false;
  selectedBuiltinRegions.value = [];
  lastAutoRegionName.value = "";
  matchTypeMultiMode.value = editingRule.value
    ? getEffectiveMatchTypes(editingRule.value).length > 1
    : false;
}

// ==================== 匹配方式切换与多选 ====================

function toggleMatchTypeMultiMode() {
  if (!editingRule.value) return;
  if (matchTypeMultiMode.value) {
    // 切回单选：仅保留首项
    const first = effectiveMatchTypes.value[0] ?? "keyword";
    editingRule.value.match_types = [first];
    editingRule.value.match_type = first;
    matchTypeMultiMode.value = false;
  } else {
    matchTypeMultiMode.value = true;
  }
}

function handleSelectMatchType(type: GroupMatchType) {
  if (!editingRule.value) return;
  if (!matchTypeMultiMode.value) {
    editingRule.value.match_types = [type];
    editingRule.value.match_type = type;
    return;
  }
  const current = [...effectiveMatchTypes.value];
  const idx = current.indexOf(type);
  if (idx >= 0) {
    if (current.length <= 1) return; // 至少保留一项
    current.splice(idx, 1);
  } else {
    current.push(type);
  }
  editingRule.value.match_types = current;
  editingRule.value.match_type = current[0];
}

function setMatchLogic(logic: MatchCombineLogic) {
  if (!editingRule.value) return;
  editingRule.value.match_logic = logic;
}

// ==================== 内置区域快捷填充（单选 / 多选） ====================

function toggleBuiltinMultiMode() {
  builtinMultiMode.value = !builtinMultiMode.value;
  selectedBuiltinRegions.value = [];
  lastAutoRegionName.value = "";
}

function isBuiltinSelected(name: string): boolean {
  return selectedBuiltinRegions.value.some((r) => r.name === name);
}

/** 统计某个洲下已选内置区域数量（用于 tab 角标） */
function continentSelectedCount(continent: string): number {
  const group = builtinRegionGroups.find((g) => g.continent === continent);
  if (!group) return 0;
  const selectedNames = new Set(selectedBuiltinRegions.value.map((r) => r.name));
  return group.regions.filter((r) => selectedNames.has(r.name)).length;
}

/** 根据多选区域生成合并后的名称 */
function buildAutoRegionName(regions: BuiltinRegion[]): string {
  if (regions.length === 0) return "";
  if (regions.length <= 3) {
    return regions.map((r) => r.name).join("/");
  }
  return `${regions.slice(0, 3).map((r) => r.name).join("/")} 等${regions.length}地`;
}

/** 同步多选内置区域到当前编辑表单 */
function syncBuiltinSelectionToRule() {
  if (!editingRule.value) return;
  const regions = selectedBuiltinRegions.value;
  if (regions.length === 0) {
    editingRule.value.keywords = [];
    if (editingRule.value.name === lastAutoRegionName.value) {
      editingRule.value.name = "";
    }
    lastAutoRegionName.value = "";
    return;
  }
  const kwSet = new Set<string>();
  for (const r of regions) {
    for (const kw of r.keywords) {
      kwSet.add(kw);
    }
  }
  editingRule.value.keywords = Array.from(kwSet);

  const curTypes = getEffectiveMatchTypes(editingRule.value);
  if (!curTypes.includes("keyword")) {
    editingRule.value.match_types = ["keyword", ...curTypes];
    editingRule.value.match_type = editingRule.value.match_types[0];
  }

  const autoName = buildAutoRegionName(regions);
  if (
    !editingRule.value.name.trim() ||
    editingRule.value.name === lastAutoRegionName.value
  ) {
    editingRule.value.name = autoName;
    lastAutoRegionName.value = autoName;
  }
}

function handleClickBuiltinRegion(region: BuiltinRegion) {
  if (!builtinMultiMode.value) {
    applyBuiltinRegion(region);
    return;
  }
  const idx = selectedBuiltinRegions.value.findIndex((r) => r.name === region.name);
  if (idx >= 0) {
    selectedBuiltinRegions.value.splice(idx, 1);
  } else {
    selectedBuiltinRegions.value.push(region);
  }
  syncBuiltinSelectionToRule();
}

function clearBuiltinSelection() {
  selectedBuiltinRegions.value = [];
  syncBuiltinSelectionToRule();
}

async function handleBatchCreateBuiltin() {
  if (selectedBuiltinRegions.value.length < 2) return;
  await batchCreateBuiltinRegions(selectedBuiltinRegions.value);
  resetFormTempState();
}

// ==================== 协议多选胶囊 ====================

function toggleProtocolOption(proto: string) {
  if (!editingRule.value) return;
  const lower = proto.toLowerCase();
  const current = [...(editingRule.value.protocols ?? [])];
  const existsIdx = current.findIndex((p) => p.trim().toLowerCase() === lower);
  if (existsIdx >= 0) {
    current.splice(existsIdx, 1);
  } else {
    current.push(proto);
  }
  editingRule.value.protocols = current;
}

// ==================== 解锁服务 & 状态多选 ====================

function ensureUnlockObject() {
  if (!editingRule.value) return null;
  if (!editingRule.value.unlock) {
    editingRule.value.unlock = {
      service: "gemini",
      status: "yes",
      services: ["gemini"],
      statuses: ["yes"],
      service_mode: "all",
    };
  }
  return editingRule.value.unlock;
}

function toggleUnlockService(service: UnlockServiceId) {
  const unlock = ensureUnlockObject();
  if (!unlock) return;
  const current = [...getEffectiveUnlockServices(unlock)];
  const idx = current.indexOf(service);
  if (idx >= 0) {
    if (current.length <= 1) return; // 至少保留 1 项
    current.splice(idx, 1);
  } else {
    current.push(service);
  }
  unlock.services = current;
  unlock.service = current[0];
}

function toggleUnlockStatus(status: UnlockStatus) {
  const unlock = ensureUnlockObject();
  if (!unlock) return;
  const current = [...getEffectiveUnlockStatuses(unlock)];
  const idx = current.indexOf(status);
  if (idx >= 0) {
    if (current.length <= 1) return; // 至少保留 1 项
    current.splice(idx, 1);
  } else {
    current.push(status);
  }
  unlock.statuses = current;
  unlock.status = current[0];
}

function setUnlockServiceMode(mode: MatchCombineLogic) {
  const unlock = ensureUnlockObject();
  if (!unlock) return;
  unlock.service_mode = mode;
}

// ==================== 规则列表多选批量操作 ====================

const ruleListMultiMode = ref(false);
const selectedRuleIds = ref<Set<string>>(new Set());

const allRulesSelected = computed(() => {
  const total = proxyStore.customGroupRules.length;
  return total > 0 && selectedRuleIds.value.size === total;
});

function toggleRuleListMultiMode() {
  ruleListMultiMode.value = !ruleListMultiMode.value;
  selectedRuleIds.value = new Set();
}

function toggleRuleSelection(id: string) {
  const next = new Set(selectedRuleIds.value);
  if (next.has(id)) {
    next.delete(id);
  } else {
    next.add(id);
  }
  selectedRuleIds.value = next;
}

function toggleSelectAllRules() {
  if (allRulesSelected.value) {
    selectedRuleIds.value = new Set();
  } else {
    selectedRuleIds.value = new Set(proxyStore.customGroupRules.map((r) => r.id));
  }
}

async function handleBatchEnableRules(enabled: boolean) {
  const ids = Array.from(selectedRuleIds.value);
  if (ids.length === 0) return;
  await batchSetRulesEnabled(ids, enabled);
  selectedRuleIds.value = new Set();
}

async function handleBatchDeleteRules() {
  const ids = Array.from(selectedRuleIds.value);
  if (ids.length === 0) return;
  await batchDeleteRules(ids);
  selectedRuleIds.value = new Set();
  if (proxyStore.customGroupRules.length === 0) {
    ruleListMultiMode.value = false;
  }
}

// ==================== 已删除地区分组多选恢复 ====================

const excludedMultiMode = ref(false);
const selectedExcludedTags = ref<Set<string>>(new Set());

function toggleExcludedMultiMode() {
  excludedMultiMode.value = !excludedMultiMode.value;
  selectedExcludedTags.value = new Set();
}

function toggleExcludedSelection(tag: string) {
  const next = new Set(selectedExcludedTags.value);
  if (next.has(tag)) {
    next.delete(tag);
  } else {
    next.add(tag);
  }
  selectedExcludedTags.value = next;
}

function handleRestoreSelectedExcluded() {
  const tags = Array.from(selectedExcludedTags.value);
  if (tags.length === 0) return;
  emit("restore-regions", tags);
  selectedExcludedTags.value = new Set();
  excludedMultiMode.value = false;
}

function handleRestoreAllExcluded() {
  if (excluded.value.length === 0) return;
  emit("restore-regions", [...excluded.value]);
  selectedExcludedTags.value = new Set();
  excludedMultiMode.value = false;
}

// 监听弹窗或编辑态切换，自动重置临时多选状态
watch(editingRule, (rule) => {
  if (rule) {
    resetFormTempState();
  } else {
    builtinMultiMode.value = false;
    selectedBuiltinRegions.value = [];
    lastAutoRegionName.value = "";
  }
}, { immediate: true });

watch(() => props.visible, (v) => {
  if (!v) {
    ruleListMultiMode.value = false;
    selectedRuleIds.value = new Set();
    excludedMultiMode.value = false;
    selectedExcludedTags.value = new Set();
  }
});

watch(excluded, (list) => {
  if (list.length <= 1) {
    excludedMultiMode.value = false;
    selectedExcludedTags.value = new Set();
  }
});
</script>

<template>
  <Teleport to="body">
    <div v-if="visible" class="modal-backdrop">
      <div class="modal-card glass-effect region-modal">
        <h3><BaseIcon name="Globe" :size="16" /> 自定义区域管理</h3>

        <!-- 编辑/新增表单 -->
        <div v-if="editingRule" class="rule-edit-form">
          <div class="form-row">
            <label>区域名称</label>
            <input v-model="editingRule.name" type="text" class="form-input" placeholder="如: 欧洲" />
          </div>

          <!-- 匹配方式（支持单选 / 多选切换） -->
          <div class="form-row">
            <div class="label-row">
              <label>匹配方式</label>
              <button
                type="button"
                class="mode-toggle-btn"
                :class="{ active: matchTypeMultiMode }"
                @click="toggleMatchTypeMultiMode"
                title="开启后可同时组合多种匹配条件"
              >
                {{ matchTypeMultiMode ? "多选模式 · 开" : "多选模式" }}
              </button>
            </div>
            <div class="chip-group">
              <button
                v-for="opt in MATCH_TYPE_OPTIONS"
                :key="opt.value"
                type="button"
                class="choice-chip"
                :class="{ active: effectiveMatchTypes.includes(opt.value) }"
                @click="handleSelectMatchType(opt.value)"
              >
                {{ opt.label }}
              </button>
            </div>
            <div v-if="effectiveMatchTypes.length >= 2" class="logic-switch-row">
              <span class="logic-label">组合条件：</span>
              <button
                type="button"
                class="logic-btn"
                :class="{ active: effectiveMatchLogic === 'all' }"
                @click="setMatchLogic('all')"
              >
                同时满足 (AND)
              </button>
              <button
                type="button"
                class="logic-btn"
                :class="{ active: effectiveMatchLogic === 'any' }"
                @click="setMatchLogic('any')"
              >
                满足任一 (OR)
              </button>
            </div>
          </div>

          <div class="form-row">
            <label>分组类型</label>
            <select
              v-model="editingRule.group_type"
              class="form-input"
              @change="editingRule.group_type = ($event.target as HTMLSelectElement).value as any"
            >
              <option value="selector">Selector 手动选择（推荐，加入主选择器）</option>
              <option value="urltest">URLTest 自动优选（加入主选择器）</option>
              <option value="balance">Balance 负载均衡组（加入主选择器）</option>
              <option value="virtual">仅本地筛选视图（不进主选择器/内核）</option>
            </select>
            <span v-if="editingRule.group_type && editingRule.group_type !== 'virtual'" class="form-hint">
              将生成真实策略组 自定义-{{ editingRule.name || '…' }} 并重启内核，可在节点列表中直接切换
            </span>
          </div>

          <!-- 关键词匹配配置 -->
          <div v-if="effectiveMatchTypes.includes('keyword')" class="form-row">
            <label>关键词列表</label>
            <input
              :value="editingRule.keywords.join(', ')"
              @input="editingRule.keywords = ($event.target as HTMLInputElement).value.split(',').map(s => s.trim()).filter(Boolean)"
              type="text"
              class="form-input"
              placeholder="用逗号分隔，如: EU, Europe, 欧洲"
            />
          </div>

          <!-- 内置区域快捷填充（支持单选与跨洲多选） -->
          <div v-if="effectiveMatchTypes.includes('keyword')" class="builtin-regions">
            <div class="label-row">
              <span class="form-hint">快捷填充内置区域：</span>
              <div class="builtin-mode-actions">
                <button
                  v-if="builtinMultiMode && selectedBuiltinRegions.length > 0"
                  type="button"
                  class="mini-action-btn"
                  @click="clearBuiltinSelection"
                >
                  清空 ({{ selectedBuiltinRegions.length }})
                </button>
                <button
                  type="button"
                  class="mode-toggle-btn"
                  :class="{ active: builtinMultiMode }"
                  @click="toggleBuiltinMultiMode"
                >
                  {{ builtinMultiMode ? "多选地区 · 开" : "多选地区" }}
                </button>
              </div>
            </div>
            <div class="builtin-tabs">
              <button
                v-for="g in builtinRegionGroups"
                :key="g.continent"
                type="button"
                class="builtin-tab"
                :class="{ active: activeContinent === g.continent }"
                @click="activeContinent = g.continent"
              >
                {{ g.continent }}
                <span v-if="builtinMultiMode && continentSelectedCount(g.continent) > 0" class="tab-badge">
                  {{ continentSelectedCount(g.continent) }}
                </span>
              </button>
            </div>
            <div class="builtin-tags">
              <button
                v-for="region in activeContinentRegions"
                :key="region.name"
                type="button"
                class="builtin-tag"
                :class="{ selected: builtinMultiMode && isBuiltinSelected(region.name) }"
                @click="handleClickBuiltinRegion(region)"
              >
                {{ region.name }}
              </button>
            </div>
            <div v-if="builtinMultiMode && isNewRule && selectedBuiltinRegions.length >= 2" class="builtin-batch-bar">
              <span class="form-hint">
                当前将合并为 1 个分组；也可按所选地区分别创建
              </span>
              <button type="button" class="mini-primary-btn" @click="handleBatchCreateBuiltin">
                分别建组 ({{ selectedBuiltinRegions.length }})
              </button>
            </div>
          </div>

          <!-- 正则匹配配置 -->
          <div v-if="effectiveMatchTypes.includes('regex')" class="form-row">
            <label>正则表达式</label>
            <input v-model="editingRule.pattern" type="text" class="form-input" placeholder="如: ^(EU|Europe)" />
          </div>

          <!-- 协议匹配配置（常用协议多选胶囊 + 自定义输入） -->
          <div v-if="effectiveMatchTypes.includes('protocol')" class="form-row">
            <label>协议类型（可多选）</label>
            <div class="chip-group">
              <button
                v-for="proto in COMMON_PROTOCOL_OPTIONS"
                :key="proto"
                type="button"
                class="choice-chip mono"
                :class="{ active: selectedProtocolSet.has(proto) }"
                @click="toggleProtocolOption(proto)"
              >
                {{ proto }}
              </button>
            </div>
            <input
              :value="editingRule.protocols.join(', ')"
              @input="editingRule.protocols = ($event.target as HTMLInputElement).value.split(',').map(s => s.trim()).filter(Boolean)"
              type="text"
              class="form-input"
              placeholder="也可直接输入自定义协议，用逗号分隔，如: vmess, trojan"
            />
          </div>

          <!-- 解锁匹配配置（服务多选 + 期望状态多选） -->
          <div v-if="effectiveMatchTypes.includes('unlock')" class="form-row">
            <div class="label-row">
              <label>解锁检测服务（可多选）</label>
              <span class="select-count">已选 {{ effectiveUnlockServices.length }} 项</span>
            </div>
            <div class="chip-group">
              <button
                v-for="(meta, id) in UNLOCK_SERVICE_META"
                :key="id"
                type="button"
                class="choice-chip"
                :class="{ active: effectiveUnlockServices.includes(id as UnlockServiceId) }"
                @click="toggleUnlockService(id as UnlockServiceId)"
              >
                {{ meta.label }}
              </button>
            </div>
            <div v-if="effectiveUnlockServices.length >= 2" class="logic-switch-row">
              <span class="logic-label">多服务条件：</span>
              <button
                type="button"
                class="logic-btn"
                :class="{ active: effectiveUnlockServiceMode === 'all' }"
                @click="setUnlockServiceMode('all')"
              >
                全部满足 (AND)
              </button>
              <button
                type="button"
                class="logic-btn"
                :class="{ active: effectiveUnlockServiceMode === 'any' }"
                @click="setUnlockServiceMode('any')"
              >
                任一满足 (OR)
              </button>
            </div>

            <div class="label-row unlock-status-header">
              <label>期望状态（可多选）</label>
              <span class="select-count">已选 {{ effectiveUnlockStatuses.length }} 项</span>
            </div>
            <div class="chip-group">
              <button
                v-for="st in UNLOCK_STATUS_OPTIONS"
                :key="st.value"
                type="button"
                class="choice-chip"
                :class="{ active: effectiveUnlockStatuses.includes(st.value) }"
                @click="toggleUnlockStatus(st.value)"
              >
                {{ st.label }}
              </button>
            </div>
            <div class="form-hint unlock-hint">
              按节点最近一次解锁检测结果匹配；从未检测的节点不会命中任何状态。
            </div>
          </div>

          <div class="modal-actions">
            <button class="btn text" @click="cancelEdit">取消</button>
            <button class="btn primary" @click="saveRule">保存规则</button>
          </div>
        </div>

        <!-- 规则列表 -->
        <div v-else class="modal-body-area">
          <div v-if="proxyStore.customGroupRules.length === 0" class="empty-rules">
            暂无自定义区域规则，点击下方按钮添加
          </div>
          <template v-else>
            <!-- 列表顶部工具条：多选模式开关 -->
            <div class="list-toolbar">
              <span class="list-count">共 {{ proxyStore.customGroupRules.length }} 条规则</span>
              <button
                type="button"
                class="mode-toggle-btn"
                :class="{ active: ruleListMultiMode }"
                @click="toggleRuleListMultiMode"
              >
                {{ ruleListMultiMode ? "退出多选" : "多选管理" }}
              </button>
            </div>

            <!-- 批量操作栏 -->
            <div v-if="ruleListMultiMode" class="batch-action-bar">
              <button type="button" class="mini-action-btn" @click="toggleSelectAllRules">
                {{ allRulesSelected ? "取消全选" : "全选" }}
              </button>
              <span class="batch-selected-hint">已选 {{ selectedRuleIds.size }} 项</span>
              <div class="batch-action-btns">
                <button
                  type="button"
                  class="mini-action-btn"
                  :disabled="selectedRuleIds.size === 0"
                  @click="handleBatchEnableRules(true)"
                >
                  启用
                </button>
                <button
                  type="button"
                  class="mini-action-btn"
                  :disabled="selectedRuleIds.size === 0"
                  @click="handleBatchEnableRules(false)"
                >
                  禁用
                </button>
                <button
                  type="button"
                  class="mini-action-btn danger"
                  :disabled="selectedRuleIds.size === 0"
                  @click="handleBatchDeleteRules"
                >
                  删除
                </button>
              </div>
            </div>

            <div class="rules-list">
              <div
                v-for="rule in proxyStore.customGroupRules"
                :key="rule.id"
                class="rule-item"
                :class="{
                  selectable: ruleListMultiMode,
                  selected: ruleListMultiMode && selectedRuleIds.has(rule.id),
                }"
                @click="ruleListMultiMode ? toggleRuleSelection(rule.id) : undefined"
              >
                <div class="rule-info">
                  <input
                    v-if="ruleListMultiMode"
                    type="checkbox"
                    class="rule-checkbox"
                    :checked="selectedRuleIds.has(rule.id)"
                    @click.stop
                    @change="toggleRuleSelection(rule.id)"
                  />
                  <span class="rule-name">{{ rule.name }}</span>
                  <div class="rule-type-badges">
                    <span
                      v-for="mt in getEffectiveMatchTypes(rule)"
                      :key="mt"
                      class="rule-type"
                    >
                      {{ matchTypeShortLabel(mt) }}
                    </span>
                    <span
                      v-if="getEffectiveMatchTypes(rule).length >= 2"
                      class="rule-logic-badge"
                    >
                      {{ getEffectiveMatchLogic(rule) === "any" ? "OR" : "AND" }}
                    </span>
                  </div>
                  <span class="rule-enabled" :class="{ disabled: !rule.enabled }">
                    {{ rule.enabled ? "启用" : "禁用" }}
                  </span>
                </div>
                <div v-if="!ruleListMultiMode" class="rule-actions">
                  <button class="btn-icon" @click="editRule(rule)" title="编辑">
                    <SvgIcon name="edit" :size="12" />
                  </button>
                  <button class="btn-icon btn-delete-icon" @click="deleteRule(rule.id)" title="删除">
                    <SvgIcon name="trash" :size="12" />
                  </button>
                </div>
              </div>
            </div>
          </template>

          <!-- 已删除的地区分组（侧栏删除的，可单条或批量恢复） -->
          <div v-if="excluded.length > 0" class="excluded-section">
            <div class="label-row">
              <div class="excluded-title">已删除的地区分组（{{ excluded.length }}）</div>
              <div v-if="excluded.length > 1" class="builtin-mode-actions">
                <button
                  type="button"
                  class="mini-action-btn"
                  @click="handleRestoreAllExcluded"
                >
                  全部恢复
                </button>
                <button
                  type="button"
                  class="mode-toggle-btn"
                  :class="{ active: excludedMultiMode }"
                  @click="toggleExcludedMultiMode"
                >
                  {{ excludedMultiMode ? "取消多选" : "多选" }}
                </button>
              </div>
            </div>
            <div v-if="excludedMultiMode" class="batch-action-bar">
              <span class="batch-selected-hint">已选 {{ selectedExcludedTags.size }} 个分组</span>
              <button
                type="button"
                class="mini-primary-btn"
                :disabled="selectedExcludedTags.size === 0"
                @click="handleRestoreSelectedExcluded"
              >
                恢复已选 ({{ selectedExcludedTags.size }})
              </button>
            </div>
            <div class="excluded-list">
              <div
                v-for="tag in excluded"
                :key="tag"
                class="excluded-item"
                :class="{
                  selectable: excludedMultiMode,
                  selected: excludedMultiMode && selectedExcludedTags.has(tag),
                }"
                @click="excludedMultiMode ? toggleExcludedSelection(tag) : undefined"
              >
                <div class="excluded-left">
                  <input
                    v-if="excludedMultiMode"
                    type="checkbox"
                    class="rule-checkbox"
                    :checked="selectedExcludedTags.has(tag)"
                    @click.stop
                    @change="toggleExcludedSelection(tag)"
                  />
                  <span class="excluded-name" :title="tag">{{ groupDisplayName(tag) }}</span>
                </div>
                <button
                  v-if="!excludedMultiMode"
                  class="btn-restore"
                  @click="emit('restore-region', tag)"
                  title="恢复生成该地区分组"
                >
                  恢复
                </button>
              </div>
            </div>
          </div>

          <div class="modal-actions">
            <button class="btn text" @click="emit('close')">关闭</button>
            <button class="btn primary" @click="addNewRule">
              <SvgIcon name="plus" :size="12" class="icon-gap" />
              新增区域
            </button>
          </div>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.region-modal {
  width: 520px;
  max-height: 82vh;
  overflow: hidden;
}

h3 {
  font-size: var(--text-md);
  font-weight: var(--weight-bold);
  flex-shrink: 0;
}

.rule-edit-form,
.modal-body-area {
  flex: 1 1 auto;
  min-height: 0;
  overflow-y: auto;
}

.empty-rules {
  text-align: center;
  color: var(--text-tertiary);
  font-size: var(--text-sm);
  padding: var(--space-5) 0;
}

.label-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-2);
}

.select-count {
  font-size: 11px;
  color: var(--text-tertiary);
}

.mode-toggle-btn {
  padding: 2px 8px;
  font-size: 11px;
  border-radius: var(--radius-full);
  border: 1px solid var(--border-normal);
  background: transparent;
  color: var(--text-tertiary);
  cursor: pointer;
  transition: all var(--duration-fast) var(--ease-out);
}

.mode-toggle-btn:hover {
  color: var(--text-primary);
  border-color: var(--accent-blue);
}

.mode-toggle-btn.active {
  background: var(--accent-blue-glow);
  border-color: var(--accent-blue);
  color: var(--accent-blue);
  font-weight: var(--weight-semibold);
}

.chip-group {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.choice-chip {
  padding: 4px 10px;
  background: var(--layer-2);
  border: 1px solid var(--border-normal);
  border-radius: var(--radius-full);
  color: var(--text-secondary);
  font-size: var(--text-xs);
  cursor: pointer;
  transition: all var(--duration-fast) var(--ease-out);
}

.choice-chip.mono {
  font-family: var(--font-mono);
}

.choice-chip:hover {
  border-color: var(--accent-blue);
  color: var(--text-primary);
}

.choice-chip.active {
  background: var(--accent-blue-glow);
  border-color: var(--accent-blue);
  color: var(--accent-blue);
  font-weight: var(--weight-semibold);
}

.logic-switch-row {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-top: 2px;
}

.logic-label {
  font-size: 11px;
  color: var(--text-tertiary);
}

.logic-btn {
  padding: 2px 8px;
  font-size: 11px;
  border-radius: var(--radius-xs);
  border: 1px solid var(--border-subtle);
  background: var(--layer-2);
  color: var(--text-secondary);
  cursor: pointer;
  transition: all var(--duration-fast) var(--ease-out);
}

.logic-btn.active {
  background: var(--accent-blue-glow);
  border-color: var(--accent-blue);
  color: var(--accent-blue);
  font-weight: var(--weight-semibold);
}

.list-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-bottom: var(--space-2);
}

.list-count {
  font-size: var(--text-xs);
  color: var(--text-tertiary);
}

.batch-action-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-2);
  padding: 6px var(--space-3);
  margin-bottom: var(--space-2);
  background: var(--layer-2);
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-sm);
}

.batch-selected-hint {
  font-size: var(--text-xs);
  color: var(--text-secondary);
  margin-right: auto;
}

.batch-action-btns {
  display: flex;
  align-items: center;
  gap: 6px;
}

.mini-action-btn {
  padding: 3px 8px;
  font-size: 11px;
  border-radius: var(--radius-xs);
  border: 1px solid var(--border-normal);
  background: var(--surface-raised);
  color: var(--text-secondary);
  cursor: pointer;
  transition: all var(--duration-fast) var(--ease-out);
}

.mini-action-btn:hover:not(:disabled) {
  border-color: var(--accent-blue);
  color: var(--accent-blue);
}

.mini-action-btn.danger:hover:not(:disabled) {
  border-color: var(--accent-red);
  color: var(--accent-red);
}

.mini-action-btn:disabled,
.mini-primary-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.mini-primary-btn {
  padding: 3px 10px;
  font-size: 11px;
  font-weight: var(--weight-semibold);
  border-radius: var(--radius-xs);
  border: 1px solid var(--accent-blue);
  background: var(--accent-blue-glow);
  color: var(--accent-blue);
  cursor: pointer;
  transition: all var(--duration-fast) var(--ease-out);
}

.rules-list {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}

.rule-item {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 10px var(--space-4);
  background: var(--layer-2);
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-md);
  transition: border-color var(--duration-fast) var(--ease-out), background var(--duration-fast) var(--ease-out);
}

.rule-item.selectable,
.excluded-item.selectable {
  cursor: pointer;
}

.rule-item.selected,
.excluded-item.selected {
  border-color: var(--accent-blue);
  background: var(--accent-blue-glow);
}

.rule-info {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  flex: 1;
  min-width: 0;
  flex-wrap: wrap;
}

.rule-checkbox {
  width: 14px;
  height: 14px;
  accent-color: var(--accent-blue);
  cursor: pointer;
  flex-shrink: 0;
}

.rule-name {
  font-size: var(--text-sm);
  font-weight: var(--weight-semibold);
  color: var(--text-primary);
}

.rule-type-badges {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-wrap: wrap;
}

.rule-type {
  font-size: var(--text-xs);
  padding: 1px var(--space-2);
  background: var(--surface-raised);
  border-radius: var(--radius-xs);
  color: var(--text-tertiary);
  font-family: var(--font-mono);
}

.rule-logic-badge {
  font-size: 10px;
  padding: 1px 5px;
  border-radius: var(--radius-xs);
  background: var(--accent-blue-glow);
  color: var(--accent-blue);
  font-family: var(--font-mono);
  font-weight: var(--weight-semibold);
}

.rule-enabled {
  font-size: var(--text-xs);
  color: var(--accent-green);
}

.rule-enabled.disabled {
  color: var(--text-tertiary);
}

.rule-actions {
  display: flex;
  gap: var(--space-2);
}

.btn-icon {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 26px;
  height: 26px;
  background: transparent;
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-xs);
  color: var(--text-tertiary);
  cursor: pointer;
  transition: all var(--duration-fast) var(--ease-out);
}

.btn-icon:hover {
  color: var(--text-primary);
  border-color: var(--border-normal);
}

.btn-delete-icon:hover {
  color: var(--accent-red);
  border-color: var(--accent-red);
}

.builtin-regions {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
}

.builtin-mode-actions {
  display: flex;
  align-items: center;
  gap: 6px;
}

.builtin-tabs {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-1);
}

.builtin-tab {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 3px 10px;
  background: transparent;
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-full);
  color: var(--text-tertiary);
  font-size: 11px;
  cursor: pointer;
  transition: all var(--duration-fast) var(--ease-out);
}

.builtin-tab.active {
  background: var(--accent-blue-glow);
  border-color: var(--accent-blue);
  color: var(--accent-blue);
  font-weight: var(--weight-semibold);
}

.tab-badge {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 14px;
  height: 14px;
  padding: 0 4px;
  border-radius: var(--radius-full);
  background: var(--accent-blue);
  color: #fff;
  font-size: 10px;
  line-height: 1;
}

.builtin-batch-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-2);
  padding: 6px var(--space-3);
  border-radius: var(--radius-sm);
  background: var(--layer-2);
  border: 1px dashed var(--border-normal);
}

.rule-edit-form {
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.modal-actions {
  flex-shrink: 0;
  display: flex;
  justify-content: flex-end;
  align-items: center;
  gap: 10px;
  padding-top: 14px;
  border-top: 1px solid var(--border-subtle);
  margin-top: var(--space-2);
}

.excluded-section {
  display: flex;
  flex-direction: column;
  gap: var(--space-2);
  padding-top: var(--space-3);
  margin-top: var(--space-3);
  border-top: 1px dashed var(--border-subtle);
}

.excluded-title {
  font-size: var(--text-xs);
  font-weight: var(--weight-semibold);
  color: var(--text-tertiary);
}

.excluded-list {
  display: flex;
  flex-direction: column;
  gap: var(--space-1);
}

.excluded-item {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 6px var(--space-3);
  background: var(--layer-2);
  border: 1px dashed var(--border-subtle);
  border-radius: var(--radius-sm);
}

.excluded-left {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  min-width: 0;
  flex: 1;
}

.excluded-name {
  font-size: var(--text-xs);
  color: var(--text-secondary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.btn-restore {
  flex-shrink: 0;
  padding: 3px 10px;
  font-size: var(--text-xs);
  border-radius: var(--radius-xs);
  border: 1px solid var(--border-normal);
  background: var(--surface-raised);
  color: var(--accent-blue);
  cursor: pointer;
  transition: all var(--duration-fast) var(--ease-out);
}

.btn-restore:hover {
  border-color: var(--accent-blue);
  background: var(--accent-blue-glow);
}

.rule-edit-form .form-row {
  gap: 6px;
}

.unlock-status-header {
  margin-top: var(--space-2);
}

.unlock-hint {
  font-size: 11px;
  color: var(--text-tertiary);
  line-height: 1.5;
}

.builtin-tags {
  display: flex;
  flex-wrap: wrap;
  gap: var(--space-2);
}

.builtin-tag {
  padding: var(--space-1) var(--space-3);
  background: var(--layer-2);
  border: 1px solid var(--border-normal);
  border-radius: var(--radius-full);
  color: var(--text-secondary);
  font-size: var(--text-xs);
  cursor: pointer;
  transition: all var(--duration-fast) var(--ease-out);
}

.builtin-tag:hover {
  background: var(--accent-blue-glow);
  border-color: var(--accent-blue);
  color: var(--accent-blue);
}

.builtin-tag.selected {
  background: var(--accent-blue-glow);
  border-color: var(--accent-blue);
  color: var(--accent-blue);
  font-weight: var(--weight-semibold);
}

.icon-gap {
  margin-right: 4px;
}
</style>
