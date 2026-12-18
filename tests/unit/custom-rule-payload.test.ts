/**
 * 自定义分流规则多条目解析、清洗与标题生成单元测试
 */
import { describe, it, expect } from "vitest";
import {
  CUSTOM_RULE_PRESETS,
  CUSTOM_RULE_PRESET_CATEGORIES,
  parseCustomRulePayloads,
  normalizeCustomRulePayload,
  getCustomRuleDisplayTitle,
  isValidDomainEntry,
  isValidCidrEntry,
  computePresetOverlaps,
  isPresetAdded,
  findExistingRuleForPreset,
  mergePresetPayloads,
} from "@/utils/custom-rule-payload";

describe("parseCustomRulePayloads", () => {
  it("支持多行、中英文逗号、分号、空格分隔及 # 注释并保序去重", () => {
    const raw = `
      github.com
      githubusercontent.com, ghcr.io # 容器镜像
      github.com；github.io、github.dev
      # 整行注释应忽略
      githubassets.com
    `;
    expect(parseCustomRulePayloads("domain_suffix", raw)).toEqual([
      "github.com",
      "githubusercontent.com",
      "ghcr.io",
      "github.io",
      "github.dev",
      "githubassets.com",
    ]);
  });

  it("domain_regex 仅按换行拆分并保留正则中的逗号", () => {
    const raw = "^[a-z]{1,3}\\.example\\.com$\n^api\\..+$\n^[a-z]{1,3}\\.example\\.com$";
    expect(parseCustomRulePayloads("domain_regex", raw)).toEqual([
      "^[a-z]{1,3}\\.example\\.com$",
      "^api\\..+$",
    ]);
  });
});

describe("normalizeCustomRulePayload & getCustomRuleDisplayTitle", () => {
  it("规范化为换行拼接的去重字符串", () => {
    expect(
      normalizeCustomRulePayload("domain", "a.com, b.com\na.com")
    ).toBe("a.com\nb.com");
  });

  it("优先展示组名，无组名时自动生成多条目摘要", () => {
    expect(
      getCustomRuleDisplayTitle({
        name: "GitHub 域名组",
        rule_type: "domain_suffix",
        payload: "github.com\ngithubusercontent.com",
      })
    ).toBe("GitHub 域名组");

    expect(
      getCustomRuleDisplayTitle({
        rule_type: "domain_suffix",
        payload: "gemini.google.com\naistudio.google.com\nai.google.dev",
      })
    ).toBe("gemini.google.com 等 3 项");

    expect(
      getCustomRuleDisplayTitle({
        rule_type: "domain",
        payload: "api.github.com",
      })
    ).toBe("api.github.com");
  });

  it("内置预设包含 40+ 常用生态且 ID/名称唯一、分类合法、域名格式与去重均合规", () => {
    expect(CUSTOM_RULE_PRESETS.length).toBeGreaterThanOrEqual(40);

    const ids = CUSTOM_RULE_PRESETS.map((p) => p.id);
    const names = CUSTOM_RULE_PRESETS.map((p) => p.name);
    expect(ids).toContain("github");
    expect(ids).toContain("gemini");
    expect(new Set(ids).size).toBe(ids.length);
    expect(new Set(names).size).toBe(names.length);

    const validCategories = new Set(
      CUSTOM_RULE_PRESET_CATEGORIES.map((c) => c.id).filter((id) => id !== "all")
    );
    const allEntries = new Map<string, string>();
    for (const p of CUSTOM_RULE_PRESETS) {
      expect(validCategories.has(p.category)).toBe(true);
      expect(p.payloads.length).toBeGreaterThan(1);
      expect(new Set(p.payloads).size).toBe(p.payloads.length);

      if (p.rule_type === "domain_suffix" || p.rule_type === "domain") {
        for (const d of p.payloads) {
          expect(isValidDomainEntry(d), `${p.id}: 非法域名条目 ${JSON.stringify(d)}`).toBe(true);
          // 全局不应出现完全重复的域名条目（父子后缀重叠由预设库 UI 提示）
          expect(allEntries.has(d), `${p.id}: ${d} 与预设 ${allEntries.get(d)} 重复`).toBe(false);
          allEntries.set(d, p.id);
          // 同一 domain_suffix 预设内不应存在被父后缀覆盖的冗余子域名
          const hasParentInSameGroup = p.payloads.some(
            (other) => other !== d && d.endsWith(`.${other}`)
          );
          expect(hasParentInSameGroup, `${p.id}: ${d} 存在冗余父后缀`).toBe(false);
        }
      }

      if (p.rule_type === "ip_cidr") {
        for (const cidr of p.payloads) {
          expect(isValidCidrEntry(cidr), `${p.id}: 非法 CIDR 条目 ${JSON.stringify(cidr)}`).toBe(true);
        }
      }
    }

    const gemini = CUSTOM_RULE_PRESETS.find((p) => p.id === "gemini")!;
    expect(gemini.payloads).toContain("play.googleapis.com");
    expect(gemini.payloads).toContain("daily-cloudcode-pa.googleapis.com");
    expect(gemini.payloads).toContain("jetski-webchannel.googleapis.com");
    expect(gemini.payloads).toContain("aicode.googleapis.com");
    // Antigravity 接口与下载域补齐
    expect(gemini.payloads).toContain("antigravity.google");
    expect(gemini.payloads).toContain("antigravity.google.com");
    expect(gemini.payloads).toContain("businessaicode.googleapis.com");
    expect(gemini.payloads).toContain("robinfrontend-pa.googleapis.com");
    expect(gemini.payloads).toContain("signaler-pa.clients6.google.com");
    expect(gemini.payloads).toContain("oauth2.googleapis.com");
    expect(gemini.payloads).toContain("accounts.google.com");

    const google = CUSTOM_RULE_PRESETS.find((p) => p.id === "google")!;
    expect(google.payloads).toContain("google.com.hk");
    expect(google.payloads).toContain("google.co.jp");
    expect(google.payloads).toContain("googlemail.com");
    // ggpht.com 仅保留在 YouTube 组，避免跨预设完全重复
    expect(google.payloads).not.toContain("ggpht.com");

    const youtube = CUSTOM_RULE_PRESETS.find((p) => p.id === "youtube")!;
    expect(youtube.payloads).toContain("youtube.googleapis.com");
    expect(youtube.payloads).toContain("youtubeanalytics.googleapis.com");

    const docker = CUSTOM_RULE_PRESETS.find((p) => p.id === "docker")!;
    expect(docker.payloads).toContain("dockerstatic.com");
    expect(docker.payloads).not.toContain("ghcr.io");

    const cf = CUSTOM_RULE_PRESETS.find((p) => p.id === "cloudflare-vercel")!;
    expect(cf.payloads).toContain("cloudflarestorage.com");

    const ms = CUSTOM_RULE_PRESETS.find((p) => p.id === "microsoft")!;
    expect(ms.payloads).toContain("office.net");
    expect(ms.payloads).toContain("aka.ms");
    expect(ms.payloads).toContain("outlook.com");

    const pkg = CUSTOM_RULE_PRESETS.find((p) => p.id === "pkg-registries")!;
    expect(pkg.payloads).toContain("nodejs.org");
    expect(pkg.payloads).toContain("repo1.maven.org");
    expect(pkg.payloads).toContain("unpkg.com");
    expect(pkg.payloads).toContain("cdn.jsdelivr.net");

    // Telegram 按 IP 直连的 MTProto 流量：官方 CIDR 网段预设（含 IPv4/IPv6）
    const tgIp = CUSTOM_RULE_PRESETS.find((p) => p.id === "telegram-ip")!;
    expect(tgIp.rule_type).toBe("ip_cidr");
    expect(tgIp.payloads).toContain("91.108.56.0/22");
    expect(tgIp.payloads).toContain("149.154.160.0/20");
    expect(tgIp.payloads).toContain("2001:b28:f23d::/48");
    expect(tgIp.payloads).toContain("2a0a:f280::/32");
    expect(tgIp.payloads).toHaveLength(14);
  });
});

