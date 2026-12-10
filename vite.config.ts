/**
 * Vite 配置
 * 作者: TanXiang
 */
import { defineConfig } from "vite";
import vue from "@vitejs/plugin-vue";
import { readFileSync } from "fs";
import { resolve } from "path";

// @ts-expect-error process is a nodejs global
const host = process.env.TAURI_DEV_HOST;

// 版本号只有 package.json 一处真源；构建期注入给前端，界面上的版本号不再手写
// （router/index.ts 曾写死 "Auroweave v0.1.0"，与真源漂了 8 个 patch 都没人发现）
const appVersion = (
  JSON.parse(readFileSync(resolve(__dirname, "package.json"), "utf8")) as { version: string }
).version;

// https://vite.dev/config/
export default defineConfig(async ({ mode }) => ({
  plugins: [
    // Vapor Mode（蒸汽模式）：模板经 @vue/compiler-vapor 编译为精确 DOM 更新，
    // 运行时去虚拟化，列表滚动 / 高频回填场景收益最大。
    // 单元测试（vitest，mode === "test"）仍走 vdom 编译：
    // @vue/test-utils 尚未适配 vapor（官方 roadmap 未完成项），双轨并存。
    vue({ features: { vapor: mode !== "test" } }),
  ],

  define: {
    __APP_VERSION__: JSON.stringify(appVersion),
  },

  // 路径别名（@ → src/）
  resolve: {
    alias: {
      "@": resolve(__dirname, "src"),
    },
  },

  // Vite options tailored for Tauri development
  // 1. 防止 Vite 遮蔽 Rust 错误
  clearScreen: false,
  // 2. Tauri 需要固定端口
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 1421,
        }
      : undefined,
    watch: {
      // 3. 忽略 src-tauri 目录变动
      ignored: ["**/src-tauri/**"],
    },
  },

  // 测试配置（vitest）
  test: {
    environment: "node",
    include: ["tests/unit/**/*.{test,spec}.ts"],
  },
}));
