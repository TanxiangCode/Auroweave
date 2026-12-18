/**
 * Pinia Store — 代理节点与分组
 * 作者: TanXiang
 */
import { defineStore } from "pinia";
import { ref, computed } from "vue";
import type { ApiResponse, GroupMatchType, ProxyGroup, ProxyNode, CustomGroupRule } from "@/types";
import { getProxyGroups, getGroupNodes, selectGroupNode, setProxyMode, getProxyMode, updateGroupConfig as updateGroupConfigApi, getPipelineStatus, closeProxiedConnections } from "@/api/ipc/proxy";
import type { PipelineStatus } from "@/api/ipc/proxy";
import { RECENT_GROUPS_MAX } from "@/constants";
import { useToast } from "@/composables/useToast";
import { useUnlockStore } from "@/stores/unlock.store";
import { useSettingsStore } from "@/stores/settings.store";
import { groupDisplayName } from "@/utils/region";
import {
  getEffectiveMatchLogic,
  getEffectiveMatchTypes,
  getEffectiveUnlockServiceMode,
  getEffectiveUnlockServices,
  getEffectiveUnlockStatuses,
} from "@/utils/custom-group-rule";

export const useProxyStore = defineStore("proxy", () => {
  const toast = useToast();
  const settingsStore = useSettingsStore();
  // ---- 状态 ----
  const groups = ref<ProxyGroup[]>([]);
  /** 各分组的节点缓存 key=groupTag */
  const nodeMap = ref<Map<string, ProxyNode[]>>(new Map());
  const proxyMode = ref<"global" | "rule" | "direct">("rule");
  const loading = ref(false);
  const error = ref<string | null>(null);
  /**
   * 优选管线状态快照（诊断用）
   *
   * 回答「为什么自动优选不动」：候选池规模（healthy/total）、守卫在测
   * 哪个节点、当前出口是否受优选管理。随 fetchGroups 一并刷新。
   */
  const pipelineStatus = ref<PipelineStatus | null>(null);

  // ---- 自定义分组规则（settings.json 为真相源；localStorage 仅旧数据迁移兼容） ----
  const customGroupRules = ref<CustomGroupRule[]>([]);

  function loadCustomGroupRules() {
    try {
      // 迁移策略：settings.custom_group_rules 非空则优先（后端生成真实组依赖它）；
      // 否则读旧版 localStorage 数据并回写 settings 完成一次性迁移
      const fromSettings = settingsStore.settings.custom_group_rules;
      if (Array.isArray(fromSettings) && fromSettings.length > 0) {
        customGroupRules.value = fromSettings as CustomGroupRule[];
        return;
      }
      const stored = localStorage.getItem("auroweave_custom_group_rules");
      if (stored) {
        customGroupRules.value = JSON.parse(stored);
        if (customGroupRules.value.length > 0) {
          void syncRulesToSettings();
        }
      }
    } catch (e) {
      console.error("加载自定义分组规则失败:", e);
    }
  }

  function saveCustomGroupRules(): Promise<void> {
    localStorage.setItem("auroweave_custom_group_rules", JSON.stringify(customGroupRules.value));
    return syncRulesToSettings();
  }

  /**
   * 规则同步到 settings.json（后端 ConfigBuilder 生成真实策略组的数据源）。
   * 返回 Promise 供「保存后立即重建内核」的调用方 await，消除写配置与重建的竞态。
   */
  function syncRulesToSettings(): Promise<void> {
    return settingsStore
      .updateSettings({ custom_group_rules: JSON.parse(JSON.stringify(customGroupRules.value)) })
      .then((res) => {
        if (!res.success) {
          toast.error("自定义分组规则保存失败", res.error ?? "未知错误");
        }
      })
      .catch((e) => {
        console.error("同步自定义分组规则到 settings 失败:", e);
        toast.error("自定义分组规则保存失败", String(e));
      });
  }

  function addCustomGroupRule(rule: Omit<CustomGroupRule, "id">): Promise<void> {
    const newRule: CustomGroupRule = {
      ...rule,
      id: Date.now().toString(),
    };
    customGroupRules.value.push(newRule);
    customGroupRules.value.sort((a, b) => a.order - b.order);
    return saveCustomGroupRules();
  }

  /** 批量新增自定义分组规则（单次落盘，确保生成的 id 唯一） */
  function addCustomGroupRulesBatch(rules: Omit<CustomGroupRule, "id">[]): Promise<void> {
    if (rules.length === 0) return Promise.resolve();
    const baseTs = Date.now();
    rules.forEach((rule, idx) => {
      customGroupRules.value.push({
        ...rule,
        id: `${baseTs}_${idx}`,
      });
    });
    customGroupRules.value.sort((a, b) => a.order - b.order);
    return saveCustomGroupRules();
  }

  function updateCustomGroupRule(rule: CustomGroupRule): Promise<void> {
    const idx = customGroupRules.value.findIndex((r) => r.id === rule.id);
    if (idx !== -1) {
      customGroupRules.value[idx] = rule;
      customGroupRules.value.sort((a, b) => a.order - b.order);
      return saveCustomGroupRules();
    }
    return Promise.resolve();
  }

  function deleteCustomGroupRule(id: string): Promise<void> {
    customGroupRules.value = customGroupRules.value.filter((r) => r.id !== id);
    return saveCustomGroupRules();
  }

  /** 批量删除自定义分组规则（单次落盘） */
  function deleteCustomGroupRulesBatch(ids: string[]): Promise<void> {
    if (ids.length === 0) return Promise.resolve();
    const idSet = new Set(ids);
    customGroupRules.value = customGroupRules.value.filter((r) => !idSet.has(r.id));
    return saveCustomGroupRules();
  }

  /** 批量设置自定义分组规则启用状态（单次落盘） */
  function setCustomGroupRulesEnabledBatch(ids: string[], enabled: boolean): Promise<void> {
    if (ids.length === 0) return Promise.resolve();
    const idSet = new Set(ids);
    let changed = false;
    customGroupRules.value = customGroupRules.value.map((r) => {
      if (idSet.has(r.id) && r.enabled !== enabled) {
        changed = true;
        return { ...r, enabled };
      }
      return r;
    });
    return changed ? saveCustomGroupRules() : Promise.resolve();
  }

  /** 根据自定义规则对所有节点进行分组返回 */
  function applyCustomGroups(allNodes: ProxyNode[]): Map<string, ProxyNode[]> {
    if (customGroupRules.value.length === 0) {
      return new Map();
    }

    const unlockStore = useUnlockStore();
    const result = new Map<string, ProxyNode[]>();
    const matched = new Set<string>();

    for (const rule of customGroupRules.value) {
      if (!rule.enabled) continue;

      const matchTypes = getEffectiveMatchTypes(rule);
      const matchLogic = getEffectiveMatchLogic(rule);
      const hasKeyword = matchTypes.includes("keyword");
      const hasRegex = matchTypes.includes("regex");
      const hasProtocol = matchTypes.includes("protocol");
      const hasUnlock = matchTypes.includes("unlock");

      // 匹配参数预提取：RegExp/小写关键词每条规则只编译一次。
      // 旧实现在节点循环体内逐节点 new RegExp + toLowerCase——refreshGroups
      // 每 15s 触发一次 customGroups 重算时，300 节点 × N 规则会产生可感知
      // 的 CPU 尖峰。
      const compiledRegex = hasRegex
        ? (() => {
            try {
              return new RegExp(rule.pattern, "i");
            } catch (e) {
              console.warn("无效的正则表达式:", rule.pattern, e);
              return null;
            }
          })()
        : null;
      const loweredKeywords = hasKeyword
        ? rule.keywords.map((kw) => kw.toLowerCase()).filter(Boolean)
        : [];
      const loweredProtocols = hasProtocol
        ? rule.protocols.map((p) => p.toLowerCase()).filter(Boolean)
        : [];
      const unlockServices = hasUnlock ? getEffectiveUnlockServices(rule.unlock) : [];
      const unlockStatuses = hasUnlock ? getEffectiveUnlockStatuses(rule.unlock) : [];
      const unlockServiceMode = getEffectiveUnlockServiceMode(rule.unlock);

      /** 单个匹配方式对节点的判定 */
      const matchSingle = (mtype: GroupMatchType, node: ProxyNode): boolean => {
        if (mtype === "keyword") {
          return (
            loweredKeywords.length > 0 &&
            loweredKeywords.some((kw) => node.tag.toLowerCase().includes(kw))
          );
        }
        if (mtype === "regex") {
          return compiledRegex?.test(node.tag) ?? false;
        }
        if (mtype === "protocol") {
          return (
            loweredProtocols.length > 0 &&
            loweredProtocols.includes(node.type.toLowerCase())
          );
        }
        if (mtype === "unlock") {
          if (unlockServices.length === 0 || unlockStatuses.length === 0) {
            return false;
          }
          const nodeServices = unlockStore.unlockMap[node.tag]?.services;
          if (!nodeServices) return false;
          const checkService = (svc: typeof unlockServices[number]) => {
            const st = nodeServices[svc];
            return Boolean(st && unlockStatuses.includes(st));
          };
          return unlockServiceMode === "any"
            ? unlockServices.some(checkService)
            : unlockServices.every(checkService);
        }
        return false;
      };

      const matchedNodes: ProxyNode[] = [];
      for (const node of allNodes) {
        if (matched.has(node.tag)) continue;

        const is_match =
          matchTypes.length > 0 &&
          (matchLogic === "any"
            ? matchTypes.some((t) => matchSingle(t, node))
            : matchTypes.every((t) => matchSingle(t, node)));

        if (is_match) {
          matchedNodes.push(node);
          matched.add(node.tag);
        }
      }

      if (matchedNodes.length > 0) {
        result.set(rule.name, matchedNodes);
      }
    }

    // 未匹配的节点放入"其他"分组
    const unmatched = allNodes.filter((n) => !matched.has(n.tag));
    if (unmatched.length > 0) {
      result.set("其他", unmatched);
    }

    return result;
  }

  // 从 localStorage 获取使用计数，格式为 Record<string, number>
  // 带容错：存储损坏时回退空对象，避免 JSON.parse 抛错导致 store 初始化失败
  const groupUsage = ref<Record<string, number>>(
    (() => {
      try {
        return JSON.parse(localStorage.getItem("auroweave_group_usage") || "{}");
      } catch {
        return {};
      }
    })()
  );

  // 常用分组列表：按使用次数从大到小排序，只取使用次数 > 1 且属于当前有效分组的组，上限 RECENT_GROUPS_MAX
  const recentGroups = computed(() => {
    const validTags = new Set(groups.value.map((g) => g.tag));
    for (const rule of customGroupRules.value) {
      if (rule.enabled) validTags.add(`custom:${rule.name}`);
    }
    return Object.entries(groupUsage.value)
      .filter(([tag, count]) => count > 1 && validTags.has(tag))
      .sort((a, b) => b[1] - a[1])
      .map(([tag]) => tag)
      .slice(0, RECENT_GROUPS_MAX);
  });

  // 增加使用次数的方法
  function recordGroupUsage(groupTag: string) {
    const current = groupUsage.value[groupTag] || 0;
    groupUsage.value[groupTag] = current + 1;
    localStorage.setItem("auroweave_group_usage", JSON.stringify(groupUsage.value));
  }

  // ---- 计算属性 ----
  const activeGroup = computed(
    () =>
      groups.value.find((g) => g.tag === "proxy") ??
      groups.value.find((g) => g.type === "selector")
  );

  /** 递归解析当前链路末端的叶子节点 tag 与分组路径（公共解析函数，避免重复遍历） */
  const resolvedWorkingNode = computed(() => {
    const mainGroup = groups.value.find((g) => g.tag === "proxy");
    if (!mainGroup) return { leafTag: "direct", path: [] as string[] };

    let currentTag = mainGroup.now;
    if (!currentTag) return { leafTag: "direct", path: [] as string[] };

    if (currentTag.toLowerCase() === "direct") return { leafTag: "direct", path: [] as string[] };

    let depth = 0;
    const path: string[] = [];

    while (depth < 5) {
      const subGroup = groups.value.find((g) => g.tag === currentTag);
      if (subGroup) {
        path.push(currentTag);
        currentTag = subGroup.now || "";
        depth++;
      } else {
        break;
      }
    }

    return {
      leafTag: currentTag || "",
      path,
    };
  });

  /** 最终物理工作节点的纯净 tag（用于测速 latencyMap 查询及底层接口交互） */
  const workingNodeTag = computed(() => {
    return resolvedWorkingNode.value.leafTag || "direct";
  });

  /** 递归物理工作节点追溯计算属性，解决独立优选与自动组的显示盲区（UI 友好格式） */
  const workingNodeName = computed(() => {
    const { leafTag, path } = resolvedWorkingNode.value;
    if (leafTag === "direct" && path.length === 0) return "直连";

    if (path.length > 0) {
      // balance 为「节点聚合」组（selector）：聚合 auto + 各地区组 + 全部节点，
      // 文案与 GroupSidebar / utils/region 保持一致。
      const groupLabel = path[0] === "balance"
        ? "节点聚合"
        : path[0] === "auto"
        ? "自动选择"
        : groupDisplayName(path[0]);
      // 追溯到链路末端仍无节点名：说明该组尚未选出节点，如实显示"未知节点"
      const leafName = leafTag ? groupDisplayName(leafTag) : "未知节点";
      return `${groupLabel} (${leafName})`;
    }

    return groupDisplayName(leafTag);
  });

  // ---- 动作 ----
  type ProxyMode = "global" | "rule" | "direct";

  function normalizeProxyMode(value: unknown): ProxyMode | null {
    const mode = String(value ?? "").toLowerCase();
    return mode === "global" || mode === "rule" || mode === "direct" ? mode : null;
  }

  /** proxyStore 与 settingsStore 共用同一份前端模式状态，避免后续 TUN 决策读取旧值。 */
  function setProxyModeState(mode: ProxyMode) {
    proxyMode.value = mode;
    settingsStore.settings.proxy_mode = mode;
  }

  async function readAppliedProxyMode(fallback: ProxyMode): Promise<ProxyMode> {
    try {
      const res = await getProxyMode();
      if (res.success) {
        const applied = normalizeProxyMode(res.data);
        if (applied) return applied;
      }
    } catch (error) {
      console.error("回读代理模式失败:", error);
    }
    return fallback;
  }

  async function syncProxyMode() {
    const fallback = normalizeProxyMode(settingsStore.settings.proxy_mode)
      ?? normalizeProxyMode(proxyMode.value)
      ?? "rule";
    setProxyModeState(await readAppliedProxyMode(fallback));
  }

  /** 拉取优选管线状态（诊断信息，失败静默） */
  async function fetchPipelineStatus(): Promise<void> {
    try {
      const res = await getPipelineStatus();
      if (res.success) {
        pipelineStatus.value = res.data ?? null;
      }
    } catch {
      // 诊断信息拉取失败不应影响代理页主流程
    }
  }

  /** 策略组统一排序：proxy / auto / balance 置顶，其余按本地化名称排序 */
  function sortProxyGroups(list: ProxyGroup[]): ProxyGroup[] {
    const topTags = ["proxy", "auto", "balance"];
    return [...list].sort((a, b) => {
      const indexA = topTags.indexOf(a.tag);
      const indexB = topTags.indexOf(b.tag);
      if (indexA !== -1 && indexB !== -1) return indexA - indexB;
      if (indexA !== -1) return -1;
      if (indexB !== -1) return 1;
      return a.tag.localeCompare(b.tag, "zh-CN");
    });
  }

  /** 构建分组结构签名（包含分组 tag 与成员清单，防止仅成员增删时不触发刷新） */
  function groupStructureSignature(list: ProxyGroup[]): string {
    return list.map((g) => `${g.tag}:${g.proxies.join(",")}`).join("|");
  }

  /** 并发去重：切换主页↔代理页时避免两条 fetchGroups 互相覆盖 loading 状态 */
  let fetchGroupsInFlight: Promise<boolean> | null = null;

  async function fetchGroups(
    options: { forceRefreshNodes?: boolean } = {}
  ): Promise<boolean> {
    if (fetchGroupsInFlight && !options.forceRefreshNodes) {
      return fetchGroupsInFlight;
    }
    const task = (async (): Promise<boolean> => {
    // mode 同步与分组拉取并行：串行时进入代理页要等两次 HTTP 往返
    // （/configs + /proxies）叠加完成才进入 loading，加剧路由切换卡顿
    const modeSync = syncProxyMode();
    loading.value = true;
    error.value = null;
    try {
      const prevProxiesMap = new Map(
        groups.value.map((g) => [g.tag, g.proxies.join("\0")])
      );
      const res = await getProxyGroups();
      if (res.success && res.data) {
        const sorted = sortProxyGroups(res.data);
        groups.value = sorted;

        // 清除过期的 nodeMap 缓存（订阅切换后节点会变化）
        const currentTags = new Set(sorted.map((g) => g.tag));
        for (const tag of nodeMap.value.keys()) {
          if (!currentTags.has(tag)) {
            nodeMap.value.delete(tag);
          }
        }

        // 若已缓存分组的成员集合变化，或显式要求强制同步，重拉对应分组与主组节点池（custom:* 依赖 proxy）
        const groupMap = new Map(sorted.map((g) => [g.tag, g]));
        const tagsToRefresh = new Set<string>();
        for (const tag of nodeMap.value.keys()) {
          const nextSig = groupMap.get(tag)?.proxies.join("\0");
          if (options.forceRefreshNodes || prevProxiesMap.get(tag) !== nextSig) {
            tagsToRefresh.add(tag);
          }
        }
        if (options.forceRefreshNodes && currentTags.has("proxy")) {
          tagsToRefresh.add("proxy");
        }
        if (tagsToRefresh.size > 0) {
          await Promise.allSettled([...tagsToRefresh].map((tag) => fetchGroupNodes(tag)));
        }

        // 默认将初始活跃分组载入最近列表作为兜底展示
        const primary =
          sorted.find((g) => g.tag === "proxy") ??
          sorted.find((g) => g.type === "selector");
        if (primary && Object.keys(groupUsage.value).length === 0) {
          groupUsage.value[primary.tag] = 2; // 兜底：主策略组初始有 2 次，算作常用
          localStorage.setItem("auroweave_group_usage", JSON.stringify(groupUsage.value));
        }
        // 优选管线状态随分组刷新（不阻塞主流程：失败只影响诊断展示）
        fetchPipelineStatus();
        return true;
      }
      error.value = res.error ?? "获取分组失败";
      return false;
    } catch (e) {
      // IPC 超时/异常路径：必须落 error 状态并吞掉异常。
      // 旧实现无 catch——reject 会炸断调用方 onActivated 链（15s 轮询定时器
      // 不再创建、后续初始化全部跳过），且 UI 永远显示误导性空态。
      console.error("获取分组失败:", e);
      error.value = e instanceof Error ? e.message : String(e);
      return false;
    } finally {
      loading.value = false;
      // 等待并行的 mode 同步收尾（吞错：mode 失败不阻塞分组渲染，
      // syncProxyMode 内部已兜底 direct）
      modeSync.catch(() => {});
    }
    })();
    if (!options.forceRefreshNodes) {
      fetchGroupsInFlight = task;
    }
    try {
      return await task;
    } finally {
      if (fetchGroupsInFlight === task) {
        fetchGroupsInFlight = null;
      }
    }
  }

  async function fetchGroupNodes(
    groupTag: string,
    isStale?: () => boolean
  ): Promise<boolean> {
    try {
      const res = await getGroupNodes(groupTag);
      if (res.success && res.data) {
        // 过期判定必须在写入点：旧实现在调用方 await 之后才比对 token，
        // 而此处已无条件 set 过 Map——过期回拉照样覆盖乐观状态，闪回依旧。
        if (isStale?.()) return false;
        nodeMap.value.set(groupTag, res.data);
        return true;
      }
      console.warn(`拉取分组 [${groupTag}] 节点失败:`, res.error);
      return false;
    } catch (e) {
      // 静默失败会让切组后显示「暂无可用节点」而非错误态，至少留痕
      console.error(`拉取分组 [${groupTag}] 节点异常:`, e);
      return false;
    }
  }

  /** 静默刷新分组列表（不触发 loading，支持检测成员变化并按需重拉节点） */
  async function refreshGroups(
    options: { forceRefetchCached?: boolean } = {}
  ): Promise<boolean> {
    try {
      const prevProxiesMap = new Map(
        groups.value.map((g) => [g.tag, g.proxies.join("\0")])
      );
      const res = await getProxyGroups();
      if (!res.success || !res.data) {
        console.warn("静默刷新分组失败:", res.error);
        return false;
      }
      const sorted = sortProxyGroups(res.data);

      // 仅当分组结构（含成员列表）或 now 字段变化时才整体替换 groups 引用
      const structureChanged =
        groupStructureSignature(sorted) !== groupStructureSignature(groups.value);
      const nowSignature = (arr: typeof sorted) => arr.map((g) => `${g.tag}:${g.now ?? ""}`).join("|");
      const nowChanged = nowSignature(sorted) !== nowSignature(groups.value);

      if (structureChanged || nowChanged) {
        groups.value = sorted;
      }

      // 分组结构变化时清除已下线的 nodeMap 缓存
      if (structureChanged) {
        const currentTags = new Set(sorted.map((g) => g.tag));
        for (const tag of nodeMap.value.keys()) {
          if (!currentTags.has(tag)) {
            nodeMap.value.delete(tag);
          }
        }
      }

      // 对成员发生变化的已缓存组（或强制刷新）重拉完整节点列表，避免 custom-* / proxy 节点池滞后
      const tagsToRefetch = new Set<string>();
      for (const group of sorted) {
        const hasCached = nodeMap.value.has(group.tag);
        const membersChanged =
          prevProxiesMap.get(group.tag) !== group.proxies.join("\0");
        if (hasCached && (options.forceRefetchCached || membersChanged)) {
          tagsToRefetch.add(group.tag);
        }
      }
      if (
        (structureChanged || options.forceRefetchCached) &&
        sorted.some((g) => g.tag === "proxy") &&
        options.forceRefetchCached
      ) {
        tagsToRefetch.add("proxy");
      }

      // 同步更新无需整组重拉的 nodeMap 中 is_active 状态（基于最新的 now 字段）
      for (const group of sorted) {
        if (tagsToRefetch.has(group.tag)) continue;
        const nodes = nodeMap.value.get(group.tag);
        if (nodes && group.now) {
          const updated = nodes.map((n) => ({
            ...n,
            is_active: n.tag === group.now,
          }));
          // 仅当 is_active 有变化时才更新（减少不必要的 Map 重新赋值）
          const activeChanged = nodes.some((n, i) => n.is_active !== updated[i].is_active);
          if (activeChanged || structureChanged) {
            nodeMap.value.set(group.tag, updated);
          }
        }
      }

      if (tagsToRefetch.size > 0) {
        await Promise.allSettled([...tagsToRefetch].map((tag) => fetchGroupNodes(tag)));
      }
      return true;
    } catch (e) {
      // 15s 轮询的周期性 unhandled rejection 源头：内核重启/IPC 超时窗口内
      // 每 15 秒炸一个，且 UI 的 now 字段静默停滞。吞掉并留痕。
      console.warn("静默刷新分组异常:", e);
      return false;
    }
  }

  /** 操作完成或手动刷新时，联动更新规则、解锁映射与分组节点缓存 */
  async function refreshAfterAction(
    options: { refetchNodes?: boolean; refreshUnlock?: boolean; groupTag?: string } = {}
  ): Promise<void> {
    loadCustomGroupRules();
    if (options.refreshUnlock) {
      const unlockStore = useUnlockStore();
      await unlockStore.refreshResults?.().catch(() => {});
    }
    if (options.refetchNodes) {
      await fetchGroups({ forceRefreshNodes: true });
    } else {
      await refreshGroups({ forceRefetchCached: true });
    }
    if (
      options.groupTag &&
      !options.groupTag.startsWith("custom:") &&
      !nodeMap.value.has(options.groupTag)
    ) {
      await fetchGroupNodes(options.groupTag);
    }
  }

  let unlistenGroupsUpdated: (() => void) | null = null;
  let eventListenerInitPromise: Promise<void> | null = null;

  /** 注册后端策略组变更事件监听（幂等；非 Tauri 预览/单测环境下静默跳过） */
  async function initEventListeners(): Promise<void> {
    if (unlistenGroupsUpdated) return;
    if (eventListenerInitPromise) return eventListenerInitPromise;
    eventListenerInitPromise = (async () => {
      try {
        const { listen } = await import("@tauri-apps/api/event");
        unlistenGroupsUpdated = await listen<string>("proxy-groups-updated", async (event) => {
          // 配置重建/设置保存可能伴随 sing-box 重启，联动检查并拉活三条 ClashAPI WebSocket
          if (event.payload !== "config-unchanged") {
            import("@/api/clash-ws")
              .then(({ ensureAliveAll }) => ensureAliveAll())
              .catch(() => {});
          }
          await settingsStore.fetchSettings?.().catch(() => {});
          await refreshAfterAction({ refetchNodes: true, refreshUnlock: true });
        });
      } catch {
        // 浏览器预览或 Vitest 环境中无 Tauri runtime，忽略
      }
    })().finally(() => {
      eventListenerInitPromise = null;
    });
    return eventListenerInitPromise;
  }

  /**
   * 清空代理数据缓存（订阅导入/刷新/激活后调用），返回清空前已缓存的分组 tag。
   * 调用方应在 fetchGroups 后对这些 tag 逐个 fetchGroupNodes 补拉——若用户
   * 正停留在代理页，只清不补会让选中分组的节点列表空白直到重新进页。
   */
  function clearCache(): string[] {
    const cachedTags = [...nodeMap.value.keys()];
    groups.value = [];
    nodeMap.value.clear();
    return cachedTags;
  }

  // selectNode 序列号：快速连点两个节点时，前一次 selectNode 的
  // fetchGroupNodes 回拉响应可能晚于后一次的乐观更新 resolve，把 is_active
  // 短暂闪回旧节点。单调序号保证只有最后一次的回拉写 Map。
  let selectNodeSeq = 0;

  async function selectNode(groupTag: string, nodeTag: string) {
    const group = groups.value.find((g) => g.tag === groupTag);
    if (group && group.type !== "selector") {
      return { success: false, error: "该策略组为自动或非手动选择类型，不支持手动切换节点", code: 400 };
    }
    const seq = ++selectNodeSeq;
    const res = await selectGroupNode(groupTag, nodeTag);
    if (res.success) {
      // 乐观更新 groups 中的 now 字段（左侧分组列表的"当前节点"文字）
      const group = groups.value.find((g) => g.tag === groupTag);
      if (group) group.now = nodeTag;

      // 修复 Vue 3 Map 响应式缺陷：
      // 直接修改 Map 内数组元素的属性不会被 Vue 追踪到，
      // 必须用新数组替换，才能触发依赖此 Map 的组件重新渲染。
      const nodes = nodeMap.value.get(groupTag);
      if (nodes) {
        const updated = nodes.map((n) => ({
          ...n,
          is_active: n.tag === nodeTag,
        }));
        nodeMap.value.set(groupTag, updated);
      }

      // 记录使用频次
      recordGroupUsage(groupTag);

      // 根据设置决定是否切断旧连接（默认开，仅切断经过代理节点的旧长连接，保留直连连接）
      if (settingsStore.settings.close_connections_on_switch !== false) {
        closeProxiedConnections().catch(() => {});
      }

      // 异步从后端重新拉取节点，以同步真实的 is_active 状态
      // （避免乐观更新与实际状态不一致的问题）。过期判定交给 fetchGroupNodes
      // 的写入点：新一次选择已接管该分组的展示时，本次回拉不得覆盖乐观状态。
      await fetchGroupNodes(groupTag, () => seq !== selectNodeSeq);
    }
    return res;
  }

  async function changeProxyMode(mode: ProxyMode): Promise<ApiResponse<void>> {
    // RouteModePanel 的 v-model 会在调用前先改 settingsStore.proxy_mode；
    // proxyMode 才是本次操作前的稳定状态，必须优先用于回滚。
    const previousMode = normalizeProxyMode(proxyMode.value)
      ?? normalizeProxyMode(settingsStore.settings.proxy_mode)
      ?? "rule";
    try {
      const res = await setProxyMode(mode);
      if (res.success) {
        setProxyModeState(mode);
        return res;
      }

      // 后端可能已保存设置、但运行时 PATCH/启动失败；以 Clash API 实际值为准恢复 UI。
      setProxyModeState(await readAppliedProxyMode(previousMode));
      toast.error("切换代理模式失败", res.error ?? "请确认 Sing-box 核心是否在正常运行。");
      return res;
    } catch (error) {
      setProxyModeState(await readAppliedProxyMode(previousMode));
      const message = error instanceof Error ? error.message : String(error);
      toast.error("切换代理模式失败", message || "请确认 Sing-box 核心是否在正常运行。");
      return { success: false, error: message, code: 500 };
    }
  }

  // === 分组配置持久化（P0 修复新增）===
  // 调用 group_update_config IPC，将分组测速配置（interval/tolerance/url）持久化到后端。
  // interval 支持两种形式：字符串时长（"3m"）或秒数；tolerance 单位为毫秒。

  /** 将字符串时长（如 "3m"、"30s"、"1h"）解析为秒数 */
  function parseIntervalToSeconds(input: string): number | undefined {
    const m = input.trim().match(/^(\d+)\s*(s|m|h)?$/i);
    if (!m) return undefined;
    const val = parseInt(m[1], 10);
    const unit = (m[2] || "s").toLowerCase();
    if (unit === "m") return val * 60;
    if (unit === "h") return val * 3600;
    return val;
  }

  /** 更新分组测速配置（纯新增：编辑弹窗保存） */
  async function updateGroupConfig(
    groupTag: string,
    config: { interval?: number | string; tolerance?: number; url?: string }
  ) {
    const normalized: { interval?: number; tolerance?: number; url?: string } = {};
    if (config.interval !== undefined && config.interval !== "") {
      normalized.interval =
        typeof config.interval === "number"
          ? config.interval
          : parseIntervalToSeconds(String(config.interval));
    }
    if (config.tolerance !== undefined && config.tolerance !== null) {
      normalized.tolerance = Number(config.tolerance);
    }
    if (config.url !== undefined && config.url !== null) {
      normalized.url = String(config.url).trim();
    }
    return updateGroupConfigApi(groupTag, normalized);
  }

  return {
    groups,
    nodeMap,
    proxyMode,
    loading,
    error,
    pipelineStatus,
    fetchPipelineStatus,
    activeGroup,
    workingNodeName,
    workingNodeTag,
    recentGroups,
    customGroupRules,
    fetchGroups,
    fetchGroupNodes,
    refreshGroups,
    refreshAfterAction,
    initEventListeners,
    clearCache,
    selectNode,
    changeProxyMode,
    recordGroupUsage,
    loadCustomGroupRules,
    syncRulesToSettings,
    addCustomGroupRule,
    addCustomGroupRulesBatch,
    updateCustomGroupRule,
    deleteCustomGroupRule,
    deleteCustomGroupRulesBatch,
    setCustomGroupRulesEnabledBatch,
    applyCustomGroups,
    // 分组配置持久化（P0 修复新增）
    updateGroupConfig,
  };
});
