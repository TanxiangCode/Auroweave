<template>
  <div class="custom-rules-container">
    <!-- 头部操作与检索栏（双行清晰布局：第一行搜索+动作按钮组，第二行类型胶囊+计数） -->
    <div class="rules-toolbar">
      <div class="toolbar-row-primary">
        <!-- 搜索框 -->
        <div class="search-box">
          <BaseIcon name="Search" :size="14" class="search-icon" />
          <input
            v-model="searchQuery"
            type="text"
            placeholder="搜索组名、域名、后缀、关键字、IP 或备注..."
          />
          <button v-if="searchQuery" class="btn-clear" @click="searchQuery = ''">
            <BaseIcon name="X" :size="14" />
          </button>
        </div>

        <!-- 预设库 / 导入 / 导出 / 新增规则按钮组 -->
        <div class="toolbar-actions">
          <button
            class="btn-toolbar-preset"
            title="从常用规则组预设库一键添加（GitHub、Gemini、流媒体等）"
            @click="showPresetModal = true"
          >
            <BaseIcon name="Layers" :size="14" /> 预设库
          </button>
          <button
            class="btn-toolbar-secondary"
            title="从 JSON 文件导入分流规则（与现有规则合并去重）"
            @click="handleImport"
          >
            <BaseIcon name="Download" :size="14" /> 导入
          </button>
          <button
            class="btn-toolbar-secondary"
            title="导出全部分流规则为 JSON 文件"
            @click="handleExport"
          >
            <BaseIcon name="Share2" :size="14" /> 导出
          </button>
          <button class="btn-add-rule primary" @click="openAddModal">
            <span class="btn-add-content"><BaseIcon name="Plus" :size="15" /> 添加分流规则</span>
          </button>
        </div>
      </div>

      <div class="toolbar-row-filters">
        <!-- 类型胶囊筛选 -->
        <div class="type-capsules">
          <button
            class="capsule"
            :class="{ active: typeFilter === 'all' }"
            @click="typeFilter = 'all'"
          >
            全部 ({{ rules.length }})
          </button>
          <button
            class="capsule group_rule"
            :class="{ active: typeFilter === 'group' }"
            @click="typeFilter = 'group'"
            title="筛选包含多个匹配项的规则组"
          >
            规则组 ({{ groupRuleCount }})
          </button>
          <button
            class="capsule domain_suffix"
            :class="{ active: typeFilter === 'domain_suffix' }"
            @click="typeFilter = 'domain_suffix'"
          >
            后缀通配 ({{ countByType('domain_suffix') }})
          </button>
          <button
            class="capsule domain"
            :class="{ active: typeFilter === 'domain' }"
            @click="typeFilter = 'domain'"
          >
            精准域名 ({{ countByType('domain') }})
          </button>
          <button
            class="capsule domain_keyword"
            :class="{ active: typeFilter === 'domain_keyword' }"
            @click="typeFilter = 'domain_keyword'"
          >
            关键字 ({{ countByType('domain_keyword') }})
          </button>
          <button
            class="capsule ip_cidr"
            :class="{ active: typeFilter === 'ip_cidr' }"
            @click="typeFilter = 'ip_cidr'"
          >
            IP 网段 ({{ countByType('ip_cidr') }})
          </button>
          <button
            class="capsule rule_set"
            :class="{ active: typeFilter === 'rule_set' }"
            @click="typeFilter = 'rule_set'"
            title="订阅云端 .srs 二进制规则集，每 24 小时自动更新"
          >
            云端规则集 ({{ countByType('rule_set') }})
          </button>
        </div>

        <span class="filter-count-hint" title="规则自上而下逐条匹配，越靠前优先级越高">
          共 {{ filteredRules.length }} 条 · 按列表顺序匹配，靠前优先
        </span>
      </div>
    </div>

    <!-- 导入文件选择（隐藏 input） -->
    <input
      ref="importFileInput"
      type="file"
      accept=".json,application/json"
      style="display: none"
      @change="onImportFileSelected"
    />

    <!-- 规则列表 -->
    <div class="rules-body">
      <div v-if="loading && rules.length === 0" class="state-box glass-effect">
        <span class="spinner"></span>
        <p>正在读取自定义分流策略...</p>
      </div>

      <div v-else-if="filteredRules.length === 0" class="state-box glass-effect">
        <span class="empty-icon"></span>
        <p>{{ rules.length === 0 ? '暂无自定义域名/IP 分流规则，点击上方「添加分流规则」开始配置' : '未找到匹配的规则条目' }}</p>
      </div>

      <div v-else class="rules-list">
        <div
          v-for="rule in filteredRules"
          :key="rule.id"
          class="rule-card glass-effect"
          :class="{ disabled: !rule.enabled }"
        >
          <!-- 左侧：类型标识与匹配表达式（兼容单条与多条目规则组） -->
          <div class="rule-left">
            <span class="type-badge" :class="rule.rule_type">
              {{ getTypeLabel(rule.rule_type) }}
            </span>
            <div class="rule-details">
              <div class="rule-title-row">
                <span class="payload-text" :title="getRuleItems(rule).join(', ')">
                  {{ getCustomRuleDisplayTitle(rule) }}
                </span>
                <span v-if="getRuleItems(rule).length > 1" class="group-count-badge">
                  {{ getRuleItems(rule).length }} 项
                </span>
              </div>
              <!-- 多条目规则组展示标签预览与展开开关；单条且有组名时补充展示表达式 -->
              <div v-if="getRuleItems(rule).length > 1" class="group-items-preview">
                <span
                  v-for="item in getVisibleItems(rule)"
                  :key="item"
                  class="payload-chip"
                >
                  {{ item }}
                </span>
                <button
                  v-if="getRuleItems(rule).length > 3"
                  class="btn-expand-items"
                  @click.stop="toggleExpandRule(rule.id)"
                >
                  {{ expandedRuleIds.has(rule.id) ? '收起' : `+${getRuleItems(rule).length - 3} 展开` }}
                </button>
              </div>
              <span v-else-if="rule.name && rule.name.trim()" class="single-sub-payload">
                {{ getRuleItems(rule)[0] || rule.payload }}
              </span>
              <span v-if="rule.description" class="desc-text">{{ rule.description }}</span>
            </div>
          </div>

          <!-- 中间：分流流向 -->
          <div class="rule-arrow">
            <span class="arrow-line"></span>
            <span class="arrow-head">→</span>
          </div>

          <!-- 右侧：出站绑定器与操作 -->
          <div class="rule-right">
            <OutboundSelector
              :model-value="rule.outbound_tag"
              @change="val => handleOutboundChange(rule, val)"
            />

            <!-- 启停开关 -->
            <label class="switch-wrap" :title="rule.enabled ? '已启用（点击禁用）' : '已禁用（点击启用）'">
              <input
                type="checkbox"
                class="switch"
                :checked="rule.enabled"
                @change="toggleRuleEnabled(rule)"
              />
            </label>

            <!-- 上移 / 下移（调整匹配优先级） -->
            <button
              class="btn-reorder"
              :disabled="!canReorder || rules.findIndex(r => r.id === rule.id) <= 0"
              :title="canReorder ? '上移（提高匹配优先级）' : '清除搜索与筛选后可调整顺序'"
              @click="moveRule(rule, -1)"
            >
              <BaseIcon name="ChevronUp" :size="14" />
            </button>
            <button
              class="btn-reorder"
              :disabled="!canReorder || rules.findIndex(r => r.id === rule.id) >= rules.length - 1"
              :title="canReorder ? '下移（降低匹配优先级）' : '清除搜索与筛选后可调整顺序'"
              @click="moveRule(rule, 1)"
            >
              <BaseIcon name="ChevronDown" :size="14" />
            </button>

            <!-- 编辑按钮 -->
            <button
              class="btn-edit"
              title="编辑此条规则"
              @click="openEditModal(rule)"
            >
              <BaseIcon name="Edit2" :size="14" />
            </button>

            <!-- 删除按钮 -->
            <button
              class="btn-delete"
              title="删除此条规则"
              @click="handleDeleteRule(rule.id)"
            >
              <BaseIcon name="Trash2" :size="14" />
            </button>
          </div>
        </div>
      </div>
    </div>

    <!-- 添加/编辑规则模态弹窗 -->
    <div v-if="showModal" class="modal-overlay">
      <div class="modal-card glass-effect">
        <div class="modal-header">
          <h3>{{ isEditing ? '编辑分流规则' : '添加自定义分流规则' }}</h3>
          <button class="btn-close" @click="showModal = false"><BaseIcon name="X" :size="14" /></button>
        </div>

        <div class="modal-body">
          <!-- 规则/域名组名称 -->
          <div class="form-group">
            <label class="form-label">规则名称 / 域名组名 (选填)</label>
            <input
              v-model="formRule.name"
              type="text"
              class="form-input"
              placeholder="例如：GitHub 域名组、Gemini 全家桶（多域名时建议填写）"
            />
          </div>

          <!-- 规则类型选择 -->
          <div class="form-group">
            <label class="form-label">匹配模式类型</label>
            <div class="type-selector-grid">
              <label
                class="type-radio-btn"
                :class="{ active: formRule.rule_type === 'domain_suffix' }"
              >
                <input v-model="formRule.rule_type" type="radio" value="domain_suffix" />
                <span class="radio-title">域名后缀通配</span>
                <span class="radio-sub">例如 .github.com, cn</span>
              </label>

              <label
                class="type-radio-btn"
                :class="{ active: formRule.rule_type === 'domain' }"
              >
                <input v-model="formRule.rule_type" type="radio" value="domain" />
                <span class="radio-title">完整域名精准匹配</span>
                <span class="radio-sub">例如 chatgpt.com</span>
              </label>

              <label
                class="type-radio-btn"
                :class="{ active: formRule.rule_type === 'domain_keyword' }"
              >
                <input v-model="formRule.rule_type" type="radio" value="domain_keyword" />
                <span class="radio-title">域名关键字匹配</span>
                <span class="radio-sub">例如 openai, twitter</span>
              </label>

              <label
                class="type-radio-btn"
                :class="{ active: formRule.rule_type === 'ip_cidr' }"
              >
                <input v-model="formRule.rule_type" type="radio" value="ip_cidr" />
                <span class="radio-title">IP / CIDR 网段</span>
                <span class="radio-sub">例如 1.1.1.1/32</span>
              </label>

              <label
                class="type-radio-btn"
                :class="{ active: formRule.rule_type === 'rule_set' }"
              >
                <input v-model="formRule.rule_type" type="radio" value="rule_set" />
                <span class="radio-title">云端规则集 (SRS)</span>
                <span class="radio-sub">自动更新，如 gemini 或 .srs 链接</span>
              </label>
            </div>
          </div>

          <!-- 匹配表达式输入（支持单条或多行/逗号分隔批量录入） -->
          <div class="form-group">
            <div class="label-with-counter">
              <label class="form-label">匹配内容 (Payload，支持每行一个或逗号分隔多个)</label>
              <span v-if="parsedFormCount > 0" class="payload-counter">
                已识别 {{ parsedFormCount }} 项
              </span>
            </div>
            <textarea
              v-model="formRule.payload"
              rows="5"
              class="form-input form-textarea mono"
              :placeholder="getMultiPlaceholder(formRule.rule_type)"
            ></textarea>
          </div>

          <!-- 目标出站选择 -->
          <div class="form-group">
            <label class="form-label">目标出站策略 / 节点</label>
            <OutboundSelector
              :model-value="formRule.outbound_tag"
              @change="val => formRule.outbound_tag = val"
            />
          </div>

          <!-- 备注说明 -->
          <div class="form-group">
            <label class="form-label">备注说明 (选填)</label>
            <input
              v-model="formRule.description"
              type="text"
              class="form-input"
              placeholder="例如：开发平台专线加速、公司内网直连等"
            />
          </div>
        </div>

        <div class="modal-footer">
          <button class="btn-modal-cancel" @click="showModal = false">取消</button>
          <button class="btn-modal-submit" :disabled="parsedFormCount === 0" @click="submitRule">
            保存并热重载
          </button>
        </div>
      </div>
    </div>

    <!-- 独立常用规则组预设库弹窗 -->
    <RulePresetLibraryModal
      :visible="showPresetModal"
      :existing-rules="rules"
      :busy-keys="pendingPresetKeys"
      @close="showPresetModal = false"
      @quick-add="handlePresetQuickAdd"
      @load-to-editor="handlePresetLoadToEditor"
      @bulk-add="handlePresetBulkAdd"
    />
  </div>
