import type { ApiResponse, Subscription } from "@/types";
import { SUBSCRIPTION_FETCH_TIMEOUT_MS } from "@/constants";
import { invokeWithTimeout } from "./client";
import { useSettingsStore } from "@/stores/settings.store";

/**
 * 解析订阅拉取超时时长（毫秒）
 *
 * 取设置页「订阅管理 → 订阅网络请求超时（秒）」`settings.connection_timeout_secs`，
 * 该值此前只有 UI、无人消费（订阅拉取一直走硬编码常量），此处接通真实链路。
 *
 * 说明：这是**前端等待 IPC 响应的上限**；后端 HTTP 客户端自身的连接/读取超时
 * 由 Rust 侧控制，两者独立，调大此项不会让后端请求变慢。
 * 越界或未加载时回落到常量默认值，避免 store 尚未就绪导致超时为 0。
 */
function subscriptionFetchTimeoutMs(): number {
  const secs = useSettingsStore().settings.connection_timeout_secs;
  if (typeof secs === "number" && Number.isFinite(secs) && secs >= 5 && secs <= 60) {
    return secs * 1000;
  }
  return SUBSCRIPTION_FETCH_TIMEOUT_MS;
}

/**
 * 导入订阅（URL 方式）- 传入较长的拉取超时时间
 *
 * autoGroup 为导入弹窗勾选（仅本次导入生效）：后端据此决定当次生成的
 * config.json 是否带 {region}-auto 地区优选组；设置页同名开关只是这里的
 * 默认值，不参与后端的其他重建路径。
 */
export async function importSubscription(
  name: string,
  url: string,
  autoGroup: boolean = true
): Promise<ApiResponse<Subscription>> {
  return invokeWithTimeout<ApiResponse<Subscription>>(
    "subscription_import",
    { name, url, autoGroup },
    subscriptionFetchTimeoutMs()
  );
}

/** 应用「已删除的地区分组」列表：落盘 + 从节点池重建（侧栏删除/区域管理恢复用） */
export async function applyRegionExclusions(
  exclusions: string[]
): Promise<ApiResponse<void>> {
  return invokeWithTimeout<ApiResponse<void>>(
    "region_exclusions_apply",
    { exclusions },
    subscriptionFetchTimeoutMs()
  );
}

/** 获取所有已保存订阅 */
export async function getSubscriptions(): Promise<ApiResponse<Subscription[]>> {
  return invokeWithTimeout<ApiResponse<Subscription[]>>("subscription_get_all");
}

/** 删除订阅 */
export async function deleteSubscription(
  id: string
): Promise<ApiResponse<void>> {
  return invokeWithTimeout<ApiResponse<void>>("subscription_delete", { id });
}

/** 手动刷新订阅 - 传入较长的拉取超时时间 */
export async function refreshSubscription(
  id: string
): Promise<ApiResponse<Subscription>> {
  return invokeWithTimeout<ApiResponse<Subscription>>(
    "subscription_refresh",
    { id },
    subscriptionFetchTimeoutMs()
  );
}

/** 批量删除所有订阅 */
export async function deleteAllSubscriptions(): Promise<ApiResponse<void>> {
  return invokeWithTimeout<ApiResponse<void>>("subscription_delete_all", {});
}

/** 切换/激活订阅（切换当前使用的订阅配置）
 *
 * @param exclusive 排他切换（订阅中心「仅用这个」）：目标订阅置活、
 * 其余订阅全部移出聚合，节点池只含目标订阅；false = 普通 toggle
 * （加入聚合 / 移出聚合）
 */
export async function activateSubscription(
  id: string,
  exclusive: boolean = false
): Promise<ApiResponse<Subscription>> {
  return invokeWithTimeout<ApiResponse<Subscription>>(
    "subscription_activate",
    { id, exclusive },
    subscriptionFetchTimeoutMs()
  );
}

