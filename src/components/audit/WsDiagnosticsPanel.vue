<template>
  <div class="ws-diag-panel">
    <!-- 顶部标题与模式操作 -->
    <div class="ws-header">
      <div class="ws-title-group">
        <span class="ws-title">WebSocket 长连接质量诊断</span>
        <span class="ws-sub">仅诊断与归因，不自动切组、不写入通用选路统计</span>
      </div>
      <div class="ws-actions">
        <button class="btn-secondary" :disabled="running" @click="runSelfTest">
          本地协议自检
        </button>
        <button
          v-if="!running"
          class="btn-primary"
          :disabled="!canRunRemote"
          @click="runQuick"
        >
          快速检查（当前 vs 备选）
        </button>
        <button
          v-if="!running"
          class="btn-accent"
          :disabled="!canRunRemote"
          @click="runLong"
        >
          长连接检查（{{ longDurationSecs }}s）
        </button>
        <button v-if="running" class="btn-danger" @click="handleCancel">
          取消诊断
        </button>
        <button
          v-if="report && !running"
          class="btn-secondary"
          @click="handleExport"
        >
          导出脱敏报告
        </button>
      </div>
    </div>

    <!-- 配置栏：受控 WSS 服务 + 目标分组/节点 + 长测参数 -->
    <div class="ws-config-grid">
      <div class="cfg-field full">
        <label class="cfg-label">
          受控 WSS 探测服务地址
          <span class="cfg-tag" :class="savedTargetUrl ? 'ok' : 'muted'">
            {{ savedTargetUrl ? "已配置" : "未配置（仅本地自检与时间线可用）" }}
          </span>
        </label>
        <div class="cfg-input-row">
          <input
            v-model="targetUrlInput"
            class="cfg-input"
            type="text"
            placeholder="填写自建受控 WSS 地址（仅支持 wss 协议，不含凭据）"
            :disabled="running"
          />
          <button
            class="btn-secondary"
            :disabled="running || savingUrl"
            @click="saveTargetUrl"
          >
            {{ savingUrl ? "保存中…" : "保存地址" }}
          </button>
        </div>
        <p class="cfg-hint">
          隐私提示：探测服务方可见当前出口 IP；不预设公共回显站或真实模型入口，导出报告自动剥离查询参数与分组明文。
        </p>
      </div>

      <div class="cfg-field">
        <label class="cfg-label">目标策略分组</label>
        <select v-model="selectedGroup" class="cfg-select" :disabled="running" @change="onGroupChange">
          <option v-for="g in groupOptions" :key="g.tag" :value="g.tag">
            {{ groupDisplayName(g.tag) }}（当前：{{ g.now || "未选" }}）
          </option>
        </select>
      </div>

      <div class="cfg-field">
        <label class="cfg-label">当前出口节点</label>
        <select v-model="currentNode" class="cfg-select" :disabled="running">
          <option v-for="n in nodeOptions" :key="n" :value="n">
            {{ n }}
          </option>
        </select>
      </div>

      <div class="cfg-field">
        <label class="cfg-label">对照备选节点（快速检查）</label>
        <select v-model="backupNode" class="cfg-select" :disabled="running">
          <option value="">不对照备选</option>
          <option
            v-for="n in backupNodeOptions"
            :key="n"
            :value="n"
          >
            {{ n }}
          </option>
        </select>
      </div>

      <div class="cfg-field">
        <label class="cfg-label">长连接参数</label>
        <div class="cfg-inline">
          <select v-model.number="longDurationSecs" class="cfg-select compact" :disabled="running">
            <option :value="90">静默 / 心跳 90 秒</option>
            <option :value="300">静默 / 心跳 300 秒</option>
          </select>
          <label class="cfg-check">
            <input type="checkbox" v-model="includeLargePayload" :disabled="running" />
            <span>含 64 KiB 大包</span>
          </label>
        </div>
      </div>
    </div>

    <!-- 运行中提示 -->
    <div v-if="running" class="running-banner">
      <span class="spinner"></span>
      <span>{{ runningHint }}</span>
    </div>

    <!-- 诊断报告 -->
    <div v-if="report" class="ws-report">
      <!-- 三问结论 -->
      <div class="three-q-grid">
        <div class="q-card" :class="report.can_connect">
          <span class="q-title">1. 能否建连</span>
          <span class="q-val">{{ statusText(report.can_connect) }}</span>
        </div>
        <div class="q-card" :class="report.can_interact">
          <span class="q-title">2. 能否完成交互</span>
          <span class="q-val">{{ statusText(report.can_interact) }}</span>
        </div>
        <div class="q-card" :class="report.can_reuse">
          <span class="q-title">3. 能否长连接复用</span>
          <span class="q-val">{{ statusText(report.can_reuse) }}</span>
        </div>
      </div>

      <div class="verdict-bar">
        <strong>综合结论：</strong>{{ report.verdict_summary }}
        <span class="meta-host">目标主机：{{ report.target_host }}</span>
      </div>

      <!-- 节点分阶段耗时与明细 -->
      <div class="nodes-grid">
        <div v-for="node in report.nodes" :key="node.role + node.node_tag" class="node-card">
          <div class="node-head">
            <span class="role-badge" :class="node.role">{{ roleText(node.role) }}</span>
            <span class="node-name">{{ node.node_tag }}</span>
          </div>

          <template v-if="node.quick">
            <div class="stage-rows">
              <div class="stage-item">
                <span>同源 HTTPS 健康</span>
                <strong>{{ node.quick.https_health_ok ? `204/200 (${node.quick.https_health_ms ?? 0}ms)` : "不可达" }}</strong>
              </div>
              <div class="stage-item">
                <span>本地 TCP / CONNECT</span>
                <strong>{{ fmtMs(node.quick.timings.local_tcp_ms) }} / {{ fmtMs(node.quick.timings.connect_ack_ms) }}</strong>
              </div>
              <div class="stage-item">
                <span>代理确认后到 TLS 就绪</span>
                <strong>{{ fmtMs(node.quick.timings.connect_to_tls_ms) }}</strong>
              </div>
              <div class="stage-item">
                <span>WebSocket 升级 (101)</span>
                <strong>{{ node.quick.ws_upgraded ? fmtMs(node.quick.timings.ws_upgrade_ms) : `失败${node.quick.http_status ? ` (HTTP ${node.quick.http_status})` : ""}` }}</strong>
              </div>
              <div class="stage-item">
                <span>随机 Pong / 数据回显</span>
                <strong>
                  {{ node.quick.pong_matched ? fmtMs(node.quick.pong_ms) : "失败" }}
                  /
                  {{ node.quick.echo_ok ? fmtMs(node.quick.echo_ms) : "失败" }}
                </strong>
              </div>
              <div v-if="node.quick.large_payload_ok !== undefined && node.quick.large_payload_ok !== null" class="stage-item">
                <span>64 KiB 大包回显</span>
                <strong>{{ node.quick.large_payload_ok ? "通过" : "失败" }}</strong>
              </div>
            </div>
            <p v-if="node.quick.invalid_reason" class="node-err invalid">
              作废原因：{{ node.quick.invalid_reason }}
            </p>
            <p v-else-if="node.quick.error" class="node-err">
              {{ node.quick.error }}
              <span v-if="node.quick.close_code">（对端关闭码 {{ node.quick.close_code }}）</span>
              <span v-else-if="node.quick.local_abnormal_close">（本地观测 1006 异常断开）</span>
            </p>
          </template>

          <template v-if="node.long_conn">
            <div class="long-branches">
              <div class="branch-box" :class="node.long_conn.silent.recovery_ok ? 'ok' : 'fail'">
                <div class="branch-title">静默分支（{{ node.long_conn.duration_secs }}s 无心跳）</div>
                <div class="branch-stat">
                  {{ node.long_conn.silent.recovery_ok ? `恢复成功 (${node.long_conn.silent.recovery_ms ?? 0}ms)` : (node.long_conn.silent.error || "恢复失败") }}
                </div>
                <div v-if="node.long_conn.silent.non_silent_detected" class="branch-warn">
                  检测到 {{ node.long_conn.silent.unexpected_frames }} 个意外帧（标记为非静默）
                </div>
              </div>
              <div class="branch-box" :class="node.long_conn.keepalive.recovery_ok ? 'ok' : 'fail'">
                <div class="branch-title">心跳分支（每 20s Ping）</div>
                <div class="branch-stat">
                  {{ node.long_conn.keepalive.recovery_ok ? `恢复成功 (${node.long_conn.keepalive.recovery_ms ?? 0}ms)` : (node.long_conn.keepalive.error || "恢复失败") }}
                </div>
                <div class="branch-sub">
                  Ping/Pong：{{ node.long_conn.keepalive.pongs_matched }} / {{ node.long_conn.keepalive.pings_sent }}
                </div>
              </div>
            </div>
          </template>
        </div>
      </div>

      <!-- 归因建议 -->
      <div v-if="report.diagnosis.length > 0" class="advice-list">
        <div
          v-for="(item, idx) in report.diagnosis"
          :key="idx"
          class="advice-item"
          :class="item.severity"
        >
          <div class="advice-title">{{ item.title }}</div>
          <div class="advice-detail">{{ item.detail }}</div>
        </div>
      </div>
    </div>

    <!-- Phase 1：本机连接时间线（最近 30 分钟，零公网流量） -->
    <div class="timeline-section">
      <div class="timeline-head">
        <span class="timeline-title">本机连接时间线（最近 30 分钟 · 零公网流量）</span>
        <button class="btn-link" @click="loadTimeline">刷新时间线</button>
      </div>
      <div v-if="timeline.length === 0" class="timeline-empty">
        最近 30 分钟内暂无内核重启、换网、分组切换或连接清理记录。
      </div>
      <div v-else class="timeline-list">
        <div v-for="ev in timeline.slice(0, 20)" :key="ev.id" class="timeline-row">
          <span class="tl-time">{{ formatClock(ev.timestamp_ms) }}</span>
          <span class="tl-kind" :class="ev.kind">{{ kindLabel(ev.kind) }}</span>
          <span class="tl-detail">{{ ev.detail }}</span>
          <span v-if="ev.affected_connection_ids && ev.affected_connection_ids.length" class="tl-ids">
            命中 {{ ev.affected_connection_ids.length }} 条连接
          </span>
        </div>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { ref, computed, onMounted } from "vue";
