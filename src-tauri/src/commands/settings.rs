/// IPC 命令 — 应用设置
/// 作者: TanXiang
use crate::error::ApiResponse;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use tauri::{Emitter, Manager};
use crate::core::config_builder::{RULE_SET_URL_GEOSITE_CN, RULE_SET_URL_GEOIP_CN};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CoreServiceSettings {
    #[serde(rename = "installedVersion")]
    pub installed_version: Option<String>,
    #[serde(rename = "lastKnownStatus")]
    pub last_known_status: String,
    #[serde(rename = "lastFallbackReason")]
    pub last_fallback_reason: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CoreSettings {
    #[serde(rename = "runMode")]
    pub run_mode: String,
    pub service: CoreServiceSettings,
}

fn default_core_settings() -> CoreSettings {
    CoreSettings {
        run_mode: "local".to_string(),
        service: CoreServiceSettings {
            installed_version: None,
            last_known_status: "not_installed".to_string(),
            last_fallback_reason: None,
        },
    }
}

/// 已退役的设置键
///
/// 读侧本来就被 serde 忽略（AppSettings 无 `deny_unknown_fields`），但保存路径
/// 为了"缺失字段由默认值补齐"会把磁盘上的全部现有键并回去，于是这些键会一次
/// 次原样写回、永久驻留。列在这里，下次保存即清除。
/// `migrated_unified_delay_v1` 是当年的迁移标记，随该批设置一起退役。
const RETIRED_SETTING_KEYS: [&str; 5] = [
    "latency_unified_delay",
    "latency_test_url",
    "latency_test_timeout_ms",
    "latency_test_concurrency",
    "migrated_unified_delay_v1",
];

/// 把磁盘上的现有设置并回默认值之上
///
/// 合并方向是刻意的：`defaults` 打底、`existing` 覆盖，这样老文件里缺失的
/// 字段由默认值补齐，已有的字段全部保留。唯一例外是 [`RETIRED_SETTING_KEYS`]
/// ——不跳过它们的话，退役键会被"保留全部已有键"这条规则一直写回去，
/// settings.json 里永远留着没人读的死数据。
fn merge_existing_into_defaults(
    defaults: serde_json::Value,
    existing: &serde_json::Value,
) -> serde_json::Value {
    let mut merged = defaults;
    if let (Some(m_obj), Some(e_obj)) = (merged.as_object_mut(), existing.as_object()) {
        for (k, v) in e_obj {
            if RETIRED_SETTING_KEYS.contains(&k.as_str()) {
                continue;
            }
            m_obj.insert(k.clone(), v.clone());
        }
    }
    merged
}

fn default_true() -> bool {
    true
}

fn default_lb_interval() -> u32 {
    30
}
fn default_false() -> bool {
    false
}

fn default_inbound_mode() -> String {
    "none".to_string()
}

fn default_dns_remote_doh() -> String {
    "8.8.8.8".to_string()
}
fn default_dns_bootstrap_doh() -> String {
    "223.5.5.5".to_string()
}
fn default_dns_bootstrap_backup_doh() -> String {
    crate::core::config_builder::DEFAULT_BOOTSTRAP_BACKUP.to_owned()
}
fn default_dns_timeout_secs() -> u64 {
    5
}
fn default_dns_mode() -> String {
    "fakeip".to_string()
}
fn default_tun_dns_mode() -> String {
    "hijack".to_string()
}
fn default_udp_nat_max() -> u64 {
    0
}
fn default_unlock_test_concurrency() -> u32 {
    8
}
fn default_import_auto_aggregate() -> bool {
    false
}

fn apply_settings_migrations(settings: &mut AppSettings) {
    settings.load_balance_interval_secs = settings.load_balance_interval_secs.clamp(10, 600);

    // 若历史配置已开启 TUN，但 inbound_mode 仍为默认 none，迁移对齐为 tun
    if settings.tun_enabled && settings.inbound_mode == "none" {
        settings.inbound_mode = "tun".to_string();
    }

    if !settings.migrated_auto_group_v1 {
        if !settings.auto_group_on_import {
            // 用户此前显式关闭过「自动整理地区分组」，将存量订阅全部迁移为 auto_group: false
            let mut subs = crate::commands::subscription::load_subscriptions();
            let mut changed = false;
            for sub in &mut subs {
                if sub.auto_group {
                    sub.auto_group = false;
                    changed = true;
                }
            }
            if changed {
                let _ = crate::commands::subscription::save_subscriptions(&subs);
                log::info!("[settings] 已根据历史 auto_group_on_import=false 迁移存量订阅 auto_group 属性");
            }
        }
        settings.migrated_auto_group_v1 = true;
    }

    if !settings.migrated_dns_fail_sub_v1 {
        if settings.auto_update_on_dns_fail {
            // 将历史全局「域名失效自动更新」迁移到存量远程订阅属性，随后清零全局字段
            let mut subs = crate::commands::subscription::load_subscriptions();
            let mut changed = false;
            for sub in &mut subs {
                if sub.source_type == "remote" && !sub.auto_update_on_dns_fail {
                    sub.auto_update_on_dns_fail = true;
                    changed = true;
                }
            }
            if changed {
                let _ = crate::commands::subscription::save_subscriptions(&subs);
                log::info!("[settings] 已将全局 auto_update_on_dns_fail=true 迁移至存量远程订阅属性");
            }
            settings.auto_update_on_dns_fail = false;
        }
        settings.migrated_dns_fail_sub_v1 = true;
    }

    if !settings.migrated_dns_backup_udp_v1 || !settings.migrated_dns_backup_udp_v2 {
        // 兼容尚未完成旧迁移的 DNSPod IP 配置，直接更新至同一服务的 DoH 域名。
        // 已保存的 UDP 地址可能是用户指定的，不能根据地址推断其意图。
        let legacy_backup = settings.dns_bootstrap_backup_doh.trim();
        if legacy_backup == "1.12.12.12"
            || (!settings.migrated_dns_backup_udp_v2 && legacy_backup == "https://1.12.12.12")
        {
            settings.dns_bootstrap_backup_doh = default_dns_bootstrap_backup_doh();
        }
        settings.migrated_dns_backup_udp_v1 = true;
        settings.migrated_dns_backup_udp_v2 = true;
    }

    let legacy_primary = "https://speed.cloudflare.com/__down?bytes=25000000";
    let legacy_fallback = "https://fast.com";
    if settings.speed_test_url == legacy_primary
        && settings.speed_test_urls.len() == 2
        && settings.speed_test_urls[0] == legacy_primary
        && settings.speed_test_urls[1] == legacy_fallback
    {
        settings.speed_test_url = "https://github.com/BurntSushi/ripgrep/releases/download/15.2.0/ripgrep-15.2.0-aarch64-apple-darwin.tar.gz".to_string();
        settings.speed_test_urls = vec![
            "https://github.com/BurntSushi/ripgrep/releases/download/15.2.0/ripgrep-15.2.0-aarch64-apple-darwin.tar.gz".to_string(),
            "https://ash-speed.hetzner.com/100MB.bin".to_string(),
            "https://proof.ovh.net/files/10Mb.dat".to_string(),
            legacy_primary.to_string(),
        ];
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AppSettings {
    pub theme: String,
    pub language: String,
    pub proxy_mode: String,
    pub auto_start: bool,
    #[serde(default = "default_true")]
    pub minimize_to_tray: bool,
    #[serde(default = "default_false")]
    pub start_minimized: bool,
    #[serde(default = "default_false")]
    pub hide_dock_on_close: bool,
    #[serde(default = "default_true")]
    pub show_tray_speed: bool,
    #[serde(default = "default_false")]
    pub allow_lan: bool,
    /// 用户原始系统代理配置快照（首次接管前自动记录，关闭时还原字段值）
    ///
    /// 由 sysproxy::set_system_proxy_with_backup 维护，不应手工编辑。
    /// Option 而非具体类型：None = 从未接管过（无快照可还原）。
    #[serde(default)]
    pub sysproxy_backup: Option<crate::system::sysproxy::SysProxyBackup>,
    /// 本应用上次实际写入的系统代理端点（归属判定的权威依据）
    ///
    /// 与 `mixed_port` 的区别：后者是"当前配置端口"，改端口后它指向新值，
    /// 而系统里残留的是"上次写入端口"。崩溃/强杀后靠 mixed_port 判定会失配，
    /// 导致守护放手不管、残留代理永久断网。见 sysproxy::AppliedEndpoint。
    #[serde(default)]
    pub sysproxy_applied: Option<crate::system::sysproxy::AppliedEndpoint>,
    /// 系统代理模式下自动同步 GitHub Git 代理（http.https://github.com.proxy），关闭/切模式/退出时自动清理
    #[serde(default = "default_true")]
    pub sync_git_proxy: bool,
    /// 本应用实际写入的 GitHub Git 代理值（所有权判定与异常残留清理依据，不应手工编辑）
    #[serde(default)]
    pub git_proxy_applied: Option<String>,
    /// 流量接管模式："none"（仅代理/不接管系统） | "system"（系统代理） | "tun"（TUN 网卡）
    #[serde(default = "default_inbound_mode")]
    pub inbound_mode: String,
    pub tun_enabled: bool,
    /// TUN 虚拟网卡名称，显示 in Windows 网络适配器列表中，默认 Auroweave
    pub tun_interface_name: String,
    pub topology_enabled: bool,
    pub performance_mode: bool,
    pub command_palette_hotkey: String,
    pub speed_test_urls: Vec<String>,
    /// 导入弹窗「自动按地区分类」勾选的默认值（HK/JP/US 等地区优选组）
    ///
    /// 仅作为前端导入弹窗的默认勾选，随导入命令逐次传入后端——后端不读
    /// 此字段重建配置，改动它不会影响既有 config.json 的分组结构
    /// （2026-10-17：从「全局开关 + 变更即全量重建」降级为纯导入默认项）。
    #[serde(default = "default_true")]
    pub auto_group_on_import: bool,
    /// 导入新订阅时是否自动加入节点聚合
    ///
    /// false（默认）= 导入后为「备用」状态，不参与节点聚合，需在订阅中心
    /// 手动点「加入聚合」（或「仅用这个」）才会生效——单订阅用户的默认姿势；
    /// true = 维持旧行为，导入即加入聚合。
    #[serde(default = "default_import_auto_aggregate")]
    pub import_auto_aggregate: bool,
    /// 节点域名解析失败达到阈值时自动刷新对应远程订阅（默认关闭）
    #[serde(default = "default_false")]
    pub auto_update_on_dns_fail: bool,

    // 网络代理端口与测速超时可配置项
    pub mixed_port: u16,
    pub clash_api_port: u16,
    pub speed_test_url: String,
    pub speed_test_timeout_secs: u64,
    pub connection_timeout_secs: u64,
    pub enable_app_traffic_tracking: bool,

    // DNS 配置（sing-box 1.14.0：optimistic 缓存 / timeout 快速失败 / 远端 DoH 服务器）
    #[serde(default = "default_dns_remote_doh")]
    pub dns_remote_doh: String,
    /// 节点域名解析专用直连 DoH（bootstrap）：不经代理防回环、不经运营商递归防污染
    #[serde(default = "default_dns_bootstrap_doh")]
    pub dns_bootstrap_doh: String,
    /// 默认使用直连 DoH 作为备用。已有明文上游只在显式并行时参与节点竞速。
    #[serde(default = "default_dns_bootstrap_backup_doh")]
    pub dns_bootstrap_backup_doh: String,
    #[serde(default = "default_dns_timeout_secs")]
    pub dns_timeout_secs: u64,
    #[serde(default = "default_true")]
    pub dns_optimistic_cache: bool,
    /// 智能分流 v2（1.14.0 evaluate/match_response/respond 响应级分流）：
    /// 开启后 CN 判定从 geosite 域名名单升级为"本地解析结果是否国内 IP"，
    /// 默认关闭（opt-in 灰度）；需 geoip-cn rule-set 就绪，未就绪时生成器不注入
    #[serde(default = "default_false")]
    pub dns_smart_routing_v2: bool,
    /// DNS 解析模式："fakeip" (默认，推荐) 或 "realip"
    #[serde(default = "default_dns_mode")]
    pub dns_mode: String,

    /// 自定义分组规则（前端「自定义区域管理」维护的 CustomGroupRule JSON 数组）：
    /// group_type=virtual 仅前端本地匹配展示；selector/urltest/balance 由
    /// ConfigBuilder 生成内核真实策略组（tag = custom-{name}）
    #[serde(default)]
    pub custom_group_rules: Vec<serde_json::Value>,

    /// 被手动删除的地区分组 tag 列表（如 ["US-auto", "JP-auto"]）：
    /// ConfigBuilder 生成地区组时跳过，重启/刷新后仍生效；
    /// 自定义区域管理弹窗可恢复
    #[serde(default)]
    pub region_group_exclusions: Vec<String>,

    /// 「节点聚合」（balance）负载均衡开关：开启后应用侧定时在健康成员间
    /// round-robin 轮换选中出口（sing-box 无原生 LB 出站，应用侧实现）
    #[serde(default)]
    pub load_balance_enabled: bool,
    /// 负载均衡轮换间隔（秒，10–600，默认 30）
    #[serde(default = "default_lb_interval")]
    pub load_balance_interval_secs: u32,

    /// 存量订阅地区分组偏好迁移标记
    #[serde(default = "default_false")]
    pub migrated_auto_group_v1: bool,
    /// 存量远程订阅「域名失效自动更新」迁移标记
    #[serde(default = "default_false")]
    pub migrated_dns_fail_sub_v1: bool,
    /// 节点域名备用 DNS 升级为 UDP 承载（114DNS，厂商+通道双异构）迁移标记
    #[serde(default = "default_false")]
    pub migrated_dns_backup_udp_v1: bool,
    /// v1 漏网状态修复标记：v1 判定只在「标记未置位」时执行，一旦标记先被置位
    /// 而值仍停在旧默认 `1.12.12.12`，那条迁移就永久短路——备用腿与主用
    /// 223.5.5.5 依旧是同族 DoH，双异构从未真正生效。
    #[serde(default = "default_false")]
    pub migrated_dns_backup_udp_v2: bool,

    // TUN 进阶选项（sing-box 1.14.0：dns_mode 显式化 + UDP NAT 上限）
    #[serde(default = "default_tun_dns_mode")]
    pub tun_dns_mode: String,
    /// 默认为 false，切换时保留健康连接。故障转移单独处理失效连接。
    #[serde(default)]
    pub close_connections_on_switch: bool,
    /// 受控 WebSocket 长连接诊断目标地址（默认为空，不预设公共回显或真实模型站点）
    #[serde(default)]
    pub ws_diag_target_url: Option<String>,
    #[serde(default = "default_udp_nat_max")]
    pub udp_nat_max: u64,

    /// 轻平面延迟测量的第二次 RTT 是否复用预热建立的连接
    ///
    /// **平面级参数**：后台分层探测与用户手动批共用同一套测量参数（URL / 超时 /
    /// 并发取自 `ProbeConfig`，本开关是其中唯一的用户入口）。两者必须同口径，
    /// 否则是两种不同的测量——既无法 in-flight 合流，也会让 ProbeTable 收到
    /// 不可比的样本，UI 显示的延迟排名与选点器使用的排名永久分裂。
    ///
    /// 关闭后第二次探测使用全新冷连接，仅用于对照连接复用带来的差异。
    #[serde(default = "default_true")]
    pub latency_persistent_reuse: bool,
    #[serde(default)]
    pub routing_profile: crate::probe::quality::Profile,
    #[serde(default)]
    pub node_dns_policy: crate::core::node_dns::Policy,
    #[serde(default)]
    pub node_dual_stack: crate::core::node_dns::DualStack,

    /// 置顶收藏的节点 tag 列表（节点卡片星标，排序时恒排最前）
    #[serde(default)]
    pub pinned_nodes: Vec<String>,

    // 解锁检测判据（AI 服务页面混淆 ID / 封锁特征会随版本轮换，settings 可更新；
    // 空串回退内置默认，详见 core/unlock_check.rs）
    #[serde(default)]
    pub unlock_gemini_marker: String,
    #[serde(default)]
    pub unlock_claude_block_marker: String,
    #[serde(default)]
    pub unlock_chatgpt_block_marker: String,

    /// 解锁检测启用站点（gemini/claude/chatgpt/netflix/disney/youtube；
    /// 空 = 全部启用。批量与单点不传 services 时消费此配置）
    #[serde(default)]
    pub unlock_services_enabled: Vec<String>,

    // 测试内核实例（plan-N）：端口基址与探测并发
    /// test-core 专属端口基址（0 = 内置默认 40040；冲突时自动 +1000 偏移）
    #[serde(default)]
    pub test_core_port_base: u16,
    /// test-core 批量探测的节点级并发上限（2-16，默认 8）
    #[serde(default = "default_unlock_test_concurrency")]
    pub unlock_test_concurrency: u32,

    /// test-core 批量吞吐测速并发（默认 1=串行——并发抢带宽数值失真；
    /// 迁移只为零打扰；上限 4）
    #[serde(default)]
    pub speedtest_test_concurrency: u32,

    /// 吞吐测速单节点下载字节上限（MB，0=不限；快节点按时长测会吃掉
    /// 大量流量，可设上限止盈，bps 按实际时长计算仍准确）
    #[serde(default)]
    pub speedtest_download_mb_cap: u32,

    /// 是否包含上行上传测速（默认关=仅测下行，批量测速速度更快、节省流量且免受上传源限流干扰）
    #[serde(default)]
    pub speedtest_include_upload: bool,

    /// 上下行并行测速（默认关=串行保精度；开启后单节点耗时约减半，
    /// 上下行同时挤占带宽数值轻微偏低——test-core 专属端口下互不干扰）
    #[serde(default)]
    pub speedtest_parallel_updown: bool,

    /// 首页右翼统计胶囊显隐开关（设置-首页显示；true=显示，缺省视为 true
    /// 兼容旧 settings.json）
    #[serde(default = "default_true")]
    pub dashboard_show_connections: bool,
    #[serde(default = "default_true")]
    pub dashboard_show_current_node: bool,
    #[serde(default = "default_true")]
    pub dashboard_show_egress_ip: bool,
    #[serde(default = "default_true")]
    pub dashboard_show_total_traffic: bool,

    /// 分组测速配置覆盖（group tag -> interval 秒 / tolerance 毫秒 / url），
    /// 由 GroupEditModal 保存，ConfigBuilder 生成 urltest 出站时应用
    #[serde(default)]
    pub group_configs: std::collections::HashMap<String, GroupTestConfig>,

    #[serde(default = "default_core_settings")]
    pub core: CoreSettings,
}

/// 单个分组的测速配置覆盖项（未设置的字段保持内置默认值）
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq)]
pub struct GroupTestConfig {
    #[serde(default)]
    pub profile: Option<crate::probe::quality::Profile>,
    /// 自动测速心跳间隔（秒），前端已把 "3m"/"1h" 归一为秒
    pub interval: Option<u64>,
    /// 测速容差（毫秒）
    pub tolerance: Option<u64>,
    /// 测速目标 URL
    pub url: Option<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: "dark".to_string(),
            language: "zh-CN".to_string(),
            proxy_mode: "rule".to_string(),
            auto_start: false,
            minimize_to_tray: true,
            start_minimized: false,
            hide_dock_on_close: false,
            show_tray_speed: true,
            allow_lan: false,
            // 从未接管过系统代理，无原配置快照
            sysproxy_backup: None,
            // 从未写入过系统代理，无端点归属记录
            sysproxy_applied: None,
            // 默认开启：系统代理模式下自动同步 GitHub Git 代理
            sync_git_proxy: true,
            git_proxy_applied: None,
            inbound_mode: default_inbound_mode(),
            tun_enabled: false,

            tun_interface_name: "Auroweave".to_string(),
            topology_enabled: false,
            performance_mode: false,
            command_palette_hotkey: "CommandOrControl+Space".to_string(),
            speed_test_urls: vec![
                "https://github.com/BurntSushi/ripgrep/releases/download/15.2.0/ripgrep-15.2.0-aarch64-apple-darwin.tar.gz".to_string(),
                "https://ash-speed.hetzner.com/100MB.bin".to_string(),
                "https://proof.ovh.net/files/10Mb.dat".to_string(),
                "https://speed.cloudflare.com/__down?bytes=25000000".to_string(),
            ],
            auto_group_on_import: true,
            // 默认不聚合：新导入订阅为备用态，手动「加入聚合」后生效
            import_auto_aggregate: false,
            auto_update_on_dns_fail: false,

            // 默认端口与超时设定
            mixed_port: 8890,
            clash_api_port: 9090,
            speed_test_url: "https://github.com/BurntSushi/ripgrep/releases/download/15.2.0/ripgrep-15.2.0-aarch64-apple-darwin.tar.gz".to_string(),
            speed_test_timeout_secs: 5,
            connection_timeout_secs: 15,
            enable_app_traffic_tracking: true,

            // DNS 默认（sing-box 1.14.0）
            dns_remote_doh: default_dns_remote_doh(),
            dns_bootstrap_doh: default_dns_bootstrap_doh(),
            dns_bootstrap_backup_doh: default_dns_bootstrap_backup_doh(),
            dns_timeout_secs: default_dns_timeout_secs(),
            dns_optimistic_cache: true,
            dns_smart_routing_v2: false,
            dns_mode: default_dns_mode(),
            custom_group_rules: Vec::new(),
            region_group_exclusions: Vec::new(),
            load_balance_enabled: false,
            load_balance_interval_secs: 30,
            migrated_auto_group_v1: true,
            migrated_dns_fail_sub_v1: true,
            migrated_dns_backup_udp_v1: true,
            migrated_dns_backup_udp_v2: true,
            tun_dns_mode: default_tun_dns_mode(),
            close_connections_on_switch: false,
            ws_diag_target_url: None,
            udp_nat_max: default_udp_nat_max(),

            // 延迟测量口径：URL / 超时 / 并发是平面级配置（见 ProbeConfig），
            // 用户入口只剩「第二次 RTT 是否复用预热连接」这一个开关
            routing_profile: Default::default(),
            node_dns_policy: Default::default(),
            node_dual_stack: Default::default(),
            latency_persistent_reuse: true,

            // 置顶收藏节点（默认空）
            pinned_nodes: Vec::new(),

            // 解锁检测判据（默认空串 = 内置默认判据，UnlockCheckParams::from_settings 回退）
            unlock_gemini_marker: String::new(),
            unlock_claude_block_marker: String::new(),
            unlock_chatgpt_block_marker: String::new(),
            // 解锁站点（默认空 = 全部六项启用）
            unlock_services_enabled: Vec::new(),

            // 测试内核实例（plan-N）：0 = 默认基址；并发默认 8
            test_core_port_base: 0,
            unlock_test_concurrency: default_unlock_test_concurrency(),
            speedtest_test_concurrency: 1,
            speedtest_download_mb_cap: 0,
            speedtest_include_upload: false,
            speedtest_parallel_updown: false,

            // 首页右翼统计胶囊（默认全开，可到设置-首页显示关闭）
            dashboard_show_connections: true,
            dashboard_show_current_node: true,
            dashboard_show_egress_ip: true,
            dashboard_show_total_traffic: true,

            // 分组测速配置覆盖（默认空，全部使用内置默认值）
            group_configs: std::collections::HashMap::new(),

            core: default_core_settings(),
        }
    }
}