describe("isValidCidrEntry（闸门反向自测：已知错误输入必须被拒绝）", () => {
  it("拒绝缺失前缀、越界前缀、非法地址与多余字符", () => {
    const badInputs = [
      "91.108.56.0",
      "91.108.56.0/33",
      "91.108.56.0/-1",
      "91.108.56.0/",
      "91.108.56.0/22/1",
      "91.108.56.256/24",
      "91.108.56/24",
      "91.108.56.0/024",
      "2001:b28:f23d::/129",
      "2001:b28:f23d:::/48",
      "1:2:3:4:5:6:7:8:9/64",
      "1:2:3:4:5:6:7/64",
      "192.168.1.0/24 ",
      "",
    ];
    for (const bad of badInputs) {
      expect(isValidCidrEntry(bad), `错误输入未被拦截: ${JSON.stringify(bad)}`).toBe(false);
    }
  });

  it("接受合法 IPv4/IPv6 CIDR 条目", () => {
    for (const ok of [
      "91.108.56.0/22",
      "149.154.160.0/20",
      "0.0.0.0/0",
      "2001:67c:4e8::/48",
      "1:2:3:4:5:6:7:8/128",
      "::/0",
      "::1/128",
    ]) {
      expect(isValidCidrEntry(ok), `合法输入被误判: ${ok}`).toBe(true);
    }
  });
});