import { getProxyGroups, getGroupNodes } from "@/api/ipc/proxy";
import {
  getConnectionTimeline,
  runWsDiagnostic,
  cancelWsDiagnostic,
  exportSanitizedWsReport,
  type TimelineEvent,
  type TimelineEventKind,
  type WsDiagReport,
} from "@/api/ipc/ws-diag";
import { useSettingsStore } from "@/stores/settings.store";
import { useToast } from "@/composables/useToast";
import { groupDisplayName } from "@/utils/region";

const settingsStore = useSettingsStore();
const toast = useToast();

interface GroupOption {
  tag: string;
  now: string;
}

const groupOptions = ref<GroupOption[]>([]);
const selectedGroup = ref<string>("proxy");
const nodeOptions = ref<string[]>([]);
const currentNode = ref<string>("");
const backupNode = ref<string>("");

const targetUrlInput = ref<string>("");
const savedTargetUrl = computed(() => (settingsStore.settings.ws_diag_target_url || "").trim());
const savingUrl = ref(false);

const longDurationSecs = ref<number>(90);
const includeLargePayload = ref<boolean>(false);

const running = ref(false);
const runningHint = ref("");
const report = ref<WsDiagReport | null>(null);
const timeline = ref<TimelineEvent[]>([]);

const backupNodeOptions = computed(() =>
  nodeOptions.value.filter((n) => n !== currentNode.value)
);

