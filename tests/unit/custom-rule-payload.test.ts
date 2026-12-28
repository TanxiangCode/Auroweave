import fs from "node:fs";
import path from "node:path";
import { describe, it, expect } from "vitest";
import {
  CUSTOM_RULE_PRESETS,
  CUSTOM_RULE_PRESET_CATEGORIES,
  parseCustomRulePayloads,
  normalizeCustomRulePayload,
  getCustomRuleDisplayTitle,
  isValidCidrEntry,
  isPresetAdded,
} from "@/utils/custom-rule-payload";

const DOMAIN_LABEL = /^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$/i;

function isValidDomainEntry(entry: string): boolean {
  if (!entry || entry.startsWith(".") || entry.endsWith(".")) return false;
  const labels = entry.split(".");
  return labels.length >= 2 && labels.every((l) => DOMAIN_LABEL.test(l));
}

describe("custom-rule-payload", () => {
  it("支持换行、中英文逗号、分号、顿号、空格拆分并保序去重", () => {
    const raw = `
      github.com, githubusercontent.com，ghcr.io
      # 注释行应被忽略
      github.com; githubassets.com、raw.githubusercontent.com # 行尾注释
      objects.githubusercontent.com   github.io
    `;
    expect(parseCustomRulePayloads("domain_suffix", raw)).toEqual([
      "github.com",
      "githubusercontent.com",
      "ghcr.io",
      "githubassets.com",
      "raw.githubusercontent.com",
      "objects.githubusercontent.com",
      "github.io",
    ]);
  });

  it("domain_regex 仅按换行拆分，保留正则量词中的逗号", () => {
    const raw = "^api-[0-9]{1,3}\\.example\\.com$\n^cdn-[a-z]{2,4}\\.example\\.com$";
    expect(parseCustomRulePayloads("domain_regex", raw)).toEqual([
      "^api-[0-9]{1,3}\\.example\\.com$",
      "^cdn-[a-z]{2,4}\\.example\\.com$",
    ]);
  });

  it("normalizeCustomRulePayload 规范化为每行一条的标准格式", () => {
    expect(
      normalizeCustomRulePayload("domain_suffix", "a.com, b.com, a.com")
    ).toBe("a.com\nb.com");
  });

  it("getCustomRuleDisplayTitle 优先展示组名，无组名时回退首条条目", () => {
    expect(
      getCustomRuleDisplayTitle({
        name: "GitHub 域名组",
        rule_type: "domain_suffix",
        payload: "github.com\nghcr.io",
      })
    ).toBe("GitHub 域名组");

    expect(
      getCustomRuleDisplayTitle({
        name: "",
        rule_type: "domain",
        payload: "api.github.com\nraw.githubusercontent.com",
      })
    ).toBe("api.github.com");
  });

  it("预置 SRS 规则集目录与 rulesets/src/*.json 真源一致且格式合规", () => {
    expect(CUSTOM_RULE_PRESETS.length).toBeGreaterThanOrEqual(40);

    const ids = CUSTOM_RULE_PRESETS.map((p) => p.id);
    const names = CUSTOM_RULE_PRESETS.map((p) => p.name);
    expect(ids).toContain("github");
    expect(ids).toContain("gemini");
    expect(ids).toContain("telegram-ip");
    expect(new Set(ids).size).toBe(ids.length);
    expect(new Set(names).size).toBe(names.length);

    const validCategories = new Set(
      CUSTOM_RULE_PRESET_CATEGORIES.map((c) => c.id).filter((id) => id !== "all")
    );
    const allEntries = new Map<string, string>();
    const srcDir = path.resolve(process.cwd(), "rulesets/src");

    for (const p of CUSTOM_RULE_PRESETS) {
      expect(p.rule_type).toBe("rule_set");
      expect(validCategories.has(p.category)).toBe(true);
      expect(p.item_count).toBeGreaterThan(1);

      const srcFile = path.join(srcDir, `${p.id}.json`);
      expect(fs.existsSync(srcFile), `缺少规则源文件: ${srcFile}`).toBe(true);
      const parsed = JSON.parse(fs.readFileSync(srcFile, "utf8")) as {
        version: number;
        rules: Array<Record<string, string[]>>;
      };
      expect(parsed.version).toBe(2);
      const ruleObj = parsed.rules[0];
      const entries = ruleObj[p.source_rule_type] || [];
      expect(entries.length).toBe(p.item_count);
      expect(new Set(entries).size).toBe(entries.length);

      if (p.source_rule_type === "domain_suffix" || p.source_rule_type === "domain") {
        for (const d of entries) {
          expect(isValidDomainEntry(d), `${p.id}: 非法域名条目 ${JSON.stringify(d)}`).toBe(true);
          expect(allEntries.has(d), `${p.id}: ${d} 与预设 ${allEntries.get(d)} 重复`).toBe(false);
          allEntries.set(d, p.id);
          const hasParentInSameGroup = entries.some(
            (other) => other !== d && d.endsWith(`.${other}`)
          );
          expect(hasParentInSameGroup, `${p.id}: ${d} 存在冗余父后缀`).toBe(false);
        }
      }

      if (p.source_rule_type === "ip_cidr") {
        for (const cidr of entries) {
          expect(isValidCidrEntry(cidr), `${p.id}: 非法 CIDR 条目 ${JSON.stringify(cidr)}`).toBe(true);
        }
      }
    }

    // 校验 Gemini 规则源包含关键接口与认证域名
    const geminiSrc = JSON.parse(
      fs.readFileSync(path.join(srcDir, "gemini.json"), "utf8")
    ) as { rules: Array<{ domain_suffix: string[] }> };
    const geminiDomains = geminiSrc.rules[0].domain_suffix;
    expect(geminiDomains).toContain("www.googleapis.com");
    expect(geminiDomains).toContain("play.googleapis.com");
    expect(geminiDomains).toContain("antigravity.google");
    expect(geminiDomains).toContain("oauth2.googleapis.com");
    expect(geminiDomains).toContain("accounts.google.com");
  });

  it("isValidCidrEntry 正确校验 IPv4/IPv6 CIDR", () => {
    expect(isValidCidrEntry("91.108.4.0/22")).toBe(true);
    expect(isValidCidrEntry("2001:b28:f23d::/48")).toBe(true);
    expect(isValidCidrEntry("192.168.1.1")).toBe(false);
    expect(isValidCidrEntry("256.0.0.1/24")).toBe(false);
    expect(isValidCidrEntry("10.0.0.0/33")).toBe(false);
  });

  it("isPresetAdded 按 rule_set 标识精准判定预设是否已添加", () => {
    const gemini = CUSTOM_RULE_PRESETS.find((p) => p.id === "gemini")!;
    expect(
      isPresetAdded(gemini, [
        { id: "1", rule_type: "rule_set", payload: "gemini" },
      ])
    ).toBe(true);
    expect(
      isPresetAdded(gemini, [
        { id: "1", rule_type: "rule_set", payload: "openai\ngemini.srs" },
      ])
    ).toBe(true);
    expect(
      isPresetAdded(gemini, [
        { id: "1", rule_type: "rule_set", payload: "openai" },
      ])
    ).toBe(false);
    expect(
      isPresetAdded(gemini, [
        { id: "1", rule_type: "domain_suffix", payload: "gemini.google.com" },
      ])
    ).toBe(false);
  });
});