fn get_settings_path() -> PathBuf {
    let config_dir = crate::get_config_dir();
    let _ = fs::create_dir_all(&config_dir);
    config_dir.join("settings.json")
}

// settings.json 读取缓存：mtime 未变时复用上次解析结果
//
// 性能：settings_get_internal 全仓 20+ 调用点（3s 状态轮询/守护/托盘/测速等
// 每拍多次），每次读盘+serde 解析；settings.json 仅由本进程原子写（更新时
// mtime 必变），mtime 缓存安全。外部手改文件的场景：mtime 变化即可感知。
lazy_static::lazy_static! {
    static ref SETTINGS_CACHE: std::sync::Mutex<Option<(std::time::SystemTime, AppSettings)>> =
        std::sync::Mutex::new(None);
}

/// 内部加载设置（无 AppHandle 变体：test-core 等无 handle 的上下文调用）
///
/// 与 settings_get_internal 行为完全一致（mtime 缓存），只是不需要
/// tauri::AppHandle——调用方拿不到 handle 时走这里，避免为读两行配置
/// 在调用链上层层传递 handle。
pub fn settings_get_cached() -> AppSettings {
    let path = get_settings_path();
    let mtime = fs::metadata(&path)
        .and_then(|m| m.modified())
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);

    let mut cache = SETTINGS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_mtime, ref cached)) = *cache {
        if cached_mtime == mtime {
            return cached.clone();
        }
    }

    let mut loaded = if path.exists() {
        if let Ok(content) = crate::fs_utils::read_to_string_strip_bom(&path) {
            if let Ok(settings) = serde_json::from_str::<AppSettings>(&content) {
                settings
            } else {
                AppSettings::default()
            }
        } else {
            AppSettings::default()
        }
    } else {
        AppSettings::default()
    };

    let before = serde_json::to_value(&loaded).ok();
    apply_settings_migrations(&mut loaded);
    // 迁移只改了内存值：settings.json 里仍是旧值，而 config.json 由内存值生成，
    // 两者会长期不一致（且 v2 标记未落盘 → 每次启动都重跑迁移）。重读文件时若
    // 发现迁移确实改写了内容，就顺势写回一次；失败不影响本次读取，下次会重试。
    let changed = serde_json::to_value(&loaded).ok() != before;
    if changed {
        persist_migrated_settings(&loaded);
    }
    // 落盘后文件 mtime 已变，缓存必须记新 mtime，否则下一次调用会误判为外部修改重读
    let mtime = if changed {
        fs::metadata(&path)
            .and_then(|m| m.modified())
            .unwrap_or(mtime)
    } else {
        mtime
    };
    *cache = Some((mtime, loaded.clone()));
    loaded
}