const canRunRemote = computed(
  () => Boolean((targetUrlInput.value.trim() || savedTargetUrl.value) && currentNode.value)
);

async function loadGroupsAndNodes() {
  try {
    const res = await getProxyGroups();
    if (res.success && res.data) {
      groupOptions.value = res.data.map((g) => ({ tag: g.tag, now: g.now || "" }));
      if (
        !groupOptions.value.some((g) => g.tag === selectedGroup.value) &&
        groupOptions.value.length > 0
      ) {
        selectedGroup.value = groupOptions.value[0].tag;
      }
      await loadNodesForGroup(selectedGroup.value);
    }
  } catch {}
}

async function loadNodesForGroup(groupTag: string) {
  if (!groupTag) return;
  try {
    const res = await getGroupNodes(groupTag);
    if (res.success && res.data) {
      const leafTags = res.data
        .filter((n) => !["direct", "block", "auto", "balance"].includes(n.tag))
        .map((n) => n.tag);
      nodeOptions.value = leafTags;
      const g = groupOptions.value.find((item) => item.tag === groupTag);
      currentNode.value =
        g && leafTags.includes(g.now) ? g.now : leafTags[0] || "";
      backupNode.value =
        leafTags.find((t) => t !== currentNode.value) || "";
    }
  } catch {}
}

