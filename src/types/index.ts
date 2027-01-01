/**
 * Auroweave 全局 TypeScript 类型定义
 * 作者: TanXiang
 */

// ============================================================
// 通用 API 响应结构
// ============================================================

export interface ApiResponse<T = unknown> {
  success: boolean;
  data?: T;
  error?: string;
  code?: number;
}

// ============================================================
// 代理节点与分组
// ============================================================

export type ProxyProtocol =
  | "vmess"
  | "vless"
  | "trojan"
  | "shadowsocks"
  | "hysteria2"
  | "tuic"
  | "wireguard" // 注：sing-box 1.13+ 已迁移为 endpoint，保留类型兼容历史数据
  | "direct"
  | "block"
  | "dns"
  | "selector"
  | "urltest"
  | "loadbalance";

export interface LatencyResult {
  latency: number;
  tested_at: number;
}

export interface ThroughputResult {
  download_bps: number;
  upload_bps: number;
  tested_at: number;
}

// ============================================================
// 服务解锁检测（Gemini / Claude / ChatGPT / Netflix / Disney+ / YouTube）
// ============================================================

/** 检测目标服务 */
export type UnlockServiceId =
  | "gemini"
  | "claude"
  | "chatgpt"
  | "netflix"
  | "disney"
  | "youtube"
  | "copilot";

/** 单服务解锁状态（与后端 core/unlock_check.rs UnlockStatus 对齐） */
export type UnlockStatus = "yes" | "no" | "risky" | "failed";

/** 单节点解锁检测结果（services 为服务名→状态映射） */
export interface UnlockCheckResult {
  node_tag: string;
  services: Partial<Record<UnlockServiceId, UnlockStatus>>;
  egress_ip?: string;
  country_code?: string;
  hosting?: boolean;
  proxy_flag?: boolean;
  isp?: string;
  tested_at: number;
}

export interface ProxyNode {
  tag: string;
  type: ProxyProtocol;
  region?: string;
  country_code?: string;
  latency?: LatencyResult;
  throughput?: ThroughputResult;
  is_active?: boolean;
}

export interface ProxyGroup {
  tag: string;
  type: Extract<ProxyProtocol, "selector" | "urltest" | "loadbalance">;
  proxies: string[];
  now?: string;
  url?: string;
  interval?: number;
}

export interface Connection {
  id: string;
  process?: string;
  processPath?: string;
  sourceIP?: string;
  sourcePort?: number;
  destination: string;
  destinationIP?: string;
  port: number;
  network?: "tcp" | "udp" | string;
  type?: string;
  outbound: string;
  chains?: string[];
  rule: string;
  rulePayload?: string;
  upload_bytes: number;
  download_bytes: number;
  upload_speed?: number;
  download_speed?: number;
  start: number;
  dnsMode?: string;
}

export interface TrafficSnapshot {
  download_speed: number;
  upload_speed: number;
  total_download: number;
  total_upload: number;
  active_connections: number;
}

export interface ConnectionStats {
  today_proxied: number;
  today_direct: number;
  today_blocked: number;
  date: string;
}

export interface DnsAuditRecord {
  id: string;
  domain: string;
  rule_description: string;
  outbound_type: "proxy" | "direct" | "block";
  outbound_tag: string;
  resolved_ips: string[];
  semantic_text?: string;
  semantic_icon?: string;
  timestamp: number;
}

export type SubscriptionFormat = "clash" | "mihomo" | "v2ray" | "singbox";

export interface SubscriptionUserInfo {
  upload_bytes?: number;
  download_bytes?: number;
  total_bytes?: number;
  expire_timestamp?: number;
}

export interface SubscriptionFilterRule {
  include_pattern?: string;
  exclude_pattern?: string;
  rename_pattern?: string;
  rename_replace?: string;
}

export interface Subscription {
  id: string;
  name: string;
  url: string;
  format: SubscriptionFormat | string;
  source_type?: "remote" | "local_file" | "clipboard" | string;
  local_file_path?: string;
  user_agent?: string;
  auto_update_interval_hours?: number;
  /** 分钟级后台自动更新周期（0=关闭，优先于 hours 字段） */
  auto_update_interval_minutes?: number;
  last_updated?: number;
  node_count?: number;
  is_active?: boolean;
  user_info?: SubscriptionUserInfo;
  filter_rule?: SubscriptionFilterRule;
  /**
   * 本订阅是否参与「自动整理地区分组」。
   * 导入时取弹窗勾选；配置订阅属性可改；重建取活跃订阅并集。
   */
  auto_group?: boolean;
  /** 节点域名解析失败达到阈值时自动刷新本订阅（仅远程订阅生效） */
  auto_update_on_dns_fail?: boolean;
  /** 订阅更新且节点域名变化后自动跑一次延迟测试 */
  auto_test_latency_on_update?: boolean;
  /** 订阅更新且节点域名变化后自动跑一次吞吐测速 */
  auto_test_speed_on_update?: boolean;
  /** 订阅更新且节点域名变化后自动跑一次解锁测试 */
  auto_test_unlock_on_update?: boolean;
  traffic?: {
    upload: number;
    download: number;
    total: number;
    expire?: number;
  };
}

