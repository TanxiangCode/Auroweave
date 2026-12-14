import type { ProxyGroup, ProxyNode } from "@/types";
import type { SelectionExplain } from "@/api/ipc/proxy";

/** ClashAPI 策略组类型：这些类型本身不是可测速的物理节点。 */
const NON_TESTABLE_PROXY_TYPES = new Set(["selector", "urltest", "fallback", "loadbalance"]);

/** 判断 URL query 或当前选择指向的分组是否真实可见（包含虚拟 custom: 分组）。 */
export function hasProxyGroupTag(
  groups: ProxyGroup[],
  customGroups: ProxyGroup[],
  tag: string | undefined
): boolean {
  if (!tag) return false;
  return groups.some((group) => group.tag === tag)
    || customGroups.some((group) => group.tag === tag);
}

/** 从当前视图原始节点中提取可发起延迟测试的物理节点 tag。 */
export function getLatencyTestNodeTags(nodes: ProxyNode[]): string[] {
  return nodes
    .filter((node) => !NON_TESTABLE_PROXY_TYPES.has(node.type.toLowerCase()))
    .map((node) => node.tag);
}

/** 把自动选点解释翻译为可读文案；数字型细节附在括号里 */
export function explainOutcomeText(sel: SelectionExplain): string {
  switch (sel.outcome) {
    case "switched":
      return "已自动切换到更快的节点";
    case "switched_emergency":
      return "当前节点失效，已自动故障转移";
    case "switched_fast":
      return "已自动切换到可用节点";
    case "hold_suspended":
      return "正在批量测速或解锁，自动优选暂停";
    case "hold_just_released":
      return "批量任务刚结束，等待一轮干净数据";
    case "hold_no_members":
      return "没有可用的候选节点";
    case "hold_kernel_unavailable":
      return "核心服务暂不可用，保持当前节点";
    case "hold_taken_over":
      return "当前出口由手动选择管理，自动优选暂停";
    case "hold_empty_selectable":
      return "候选节点与当前分组不匹配";
    case "hold_no_candidate":
      return "所有候选都未测通，保持当前节点";
    case "hold_pinned":
      return "最近手动选择了当前节点，暂不自动切换";
    case "hold_window": {
      const ms = sel.hold_remaining_ms ?? 0;
      const remain =
        ms >= 60_000
          ? `${Math.ceil(ms / 60_000)} 分钟`
          : `${Math.max(1, Math.ceil(ms / 1000))} 秒`;
      return `刚切换过，${remain}后再比较`;
    }
    case "hold_insufficient_gain": {
      const gain = sel.required_gain_ms;
      return gain
        ? `更快候选的提升幅度不够大（需快 ${gain}ms 才切换）`
        : "更快候选的提升幅度不够大";
    }
    case "hold_already_optimal":
      return "当前已是最快节点";
    case "hold_preflight_failed":
      return "更快候选在真实连接上不可用，保持当前";
    case "hold_preflight_kernel_unavailable":
      return "核心服务暂不可用，跳过本轮切换";
    case "hold_switch_failed":
      return "切换指令未生效，保持当前节点";
    default:
      return "";
  }
}

/** 双口径延迟文案：测试延迟（卡片口径）与真实路径延迟（守卫/预检口径） */
export function dualLatencyText(light: number | null, hot: number | null): string {
  const parts: string[] = [];
  if (light != null) parts.push(`测试 ${light}ms`);
  if (hot != null) parts.push(`真实路径 ${hot}ms`);
  return parts.length ? `（${parts.join(" / ")}）` : "";
}
