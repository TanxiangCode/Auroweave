/**
 * IPC 客户端 API — App-Matrix 应用路由
 * 作者: TanXiang
 */
import type { ApiResponse } from "@/types";
import { invoke } from "@tauri-apps/api/core";
import { invokeWithTimeout } from "./client";

export interface SystemProcessItem {
  pid: number;
  name: string;
  exe_path: string;
  icon_base64?: string;
}

export interface InstalledAppItem {
  name: string;
  process_name: string;
  exe_path: string;
  icon_base64?: string;
}


/** 获取当前系统活跃应用进程列表 */
export async function getSystemProcesses(): Promise<ApiResponse<SystemProcessItem[]>> {
  return await invokeWithTimeout("routing_get_processes");
}

/** 扫描本地已安装应用程序列表（含未启动应用，给 15s 超时避免扫描图标耗时触发误报） */
export async function getInstalledApps(): Promise<ApiResponse<InstalledAppItem[]>> {
  return await invokeWithTimeout("routing_get_installed_apps", undefined, 15000);
}

/** 弹出系统原生文件选择对话框挑选本地应用（等待用户交互，不设短超时） */
export async function pickLocalApp(): Promise<ApiResponse<InstalledAppItem | null>> {
  return await invoke("routing_pick_local_app");
}

/** 获取已保存的 App-Matrix 进程分流规则 */
export async function getAppRules(): Promise<ApiResponse<Record<string, string>>> {
  return await invokeWithTimeout("routing_get_app_rules");
}

/** 保存单个进程的出站规则绑定 */
export async function saveAppRule(
  processName: string,
  outboundTag: string
): Promise<ApiResponse<void>> {
  return await invokeWithTimeout("routing_save_app_rule", { processName, outboundTag });
}

export interface CustomRuleItem {
  id: string;
  name?: string;
  rule_type: "domain" | "domain_suffix" | "domain_keyword" | "domain_regex" | "ip_cidr" | "rule_set";
  payload: string;
  outbound_tag: string;
  enabled: boolean;
  description?: string;
}

/** 获取所有自定义分流规则 */
export async function getCustomRules(): Promise<ApiResponse<CustomRuleItem[]>> {
  return await invokeWithTimeout("routing_get_custom_rules");
}

/** 批量保存/排序自定义分流规则 */
export async function saveCustomRules(rules: CustomRuleItem[]): Promise<ApiResponse<void>> {
  return await invokeWithTimeout("routing_save_custom_rules", { rules });
}

/** 添加或更新单条自定义规则 */
export async function addCustomRule(rule: CustomRuleItem): Promise<ApiResponse<void>> {
  return await invokeWithTimeout("routing_add_custom_rule", { rule });
}

/** 删除单条自定义规则 */
export async function deleteCustomRule(id: string): Promise<ApiResponse<void>> {
  return await invokeWithTimeout("routing_delete_custom_rule", { id });
}


/** 导出全部分流规则（App-Matrix + 自定义规则）为 JSON 字符串 */
export async function exportRoutingRules(): Promise<ApiResponse<string>> {
  return await invokeWithTimeout("routing_export_rules");
}

/** 导入分流规则 JSON（merge=true 按合并去重 / false 整体替换），
 *  返回 [导入条数, 跳过条数] */
export async function importRoutingRules(
  jsonContent: string,
  merge: boolean = true
): Promise<ApiResponse<[number, number]>> {
  return await invokeWithTimeout("routing_import_rules", {
    jsonContent,
    merge,
  });
}

/** 查询节点测速历史（SQLite 持久化） */
export async function getSpeedtestHistory(
  nodeTag: string,
  limit: number = 20
): Promise<
  ApiResponse<
    Array<{
      node_tag: string;
      download_bps: number;
      upload_bps: number;
      delay_ms?: number;
      tested_at: number;
    }>
  >
> {
  return await invokeWithTimeout("speedtest_get_history", { nodeTag, limit });
}

/** 提取域名的顶级可注册主域名后缀 */
export async function extractParentDomain(domain: string): Promise<ApiResponse<string | null>> {
  return await invokeWithTimeout("routing_extract_parent_domain", { domain });
}
