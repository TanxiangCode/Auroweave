<script setup lang="ts">
/**
 * 订阅属性编辑与高级配置模态框
 * 作者: TanXiang
 *
 * 功能：
 * - 基础属性：别名、URL、自定义 UA、后台自动更新周期
 * - 规则清洗：排除关键词/正则过滤、保留节点正则过滤、正则批量重命名
 */
import { ref, computed, watch, onMounted } from "vue";
import BaseIcon from "@/components/common/BaseIcon.vue";
import { useSubscriptionStore } from "@/stores/subscription.store";
import { useToast } from "@/composables/useToast";
import { getSingboxVersion } from "@/api/ipc/proxy";
import {
  MIN_AUTO_UPDATE_MINUTES,
  MAX_AUTO_UPDATE_MINUTES,
  resolveAutoUpdateMinutes,
  formatAutoUpdateLabel,
} from "@/utils/format";
import type { Subscription } from "@/types";

const props = defineProps<{
  visible: boolean;
  subscription: Subscription | null;
}>();

const emit = defineEmits<{
  (e: "update:visible", val: boolean): void;
  (e: "success"): void;
}>();

const subStore = useSubscriptionStore();
const toast = useToast();

type TabKey = "general" | "filter";
const activeTab = ref<TabKey>("general");

const DEFAULT_UA = "Mozilla/5.0 (Linux; Android 15; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Mobile Safari/537.36";
const currentSingboxVer = ref("1.14.4");

onMounted(async () => {
  try {
    const res = await getSingboxVersion();
    if (res.success && res.data) {
      // 后端返回的是 SingboxVersionInfo（version + 提权状态 + 路径）
      currentSingboxVer.value = res.data.version;
    }
  } catch (_) {}
});

const editName = ref("");
const editUrl = ref("");
const editUa = ref("");
const autoUpdateMinutes = ref<number>(720);
const isCustomInterval = ref(false);
const customIntervalValue = ref<number>(30);
const customIntervalUnit = ref<"minutes" | "hours">("minutes");
// 「自动整理地区分组」：本订阅是否参与地区组生成（重建取活跃订阅并集）
const editAutoGroup = ref(true);
// 「域名失效自动更新」：仅远程订阅生效
const editAutoUpdateOnDnsFail = ref(false);
// 「更新后自动检测」：节点域名变化后自动跑延迟 / 解锁 / 测速
const editAutoTestLatencyOnUpdate = ref(false);
const editAutoTestSpeedOnUpdate = ref(false);
const editAutoTestUnlockOnUpdate = ref(false);

const intervalPresets = [
  { label: "关闭", minutes: 0 },
  { label: "30 分钟", minutes: 30 },
  { label: "1 小时", minutes: 60 },
  { label: "2 小时", minutes: 120 },
  { label: "6 小时", minutes: 360 },
  { label: "12 小时", minutes: 720 },
  { label: "24 小时", minutes: 1440 },
] as const;

const customPreviewMinutes = computed(() => {
  const num = Number(customIntervalValue.value);
  if (!Number.isFinite(num) || num <= 0) return 0;
  return customIntervalUnit.value === "hours" ? Math.round(num * 60) : Math.round(num);
});

const intervalPreviewLabel = computed(() => {
  const mins = isCustomInterval.value ? customPreviewMinutes.value : autoUpdateMinutes.value;
  if (isCustomInterval.value && (mins < MIN_AUTO_UPDATE_MINUTES || mins > MAX_AUTO_UPDATE_MINUTES)) {
    return `需在 ${MIN_AUTO_UPDATE_MINUTES} 分钟 ~ 7 天（168 小时）之间`;
  }
  return formatAutoUpdateLabel(mins);
});

// 过滤规则
const excludePattern = ref("");
const includePattern = ref("");
const renamePattern = ref("");
const renameReplace = ref("");

const isSaving = ref(false);

const uaPresets = computed(() => [
  { label: "默认 (Pixel 9 / Chrome 151 移动端)", value: DEFAULT_UA },
  { label: "Clash.Meta", value: "clash.meta/v1.18.10" },
  { label: `sing-box 官方 (v${currentSingboxVer.value})`, value: `sing-box/${currentSingboxVer.value}` },
  { label: "v2rayN", value: "v2rayN/6.23" },
  { label: "Quantumult X", value: "Quantumult%20X/1.0.30" },
  { label: "Surge 5", value: "Surge/2800" },
]);

