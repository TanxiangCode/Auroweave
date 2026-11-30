<template>
  <Teleport to="body">
    <div v-if="visible" class="modal-overlay" @click.self="emit('close')">
      <div class="modal-card glass-effect">
        <div class="modal-header">
          <h3>添加应用分流规则</h3>
          <button class="btn-close" @click="emit('close')" title="关闭 (Esc)">
            <BaseIcon name="X" :size="14" />
          </button>
        </div>

        <div class="modal-body">
          <!-- 上半区：一体化应用选择区（搜索已安装 + 本地选择 + 刷新整合） -->
          <section class="picker-section">
            <div class="picker-toolbar">
              <div class="installed-search-box">
                <BaseIcon name="Search" :size="13" class="search-icon" />
                <input
                  v-model="installedSearch"
                  type="text"
                  :placeholder="`搜索已安装应用（共 ${installedApps.length} 个）...`"
                />
                <button
                  v-if="installedSearch"
                  type="button"
                  class="btn-clear-mini"
                  title="清空搜索"
                  @click="installedSearch = ''"
                >
                  <BaseIcon name="X" :size="12" />
                </button>
              </div>

              <button
                type="button"
                class="btn-pick-local"
                :disabled="pickingLocal || submitting"
                title="打开系统文件选择器，手动挑选 .app 或可执行文件"
                @click="handlePickLocalApp"
              >
                <BaseIcon name="Folder" :size="14" />
                <span>{{ pickingLocal ? '选择中...' : '本地选择' }}</span>
              </button>

              <button
                type="button"
                class="btn-icon-refresh"
                :disabled="loadingInstalled"
                title="重新扫描本地已安装应用"
                @click="emit('refresh-installed')"
              >
                <BaseIcon name="RefreshCw" :size="13" :class="{ spinning: loadingInstalled }" />
              </button>
            </div>

            <!-- 按需出现的本地文件选中预览条 -->
            <div v-if="showLocalSelectedBar && selectedApp" class="local-selected-bar">
              <div class="local-icon-wrap">
                <img
                  v-if="selectedApp.icon_base64"
                  :src="selectedApp.icon_base64"
                  class="local-native-icon"
                  alt="app icon"
                />
                <BaseIcon v-else name="Layers" :size="15" />
              </div>
              <div class="local-meta">
                <div class="local-title">
                  <span class="local-name">{{ selectedApp.name }}</span>
                  <span v-if="selectedApp.name !== selectedApp.process_name" class="local-proc">
                    {{ selectedApp.process_name }}
                  </span>
                </div>
                <div class="local-path" :title="selectedApp.exe_path">{{ selectedApp.exe_path }}</div>
              </div>
              <button
                type="button"
                class="btn-clear-local"
                title="清除当前本地选择"
                @click="clearSelectedApp"
              >
                <BaseIcon name="X" :size="12" />
              </button>
            </div>

            <!-- 双列紧凑已安装应用网格 -->
            <div class="installed-grid-wrap">
              <div v-if="loadingInstalled && installedApps.length === 0" class="installed-empty">
                正在扫描本地已安装应用程序...
              </div>
              <div v-else-if="filteredInstalledApps.length === 0" class="installed-empty">
                {{
                  installedApps.length === 0
                    ? '未扫描到本地应用，可点击右上「本地选择」或在下方直接输入进程名'
                    : '未找到匹配的已安装应用'
                }}
              </div>
              <div v-else class="installed-grid">
                <button
                  v-for="app in filteredInstalledApps"
                  :key="`${app.process_name}::${app.exe_path}`"
                  type="button"
                  class="installed-card"
                  :class="{ active: processName.trim() === app.process_name }"
                  :title="`${app.name} (${app.process_name})\n${app.exe_path}`"
                  @click="applySelectedApp(app, 'installed')"
                >
                  <div class="card-icon-wrap">
                    <img
                      v-if="app.icon_base64"
                      :src="app.icon_base64"
                      class="card-native-icon"
                      alt="app icon"
                    />
                    <BaseIcon v-else name="Layers" :size="15" />
                  </div>
                  <div class="card-meta">
                    <span class="card-name">{{ app.name }}</span>
                    <span v-if="app.name !== app.process_name" class="card-proc">{{ app.process_name }}</span>
                  </div>
                  <span v-if="appRules[app.process_name]" class="item-rule-badge">
                    {{ groupDisplayName(appRules[app.process_name]) }}
                  </span>
                </button>
              </div>
            </div>
          </section>

          <!-- 下半区：紧凑并排规则配置栏 -->
          <section class="rule-config-section">
            <div class="rule-fields-row">
              <div class="form-group">
                <label class="form-label">进程名 (process_name)</label>
                <input
                  v-model="processName"
                  type="text"
                  class="form-input mono"
                  placeholder="如 Telegram、studio、chrome.exe、curl"
                  @keydown.enter.prevent="handleSubmit"
                />
              </div>

              <div class="form-group">
                <label class="form-label">出站策略</label>
                <OutboundSelector v-model="outboundTag" class="full-outbound-selector" />
              </div>
            </div>

            <div class="config-hint">
              <template v-if="showResolvedHint && selectedApp">
                已从「{{ selectedApp.name }}」自动解析实际进程名 <code>{{ selectedApp.process_name }}</code>（sing-box 按此匹配）
              </template>
              <template v-else-if="selectedApp && selectedApp.exe_path">
                <span class="hint-path" :title="selectedApp.exe_path">路径：{{ selectedApp.exe_path }}</span>
              </template>
              <template v-else>
                点选上方应用、点击「本地选择」或直接手动输入进程名
              </template>
            </div>
          </section>
        </div>

        <div class="modal-footer">
          <button type="button" class="btn-modal-cancel" @click="emit('close')">取消</button>
          <button
            type="button"
            class="btn-modal-submit"
            :disabled="!canSubmit || submitting"
            @click="handleSubmit"
          >
            {{ submitting ? '保存中...' : '保存规则' }}
          </button>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from "vue";