</template>

<script setup lang="ts">
import BaseIcon from "@/components/common/BaseIcon.vue";
import { ref, computed, onMounted, onActivated } from "vue";
import {
  getCustomRules,
  addCustomRule,
  deleteCustomRule,
  saveCustomRules,
  exportRoutingRules,
  importRoutingRules,
  type CustomRuleItem,
} from "@/api/ipc/routing";
import { useToast } from "@/composables/useToast";
import OutboundSelector from "./OutboundSelector.vue";
import RulePresetLibraryModal from "./RulePresetLibraryModal.vue";
import { groupDisplayName } from "@/utils/region";
import {
  type CustomRulePreset,
  parseCustomRulePayloads,
  normalizeCustomRulePayload,
  getCustomRuleDisplayTitle,
  isValidCidrEntry,
  findExistingRuleForPreset,
  mergePresetPayloads,
} from "@/utils/custom-rule-payload";

const rules = ref<CustomRuleItem[]>([]);
const searchQuery = ref("");
const typeFilter = ref<string>("all");
const loading = ref(false);
const showModal = ref(false);
const showPresetModal = ref(false);
const isEditing = ref(false);
const toast = useToast();
const importFileInput = ref<HTMLInputElement | null>(null);

/** 进行中的预设添加任务 key：单条用 preset.id，批量用 "bulk"，防止重复点击 */
const pendingPresetKeys = ref<Set<string>>(new Set());