watch(
  () => props.subscription,
  (sub) => {
    if (sub) {
      editName.value = sub.name;
      editUrl.value = sub.url;
      editUa.value = sub.user_agent || DEFAULT_UA;
      const resolvedMins = resolveAutoUpdateMinutes(sub);
      autoUpdateMinutes.value = resolvedMins;
      const isPreset = intervalPresets.some((p) => p.minutes === resolvedMins);
      isCustomInterval.value = !isPreset;
      if (!isPreset && resolvedMins > 0) {
        if (resolvedMins % 60 === 0) {
          customIntervalUnit.value = "hours";
          customIntervalValue.value = resolvedMins / 60;
        } else {
          customIntervalUnit.value = "minutes";
          customIntervalValue.value = resolvedMins;
        }
      } else {
        customIntervalUnit.value = "minutes";
        customIntervalValue.value = 30;
      }

      excludePattern.value = sub.filter_rule?.exclude_pattern || "";
      includePattern.value = sub.filter_rule?.include_pattern || "";
      renamePattern.value = sub.filter_rule?.rename_pattern || "";
      renameReplace.value = sub.filter_rule?.rename_replace || "";
      editAutoGroup.value = sub.auto_group ?? true;
      editAutoUpdateOnDnsFail.value = sub.auto_update_on_dns_fail ?? false;
      editAutoTestLatencyOnUpdate.value = sub.auto_test_latency_on_update ?? false;
      editAutoTestSpeedOnUpdate.value = sub.auto_test_speed_on_update ?? false;
      editAutoTestUnlockOnUpdate.value = sub.auto_test_unlock_on_update ?? false;
      activeTab.value = "general";
    }
  },
  { immediate: true }
);

function applyUaPreset(val: string) {
  editUa.value = val;
}

function applyExcludePreset(pattern: string) {
  excludePattern.value = pattern;
}

function selectIntervalPreset(minutes: number) {
  isCustomInterval.value = false;
  autoUpdateMinutes.value = minutes;
}

function enableCustomInterval() {
  isCustomInterval.value = true;
  const seed = autoUpdateMinutes.value > 0 ? autoUpdateMinutes.value : 30;
  if (seed % 60 === 0) {
    customIntervalUnit.value = "hours";
    customIntervalValue.value = seed / 60;
  } else {
    customIntervalUnit.value = "minutes";
    customIntervalValue.value = seed;
  }
}

async function handleSave() {
  if (!props.subscription) return;
  if (!editName.value.trim()) {
    toast.warning("订阅别名不能为空");
    return;
  }
  let finalMinutes = autoUpdateMinutes.value;
  if (isCustomInterval.value) {
    const mins = customPreviewMinutes.value;
    if (!Number.isFinite(mins) || mins < MIN_AUTO_UPDATE_MINUTES || mins > MAX_AUTO_UPDATE_MINUTES) {
      toast.warning(
        "自动更新周期无效",
        `自定义周期需在 ${MIN_AUTO_UPDATE_MINUTES} 分钟 ~ 168 小时（7 天）之间；若需停用请选择“关闭”`
      );
      return;
    }
    finalMinutes = mins;
  }
  isSaving.value = true;
  try {
    const filterRule = {
      exclude_pattern: excludePattern.value.trim() || undefined,
      include_pattern: includePattern.value.trim() || undefined,
      rename_pattern: renamePattern.value.trim() || undefined,
      rename_replace: renameReplace.value.trim() || undefined,
    };

    // 剪贴板订阅没有 URL，payload 不携带 url 字段，避免把空串误提交覆盖原值
    const isClipboard = props.subscription.source_type === "clipboard";
    const isRemote = !props.subscription.source_type || props.subscription.source_type === "remote";
    const compatHours =
      finalMinutes === 0 ? 0 : finalMinutes % 60 === 0 ? finalMinutes / 60 : undefined;
    const res = await subStore.updateSubMeta(props.subscription.id, {
      name: editName.value.trim(),
      url: isClipboard ? undefined : editUrl.value.trim(),
      userAgent: editUa.value.trim() || undefined,
      autoUpdateIntervalHours: compatHours,
      autoUpdateIntervalMinutes: finalMinutes,
      filterRule: (filterRule.exclude_pattern || filterRule.include_pattern || filterRule.rename_pattern)
        ? filterRule
        : undefined,
      autoGroup: editAutoGroup.value,
      autoUpdateOnDnsFail: isRemote ? editAutoUpdateOnDnsFail.value : undefined,
      autoTestLatencyOnUpdate: isClipboard ? undefined : editAutoTestLatencyOnUpdate.value,
      autoTestSpeedOnUpdate: isClipboard ? undefined : editAutoTestSpeedOnUpdate.value,
      autoTestUnlockOnUpdate: isClipboard ? undefined : editAutoTestUnlockOnUpdate.value,
    });

    if (res.success) {
      toast.success("订阅属性与清洗规则已保存");
      emit("update:visible", false);
      emit("success");
    } else {
      toast.error("保存失败", res.error || "未知异常");
    }
  } finally {
    isSaving.value = false;
  }
}
</script>

