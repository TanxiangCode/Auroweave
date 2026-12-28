/**
 * 自定义分流规则多条目解析、格式化与预置 SRS 规则集目录
 *
 * 与 Rust 后端 `parse_custom_rule_payloads` 保持完全一致的拆分规则：
 * - `domain_regex` 仅按换行拆分（保留正则中的 `{1,3}` 逗号）
 * - 其他类型支持换行、中英文逗号、分号、顿号、空格拆分及 `#` 行内注释
 *
 * 规则真源统一位于仓库根目录 `rulesets/src/*.json` 与 `rulesets/catalog.json`：
 * - 前端不再硬编码任何域名/IP 列表；
 * - 打包时自动编译最新 `.srs` 随安装包内置（离线兜底），联网后每 24 小时自动从远端 `rulesets` 分支更新。
 */

import rulesetCatalog from "../../rulesets/catalog.json";

export type CustomRulePresetCategory =
  | "ai"
  | "dev"
  | "media"
  | "social"
  | "gaming"
  | "productivity";

export const CUSTOM_RULE_PRESET_CATEGORIES: Array<{
  id: "all" | CustomRulePresetCategory;
  label: string;
}> = [
  { id: "all", label: "全部" },
  { id: "ai", label: "AI 大模型" },
  { id: "dev", label: "开发与云" },
  { id: "media", label: "流媒体" },
  { id: "social", label: "社交通讯" },
  { id: "gaming", label: "游戏平台" },
  { id: "productivity", label: "效率与办公" },
];

export interface CustomRulePreset {
  id: string;
  category: CustomRulePresetCategory;
  label: string;
  name: string;
  rule_type: "rule_set";
  source_rule_type: "domain" | "domain_suffix" | "domain_keyword" | "domain_regex" | "ip_cidr";
  description: string;
  item_count: number;
}

interface CatalogRuleSetEntry {
  id: string;
  label: string;
  category: string;
  rule_type: string;
  description: string;
  item_count: number;
}

/** 从唯一真源 `rulesets/catalog.json` 派生的预置 SRS 规则集目录（前端零硬编码域名/IP） */
export const CUSTOM_RULE_PRESETS: CustomRulePreset[] = (
  rulesetCatalog.rulesets as CatalogRuleSetEntry[]
).map((entry) => ({
  id: entry.id,
  category: entry.category as CustomRulePresetCategory,
  label: entry.label,
  name: `${entry.label}（规则集）`,
  rule_type: "rule_set",
  source_rule_type: entry.rule_type as CustomRulePreset["source_rule_type"],
  description: entry.description,
  item_count: entry.item_count,
}));

/**
 * 解析自定义规则 payload 为去重后的有序条目数组
 */
export function parseCustomRulePayloads(ruleType: string, payload: string): string[] {
  const result: string[] = [];
  const seen = new Set<string>();

  for (const rawLine of payload.split(/\r?\n/)) {
    const trimmedLine = rawLine.trim();
    if (!trimmedLine) continue;

    if (ruleType === "domain_regex") {
      if (!seen.has(trimmedLine)) {
        seen.add(trimmedLine);
        result.push(trimmedLine);
      }
      continue;
    }

    const cleanLine = trimmedLine.split("#")[0].trim();
    if (!cleanLine) continue;

    for (const token of cleanLine.split(/[,，、;；\s]+/)) {
      const item = token.trim();
      if (item && !seen.has(item)) {
        seen.add(item);
        result.push(item);
      }
    }
  }

  return result;
}

/**
 * 将自定义规则 payload 规范化为每行一条的标准存储格式
 */
export function normalizeCustomRulePayload(ruleType: string, payload: string): string {
  return parseCustomRulePayloads(ruleType, payload).join("\n");
}

/**
 * 校验单条 CIDR 网段（与 Rust 后端 `is_valid_cidr` 及内核 `netip.ParsePrefix` 保持一致）
 */
export function isValidCidrEntry(entry: string): boolean {
  const slashIdx = entry.indexOf("/");
  if (slashIdx <= 0 || slashIdx !== entry.lastIndexOf("/")) return false;
  const addr = entry.slice(0, slashIdx);
  const prefixStr = entry.slice(slashIdx + 1);
  if (!/^(0|[1-9]\d*)$/.test(prefixStr)) return false;
  const prefix = Number(prefixStr);

  // IPv4
  if (/^\d{1,3}(\.\d{1,3}){3}$/.test(addr)) {
    const octets = addr.split(".");
    if (octets.some((o) => (o.length > 1 && o.startsWith("0")) || Number(o) > 255)) {
      return false;
    }
    return prefix <= 32;
  }

  // IPv6
  if (addr.includes(":")) {
    if (prefix > 128) return false;
    const parts = addr.split("::");
    if (parts.length > 2) return false;
    const left = parts[0] ? parts[0].split(":") : [];
    const right = parts.length === 2 && parts[1] ? parts[1].split(":") : [];
    const groups = [...left, ...right];
    if (parts.length === 1 && groups.length !== 8) return false;
    if (parts.length === 2 && groups.length >= 8) return false;
    return groups.every((g) => /^[0-9a-fA-F]{1,4}$/.test(g));
  }

  return false;
}

/**
 * 获取自定义规则卡片的展示主标题：优先规则组名称，否则回退首条匹配项
 */
export function getCustomRuleDisplayTitle(rule: {
  name?: string;
  rule_type: string;
  payload: string;
}): string {
  if (rule.name && rule.name.trim()) return rule.name.trim();
  const items = parseCustomRulePayloads(rule.rule_type, rule.payload);
  return items[0] || rule.payload;
}

export interface ExistingCustomRuleLike {
  id: string;
  name?: string;
  rule_type: string;
  payload: string;
}

/**
 * 判断预置 SRS 规则集是否已添加到自定义规则中
 */
export function isPresetAdded(
  preset: Pick<CustomRulePreset, "id">,
  rules: ExistingCustomRuleLike[]
): boolean {
  const target = preset.id.toLowerCase();
  return rules.some((rule) => {
    if (rule.rule_type !== "rule_set") return false;
    const ids = parseCustomRulePayloads("rule_set", rule.payload).map((s) =>
      s.toLowerCase().replace(/\.srs$/, "")
    );
    return ids.includes(target);
  });
}