/** 直接导入内容（剪贴板节点列表/本地文件） */
export async function importContentSubscription(
  name: string,
  content: string,
  sourceType: string,
  filePath?: string,
  /** 导入弹窗勾选，仅本次导入生效（同 importSubscription.autoGroup） */
  autoGroup: boolean = true
): Promise<ApiResponse<Subscription>> {
  return invokeWithTimeout<ApiResponse<Subscription>>(
    "subscription_import_content",
    { name, content, sourceType, filePath, autoGroup },
    subscriptionFetchTimeoutMs()
  );
}

/**
 * 更新订阅元数据（部分更新语义）
 *
 * 仅提交需要修改的字段：undefined 字段会被 Tauri invoke 序列化时忽略
 * （JSON.stringify 与 invoke args 均跳过 undefined），后端已修复为
 * 逐字段合并、undefined 不再覆盖已有值。传全量对象反而可能用过期值覆盖。
 */
export async function updateSubscriptionMeta(
  id: string,
  meta: {
    name?: string;
    url?: string;
    userAgent?: string;
    autoUpdateIntervalHours?: number;
    autoUpdateIntervalMinutes?: number;
    filterRule?: import("@/types").SubscriptionFilterRule;
    /** 「自动整理地区分组」开关；变更后后端自动从节点池重建 */
    autoGroup?: boolean;
    /** 节点域名解析失败达到阈值时自动刷新本订阅 */
    autoUpdateOnDnsFail?: boolean;
    /** 订阅更新且节点域名变化后自动延迟测试 */
    autoTestLatencyOnUpdate?: boolean;
    /** 订阅更新且节点域名变化后自动吞吐测速 */
    autoTestSpeedOnUpdate?: boolean;
    /** 订阅更新且节点域名变化后自动解锁测试 */
    autoTestUnlockOnUpdate?: boolean;
  }
): Promise<ApiResponse<Subscription>> {
  return invokeWithTimeout<ApiResponse<Subscription>>(
    "subscription_update_meta",
    {
      id,
      name: meta.name,
      url: meta.url,
      userAgent: meta.userAgent,
      autoUpdateIntervalHours: meta.autoUpdateIntervalHours,
      autoUpdateIntervalMinutes: meta.autoUpdateIntervalMinutes,
      filterRule: meta.filterRule,
      autoGroup: meta.autoGroup,
      autoUpdateOnDnsFail: meta.autoUpdateOnDnsFail,
      autoTestLatencyOnUpdate: meta.autoTestLatencyOnUpdate,
      autoTestSpeedOnUpdate: meta.autoTestSpeedOnUpdate,
      autoTestUnlockOnUpdate: meta.autoTestUnlockOnUpdate,
    }
  );
}

/** 查看订阅完整配置（清洗前原始文本、清洗后节点列表、最终运行时配置）
 *  大订阅需为全量节点构建 config.json，序列化耗时较长，显式放宽 IPC 超时 */
export async function inspectSubscription(
  id: string
): Promise<ApiResponse<import("@/types").SubscriptionInspectData>> {
  return invokeWithTimeout<ApiResponse<import("@/types").SubscriptionInspectData>>(
    "subscription_inspect",
    { id },
    30_000
  );
}

/** 本地规则集缓存状态（geosite-cn / geoip-cn .srs） */
export interface RuleSetStatus {
  geosite_exists: boolean;
  geosite_size: number;
  geosite_modified: number | null;
  geoip_exists: boolean;
  geoip_size: number;
  geoip_modified: number | null;
}

/** 查询本地规则集缓存状态 */
export async function getRuleSetStatus(): Promise<ApiResponse<RuleSetStatus>> {
  return invokeWithTimeout<ApiResponse<RuleSetStatus>>("ruleset_get_status");
}

/** 强制更新规则集（绕过缓存下载最新 .srs 并重建配置） */
export async function forceUpdateRuleSets(): Promise<
  ApiResponse<[boolean, boolean, number, number]>
> {
  return invokeWithTimeout<ApiResponse<[boolean, boolean, number, number]>>(
    "ruleset_force_update",
    {},
    30000
  );
}