export interface ParsedOutboundNode {
  tag: string;
  type: string;
  server?: string;
  server_port?: number;
  raw_json: Record<string, any>;
}

export interface SubscriptionInspectData {
  id: string;
  name: string;
  format: string;
  node_count: number;
  /** 清洗前原始文本（Base64 订阅已解码为明文 URI 列表） */
  raw_content: string;
  /** 解码前的原始缓存文本（仅当 raw_content 经 Base64 解码时提供） */
  raw_content_original?: string | null;
  parsed_nodes: ParsedOutboundNode[];
  final_config_json: string;
}


// ============================================================
// 节点排序与自定义分组
// ============================================================

export type NodeSortKey = "default" | "name" | "latency" | "speed" | "protocol" | "unlock";
export type SortOrder = "asc" | "desc";

export interface NodeSortConfig {
  key: NodeSortKey;
  order: SortOrder;
}

/** 自定义分组匹配规则类型（unlock = 按解锁检测结果匹配） */
export type GroupMatchType = "keyword" | "regex" | "protocol" | "unlock";

/** 多条件组合逻辑：all=同时满足(AND) / any=满足任一(OR) */
export type MatchCombineLogic = "all" | "any";

/** 自定义分组类型：virtual=仅前端本地匹配展示；其余生成内核真实策略组 */
export type CustomGroupType = "virtual" | "selector" | "urltest" | "balance";

/** 解锁匹配规则的字段（匹配方式包含 unlock 时生效） */
export interface UnlockMatchConfig {
  /** 兼容旧版：主目标服务（保存时同步写入 services[0]） */
  service: UnlockServiceId;
  /** 兼容旧版：主期望状态（保存时同步写入 statuses[0]） */
  status: UnlockStatus;
  /** 多选目标服务列表（非空时优先于 service） */
  services?: UnlockServiceId[];
  /** 多选期望状态列表（非空时优先于 status） */
  statuses?: UnlockStatus[];
  /** 多服务组合逻辑：all=全部满足（默认）/ any=任一满足 */
  service_mode?: MatchCombineLogic;
}

/** 自定义分组规则定义 */
export interface CustomGroupRule {
  id: string;
  name: string;
  enabled: boolean;
  /** 兼容旧版：主匹配方式（保存时同步写入 match_types[0]） */
  match_type: GroupMatchType;
  /** 多选匹配方式列表（非空时优先于 match_type） */
  match_types?: GroupMatchType[];
  /** 多匹配方式组合逻辑：all=同时满足（默认）/ any=满足任一 */
  match_logic?: MatchCombineLogic;
  /** 分组类型：默认 virtual（不进内核）；selector/urltest/balance 生成真实策略组 */
  group_type?: CustomGroupType;
  /** 关键词列表 (匹配方式含 keyword 时生效) */
  keywords: string[];
  /** 正则表达式 (匹配方式含 regex 时生效) */
  pattern: string;
  /** 协议类型 (匹配方式含 protocol 时生效, 如 vmess, trojan) */
  protocols: string[];
  /** 解锁匹配配置 (匹配方式含 unlock 时生效) */
  unlock?: UnlockMatchConfig;
  /** 排序优先级，数字越小越靠前 */
  order: number;
}

export type SpeedTestStatus = "idle" | "testing_latency" | "testing_speed" | "done" | "error";

export interface SpeedTestTask {
  node_tag: string;
  status: SpeedTestStatus;
  progress?: number;
  result?: ThroughputResult & LatencyResult;
  error?: string;
}

export interface SystemProcess {
  name: string;
  exe_path?: string;
  pids: number[];
  bound_outbound?: string;
  is_uwp?: boolean;
  uwp_package_name?: string;
  icon_base64?: string;
}


export type AutomationTriggerType = "ssid" | "network_type" | "time";
export type AutomationActionType = "switch_proxy_mode" | "switch_node" | "switch_group";

export interface AutomationRule {
  id: string;
  name: string;
  enabled: boolean;
  trigger: {
    type: AutomationTriggerType;
    ssid?: string;
  };
  action: {
    type: AutomationActionType;
    target?: string;
  };
}

