/**
 * 连接路由解析、转发链归一化与局域网来源判定单元测试
 */
import { describe, it, expect } from "vitest";
import type { ProxyGroup } from "@/types";
import {
  resolveConnectionNodeName,
  resolveOutboundStrategyName,
  formatForwardChain,
  isLanClientIp,
  normalizeIp,
} from "@/utils/connection-route";
import { translateConnection } from "@/utils/semantic-translator";

const mockGroups: ProxyGroup[] = [
  {
    tag: "proxy",
    type: "selector",
    proxies: ["auto", "custom-Gemini可用", "HK-auto"],
    now: "auto",
  },
  {
    tag: "auto",
    type: "urltest",
    proxies: ["🇭🇰 香港-01", "🇩🇪 德国-法兰克福-hy2-Ultra"],
    now: "🇭🇰 香港-01",
  },
  {
    tag: "custom-Gemini可用",
    type: "selector",
    proxies: ["🇩🇪 德国-法兰克福-hy2-Ultra"],
    now: "🇩🇪 德国-法兰克福-hy2-Ultra",
  },
];

describe("resolveConnectionNodeName", () => {
  it("应兼容 sing-box 物理节点在前的 chains 顺序", () => {
    const name = resolveConnectionNodeName(
      {
        type: "proxied",
        outbound: "proxy",
        chains: ["🇩🇪 德国-法兰克福-hy2-Ultra", "custom-Gemini可用", "proxy"],
      },
      mockGroups
    );
    expect(name).toBe("🇩🇪 德国-法兰克福-hy2-Ultra");
  });

  it("应兼容策略组在前的 chains 顺序", () => {
    const name = resolveConnectionNodeName(
      {
        type: "proxied",
        outbound: "proxy",
        chains: ["proxy", "auto", "HK-01"],
      },
      mockGroups
    );
    expect(name).toBe("HK-01");
  });

  it("chains 仅包含策略组时应通过 groups 递归解析叶子节点", () => {
    const name = resolveConnectionNodeName(
      {
        type: "proxied",
        outbound: "proxy",
        chains: ["proxy"],
      },
      mockGroups
    );
    expect(name).toBe("🇭🇰 香港-01");
  });

  it("direct 与 blocked 类型应返回对应标准文案", () => {
    expect(resolveConnectionNodeName({ type: "direct", outbound: "direct" }, mockGroups)).toBe(
      "直连 (Direct)"
    );
    expect(resolveConnectionNodeName({ type: "blocked", outbound: "block" }, mockGroups)).toBe(
      "已阻断"
    );
  });
});

describe("resolveOutboundStrategyName & formatForwardChain", () => {
  it("优先展示更具体的业务/地区策略组", () => {
    const strategy = resolveOutboundStrategyName(
      {
        type: "proxied",
        outbound: "proxy",
        chains: ["🇩🇪 德国-法兰克福-hy2-Ultra", "custom-Gemini可用", "proxy"],
      },
      mockGroups
    );
    expect(strategy).toBe("自定义-Gemini可用");
  });

  it("将 sing-box 原始链条翻转为策略组到物理节点的阅读顺序", () => {
    const ordered = formatForwardChain(
      ["🇩🇪 德国-法兰克福-hy2-Ultra", "custom-Gemini可用", "proxy"],
      mockGroups
    );
    expect(ordered).toEqual(["proxy", "custom-Gemini可用", "🇩🇪 德国-法兰克福-hy2-Ultra"]);
  });
});

describe("isLanClientIp & normalizeIp", () => {
  it("能剥离 IPv4-mapped IPv6 前缀与方括号", () => {
    expect(normalizeIp("[::ffff:192.168.1.50]")).toBe("192.168.1.50");
  });

  it("识别局域网设备 IP 并排除本机回环与 TUN 接口地址", () => {
    expect(isLanClientIp("192.168.1.50")).toBe(true);
    expect(isLanClientIp("::ffff:192.168.1.50")).toBe(true);
    expect(isLanClientIp("10.0.0.8")).toBe(true);
    expect(isLanClientIp("fe80::1")).toBe(true);

    expect(isLanClientIp("127.0.0.1")).toBe(false);
    expect(isLanClientIp("::1")).toBe(false);
    expect(isLanClientIp("")).toBe(false);
    expect(isLanClientIp("172.19.0.1", "tun")).toBe(false);
    expect(isLanClientIp("fdfe:dcba:9874::1", "tun")).toBe(false);
  });
});

describe("translateConnection 局域网接入识别", () => {
  it("无本地进程名的局域网来源连接应标记为局域网设备", () => {
    const rec = translateConnection({
      id: "lan-1",
      destination: "github.com",
      port: 443,
      outbound: "proxy",
      chains: ["🇩🇪 德国-法兰克福-hy2-Ultra", "proxy"],
      sourceIP: "::ffff:192.168.1.50",
      sourcePort: 54321,
      network: "tcp",
    });

    expect(rec.isLanClient).toBe(true);
    expect(rec.sourceIP).toBe("192.168.1.50");
    expect(rec.appDisplayName).toBe("局域网设备 (192.168.1.50)");
    expect(rec.securityBadges[0]).toBe("局域网接入");
  });
});