import BaseIcon from "@/components/common/BaseIcon.vue";
import OutboundSelector from "./OutboundSelector.vue";
import { pickLocalApp, type InstalledAppItem } from "@/api/ipc/routing";
import { useToast } from "@/composables/useToast";
import { groupDisplayName } from "@/utils/region";

const props = defineProps<{
  visible: boolean;
  installedApps: InstalledAppItem[];
  loadingInstalled: boolean;
  appRules: Record<string, string>;
}>();

const emit = defineEmits<{
  (e: "close"): void;
  (
    e: "submit",
    payload: { processName: string; outboundTag: string; resolvedApp?: InstalledAppItem | null }
  ): Promise<void> | void;
  (e: "refresh-installed"): void;
}>();

const toast = useToast();

const installedSearch = ref("");
const processName = ref("");
const outboundTag = ref("proxy");
const selectedApp = ref<InstalledAppItem | null>(null);
const selectedSource = ref<"installed" | "local" | null>(null);
const pickingLocal = ref(false);
const submitting = ref(false);

function handleKeydown(e: KeyboardEvent) {
  if (e.key === "Escape" && props.visible) {
    emit("close");
  }
}

// 弹窗打开时重置为干净状态并挂载 Esc 关闭监听
watch(
  () => props.visible,
  (val) => {
    if (val) {
      installedSearch.value = "";
      processName.value = "";
      outboundTag.value = "proxy";
      selectedApp.value = null;
      selectedSource.value = null;
      pickingLocal.value = false;
      submitting.value = false;
      window.addEventListener("keydown", handleKeydown);
    } else {
      window.removeEventListener("keydown", handleKeydown);
    }
  }
);

onUnmounted(() => {
  window.removeEventListener("keydown", handleKeydown);
});

const filteredInstalledApps = computed(() => {
  const q = installedSearch.value.trim().toLowerCase();
  if (!q) return props.installedApps;
  return props.installedApps.filter((app) => {
    return (
      app.name.toLowerCase().includes(q) ||
      app.process_name.toLowerCase().includes(q) ||
      app.exe_path.toLowerCase().includes(q)
    );
  });
});

// 通过「本地选择」挑选的应用，若当前未呈现在过滤后的网格中，或用户从本地文件选定，则展示本地预览条
const showLocalSelectedBar = computed(() => {
  if (!selectedApp.value || selectedSource.value !== "local") return false;
  return true;
});

const showResolvedHint = computed(() => {
  if (!selectedApp.value) return false;
  return (
    selectedApp.value.process_name === processName.value.trim() &&
    selectedApp.value.name.toLowerCase() !== selectedApp.value.process_name.toLowerCase()
  );
});

const canSubmit = computed(() => {
  const proc = processName.value.trim();
  const out = outboundTag.value.trim();
  return proc.length > 0 && out.length > 0 && out !== "default";
});

function applySelectedApp(app: InstalledAppItem, source: "installed" | "local") {
  selectedApp.value = app;
  selectedSource.value = source;
  processName.value = app.process_name;
  // 若该进程已绑定规则则回填，便于直接修改；否则默认走 proxy
  outboundTag.value = props.appRules[app.process_name] || "proxy";
}