<template>
  <Teleport to="body">
    <Transition name="fade">
      <div v-if="visible && subscription" class="modal-backdrop">
        <div class="edit-modal glass-effect">
          <!-- 头部 -->
          <div class="modal-header">
            <div class="modal-title">
              <BaseIcon name="Settings2" :size="18" color="var(--accent-cyan-vivid)" />
              <h3>配置订阅属性</h3>
            </div>
            <button class="btn-close" @click="emit('update:visible', false)">
              <BaseIcon name="X" :size="16" />
            </button>
          </div>

          <!-- 选项卡 Tabs -->
          <div class="modal-tabs">
            <button
              class="tab-btn"
              :class="{ active: activeTab === 'general' }"
              @click="activeTab = 'general'"
            >
              <BaseIcon name="Sliders" :size="13" />
              <span>常规设置</span>
            </button>
            <button
              class="tab-btn"
              :class="{ active: activeTab === 'filter' }"
              @click="activeTab = 'filter'"
            >
              <BaseIcon name="Wrench" :size="13" />
              <span>节点清洗与正则</span>
            </button>
          </div>

          <div class="modal-body">
            <!-- 选项卡 1：常规设置 -->
            <template v-if="activeTab === 'general'">
              <!-- 订阅别名 -->
              <div class="form-group">
                <label>订阅别名</label>
                <input
                  v-model="editName"
                  type="text"
                  class="form-input"
                  placeholder="例如: 主力专线"
                />
              </div>

              <!-- 订阅 URL -->
              <div class="form-group" v-if="subscription.source_type !== 'clipboard'">
                <label>订阅链接 URL</label>
                <input
                  v-model="editUrl"
                  type="text"
                  class="form-input"
                  placeholder="https://..."
                />
              </div>

              <!-- 自定义 User-Agent -->
              <div class="form-group" v-if="subscription.source_type !== 'clipboard'">
                <div class="label-with-hint">
                  <label>自定义请求 User-Agent (UA)</label>
                  <span class="sub-hint">可绕过特定客户端限制</span>
                </div>
                <input
                  v-model="editUa"
                  type="text"
                  class="form-input"
                  placeholder="ClashMeta/1.18.0"
                />
                <div class="preset-chips">
                  <button
                    v-for="p in uaPresets"
                    :key="p.value"
                    class="chip-btn"
                    :class="{ active: editUa === p.value }"
                    @click="applyUaPreset(p.value)"
                  >
                    {{ p.label }}
                  </button>
                </div>
              </div>

              <!-- 自动更新周期 -->
              <div class="form-group" v-if="subscription.source_type !== 'clipboard'">
                <div class="label-with-hint">
                  <label>后台自动静默更新周期</label>
                  <span class="sub-hint">{{ intervalPreviewLabel }}</span>
                </div>
                <div class="interval-select-grid">
                  <button
                    v-for="preset in intervalPresets"
                    :key="preset.minutes"
                    type="button"
                    class="interval-btn"
                    :class="{ active: !isCustomInterval && autoUpdateMinutes === preset.minutes }"
                    @click="selectIntervalPreset(preset.minutes)"
                  >
                    {{ preset.label }}
                  </button>
                  <button
                    type="button"
                    class="interval-btn"
                    :class="{ active: isCustomInterval }"
                    @click="enableCustomInterval"
                  >
                    自定义
                  </button>
                </div>
                <div v-if="isCustomInterval" class="custom-interval-row">
                  <input
                    v-model.number="customIntervalValue"
                    type="number"
                    min="1"
                    :max="customIntervalUnit === 'hours' ? 168 : MAX_AUTO_UPDATE_MINUTES"
                    class="form-input custom-interval-input"
                    placeholder="输入数值"
                  />
                  <div class="unit-toggle">
                    <button
                      type="button"
                      class="unit-btn"
                      :class="{ active: customIntervalUnit === 'minutes' }"
                      @click="customIntervalUnit = 'minutes'"
                    >
                      分钟
                    </button>
                    <button
                      type="button"
                      class="unit-btn"
                      :class="{ active: customIntervalUnit === 'hours' }"
                      @click="customIntervalUnit = 'hours'"
                    >
                      小时
                    </button>
                  </div>
                </div>
              </div>

              <!-- 自动整理地区分组 -->
              <div class="form-group">
                <div class="label-with-hint">
                  <label>自动整理地区分组</label>
                  <span class="sub-hint">与导入弹窗同名勾选同义</span>
                </div>
                <div class="auto-group-row">
                  <input type="checkbox" v-model="editAutoGroup" class="switch" />
                  <span class="field-hint">
                    本订阅参与时，导入订阅时自动识别 HK/JP/US 等地区并生成对应的自动优选组；
                    多个活跃订阅任一开启即生成。保存后立即重建配置。
                  </span>
                </div>
              </div>

              <!-- 域名失效自动更新（仅远程订阅支持） -->
              <div
                class="form-group"
                v-if="subscription.source_type !== 'clipboard' && subscription.source_type !== 'local_file'"
              >
                <div class="label-with-hint">
                  <label>域名失效自动更新</label>
                  <span class="sub-hint">每 5 分钟巡检节点域名</span>
                </div>
                <div class="auto-group-row">
                  <input type="checkbox" v-model="editAutoUpdateOnDnsFail" class="switch" />
                  <span class="field-hint">
                    开启后每 5 分钟巡检本订阅节点域名解析，解析失败达到阈值（≥3 个且占比 ≥30%，或少量域名全部失败）且本机网络正常时自动刷新本订阅（30 分钟冷却防抖）。
                  </span>
                </div>
              </div>

              <!-- 更新后自动检测 -->
              <div class="form-group" v-if="subscription.source_type !== 'clipboard'">
                <div class="label-with-hint">
                  <label>更新后自动检测</label>
                  <span class="sub-hint">域名未变化时自动跳过</span>
                </div>
                <div class="post-update-checks">
                  <label class="check-switch-item">
                    <input type="checkbox" v-model="editAutoTestLatencyOnUpdate" class="switch" />
                    <span>自动延迟测试</span>
                  </label>
                  <label class="check-switch-item">
                    <input type="checkbox" v-model="editAutoTestUnlockOnUpdate" class="switch" />
                    <span>自动解锁测试</span>
                  </label>
                  <label class="check-switch-item">
                    <input type="checkbox" v-model="editAutoTestSpeedOnUpdate" class="switch" />
                    <span>自动测速</span>
                  </label>
                </div>
                <span class="field-hint">
                  活跃订阅每次更新后，仅当节点域名发生变化时按「延迟 → 解锁 → 测速」顺序自动执行；若域名未变化则跳过，避免频繁检测。
                </span>
              </div>
            </template>

            <!-- 选项卡 2：节点清洗与正则规则 -->
            <template v-else-if="activeTab === 'filter'">
              <div class="form-group">
                <div class="label-with-hint">
                  <label>排除节点正则表达式 (Exclude)</label>
                  <button
                    class="btn-text-action"
                    @click="applyExcludePreset('官网|重置|流量|到期|剩余|客服|倍率|更新|频道')"
                  >
                    填入常见广告过滤词
                  </button>
                </div>
                <input
                  v-model="excludePattern"
                  type="text"
                  class="form-input"
                  placeholder="例如: 官网|重置|流量|客服|倍率"
                />
                <span class="field-hint">匹配该正则表达式的节点名称将被自动剔除</span>
              </div>

              <div class="form-group">
                <label>保留节点正则表达式 (Include)</label>
                <input
                  v-model="includePattern"
                  type="text"
                  class="form-input"
                  placeholder="例如: 香港|日本|新加坡|美国|HK|JP|SG|US"
                />
                <span class="field-hint">仅保留符合该模式的节点（留空则保留所有非排除节点）</span>
              </div>

              <div class="form-group">
                <label>节点批量正则重命名 (Rename)</label>
                <div class="rename-row">
                  <input
                    v-model="renamePattern"
                    type="text"
                    class="form-input"
                    placeholder="查找正则表达式，如: 【.*?】"
                  />
                  <span class="arrow-sep">➔</span>
                  <input
                    v-model="renameReplace"
                    type="text"
                    class="form-input"
                    placeholder="替换文本 (可为空)"
                  />
                </div>
                <span class="field-hint">可在下次更新或应用时自动格式化节点命名</span>
              </div>
            </template>
          </div>

          <div class="modal-footer">
            <button class="btn-cancel" @click="emit('update:visible', false)">取消</button>
            <button class="btn-submit" :disabled="isSaving" @click="handleSave">
              <BaseIcon v-if="!isSaving" name="Check" :size="14" />
              <span>{{ isSaving ? "正在保存..." : "保存更改" }}</span>
            </button>
          </div>
        </div>
      </div>
    </Transition>
  </Teleport>