/// 把迁移结果写回 settings.json（读-改-写之外的单向补写，仅用于迁移）。
///
/// 与 [`update_settings_internal`] 共用持久化锁，避免与前端/托盘保存交叉覆盖；
/// 内容取自已迁移完成的完整 `AppSettings`，不读盘合并——迁移的输入就是磁盘内容。
fn persist_migrated_settings(settings: &AppSettings) {
    let Ok(content) = serde_json::to_string_pretty(settings) else {
        log::warn!("[settings] 迁移结果序列化失败，跳过落盘");
        return;
    };
    let _guard = crate::fs_utils::acquire_persist_lock();
    if let Err(e) = crate::fs_utils::atomic_write(&get_settings_path(), content.as_bytes()) {
        log::warn!("[settings] 迁移结果落盘失败（下次启动会重试）: {}", e);
    }
}

/// 内部加载设置函数 (供各 Rust 模块使用)
pub fn settings_get_internal(_app_handle: &tauri::AppHandle) -> AppSettings {
    settings_get_cached()
}

/// 检查 config 的 route.rule_set 中是否已注册指定 tag 的规则集
///（rebuild_config_from_settings 的 dns v2 注入门控：未注册时注入引用它的
///  dns 规则会导致内核初始化期拒载）
fn route_rule_set_registered(config: &serde_json::Value, tag: &str) -> bool {
    config
        .get("route")
        .and_then(|r| r.get("rule_set"))
        .and_then(|rs| rs.as_array())
        .map(|arr| {
            arr.iter()
                .any(|rs| rs.get("tag").and_then(|t| t.as_str()) == Some(tag))
        })
        .unwrap_or(false)
}

/// 从 config 的 outbounds 提取节点服务器域名（与 ConfigBuilder::build 阶段3 同语义：
/// 非空且非 IP 字面量的 server 字段，排序去重——dns.rules 整块替换的数据来源）
fn extract_outbound_server_domains(config: &serde_json::Value) -> Vec<String> {
    let mut domains: Vec<String> = config
        .get("outbounds")
        .and_then(|o| o.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|o| o.get("server").and_then(|s| s.as_str()))
                .filter(|s| !s.is_empty() && s.parse::<std::net::IpAddr>().is_err())
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();
    domains.sort();
    domains.dedup();
    domains
}
/// 从 config 的 outbounds 提取真实存在的 tag 集合。
fn config_outbound_tags(config: &serde_json::Value) -> std::collections::HashSet<String> {
    crate::commands::routing::outbound_tags_from_config(config)
}

/// 生成 remote DNS server；无 proxy 时不写 detour。
/// 委托 config_builder 共享实现：域名形态自动补 domain_resolver（1.14 强制项，
/// 缺失即拒载）、URL 形态自动剥离——与 ConfigBuilder::build 同源防漂移。
fn canonical_remote_dns_server(addr: &str, detour_tag: Option<&str>) -> serde_json::Value {
    crate::core::config_builder::canonical_remote_doh_server_value(addr, detour_tag)
}

/// 同步 `outbounds` 中的拨号默认值（`auto` selector 不中断存量连接、节点解析防负缓存、`connect_timeout=4s`、`direct` 兜底 `local`）
/// 及 `custom-{name}` 自定义真实策略组，返回是否发生实际修改。
pub(crate) fn sync_outbounds_dial_and_custom_groups(
    outbounds: &mut Vec<serde_json::Value>,
    rules: &[serde_json::Value],
    unlock_state: &std::collections::HashMap<String, serde_json::Value>,
) -> bool {
    let mut modified = crate::core::config_builder::patch_auto_selector_interrupt_setting(outbounds);
    for out in outbounds.iter_mut() {
        let otype = out.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if otype == "direct" {
            if out.get("domain_resolver").is_none() {
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("domain_resolver".to_string(), serde_json::json!("local"));
                    modified = true;
                }
            }
            continue;
        }
        if crate::core::config_builder::apply_node_dial_defaults(out, None, true) {
            modified = true;
        }
    }
    if crate::core::config_builder::sync_custom_groups_in_outbounds(
        outbounds,
        rules,
        unlock_state,
    ) {
        modified = true;
    }
    modified
}