function clearSelectedApp() {
  if (selectedApp.value && processName.value.trim() === selectedApp.value.process_name) {
    processName.value = "";
  }
  selectedApp.value = null;
  selectedSource.value = null;
}

async function handlePickLocalApp() {
  if (pickingLocal.value) return;
  pickingLocal.value = true;
  try {
    const res = await pickLocalApp();
    if (!res.success) {
      toast.error("选择应用失败", res.error || "无法解析所选应用");
      return;
    }
    if (res.data) {
      applySelectedApp(res.data, "local");
    }
  } catch (err: any) {
    toast.error("选择应用失败", err?.message || "无法打开系统文件选择框");
  } finally {
    pickingLocal.value = false;
  }
}

async function handleSubmit() {
  if (!canSubmit.value || submitting.value) return;
  submitting.value = true;
  try {
    const cleanProc = processName.value.trim();
    const matchedMeta =
      selectedApp.value && selectedApp.value.process_name === cleanProc
        ? selectedApp.value
        : props.installedApps.find((item) => item.process_name === cleanProc) || null;
    await emit("submit", {
      processName: cleanProc,
      outboundTag: outboundTag.value.trim(),
      resolvedApp: matchedMeta,
    });
  } finally {
    submitting.value = false;
  }
}
</script>

<style scoped>
/* 遮罩层级需严格低于 OutboundSelector Teleport 弹层（z-index: 100000） */
.modal-overlay {
  position: fixed;
  inset: 0;
  background: rgba(0, 0, 0, 0.7);
  backdrop-filter: blur(10px);
  z-index: 9000;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 16px;
}

.modal-card {
  width: 560px;
  max-width: calc(100vw - 32px);
  max-height: 86vh;
  background: var(--surface-deep);
  border: 1px solid var(--border-normal);
  border-radius: 14px;
  box-shadow: 0 20px 50px rgba(0, 0, 0, 0.7);
  overflow: hidden;
  display: flex;
  flex-direction: column;
  animation: popIn 0.2s cubic-bezier(0.4, 0, 0.2, 1);
}

@keyframes popIn {
  from { opacity: 0; transform: scale(0.95); }
  to { opacity: 1; transform: scale(1); }
}