function setPresetBusy(key: string, busy: boolean) {
  const next = new Set(pendingPresetKeys.value);
  if (busy) next.add(key);
  else next.delete(key);
  pendingPresetKeys.value = next;
}

/** 仅在未搜索、未筛选时允许调整规则顺序，避免列表展示顺序与真实顺序不一致 */
const canReorder = computed(
  () => typeFilter.value === "all" && !searchQuery.value.trim()
);

async function moveRule(rule: CustomRuleItem, delta: -1 | 1) {
  if (!canReorder.value) return;
  const from = rules.value.findIndex((r) => r.id === rule.id);
  const to = from + delta;
  if (from < 0 || to < 0 || to >= rules.value.length) return;
  const next = [...rules.value];
  [next[from], next[to]] = [next[to], next[from]];
  const res = await saveCustomRules(next);
  if (res.success) {
    rules.value = next;
    toast.success("规则顺序已更新", `[${getCustomRuleDisplayTitle(rule)}] 优先级已${delta < 0 ? "提高" : "降低"}`);
  } else {
    toast.error("调整顺序失败", res.error || "未知异常");
  }
}

/** 导出全部规则：落盘到用户选择的文件（应用内拼 JSON，经 Blob 下载） */
async function handleExport() {
  const res = await exportRoutingRules();
  if (!res.success || !res.data) {
    toast.error("导出失败", res.error || "读取规则失败");
    return;
  }
  try {
    const blob = new Blob([res.data], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `auroweave-routing-rules-${new Date().toISOString().slice(0, 10)}.json`;
    a.click();
    URL.revokeObjectURL(url);
    toast.success("导出完成", "规则备份已下载");
  } catch (e) {
    toast.error("导出失败", String(e));
  }
}

/** 导入：弹文件选择器，读取 JSON 后合并导入 */
function handleImport() {
  importFileInput.value?.click();
}

async function onImportFileSelected(e: Event) {
  const input = e.target as HTMLInputElement;
  const file = input.files?.[0];
  // 允许同一路径重复选择同一文件
  input.value = "";
  if (!file) return;
  try {
    const text = await file.text();
    const res = await importRoutingRules(text, true);
    if (res.success && res.data) {
      const [imported, skipped] = res.data;
      toast.success("导入完成", `导入 ${imported} 条，跳过 ${skipped} 条`);
      await fetchData();
    } else {
      toast.error("导入失败", res.error || "文件格式不正确");
    }
  } catch (err) {
    toast.error("导入失败", String(err));
  }
}

const formRule = ref<CustomRuleItem>({
  id: "",
  name: "",
  rule_type: "domain_suffix",
  payload: "",
  outbound_tag: "proxy",
  enabled: true,
  description: "",
});

const expandedRuleIds = ref<Set<string>>(new Set());

function getRuleItems(rule: CustomRuleItem): string[] {
  return parseCustomRulePayloads(rule.rule_type, rule.payload);
}

function getVisibleItems(rule: CustomRuleItem): string[] {
  const items = getRuleItems(rule);
  if (expandedRuleIds.value.has(rule.id) || items.length <= 3) return items;
  return items.slice(0, 3);
}

function toggleExpandRule(id: string) {
  const next = new Set(expandedRuleIds.value);
  if (next.has(id)) next.delete(id);
  else next.add(id);
  expandedRuleIds.value = next;
}

const parsedFormCount = computed(
  () => parseCustomRulePayloads(formRule.value.rule_type, formRule.value.payload).length
);

const groupRuleCount = computed(
  () => rules.value.filter((r) => getRuleItems(r).length > 1).length
);

function countByType(type: string): number {
  return rules.value.filter((r) => r.rule_type === type).length;
}

const filteredRules = computed(() => {
  let list = rules.value;

  if (typeFilter.value === "group") {
    list = list.filter((r) => getRuleItems(r).length > 1);
  } else if (typeFilter.value !== "all") {
    list = list.filter((r) => r.rule_type === typeFilter.value);
  }

  const q = searchQuery.value.trim().toLowerCase();
  if (q) {
    list = list.filter(
      (r) =>
        (r.name && r.name.toLowerCase().includes(q)) ||
        r.payload.toLowerCase().includes(q) ||
        (r.description && r.description.toLowerCase().includes(q)) ||
        r.outbound_tag.toLowerCase().includes(q)
    );
  }

  return list;
});

function getTypeLabel(type: string): string {
  switch (type) {
    case "domain": return "精准域名";
    case "domain_suffix": return "后缀通配";
    case "domain_keyword": return "关键字";
    case "domain_regex": return "正则匹配";
    case "ip_cidr": return "IP 网段";
    case "rule_set": return "云端规则集";
    default: return "自定义";
  }
}

function getMultiPlaceholder(type: string): string {
  switch (type) {
    case "domain":
      return "每行一个或逗号分隔，例如：\napi.github.com\nraw.githubusercontent.com";
    case "domain_suffix":
      return "每行一个或逗号分隔，例如：\ngithub.com\ngithubusercontent.com\nghcr.io";
    case "domain_keyword":
      return "每行一个或逗号分隔，例如：\ngithub\nopenai";
    case "domain_regex":
      return "每行一条正则表达式，例如：\n^api\\..+";
    case "ip_cidr":
      return "每行一个 CIDR 网段，例如：\n192.168.1.0/24\n10.0.0.0/8";
    case "rule_set":
      return "输入自建规则集名称（每 24h 自动更新）或完整 https://...srs 链接，例如：\ngemini\nopenai\ngithub";
    default:
      return "每行一个匹配表达式";
  }
}

function handlePresetLoadToEditor(payload: { preset: CustomRulePreset }) {
  const { preset } = payload;
  showPresetModal.value = false;
  const existing = findExistingRuleForPreset(preset, rules.value);
  if (existing) {
    // 已有对应规则：沿用其原出站与启用态，合并预设新增条目，避免被预设库顶部出站覆盖或产生重复规则
    isEditing.value = true;
    formRule.value = {
      id: existing.id,
      name: existing.name || preset.name,
      rule_type: existing.rule_type,
      payload: mergePresetPayloads(existing.rule_type, existing.payload, preset.payloads),
      outbound_tag: existing.outbound_tag,
      enabled: existing.enabled,
      description: existing.description || preset.description,
    };
  } else {
    // 全新规则：出站独立回退编辑器默认值，不与预设库顶部的「一键添加出站」耦合
    isEditing.value = false;
    formRule.value = {
      id: Date.now().toString(36) + Math.random().toString(36).slice(2, 6),
      name: preset.name,
      rule_type: preset.rule_type,
      payload: preset.payloads.join("\n"),
      outbound_tag: "proxy",
      enabled: true,
      description: preset.description,
    };
  }
  showModal.value = true;
}

async function handlePresetQuickAdd(payload: {
  preset: CustomRulePreset;
  outboundTag: string;
  asRuleSet?: boolean;
}) {
  const { preset, outboundTag, asRuleSet } = payload;
  if (pendingPresetKeys.value.has(preset.id)) return;
  setPresetBusy(preset.id, true);
  try {
    const item: CustomRuleItem = {
      id: Date.now().toString(36) + Math.random().toString(36).slice(2, 6),
      name: asRuleSet ? `${preset.label}（云端规则集）` : preset.name,
      rule_type: asRuleSet ? "rule_set" : preset.rule_type,
      payload: asRuleSet ? preset.id : preset.payloads.join("\n"),
      outbound_tag: outboundTag,
      enabled: true,
      description: asRuleSet ? `${preset.description}（自动更新 SRS）` : preset.description,
    };
    const res = await addCustomRule(item);
    if (res.success) {
      toast.success(
        asRuleSet ? "云端规则集已订阅" : "预设规则组已添加",
        `[${item.name}] → ${groupDisplayName(outboundTag)}`
      );
      await fetchData();
    } else {
      toast.error("添加预设失败", res.error || "未知异常");
    }
  } finally {
    setPresetBusy(preset.id, false);
  }
}

/** 批量添加预设：一次性写入全部新规则，只触发一次配置重建与内核重载 */
async function handlePresetBulkAdd(payload: {
  presets: CustomRulePreset[];
  outboundTag: string;
  asRuleSet?: boolean;
}) {
  const { presets, outboundTag, asRuleSet } = payload;
  if (presets.length === 0 || pendingPresetKeys.value.has("bulk")) return;
  setPresetBusy("bulk", true);
  try {
    const latest = await getCustomRules();
    if (!latest.success || !latest.data) {
      toast.error("批量添加失败", latest.error || "读取现有规则失败");
      return;
    }
    const existing = latest.data;
    const stamp = Date.now().toString(36);
    const additions: CustomRuleItem[] = presets
      .filter((preset) => {
        if (asRuleSet) {
          const rsIds = new Set(
            existing
              .filter((r) => r.rule_type === "rule_set")
              .flatMap((r) => parseCustomRulePayloads("rule_set", r.payload).map((s) => s.toLowerCase()))
          );
          return !rsIds.has(preset.id.toLowerCase());
        }
        // 二次校验：避免弹窗打开期间其他操作已添加同组
        const items = new Set(
          existing
            .filter((r) => r.rule_type === preset.rule_type)
            .flatMap((r) => parseCustomRulePayloads(r.rule_type, r.payload))
        );
        return !preset.payloads.every((p) => items.has(p));
      })
      .map((preset, idx) => ({
        id: `${stamp}${idx}${Math.random().toString(36).slice(2, 5)}`,
        name: asRuleSet ? `${preset.label}（云端规则集）` : preset.name,
        rule_type: asRuleSet ? "rule_set" : preset.rule_type,
        payload: asRuleSet ? preset.id : preset.payloads.join("\n"),
        outbound_tag: outboundTag,
        enabled: true,
        description: asRuleSet ? `${preset.description}（自动更新 SRS）` : preset.description,
      }));
    if (additions.length === 0) {
      toast.info("无需添加", "所选规则组已全部存在");
      await fetchData();
      return;
    }
    const res = await saveCustomRules([...existing, ...additions]);
    if (res.success) {
      toast.success(
        "预设规则组已添加",
        `${additions.length} 组 → ${groupDisplayName(outboundTag)}`
      );
      await fetchData();
    } else {
      toast.error("批量添加失败", res.error || "未知异常");
    }
  } finally {
    setPresetBusy("bulk", false);
  }
}

async function fetchData() {
  loading.value = true;
  const res = await getCustomRules();
  if (res.success && res.data) {
    rules.value = res.data;
  }
  loading.value = false;
}

function openAddModal() {
  isEditing.value = false;
  formRule.value = {
    id: Date.now().toString(36) + Math.random().toString(36).slice(2, 6),
    name: "",
    rule_type: "domain_suffix",
    payload: "",
    outbound_tag: "proxy",
    enabled: true,
    description: "",
  };
  showModal.value = true;
}

function openEditModal(rule: CustomRuleItem) {
  isEditing.value = true;
  formRule.value = {
    id: rule.id,
    name: rule.name || "",
    rule_type: rule.rule_type,
    payload: rule.payload,
    outbound_tag: rule.outbound_tag,
    enabled: rule.enabled,
    description: rule.description || "",
  };
  showModal.value = true;
}

async function submitRule() {
  const normalizedPayload = normalizeCustomRulePayload(
    formRule.value.rule_type,
    formRule.value.payload
  );
  if (!normalizedPayload) return;

  // IP 网段规则先做本地格式校验，坏条目会让内核拒载整份配置
  if (formRule.value.rule_type === "ip_cidr") {
    const invalid = normalizedPayload.split("\n").find((item) => !isValidCidrEntry(item));
    if (invalid) {
      toast.error("IP 网段格式无效", `[${invalid}] 应为 地址/前缀，如 91.108.4.0/22 或 2001:b28:f23d::/48`);
      return;
    }
  }

  const trimmedName = (formRule.value.name || "").trim();
  const payloadToSave: CustomRuleItem = {
    ...formRule.value,
    name: trimmedName || undefined,
    payload: normalizedPayload,
  };

  const editing = isEditing.value;
  const res = await addCustomRule(payloadToSave);
  if (res.success) {
    toast.success(
      editing ? "规则已更新" : "规则已保存",
      `[${getCustomRuleDisplayTitle(payloadToSave)}] → ${groupDisplayName(payloadToSave.outbound_tag)}`
    );
    showModal.value = false;
    await fetchData();
  } else {
    toast.error(editing ? "更新规则失败" : "保存规则失败", res.error || "未知异常");
  }
}

async function toggleRuleEnabled(rule: CustomRuleItem) {
  rule.enabled = !rule.enabled;
  await addCustomRule(rule);
  toast.info(rule.enabled ? "规则已启用" : "规则已禁用", getCustomRuleDisplayTitle(rule));
}

async function handleOutboundChange(rule: CustomRuleItem, outbound: string) {
  rule.outbound_tag = outbound;
  await addCustomRule(rule);
  toast.success("分流策略已更新", `[${getCustomRuleDisplayTitle(rule)}] → ${groupDisplayName(outbound)}`);
}

async function handleDeleteRule(id: string) {
  const res = await deleteCustomRule(id);
  if (res.success) {
    rules.value = rules.value.filter((r) => r.id !== id);
    toast.success("规则已删除", "分流策略已同步热重载");
  } else {
    toast.error("删除规则失败", res.error || "未知异常，请重试");
  }
}

onMounted(() => {
  fetchData();
});

onActivated(() => {
  fetchData();
});
</script>

<style scoped>
.custom-rules-container {
  display: flex;
  flex-direction: column;
  gap: 12px;
  height: 100%;
  overflow: hidden;
}

.rules-toolbar {
  display: flex;
  flex-direction: column;
  gap: 8px;
  flex-shrink: 0;
}

.toolbar-row-primary {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
}

.toolbar-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}