</template>

<style scoped>
.modal-backdrop {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.7);
  backdrop-filter: blur(10px);
  display: flex;
  align-items: center;
  justify-content: center;
  z-index: 9999;
}

.edit-modal {
  width: 500px;
  border-radius: 16px;
  background: var(--surface-deep);
  border: 1px solid var(--border-normal);
  box-shadow: 0 24px 48px rgba(0, 0, 0, 0.7);
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.modal-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 16px 20px;
  border-bottom: 1px solid var(--border-subtle);
}

.modal-title {
  display: flex;
  align-items: center;
  gap: 8px;
}

.modal-title h3 {
  margin: 0;
  font-size: 15px;
  font-weight: 700;
  color: var(--text-primary);
}

.btn-close {
  background: transparent;
  border: none;
  color: var(--text-tertiary);
  cursor: pointer;
  padding: 4px;
}

.btn-close:hover {
  color: var(--text-primary);
}

.modal-tabs {
  display: flex;
  padding: 6px 16px;
  gap: 6px;
  background: var(--surface-inset);
  border-bottom: 1px solid var(--border-subtle);
}

.tab-btn {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  padding: 7px 10px;
  border-radius: 8px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--text-secondary);
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
  transition: all 0.2s ease;
}

.tab-btn:hover {
  color: var(--text-primary);
  background: var(--surface-raised);
}

