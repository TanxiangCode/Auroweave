// @vitest-environment happy-dom
/**
 * 界面版本号 —— 与 package.json 真源的一致性
 *
 * router/index.ts 曾把标题写成字面量 "Auroweave v0.1.0"，此后真源一路走到
 * 0.9.x，首页左上角始终显示 0.1.0。`npm run version:check` 只比对 manifest
 * 与锁文件，看不见前端字符串，所以这类漂移没有任何一道闸拦得住——本用例就是
 * 补上那道闸：标题必须由构建期注入的 __APP_VERSION__ 派生，且等于 package.json。
 */
import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import router from "@/router";

// vitest 从仓库根启动，相对路径即按 cwd 解析（与 scripts/version-sync.ts 同一前提）
const pkgVersion = (
  JSON.parse(readFileSync("package.json", "utf8")) as { version: string }
).version;

describe("界面版本号", () => {
  it("首页标题取自 package.json 真源", () => {
    const title = router.getRoutes().find((r) => r.name === "dashboard")?.meta.title;
    expect(title).toBe(`Auroweave v${pkgVersion}`);
  });

  it("路由表里不存在写死的版本号字面量", () => {
    const source = readFileSync("src/router/index.ts", "utf8");
    // 注释里允许出现版本号（解释历史），代码里不允许
    const code = source
      .replace(/^\s*\/\/.*$/gm, "")
      .replace(/\/\*[\s\S]*?\*\//g, "");
    expect(code).not.toMatch(/\d+\.\d+\.\d+/);
  });
});
