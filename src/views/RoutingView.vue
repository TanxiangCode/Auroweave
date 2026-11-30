<script setup lang="ts">
import BaseIcon from "@/components/common/BaseIcon.vue";
/**
 * 分流配置中心 — 主视图
 * 作者: TanXiang
 *
 * 职责：应用级进程分流 (App-Matrix)、自定义域名/IP 规则分流、交互式拓扑画布 (Topology Canvas)
 */
import { ref, onMounted, onActivated } from "vue";
import AppMatrixList from "@/components/routing/AppMatrixList.vue";
import CustomRulesList from "@/components/routing/CustomRulesList.vue";
import TopologyCanvas from "@/components/routing/TopologyCanvas.vue";
import { getAppRules, getCustomRules } from "@/api/ipc/routing";

const activeTab = ref<"matrix" | "rules" | "topology">("matrix");

const appRulesCount = ref(0);
const customRulesCount = ref(0);

async function refreshStats() {
  const [appRes, customRes] = await Promise.all([
    getAppRules(),
    getCustomRules(),
  ]);
  if (appRes.success && appRes.data) {
    appRulesCount.value = Object.keys(appRes.data).length;
  }
  if (customRes.success && customRes.data) {
    customRulesCount.value = customRes.data.filter((r) => r.enabled).length;
  }
}

onMounted(() => {
  refreshStats();
});

onActivated(() => {
  refreshStats();
});
</script>

<template>
  <div class="routing-view">
    <!-- 顶部全景概览与 Tab 导航栏 -->
    <header class="routing-header glass-effect">
      <!-- 左侧：指标概览 -->
      <div class="header-metrics">
        <div class="metric-chip" title="已配置独立出站节点的应用进程">
          <span class="chip-icon"></span>
          <span class="chip-label">应用分流</span>
          <span class="chip-val text-cyan">{{ appRulesCount }}</span>
        </div>

        <div class="divider"></div>

        <div class="metric-chip" title="当前生效的自定义域名/IP 分流规则">
          <span class="chip-icon"></span>
          <span class="chip-label">自定义规则</span>
          <span class="chip-val text-green">{{ customRulesCount }}</span>
        </div>

        <div class="divider"></div>

        <div class="metric-chip" title="内置 GeoSite 与 GeoIP 大陆直连规则">
          <span class="chip-icon"></span>
          <span class="chip-label">GeoSite 大陆直连</span>
          <span class="chip-val">已内置</span>
        </div>
      </div>

      <!-- 右侧：极光 Tab 切换组 -->
      <div class="tab-capsules">
        <button
          class="tab-capsule-btn"
          :class="{ active: activeTab === 'matrix' }"
          @click="activeTab = 'matrix'"
        >
          <BaseIcon name="LayoutGrid" :size="15" /> 应用分流
        </button>

        <button
          class="tab-capsule-btn"
          :class="{ active: activeTab === 'rules' }"
          @click="activeTab = 'rules'"
        >
          <BaseIcon name="Globe" :size="15" /> 域名规则
        </button>

        <button
          class="tab-capsule-btn"
          :class="{ active: activeTab === 'topology' }"
          @click="activeTab = 'topology'"
        >
          <BaseIcon name="Share2" :size="15" /> 拓扑画布
        </button>
      </div>
    </header>

    <!-- 主视图呈现区 -->
    <main class="routing-main">
      <KeepAlive>
        <AppMatrixList v-if="activeTab === 'matrix'" @rules-changed="refreshStats" />
        <CustomRulesList v-else-if="activeTab === 'rules'" />
        <TopologyCanvas v-else />
      </KeepAlive>
    </main>
  </div>
</template>

<style scoped>
.routing-view {
  padding: var(--space-4) var(--space-5);
  height: 100%;
  overflow: hidden;
  display: flex;
  flex-direction: column;
  gap: 10px;
  box-sizing: border-box;
}

.routing-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 8px 14px;
  background: var(--surface-inset);
  border: 1px solid var(--border-subtle);
  border-radius: 12px;
  gap: 12px;
  flex-shrink: 0;
}

.header-metrics {
  display: flex;
  align-items: center;
  gap: 12px;
  flex-wrap: wrap;
}

.metric-chip {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
}

.chip-icon {
  font-size: 13px;
}

.chip-label {
  color: var(--text-secondary);
  font-size: 11px;
}

.chip-val {
  font-weight: 700;
  font-size: 13px;
  font-variant-numeric: tabular-nums;
  color: var(--text-primary);
}

.text-cyan { color: var(--accent-cyan-vivid) !important; }
.text-green { color: var(--accent-green) !important; }

.divider {
  width: 1px;
  height: 14px;
  background: var(--surface-hover);
}

.tab-capsules {
  display: flex;
  background: var(--surface-raised);
  border: 1px solid var(--border-normal);
  border-radius: 8px;
  padding: 2px;
}

.tab-capsule-btn {
  padding: 4px 12px;
  font-size: var(--text-xs);
  border-radius: var(--radius-xs);
  background: transparent;
  border: none;
  color: var(--text-secondary);
  cursor: pointer;
  transition: all var(--duration-fast) var(--ease-out);
  font-weight: var(--weight-medium, 500);
}

.tab-capsule-btn:hover {
  color: var(--text-primary);
}

.tab-capsule-btn.active {
  background: var(--accent-cyan-glow);
  color: var(--accent-cyan-vivid);
  font-weight: var(--weight-semibold);
  box-shadow: 0 0 10px var(--accent-cyan-glow);
}

.routing-main {
  flex: 1;
  min-height: 0;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}
</style>