// ============================================================
// 全局设置
// ============================================================

export type ThemeMode = "dark" | "light" | "system";
export type ProxyMode = "global" | "rule" | "direct";
export type AppLanguage = "zh-CN" | "en-US";

export interface AppSettings {
  theme: ThemeMode;
  /**
   * 界面语言。
   *
   * 注意：项目目前**没有 i18n 基建**（无 vue-i18n，全站文案硬编码中文），
   * 该字段前后端已定义但无人消费，设置页也刻意不提供选择器——
   * 加了会是「改了没反应」的假设置。待引入 i18n 后再接线。
   */
  language: AppLanguage;
  proxy_mode: ProxyMode;
  auto_start: boolean;
  /** 流量接管模式："none"（仅代理/不接管系统） | "system"（系统代理） | "tun"（TUN 网卡） */
  inbound_mode?: "none" | "system" | "tun";
  tun_enabled: boolean;
  /** TUN 虚拟网卡名称，显示在 Windows 网络适配器列表中，默认 "Auroweave" */
  tun_interface_name: string;
  topology_enabled: boolean;
  performance_mode: boolean;
  command_palette_hotkey: string;
  speed_test_urls: string[];
  /**
   * 导入弹窗「自动按地区分类」勾选的默认值。
   * 仅作为导入时的默认选项：后端不读此字段重建配置，改它不会影响
   * 既有 config.json 的分组结构（2026-10-17 从全局开关降级）。
   */
  auto_group_on_import: boolean;
  /** 被手动删除的地区分组 tag 列表（如 ["US-auto"]），重建时跳过生成 */
  region_group_exclusions: string[];
  /** 「节点聚合」（balance）负载均衡开关：开启后应用侧定时轮换选中出口 */
  load_balance_enabled: boolean;
  /** 负载均衡轮换间隔（秒，10–600） */
  load_balance_interval_secs: number;
  /**
   * 导入新订阅时是否自动加入节点聚合。
   * false（默认）= 导入后为「备用」状态，需在订阅中心手动「加入聚合」
   * 或「仅用这个」才会生效——单订阅用户的默认姿势；
   * true = 维持旧行为，导入即加入聚合。
   */
  import_auto_aggregate: boolean;

  // 网络代理端口与测速超时可配置项
  mixed_port: number;
  clash_api_port: number;
  speed_test_url: string;
  speed_test_timeout_secs: number;
  connection_timeout_secs: number;
  enable_app_traffic_tracking: boolean;

  // DNS 配置（sing-box 1.14.0）
  /** DNS 解析模式："fakeip"（默认推荐）/ "realip"（真实 IP 解析） */
  dns_mode?: "fakeip" | "realip";
  /** 远端 DoH 服务器地址（type: https 的 server 字段） */
  dns_remote_doh?: string;
  /** 节点域名解析专用直连 DNS（bootstrap）；支持 udp:// / tcp:// / https:// 前缀（缺省 https），默认 223.5.5.5 */
  dns_bootstrap_doh?: string;
  /** bootstrap 备用直连 DNS，默认为另一家 HTTPS 上游 */
  dns_bootstrap_backup_doh?: string;
  /** 自定义分组规则（CustomGroupRule JSON 数组；真实组类型由后端生成内核策略组） */
  custom_group_rules?: any[];
  /** DNS 查询超时秒数（内核 dns.timeout） */
  dns_timeout_secs?: number;
  /** 乐观 DNS 缓存开关（过期缓存立即返回 + 后台刷新） */
  dns_optimistic_cache?: boolean;
  /** 智能分流 v2：按本地解析结果是否国内 IP 判定直连（evaluate/match_response/respond） */
  dns_smart_routing_v2?: boolean;
  // TUN 进阶（sing-box 1.14.0）
  /** TUN DNS 模式：hijack（默认劫持接口 DNS）/ disabled（不接管系统 DNS） */
  tun_dns_mode?: string;
  /** 切换节点时断开存量活跃连接（默认 true，避免长连接复用卡顿） */
  group_configs?: Record<string, { interval?: number; tolerance?: number; url?: string; profile?: AppSettings["routing_profile"] }>;
  routing_profile?: "adaptive" | "legacy" | "shadow" | "interactive" | "download" | "realtime";
  node_dns_policy?: "primary" | "adaptive" | "parallel";
  node_dual_stack?: "auto" | boolean;
  close_connections_on_switch?: boolean;
  /** UDP NAT 会话上限，0 = 内核按内存自适应 */
  udp_nat_max?: number;