function onGroupChange() {
  loadNodesForGroup(selectedGroup.value);
}

async function loadTimeline() {
  const res = await getConnectionTimeline(30);
  if (res.success && res.data) {
    timeline.value = res.data;
  }
}

async function saveTargetUrl() {
  savingUrl.value = true;
  try {
    const trimmed = targetUrlInput.value.trim();
    const ok = await settingsStore.updateSettings({
      ws_diag_target_url: trimmed || null,
    });
    if (ok) {
      toast.success("已保存", trimmed ? "受控 WSS 诊断地址已更新" : "已清空受控 WSS 诊断地址");
    } else {
      toast.error("保存失败", "未能更新诊断地址");
    }
  } finally {
    savingUrl.value = false;
  }
}

async function runSelfTest() {
  running.value = true;
  runningHint.value = "正在执行本地回环协议自检（握手、随机 Pong、回显与 64 KiB 大包）…";
  try {
    const res = await runWsDiagnostic({ mode: "self_test", include_large_payload: true });
    if (res.success && res.data) {
      report.value = res.data;
      toast.success("本地协议自检完成", res.data.verdict_summary);
    } else {
      toast.error("自检失败", res.error || "未知异常");
    }
  } finally {
    running.value = false;
    await loadTimeline();
  }
}

async function runQuick() {
  running.value = true;
  runningHint.value = `正在经独立探测面测试 [${currentNode.value}]${backupNode.value ? ` 与备选 [${backupNode.value}]` : ""}…`;
  try {
    const res = await runWsDiagnostic({
      mode: "quick",
      target_url: targetUrlInput.value.trim() || savedTargetUrl.value,
      group_tag: selectedGroup.value,
      current_node: currentNode.value,
      backup_node: backupNode.value || null,
      include_large_payload: includeLargePayload.value,
    });
    if (res.success && res.data) {
      report.value = res.data;
    } else {
      toast.error("快速检查失败", res.error || "未知异常");
    }
  } finally {
    running.value = false;
    await loadTimeline();
  }
}

async function runLong() {
  running.value = true;
  runningHint.value = `正在对 [${currentNode.value}] 执行 ${longDurationSecs.value}s 双分支长连接检查（静默 + 每 20s 心跳）…`;
  try {
    const res = await runWsDiagnostic({
      mode: "long",
      target_url: targetUrlInput.value.trim() || savedTargetUrl.value,
      group_tag: selectedGroup.value,
      current_node: currentNode.value,
      duration_secs: longDurationSecs.value,
      include_large_payload: includeLargePayload.value,
    });
    if (res.success && res.data) {
      report.value = res.data;
    } else {
      toast.error("长连接检查失败", res.error || "未知异常");
    }
  } finally {
    running.value = false;
    await loadTimeline();
  }
}

async function handleCancel() {
  await cancelWsDiagnostic();
  toast.info("已发送取消信号", "正在中断诊断连接并释放并发许可");
}

