/**
 * 自定义分组规则公共常量与辅助函数
 * 作者: TanXiang
 *
 * 统一封装单选/多选字段兼容、去重规范化与显示标签，供 Store、Hook、弹窗与视图共用（DRY）。
 */
import type {
  CustomGroupRule,
  GroupMatchType,
  MatchCombineLogic,
  UnlockMatchConfig,
  UnlockServiceId,
  UnlockStatus,
} from "@/types";

/** 匹配方式选项元数据 */
export const MATCH_TYPE_OPTIONS: readonly {
  value: GroupMatchType;
  label: string;
  shortLabel: string;
}[] = [
  { value: "keyword", label: "关键词匹配", shortLabel: "关键词" },
  { value: "regex", label: "正则表达式", shortLabel: "正则" },
  { value: "protocol", label: "协议类型", shortLabel: "协议" },
  { value: "unlock", label: "解锁检测结果", shortLabel: "解锁" },
];

/** 常用 sing-box 出站协议选项 */
export const COMMON_PROTOCOL_OPTIONS: readonly string[] = [
  "vless",
  "vmess",
  "trojan",
  "shadowsocks",
  "hysteria2",
  "tuic",
  "anytls",
  "wireguard",
  "socks",
  "http",
];

/** 解锁期望状态选项 */
export const UNLOCK_STATUS_OPTIONS: readonly {
  value: UnlockStatus;
  label: string;
}[] = [
  { value: "yes", label: "可用" },
  { value: "risky", label: "风控疑似" },
  { value: "no", label: "地区封锁" },
  { value: "failed", label: "不可达" },
];

const VALID_MATCH_TYPES = new Set<GroupMatchType>([
  "keyword",
  "regex",
  "protocol",
  "unlock",
]);

/** 按顺序去重 */
function uniqueArray<T>(items: readonly T[]): T[] {
  const seen = new Set<T>();
  const out: T[] = [];
  for (const item of items) {
    if (!seen.has(item)) {
      seen.add(item);
      out.push(item);
    }
  }
  return out;
}

/** 清理字符串数组（去空白、过滤空项、去重） */
export function cleanStringList(items?: readonly string[]): string[] {
  if (!Array.isArray(items)) return [];
  const out: string[] = [];
  const seen = new Set<string>();
  for (const raw of items) {
    const trimmed = String(raw ?? "").trim();
    if (!trimmed || seen.has(trimmed)) continue;
    seen.add(trimmed);
    out.push(trimmed);
  }
  return out;
}

/** 获取规则生效的匹配方式列表（兼容旧版单选 match_type 与新版多选 match_types） */
export function getEffectiveMatchTypes(
  rule: Pick<CustomGroupRule, "match_type" | "match_types">
): GroupMatchType[] {
  if (Array.isArray(rule.match_types) && rule.match_types.length > 0) {
    const filtered = uniqueArray(
      rule.match_types.filter((t): t is GroupMatchType => VALID_MATCH_TYPES.has(t))
    );
    if (filtered.length > 0) return filtered;
  }
  const fallback = VALID_MATCH_TYPES.has(rule.match_type) ? rule.match_type : "keyword";
  return [fallback];
}

/** 获取多匹配方式组合逻辑（默认 all=同时满足） */
export function getEffectiveMatchLogic(
  rule: Pick<CustomGroupRule, "match_logic">
): MatchCombineLogic {
  return rule.match_logic === "any" ? "any" : "all";
}

/** 判断规则是否包含解锁检测匹配 */
export function ruleHasUnlockMatch(
  rule: Pick<CustomGroupRule, "match_type" | "match_types">
): boolean {
  return getEffectiveMatchTypes(rule).includes("unlock");
}

/** 获取生效的解锁检测服务列表 */
export function getEffectiveUnlockServices(
  unlock?: Partial<UnlockMatchConfig>
): UnlockServiceId[] {
  if (!unlock) return [];
  if (Array.isArray(unlock.services) && unlock.services.length > 0) {
    const filtered = uniqueArray(unlock.services.filter(Boolean));
    if (filtered.length > 0) return filtered;
  }
  return unlock.service ? [unlock.service] : [];
}

/** 获取生效的解锁期望状态列表 */
export function getEffectiveUnlockStatuses(
  unlock?: Partial<UnlockMatchConfig>
): UnlockStatus[] {
  if (!unlock) return [];
  if (Array.isArray(unlock.statuses) && unlock.statuses.length > 0) {
    const filtered = uniqueArray(unlock.statuses.filter(Boolean));
    if (filtered.length > 0) return filtered;
  }
  return unlock.status ? [unlock.status] : [];
}

/** 获取多解锁服务组合逻辑（默认 all=全部满足） */
export function getEffectiveUnlockServiceMode(
  unlock?: Partial<UnlockMatchConfig>
): MatchCombineLogic {
  return unlock?.service_mode === "any" ? "any" : "all";
}

/** 规范化规则对象（深拷贝、补齐多选数组并回写旧版单选主字段，保证前后端双向兼容） */
export function normalizeCustomGroupRule(rule: CustomGroupRule): CustomGroupRule {
  const matchTypes = getEffectiveMatchTypes(rule);
  const matchLogic = getEffectiveMatchLogic(rule);
  const services = getEffectiveUnlockServices(rule.unlock);
  const statuses = getEffectiveUnlockStatuses(rule.unlock);
  const serviceMode = getEffectiveUnlockServiceMode(rule.unlock);

  const normalizedServices: UnlockServiceId[] =
    services.length > 0 ? services : ["gemini"];
  const normalizedStatuses: UnlockStatus[] =
    statuses.length > 0 ? statuses : ["yes"];

  return {
    ...rule,
    group_type: rule.group_type ?? "virtual",
    match_type: matchTypes[0],
    match_types: matchTypes,
    match_logic: matchLogic,
    keywords: cleanStringList(rule.keywords),
    pattern: rule.pattern ?? "",
    protocols: cleanStringList(rule.protocols),
    unlock: {
      service: normalizedServices[0],
      status: normalizedStatuses[0],
      services: normalizedServices,
      statuses: normalizedStatuses,
      service_mode: serviceMode,
    },
  };
}

/** 匹配方式短标签 */
export function matchTypeShortLabel(t: string): string {
  return MATCH_TYPE_OPTIONS.find((opt) => opt.value === t)?.shortLabel ?? t;
}