/// 核心重构函数：将 AppSettings 中的全部可配置项（端口、TUN、路由等）统一同步到 config.json
pub fn rebuild_config_from_settings(
    app_handle: &tauri::AppHandle,
) -> Result<(), crate::error::AppError> {
    let config_dir = crate::get_config_dir();
    let config_path = config_dir.join("config.json");
    if !config_path.exists() {
        return Ok(());
    }

    let settings = settings_get_internal(app_handle);

    // 读取当前 config.json
    let content = fs::read_to_string(&config_path)
        .map_err(|e| crate::error::AppError::Io(format!("读取 config.json 失败: {}", e)))?;
    let mut config_val: serde_json::Value = serde_json::from_str(&content)
        .map_err(|e| crate::error::AppError::Config(format!("解析 config.json 失败: {}", e)))?;

    let mut modified = false;

    // 0. 顶层 $schema 注入（plan-Q A.4-3，与 ConfigBuilder::build 同步）：
    // 用户手改 config.json 时兼容编辑器（VS Code + JSON Schema 插件）可自动校验
    {
        if let Some(obj) = config_val.as_object_mut() {
            if obj.get("$schema").and_then(|v| v.as_str())
                != Some("https://sing-box.sagernet.org/schema.json")
            {
                obj.insert(
                    "$schema".to_string(),
                    serde_json::json!("https://sing-box.sagernet.org/schema.json"),
                );
                modified = true;
            }
        }
    }

    // 1. 同步 Inbounds (包括端口 mixed_port、allow_lan 监听与开关 tun_enabled)
    if let Some(inbounds) = config_val
        .get_mut("inbounds")
        .and_then(|i| i.as_array_mut())
    {
        inbounds.clear();
        // 混合代理入口
        // P2 优化：开启 TCP Fast Open（shared/listen.md tcp_fast_open）。
        // 代理入口是本机应用 → 内核的短连接高频路径（浏览器并发建连），
        // TFO 可省掉一个 RTT 的握手延迟。
        inbounds.push(serde_json::json!({
            "type": "mixed",
            "tag": "mixed-in",
            "listen": if settings.allow_lan { "0.0.0.0" } else { "127.0.0.1" },
            "listen_port": settings.mixed_port,
            "tcp_fast_open": true
        }));

        // TUN 模式入口 (如果启用)
        if settings.tun_enabled {
            // macOS 上 TUN 接口名必须以 utun 开头 (如 utun6)，否则 sing-box 报 bad tun name；
            // 但硬编码 utun9 会与其他进程固定抢占同一接口导致冲突。
            // sing-box 支持不指定 interface_name，由系统自动分配空闲 utun 接口，
            // 因此 macOS 下默认置空（除非用户显式填了合法 utun 名称）。
            // Linux 上可使用任意名称 (如 tun0)；Windows 上 interface_name 不生效 (使用 Wintun 驱动)。
            #[cfg(target_os = "macos")]
            let iface_name = {
                let user_name = settings.tun_interface_name.trim();
                if user_name.starts_with("utun")
                    && user_name.len() > 4
                    && user_name[4..].chars().all(|c| c.is_ascii_digit())
                {
                    user_name.to_string()
                } else {
                    // 未显式指定合法 utun 名称时不传 interface_name，让系统自动分配
                    String::new()
                }
            };
            #[cfg(not(target_os = "macos"))]
            let iface_name = if settings.tun_interface_name.trim().is_empty() {
                "Auroweave".to_string()
            } else {
                settings.tun_interface_name.clone()
            };
            // macOS 下 iface_name 为空时省略 interface_name 字段（自动分配）
            let mut tun_inbound = serde_json::json!({
                "type": "tun",
                "tag": "tun-in",
                // 双栈地址（docs/inbound/tun.zh.md 示例同构）：仅有 v4 地址时
                // auto_route 不接管 v6，系统的 IPv6 DNS 解析器（如 2400:3200::1）
                // 会绕过 TUN 直连运营商——被劫持域名（google 等）的毒化答案走 v6
                // 通道抢先返回（v4 劫持链经 DoH 约秒级，毒化答案毫秒级必赢竞争），
                // 表现为"TUN 下谷歌打不开而其它站点正常"。补 v6 地址后 v6 DNS
                // 同进隧道被 hijack-dns 统一劫持。ULA 段避开 mihomo 惯用的
                // fdfe:dcba:9875::/126 与文档示例 9876::/126，防双 TUN 共存撞段
                "address": ["172.19.0.1/30", "fdfe:dcba:9874::1/126"],
                "auto_route": true,
                "strict_route": true,
                "stack": "system",
                // 1.14.0 起默认 dns_mode 即为 hijack（改写系统每接口 DNS 并劫持），
                // 显式写入用户设置值，掌控 TUN 下系统 DNS 行为（hijack/disabled）
                "dns_mode": settings.tun_dns_mode
            });
            // UDP NAT 会话上限（0 = 内核按内存自适应默认 4096-16384；仅 TUN 进阶场景需要收紧）
            if settings.udp_nat_max > 0 {
                if let Some(obj) = tun_inbound.as_object_mut() {
                    obj.insert(
                        "udp_nat_max".to_string(),
                        serde_json::json!(settings.udp_nat_max),
                    );
                }
            }
            if !iface_name.is_empty() {
                if let Some(obj) = tun_inbound.as_object_mut() {
                    obj.insert("interface_name".to_string(), serde_json::json!(iface_name));
                }
            }
            inbounds.push(tun_inbound);
        }
        modified = true;
    }

    // 2. 同步 ClashAPI 端口 + cache_file 路径
    if let Some(experimental) = config_val
        .get_mut("experimental")
        .and_then(|e| e.as_object_mut())
    {
        if let Some(clash_api) = experimental
            .get_mut("clash_api")
            .and_then(|c| c.as_object_mut())
        {
            clash_api.insert(
                "secret".into(),
                serde_json::json!(crate::core::clash_api::get_clash_api_secret()),
            );
            clash_api.insert(
                "external_controller".to_string(),
                serde_json::json!(format!("127.0.0.1:{}", settings.clash_api_port)),
            );
            modified = true;
        }
        // 确保 cache_file.path 指向数据目录，避免 sing-box 将 cache.db 写入工作目录
        // （开发模式下会触发 Tauri 文件监听导致应用反复重启）
        if let Some(cache_file) = experimental
            .get_mut("cache_file")
            .and_then(|c| c.as_object_mut())
        {
            cache_file.insert(
                "path".to_string(),
                serde_json::json!(crate::get_data_root()
                    .join("cache.db")
                    .to_string_lossy()
                    .to_string()),
            );
            cache_file.insert("store_dns".to_string(), serde_json::json!(true));
            cache_file.insert("store_fakeip".to_string(), serde_json::json!(true));
            modified = true;
        }
    }

    // 2.6 + 2.7 对存量出站做统一的拨号安全项补齐与自定义真实策略组（custom-{name}）同步
    if let Some(outbounds) = config_val
        .get_mut("outbounds")
        .and_then(|o| o.as_array_mut())
    {
        if sync_outbounds_dial_and_custom_groups(
            outbounds,
            &settings.custom_group_rules,
            &crate::core::config_builder::load_unlock_state_map(),
        ) {
            modified = true;
        }
    }

    // 2.5 同步分组测速配置覆盖（GroupEditModal 保存的 interval/tolerance/url）
    // 对 config.json 中已存在的 urltest 出站按 tag 应用用户覆盖，
    // 仅覆盖显式设置的字段；ConfigBuilder 全量重建时亦会应用同一配置
    if !settings.group_configs.is_empty() {
        if let Some(outbounds) = config_val
            .get_mut("outbounds")
            .and_then(|o| o.as_array_mut())
        {
            for out in outbounds.iter_mut() {
                let tag = out
                    .get("tag")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string();
                if let Some(cfg) = settings.group_configs.get(&tag) {
                    if out.get("type").and_then(|t| t.as_str()) != Some("urltest") {
                        continue; // 仅 urltest 组支持覆盖
                    }
                    if let Some(obj) = out.as_object_mut() {
                        if let Some(interval) = cfg.interval {
                            obj.insert(
                                "interval".to_string(),
                                serde_json::json!(format!("{}s", interval)),
                            );
                        }
                        if let Some(tolerance) = cfg.tolerance {
                            obj.insert("tolerance".to_string(), serde_json::json!(tolerance));
                        }
                        if let Some(url) = &cfg.url {
                            if !url.trim().is_empty() {
                                obj.insert("url".to_string(), serde_json::json!(url.trim()));
                            }
                        }
                        modified = true;
                    }
                }
            }
        }
    }

    // 当前配置真实存在的 outbound tag 集合。无订阅 minimal 配置只有
    // direct/block，不能继续写入 proxy 引用。
    let valid_outbound_tags = config_outbound_tags(&config_val);
    let has_proxy = valid_outbound_tags.contains("proxy");
    let route_final = if has_proxy {
        Some("proxy".to_string())
    } else if valid_outbound_tags.contains("direct") {
        Some("direct".to_string())
    } else {
        let mut sorted: Vec<String> = valid_outbound_tags.iter().cloned().collect();
        sorted.sort();
        sorted.into_iter().next()
    };
    // 3. 同步代理模式与完整的路由规则（App-Matrix、Custom Rules、Rule-Set）到 route
    // 模式切换统一走 clash_mode 单一真相源：
    //   - route.final 仅引用当前实际存在的 outbound；无 proxy 时回退 direct/实际 tag
    //   - direct 模式由 rules 中前置的 {"clash_mode":"direct","outbound":"direct"} 全量直连
    //   - 运行时 PATCH /configs {"mode":...} 与重启后配置文件行为完全一致
    //   （旧实现热切换只改内存 mode、重启改写 final，两条链路行为不一致且
    //     direct 模式下测速/分流全错）
    if let Some(route) = config_val.get_mut("route").and_then(|r| r.as_object_mut()) {
        if let Some(route_final) = route_final.as_deref() {
            route.insert("final".to_string(), serde_json::json!(route_final));
        } else {
            route.remove("final");
        }

        // 检测 geosite-cn 和 geoip-cn 本地规则集文件是否存在
        let geosite_exists = config_dir.join("geosite-cn.srs").exists();
        let geoip_exists = config_dir.join("geoip-cn.srs").exists();

        // 统一通过 build_full_route_rules 构建并覆盖完整的路由规则
        let full_rules = crate::core::config_builder::build_full_route_rules_filtered(
            geosite_exists,
            geoip_exists,
            Some(&valid_outbound_tags),
        );
        route.insert("rules".to_string(), serde_json::json!(full_rules));

        // P0/P1 修复（与 ConfigBuilder::build 同步，防两路径漂移）：
        // 1) 移除 route.default_domain_resolver——1.14 中该字段一旦指定 tag，
        //    出站解析会被 dialer 固定绑定并绕过 dns.rules（详见 config_builder.rs
        //    同位置注释）。节点域名改由各出站自带 domain_resolver 承担。
        // 2) 开启 find_process——应用级流量统计依赖 ClashAPI 的 processPath，
        //    App-Matrix 为空（无 process 规则）时内核不建进程搜索器，
        //    processPath 恒为空串，统计全部落成 Unknown。
        route.remove("default_domain_resolver");
        route.insert("find_process".to_string(), serde_json::json!(true));

        // 同步 rule_set 注册：geosite 与 geoip 各自独立判断（与 build_full_route_rules
        // 的独立布尔语义对齐；旧实现 geoip 被 geosite 门控，geosite 丢失而 geoip
        // 存在时会引用未注册的 rule-set 导致内核拒载）。
        // M3-1 remote 化与 ConfigBuilder::build 同源：remote + initial_path；
        // 仅在实际存在 proxy 时为 http_client 写入 detour=proxy
        let mk_remote_rule_set = |tag: &str| {
            serde_json::json!({
                "tag": tag,
                "type": "remote",
                "format": "binary",
                "url": if tag == "geosite-cn" {
                    RULE_SET_URL_GEOSITE_CN
                } else {
                    RULE_SET_URL_GEOIP_CN
                },
                "initial_path": config_dir.join(format!("{}.srs", tag)).to_string_lossy().to_string(),
                "update_interval": "24h",
                "http_client": if has_proxy {
                    serde_json::json!({ "detour": "proxy" })
                } else {
                    serde_json::json!({})
                }
            })
        };
        let mut rule_sets = Vec::new();
        if geosite_exists {
            rule_sets.push(mk_remote_rule_set("geosite-cn"));
        }
        if geoip_exists {
            rule_sets.push(mk_remote_rule_set("geoip-cn"));
        }
        let (custom_rs_defs, _) =
            crate::core::config_builder::collect_available_custom_rule_sets(&config_dir, has_proxy);
        rule_sets.extend(custom_rs_defs);
        if !rule_sets.is_empty() {
            route.insert("rule_set".to_string(), serde_json::json!(rule_sets));
        } else {
            route.remove("rule_set");
        }

        // 同步 experimental.clash_api.default_mode 与 proxy_mode，
        // 保证冷启动（cache 未恢复 mode 时）的 clash_mode 匹配初值与用户设置一致
        if let Some(experimental) = config_val
            .get_mut("experimental")
            .and_then(|e| e.as_object_mut())
        {
            if let Some(clash_api) = experimental
                .get_mut("clash_api")
                .and_then(|c| c.as_object_mut())
            {
                let default_mode = match settings.proxy_mode.as_str() {
                    "global" => "Global",
                    "direct" => "Direct",
                    _ => "Rule",
                };
                clash_api.insert("default_mode".to_string(), serde_json::json!(default_mode));
            }
        }

        modified = true;
    }

    // 4. 移除 log.output 以便统一使用系统日志收集 stdout；
    //    并把 level 收敛到 warn（370 节点下 info 级逐连接日志会产出
    //    MB 级文件且每行触发一次文件开关系统调用，见 config_builder.rs 注释）
    if let Some(log) = config_val.get_mut("log").and_then(|l| l.as_object_mut()) {
        if log.remove("output").is_some() {
            modified = true;
        }
        if log.get("level").and_then(|v| v.as_str()) != Some("warn") {
            log.insert("level".to_string(), serde_json::json!("warn"));
            modified = true;
        }
    }

    // 5. 确保 dns 配置规范（远端 DoH 服务器地址 / timeout / optimistic 缓存 + local 校准）
    // dns.rules 整块替换所需的前置数据在可变借用前计算（route.rule_set 注册状态
    // 与 outbound server 域名清单），与 ConfigBuilder::build 共用 build_dns_rules
    let server_domains = extract_outbound_server_domains(&config_val);
    let route_has_geosite = route_rule_set_registered(&config_val, "geosite-cn");
    let route_has_geoip = route_rule_set_registered(&config_val, "geoip-cn");
    if let Some(dns) = config_val.get_mut("dns").and_then(|d| d.as_object_mut()) {
        let is_fake_ip = settings.dns_mode.trim().to_lowercase() != "realip";

        if !dns.contains_key("strategy") {
            dns.insert("strategy".to_string(), serde_json::json!("prefer_ipv4"));
            modified = true;
        }

        // P2 优化：DNS LRU 容量（内核默认 max(cache_capacity,1024)=1024，
        // 370 节点 + 日常浏览易触顶重解析）。与 ConfigBuilder::build 同值。
        if dns.get("cache_capacity").and_then(|v| v.as_u64()) != Some(4096) {
            dns.insert("cache_capacity".to_string(), serde_json::json!(4096));
            modified = true;
        }

        // 1.14.0 optimistic 缓存：过期缓存立即返回 + 后台刷新（与 store_dns 持久化配合）
        let optimistic = settings.dns_optimistic_cache;
        if dns.get("optimistic").and_then(|v| v.as_bool()) != Some(optimistic) {
            dns.insert("optimistic".to_string(), serde_json::json!(optimistic));
            modified = true;
        }
        // 1.14.0 DNS 查询超时：上游死亡快速失败，不再拖默认 10s
        let timeout = format!("{}s", settings.dns_timeout_secs.max(1));
        if dns.get("timeout").and_then(|v| v.as_str()) != Some(timeout.as_str()) {
            dns.insert("timeout".to_string(), serde_json::json!(timeout));
            modified = true;
        }

        // 校准 local dns server 为 type: local（附 1.14 neighbor_domain 局域网解析），
        // remote dns server 的 DoH 地址跟随用户设置，
        // bootstrap / bootstrap-backup dns server（节点域名专用直连 DoH 主备）地址跟随设置且缺失时补齐
        let remote_doh = settings.dns_remote_doh.trim().to_string();
        let canonical_bootstrap =
            crate::core::config_builder::canonical_bootstrap_server(&settings.dns_bootstrap_doh);
        let canonical_backup = crate::core::config_builder::canonical_bootstrap_backup_server(
            &settings.dns_bootstrap_backup_doh,
        );
        if let Some(servers) = dns.get_mut("servers").and_then(|s| s.as_array_mut()) {
            for srv in servers.iter_mut() {
                if srv.get("tag").and_then(|t| t.as_str()) == Some("local") {
                    let canonical_local = crate::core::config_builder::canonical_local_dns_server(
                        settings.tun_enabled,
                    );
                    if *srv != canonical_local {
                        *srv = canonical_local;
                        modified = true;
                    }
                } else if srv.get("tag").and_then(|t| t.as_str()) == Some("remote") {
                    let canonical_remote = canonical_remote_dns_server(
                        &remote_doh,
                        if has_proxy { Some("proxy") } else { None },
                    );
                    if *srv != canonical_remote {
                        *srv = canonical_remote;
                        modified = true;
                    }
                } else if srv.get("tag").and_then(|t| t.as_str()) == Some("bootstrap") {
                    // 校准节点域名专用解析器：地址跟随设置（IP 直用 / 域名附 domain_resolver=local）
                    if *srv != canonical_bootstrap {
                        *srv = canonical_bootstrap.clone();
                        modified = true;
                    }
                } else if srv.get("tag").and_then(|t| t.as_str()) == Some("bootstrap-backup") {
                    // 校准备用解析器（NXDOMAIN/SERVFAIL 对冲链的第二跳）
                    if *srv != canonical_backup {
                        *srv = canonical_backup.clone();
                        modified = true;
                    }
                }
            }
            let has_fakeip = servers
                .iter()
                .any(|s| s.get("tag").and_then(|t| t.as_str()) == Some("fakeip"));
            if is_fake_ip && !has_fakeip {
                servers.push(serde_json::json!({
                    "tag": "fakeip",
                    "type": "fakeip",
                    "inet4_range": "198.18.0.0/15"
                }));
                modified = true;
            } else if !is_fake_ip && has_fakeip {
                servers.retain(|s| s.get("tag").and_then(|t| t.as_str()) != Some("fakeip"));
                modified = true;
            }

            let has_bootstrap = servers
                .iter()
                .any(|s| s.get("tag").and_then(|t| t.as_str()) == Some("bootstrap"));
            if !has_bootstrap {
                servers.push(canonical_bootstrap);
                modified = true;
            }
            let has_backup = servers
                .iter()
                .any(|s| s.get("tag").and_then(|t| t.as_str()) == Some("bootstrap-backup"));
            if !has_backup {
                servers.push(canonical_backup);
                modified = true;
            }
        }

        // sing-box 规范与内核强校验：default server 严禁为 fakeip，final 保持为 remote
        // 境外与代理域名由下方 build_dns_rules 生成的 route -> fakeip 规则承接
        let target_final = "remote";
        if dns.get("final").and_then(|f| f.as_str()) != Some(target_final) {
            dns.insert("final".to_string(), serde_json::json!(target_final));
            modified = true;
        }

        // dns.rules 整块替换：与 ConfigBuilder::build 共用 build_dns_rules_with_custom
        // （防两条生成路径漂移的结构性手段）。v2 门控以 route.rule_set 是否
        // 已注册 geoip-cn 为准（上方步骤3刚按文件存在性同步；无订阅态未注册
        // 时不注入 v2 链，match_response 引用未注册 rule-set 会拒载）。
        // 整块替换同时清掉了 legacy 的 www.gstatic.com 强制 local 规则。
        let custom_rules = crate::commands::routing::load_custom_rules_internal();
        let new_dns_rules = crate::core::config_builder::build_dns_rules_with_custom(
            &server_domains,
            route_has_geosite,
            route_has_geoip,
            settings.dns_smart_routing_v2,
            is_fake_ip,
            &custom_rules,
        );
        if dns.get("rules") != Some(&serde_json::json!(new_dns_rules)) {
            dns.insert("rules".to_string(), serde_json::json!(new_dns_rules));
            modified = true;
        }
    }

    // 6. 清理 mixed inbound 上的 legacy 嗅探字段（迁移兜底）
    // sniff/sniff_override_destination 在 sing-box 1.13 已移除、1.14 拒载整份配置；
    // 旧版本生成的 config.json 可能残留，此处主动剔除（嗅探由 route.rules 的
    // {"action":"sniff"} 规则承担）
    if let Some(inbounds) = config_val
        .get_mut("inbounds")
        .and_then(|i| i.as_array_mut())
    {
        for inb in inbounds.iter_mut() {
            if let Some(obj) = inb.as_object_mut() {
                if obj.remove("sniff").is_some()
                    | obj.remove("sniff_override_destination").is_some()
                {
                    modified = true;
                }
            }
        }
    }

    crate::core::node_dns::configure(&mut config_val, &settings, 0)?;
    // 重建时会先删除再插入自动生成的入站和路由规则。
    // 只比较最终 JSON，避免中间状态引发不必要的重启。
    if serde_json::from_str::<serde_json::Value>(&content)
        .ok()
        .as_ref()
        == Some(&config_val)
    {
        return Ok(());
    }
    modified |= config_val.get("dns").is_some();
    if modified {
        let new_content = serde_json::to_string_pretty(&config_val).map_err(|e| {
            crate::error::AppError::Config(format!("序列化 config.json 失败: {}", e))
        })?;
        crate::fs_utils::atomic_write(&config_path, new_content.as_bytes())
            .map_err(|e| crate::error::AppError::Io(format!("写入 config.json 失败: {}", e)))?;
        log::info!(
            "[settings] 已重建 config.json，已配置端口并包含 TUN 节点: {}",
            settings.tun_enabled
        );
    }

    Ok(())
}