.tab-btn.active {
  background: color-mix(in srgb, var(--accent-cyan-vivid) 12%, transparent);
  border-color: color-mix(in srgb, var(--accent-cyan-vivid) 25%, transparent);
  color: var(--accent-cyan-vivid);
}

.modal-body {
  padding: 20px;
  display: flex;
  flex-direction: column;
  gap: 14px;
  min-height: 240px;
  max-height: 68vh;
  overflow-y: auto;
}

.form-group {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.form-group label {
  font-size: 12px;
  font-weight: 500;
  color: var(--text-secondary);
}

.label-with-hint {
  display: flex;
  justify-content: space-between;
  align-items: center;
}

.btn-text-action {
  background: transparent;
  border: none;
  color: var(--accent-cyan-vivid);
  font-size: 11px;
  cursor: pointer;
  padding: 0;
}

.btn-text-action:hover {
  text-decoration: underline;
}

.sub-hint {
  font-size: 10.5px;
  color: var(--text-tertiary);
}

.field-hint {
  font-size: 11px;
  color: var(--text-tertiary);
}

.form-input {
  padding: 9px 12px;
  border-radius: 8px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  color: var(--text-primary);
  font-size: 12.5px;
  outline: none;
  transition: border-color 0.2s;
  font-family: inherit;
}

.form-input:focus {
  border-color: var(--accent-cyan-vivid);
}

.rename-row {
  display: flex;
  align-items: center;
  gap: 8px;
}

.rename-row .form-input {
  flex: 1;
}

.arrow-sep {
  color: var(--text-tertiary);
  font-size: 13px;
}

.preset-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 5px;
  margin-top: 4px;
}

