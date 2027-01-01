<script setup lang="ts">
import BaseIcon from "@/components/common/BaseIcon.vue";
/**
 * 分组配置编辑弹窗
 * 作者: TanXiang
 */
import { ref, watch } from "vue";
import { useSettingsStore } from "@/stores/settings.store";
import { useToast } from "@/composables/useToast";
import { applyLoadBalance } from "@/api/ipc/proxy";
import { groupDisplayName } from "@/utils/region";

const props = defineProps<{
  visible: boolean;
  groupTag: string;
  groupType: string;
  config: Record<string, any>;
}>();

const emit = defineEmits<{
  close: [];
  save: [];
}>();

const settingsStore = useSettingsStore();
const toast = useToast();

// ==================== balance 负载均衡 ====================
const lbEnabled = ref(false);
const lbInterval = ref(30);
const lbApplying = ref(false);

watch(
  () => props.visible,
  (v) => {
    if (v) {
      lbEnabled.value = settingsStore.settings.load_balance_enabled ?? false;
      lbInterval.value = settingsStore.settings.load_balance_interval_secs ?? 30;
    }
  },
  { immediate: true }
);

/** LB 开关/间隔变更：立即持久化并热更新管理器 */
async function applyLb() {
  lbApplying.value = true;
  try {
    const res = await applyLoadBalance(lbEnabled.value, lbInterval.value);
    if (res.success) {
      settingsStore.settings.load_balance_enabled = lbEnabled.value;
      settingsStore.settings.load_balance_interval_secs = lbInterval.value;
      toast.success(
        lbEnabled.value ? "负载均衡已开启" : "负载均衡已关闭",
        `轮换间隔 ${lbInterval.value} 秒`
      );
    } else {
      toast.error("负载均衡设置保存失败", res.error || "未知异常");
    }
  } finally {
    lbApplying.value = false;
  }
}
</script>

<template>
  <Teleport to="body">
    <div v-if="visible" class="modal-backdrop">
      <div class="modal-card glass-effect">
        <h3><BaseIcon name="Sliders" :size="16" /> 编辑分组配置 — {{ groupDisplayName(groupTag) }}</h3>
        <div class="edit-form">
          <!--
            P1 修复（2026-09-27）：balance 组已由 urltest 改为 selector
            （原实现与 auto 成员完全相同却重复发健康检查，实测使每轮探测
            请求数虚增 46%）。selector 不做延迟测试，interval/tolerance/url
            三项对它无效——继续展示就成了"存了但无任何效果"的假设置，
            故此处整块隐藏。
          -->
          <template v-if="groupTag !== 'balance'">
            <div class="form-row" v-if="groupTag === 'auto' || groupTag.endsWith('-auto') || groupTag.startsWith('custom-')">
              <label>自动优选策略</label>
              <select v-model="config.profile" class="form-input">
                <option value="">跟随全局（默认）</option>
                <option value="adaptive">自适应</option>
                <option value="shadow">观察模式</option>
                <option value="legacy">原有排序</option>
                <option value="interactive">网页与交互</option>
                <option value="download">下载与更新</option>
                <option value="realtime">实时会话</option>
              </select>
              <span class="form-hint">普通分组建议跟随全局。专用下载组可优先考虑吞吐，实时会话组可优先减少抖动。</span>
            </div>
            <div class="form-row">
              <label>测速间隔</label>
              <select v-model="config.interval" class="form-input">
                <option value="1m">1 分钟</option>
                <option value="3m">3 分钟</option>
                <option value="5m">5 分钟</option>
                <option value="15m">15 分钟</option>
                <option value="30m">30 分钟</option>
              </select>
            </div>
            <div class="form-row" v-if="groupType === 'urltest'">
              <label>容差 (ms)</label>
              <input v-model.number="config.tolerance" type="number" class="form-input" min="0" max="500" />
              <span class="form-hint">仅在容差范围内优先选择延迟更低的节点</span>
            </div>
            <div class="form-row">
              <label>HTTPS 测速地址</label>
              <input v-model="config.url" type="text" class="form-input" />
            </div>
          </template>
          <p v-else class="form-hint">
            「节点聚合」组：聚合自动优选、各地区优选组与全部节点，
            不单独发起延迟测试，因此无可配置的测速参数。
          </p>

          <!-- 负载均衡（仅 balance）：应用侧定时轮换选中出口 -->
          <template v-if="groupTag === 'balance'">
            <div class="form-row">
              <label>负载均衡</label>
              <div class="lb-row">
                <input
                  type="checkbox"
                  v-model="lbEnabled"
                  class="switch"
                  :disabled="lbApplying"
                  @change="applyLb"
                />
                <span class="form-hint">
                  开启后每间隔在健康成员间轮换选中出口（分流连接负载）。轮换只影响新连接；
                  开启期间本组内手动选择会被下一次轮换覆盖，关闭即恢复纯手动。
                </span>
              </div>
            </div>
            <div class="form-row" v-if="lbEnabled">
              <label>轮换间隔</label>
              <select
                v-model.number="lbInterval"
                class="form-input"
                :disabled="lbApplying"
                @change="applyLb"
              >
                <option :value="30">30 秒</option>
                <option :value="60">1 分钟</option>
                <option :value="120">2 分钟</option>
                <option :value="300">5 分钟</option>
              </select>
            </div>
          </template>
        </div>
        <div class="modal-actions">
          <button class="btn text" @click="emit('close')">取消</button>
          <button class="btn primary" @click="emit('save')">保存</button>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.edit-form {
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
}

.lb-row {
  display: flex;
  align-items: flex-start;
  gap: 10px;
}

.lb-row .switch {
  flex-shrink: 0;
  margin-top: 1px;
}

.lb-row .form-hint {
  line-height: 1.5;
}

h3 {
  font-size: var(--text-md);
  font-weight: var(--weight-bold);
}
</style>