  minimize_to_tray?: boolean;
  start_minimized?: boolean;
  hide_dock_on_close?: boolean;
  show_tray_speed?: boolean;
  allow_lan?: boolean;
  /** 系统代理模式下自动同步 GitHub Git 代理 */
  sync_git_proxy?: boolean;
  /** 受控 WebSocket 长连接诊断目标地址（可选，默认空） */
  ws_diag_target_url?: string | null;


  // 延迟测量口径（平面级：后台探测与手动批共用同一套参数）
  /** 第二次 RTT 是否复用预热连接；关闭后走冷连接，仅用于对照诊断 */
  latency_persistent_reuse?: boolean;
  /** 置顶收藏的节点 tag 列表（排序时恒排最前） */
  pinned_nodes?: string[];
  /** 首页右翼统计胶囊显隐开关（设置-首页显示；缺省视为开启） */
  dashboard_show_connections?: boolean;
  dashboard_show_current_node?: boolean;
  dashboard_show_egress_ip?: boolean;
  dashboard_show_total_traffic?: boolean;

  // 解锁检测判据（空串 = 内置默认；AI 服务页面混淆 ID 轮换后可在此更新）
  unlock_gemini_marker?: string;
  unlock_claude_block_marker?: string;
  unlock_chatgpt_block_marker?: string;
  /** 解锁检测启用站点（空 = 全部启用，与后端 services_from_settings 对齐） */
  unlock_services_enabled?: string[];

  // 测试内核实例（plan-N）
  /** test-core 端口基址（0 = 默认 40040；冲突自动 +1000 偏移） */
  test_core_port_base?: number;
  /** test-core 批量探测节点级并发上限（2-16，默认 8） */
  unlock_test_concurrency?: number;
  /** 批量吞吐测速节点级并发（1-4，默认 1=串行保读数精度） */
  speedtest_test_concurrency?: number;
  /** 吞吐测速单节点下载字节上限（MB，0=不限） */
  speedtest_download_mb_cap?: number;
  /** 是否包含上行上传测速（默认关=仅测下行，更快且省流量） */
  speedtest_include_upload?: boolean;
  /** 上下行并行测速（默认关=串行保精度） */
  speedtest_parallel_updown?: boolean;
  core: {
    runMode: string;
    service: {
      installedVersion: string | null;
      lastKnownStatus: string;
      lastFallbackReason: string | null;
    };
  };
}


/** Sing-box 内核版本信息（含提权状态，macOS TUN 模式依赖 SUID root） */
export interface SingboxVersionInfo {
  version: string;
  privileged: boolean;
  path: string;
}

export interface SingboxUpdateInfo {
  current_version: string;
  latest_version: string;
  has_update: boolean;
  release_notes: string;
  published_at: string;
  download_url?: string;
  download_size: number;
}

/**
 * 应用本体自更新信息（tauri-plugin-updater）
 *
 * 与 `SingboxUpdateInfo` 刻意分开：内核更新走自定义 Rust 命令 + snake_case，
 * 本体更新走 Tauri 官方插件，字段为插件原生命名。
 * 仅在 `checkAppUpdate` 返回非 null 时存在（返回 null 即已是最新）。
 */
export interface AppUpdateInfo {
  /** 当前运行版本 */
  currentVersion: string;
  /** 最新可用版本 */
  version: string;
  /** 发布日期（ISO 字符串，插件未提供时为 null） */
  date: string | null;
  /** 更新日志正文（插件未提供时为 null） */
  body: string | null;
}

/**
 * 内核升级阶段（与后端 SingboxUpdateStage 一一对应）
 *
 * 拆成多阶段而非单一百分比：下载只占升级的一小段，停止内核 / 替换文件 /
 * 重新拉起才是耗时且用户无感知的部分，不分阶段进度条会在 70% 后长时间静止。
 */
export type SingboxUpdateStage =
  | "idle"
  | "preparing"
  | "downloading"
  | "verifying"
  | "extracting"
  | "stopping_core"
  | "replacing"
  | "restarting"
  | "done"
  | "failed";

/** 内核升级实时进度：既是事件负载，也是 core_upgrade_status 的返回体 */
export interface SingboxUpdateProgress {
  stage: SingboxUpdateStage;
  /** 整体进度 0-100（下载段占前 70，其余阶段为固定锚点） */
  percent: number;
  /** 阶段中文描述，可直接展示 */
  message: string;
  /** 已下载字节数 */
  downloaded: number;
  /** 升级包总字节数（服务端未返回 Content-Length 时为 0） */
  total: number;
  /** 任务是否已终结（成功或失败） */
  finished: boolean;
  /** 成功与否：仅在 finished 为 true 时有值 */
  success?: boolean | null;
  /** 失败原因：仅 stage === "failed" 时有值 */
  error?: string | null;
}
