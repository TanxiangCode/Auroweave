/** IPC 封装层 — 代理节点相关命令
 * 作者: TanXiang
 */
import type { ApiResponse, ProxyGroup, ProxyNode } from "@/types";
import { invokeWithTimeout } from "./client";

/** 应用「节点聚合」（balance）负载均衡设置：落盘 + 就地热更新管理器 */
export async function applyLoadBalance(
  enabled: boolean,
  intervalSecs: number
): Promise<ApiResponse<void>> {
  return invokeWithTimeout<ApiResponse<void>>("load_balance_apply", {
    enabled,
    intervalSecs,
  });
}

/** 获取所有代理分组 */
export async function getProxyGroups(): Promise<ApiResponse<ProxyGroup[]>> {
  return invokeWithTimeout<ApiResponse<ProxyGroup[]>>("proxy_get_groups");
}

/** 获取分组内所有节点 */
export async function getGroupNodes(
  groupTag: string
): Promise<ApiResponse<ProxyNode[]>> {
  return invokeWithTimeout<ApiResponse<ProxyNode[]>>("proxy_get_group_nodes", {
    groupTag,
  });
}

/** 切换分组当前节点 */
export async function selectGroupNode(
  groupTag: string,
  nodeTag: string
): Promise<ApiResponse<void>> {
  return invokeWithTimeout<ApiResponse<void>>("proxy_select_node", { groupTag, nodeTag });
}

/** 优选管线状态快照（后端 proxy_get_pipeline_status） */
export interface PipelineStatus {
  /** 探测面健康节点数（新鲜且成功） */
  healthy: number;
  /** 探测面节点总数 */
  total: number;
  /** 守卫最近实测的生效叶子节点 */
  guard_leaf: string | null;
  /** 叶子的宿主组（auto / 地区组 / proxy） */
  guard_host_group: string | null;
  /** 被控组 tag（优选负责的组） */
  selector_group: string;
  /** 生效出口是否落在被控组内（false = 优选没在管你当前的出口） */
  managing_effective: boolean;
  /** 守卫连续失败计数（未达阈值为 0） */
  consecutive_fails: number;
  /** 守卫窗口失败率（0.0 ~ 1.0） */
  window_fail_ratio: number;
}

/**
 * 获取优选管线状态
 *
 * 诊断「为什么自动优选不动」：候选池规模、守卫在测谁、当前出口是否
 * 受优选管理。2026-10-13 排障结论——用户把 proxy 切到地区组时，优选
 * 盯的被控组根本不是流量出口，UI 必须把这件事显性化。
 */
export async function getPipelineStatus(): Promise<ApiResponse<PipelineStatus | null>> {
  return invokeWithTimeout<ApiResponse<PipelineStatus | null>>("proxy_get_pipeline_status");
}

/** 获取当前代理模式 */
export async function getProxyMode(): Promise<
  ApiResponse<"global" | "rule" | "direct">
> {
  return invokeWithTimeout<ApiResponse<"global" | "rule" | "direct">>("proxy_get_mode");
}

/** 切换代理模式 */
export async function setProxyMode(
  mode: "global" | "rule" | "direct"
): Promise<ApiResponse<void>> {
  return invokeWithTimeout<ApiResponse<void>>("proxy_set_mode", { mode });
}

/** 关闭指定 ID 的活跃连接 */
export async function closeConnection(id: string): Promise<ApiResponse<void>> {
  return invokeWithTimeout<ApiResponse<void>>("proxy_close_connection", { id });
}

/** 关闭全部活跃连接 */
export async function closeAllConnections(): Promise<ApiResponse<void>> {
  return invokeWithTimeout<ApiResponse<void>>("proxy_close_all_connections");
}

/** 仅切断经过代理节点的活跃连接（保留 direct 直连） */
export async function closeProxiedConnections(): Promise<ApiResponse<number>> {
  return invokeWithTimeout<ApiResponse<number>>("proxy_close_proxied_connections");
}

/**
 * 获取当前使用的 sing-box 版本号
 *
 * 统一从 settings.ts 转发：后端 proxy_get_singbox_version 现返回
 * SingboxVersionInfo（version + privileged + path），两处各留一份
 * 声明会导致类型漂移——一处按 string 用、一处按对象用，迟早出事。
 */
export { getSingboxVersion } from "./settings";

// === 分组配置持久化（P0 修复新增）===

/** 分组测速配置项 */
export interface GroupConfigPayload {
  interval?: number;
  tolerance?: number;
  url?: string;
}

/** 更新分组测速配置（interval / tolerance / url），持久化并在下次配置重建时生效 */
export async function updateGroupConfig(
  groupTag: string,
  config: GroupConfigPayload
): Promise<ApiResponse<boolean>> {
  return invokeWithTimeout<ApiResponse<boolean>>("group_update_config", {
    groupTag,
    config: JSON.stringify(config),
  });
}