/// 获取所有设置
#[tauri::command]
pub async fn settings_get_all(app_handle: tauri::AppHandle) -> ApiResponse<AppSettings> {
    ApiResponse::ok(settings_get_internal(&app_handle))
}

/// 内部保存设置辅助函数（读-改-写事务）
///
/// 事务规则：
/// 1. 整个读-改-写由 acquire_persist_lock 串行化，防止托盘/前端/调度器并发覆盖
/// 2. 文件存在但读取或解析失败 → 返回错误（绝不静默用默认值整体替换，避免丢设置）
/// 3. 仅当文件不存在时才以默认值起步
/// 4. 缺 mixed_port 等单个字段时，先取 defaults，再用现有内容逐 key 覆盖
///    （方向：以现有内容覆盖默认值，而非用默认值整体替换）
pub fn update_settings_internal(
    app_handle: &tauri::AppHandle,
    patch: serde_json::Value,
) -> Result<(), String> {
    let path = get_settings_path();
    // 同步辅助函数内完成 lock → read → merge → atomic_write 全程持锁
    let (merged, old_custom_groups, new_custom_groups) = {
        let _guard = crate::fs_utils::acquire_persist_lock();
        let existing: serde_json::Value = if path.exists() {
            let content = crate::fs_utils::read_to_string_strip_bom(&path).map_err(|e| {
                format!("读取 settings.json 失败（为避免丢失设置已中止保存）: {}", e)
            })?;
            serde_json::from_str::<serde_json::Value>(&content).map_err(|e| {
                format!("解析 settings.json 失败（为避免丢失设置已中止保存）: {}", e)
            })?
        } else {
            serde_json::json!({})
        };

        let defaults = serde_json::to_value(AppSettings::default())
            .map_err(|e| format!("序列化默认设置失败: {}", e))?;
        let mut merged = merge_existing_into_defaults(defaults, &existing);

        // 应用补丁
        if let Some(obj) = merged.as_object_mut() {
            if let Some(patch_obj) = patch.as_object() {
                for (k, v) in patch_obj {
                    if k == "load_balance_interval_secs" {
                        if let Some(num) = v.as_u64() {
                            let clamped = (num as u32).clamp(10, 600);
                            obj.insert(k.clone(), serde_json::json!(clamped));
                            continue;
                        }
                    }
                    obj.insert(k.clone(), v.clone());
                }
            }
        }

        serde_json::from_value::<AppSettings>(merged.clone())
            .map_err(|e| format!("设置格式错误，未写入: {e}"))?;
        let content =
            serde_json::to_string_pretty(&merged).map_err(|e| format!("序列化设置失败: {}", e))?;
        let old_custom_groups = existing
            .get("custom_group_rules")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let new_custom_groups = merged
            .get("custom_group_rules")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        crate::fs_utils::atomic_write(&path, content.as_bytes())
            .map_err(|e| format!("写入 settings.json 失败: {}", e))?;
        (merged, old_custom_groups, new_custom_groups)
    };

    // 若自定义分组发生改名，先联动更新 custom-rules.json / app-rules.json 中的出站引用，
    // 再重建 config.json，防止规则指向已失效的旧分组名而被 ConfigBuilder 静默跳过
    if patch.get("custom_group_rules").is_some() {
        if let Err(e) = crate::commands::routing::cascade_custom_group_renames(
            &old_custom_groups,
            &new_custom_groups,
        ) {
            log::warn!("[settings] 联动更新自定义分组改名引用失败: {}", e);
        }
    }

    if let Ok(new_settings) = serde_json::from_value::<AppSettings>(merged) {
        crate::core::clash_api::set_clash_api_port(new_settings.clash_api_port);
    }

    // 门控判断：若 patch 仅包含系统代理运行时标记、导入默认值、地区排除等独立维护字段，跳过重建内核配置
    // 根除每 30 秒 proxy_guard 清理引发的无谓磁盘 IO 与全量 config.json 重建循环
    let needs_core_rebuild = patch.as_object().map_or(true, |obj| {
        obj.keys().any(|k| {
            !matches!(
                k.as_str(),
                "sysproxy_applied"
                    | "sysproxy_backup"
                    | "auto_group_on_import"
                    | "region_group_exclusions"
                    | "load_balance_enabled"
                    | "load_balance_interval_secs"
                    | "ws_diag_target_url"
            )
        })
    });

    if needs_core_rebuild {
        rebuild_config_from_settings(app_handle).map_err(|e| format!("重建内核配置失败: {}", e))?;
    }

    // 注：「自动整理地区分组」(auto_group_on_import) 已降级为导入弹窗的
    // 默认勾选值，不再在此触发从节点池全量重建——设置页改它只影响之后
    // 导入弹窗的默认状态，不会改动既有 config.json 的分组结构。
    Ok(())
}

/// 将当前的 config.json 配置同步下发给系统服务
pub async fn sync_config_to_service(_app_handle: &tauri::AppHandle) -> Result<(), String> {
    let config_dir = crate::get_config_dir();
    let config_path = config_dir.join("config.json");
    if !config_path.exists() {
        return Err("config.json 配置文件不存在，请先导入订阅".to_string());
    }

    // IPC 协议约定：RELOAD_CONFIG 的 config 参数一律为内嵌配置文本
    // （服务端会将其写入自己的 config.json 再拉起内核）。
    // 历史缺陷：曾把文件路径字符串当内容发送，服务端把路径本身写进
    // config.json，sing-box 拿到非 JSON 内容必然启动失败。
    let config_content = std::fs::read_to_string(&config_path)
        .map_err(|e| format!("读取 config.json 失败: {}", e))?;
    log::info!(
        "[settings] 向系统服务同步配置，内容长度: {} 字节",
        config_content.len()
    );

    let resp =
        crate::core::ipc_client::send_ipc_request("RELOAD_CONFIG", Some(&config_content)).await?;
    if !resp.success {
        return Err(resp
            .error
            .unwrap_or_else(|| "服务内部处理配置重载异常".to_string()));
    }
    Ok(())
}

/// 计算当前 config.json 内容哈希（供设置保存与解锁同步等复用，避免配置未变时冗余重启内核）
pub(crate) fn config_file_hash() -> Option<u64> {
    let config_path = crate::get_config_dir().join("config.json");
    std::fs::read(&config_path).ok().map(|bytes| {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut hasher);
        hasher.finish()
    })
}

/// 保存设置
///
/// 生效判定：`update_settings_internal` 会把全部可配置项同步进 config.json
/// （rebuild_config_from_settings），因此以**配置文件内容哈希**为单一真相源——
/// 哈希变化即触发 apply_core_mode_with_fallback 重启内核。旧实现的字段白名单
/// 只比 6 个字段，用户改 DNS 模式/分组测速等设置时 config.json 已更新但内核
/// 不重启，改动静默不生效，直到某次不相关的触发才「突然生效」。
/// run_mode 不写进 config.json，单独比较。
#[tauri::command]
pub async fn settings_save(
    app_handle: tauri::AppHandle,
    patch: serde_json::Value,
) -> ApiResponse<()> {
    let _apply = crate::system::startup::APPLY.lock().await;
    log::info!("[settings] 保存设置");

    // 记录保存前的设置与配置文件内容哈希
    let old_settings = settings_get_internal(&app_handle);
    let old_config_hash = config_file_hash();
    let mut previous = serde_json::to_value(&old_settings).unwrap_or_default();
    if let Some(fields) = previous.as_object_mut() {
        fields.retain(|k, _| patch.get(k).is_some());
    }
    if let Err(e) = update_settings_internal(&app_handle, patch) {
        let rollback = update_settings_internal(&app_handle, previous);
        return ApiResponse::err(
            match rollback {
                Ok(()) => format!("设置未生效，已恢复旧值: {e}"),
                Err(r) => format!("设置写入失败 ({e})，旧值恢复失败 ({r})"),
            },
            500,
        );
    }

    // 读取保存后的设置与配置文件内容哈希
    let new_settings = settings_get_internal(&app_handle);
    let new_config_hash = config_file_hash();

    // 配置内容变化（含端口/TUN/DNS/分组等一切写入 config.json 的字段）即需重启
    let core_changed = old_config_hash != new_config_hash
        || old_settings.core.run_mode != new_settings.core.run_mode;

    // 开机自启：字段变化时同步系统注册（LaunchAgent），失败不阻塞设置保存
    if old_settings.auto_start != new_settings.auto_start {
        if let Err(e) =
            crate::system::autostart::sync_autostart(&app_handle, new_settings.auto_start)
        {
            log::error!("[settings] {}", e);
            return ApiResponse::err(e, 500);
        }
    }

    if core_changed {
        log::info!("[settings] 检测到配置内容变化，触发配置重载和内核重启");
        if let Err(e) = crate::system::startup::apply_locked(&app_handle).await {
            let rollback = match update_settings_internal(&app_handle, previous) {
                Ok(()) => crate::system::startup::apply_locked(&app_handle).await,
                Err(write) => Err(write),
            };
            return ApiResponse::err(
                match rollback {
                    Ok(()) => format!("新设置应用失败 ({e})，已恢复原配置"),
                    Err(r) => format!("新设置应用失败 ({e})，原配置恢复失败 ({r})"),
                },
                500,
            );
        }
    } else {
        log::info!("[settings] 配置内容未变化，跳过内核重启");
    }

    if core_changed
        || old_settings.custom_group_rules != new_settings.custom_group_rules
        || old_settings.region_group_exclusions != new_settings.region_group_exclusions
    {
        let _ = app_handle.emit("proxy-groups-updated", "settings-saved");
    }

    // 分组测速配置（interval/tolerance/url）作用于探测面/选点器而非内核：
    // 变化时无需重启内核，但必须同步进探测管线（ensure_pipeline 幂等；
    // 探测管线尚未启动时按需补建，兼作启动失败后的补齐入口）
    if old_settings.group_configs != new_settings.group_configs
        || old_settings.routing_profile != new_settings.routing_profile
        || old_settings.node_dns_policy != new_settings.node_dns_policy
        || old_settings.node_dual_stack != new_settings.node_dual_stack
        || old_settings.dns_bootstrap_doh != new_settings.dns_bootstrap_doh
        || old_settings.dns_bootstrap_backup_doh != new_settings.dns_bootstrap_backup_doh
        || old_settings.latency_persistent_reuse != new_settings.latency_persistent_reuse
        || old_settings.close_connections_on_switch != new_settings.close_connections_on_switch
    {
        log::info!("[settings] 分组测速配置变化，同步探测调度参数");
        let handle = app_handle.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(e) = crate::probe::ensure_pipeline(&handle, false).await {
                log::warn!("[settings] 分组测速配置同步探测面失败: {}", e);
            }
        });
    }

    // 负载均衡配置变化时同步热更新 LbSlot
    if old_settings.load_balance_enabled != new_settings.load_balance_enabled
        || old_settings.load_balance_interval_secs != new_settings.load_balance_interval_secs
    {
        if let Some(slot) = app_handle.try_state::<crate::probe::LbSlot>() {
            let lb = slot.0.lock().unwrap_or_else(|e| e.into_inner());
            let interval_ms = (new_settings.load_balance_interval_secs as i64).max(10) * 1000;
            if let Some(mgr) = lb.as_ref() {
                mgr.update_config(new_settings.load_balance_enabled, interval_ms);
            }
        }
    }

    // 系统代理模式下「自动同步 GitHub Git 代理」开关或端口变更时立即同步
    if old_settings.sync_git_proxy != new_settings.sync_git_proxy
        || old_settings.mixed_port != new_settings.mixed_port
    {
        if new_settings.sync_git_proxy
            && crate::system::proxy_guard::is_desired_enabled()
            && crate::system::sysproxy::get_system_proxy_status()
        {
            crate::system::sysproxy::sync_git_github_proxy(
                &app_handle,
                true,
                new_settings.mixed_port,
            );
        } else if !new_settings.sync_git_proxy {
            crate::system::sysproxy::sync_git_github_proxy(&app_handle, false, 0);
        }
    }

    // 同步刷新托盘状态缓存：保证托盘设置变更（如网速开关）即时生效
    crate::system::tray::invalidate_tray_settings_cache();
    if old_settings.show_tray_speed != new_settings.show_tray_speed {
        crate::system::tray::update_tray_speed_display(&app_handle, 0, 0, false);
    }

    ApiResponse::ok(())
}

