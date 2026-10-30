/**
 * 自定义区域规则 CRUD Hook
 * 作者: TanXiang
 *
 * 职责：管理自定义区域规则的新增、编辑、删除、快捷填充
 */
import { ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { useProxyStore } from "@/stores/proxy.store";
import { useToast } from "@/composables/useToast";
import type { CustomGroupRule } from "@/types";
import { builtinRegions } from "../utils/builtin-regions";

/**
 * 弹窗状态提升为模块级单例：ProxiesView 与 RegionManageModal 各自调用本 Hook，
 * 两侧必须读写同一份 editingRule，否则侧栏「编辑该分组规则」按钮只会在弹窗里
 * 停在规则列表页，进不了编辑表单。
 */
const showRegionModal = ref(false);
/** 当前编辑的规则 */
const editingRule = ref<CustomGroupRule | null>(null);
/** 是否为新增规则（vs 编辑已有规则） */
const isNewRule = ref(false);
/** 是否从侧栏卡片直接点击编辑进入（取消或保存时应直接关闭弹窗，而非退回列表） */
const isDirectCardEdit = ref(false);

/**
 * 自定义区域规则管理 Hook
 */
export function useRegionRules() {
  const proxyStore = useProxyStore();
  const toast = useToast();

  /** 打开区域管理弹窗 */
  function openRegionModal() {
    isDirectCardEdit.value = false;
    showRegionModal.value = true;
  }

  /** 开始新增规则 */
  function addNewRule() {
    isDirectCardEdit.value = false;
    editingRule.value = {
      id: "",
      name: "",
      enabled: true,
      match_type: "keyword",
      // 默认使用 selector 真实策略组，使其自动挂入主选择器（proxy）并支持直接切换
      group_type: "selector",
      keywords: [],
      pattern: "",
      protocols: [],
      // 解锁匹配默认找 Gemini 可用节点（用户可改服务与期望状态）
      unlock: { service: "gemini", status: "yes" },
      order: proxyStore.customGroupRules.length,
    };
    isNewRule.value = true;
  }

  /** 开始编辑已有规则 */
  function editRule(rule: CustomGroupRule) {
    // 旧规则（迁移自 localStorage）可能无 group_type，默认 virtual 保证类型下拉正确回显
    editingRule.value = { group_type: "virtual", ...rule };
    isNewRule.value = false;
  }

  /** 应用内置区域快捷填充 */
  function applyBuiltinRegion(region: { name: string; keywords: string[] }) {
    if (!editingRule.value) return;
    editingRule.value.name = region.name;
    editingRule.value.match_type = "keyword";
    editingRule.value.keywords = [...region.keywords];
  }

  /** 保存规则（新增或更新）；含真实组类型时持久化后带规则重建内核 */
  async function saveRule() {
    if (!editingRule.value) return;
    if (!editingRule.value.name.trim()) {
      toast.warning("请填写区域名称");
      return;
    }
    // unlock 匹配的完整性校验：缺服务/状态时规则永远匹配不到节点
    if (editingRule.value.match_type === "unlock") {
      if (!editingRule.value.unlock?.service || !editingRule.value.unlock?.status) {
        toast.warning("请选择检测服务与期望状态");
        return;
      }
    }
    if (isNewRule.value) {
      const { id, ...ruleData } = editingRule.value;
      await proxyStore.addCustomGroupRule(ruleData);
    } else {
      await proxyStore.updateCustomGroupRule(editingRule.value);
    }
    const directClose = isDirectCardEdit.value;
    editingRule.value = null;
    if (directClose) {
      showRegionModal.value = false;
      isDirectCardEdit.value = false;
    }
    toast.success("区域规则已保存");
    await rebuildIfRealGroups();
  }

  /** 删除规则（若删除的是真实组规则，同样带规则重建内核以移除对应组） */
  async function deleteRule(id: string) {
    const removed = proxyStore.customGroupRules.find((r) => r.id === id);
    await proxyStore.deleteCustomGroupRule(id);
    toast.success("区域规则已删除");
    if (
      removed &&
      (removed.group_type ?? "virtual") !== "virtual" &&
      (await rebuildIfRealGroups())
    ) {
      toast.info("内核已重启", "对应自定义分组已从节点列表移除");
    }
  }

  /**
   * 期望的真实组与内核现状不一致时：invoke custom_groups_apply 并显式传规则
   * （后端先落盘再重建），确保自定义策略组进/出内核且 settings.json 与前端同步。
   * 按"期望 vs 现状"而非"是否存在真实规则"判定——删除唯一的真实组时期望为空、
   * 内核里却还挂着旧组，同样必须重启才能摘掉。返回是否实际重启过。
   */
  async function rebuildIfRealGroups(): Promise<boolean> {
    const rules = proxyStore.customGroupRules;
    const desired = new Set(
      rules
        .filter((r) => r.enabled && (r.group_type ?? "virtual") !== "virtual")
        .map((r) => `custom-${r.name}`)
    );
    const current = new Set(kernelRealGroupTags());
    if (
      desired.size === current.size &&
      [...desired].every((t) => current.has(t))
    ) {
      return false;
    }
    try {
      const res: any = await invoke("custom_groups_apply", {
        rules: JSON.parse(JSON.stringify(rules)),
      });
      if (res?.success) {
        const settled = await waitRealGroupsInited();
        if (settled) {
          toast.success(
            "真实策略组已生成",
            "内核已重启，自定义分组已可在节点列表中查看与切换"
          );
        } else {
          toast.warning(
            "策略组未在内核中生成",
            "该规则没有匹配到节点，或名称与既有分组冲突；列表中已标注「未生效」"
          );
        }
        return true;
      }
      toast.error("自定义分组生成失败", res?.error ?? "未知错误");
      return false;
    } catch (e) {
      toast.error("自定义分组生成失败", e instanceof Error ? e.message : String(e));
      return false;
    }
  }

  /** 内核里现有的自定义真实组 tag（custom- 前缀） */
  function kernelRealGroupTags(): string[] {
    return proxyStore.groups
      .filter((g) => g.tag.startsWith("custom-"))
      .map((g) => g.tag);
  }

  /**
   * 内核重启后轮询分组列表，直到 custom- 前缀的真实自定义组与规则一致。
   * 组的增删只存在于内核，不轮询则侧栏要等下一次 15s 静默刷新才更新
   * （新建完就找不到的观感来源）。返回 false 表示始终不一致——
   * 通常是规则无匹配节点（内核按设计跳过生成）。
   */
  async function waitRealGroupsInited(): Promise<boolean> {
    const expected = new Set(
      proxyStore.customGroupRules
        .filter((r) => r.enabled && (r.group_type ?? "virtual") !== "virtual")
        .map((r) => `custom-${r.name}`)
    );
    for (let i = 0; i < 10; i++) {
      await proxyStore.refreshGroups();
      const inKernel = kernelRealGroupTags();
      if (
        inKernel.length === expected.size &&
        inKernel.every((t) => expected.has(t))
      ) {
        return true;
      }
      await new Promise((r) => setTimeout(r, 500));
    }
    return false;
  }

  /**
   * 从分组卡片直接编辑规则：按名称打开弹窗并进入编辑态
   * （真实组 tag 为 custom-{name}，虚拟组 tag 为 custom:{name}，统一去前缀查规则）
   */
  function editRuleByTag(tag: string) {
    const name = tag.replace(/^custom[:-]/, "");
    const rule = proxyStore.customGroupRules.find(
      (r) => r.name === name
    );
    if (!rule) {
      toast.warning("未找到对应规则，可能已被删除");
      return;
    }
    isDirectCardEdit.value = true;
    editRule(rule);
    showRegionModal.value = true;
  }

  /** 取消编辑：若从卡片直接跳转进入，则直接关闭弹窗；若从管理弹窗进入，则退回规则列表 */
  function cancelEdit() {
    editingRule.value = null;
    if (isDirectCardEdit.value) {
      showRegionModal.value = false;
      isDirectCardEdit.value = false;
    }
  }

  /** 关闭区域管理弹窗 */
  function closeRegionModal() {
    showRegionModal.value = false;
    editingRule.value = null;
    isDirectCardEdit.value = false;
  }

  return {
    // 状态
    showRegionModal,
    editingRule,
    isNewRule,
    isDirectCardEdit,
    builtinRegions,
    // 方法
    openRegionModal,
    addNewRule,
    editRule,
    editRuleByTag,
    cancelEdit,
    applyBuiltinRegion,
    saveRule,
    deleteRule,
    closeRegionModal,
    rebuildIfRealGroups,
  };
}
