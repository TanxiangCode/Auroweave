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

  it("内置预设包含 20+ 常用生态且 ID 唯一、分类合法、域名无重复", () => {
    expect(CUSTOM_RULE_PRESETS.length).toBeGreaterThanOrEqual(20);

    const ids = CUSTOM_RULE_PRESETS.map((p) => p.id);
    expect(ids).toContain("github");
    expect(ids).toContain("gemini");
    expect(new Set(ids).size).toBe(ids.length);

    const validCategories = new Set(
      CUSTOM_RULE_PRESET_CATEGORIES.map((c) => c.id).filter((id) => id !== "all")
    );
    for (const p of CUSTOM_RULE_PRESETS) {
      expect(validCategories.has(p.category)).toBe(true);
      expect(p.payloads.length).toBeGreaterThan(1);
      expect(new Set(p.payloads).size).toBe(p.payloads.length);

      if (p.rule_type === "domain_suffix") {
        for (const d of p.payloads) {
          expect(d).toBe(d.trim().toLowerCase());
          expect(d.startsWith(".")).toBe(false);
          // 同一 domain_suffix 预设内不应存在被父后缀覆盖的冗余子域名
          const hasParentInSameGroup = p.payloads.some(
            (other) => other !== d && d.endsWith(`.${other}`)
          );
          expect(hasParentInSameGroup, `${p.id}: ${d} 存在冗余父后缀`).toBe(false);
        }
      }
    }

    const gemini = CUSTOM_RULE_PRESETS.find((p) => p.id === "gemini")!;
    expect(gemini.payloads).toContain("play.googleapis.com");
    expect(gemini.payloads).toContain("daily-cloudcode-pa.googleapis.com");
    expect(gemini.payloads).toContain("jetski-webchannel.googleapis.com");
    expect(gemini.payloads).toContain("aicode.googleapis.com");
  });
});
