/**
 * Pinia Store — 订阅管理
 * 作者: TanXiang
 */
import { defineStore } from "pinia";
import { ref, computed } from "vue";
import type { Subscription } from "@/types";
import {
  getSubscriptions,
  importSubscription,
  importContentSubscription,
  updateSubscriptionMeta,
  deleteSubscription,
  deleteAllSubscriptions,
  refreshSubscription,
  activateSubscription,
} from "@/api/ipc/subscription";
import { useToast } from "@/composables/useToast";
import { useProxyStore } from "@/stores/proxy.store";
import { useSpeedtestStore } from "@/stores/speedtest.store";
import { useUnlockStore } from "@/stores/unlock.store";

export const useSubscriptionStore = defineStore("subscription", () => {
  const toast = useToast();
  // ---- 状态 ----
  const subscriptions = ref<Subscription[]>([]);
  const importing = ref(false);
  const importError = ref<string | null>(null);

  // ---- 计算属性 ----
  /** 当前活跃的订阅 */
  const activeSubscription = computed(() => {
    return subscriptions.value.find((s) => s.is_active) || null;
  });

  /** 检查 URL 是否已存在 */
  function hasUrl(url: string): boolean {
    return subscriptions.value.some((s) => s.url === url);
  }

  // ---- 动作 ----
  async function fetchAll() {
    const res = await getSubscriptions();
    if (res.success && res.data) {
      subscriptions.value = res.data;
    }
  }

  async function importSub(name: string, url: string, autoGroup = true) {
    importing.value = true;
    importError.value = null;
    try {
      const res = await importSubscription(name, url, autoGroup);
      if (res.success && res.data) {
        // 导入成功后重新从后端拉取全量列表，确保数据一致
        await fetchAll();
        // 节点池已变：必须清空 nodeMap 缓存，否则 custom:* 虚拟分组会用
        // 旧订阅的节点池渲染（fetchGroups 只更新 groups 与 is_active，
        // 不重新拉节点列表）。清空后按原缓存键补拉，用户停留在代理页也不空白。
        await clearAndRefetchProxyCache();
      } else {
        importError.value = res.error ?? "导入失败";
      }
      return res;
    } finally {
      importing.value = false;
    }
  }

  async function importContentSub(
    name: string,
    content: string,
    sourceType: string,
    filePath?: string,
    autoGroup = true
  ) {
    importing.value = true;
    importError.value = null;
    try {
      const res = await importContentSubscription(name, content, sourceType, filePath, autoGroup);
      if (res.success && res.data) {
        await fetchAll();
        // 同 importSub：节点池已变，清空节点缓存防虚拟分组陈旧
        await clearAndRefetchProxyCache();
      } else {
        importError.value = res.error ?? "解析导入失败";
      }
      return res;
    } finally {
      importing.value = false;
    }
  }

  async function updateSubMeta(
    id: string,
    meta: {
      name?: string;
      url?: string;
      userAgent?: string;
      autoUpdateIntervalHours?: number;
      autoUpdateIntervalMinutes?: number;
      filterRule?: import("@/types").SubscriptionFilterRule;
      autoGroup?: boolean;
      autoUpdateOnDnsFail?: boolean;
      autoTestLatencyOnUpdate?: boolean;
      autoTestSpeedOnUpdate?: boolean;
      autoTestUnlockOnUpdate?: boolean;
    }
  ) {
    const res = await updateSubscriptionMeta(id, meta);
    if (res.success && res.data) {
      const idx = subscriptions.value.findIndex((s) => s.id === id);
      if (idx !== -1) subscriptions.value[idx] = res.data;
      if (res.data.is_active && (meta.filterRule !== undefined || meta.autoGroup !== undefined)) {
        await clearAndRefetchProxyCache();
      }
    }
    return res;
  }

  async function removeSub(id: string) {
    const removed = subscriptions.value.find((s) => s.id === id);
    const res = await deleteSubscription(id);
    if (res.success) {
      subscriptions.value = subscriptions.value.filter((s) => s.id !== id);
      if (removed?.is_active) {
        await clearAndRefetchProxyCache();
      }
    }
    return res;
  }

  async function removeAllSubs() {
    const res = await deleteAllSubscriptions();
    if (res.success) {
      subscriptions.value = [];
      useSpeedtestStore().clearResults();
      await clearAndRefetchProxyCache();
      toast.success("订阅列表已清空");
    }
    return res;
  }

  async function refreshSub(id: string) {
    const res = await refreshSubscription(id);
    if (res.success && res.data) {
      const idx = subscriptions.value.findIndex((s) => s.id === id);
      if (idx !== -1) subscriptions.value[idx] = res.data;
      // 节点池已变（订阅内容刷新）：清空节点缓存，防止停留在 custom:* 虚拟
      // 分组时 initSelectedGroup 的「缓存存在即跳过」守卫命中陈旧池，
      // 新节点缺失、旧节点残留，直到手动切组才恢复
      await clearAndRefetchProxyCache();
    }
    return res;
  }

  async function activateSub(id: string, exclusive = false) {
    // 先记住切换前的状态：后端默认是多选 toggle（只翻转目标订阅），
    // 若按"单选"语义回写会把其他仍在聚合中的订阅全部置为 false，
    // 导致界面状态与后端不一致（表现为其他卡片都变回"加入聚合"）。
    // exclusive=true（仅用这个）时后端按排他语义置位，本地同步回写。
    const wasActive = subscriptions.value.find((s) => s.id === id)?.is_active ?? false;

    const res = await activateSubscription(id, exclusive);
    if (res.success && res.data) {
      // 以后端返回的该订阅为准做本地翻转；排他模式下其余订阅一律置为
      // 未激活（后端已将它们移出聚合），普通 toggle 下其余订阅原样保留
      const nextActive = res.data.is_active ?? !wasActive;
      subscriptions.value = subscriptions.value.map((s) => {
        if (s.id === id) return { ...s, is_active: nextActive };
        return exclusive ? { ...s, is_active: false } : s;
      });
      // 聚合节点池已变：清空节点缓存防虚拟分组陈旧（同 refreshSub）
      await clearAndRefetchProxyCache();
      // 测速缓存同清：组 tag（auto/proxy/balance）跨订阅同名，
      // 不清会把上个订阅的吞吐/延迟显示到新池的同名卡片上
      useSpeedtestStore().clearResults();
    }
    return res;
  }

  /**
   * 清空代理节点缓存并按原缓存键补拉。
   * 失败静默降级：缓存已清，下次进入代理页 onActivated 的 initSelectedGroup
   * 会按「缓存缺失即预取」兜底。
   */
  async function clearAndRefetchProxyCache() {
    const proxyStore = useProxyStore();
    const cachedTags = proxyStore.clearCache();
    proxyStore.loadCustomGroupRules();
    try {
      await proxyStore.fetchGroups();
    } catch (e) {
      console.warn("联动刷新代理分组失败:", e);
      return;
    }
    // custom:* 虚拟组依赖 "proxy" 主组节点池，若存在 proxy 组则始终补拉确保自定义虚拟组及时刷新
    const existingGroupTags = new Set(proxyStore.groups.map((g) => g.tag));
    const tagsToFetch = new Set(cachedTags.filter((tag) => existingGroupTags.has(tag)));
    if (existingGroupTags.has("proxy")) {
      tagsToFetch.add("proxy");
    }
    await Promise.allSettled([...tagsToFetch].map((tag) => proxyStore.fetchGroupNodes(tag)));
    await useUnlockStore().refreshResults?.().catch(() => {});

    // 同步 Diff 清理测速缓存：淘汰刷新后已下线的节点数据，保留存活节点测速记忆
    const validTags = new Set<string>();
    for (const group of proxyStore.groups) {
      validTags.add(group.tag);
      for (const node of group.proxies || []) {
        validTags.add(node);
      }
    }
    useSpeedtestStore().pruneResults(validTags);
  }

  let unlistenSubsUpdated: (() => void) | null = null;
  let subEventListenerPromise: Promise<void> | null = null;

  /** 注册后端订阅变更事件监听：后台静默自动更新完成后即时同步前端卡片与节点时间 */
  async function initEventListeners(): Promise<void> {
    if (unlistenSubsUpdated) return;
    if (subEventListenerPromise) return subEventListenerPromise;
    subEventListenerPromise = (async () => {
      try {
        const { listen } = await import("@tauri-apps/api/event");
        unlistenSubsUpdated = await listen<string>("subscriptions-updated", async () => {
          await fetchAll();
        });
      } catch {
        // 浏览器预览或单测环境中跳过
      }
    })().finally(() => {
      subEventListenerPromise = null;
    });
    return subEventListenerPromise;
  }

  return {
    subscriptions,
    activeSubscription,
    importing,
    importError,
    fetchAll,
    initEventListeners,
    importSub,
    importContentSub,
    updateSubMeta,
    removeSub,
    removeAllSubs,
    refreshSub,
    activateSub,
    hasUrl,
  };
});

