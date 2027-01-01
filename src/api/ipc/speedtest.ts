/**
 * IPC 客户端 API — 智能测速
 * 作者: TanXiang
 */
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { ApiResponse, ThroughputResult } from "@/types";
import { invokeWithTimeout } from "./client";
import {
  IPC_TIMEOUT_MAX_MS,
  LATENCY_BATCH_IPC_GRACE_MS,
  LATENCY_BATCH_IPC_TIMEOUT_PER_NODE_MS,
} from "@/constants";

export interface BatchProgressPayload {
  current_index: number;
  total: number;
  current_node: string;
  result?: ThroughputResult;
}

/** 对节点组执行延迟测速 */
export async function runLatencyTest(
  groupTag: string,
  nodeTags: string[],
  requestId?: number
): Promise<ApiResponse<Record<string, number>>> {
  // 前端不能只按节点数线性估时：后端受并发、单节点 timeout 和失败重试共同影响。
  // 这里按 Rust 端允许的最坏情况预留预算，超大订阅也不会超过 setTimeout 安全上限。
  const timeoutMs = Math.min(
    IPC_TIMEOUT_MAX_MS,
    nodeTags.length * LATENCY_BATCH_IPC_TIMEOUT_PER_NODE_MS + LATENCY_BATCH_IPC_GRACE_MS
  );
  return await invokeWithTimeout("speedtest_run_latency", { groupTag, nodeTags, requestId }, timeoutMs);
}

/** 针对单个节点触发吞吐量测速 */
export async function runSingleThroughputTest(
  nodeTag: string
): Promise<ApiResponse<ThroughputResult>> {
  // 单节点吞吐量测试包含连通性预检(~3-7s) + 多流并发下载(~8s) + 自适应并发上传(~8s) 全流程预算，
  // 加上网络握手与慢节点重试，将前端 IPC 超时放宽至 30,000ms，避免后端正在测速时前端过早超时
  return await invokeWithTimeout("speedtest_run_single", { nodeTag }, 30000);
}

/** 启动批量串行测速 */
export async function runBatchSpeedTest(
  groupTag: string,
  nodeTags: string[]
): Promise<ApiResponse<void>> {
  return await invokeWithTimeout("speedtest_run_batch", { groupTag, nodeTags });
}

/** 取消当前正在运行的批量测速 */
export async function cancelBatchSpeedTest(): Promise<ApiResponse<void>> {
  return await invokeWithTimeout("speedtest_cancel_batch");
}

/** 获取已缓存的测速结果映射 */
export async function getSpeedTestResults(): Promise<ApiResponse<Record<string, ThroughputResult>>> {
  return await invokeWithTimeout("speedtest_get_results");
}

/** 获取探测表中已缓存的节点延迟快照（nodeTag -> ms，0 表示最近探测失败/超时） */
export async function getLatencyResults(): Promise<ApiResponse<Record<string, number>>> {
  return await invokeWithTimeout("speedtest_get_latency_results");
}

/** 监听后端自动探测/健康守卫的延迟增量同步事件 */
export async function listenProbeLatencySync(
  callback: (updates: Record<string, number>) => void
): Promise<UnlistenFn> {
  return await listen<Record<string, number>>("probe-latency-sync", (event) => {
    callback(event.payload);
  });
}

/** 监听批量测速实时进度事件 */
export async function listenSpeedTestProgress(
  callback: (payload: BatchProgressPayload) => void
): Promise<UnlistenFn> {
  return await listen<BatchProgressPayload>("speedtest-progress", (event) => {
    callback(event.payload);
  });
}

export interface LatencyProgressPayload {
  request_id?: number | null;
  current_index: number;
  total: number;
  current_node: string;
  delay: number;
}

/** 取消当前正在运行的批量延迟测试 */
export async function cancelLatencyTest(): Promise<ApiResponse<void>> {
  return await invokeWithTimeout("speedtest_cancel_latency");
}

/** 监听批量延迟测试实时进度事件 */
export async function listenLatencyTestProgress(
  callback: (payload: LatencyProgressPayload) => void
): Promise<UnlistenFn> {
  return await listen<LatencyProgressPayload>("latency-test-progress", (event) => {
    callback(event.payload);
  });
}