describe("isValidDomainEntry（闸门反向自测：已知错误输入必须被拒绝）", () => {
  it("拒绝协议头、通配符、首点、大写、空白、路径与非法字符", () => {
    const badInputs = [
      "https://github.com",
      "*.github.com",
      ".github.com",
      "GitHub.com",
      "github.com.",
      " github.com",
      "github.com/path",
      "github.com:443",
      "github com",
      "localhost",
      "-github.com",
      "github-.com",
      "",
    ];
    for (const bad of badInputs) {
      expect(isValidDomainEntry(bad), `错误输入未被拦截: ${JSON.stringify(bad)}`).toBe(false);
    }
  });

  it("接受合法的多级后缀与连字符域名", () => {
    for (const ok of ["github.com", "public.ecr.aws", "t.co", "1drv.ms", "s.team", "xn--bcher-kva.example"]) {
      expect(isValidDomainEntry(ok), `合法输入被误判: ${ok}`).toBe(true);
    }
  });
});

describe("computePresetOverlaps & isPresetAdded", () => {
  const gemini = CUSTOM_RULE_PRESETS.find((p) => p.id === "gemini")!;

  it("识别已有后缀规则对预设条目的精确命中与子域覆盖，且忽略禁用规则", () => {
    const rules = [
      { name: "Google 域名组", rule_type: "domain_suffix", payload: "googleapis.com\ngoogle.com", enabled: true },
      { name: "已禁用的组", rule_type: "domain_suffix", payload: "gemini.google.com", enabled: false },
    ];
    const overlaps = computePresetOverlaps(gemini, rules);
    expect(overlaps).toHaveLength(1);
    expect(overlaps[0].ruleName).toBe("Google 域名组");
    expect(overlaps[0].count).toBeGreaterThan(10);
    expect(overlaps[0].sample).toContain("generativelanguage.googleapis.com");
  });

  it("domain_keyword 与 domain 规则分别按包含与精确匹配生效", () => {
    const preset = { rule_type: "domain_suffix" as const, payloads: ["chatgpt.com", "api.openai.com"] };
    expect(computePresetOverlaps(preset, [
      { name: "关键字", rule_type: "domain_keyword", payload: "openai" },
      { name: "精确", rule_type: "domain", payload: "chatgpt.com" },
    ]).map((o) => [o.ruleName, o.count])).toEqual([["关键字", 1], ["精确", 1]]);
  });

  it("已添加判定要求同类型且包含预设全部条目", () => {
    expect(isPresetAdded(gemini, [
      { name: "Gemini 域名组", rule_type: "domain_suffix", payload: gemini.payloads.join("\n") },
    ])).toBe(true);
    expect(isPresetAdded(gemini, [
      { name: "Gemini 域名组", rule_type: "domain", payload: gemini.payloads.join("\n") },
    ])).toBe(false);
    expect(isPresetAdded(gemini, [
      { name: "只含一半", rule_type: "domain_suffix", payload: "gemini.google.com" },
    ])).toBe(false);

    const tgIp = CUSTOM_RULE_PRESETS.find((p) => p.id === "telegram-ip")!;
    expect(isPresetAdded(tgIp, [
      { name: "Telegram IP 段", rule_type: "ip_cidr", payload: tgIp.payloads.join("\n") },
    ])).toBe(true);
    expect(isPresetAdded(tgIp, [
      { name: "Telegram IP 段", rule_type: "domain_suffix", payload: tgIp.payloads.join("\n") },
    ])).toBe(false);
  });

  it("ip_cidr 预设按条目精确重叠统计，不与非 ip_cidr 规则混淆", () => {
    const tgIp = CUSTOM_RULE_PRESETS.find((p) => p.id === "telegram-ip")!;
    const overlaps = computePresetOverlaps(tgIp, [
      { name: "我的 Telegram 段", rule_type: "ip_cidr", payload: "91.108.56.0/22\n149.154.160.0/20" },
      { name: "域名组", rule_type: "domain_suffix", payload: "telegram.org" },
    ]);
    expect(overlaps).toHaveLength(1);
    expect(overlaps[0].ruleName).toBe("我的 Telegram 段");
    expect(overlaps[0].count).toBe(2);
  });

  it("载入编辑时优先匹配已有规则以沿用原出站，并在预设扩容后按同名同类型命中", () => {
    const rules = [
      {
        id: "old-gemini",
        name: "Gemini 域名组",
        rule_type: "domain_suffix",
        payload: "gemini.google.com\nmy-extra.internal",
        outbound_tag: "custom-GoogleAI节点组",
      },
      {
        id: "wrong-type",
        name: "Gemini 域名组",
        rule_type: "domain",
        payload: "gemini.google.com",
        outbound_tag: "proxy",
      },
    ];
    const matched = findExistingRuleForPreset(gemini, rules);
    expect(matched?.id).toBe("old-gemini");
    expect(matched?.outbound_tag).toBe("custom-GoogleAI节点组");

    const merged = mergePresetPayloads(gemini.rule_type, matched!.payload, gemini.payloads).split("\n");
    expect(merged[0]).toBe("gemini.google.com");
    expect(merged[1]).toBe("my-extra.internal");
    expect(merged).toContain("oauth2.googleapis.com");
    expect(merged).toContain("accounts.google.com");
    expect(new Set(merged).size).toBe(merged.length);
  });
});
