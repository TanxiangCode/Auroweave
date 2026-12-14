import { describe, expect, it } from "vitest";
import type { ProxyGroup, ProxyNode } from "@/types";
import type { SelectionExplain } from "@/api/ipc/proxy";
import { groupDisplayName } from "@/utils/region";
import {
  dualLatencyText,
  explainOutcomeText,
  getLatencyTestNodeTags,
  hasProxyGroupTag,
} from "@/views/ProxiesView/utils/proxy-page";

const group = (tag: string, type: ProxyGroup["type"] = "selector"): ProxyGroup => ({
  tag,
  type,
  proxies: [],
});

const node = (tag: string, type: ProxyNode["type"]): ProxyNode => ({ tag, type });

describe("代理页分组选择辅助函数", () => {
  it("URL query 可命中真实组和 custom: 虚拟组", () => {
    const realGroups = [group("proxy"), group("auto", "urltest")];
    const virtualGroups = [group("custom:日本优选")];

    expect(hasProxyGroupTag(realGroups, virtualGroups, "auto")).toBe(true);
    expect(hasProxyGroupTag(realGroups, virtualGroups, "custom:日本优选")).toBe(true);
    expect(hasProxyGroupTag(realGroups, virtualGroups, "custom:不存在")).toBe(false);
    expect(hasProxyGroupTag(realGroups, virtualGroups, undefined)).toBe(false);
  });
});

describe("代理页批量延迟节点筛选", () => {
  it("虚拟 custom: 组的 rawNodes 可直接提取物理节点", () => {
    const rawNodes = [
      node("日本-01", "vless"),
      node("日本-02", "hysteria2"),
      node("内部选择器", "selector"),
      node("自动优选", "urltest"),
    ];

    expect(getLatencyTestNodeTags(rawNodes)).toEqual(["日本-01", "日本-02"]);
  });
});

describe("地区分组识别（探测面改造回归）", () => {
  // 2026-09-28：auto / 地区组 / 自定义组由 urltest 降级为 selector，
  // 侧栏地区分组若仍按 type==="urltest" 判定会全部消失。
  // 真实判据（useProxyGroups.regionGroups）已改为 tag 后缀匹配，
  // 此处以等价谓词锁定该契约。
  const systemTags = ["proxy", "auto", "balance"];
  const isRegion = (g: ProxyGroup) =>
    !systemTags.includes(g.tag) &&
    !g.tag.startsWith("custom-") &&
    g.tag.endsWith("-auto");

  it("selector 类型的地区组仍被识别（改造前会漏）", () => {
    const groups = [
      group("proxy"),
      group("auto"),
      group("balance"),
      group("US-auto", "selector"),
      group("JP-auto", "selector"),
      group("custom-Gemini可用", "selector"),
      group("其他普通组", "selector"),
    ];
    expect(groups.filter(isRegion).map((g) => g.tag)).toEqual(["US-auto", "JP-auto"]);
  });

  it("系统组与 custom- 前缀组不被误判为地区组", () => {
    const groups = [
      group("auto", "selector"),
      group("balance", "selector"),
      group("custom-Gemini可用", "selector"),
    ];
    expect(groups.filter(isRegion)).toHaveLength(0);
  });

  it("urltest 类型的老配置也能识别（向后兼容）", () => {
    const groups = [group("US-auto", "urltest"), group("JP-auto", "urltest")];
    expect(groups.filter(isRegion)).toHaveLength(2);
  });
});

describe("策略组友好名称展示 (groupDisplayName)", () => {
  it("将自定义组前缀 custom- / custom: 映射为中文", () => {
    expect(groupDisplayName("custom-Gemini可用")).toBe("自定义-Gemini可用");
    expect(groupDisplayName("custom:日本优选")).toBe("自定义-日本优选");
  });

  it("系统内置组、地区组与普通节点保持预期展示名", () => {
    expect(groupDisplayName("proxy")).toBe("主选择器");
    expect(groupDisplayName("auto")).toBe("自动优选");
    expect(groupDisplayName("balance")).toBe("负载均衡");
    expect(groupDisplayName("US-auto")).toBe("美国 · 自动优选");
    expect(groupDisplayName("日本-01")).toBe("日本-01");
  });
});

describe("自动选点解释文案 (explainOutcomeText)", () => {
  const explain = (over: Partial<SelectionExplain>): SelectionExplain => ({
    at: 0,
    group: "auto",
    current: "NodeA",
    current_light_ms: 100,
    current_hot_ms: null,
    current_score: 120,
    current_failed: false,
    best: null,
    target: null,
    outcome: "hold",
    hold_remaining_ms: null,
    required_gain_ms: null,
    detail: null,
    ...over,
  });

  it("驻留期剩余按分钟/秒展示", () => {
    expect(
      explainOutcomeText(explain({ outcome: "hold_window", hold_remaining_ms: 240_000 }))
    ).toBe("刚切换过，4 分钟后再比较");
    expect(
      explainOutcomeText(explain({ outcome: "hold_window", hold_remaining_ms: 42_000 }))
    ).toBe("刚切换过，42 秒后再比较");
  });

  it("增益不足时带上本次所需阈值", () => {
    expect(
      explainOutcomeText(explain({ outcome: "hold_insufficient_gain", required_gain_ms: 120 }))
    ).toContain("120ms");
    expect(
      explainOutcomeText(explain({ outcome: "hold_insufficient_gain", required_gain_ms: null }))
    ).toBe("更快候选的提升幅度不够大");
  });

  it("切换与典型 Hold 原因均有可读说明", () => {
    expect(explainOutcomeText(explain({ outcome: "switched_emergency" }))).toContain("故障转移");
    expect(explainOutcomeText(explain({ outcome: "hold_pinned" }))).toContain("手动选择");
    expect(explainOutcomeText(explain({ outcome: "hold_preflight_failed" }))).toContain("真实连接");
    expect(explainOutcomeText(explain({ outcome: "hold_already_optimal" }))).toBe("当前已是最快节点");
  });
});

describe("双口径延迟文案 (dualLatencyText)", () => {
  it("同时展示测试延迟与真实路径延迟", () => {
    expect(dualLatencyText(90, 420)).toBe("（测试 90ms / 真实路径 420ms）");
  });

  it("缺少真实路径观测时只展示测试延迟", () => {
    expect(dualLatencyText(90, null)).toBe("（测试 90ms）");
  });

  it("两种口径都缺失时返回空串（不产生空括号）", () => {
    expect(dualLatencyText(null, null)).toBe("");
  });
});