.toolbar-row-filters {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
}

.filter-count-hint {
  font-size: 11px;
  color: var(--text-tertiary);
  white-space: nowrap;
}

.search-box {
  flex: 1;
  min-width: 180px;
  display: flex;
  align-items: center;
  gap: 7px;
  padding: 6px 12px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  border-radius: 8px;
  transition: all 0.2s;
}

.search-box:focus-within {
  background: var(--surface-raised);
  border-color: color-mix(in srgb, var(--accent-cyan-vivid) 40%, transparent);
}

.search-icon {
  font-size: 12px;
  opacity: 0.6;
}

.search-box input {
  flex: 1;
  background: transparent;
  border: none;
  outline: none;
  color: var(--text-primary);
  font-size: 12px;
}

.search-box input::placeholder {
  color: var(--text-tertiary);
}

.btn-clear {
  background: transparent;
  border: none;
  color: var(--text-tertiary);
  cursor: pointer;
  font-size: 10px;
}

.type-capsules {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.capsule {
  padding: 4px 9px;
  border-radius: 14px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  color: var(--text-secondary);
  font-size: 11px;
  cursor: pointer;
  transition: all 0.15s;
}

.capsule:hover {
  background: var(--surface-hover);
  color: var(--text-primary);
}

.capsule.active {
  background: var(--surface-hover);
  border-color: var(--text-tertiary);
  color: var(--text-primary);
}

.btn-toolbar-secondary,
.btn-toolbar-preset {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 6px 11px;
  font-size: 12px;
  font-weight: 500;
  border-radius: 8px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  color: var(--text-secondary);
  cursor: pointer;
  white-space: nowrap;
  transition: all 0.15s;
}

.btn-toolbar-secondary:hover {
  background: var(--surface-hover);
  color: var(--text-primary);
  border-color: var(--border-strong);
}

.btn-toolbar-preset {
  color: var(--accent-cyan-vivid);
  border-color: color-mix(in srgb, var(--accent-cyan-vivid) 30%, transparent);
  background: color-mix(in srgb, var(--accent-cyan-vivid) 8%, transparent);
  font-weight: 600;
}

.btn-toolbar-preset:hover {
  background: color-mix(in srgb, var(--accent-cyan-vivid) 16%, transparent);
  border-color: var(--accent-cyan-vivid);
}

.btn-add-rule {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 6px 14px;
  font-size: 12px;
  font-weight: 600;
  border-radius: 8px;
  border: none;
  cursor: pointer;
  white-space: nowrap;
  background: color-mix(in srgb, var(--accent-cyan-vivid) 18%, transparent);
  color: var(--accent-cyan-vivid);
  border: 1px solid color-mix(in srgb, var(--accent-cyan-vivid) 35%, transparent);
  transition: all 0.2s;
}

.btn-add-rule:hover {
  background: var(--accent-cyan-vivid);
  color: var(--text-on-cyan-grad);
}

.rules-body {
  flex: 1;
  min-height: 0;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}

.rules-list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-right: 3px;
}