/// 校验注入主机名：仅允许字母、数字、点、冒号、短横线（覆盖 IPv4/IPv6/主机名）
fn is_valid_proxy_host(host: &str) -> bool {
    !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == ':' || c == '-')
}

/// 生成终端代理环境变量注入命令（开发者工具箱）
#[tauri::command]
pub async fn settings_inject_terminal_proxy(host: String, port: u16) -> ApiResponse<Vec<String>> {
    // 主机参数会被拼接进 shell 命令，必须先做字符白名单校验，防止命令注入
    if !is_valid_proxy_host(&host) {
        return ApiResponse::err(
            crate::error::AppError::Validation(format!(
                "无效的主机地址: {:?}（仅允许字母、数字、点、冒号、短横线）",
                host
            )),
            400,
        );
    }
    let proxy_url = format!("http://{}:{}", host, port);
    let commands = vec![
        format!("export http_proxy={}", proxy_url),
        format!("export https_proxy={}", proxy_url),
        format!("export all_proxy={}", proxy_url),
        format!("$env:http_proxy=\"{}\"", proxy_url),
        format!("$env:https_proxy=\"{}\"", proxy_url),
    ];
    ApiResponse::ok(commands)
}

/// 导出诊断日志（返回日志文件路径）
#[tauri::command]
pub async fn settings_export_diagnostic_log(app_handle: tauri::AppHandle) -> ApiResponse<String> {
    // 注意：日志文件由 lib.rs 中 tauri-plugin-log 写入到 get_log_dir() 目录
    // get_log_dir() = get_data_root()/logs，不能误用 get_config_dir()/logs
    let log_path = crate::get_log_dir().join("auroweave.log");

    if !log_path.exists() {
        return ApiResponse::err("诊断日志不存在，请先运行核心服务", 404);
    }

    match app_handle.path().desktop_dir() {
        Ok(desktop) => {
            let target_path = desktop.join("Auroweave_diagnostic_log.txt");
            match fs::copy(&log_path, &target_path) {
                Ok(_) => {
                    log::info!("[settings] 成功导出诊断日志至桌面: {:?}", target_path);
                    ApiResponse::ok(target_path.to_string_lossy().to_string())
                }
                Err(e) => ApiResponse::err(format!("复制日志到桌面失败: {}", e), 500),
            }
        }
        Err(e) => ApiResponse::err(format!("获取桌面路径失败: {}", e), 500),
    }
}

/// 流量接管模式切换命令："none"（仅代理/不接管系统） | "system"（系统代理） | "tun"（TUN 网卡）
#[tauri::command]
pub async fn inbound_mode_set(
    app_handle: tauri::AppHandle,
    mode: String,
    proxy_mode: Option<String>,
) -> ApiResponse<()> {
    if !["none", "system", "tun"].contains(&mode.as_str()) {
        return ApiResponse::err(format!("非法的流量接管模式: {}", mode), 400);
    }

    log::info!(
        "[settings] 切换流量接管模式: mode={}, proxy_mode={:?}",
        mode,
        proxy_mode
    );

    let mut current_settings = settings_get_internal(&app_handle);
    current_settings.inbound_mode = mode.clone();
    current_settings.tun_enabled = mode == "tun";

    // 若提供了 proxy_mode 且合法，一并更新，避免前端二次调用 proxy_set_mode 导致二次重启
    if let Some(ref p_mode) = proxy_mode {
        if ["global", "rule", "direct"].contains(&p_mode.as_str()) {
            current_settings.proxy_mode = p_mode.clone();
        }
    } else if mode != "none" && current_settings.proxy_mode == "direct" {
        // 若开启代理接管（system 或 tun）且原 proxy_mode 遗留为 direct（如曾被误写入），
        // 且调用方未显式指定 direct，自动纠正为 "rule"，防止被 startup.rs 的直连保护误杀
        log::info!("[settings] 切换至接管模式 [{}]，自动将遗留的直连 proxy_mode 纠正为 rule", mode);
        current_settings.proxy_mode = "rule".to_string();
    }

    let patch = match serde_json::to_value(current_settings) {
        Ok(v) => v,
        Err(e) => return ApiResponse::err(format!("序列化设置失败: {}", e), 500),
    };
    if let Err(e) = update_settings_internal(&app_handle, patch) {
        return ApiResponse::err(format!("保存设置失败: {}", e), 500);
    }

    // 统一通过自愈恢复逻辑应用配置和重载内核
    if let Err(e) = crate::system::startup::apply_core_mode_with_fallback(&app_handle).await {
        crate::system::tray::sync_tray_menu_state(&app_handle);
        return ApiResponse::err(e, 500);
    }

    crate::system::tray::sync_tray_menu_state(&app_handle);
    ApiResponse::ok(())
}

/// 获取当前主机的局域网 IPv4 地址
#[tauri::command]
pub fn system_get_lan_ip() -> ApiResponse<String> {
    let lan_ip = get_local_lan_ip().unwrap_or_else(|| "127.0.0.1".to_string());
    ApiResponse::ok(lan_ip)
}

fn get_local_lan_ip() -> Option<String> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("223.5.5.5:80").ok()?;
    let local_addr = socket.local_addr().ok()?;
    let ip = local_addr.ip();
    if ip.is_loopback() || ip.is_unspecified() {
        None
    } else {
        Some(ip.to_string())
    }
}

/// 专用 TUN 模式切换命令 (同步等待进程启动结果并将失败透传前端)
///
/// 可选 proxy_mode 参数：若提供，会同时更新代理模式，避免前端需要
/// 额外调用 proxy_set_mode 触发第二次进程重启（macOS 上即第二次密码框）。
#[tauri::command]
pub async fn tun_set_enabled(
    app_handle: tauri::AppHandle,
    enabled: bool,
    proxy_mode: Option<String>,
) -> ApiResponse<()> {
    log::info!(
        "[settings] 切换 TUN 模式状态: enabled={}, proxy_mode={:?}",
        enabled,
        proxy_mode
    );

    let mut current_settings = settings_get_internal(&app_handle);
    current_settings.tun_enabled = enabled;
    current_settings.inbound_mode = if enabled {
        "tun".to_string()
    } else if current_settings.inbound_mode == "tun" {
        "system".to_string()
    } else {
        current_settings.inbound_mode
    };

    // 若提供了 proxy_mode 且合法，一并更新，避免前端二次调用 proxy_set_mode
    if let Some(ref mode) = proxy_mode {
        if ["global", "rule", "direct"].contains(&mode.as_str()) {
            current_settings.proxy_mode = mode.clone();
        }
    } else if enabled && current_settings.proxy_mode == "direct" {
        // 若启用 TUN 且原 proxy_mode 遗留为 direct，自动纠正为 "rule"
        log::info!("[settings] 启用 TUN 模式，自动将遗留的直连 proxy_mode 纠正为 rule");
        current_settings.proxy_mode = "rule".to_string();
    }

    let patch = match serde_json::to_value(current_settings) {
        Ok(v) => v,
        Err(e) => return ApiResponse::err(format!("序列化设置失败: {}", e), 500),
    };
    if let Err(e) = update_settings_internal(&app_handle, patch) {
        return ApiResponse::err(format!("保存设置失败: {}", e), 500);
    }

    // 统一通过自愈恢复逻辑应用配置和重载内核
    if let Err(e) = crate::system::startup::apply_core_mode_with_fallback(&app_handle).await {
        crate::system::tray::sync_tray_menu_state(&app_handle);
        return ApiResponse::err(e, 500);
    }

    crate::system::tray::sync_tray_menu_state(&app_handle);
    ApiResponse::ok(())
}

/// 查询系统服务状态与版本
#[tauri::command]
pub async fn service_query_status(
    app_handle: tauri::AppHandle,
) -> ApiResponse<CoreServiceSettings> {
    let status = crate::system::service_control::query_service_status().unwrap_or_else(|e| {
        log::error!("[settings] 查询 Windows 系统服务状态异常: {}", e);
        "error".to_string()
    });

    let settings = settings_get_internal(&app_handle);
    let mut current_core = settings.core;
    current_core.service.last_known_status = status;

    ApiResponse::ok(current_core.service)
}

/// 提权安装系统服务或提权计划任务
#[tauri::command]
pub async fn service_install(app_handle: tauri::AppHandle) -> ApiResponse<()> {
    let settings = settings_get_internal(&app_handle);
    let run_mode = settings.core.run_mode.clone();

    // 1. 定位当前有效 sing-box 路径以传给安装器
    let singbox_path = match crate::core::sidecar::SidecarManager::resolve_binary_path() {
        Ok(path) => path,
        Err(e) => {
            log::error!("[settings] 定位 sing-box 二进制失败: {:?}", e);
            return ApiResponse::err(format!("定位 sing-box 失败，请先下载: {}", e), 404);
        }
    };

    // 2. 调用 UAC 提权安装，传入 run_mode 和 sing-box 路径
    match crate::system::service_control::install_service_uac(&app_handle, &run_mode, &singbox_path)
    {
        Ok(_) => {
            let version = app_handle.package_info().version.to_string();
            let mut settings = settings_get_internal(&app_handle);
            settings.core.service.installed_version = Some(version);
            settings.core.service.last_fallback_reason = None;

            if run_mode == "service" {
                // 仅服务模式下自动启动服务，并检查启动结果
                match crate::system::service_control::start_service() {
                    Ok(_) => {
                        // 启动成功后再查询实际状态，避免硬编码 running 掩盖异步失败
                        let actual_status = crate::system::service_control::query_service_status()
                            .unwrap_or_else(|e| {
                                log::warn!("[settings] 查询服务状态失败: {}", e);
                                "unknown".to_string()
                            });
                        if actual_status == "stopped" || actual_status == "not_installed" {
                            log::error!(
                                "[settings] 服务启动指令成功但服务未进入运行状态: {}",
                                actual_status
                            );
                            return ApiResponse::err(
                                "提权安装成功，但服务未能进入运行状态，请稍后在设置页手动启动",
                                500,
                            );
                        }
                        settings.core.service.last_known_status = actual_status;
                        log::info!("[settings] 提权安装并启动系统服务成功");
                    }
                    Err(e) => {
                        log::error!("[settings] 服务模式安装后自动启动服务失败: {}", e);
                        return ApiResponse::err(
                            format!("提权安装成功，但启动系统服务失败: {}", e),
                            500,
                        );
                    }
                }
            } else {
                // 本地运行模式下，不需要启动服务，更新状态为 stopped
                settings.core.service.last_known_status = "stopped".to_string();
                log::info!(
                    "[settings] 提权安装计划任务组件成功，本地运行模式无需启动 Windows 服务"
                );
            }

            let patch = match serde_json::to_value(settings) {
                Ok(v) => v,
                Err(e) => return ApiResponse::err(format!("序列化设置失败: {}", e), 500),
            };
            if let Err(e) = update_settings_internal(&app_handle, patch) {
                return ApiResponse::err(format!("写入服务安装状态失败: {}", e), 500);
            }
            ApiResponse::ok(())
        }
        Err(e) => {
            log::error!("[settings] 提权安装提权组件失败: {}", e);
            ApiResponse::err(format!("提权安装提权组件失败: {}", e), 500)
        }
    }
}

