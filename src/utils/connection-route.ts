/**
 * 连接路由解析与局域网来源判定工具
 *
 * 集中处理 ClashAPI chains 解析（兼容 sing-box 物理节点在前的顺序）、
 * 策略组递归叶子解析、转发链展示顺序归一化以及局域网来源 IP 判定。
 */
import type { ProxyGroup } from "@/types";
import { groupDisplayName } from "./region";

/** 内置基础出站标签（非实体代理节点） */
const TERMINAL_OUTBOUND_TAGS = new Set(["direct", "block", "reject"]);

/** 系统内置策略组标签 */
const SYSTEM_STRATEGY_TAGS = new Set(["proxy", "auto", "balance"]);

/** 归一化提取非空字符串 */
function cleanTag(tag?: string): string {
  return (tag || "").trim();
}

/**
 * 判断标签是否为策略组（而非实体物理节点）
 */
export function isStrategyGroupTag(tag: string, groups: ProxyGroup[] = []): boolean {
  const t = cleanTag(tag);
  if (!t) return false;
  const lower = t.toLowerCase();
  if (SYSTEM_STRATEGY_TAGS.has(lower)) return true;
  if (lower.endsWith("-auto") || lower.startsWith("custom-") || lower.startsWith("custom:")) {
    return true;
  }
  return groups.some((g) => g.tag === t);
}

/**
 * 递归追溯策略组当前选中的叶子物理节点（最多 6 层防止环路）
 */
export function resolveLeafTagFromGroups(startTag: string, groups: ProxyGroup[] = []): string {
  let curr = cleanTag(startTag);
  let depth = 0;
  while (depth < 6 && curr) {
    const grp = groups.find((g) => g.tag === curr);
    if (grp && grp.now && grp.now !== curr) {
      curr = grp.now.trim();
      depth++;
    } else {
      break;
    }
  }
  return curr;
}

/** 判断是否为有效非终端物理节点候选 */
function isConcreteNodeCandidate(tag: string, groups: ProxyGroup[]): boolean {
  const t = cleanTag(tag);
  if (!t) return false;
  if (TERMINAL_OUTBOUND_TAGS.has(t.toLowerCase())) return false;
  return !isStrategyGroupTag(t, groups);
}

/**
 * 解析连接最终承载流量的实际物理节点名称
 *
 * sing-box ClashAPI 的 `chains` 真实顺序为 `[物理节点, ..., 子策略组, 顶层策略组]`，
 * 同时兼容 `[顶层策略组, ..., 物理节点]` 顺序；若整条链仅含策略组则通过 `groups` 递归解析叶子节点。
 */
export function resolveConnectionNodeName(
  rec: { type: string; outbound: string; chains?: string[] },
  groups: ProxyGroup[] = []
): string {
  if (rec.type === "direct") return "直连 (Direct)";
  if (rec.type === "blocked") return "已阻断";

  const chains = (rec.chains || []).map((c) => cleanTag(c)).filter(Boolean);
  if (chains.length > 0) {
    const first = chains[0];
    if (isConcreteNodeCandidate(first, groups)) {
      return first;
    }

    const last = chains[chains.length - 1];
    if (isConcreteNodeCandidate(last, groups)) {
      return last;
    }

    const anyConcrete = chains.find((c) => isConcreteNodeCandidate(c, groups));
    if (anyConcrete) {
      return anyConcrete;
    }

    // 整条 chains 均为策略组：优先取非顶层 "proxy" 的更具体子策略组向下解析
    const specificGroup = chains.find((c) => c.toLowerCase() !== "proxy") || first;
    const leaf = resolveLeafTagFromGroups(specificGroup, groups);
    if (leaf) return leaf;
  }

  const baseOutbound = cleanTag(rec.outbound) || "proxy";
  const resolved = resolveLeafTagFromGroups(baseOutbound, groups);
  return resolved || "代理";
}

/**
 * 解析连接命中的出站策略友好名称（策略组层级，用于与实际物理节点区分）
 */
export function resolveOutboundStrategyName(
  rec: { type: string; outbound: string; chains?: string[] },
  groups: ProxyGroup[] = []
): string {
  if (rec.type === "direct") return "直连 (Direct)";
  if (rec.type === "blocked") return "已阻断";

  const chains = (rec.chains || []).map((c) => cleanTag(c)).filter(Boolean);
  const strategyTags = chains.filter((c) => isStrategyGroupTag(c, groups));
  if (strategyTags.length > 0) {
    // 优先展示业务/地区子策略组（如 custom-Gemini可用 / HK-auto），否则展示 proxy/auto 等
    const specific = strategyTags.find((c) => c.toLowerCase() !== "proxy") || strategyTags[0];
    return groupDisplayName(specific);
  }

  const base = cleanTag(rec.outbound) || "proxy";
  return groupDisplayName(base);
}

/**
 * 将转发链归一化为「策略组 → 子组 → 物理节点」的阅读顺序
 */
export function formatForwardChain(
  chains: string[] | undefined,
  groups: ProxyGroup[] = []
): string[] {
  const list = (chains || []).map((c) => cleanTag(c)).filter(Boolean);
  if (list.length <= 1) return list;

  // 若首项不是策略组而末项是策略组，说明是 sing-box 原始「节点 → ... → 顶层组」顺序，翻转为阅读顺序
  const firstIsGroup = isStrategyGroupTag(list[0], groups);
  const lastIsGroup = isStrategyGroupTag(list[list.length - 1], groups);
  if (!firstIsGroup && lastIsGroup) {
    return [...list].reverse();
  }
  return list;
}

/**
 * 规范化 IP 字符串：去除空格、方括号以及 IPv4-mapped IPv6 前缀 `::ffff:`
 */
export function normalizeIp(ip?: string): string {
  let clean = (ip || "").trim();
  if (!clean) return "";
  if (clean.startsWith("[") && clean.endsWith("]")) {
    clean = clean.slice(1, -1).trim();
  }
  if (clean.toLowerCase().startsWith("::ffff:")) {
    clean = clean.slice(7);
  }
  return clean;
}

/**
 * 判定连接来源 IP 是否为局域网外部设备（排除本机回环与本机 TUN 接口地址）
 */
export function isLanClientIp(sourceIP?: string, connType?: string): boolean {
  const ip = normalizeIp(sourceIP);
  if (!ip) return false;
  const lower = ip.toLowerCase();

  // 本机回环或未指定地址
  if (
    lower === "localhost" ||
    lower === "0.0.0.0" ||
    lower === "::" ||
    lower === "::1" ||
    lower.startsWith("127.")
  ) {
    return false;
  }

  // 本机 TUN 虚拟网卡地址段（Auroweave 默认 172.19.0.1/30 与 fdfe:dcba:9874::1/126）
  const isTunType = (connType || "").toLowerCase().includes("tun");
  if (
    lower === "172.19.0.1" ||
    lower === "172.19.0.2" ||
    lower.startsWith("fdfe:dcba:9874:") ||
    (isTunType && lower.startsWith("172.19.0."))
  ) {
    return false;
  }

  return true;
}