.rule-card {
  flex-shrink: 0; /* 防止 flex 容器压缩行高（大量规则时被压成横线） */
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 10px 14px;
  background: var(--surface-inset);
  border: 1px solid var(--border-subtle);
  border-radius: 12px;
  gap: 14px;
  transition: all 0.2s;
  flex-shrink: 0;
}

.rule-card:hover {
  background: var(--surface-hover);
  border-color: var(--border-strong);
  transform: translateY(-1px);
}

.rule-card.disabled {
  opacity: 0.5;
}

.rule-left {
  display: flex;
  align-items: center;
  gap: 12px;
  flex: 1;
  min-width: 0;
}

.type-badge {
  font-size: 10px;
  padding: 2px 6px;
  border-radius: 5px;
  font-weight: 600;
  flex-shrink: 0;
}

.type-badge.domain_suffix { color: var(--accent-green); background: rgba(16, 185, 129, 0.12); border: 1px solid rgba(16, 185, 129, 0.25); }
.type-badge.domain { color: var(--accent-cyan-vivid); background: color-mix(in srgb, var(--accent-cyan-vivid) 12%, transparent); border: 1px solid color-mix(in srgb, var(--accent-cyan-vivid) 25%, transparent); }
.type-badge.domain_keyword { color: var(--status-warning); background: color-mix(in srgb, var(--status-warning) 12%, transparent); border: 1px solid rgba(251, 191, 36, 0.25); }
.type-badge.ip_cidr { color: var(--badge-pink); background: var(--badge-pink-tint); border: 1px solid color-mix(in srgb, var(--badge-pink) 25%, transparent); }
.type-badge.domain_regex { color: var(--accent-purple); background: color-mix(in srgb, var(--accent-purple) 12%, transparent); border: 1px solid rgba(167, 139, 250, 0.25); }