.chip-btn {
  padding: 3px 8px;
  border-radius: 5px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  color: var(--text-secondary);
  font-size: 10.5px;
  cursor: pointer;
  transition: all 0.15s ease;
}

.chip-btn:hover {
  color: var(--text-primary);
  background: var(--surface-hover);
}

.chip-btn.active {
  background: color-mix(in srgb, var(--accent-cyan-vivid) 15%, transparent);
  border-color: color-mix(in srgb, var(--accent-cyan-vivid) 30%, transparent);
  color: var(--accent-cyan-vivid);
}

.interval-select-grid {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 8px;
}

.interval-btn {
  padding: 7px 10px;
  border-radius: 8px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  color: var(--text-secondary);
  font-size: 11.5px;
  font-weight: 500;
  cursor: pointer;
  transition: all 0.2s ease;
}

.custom-interval-row {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-top: 6px;
}

.custom-interval-input {
  flex: 1;
}

.unit-toggle {
  display: flex;
  gap: 4px;
  padding: 3px;
  border-radius: 8px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
}

.unit-btn {
  padding: 5px 10px;
  border-radius: 6px;
  border: none;
  background: transparent;
  color: var(--text-secondary);
  font-size: 11.5px;
  font-weight: 500;
  cursor: pointer;
  transition: all 0.15s ease;
}

.unit-btn.active {
  background: color-mix(in srgb, var(--accent-cyan-vivid) 16%, transparent);
  color: var(--accent-cyan-vivid);
  font-weight: 600;
}

.interval-btn:hover {
  background: var(--surface-hover);
  color: var(--text-primary);
}

.interval-btn.active {
  background: color-mix(in srgb, var(--accent-cyan-vivid) 12%, transparent);
  border-color: color-mix(in srgb, var(--accent-cyan-vivid) 30%, transparent);
  color: var(--accent-cyan-vivid);
  font-weight: 600;
}

.auto-group-row {
  display: flex;
  align-items: flex-start;
  gap: 10px;
}

.auto-group-row .switch {
  flex-shrink: 0;
  margin-top: 1px;
}

.auto-group-row .field-hint {
  line-height: 1.5;
}

.post-update-checks {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 8px;
}

.check-switch-item {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 10px;
  border-radius: 8px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  color: var(--text-primary);
  font-size: 11.5px;
  font-weight: 500;
  cursor: pointer;
}

.check-switch-item .switch {
  flex-shrink: 0;
}

.modal-footer {
  display: flex;
  justify-content: flex-end;
  gap: 10px;
  padding: 14px 20px;
  background: var(--surface-inset);
  border-top: 1px solid var(--border-subtle);
}

.btn-cancel {
  padding: 7px 14px;
  border-radius: 8px;
  background: transparent;
  border: 1px solid var(--border-normal);
  color: var(--text-secondary);
  font-size: 12px;
  cursor: pointer;
}

.btn-submit {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 7px 16px;
  border-radius: 8px;
  background: linear-gradient(135deg, color-mix(in srgb, var(--accent-cyan-vivid) 90%, transparent) 0%, rgba(79, 172, 254, 0.9) 100%);
  color: var(--text-on-cyan-grad);
  font-size: 12px;
  font-weight: 600;
  border: none;
  cursor: pointer;
  transition: all 0.2s ease;
}

.btn-submit:hover:not(:disabled) {
  filter: brightness(1.1);
}

.btn-submit:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}
</style>
