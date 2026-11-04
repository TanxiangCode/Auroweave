<script setup lang="ts">
/**
 * 左翼控制区
 * 作者: TanXiang
 *
 * 包含：流量接管三态切换（仅代理/系统代理/TUN）+ 分流规则三态切换 + 仅代理端口与IP展示
 */
import { ref, computed, onMounted, watch } from "vue";
import BaseIcon from "@/components/common/BaseIcon.vue";
import { systemGetLanIp } from "@/api/ipc/settings";
import { useToast } from "@/composables/useToast";

const props = defineProps<{
  inboundMode: string;
  proxyMode: string;
  operating: boolean;
  mixedPort?: number;
  allowLan?: boolean;
}>();

const emit = defineEmits<{
  'update:inboundMode': [value: string];
  'change-mode': [mode: "global" | "rule" | "direct"];
}>();

const toast = useToast();
const lanIp = ref("127.0.0.1");
const copied = ref(false);

async function fetchLanIp() {
  const res = await systemGetLanIp();
  if (res.success && res.data) {
    lanIp.value = res.data;
  }
}

onMounted(() => {
  fetchLanIp();
});

watch(() => props.inboundMode, (val) => {
  if (val === "none") {
    fetchLanIp();
  }
});

const endpointAddress = computed(() => {
  const ip = props.allowLan ? lanIp.value : "127.0.0.1";
  return `${ip}:${props.mixedPort || 8890}`;
});

async function handleCopyEndpoint() {
  try {
    await navigator.clipboard.writeText(endpointAddress.value);
    copied.value = true;
    toast.success("已复制代理地址", endpointAddress.value);
    setTimeout(() => { copied.value = false; }, 2000);
  } catch {
    toast.error("复制失败", "无法访问系统剪贴板");
  }
}
</script>

<template>
  <div class="control-wing">
    <!-- 胶囊 1: 流量接管三态切换（仅代理/系统代理/TUN网卡） -->
    <div class="stat-pill">
      <span class="pill-label">流量接管</span>
      <div class="mode-selector inbound-selector">
        <button
          v-for="mode in ['none', 'system', 'tun']"
          :key="mode"
          class="mode-btn"
          :class="{ active: inboundMode === mode }"
          :disabled="operating"
          :title="mode === 'none' ? '仅监听本地/局域网代理端口，不写入系统代理也不接管 TUN' : mode === 'system' ? '写入系统代理设置，浏览器与常见软件自动走代理' : '创建虚拟网卡接管全局底层网络流量'"
          @click="emit('update:inboundMode', mode)"
        >
          {{ mode === 'none' ? '仅代理' : mode === 'system' ? '系统代理' : 'TUN 网卡' }}
        </button>
      </div>
    </div>

    <!-- 胶囊 2: 分流模式三态切换 -->
    <div class="stat-pill">
      <span class="pill-label">分流规则</span>
      <div class="mode-selector rule-selector">
        <button
          v-for="mode in ['global', 'rule', 'direct']"
          :key="mode"
          class="mode-btn"
          :class="{ active: proxyMode === mode }"
          :disabled="operating"
          @click="emit('change-mode', mode as any)"
        >
          {{ mode === 'global' ? '全局' : mode === 'rule' ? '规则' : '直连' }}
        </button>
      </div>
    </div>

    <!-- 仅代理模式专享信息胶囊：本地/局域网代理地址 + 一键复制 -->
    <div v-if="inboundMode === 'none'" class="stat-pill endpoint-pill glass-effect">
      <span class="pill-label">{{ allowLan ? '局域网代理' : '本机代理' }}</span>
      <div
        class="endpoint-copy-wrap"
        @click="handleCopyEndpoint"
        :title="'点击复制完整代理地址: ' + endpointAddress"
      >
        <code class="endpoint-text">{{ endpointAddress }}</code>
        <button class="btn-copy-tag" :title="copied ? '已复制' : '复制地址'">
          <BaseIcon :name="copied ? 'Check' : 'Copy'" :size="12" />
        </button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.control-wing {
  display: flex;
  flex-direction: column;
  gap: 16px;
  justify-content: flex-end;
  height: 100%;
  padding-bottom: 10px;
}

.stat-pill {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 10px 18px;
  background: var(--layer-1);
  backdrop-filter: var(--blur-panel);
  border: 1px solid var(--border-normal);
  border-radius: var(--radius-full);
  height: 48px;
  transition: all var(--duration-fast) var(--ease-out);
}

.pill-label {
  font-size: var(--text-xs);
  color: var(--text-secondary);
  font-weight: var(--weight-bold);
  letter-spacing: 0.5px;
  white-space: nowrap;
}

.mode-selector {
  display: flex;
  background: var(--layer-2);
  padding: 2px;
  border-radius: var(--radius-full);
  gap: 2px;
}

.inbound-selector {
  width: 210px;
}

.rule-selector {
  width: 140px;
}

.mode-btn {
  flex: 1;
  padding: 4px 0;
  background: transparent;
  border: none;
  color: var(--text-tertiary);
  font-size: 10px;
  font-weight: var(--weight-semibold);
  border-radius: var(--radius-full);
  cursor: pointer;
  transition: all var(--duration-fast) var(--ease-out);
  white-space: nowrap;
}

.mode-btn:hover {
  color: var(--text-primary);
}

.mode-btn.active {
  background: var(--layer-1);
  color: var(--accent-cyan);
  font-weight: var(--weight-bold);
  box-shadow: 0 0 8px var(--accent-cyan-glow);
}

.rule-selector .mode-btn.active {
  color: var(--accent-blue);
  box-shadow: 0 0 8px var(--accent-blue-glow);
}

/* 代理地址复制胶囊 */
.endpoint-copy-wrap {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 4px 10px;
  background: var(--layer-2);
  border-radius: var(--radius-full);
  border: 1px solid var(--border-subtle);
  cursor: pointer;
  transition: all 0.15s ease;
}

.endpoint-copy-wrap:hover {
  background: var(--surface-hover);
  border-color: var(--accent-cyan);
}

.endpoint-text {
  font-family: monospace;
  font-size: 11px;
  color: var(--accent-cyan-vivid);
  font-weight: 600;
  letter-spacing: 0.5px;
}

.btn-copy-tag {
  display: flex;
  align-items: center;
  justify-content: center;
  background: transparent;
  border: none;
  color: var(--text-secondary);
  cursor: pointer;
  padding: 0;
}

.endpoint-copy-wrap:hover .btn-copy-tag {
  color: var(--accent-cyan-vivid);
}
</style>