.rule-details {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
  flex: 1;
}

.rule-title-row {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
}

.group-count-badge {
  font-size: 10px;
  font-weight: 600;
  padding: 1px 6px;
  border-radius: 999px;
  color: var(--accent-cyan-vivid);
  background: color-mix(in srgb, var(--accent-cyan-vivid) 12%, transparent);
  border: 1px solid color-mix(in srgb, var(--accent-cyan-vivid) 28%, transparent);
  flex-shrink: 0;
}

.group-items-preview {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 5px;
}

.payload-chip {
  font-size: 11px;
  font-family: monospace;
  padding: 1px 6px;
  border-radius: 4px;
  background: var(--surface-raised);
  border: 1px solid var(--border-subtle);
  color: var(--text-secondary);
}

.btn-expand-items {
  font-size: 10.5px;
  padding: 1px 6px;
  border-radius: 4px;
  background: transparent;
  border: 1px dashed var(--border-normal);
  color: var(--accent-cyan-vivid);
  cursor: pointer;
}

.btn-expand-items:hover {
  background: var(--surface-hover);
}

.single-sub-payload {
  font-size: 11.5px;
  font-family: monospace;
  color: var(--text-secondary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.capsule.group_rule.active {
  background: color-mix(in srgb, var(--accent-cyan-vivid) 15%, transparent);
  border-color: var(--accent-cyan-vivid);
  color: var(--accent-cyan-vivid);
}

.payload-text {
  font-size: 13px;
  font-family: monospace;
  font-weight: 600;
  color: var(--text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.desc-text {
  font-size: 11px;
  color: var(--text-tertiary);
}

.rule-arrow {
  display: flex;
  align-items: center;
  gap: 4px;
  color: var(--text-tertiary);
  font-size: 11px;
  flex-shrink: 0;
}

.arrow-line {
  width: 24px;
  height: 1px;
  background: var(--surface-hover);
}

.rule-right {
  display: flex;
  align-items: center;
  gap: 12px;
  flex-shrink: 0;
}

.switch-wrap {
  display: flex;
  align-items: center;
  cursor: pointer;
}

.btn-edit,
.btn-delete,
.btn-reorder {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  padding: 4px;
  background: transparent;
  border: none;
  color: var(--text-tertiary);
  cursor: pointer;
  opacity: 0.6;
  transition: opacity 0.15s, color 0.15s;
}

.btn-reorder:hover:not(:disabled) {
  opacity: 1;
  color: var(--accent-cyan-vivid, #00f2fe);
}

.btn-reorder:disabled {
  opacity: 0.2;
  cursor: not-allowed;
}

.btn-edit:hover {
  opacity: 1;
  color: var(--accent-cyan-vivid, #00f2fe);
}

.btn-delete:hover {
  opacity: 1;
  color: var(--status-danger, #f87171);
}

.state-box {
  flex: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 10px;
  color: var(--text-tertiary);
  font-size: 13px;
  border-radius: 12px;
  border: 1px dashed var(--border-normal);
}

.empty-icon {
  font-size: 32px;
  opacity: 0.4;
}

/* 模态弹窗 */
.modal-overlay {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.7);
  backdrop-filter: blur(10px);
  z-index: 10000;
  display: flex;
  align-items: center;
  justify-content: center;
}

.modal-card {
  width: 520px;
  max-width: 92vw;
  max-height: 88vh;
  display: flex;
  flex-direction: column;
  background: var(--surface-deep);
  border: 1px solid var(--border-normal);
  border-radius: 14px;
  box-shadow: 0 20px 50px rgba(0, 0, 0, 0.7);
  overflow: hidden;
  animation: popIn 0.2s cubic-bezier(0.4, 0, 0.2, 1);
}

@keyframes popIn {
  from { opacity: 0; transform: scale(0.95); }
  to { opacity: 1; transform: scale(1); }
}

.modal-header {
  padding: 16px 20px;
  display: flex;
  justify-content: space-between;
  align-items: center;
  border-bottom: 1px solid var(--border-normal);
}

.modal-header h3 {
  margin: 0;
  font-size: 15px;
  font-weight: 700;
  color: var(--text-primary);
}

.btn-close {
  background: transparent;
  border: none;
  color: var(--text-tertiary);
  font-size: 14px;
  cursor: pointer;
}

.btn-close:hover {
  color: var(--text-primary);
}

.modal-body {
  padding: 20px;
  display: flex;
  flex-direction: column;
  gap: 14px;
  overflow-y: auto;
}

.label-with-counter {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.payload-counter {
  font-size: 11px;
  font-weight: 600;
  color: var(--accent-cyan-vivid);
}

.form-textarea {
  resize: vertical;
  min-height: 92px;
  line-height: 1.5;
}

.form-group {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.form-label {
  font-size: 12px;
  color: var(--text-secondary);
  font-weight: 500;
}

.type-selector-grid {
  display: grid;
  grid-template-columns: repeat(2, 1fr);
  gap: 8px;
}

.type-radio-btn {
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: 8px 10px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  border-radius: 8px;
  cursor: pointer;
  transition: all 0.15s;
}

.type-radio-btn input {
  display: none;
}

.type-radio-btn:hover {
  background: var(--surface-raised);
}

.type-radio-btn.active {
  background: color-mix(in srgb, var(--accent-cyan-vivid) 12%, transparent);
  border-color: var(--accent-cyan-vivid);
}

.radio-title {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-primary);
}

.radio-sub {
  font-size: 10px;
  color: var(--text-tertiary);
}

.form-input {
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  border-radius: 8px;
  padding: 8px 12px;
  color: var(--text-primary);
  font-size: 12.5px;
  outline: none;
}

.form-input:focus {
  border-color: color-mix(in srgb, var(--accent-cyan-vivid) 50%, transparent);
  box-shadow: 0 0 0 2px color-mix(in srgb, var(--accent-cyan-vivid) 10%, transparent);
}

.form-input.mono {
  font-family: monospace;
}

.modal-footer {
  padding: 14px 20px;
  border-top: 1px solid var(--border-normal);
  display: flex;
  justify-content: flex-end;
  gap: 10px;
}

.btn-modal-cancel {
  padding: 7px 14px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  border-radius: 8px;
  color: var(--text-secondary);
  font-size: 12px;
  cursor: pointer;
}

.btn-modal-submit {
  padding: 7px 16px;
  background: var(--accent-cyan-vivid);
  color: var(--text-on-cyan-grad);
  border: none;
  border-radius: 8px;
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
}

.btn-modal-submit:disabled {
  opacity: 0.4;
  cursor: not-allowed;
}
</style>