/// 提权卸载系统服务
#[tauri::command]
pub async fn service_uninstall(app_handle: tauri::AppHandle) -> ApiResponse<()> {
    match crate::system::service_control::uninstall_service_uac(&app_handle) {
        Ok(_) => {
            let mut settings = settings_get_internal(&app_handle);
            settings.core.service.installed_version = None;
            settings.core.service.last_known_status = "not_installed".to_string();
            let patch = match serde_json::to_value(settings) {
                Ok(v) => v,
                Err(e) => return ApiResponse::err(format!("序列化设置失败: {}", e), 500),
            };
            if let Err(e) = update_settings_internal(&app_handle, patch) {
                return ApiResponse::err(format!("写入卸载状态失败: {}", e), 500);
            }
            log::info!("[settings] 提权卸载系统服务成功");
            ApiResponse::ok(())
        }
        Err(e) => {
            log::error!("[settings] 提权卸载系统服务失败: {}", e);
            ApiResponse::err(format!("提权卸载系统服务失败: {}", e), 500)
        }
    }
}

/// 手动启动系统服务
#[tauri::command]
pub async fn service_start(app_handle: tauri::AppHandle) -> ApiResponse<()> {
    match crate::system::service_control::start_service() {
        Ok(_) => {
            tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
            if let Err(e) = sync_config_to_service(&app_handle).await {
                return ApiResponse::err(
                    format!("服务已成功拉起，但初始化内核配置失败: {}", e),
                    500,
                );
            }
            log::info!("[settings] 手动拉起系统服务成功");
            ApiResponse::ok(())
        }
        Err(e) => {
            log::error!("[settings] 启动服务失败: {}", e);
            ApiResponse::err(format!("启动服务失败: {}", e), 500)
        }
    }
}

/// 手动停止系统服务
#[tauri::command]
pub async fn service_stop() -> ApiResponse<()> {
    match crate::system::service_control::stop_service() {
        Ok(_) => {
            log::info!("[settings] 手动停止系统服务成功");
            ApiResponse::ok(())
        }
        Err(e) => {
            log::error!("[settings] 停止服务失败: {}", e);
            ApiResponse::err(format!("停止服务失败: {}", e), 500)
        }
    }
}

/// 读取系统服务运行日志
#[tauri::command]
pub async fn service_read_log() -> ApiResponse<String> {
    // 守护进程 AuroDaemon 将日志写入 ProgramData/Auroweave/logs/service_yyyyMMdd.log
    // 参见 crates/auroweave-svc/src/main.rs 的 init_file_logging()
    let Some(log_path) = crate::commands::logging::resolve_latest_service_log(&crate::get_log_dir()) else {
        return ApiResponse::err("系统服务运行日志文件不存在".to_string(), 404);
    };
    match fs::read_to_string(log_path) {
        Ok(c) => ApiResponse::ok(c),
        Err(e) => ApiResponse::err(format!("读取系统服务日志失败: {}", e), 500),
    }
}

/// 查询内核 sing-box 是否在真正运行中
#[tauri::command]
pub async fn core_query_running(app_handle: tauri::AppHandle) -> ApiResponse<bool> {
    let config_dir = crate::get_config_dir();
    let config_path = config_dir.join("config.json");
    if !config_path.exists() {
        return ApiResponse::ok(false);
    }

    let settings = settings_get_internal(&app_handle);
    if settings.core.run_mode == "service" {
        match crate::core::ipc_client::send_ipc_request("GET_STATUS", None).await {
            Ok(resp) if !resp.success => {
                ApiResponse::err(resp.error.unwrap_or_else(|| "服务状态未知".into()), 503)
            }
            Ok(resp) if resp.status == "starting" => ApiResponse::err("服务内核正在启动", 503),
            Ok(resp) => ApiResponse::ok(
                resp.status == "running"
                    && crate::core::sidecar::ready(settings.clash_api_port, settings.mixed_port)
                        .await,
            ),
            Err(e) => ApiResponse::err(format!("无法查询服务内核: {e}"), 503),
        }
    } else {
        let sidecar_manager = app_handle
            .state::<std::sync::Arc<crate::core::sidecar::SidecarManager>>()
            .inner()
            .clone();
        let status = sidecar_manager.get_status();
        if status == crate::core::sidecar::SidecarStatus::Starting {
            return ApiResponse::err("内核正在启动", 503);
        }
        let is_running = status == crate::core::sidecar::SidecarStatus::Running;
        ApiResponse::ok(
            (is_running || settings.tun_enabled)
                && crate::core::sidecar::ready(settings.clash_api_port, settings.mixed_port).await,
        )
    }
}

/// 显式启动代理核心并根据当前配置恢复网络接管
/// 作者: TanXiang
#[tauri::command]
pub async fn core_start(app_handle: tauri::AppHandle) -> ApiResponse<()> {
    log::info!("[core] 用户请求启动代理核心");
    let mut current_settings = settings_get_internal(&app_handle);

    // 纠正 direct 残留：启动核心表示用户需要代理能力，若遗留为 direct 则恢复默认 rule
    let mut modified = false;
    if current_settings.proxy_mode == "direct" {
        log::info!("[core] 启动核心：自动将遗留的 direct 代理模式修正为 rule");
        current_settings.proxy_mode = "rule".to_string();
        modified = true;
    }
    // 若接管模式为 none 且未开启 TUN，恢复为默认的系统代理接管
    if current_settings.inbound_mode == "none" && !current_settings.tun_enabled {
        log::info!("[core] 启动核心：当前为 none 且未开启 TUN，恢复接管模式为 system");
        current_settings.inbound_mode = "system".to_string();
        modified = true;
    }

    if modified {
        if let Ok(patch) = serde_json::to_value(&current_settings) {
            let _ = update_settings_internal(&app_handle, patch);
        }
    }

    match crate::system::startup::apply_core_mode_with_fallback(&app_handle).await {
        Ok(_) => {
            crate::system::tray::sync_tray_menu_state(&app_handle);
            ApiResponse::ok(())
        }
        Err(e) => {
            crate::system::tray::sync_tray_menu_state(&app_handle);
            ApiResponse::err(e, 500)
        }
    }
}

/// 显式停止代理核心并完全释放系统网络接管（关停 TUN、清理系统代理、停止 sing-box 进程）
/// 作者: TanXiang
///
/// 保留 settings.json 中用户的 proxy_mode（rule / global 等分流规则偏好不变），
/// 杜绝“关闭代理篡改分流模式导致下次无法启动”的死锁缺陷。
#[tauri::command]
pub async fn core_stop(app_handle: tauri::AppHandle) -> ApiResponse<()> {
    log::info!("[core] 用户请求停止代理核心并完全释放网络");
    let _apply = crate::system::startup::APPLY.lock().await;
    crate::system::startup::forget_applied();
    crate::system::proxy_guard::set_desired(false);

    let settings = settings_get_internal(&app_handle);
    let sm = app_handle
        .state::<std::sync::Arc<crate::core::sidecar::SidecarManager>>()
        .inner()
        .clone();

    // 1. 若为服务模式，通知服务停止内核
    if settings.core.run_mode == "service" {
        let _ = crate::core::ipc_client::send_ipc_request("SHUTDOWN_CORE", None).await;
    }

    // 2. 终止本地 TUN 计划任务与 sidecar 进程，并并发回收探测面与重平面测试内核
    let stop_main_fut = async {
        #[cfg(target_os = "windows")]
        if let Err(e) = crate::system::service_control::stop_direct_tun_task().await {
            log::warn!("[core] 停止计划任务 TUN 失败: {}", e);
        }
        let _ = sm.stop().await;
    };
    let stop_probe_fut = crate::probe::shutdown_pipeline(&app_handle);
    let stop_throughput_fut = async {
        if let Some(plane) = app_handle.try_state::<std::sync::Arc<crate::speedtest::plane::ThroughputPlane>>() {
            if tokio::time::timeout(std::time::Duration::from_secs(3), plane.inner().stop())
                .await
                .is_err()
            {
                log::warn!("[core] 停止测速重平面超时（3s），跳过等待继续释放网络");
            }
        }
    };
    tokio::join!(stop_main_fut, stop_probe_fut, stop_throughput_fut);

    // 3. 彻底释放系统网络接管（清理 macOS TUN DNS 与系统代理）
    crate::system::sysproxy::restore_macos_tun_dns_silent();
    if let Err(e) = crate::system::sysproxy::ensure_system_proxy_disabled(&app_handle) {
        log::error!("[core] 停止核心时清理系统代理失败: {}", e);
        return ApiResponse::err(format!("清理系统代理失败: {}", e), 500);
    }

    // 4. 同步托盘菜单
    crate::system::tray::sync_tray_menu_state(&app_handle);
    ApiResponse::ok(())
}

/// 从 config.backup.json 恢复配置文件并自动重启内核
#[tauri::command]
pub async fn settings_restore_backup(app_handle: tauri::AppHandle) -> ApiResponse<()> {
    let config_dir = crate::get_config_dir();
    let config_path = config_dir.join("config.json");
    let backup_path = config_dir.join("config.backup.json");
    if !backup_path.exists() {
        return ApiResponse::err("未找到备份配置文件 (config.backup.json)".to_string(), 404);
    }

    if let Err(e) = fs::copy(&backup_path, &config_path) {
        return ApiResponse::err(format!("还原备份文件失败: {}", e), 500);
    }
    log::info!("[settings] 已成功还原 config.backup.json 至 config.json");

    // 重新应用设置覆写
    if let Err(e) = rebuild_config_from_settings(&app_handle) {
        return ApiResponse::err(format!("备份已还原，但重建配置失败: {}", e), 500);
    }

    // 重新拉起/重载内核
    if let Err(e) = crate::system::startup::apply_core_mode_with_fallback(&app_handle).await {
        return ApiResponse::err(format!("备份已还原，但拉起内核失败: {}", e), 500);
    }

    ApiResponse::ok(())
}

