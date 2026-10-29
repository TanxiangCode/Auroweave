/**
 * 原生系统应用图标本地双层缓存管理 (Memory + LocalStorage)
 * 作者: TanXiang
 * 职责：按 processPath 提取并缓存系统应用真实图标 Base64，避免频繁跨进程 IPC 损耗
 */
import { reactive } from "vue";
import { invoke } from "@tauri-apps/api/core";
import type { ApiResponse } from "@/types";

const STORAGE_KEY = "auroweave_app_icons_v1";
const MAX_CACHE_ENTRIES = 120;

// 1. 初始化读取 LocalStorage 本地持久化缓存
const memCache = reactive<Record<string, string>>({});
const pendingRequests = new Set<string>();

try {
  const saved = localStorage.getItem(STORAGE_KEY);
  if (saved) {
    const parsed = JSON.parse(saved);
    Object.assign(memCache, parsed);
  }
} catch {
  // 静默容错
}

function persistCache() {
  try {
    const keys = Object.keys(memCache);
    if (keys.length > MAX_CACHE_ENTRIES) {
      // 保持最大条目数限制，淘汰多余项
      const excess = keys.slice(0, keys.length - MAX_CACHE_ENTRIES);
      for (const k of excess) {
        delete memCache[k];
      }
    }
    localStorage.setItem(STORAGE_KEY, JSON.stringify(memCache));
  } catch {
    // 忽略 localStorage 空间超限
  }
}

/**
 * 获取指定可执行文件路径的原生应用图标 (Base64)
 * - 若内存或本地已缓存，同步直接返回
 * - 若尚未缓存且未在请求队列中，触发异步 IPC 并自动更新响应式 Map
 */
export function getNativeAppIcon(processPath?: string): string | null {
  if (!processPath || typeof processPath !== "string") return null;
  const path = processPath.trim();
  if (!path) return null;

  // 命中双层缓存
  if (memCache[path]) {
    return memCache[path];
  }

  // 避免并发重复 IPC
  if (pendingRequests.has(path)) {
    return null;
  }

  pendingRequests.add(path);
  invoke<ApiResponse<string | null>>("routing_get_process_icon", { processPath: path })
    .then((res) => {
      if (res && res.success && res.data) {
        memCache[path] = res.data;
        persistCache();
      }
    })
    .catch(() => {
      // 失败静默，不重复重试
    })
    .finally(() => {
      pendingRequests.delete(path);
    });

  return null;
}
