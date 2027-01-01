/**
 * DNS 地址规整单测
 *
 * 设置页是自由文本输入，落盘值会被后端 `split_dns_scheme` 直接映射成
 * sing-box DNS server 的 `type`。这里的核心风险是**口径漂移**：
 * 1. 前端放过后端不认的 scheme（如 tls://）→ 内核拒载整份配置，应用起不来；
 * 2. 远端 DoH 接受明文承载（udp://）→ 代理侧解析变明文，失去防污染意义；
 * 3. path 未剥离（https://dns.google/dns-query）→ server 字段带路径，配置非法；
 * 4. 主备同址判重时被 scheme 差异绕过（https://A 与 udp://A 实为同一台）。
 */
import { describe, it, expect } from "vitest";
import {
  canRaceDns,
  sameDnsServer,
  normalizeDnsAddress,
  resolveDnsAddress,
  stripDnsScheme,
} from "@/utils/dns-address";
import { DEFAULT_BACKUP_DNS, DEFAULT_BOOTSTRAP_DNS } from "@/constants";

describe("自动节点解析", () => {
  it("默认主备用不同的 HTTPS 上游，旧 UDP 设置不触发并行", () => {
    expect(canRaceDns(DEFAULT_BOOTSTRAP_DNS, DEFAULT_BACKUP_DNS)).toBe(true);
    expect(canRaceDns(DEFAULT_BOOTSTRAP_DNS, "udp://114.114.114.114")).toBe(false);
    expect(canRaceDns("tcp://223.5.5.5", DEFAULT_BACKUP_DNS)).toBe(false);
  });
  it("重复地址不会产生第二次请求", () => {
    expect(canRaceDns("DOH.pub.", "https://doh.pub")).toBe(false);
    expect(sameDnsServer("2001:db8::1", "https://2001:db8:0:0:0:0:0:1")).toBe(true);
  });
});

describe("bootstrap 地址规整", () => {
  it("保留受支持 scheme 并剥离 path", () => {
    expect(normalizeDnsAddress("udp://119.29.29.29", "bootstrap")).toBe("udp://119.29.29.29");
    expect(normalizeDnsAddress("tcp://223.5.5.5", "bootstrap")).toBe("tcp://223.5.5.5");
    expect(normalizeDnsAddress("https://dns.alidns.com/dns-query", "bootstrap")).toBe(
      "https://dns.alidns.com",
    );
    expect(normalizeDnsAddress("  UDP://114.114.114.114  ", "bootstrap")).toBe(
      "udp://114.114.114.114",
    );
  });

  it("无 scheme 时按历史语义只留 host", () => {
    expect(normalizeDnsAddress("223.5.5.5", "bootstrap")).toBe("223.5.5.5");
    expect(normalizeDnsAddress("http://doh.pub/some/path", "bootstrap")).toBe("doh.pub");
    expect(normalizeDnsAddress("2400:3200::1", "bootstrap")).toBe("2400:3200::1");
  });

  it("拒绝需要 TLS server_name 的 scheme 与非法 host", () => {
    // tls/quic/h3 填 IP 时 SNI 与证书不匹配，握手必然失败；设置页不收 server_name
    expect(normalizeDnsAddress("tls://223.5.5.5", "bootstrap")).toBeNull();
    expect(normalizeDnsAddress("quic://dns.adguard.com", "bootstrap")).toBeNull();
    expect(normalizeDnsAddress("h3://dns.google", "bootstrap")).toBeNull();
    expect(normalizeDnsAddress("udp://", "bootstrap")).toBeNull();
    expect(normalizeDnsAddress("udp://bad host", "bootstrap")).toBeNull();
    expect(normalizeDnsAddress("223.5.5.5;rm -rf /", "bootstrap")).toBeNull();
  });
});

describe("远端 DoH 地址规整", () => {
  it("固定加密承载：明文 scheme 一律拒绝", () => {
    expect(normalizeDnsAddress("udp://119.29.29.29", "remote")).toBeNull();
    expect(normalizeDnsAddress("tcp://1.1.1.1", "remote")).toBeNull();
    expect(normalizeDnsAddress("https://dns.google/dns-query", "remote")).toBe(
      "https://dns.google",
    );
    expect(normalizeDnsAddress("8.8.8.8", "remote")).toBe("8.8.8.8");
  });
});

describe("空输入与同址判重", () => {
  it("空串回退默认值，非法输入返回 null（不落盘）", () => {
    expect(resolveDnsAddress("   ", "udp://114.114.114.114", "bootstrap")).toBe(
      "udp://114.114.114.114",
    );
    expect(resolveDnsAddress("udp://bad host", "223.5.5.5", "bootstrap")).toBeNull();
  });

  it("剥离 scheme 后主备才可比（https://A 与 udp://A 是同一台）", () => {
    expect(stripDnsScheme("https://114.114.114.114")).toBe("114.114.114.114");
    expect(stripDnsScheme("udp://114.114.114.114")).toBe("114.114.114.114");
    expect(stripDnsScheme("223.5.5.5")).toBe("223.5.5.5");
    // 不同厂商地址不应被判为同址
    expect(stripDnsScheme("udp://114.114.114.114")).not.toBe(stripDnsScheme("223.5.5.5"));
  });
});