/// 更新分组测速配置（interval / tolerance / url），持久化到 settings.json
///
/// 参数 `config` 为 JSON 字符串（前端序列化，interval 已归一为秒）：
/// `{"interval": 180, "tolerance": 50, "url": "http://..."}`，
/// 未提供的字段不覆盖已有值。保存后同步修补 config.json 中对应的
/// urltest 出站（下次重建配置时 ConfigBuilder 亦会应用）。
#[tauri::command]
pub async fn group_update_config(
    app_handle: tauri::AppHandle,
    group_tag: String,
    config: String,
) -> ApiResponse<bool> {
    // 解析并校验覆盖项
    let parsed: GroupTestConfig = match serde_json::from_str(&config) {
        Ok(v) => v,
        Err(e) => return ApiResponse::err(format!("分组配置 JSON 解析失败: {}", e), 400),
    };

    // 基本参数校验：interval 合理区间 30s~24h，tolerance 0~2000ms，url 为 http(s)
    if let Some(interval) = parsed.interval {
        if !(30..=86400).contains(&interval) {
            return ApiResponse::err(
                format!("测速间隔需在 30 秒到 24 小时之间（当前 {}s）", interval),
                400,
            );
        }
    }
    if let Some(tolerance) = parsed.tolerance {
        if tolerance > 2000 {
            return ApiResponse::err(
                format!("容差需在 0~2000ms 之间（当前 {}ms）", tolerance),
                400,
            );
        }
    }
    if let Some(url) = &parsed.url {
        let trimmed = url.trim();
        if !trimmed.is_empty() {
            match reqwest::Url::parse(trimmed) {
                Ok(u) if u.scheme() == "https" && u.host().is_some() => {}
                _ => return ApiResponse::err("主实例测速 URL 必须使用 HTTPS".to_string(), 400),
            }
        }
    }

    let _apply = crate::system::startup::APPLY.lock().await;
    // 读-改-写 settings.group_configs（持久化锁 + 原子写由 update_settings_internal 保证）
    let mut settings = settings_get_internal(&app_handle);
    settings.group_configs.insert(group_tag.clone(), parsed);

    let patch = serde_json::to_value(&settings).unwrap_or_else(|_| serde_json::json!({}));
    match update_settings_internal(&app_handle, patch) {
        Ok(_) => {}
        Err(e) => return ApiResponse::err(format!("保存分组配置失败: {}", e), 500),
    }

    // 同步修补当前 config.json 的对应 urltest 出站（热生效，无需等下次重建）
    if let Err(e) = rebuild_config_from_settings(&app_handle) {
        log::error!("[settings] 应用分组配置到 config.json 失败: {}", e);
        return ApiResponse::err(format!("配置已保存，但同步内核配置失败: {}", e), 500);
    }

    if let Some(state) = app_handle.try_state::<std::sync::Arc<crate::probe::ProbeScheduler>>() {
        let probe = state.inner().clone();
        let (policy, mut selection) = crate::probe::pipeline_configs_from_settings(&settings);
        probe.update_config(policy).await;
        if let Some(sel) = probe.selector_arc().await {
            selection.routing_auto_groups = sel.config().await.routing_auto_groups;
            sel.update_config(selection).await;
        }
    }
    log::info!("[settings] 分组 [{}] 测速配置已更新并同步", group_tag);
    ApiResponse::ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_backup_migration_upgrades_only_the_old_default() {
        // 一次性迁移只改「值仍等于旧默认 1.12.12.12」的存量配置：
        // 用户自己填过的备用解析器（甚至只是换了写法）不得被静默改写。
        let legacy = AppSettings {
            migrated_dns_backup_udp_v1: false,
            dns_bootstrap_backup_doh: "1.12.12.12".to_string(),
            ..AppSettings::default()
        };
        let mut migrated = legacy.clone();
        apply_settings_migrations(&mut migrated);
        assert_eq!(migrated.dns_bootstrap_backup_doh, "https://doh.pub");
        assert!(migrated.migrated_dns_backup_udp_v1);

        for custom in ["doh.pub", "https://doh.pub", "1.12.12.12:443", "1.1.1.1"] {
            let mut settings = AppSettings {
                migrated_dns_backup_udp_v1: false,
                dns_bootstrap_backup_doh: custom.to_string(),
                ..AppSettings::default()
            };
            apply_settings_migrations(&mut settings);
            assert_eq!(
                settings.dns_bootstrap_backup_doh, custom,
                "用户自定义的备用解析器 {custom} 不得被迁移覆盖"
            );
            assert!(
                settings.migrated_dns_backup_udp_v1,
                "迁移标记必须置位，否则每次启动都重跑判定"
            );
        }
    }

    #[test]
    fn dns_backup_v2_repairs_stuck_legacy_default() {
        // v1 的漏网状态：标记已置位、值仍停在旧默认。v2 必须按「值仍是旧默认」补做升级，
        // 否则备用腿与主用 223.5.5.5 永远是同族 DoH（2026-12-11 实况）。
        for stuck in ["1.12.12.12", "https://1.12.12.12", "  1.12.12.12  "] {
            let mut settings = AppSettings {
                migrated_dns_backup_udp_v1: true,
                migrated_dns_backup_udp_v2: false,
                dns_bootstrap_backup_doh: stuck.to_string(),
                ..AppSettings::default()
            };
            apply_settings_migrations(&mut settings);
            assert_eq!(
                settings.dns_bootstrap_backup_doh, "https://doh.pub",
                "卡在旧默认的备用解析器 {stuck:?} 必须被 v2 补迁移"
            );
            assert!(settings.migrated_dns_backup_udp_v2);
        }

        // 用户自定义的异构备用腿（含已是目标值的）一律不动，只置位标记。
        for custom in [
            "udp://114.114.114.114",
            "udp://119.29.29.29",
            "https://doh.pub/dns-query",
            "dns.google",
            "1.1.1.1",
            "1.12.12.12:443",
        ] {
            let mut settings = AppSettings {
                migrated_dns_backup_udp_v1: true,
                migrated_dns_backup_udp_v2: false,
                dns_bootstrap_backup_doh: custom.to_string(),
                ..AppSettings::default()
            };
            apply_settings_migrations(&mut settings);
            assert_eq!(
                settings.dns_bootstrap_backup_doh, custom,
                "用户自定义的备用解析器 {custom} 不得被 v2 覆盖"
            );
            assert!(settings.migrated_dns_backup_udp_v2);
        }
    }

    #[test]
    fn retired_latency_settings_are_ignored_when_loading_legacy_file() {
        // 延迟测量统一由轻平面承担后，URL / 超时 / 并发 / 统一模式开关四个字段
        // 退役。AppSettings 未标 deny_unknown_fields，存量 settings.json 里的
        // 这些键必须被静默忽略，而不是让整份配置解析失败。
        let mut value = serde_json::to_value(AppSettings::default()).unwrap();
        let object = value.as_object_mut().unwrap();
        object.insert("latency_test_concurrency".into(), serde_json::json!(20));
        object.insert("latency_test_timeout_ms".into(), serde_json::json!(5000));
        object.insert(
            "latency_test_url".into(),
            serde_json::json!("http://www.gstatic.com/generate_204"),
        );
        object.insert("latency_unified_delay".into(), serde_json::json!(false));
        object.insert("migrated_unified_delay_v1".into(), serde_json::json!(true));
        object.insert("latency_persistent_reuse".into(), serde_json::json!(false));

        let mut settings: AppSettings = serde_json::from_value(value).unwrap();
        assert!(
            !settings.latency_persistent_reuse,
            "保留下来的字段仍须按存量值加载"
        );
        apply_settings_migrations(&mut settings);
        assert!(
            !settings.latency_persistent_reuse,
            "迁移不得翻动已退役路径的残留开关"
        );
    }

    #[test]
    fn retired_keys_are_purged_but_unknown_future_keys_are_kept() {
        // 保存路径会把磁盘内容并回默认值。退役键必须被剔除（否则 settings.json
        // 里永远留着死数据）；其它未知键要原样保留——向前兼容靠的就是这条规则：
        // 降级安装时不该把新版本写入的字段抹掉。
        let existing = serde_json::json!({
            "latency_test_concurrency": 20,
            "latency_unified_delay": false,
            "migrated_unified_delay_v1": true,
            "some_future_setting": { "a": 1 },
        });
        let merged = merge_existing_into_defaults(
            serde_json::to_value(AppSettings::default()).unwrap(),
            &existing,
        );
        let obj = merged.as_object().unwrap();
        assert!(!obj.contains_key("latency_test_concurrency"), "退役键应被清除");
        assert!(!obj.contains_key("latency_unified_delay"));
        assert!(!obj.contains_key("migrated_unified_delay_v1"), "迁移标记同样退役");
        assert!(
            obj.contains_key("some_future_setting"),
            "未知键必须保留，否则降级安装会抹掉新版本写入的设置"
        );
    }

    #[test]
    fn persistent_reuse_defaults_to_warm_second_rtt() {
        // 缺省字段走 serde 默认值 true：轻平面的第二次 RTT 复用预热连接
        let mut value = serde_json::to_value(AppSettings::default()).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .remove("latency_persistent_reuse");
        let settings: AppSettings = serde_json::from_value(value).unwrap();
        assert!(settings.latency_persistent_reuse);
    }

    #[test]
    fn legacy_default_speed_source_migrates_to_github() {
        let mut settings = AppSettings::default();
        settings.speed_test_url = "https://speed.cloudflare.com/__down?bytes=25000000".to_string();
        settings.speed_test_urls = vec![
            "https://speed.cloudflare.com/__down?bytes=25000000".to_string(),
            "https://fast.com".to_string(),
        ];
        apply_settings_migrations(&mut settings);
        assert!(settings.speed_test_url.contains("github.com/BurntSushi/ripgrep"));
        assert_eq!(settings.speed_test_urls.len(), 4);

        let mut custom = AppSettings::default();
        custom.speed_test_url = "https://example.com/custom.bin".to_string();
        apply_settings_migrations(&mut custom);
        assert_eq!(custom.speed_test_url, "https://example.com/custom.bin");
    }

    #[test]
    fn test_outbound_reference_helpers_follow_actual_tags() {
        let config = serde_json::json!({
            "outbounds": [
                {"type": "direct", "tag": "direct"},
                {"type": "block", "tag": "block"}
            ]
        });
        let tags = config_outbound_tags(&config);
        assert!(tags.contains("direct"));
        assert!(tags.contains("block"));
        let remote = canonical_remote_dns_server("dns.example", None);
        assert_eq!(remote["tag"], "remote");
        assert!(remote.get("detour").is_none());

        let remote_with_proxy = canonical_remote_dns_server("dns.example", Some("proxy"));
        assert_eq!(remote_with_proxy["detour"], "proxy");
    }

    #[test]
    fn test_inbound_mode_defaults_to_none_and_lan_ip_never_panics() {
        let settings = AppSettings::default();
        assert_eq!(settings.inbound_mode, "none");

        let res = system_get_lan_ip();
        assert!(res.success);
        let ip = res.data.expect("应该返回有效IP字符串");
        assert!(!ip.is_empty());
    }

    #[test]
    fn test_direct_proxy_mode_auto_corrected_when_enabling_inbound() {
        let mut settings = AppSettings {
            proxy_mode: "direct".to_string(),
            inbound_mode: "none".to_string(),
            tun_enabled: false,
            ..AppSettings::default()
        };

        // 模拟切换至系统代理接管（未显式指定 proxy_mode）：应自动将 direct 修正为 rule
        let mode = "system";
        let proxy_mode: Option<String> = None;
        if mode != "none" && settings.proxy_mode == "direct" && proxy_mode.is_none() {
            settings.proxy_mode = "rule".to_string();
        }
        assert_eq!(settings.proxy_mode, "rule");

        // 模拟显式指定 proxy_mode 为 direct：允许显式保持 direct
        let mut settings = AppSettings {
            proxy_mode: "rule".to_string(),
            ..AppSettings::default()
        };
        let proxy_mode = Some("direct".to_string());
        if let Some(ref p_mode) = proxy_mode {
            if ["global", "rule", "direct"].contains(&p_mode.as_str()) {
                settings.proxy_mode = p_mode.clone();
            }
        }
        assert_eq!(settings.proxy_mode, "direct");
    }

    #[test]
    fn test_sync_outbounds_dial_and_custom_groups_upgrades_and_refreshes() {
        let mut outbounds = vec![
            serde_json::json!({ "type": "direct", "tag": "direct" }),
            serde_json::json!({ "type": "selector", "tag": "proxy", "outbounds": ["auto", "custom-旧组", "n1", "n2"], "default": "custom-旧组" }),
            serde_json::json!({ "type": "selector", "tag": "auto", "outbounds": ["n1", "n2"], "interrupt_exist_connections": true }),
            serde_json::json!({ "type": "selector", "tag": "custom-旧组", "outbounds": ["n1"], "default": "n1" }),
            serde_json::json!({ "type": "hysteria2", "tag": "n1", "domain_resolver": "bootstrap" }),
            serde_json::json!({ "type": "anytls", "tag": "n2" }),
        ];
        let mut unlock_state = std::collections::HashMap::new();
        unlock_state.insert("n2".to_string(), serde_json::json!({ "gemini": "yes" }));
        let rules = vec![serde_json::json!({
            "name": "Gemini可用",
            "enabled": true,
            "group_type": "selector",
            "match_type": "unlock",
            "unlock": { "service": "gemini", "status": "yes" }
        })];

        assert!(sync_outbounds_dial_and_custom_groups(
            &mut outbounds,
            &rules,
            &unlock_state
        ));
        // direct 补 local；auto 降为 false；n1 升级 canonical resolver + 4s 超时
        assert_eq!(outbounds[0]["domain_resolver"], "local");
        let n1 = outbounds.iter().find(|o| o["tag"] == "n1").unwrap();
        assert_eq!(
            n1["domain_resolver"],
            crate::core::config_builder::canonical_node_domain_resolver()
        );
        assert_eq!(n1["connect_timeout"], "4s");
        // 旧组被删，新组生成，proxy.default 自动自愈回退
        assert!(outbounds.iter().all(|o| o["tag"] != "custom-旧组"));
        let gemini = outbounds
            .iter()
            .find(|o| o["tag"] == "custom-Gemini可用")
            .unwrap();
        assert_eq!(gemini["outbounds"], serde_json::json!(["n2"]));
        let proxy = outbounds.iter().find(|o| o["tag"] == "proxy").unwrap();
        assert_eq!(proxy["default"], "auto");
        assert_eq!(
            proxy["outbounds"],
            serde_json::json!(["auto", "custom-Gemini可用", "n1", "n2"])
        );
    }
}