.modal-header {
  padding: 14px 20px;
  display: flex;
  justify-content: space-between;
  align-items: center;
  border-bottom: 1px solid var(--border-normal);
  flex-shrink: 0;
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
  cursor: pointer;
  padding: 4px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.btn-close:hover {
  color: var(--text-primary);
}

.modal-body {
  padding: 16px 20px;
  display: flex;
  flex-direction: column;
  gap: 14px;
  overflow-y: auto;
}

.picker-section {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.picker-toolbar {
  display: flex;
  align-items: center;
  gap: 8px;
}

.installed-search-box {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 6px 10px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  border-radius: 8px;
}

.installed-search-box:focus-within {
  border-color: color-mix(in srgb, var(--accent-cyan-vivid) 50%, transparent);
}

.search-icon {
  opacity: 0.6;
  flex-shrink: 0;
}

.installed-search-box input {
  flex: 1;
  min-width: 0;
  background: transparent;
  border: none;
  outline: none;
  color: var(--text-primary);
  font-size: 12px;
}

.installed-search-box input::placeholder {
  color: var(--text-tertiary);
}

.btn-clear-mini {
  background: transparent;
  border: none;
  color: var(--text-tertiary);
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  padding: 0;
}

.btn-pick-local {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 6px 11px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  border-radius: 8px;
  color: var(--text-primary);
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  transition: all 0.15s ease;
  flex-shrink: 0;
  white-space: nowrap;
}

.btn-pick-local:hover:not(:disabled) {
  background: var(--surface-hover);
  border-color: var(--accent-cyan-vivid);
  color: var(--accent-cyan-vivid);
}

.btn-pick-local:disabled {
  opacity: 0.6;
  cursor: not-allowed;
}

.btn-icon-refresh {
  width: 30px;
  height: 30px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  border-radius: 8px;
  color: var(--text-secondary);
  cursor: pointer;
  flex-shrink: 0;
  transition: all 0.15s ease;
}

.btn-icon-refresh:hover:not(:disabled) {
  background: var(--surface-hover);
  color: var(--text-primary);
}

.btn-icon-refresh:disabled {
  opacity: 0.6;
  cursor: not-allowed;
}

.local-selected-bar {
  display: flex;
  align-items: center;
  gap: 9px;
  padding: 7px 10px;
  border-radius: 8px;
  background: color-mix(in srgb, var(--accent-cyan-vivid) 8%, transparent);
  border: 1px solid color-mix(in srgb, var(--accent-cyan-vivid) 32%, transparent);
}

.local-icon-wrap {
  width: 26px;
  height: 26px;
  border-radius: 6px;
  background: var(--surface-raised);
  display: flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.local-native-icon {
  width: 20px;
  height: 20px;
  object-fit: contain;
  border-radius: 4px;
}

.local-meta {
  min-width: 0;
  flex: 1;
  display: flex;
  flex-direction: column;
  gap: 1px;
}

.local-title {
  display: flex;
  align-items: baseline;
  gap: 6px;
  min-width: 0;
}

.local-name {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-primary);
}

.local-proc {
  font-size: 10.5px;
  color: var(--accent-cyan-vivid);
  font-family: monospace;
}

.local-path {
  font-size: 10.5px;
  color: var(--text-tertiary);
  font-family: monospace;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.btn-clear-local {
  background: transparent;
  border: none;
  color: var(--text-tertiary);
  cursor: pointer;
  padding: 3px;
  display: inline-flex;
  align-items: center;
}

.btn-clear-local:hover {
  color: var(--text-primary);
}

.installed-grid-wrap {
  min-height: 150px;
  max-height: 230px;
  overflow-y: auto;
  padding: 6px;
  background: var(--surface-inset);
  border: 1px solid var(--border-subtle);
  border-radius: 10px;
}

.installed-empty {
  height: 136px;
  display: flex;
  align-items: center;
  justify-content: center;
  text-align: center;
  padding: 0 16px;
  font-size: 12px;
  color: var(--text-tertiary);
}

.installed-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 6px;
}

.installed-card {
  display: flex;
  align-items: center;
  gap: 8px;
  height: 46px;
  padding: 6px 9px;
  border-radius: 8px;
  background: transparent;
  border: 1px solid transparent;
  color: var(--text-primary);
  cursor: pointer;
  text-align: left;
  transition: all 0.12s ease;
  min-width: 0;
}

.installed-card:hover {
  background: var(--surface-hover);
  border-color: var(--border-subtle);
}

.installed-card.active {
  background: color-mix(in srgb, var(--accent-cyan-vivid) 12%, transparent);
  border-color: color-mix(in srgb, var(--accent-cyan-vivid) 50%, transparent);
}

.card-icon-wrap {
  width: 26px;
  height: 26px;
  border-radius: 6px;
  background: var(--surface-raised);
  display: flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.card-native-icon {
  width: 20px;
  height: 20px;
  object-fit: contain;
  border-radius: 4px;
}

.card-meta {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  justify-content: center;
  gap: 1px;
}

.card-name {
  font-size: 12px;
  font-weight: 500;
  color: var(--text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.card-proc {
  font-size: 10px;
  color: var(--text-tertiary);
  font-family: monospace;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.item-rule-badge {
  font-size: 10px;
  padding: 1px 6px;
  border-radius: 5px;
  background: color-mix(in srgb, var(--accent-cyan-vivid) 14%, transparent);
  color: var(--accent-cyan-vivid);
  flex-shrink: 0;
  max-width: 72px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.rule-config-section {
  padding-top: 12px;
  border-top: 1px solid var(--border-subtle);
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.rule-fields-row {
  display: grid;
  grid-template-columns: minmax(0, 1fr) 188px;
  gap: 12px;
  align-items: start;
}

.form-group {
  display: flex;
  flex-direction: column;
  gap: 5px;
  min-width: 0;
}

.form-label {
  font-size: 11.5px;
  color: var(--text-secondary);
  font-weight: 500;
}

.form-input {
  height: 32px;
  box-sizing: border-box;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  border-radius: 8px;
  padding: 0 10px;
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

.full-outbound-selector {
  width: 100%;
  min-width: 0;
}

.config-hint {
  font-size: 11px;
  color: var(--text-tertiary);
  line-height: 1.4;
  min-height: 16px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.config-hint code {
  font-family: monospace;
  color: var(--accent-cyan-vivid);
  background: color-mix(in srgb, var(--accent-cyan-vivid) 10%, transparent);
  padding: 1px 5px;
  border-radius: 4px;
}

.hint-path {
  font-family: monospace;
}

.modal-footer {
  padding: 13px 20px;
  border-top: 1px solid var(--border-normal);
  display: flex;
  justify-content: flex-end;
  gap: 10px;
  flex-shrink: 0;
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

.spinning {
  animation: spin 1s linear infinite;
}

@keyframes spin {
  from { transform: rotate(0deg); }
  to { transform: rotate(360deg); }
}

@media (max-width: 520px) {
  .installed-grid {
    grid-template-columns: 1fr;
  }

  .rule-fields-row {
    grid-template-columns: 1fr;
  }
}
</style>