async function handleExport() {
  if (!report.value) return;
  const res = await exportSanitizedWsReport(report.value);
  if (!res.success || !res.data) {
    toast.error("导出失败", res.error || "序列化失败");
    return;
  }
  const blob = new Blob([res.data], { type: "application/json" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = `auroweave-ws-diag-${new Date().toISOString().slice(0, 19).replace(/:/g, "-")}.json`;
  a.click();
  URL.revokeObjectURL(url);
  toast.success("导出完成", "脱敏诊断报告已下载");
}

function statusText(s: string): string {
  if (s === "pass") return "通过";
  if (s === "slow") return "偏慢 / 降级";
  if (s === "fail") return "失败";
  return "未测 / 未知";
}

function roleText(role: string): string {
  if (role === "current") return "当前出口";
  if (role === "backup") return "备选出口";
  return "本地自检";
}

function fmtMs(v?: number): string {
  return v !== undefined && v !== null ? `${v} ms` : "—";
}

function kindLabel(k: TimelineEventKind): string {
  switch (k) {
    case "kernel_lifecycle": return "内核实例";
    case "network_change": return "网络变更";
    case "group_switch": return "分组切换";
    case "connection_cleanup": return "连接清理";
    case "ws_diag_run": return "WS 诊断";
    default: return k;
  }
}

function formatClock(ms: number): string {
  return new Date(ms).toLocaleTimeString("zh-CN", { hour12: false });
}

onMounted(async () => {
  targetUrlInput.value = savedTargetUrl.value;
  await Promise.all([loadGroupsAndNodes(), loadTimeline()]);
});
</script>

<style scoped>
.ws-diag-panel {
  display: flex;
  flex-direction: column;
  gap: 14px;
  padding: 14px;
  border-radius: 12px;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
}

.ws-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}

.ws-title-group {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.ws-title {
  font-size: 13.5px;
  font-weight: 600;
  color: var(--text-primary);
}

.ws-sub {
  font-size: 11px;
  color: var(--text-tertiary);
}

.ws-actions {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}

.btn-primary,
.btn-secondary,
.btn-accent,
.btn-danger {
  padding: 6px 11px;
  border-radius: 7px;
  font-size: 11.5px;
  font-weight: 500;
  cursor: pointer;
  border: 1px solid transparent;
  transition: all 0.15s;
}

.btn-primary {
  background: color-mix(in srgb, var(--accent-cyan-vivid) 16%, transparent);
  border-color: color-mix(in srgb, var(--accent-cyan-vivid) 45%, transparent);
  color: var(--accent-cyan-vivid);
}

.btn-accent {
  background: color-mix(in srgb, var(--accent-purple) 16%, transparent);
  border-color: color-mix(in srgb, var(--accent-purple) 45%, transparent);
  color: var(--accent-purple);
}

.btn-secondary {
  background: var(--surface-deep);
  border-color: var(--border-normal);
  color: var(--text-secondary);
}

.btn-danger {
  background: color-mix(in srgb, var(--status-danger) 15%, transparent);
  border-color: color-mix(in srgb, var(--status-danger) 45%, transparent);
  color: var(--status-danger);
}

button:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.ws-config-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(190px, 1fr));
  gap: 10px;
}

.cfg-field {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.cfg-field.full {
  grid-column: 1 / -1;
}

.cfg-label {
  font-size: 11px;
  color: var(--text-secondary);
  display: flex;
  align-items: center;
  gap: 8px;
}

.cfg-tag {
  font-size: 10px;
  padding: 1px 6px;
  border-radius: 4px;
}

.cfg-tag.ok {
  background: rgba(16, 185, 129, 0.14);
  color: var(--accent-green);
}

.cfg-tag.muted {
  background: var(--surface-deep);
  color: var(--text-tertiary);
}

.cfg-input-row,
.cfg-inline {
  display: flex;
  align-items: center;
  gap: 8px;
}

.cfg-input,
.cfg-select {
  flex: 1;
  min-width: 0;
  padding: 6px 9px;
  border-radius: 7px;
  background: var(--surface-deep);
  border: 1px solid var(--border-normal);
  color: var(--text-primary);
  font-size: 11.5px;
}

.cfg-select.compact {
  flex: 0 1 150px;
}

.cfg-check {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11px;
  color: var(--text-secondary);
  white-space: nowrap;
}

.cfg-hint {
  margin: 0;
  font-size: 10.5px;
  color: var(--text-tertiary);
}

.running-banner {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 12px;
  border-radius: 8px;
  background: color-mix(in srgb, var(--accent-cyan-vivid) 10%, transparent);
  color: var(--accent-cyan-vivid);
  font-size: 12px;
}

.spinner {
  width: 12px;
  height: 12px;
  border: 2px solid currentColor;
  border-top-color: transparent;
  border-radius: 50%;
  animation: spin 0.8s linear infinite;
}

@keyframes spin {
  to { transform: rotate(360deg); }
}

.ws-report {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.three-q-grid {
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  gap: 10px;
}

.q-card {
  padding: 10px 12px;
  border-radius: 8px;
  background: var(--surface-deep);
  border: 1px solid var(--border-normal);
  display: flex;
  justify-content: space-between;
  align-items: center;
  font-size: 12px;
}

.q-card.pass { border-color: rgba(16, 185, 129, 0.45); color: var(--accent-green); }
.q-card.slow { border-color: rgba(245, 158, 11, 0.5); color: #f59e0b; }
.q-card.fail { border-color: rgba(239, 68, 68, 0.5); color: var(--status-danger); }

.q-title { color: var(--text-secondary); font-size: 11px; }
.q-val { font-weight: 600; }

.verdict-bar {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 10px;
  padding: 8px 12px;
  border-radius: 8px;
  background: var(--surface-deep);
  font-size: 12px;
  color: var(--text-primary);
}

.meta-host {
  font-size: 11px;
  color: var(--text-tertiary);
  font-family: monospace;
}

.nodes-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(260px, 1fr));
  gap: 10px;
}

.node-card {
  padding: 10px 12px;
  border-radius: 8px;
  background: var(--surface-deep);
  border: 1px solid var(--border-normal);
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.node-head {
  display: flex;
  align-items: center;
  gap: 8px;
}

.role-badge {
  font-size: 10px;
  padding: 2px 6px;
  border-radius: 4px;
  background: color-mix(in srgb, var(--accent-cyan-vivid) 16%, transparent);
  color: var(--accent-cyan-vivid);
}

.role-badge.backup {
  background: color-mix(in srgb, var(--accent-purple) 16%, transparent);
  color: var(--accent-purple);
}

.node-name {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.stage-rows {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.stage-item {
  display: flex;
  justify-content: space-between;
  font-size: 11px;
  color: var(--text-secondary);
}

.stage-item strong {
  color: var(--text-primary);
  font-variant-numeric: tabular-nums;
}

.node-err {
  margin: 0;
  font-size: 11px;
  color: var(--status-danger);
}

.node-err.invalid {
  color: #f59e0b;
}

.long-branches {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 8px;
}

.branch-box {
  padding: 8px;
  border-radius: 6px;
  border: 1px solid var(--border-normal);
  font-size: 11px;
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.branch-box.ok { border-color: rgba(16, 185, 129, 0.45); }
.branch-box.fail { border-color: rgba(239, 68, 68, 0.45); }
.branch-title { font-weight: 600; color: var(--text-primary); }
.branch-stat { color: var(--text-secondary); }
.branch-warn { color: #f59e0b; font-size: 10.5px; }
.branch-sub { color: var(--text-tertiary); font-size: 10.5px; }

.advice-list {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.advice-item {
  padding: 8px 10px;
  border-radius: 7px;
  border-left: 3px solid var(--border-strong);
  background: var(--surface-deep);
  font-size: 11.5px;
}

.advice-item.ok { border-left-color: var(--accent-green); }
.advice-item.warn { border-left-color: #f59e0b; }
.advice-item.error { border-left-color: var(--status-danger); }
.advice-item.info { border-left-color: var(--accent-cyan-vivid); }

.advice-title { font-weight: 600; color: var(--text-primary); margin-bottom: 2px; }
.advice-detail { color: var(--text-secondary); line-height: 1.45; }

.timeline-section {
  border-top: 1px solid var(--border-normal);
  padding-top: 10px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.timeline-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
}

.timeline-title {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-secondary);
}

.btn-link {
  background: transparent;
  border: none;
  color: var(--accent-cyan-vivid);
  font-size: 11px;
  cursor: pointer;
}

.timeline-empty {
  font-size: 11px;
  color: var(--text-tertiary);
}

.timeline-list {
  display: flex;
  flex-direction: column;
  gap: 5px;
  max-height: 180px;
  overflow-y: auto;
}

.timeline-row {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 11px;
  color: var(--text-secondary);
}

.tl-time {
  font-family: monospace;
  color: var(--text-tertiary);
  flex-shrink: 0;
}

.tl-kind {
  font-size: 10px;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--surface-deep);
  flex-shrink: 0;
}

.tl-kind.kernel_lifecycle { color: var(--status-danger); }
.tl-kind.network_change { color: #f59e0b; }
.tl-kind.group_switch { color: var(--accent-cyan-vivid); }
.tl-kind.connection_cleanup { color: var(--accent-purple); }

.tl-detail {
  flex: 1;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.tl-ids {
  font-size: 10px;
  color: var(--text-tertiary);
  flex-shrink: 0;
}
</style>
