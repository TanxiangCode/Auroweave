/// Sing-box config.json 动态配置生成器
/// 作者: TanXiang
///
/// 职责：
/// 1. 整理出站节点（去重、自动按地区分类成 urltest 分组）
/// 2. 构建 DNS 路由、RuleSet 和 Inbounds（Mixed 动态监听端口）
/// 3. 配置 ClashAPI 动态监听端口
///
/// 配置生成流程：
/// 1. **节点处理**：遍历所有 ParsedOutbound，提取 tag 列表并按地区自动分组
///    - 每个地区创建一个 `urltest` 类型出站（自动测速选最优节点）
///    - 创建全局 `Auto` 选择器出站（包含所有地区分组 + 所有节点）
/// 2. **Inbounds**：创建 Mixed 入站（HTTP+SOCKS5 混合代理），监听 mixed_port
///    - 若启用 TUN，额外创建 TUN 虚拟网卡入站
/// 3. **DNS 配置**：配置国内/国外 DNS 分流，使用 fake-ip 模式
/// 4. **路由规则**：配置 RuleSet（geosite/geoip），按域名和 IP 分流
/// 5. **ClashAPI**：配置外部控制器，监听 clash_api_port
///
/// 地区检测策略（`detect_region`）：
/// - 优先匹配国旗 emoji（最精确）
/// - 其次匹配中文关键词（香港、日本、美国等）
/// - 最后使用英文缩写单词边界匹配（避免 "us" 误匹配 "Russia"）
use super::parser::{is_announcement_or_fake_node, ParsedOutbound};
use crate::error::AppError;
use serde_json::{json, Value};
use std::collections::HashMap;

/// MetaCubeX 每日构建的高品质预编译二进制规则集 CDN 地址 (geosite-cn)
pub const RULE_SET_URL_GEOSITE_CN: &str =
    "https://fastly.jsdelivr.net/gh/MetaCubeX/meta-rules-dat@sing/geo/geosite/cn.srs";

/// MetaCubeX 每日构建的高品质预编译二进制规则集 CDN 地址 (geoip-cn)
pub const RULE_SET_URL_GEOIP_CN: &str =
    "https://fastly.jsdelivr.net/gh/MetaCubeX/meta-rules-dat@sing/geo/geoip/cn.srs";

/// Auroweave 自建预编译二进制规则集仓库与分支标识（复用与内置规则集相同的 jsDelivr CDN 主机）
pub const CUSTOM_RULE_SET_REPO_REF: &str = "TanxiangCode/Auroweave@rulesets";

/// 已解析的自定义 .srs 规则集元信息
#[derive(Debug, Clone)]
pub struct ResolvedCustomRuleSet {
    pub tag: String,
    pub file_stem: String,
    pub url: String,
    pub local_path: std::path::PathBuf,
}

/// 稳定的 12 位 FNV-1a 哈希（用于为外部自定义 .srs URL 生成确定性文件名与 tag）
fn fnv1a_hex12(input: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in input.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{:012x}", hash & 0x0000_ffff_ffff_ffff)
}

/// 构造自建规则集 CDN 地址（从内置规则集常量提取 `/gh/` 前缀，统一 CDN 镜像源）
fn build_self_hosted_ruleset_url(file_stem: &str) -> String {
    let gh_prefix = RULE_SET_URL_GEOSITE_CN
        .find("/gh/")
        .map(|idx| &RULE_SET_URL_GEOSITE_CN[..idx + 4])
        .unwrap_or("");
    format!("{}{}/{}.srs", gh_prefix, CUSTOM_RULE_SET_REPO_REF, file_stem)
}

/// 解析单条自定义 `rule_set` 条目：
/// - 短名称（如 `gemini` / `openai` / `telegram-ip`）：映射到 Auroweave 自建 `rulesets` 分支 CDN
/// - 完整 `https://...srs` 地址：映射到 `ext-<hash>` 本地缓存与对应远端地址
pub fn resolve_custom_rule_set_entry(
    entry: &str,
    config_dir: &std::path::Path,
) -> Option<ResolvedCustomRuleSet> {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rulesets_dir = config_dir.join("rulesets");

    if trimmed.starts_with("https://") {
        if trimmed.len() <= 12
            || !trimmed.contains(".srs")
            || trimmed.chars().any(|c| c.is_whitespace())
        {
            return None;
        }
        let file_stem = format!("ext-{}", fnv1a_hex12(trimmed));
        let tag = format!("custom-rs-{}", file_stem);
        let local_path = rulesets_dir.join(format!("{}.srs", file_stem));
        return Some(ResolvedCustomRuleSet {
            tag,
            file_stem,
            url: trimmed.to_string(),
            local_path,
        });
    }

    let slug = trimmed.strip_suffix(".srs").unwrap_or(trimmed);
    let valid_slug = !slug.is_empty()
        && slug.len() <= 64
        && slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !valid_slug {
        return None;
    }
    let file_stem = slug.to_ascii_lowercase();
    let tag = format!("custom-rs-{}", file_stem);
    let url = build_self_hosted_ruleset_url(&file_stem);
    let local_path = rulesets_dir.join(format!("{}.srs", file_stem));
    Some(ResolvedCustomRuleSet {
        tag,
        file_stem,
        url,
        local_path,
    })
}

/// 若用户配置目录中尚无指定 `.srs` 缓存，尝试从应用打包随附的内置 `rulesets/` 目录复制到本地缓存（离线兜底）
fn seed_custom_ruleset_from_bundle(resolved: &ResolvedCustomRuleSet) -> bool {
    if resolved.local_path.exists() {
        return true;
    }
    let Some(bundled) = crate::core_paths::find_bundled_ruleset(&resolved.file_stem) else {
        return false;
    };
    if let Some(parent) = resolved.local_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::copy(&bundled, &resolved.local_path) {
        Ok(_) => {
            log::info!(
                "[config] 已从应用内置预置规则集初始化 {}.srs（离线兜底就绪，联网后将自动更新）",
                resolved.file_stem
            );
            true
        }
        Err(e) => {
            log::warn!(
                "[config] 复制内置规则集 {} 失败: {}",
                resolved.file_stem,
                e
            );
            false
        }
    }
}

/// 收集所有已启用且本地 `.srs` 缓存就绪（或可从内置资源初始化）的自定义规则集定义，供 `route.rule_set` 注入。
/// 本地文件与内置资源均不存在时不注入，避免离线或分支尚未首次构建时阻断 sing-box 启动。
pub fn collect_available_custom_rule_sets(
    config_dir: &std::path::Path,
    has_proxy: bool,
) -> (Vec<Value>, std::collections::HashSet<String>) {
    let custom_rules = crate::commands::routing::load_custom_rules_internal();
    let mut defs = Vec::new();
    let mut tags = std::collections::HashSet::new();

    for cr in custom_rules {
        if !cr.enabled || cr.rule_type != "rule_set" {
            continue;
        }
        let payloads =
            crate::commands::routing::parse_custom_rule_payloads(&cr.rule_type, &cr.payload);
        for item in payloads {
            let Some(resolved) = resolve_custom_rule_set_entry(&item, config_dir) else {
                continue;
            };
            if !seed_custom_ruleset_from_bundle(&resolved) {
                continue;
            }
            if tags.insert(resolved.tag.clone()) {
                defs.push(json!({
                    "tag": resolved.tag,
                    "type": "remote",
                    "format": "binary",
                    "url": resolved.url,
                    "initial_path": resolved.local_path.to_string_lossy().to_string(),
                    "update_interval": "24h",
                    "http_client": if has_proxy {
                        json!({ "detour": "proxy" })
                    } else {
                        json!({})
                    }
                }));
            }
        }
    }

    (defs, tags)
}

/// 节点出站默认 TCP/QUIC 建连超时（低于 Go net/http 默认 10s TLSHandshakeTimeout，避免坏节点拖死请求）
pub const DEFAULT_NODE_CONNECT_TIMEOUT: &str = "4s";

/// 节点出站域名解析单次超时（限制 bootstrap 偶发卡顿导致的拨号停滞）
pub const DEFAULT_NODE_RESOLVER_TIMEOUT: &str = "3s";

/// 节点出站域名解析短 TTL（秒）：突发建连命中本地缓存避免每次拨号都发远程 DoH，
/// 同时将瞬时 NXDOMAIN 负缓存与机场动态 IP 轮换窗口限制在 20 秒内
pub const DEFAULT_NODE_RESOLVER_REWRITE_TTL: u32 = 20;

/// 生成最小默认配置（无代理节点时使用）
///
/// 当用户尚未导入订阅时，生成一个仅包含 direct/block 出站的基础配置，
/// 使 sing-box 能够正常启动并监听端口，ClashAPI 也可正常访问。
/// 后续导入订阅后会通过 ConfigBuilder 重新生成完整配置。
pub fn generate_minimal_config(mixed_port: u16, clash_api_port: u16) -> Value {
    json!({
        // $schema 注入（与 build() 同步，plan-Q A.4-3）：三条生成路径统一
        "$schema": "https://sing-box.sagernet.org/schema.json",
        "log": {
            // P1 修复：370 节点规模下 info 级会为每条连接输出一行
            // （实测 logs/singbox.log 达 1.7MB/13942 行，2MB 即轮转），
            // 且每行在 sidecar.rs 触发一次 open/write/close 系统调用。
            // 排查问题时可临时改回 info。
            "level": "warn",
            "timestamp": true
        },
        "dns": {
            "servers": [
                {
                    "tag": "remote",
                    "type": "udp",
                    "server": "8.8.8.8"
                },
                {
                    "tag": "local",
                    "type": "local"
                }
            ],
            // 与完整配置同语义：Direct 模式下劫持查询走本地解析
            "rules": [
                { "clash_mode": "Direct", "action": "route", "server": "local" }
            ],
            "final": "local",
            "strategy": "ipv4_only"
        },
        "inbounds": [
            {
                "type": "mixed",
                "tag": "mixed-in",
                "listen": "127.0.0.1",
                "listen_port": mixed_port,
                // P2 优化：与完整配置同值（TCP Fast Open）
                "tcp_fast_open": true
            }
        ],
        "outbounds": [
            // P0：移除 route.default_domain_resolver 后 direct 必须自带解析器，
            // 否则 1.14 命中 missing-domain-resolver 弃用开关直接 FATAL。
            { "type": "direct", "tag": "direct", "domain_resolver": "local" },
            { "type": "block", "tag": "block" }
        ],
        "route": {
            "rules": [
                // P2 优化：限定嗅探协议范围并限制 100ms 超时，避免非 HTTP/TLS 首包挂起。
                { "action": "sniff", "sniffer": ["http", "tls", "quic", "dns"], "timeout": "100ms" },
                { "protocol": "dns", "action": "hijack-dns" },
                { "clash_mode": "direct", "action": "route", "outbound": "direct" },
                { "ip_is_private": true, "action": "route", "outbound": "direct" }
            ],
            "final": "direct",
            "auto_detect_interface": true
        },
        "experimental": {
            "clash_api": {
                "external_controller": format!("127.0.0.1:{}", clash_api_port),
                "secret": super::clash_api::get_clash_api_secret(),
                // 与完整配置同语义：无订阅场景模式恢复与用户设置一致（否则冷启动恒为 Rule）
                "default_mode": "Rule"
            },
            "cache_file": {
                "enabled": true,
                // DNS 缓存持久化（1.14.0 新增，experimental/cache-file.md）：
                // 重启后无需重新解析域名，节点域名冷启动明显加速
                "store_dns": true,
                "path": crate::get_data_root().join("cache.db").to_string_lossy().to_string()
            }
        }
    })
}

pub struct ConfigBuilder {
    outbounds: Vec<ParsedOutbound>,
    mixed_port: u16,
    clash_api_port: u16,
    allow_lan: bool,
    /// geosite-cn.srs 本地缓存路径（存在时作为 remote rule-set 的
    /// initial_path——内核启动直接加载本地、后台按 url 自动更新）
    geosite_cn_path: Option<String>,
    /// geoip-cn.srs 本地缓存路径
    geoip_cn_path: Option<String>,
    /// 自定义分组规则（前端 CustomGroupRule 的 JSON 形态；settings.custom_group_rules）
    custom_group_rules: Vec<Value>,
    /// 节点最近一次解锁检测状态（node_tag → {"gemini":"yes",...}），unlock 匹配用
    unlock_state: std::collections::HashMap<String, Value>,
    /// 远端 DoH 服务器地址（DNS 设置页；空串回退默认 8.8.8.8）
    dns_remote_doh: String,
    /// 节点域名解析专用直连 DoH（bootstrap；空串回退默认 223.5.5.5）
    dns_bootstrap_doh: String,
    /// bootstrap 备用直连 DNS（空串回退默认 udp://114.114.114.114；与主用厂商+通道双异构）
    dns_bootstrap_backup_doh: String,
    /// DNS 查询超时秒数（1.14.0 optimistic/timeout；timeout<=0 用默认 5s）
    dns_timeout_secs: u64,
    /// 乐观 DNS 缓存开关（过期缓存立即返回 + 后台刷新）
    dns_optimistic_cache: bool,
    /// 智能分流 v2（evaluate/match_response/respond 响应级分流，plan-P）
    dns_smart_routing_v2: bool,
    /// DNS 解析模式："fakeip"（默认）或 "realip"
    dns_mode: String,
    /// 是否自动生成地区优选组（{region}-auto）
    ///
    /// true（默认）= 按节点 tag 识别地区并生成 HK/JP/US 等地区组；
    /// false = 不生成，proxy/balance 成员也不含地区组——导入时勾选
    /// 「自动按地区分类」的用户可随时在设置里取消（旧实现该勾选无任何
    /// 后端消费，勾了就无法退回来）。
    auto_group: bool,
    /// 被手动删除的地区分组 tag 列表（如 "US-auto"）：生成时跳过，
    /// proxy/balance 成员同步不含（settings.region_group_exclusions）
    region_exclusions: Vec<String>,
    /// 是否启用 IPv6（默认 false：为 false 时使用 ipv4_only，避免慢速 AAAA 查询拖慢首包）
    enable_ipv6: bool,
}

impl ConfigBuilder {
    /// 创建配置生成器，默认端口 mixed=8890, clash_api=9090
    pub fn new(outbounds: Vec<ParsedOutbound>) -> Self {
        Self {
            outbounds,
            mixed_port: 8890,
            clash_api_port: 9090,
            allow_lan: false,
            geosite_cn_path: None,
            geoip_cn_path: None,
            custom_group_rules: Vec::new(),
            region_exclusions: Vec::new(),
            unlock_state: std::collections::HashMap::new(),
            dns_remote_doh: String::new(),
            dns_bootstrap_doh: String::new(),
            dns_bootstrap_backup_doh: String::new(),
            dns_timeout_secs: 5,
            dns_optimistic_cache: true,
            dns_smart_routing_v2: false,
            dns_mode: "fakeip".to_string(),
            auto_group: true,
            enable_ipv6: false,
        }
    }

    /// 设置是否启用 IPv6（为 true 时策略为 prefer_ipv4，为 false 时使用 ipv4_only）
    pub fn with_ipv6(mut self, enable_ipv6: bool) -> Self {
        self.enable_ipv6 = enable_ipv6;
        self
    }

    /// 设置局域网共享模式
    pub fn with_allow_lan(mut self, allow_lan: bool) -> Self {
        self.allow_lan = allow_lan;
        self
    }

    /// 设置 DNS 配置（远端 DoH 地址 / 查询超时秒 / 乐观缓存开关 / 智能分流 v2 开关）
    pub fn with_dns(
        mut self,
        remote_doh: String,
        timeout_secs: u64,
        optimistic: bool,
        smart_v2: bool,
    ) -> Self {
        self.dns_remote_doh = remote_doh;
        self.dns_timeout_secs = timeout_secs;
        self.dns_optimistic_cache = optimistic;
        self.dns_smart_routing_v2 = smart_v2;
        self
    }

    /// 设置 DNS 解析模式："fakeip"（默认）或 "realip"
    pub fn with_dns_mode<S: Into<String>>(mut self, dns_mode: S) -> Self {
        let mode = dns_mode.into();
        if !mode.trim().is_empty() {
            self.dns_mode = mode;
        }
        self
    }

    /// 设置节点域名解析专用直连 DoH（bootstrap；空串回退默认 223.5.5.5）
    pub fn with_bootstrap_doh(mut self, addr: String) -> Self {
        self.dns_bootstrap_doh = addr;
        self
    }

    /// 设置 bootstrap 备用直连 DNS（空串回退默认 udp://114.114.114.114）
    pub fn with_bootstrap_backup_doh(mut self, addr: String) -> Self {
        self.dns_bootstrap_backup_doh = addr;
        self
    }

    /// 设置被手动删除的地区分组 tag 列表，生成时跳过
    pub fn with_region_exclusions(mut self, tags: Vec<String>) -> Self {
        self.region_exclusions = tags;
        self
    }

    /// 是否自动生成地区优选组（{region}-auto）——由调用方逐次传入：
    /// 导入路径用导入弹窗勾选；刷新/切换聚合等非导入路径按现有配置保留
    pub fn with_auto_group(mut self, auto_group: bool) -> Self {
        self.auto_group = auto_group;
        self
    }

    /// 设置自定义分组规则（selector/urltest/balance 类型生成内核真实策略组）
    pub fn with_custom_groups(mut self, rules: Vec<Value>) -> Self {
        self.custom_group_rules = rules;
        self
    }

    /// 设置节点解锁检测状态（unlock 匹配用；来自 stats_db::get_latest_unlock_per_node）
    pub fn with_unlock_state(mut self, state: std::collections::HashMap<String, Value>) -> Self {
        self.unlock_state = state;
        self
    }

    /// 设置混合代理端口和 Clash API 端口（仅当传入值 > 0 时生效）
    pub fn with_ports(mut self, mixed_port: u16, clash_api_port: u16) -> Self {
        if mixed_port > 0 {
            self.mixed_port = mixed_port;
        }
        if clash_api_port > 0 {
            self.clash_api_port = clash_api_port;
        }
        self
    }

    /// 设置本地 rule-set 文件路径（如果文件存在则使用 type:local 引用）
    pub fn with_local_rule_sets(
        mut self,
        geosite_cn: Option<String>,
        geoip_cn: Option<String>,
    ) -> Self {
        self.geosite_cn_path = geosite_cn;
        self.geoip_cn_path = geoip_cn;
        self
    }

    /// 生成完整的 sing-box 1.11+ / 1.13+ / 1.14+ 兼容 config.json
    pub fn build(&self) -> Result<Value, AppError> {
        if self.outbounds.is_empty() {
            return Err(AppError::Config(
                "没有可用节点，无法生成 config.json".to_string(),
            ));
        }

        // ---- 阶段1: 遍历节点，提取 tag 和原始 JSON，按地区分组（过滤公告和伪节点） ----
        // 节点 tag 去重：sing-box 要求 outbound tag 全局唯一，重名节点追加 -2/-3 后缀
        // 保留名冲突：与 direct/block/proxy/auto/balance/{region}-auto 冲突的节点跳过（log::warn）
        const RESERVED_TAGS: &[&str] = &["direct", "block", "proxy", "auto", "balance"];

        let mut valid_node_tags = Vec::new();
        let mut all_node_tags = Vec::new();
        let mut raw_outbounds = Vec::new();
        let mut region_map: HashMap<String, Vec<String>> = HashMap::new();
        let mut seen_tags: std::collections::HashSet<String> = std::collections::HashSet::new();

        for out in &self.outbounds {
            let mut tag = out.tag.clone();
            let lower_tag = tag.to_lowercase();

            // 与保留 tag 冲突的节点跳过（selector/urltest 会引用同名 tag 造成循环）
            if RESERVED_TAGS.contains(&lower_tag.as_str()) || lower_tag.ends_with("-auto") {
                log::warn!("[config] 节点 tag [{}] 与保留名冲突，已跳过该节点", tag);
                continue;
            }

            // 重名节点追加 -2/-3 后缀去重
            if !seen_tags.insert(tag.clone()) {
                let mut suffix = 2u32;
                let mut candidate = format!("{}-{}", tag, suffix);
                while !seen_tags.insert(candidate.clone()) {
                    suffix += 1;
                    candidate = format!("{}-{}", tag, suffix);
                }
                log::warn!(
                    "[config] 节点 tag [{}] 重复，已重命名为 [{}]",
                    tag,
                    candidate
                );
                tag = candidate;
            }

            let mut raw_json = out.raw_json.clone();
            raw_json["tag"] = json!(tag);
            // P0 修复（2026-09-27）+ DNS 短 TTL 缓存加固：
            // 显式绑定 domain_resolver={server: "bootstrap", rewrite_ttl: 20, disable_optimistic_cache: true, timeout: "3s"} 并补齐 connect_timeout="4s"。
            // 既让突发并发拨号命中本地缓存减少 DoH 拥堵，又将瞬时 NXDOMAIN 负缓存与 IP 轮换窗口控制在 20 秒内。
            apply_node_dial_defaults(&mut raw_json, Some(&out.r#type), false);
            // 防御性校验与规范化：确保 outbound server_ports 严格符合 sing-box 规范
            crate::core::parser::sanitize_outbound_server_ports(&mut raw_json, out.server_port);
            all_node_tags.push(tag.clone());
            raw_outbounds.push(raw_json);

            // 过滤伪节点/公告节点，避免污染自动测速策略组
            let is_fake =
                is_announcement_or_fake_node(&out.tag, out.server.as_deref(), out.server_port);
            if !is_fake {
                valid_node_tags.push(tag.clone());
                let region = detect_region(&tag);
                region_map.entry(region).or_default().push(tag.clone());
            }
        }

        if all_node_tags.is_empty() {
            return Err(AppError::Config(
                "所有节点 tag 均与保留名冲突，无法生成 config.json".to_string(),
            ));
        }

        // 如果全部都是伪节点（极端情况），回退使用全部 tag
        let pool_tags = if valid_node_tags.is_empty() {
            all_node_tags.clone()
        } else {
            valid_node_tags.clone()
        };
        let valid_node_tag_set: std::collections::HashSet<String> =
            valid_node_tags.iter().cloned().collect();

        let mut final_outbounds = Vec::new();

        // ---- 阶段2: 构建出站列表 ----

        // 2a. Direct 与 Block 基础出站
        // P0 修复：direct 也显式绑定 domain_resolver=local。移除
        // route.default_domain_resolver 后，任何 server 为域名的出站若无显式解析器
        // 会命中 1.14 的 missing-domain-resolver 弃用开关并直接 FATAL 拒载
        // （实测：ENABLE_DEPRECATED_MISSING_DOMAIN_RESOLVER 未设时启动失败）。
        final_outbounds.push(json!({ "type": "direct", "tag": "direct", "domain_resolver": "local" }));
        final_outbounds.push(json!({ "type": "block", "tag": "block" }));

/// 构造地区分组的标准出站 tag（如 "HK-auto"）
pub fn make_region_group_tag(region: &str) -> String {
    format!("{}-auto", region.trim())
}

        // 2b. Selector "proxy" 主出站
        // region_map 迭代前按 region 名排序，保证生成配置的确定性（HashMap 迭代顺序不稳定）
        // 被手动删除的地区组（settings.region_group_exclusions）在此一次性剔除（大小写不敏感匹配）：
        // proxy 成员、balance 成员、地区组生成本体三处共用过滤后的列表
        let exclusions_set: std::collections::HashSet<String> = self
            .region_exclusions
            .iter()
            .map(|s| s.trim().to_uppercase())
            .collect();
        let mut sorted_regions: Vec<String> = region_map
            .keys()
            .cloned()
            .filter(|r| !exclusions_set.contains(&make_region_group_tag(r).to_uppercase()))
            .collect();
        sorted_regions.sort();
        let mut proxy_group_list = vec!["auto".to_string(), "balance".to_string()];
        // 地区组仅在开启自动分组时生成（关闭时 proxy 成员只剩 auto/balance/节点）
        if self.auto_group {
            for region in &sorted_regions {
                proxy_group_list.push(make_region_group_tag(region));
            }
        }
        // 先放入有效真实节点，再追加其它节点（HashSet O(1) 查询）
        proxy_group_list.extend(pool_tags.clone());
        if !valid_node_tags.is_empty() {
            for tag in &all_node_tags {
                if !valid_node_tag_set.contains(tag) {
                    proxy_group_list.push(tag.clone());
                }
            }
        }

        final_outbounds.push(json!({
            "type": "selector",
            "tag": "proxy",
            "outbounds": proxy_group_list
        }));

        // 2c. 全局 "auto"：selector 而非 urltest（2026-09-28 探测面改造）
        //
        // 改前问题：auto 是含 370 成员的 urltest，每 180s 无条件重测全组。叠加
        // 8 个 urltest 组（地区组 + custom-Gemini可用）后每轮 805 次探测，且所有
        // 组 interval 相等 → 全部在 t=0 同时开火。这些探测经**主实例**出站发出，
        // 与用户流量抢连接资源：实测 singbox.log 338 次
        // `outbound/urltest[auto]: failed to create session: context deadline
        // exceeded`（每次 15.2s，github.com / bing.com 等真实域名）。
        //
        // 改后语义：auto 退化为「被控执行器」——节点延迟由探测面（独立常驻
        // test-core，见 probe 模块）测量，选点由 AutoSelector 经 ClashAPI 下发。
        // 内核不再自己发任何健康检查，auto 每轮探测数归零。
        //
        // 断网暗窗不因此变长：store_selected 已废弃但随 cache_file.enabled 默认
        // 生效，实测 selector 选择跨内核重启保留（切到 C → 重启 → 仍为 C），
        // 所以重启后内核自行恢复上次选择，无需等待首轮探测。
        //
        // `default` 指向首个有效节点：仅在 cache 无记录时兜底。
        let auto_members = pool_tags.clone();
        if !auto_members.is_empty() {
            // interrupt_exist_connections=false：常规优选或收敛切换时保留存量健康
            // 连接（避免打断 Antigravity 等长连接/流式请求），新连接无缝路由至新节点；
            // 仅在故障转移确认原节点失效时，由 AutoSelector / ActiveHealthGuard 通过
            // ClashAPI 定向清理挂在失效节点上的存量连接。
            final_outbounds.push(json!({
                "type": "selector",
                "tag": "auto",
                "outbounds": auto_members,
                "default": pool_tags[0],
                "interrupt_exist_connections": false
            }));
        }

        // 2c-2. "balance" 组：P1 修复（2026-09-27）——由 urltest 改为 selector。
        //
        // 改前问题：balance 与 auto 的 outbounds 成员列表**逐元素完全相同**
        // （同为全量 pool_tags），却是第二个独立 urltest，等于把每轮健康检查
        // 请求数从 805 抬到 1175（+46%，实测），且多出的 370 次探测全部经代理
        // 打向 gstatic，消耗用户带宽与机场配额，换来的优选结果与 auto 一模一样。
        //
        // 改后语义：balance 变为「地区优选聚合器」——成员是各 {region}-auto 组
        // 与全部节点，零探测开销（selector 不发健康检查），default 指向 auto
        // 保持「默认走全局最优」的既有用户体验；用户可在 ClashAPI/前端面板
        // 手动切到任一地区组，实现"锁定某地区自动优选"。
        // 前端 GroupSidebar 对 tag=="balance" 的图标/文案分支不受类型影响。
        let balance_members: Vec<String> = {
            let mut members: Vec<String> = vec!["auto".to_string()];
            if self.auto_group {
                members.extend(sorted_regions.iter().map(|r| make_region_group_tag(r)));
            }
            members.extend(pool_tags);
            members
        };
        final_outbounds.push(json!({
            "type": "selector",
            "tag": "balance",
            "outbounds": balance_members,
            "default": "auto",
            "interrupt_exist_connections": false
        }));

        // 2d. 地区组：selector 而非 urltest（2026-09-28 探测面改造）
        //
        // 与 auto 同理降级：地区组的成员是 auto 成员的子集，保留 urltest 意味着
        // 同一批节点被重复探测（实测地区组 75 次 + auto 370 次，另有 OTHER 组
        // 295 次几乎等于全量）。降级后所有组都只读节点表，探测总量与组数解耦。
        // 选点仍由 AutoSelector 驱动（tag 形如 `US-auto`），语义对用户不变：
        // 「锁定某地区，自动选该地区最快的」。
        //
        // auto_group=false（用户在设置里取消「自动按地区分类」）时整段跳过：
        // 不生成地区组，proxy/balance 也不引用它们。
        if self.auto_group {
            for region in &sorted_regions {
                let region_tag = make_region_group_tag(region);
                let members = region_map[region].clone();
                if members.is_empty() {
                    continue;
                }
                final_outbounds.push(json!({
                    "type": "selector",
                    "tag": region_tag,
                    "outbounds": members.clone(),
                    "default": members[0],
                    "interrupt_exist_connections": false
                }));
            }
        }

        // 2e. 节点具体出站
        final_outbounds.extend(raw_outbounds);

        // 2d-2. 自定义分组（settings.custom_group_rules，前端「自定义区域管理」维护）：
        // 与增量重建复用同一套 sync_custom_groups_in_outbounds 逻辑，确保两路径语义完全一致。
        sync_custom_groups_in_outbounds(
            &mut final_outbounds,
            &self.custom_group_rules,
            &self.unlock_state,
        );

        // ---- 阶段3: 构建 DNS 规则 ----
        let mut server_domains = Vec::new();
        for out in &self.outbounds {
            if let Some(server) = out.raw_json.get("server").and_then(|s| s.as_str()) {
                if server.parse::<std::net::IpAddr>().is_err() && !server.is_empty() {
                    server_domains.push(server.to_string());
                }
            }
        }
        server_domains.sort();
        server_domains.dedup();

        // ---- 阶段4: 组装路由 ----
        // 检查本地 rule-set 文件是否存在（以 Path::exists() 实际检查为准）
        // DNS 分流与 route 规则统一使用同一组 has_geosite/has_geoip 布尔值，
        // 避免 DNS 引用 geosite-cn 而 route 未注册该 rule-set 的不一致门控
        let has_geosite = self
            .geosite_cn_path
            .as_ref()
            .map(|p| std::path::Path::new(p).exists())
            .unwrap_or(false);
        let has_geoip = self
            .geoip_cn_path
            .as_ref()
            .map(|p| std::path::Path::new(p).exists())
            .unwrap_or(false);

        // dns.rules 与 rebuild_config_from_settings 共用 build_dns_rules_with_custom（防两路径漂移）
        let is_fake_ip = self.dns_mode.trim().to_lowercase() != "realip";
        let custom_rules = crate::commands::routing::load_custom_rules_internal();
        let dns_rules = build_dns_rules_with_custom(
            &server_domains,
            has_geosite,
            has_geoip,
            self.dns_smart_routing_v2,
            is_fake_ip,
            &custom_rules,
        );

        let mut rule_set_config = Vec::new();
        // geosite 与 geoip 各自独立注册（与 build_full_route_rules 的独立布尔语义对齐）。
        // M3-1 remote 化：type:local → remote + initial_path——
        //   - 应用层首启拉取 .srs 缓存（download_rule_set），内核启动经 initial_path
        //     直接加载本地（断网冷启动不阻塞，实测 0.01s 起）
        //   - 之后内核按 url 后台自动更新（规则集变更无应用层干预），
        //     http_client.detour=proxy：规则源（jsdelivr/GitHub raw）直连常不可达，
        //     经代理下载保证可达；缓存文件为内核回写与 initial_path 共用同一份
        //   - download_detour 为 1.14 deprecated 字段（1.16 移除，实测有警告），用 http_client 新语义
        let mk_remote_rule_set = |tag: &str, path: &str| {
            json!({
                "tag": tag,
                "type": "remote",
                "format": "binary",
                "url": if tag == "geosite-cn" {
                    RULE_SET_URL_GEOSITE_CN
                } else {
                    RULE_SET_URL_GEOIP_CN
                },
                "initial_path": path,
                "update_interval": "24h",
                "http_client": { "detour": "proxy" }
            })
        };
        if has_geosite {
            rule_set_config.push(mk_remote_rule_set(
                "geosite-cn",
                self.geosite_cn_path.as_ref().unwrap(),
            ));
        }
        if has_geoip {
            rule_set_config.push(mk_remote_rule_set(
                "geoip-cn",
                self.geoip_cn_path.as_ref().unwrap(),
            ));
        }
        let (custom_rs_defs, _) = collect_available_custom_rule_sets(&crate::get_config_dir(), true);
        rule_set_config.extend(custom_rs_defs);
        if !has_geosite && !has_geoip {
            log::warn!("[config] geosite-cn.srs / geoip-cn.srs 本地文件均不存在，跳过国内直连规则，所有流量走代理");
        }

        let valid_outbound_tags: std::collections::HashSet<String> = final_outbounds
            .iter()
            .filter_map(|outbound| outbound.get("tag").and_then(|tag| tag.as_str()))
            .map(str::to_string)
            .collect();
        let route_rules =
            build_full_route_rules_filtered(has_geosite, has_geoip, Some(&valid_outbound_tags));

        let route = if rule_set_config.is_empty() {
            json!({
                "rules": route_rules,
                "final": "proxy",
                "auto_detect_interface": true,
                // P1 修复：应用级流量统计依赖 ClashAPI connections 的
                // metadata.processPath，而内核仅在 needFindProcess 为真时才做进程
                // 搜索（route/router.go: needFindProcess = hasRule(isProcessRule)
                // || options.FindProcess）。App-Matrix 为空时无 process 规则 →
                // 进程搜索器不创建 → processPath 恒为空串（实测确认），
                // traffic_monitor 会把所有连接记成 Unknown。
                // 显式开启后内核为无进程规则的连接也填充 processPath。
                // 代价：每连接一次进程查询，内核侧有 200ms LRU 缓存
                // （route/process_cache.go processCache.SetLifetime）。
                "find_process": true
            })
        } else {
            json!({
                "rule_set": rule_set_config,
                "rules": route_rules,
                "final": "proxy",
                "auto_detect_interface": true,
                // 见上方无 rule_set 分支的说明
                "find_process": true
            })
        };

        // 组装 dns.servers（remote 经共享 helper：域名形态自动补 domain_resolver，
        // URL 形态自动剥离——docs/dns/server/https.md:47 域名 server 缺
        // domain_resolver 时内核拒载；与 rebuild_config_from_settings 共用防漂移）
        let mut dns_servers = Vec::new();
        dns_servers.push(canonical_remote_doh_server_value(&self.dns_remote_doh, Some("proxy")));
        if is_fake_ip {
            // sing-box 1.14 规范的 Fake-IP DNS 服务器配置（仅分配标准 IPv4 Fake-IP 池）
            // 避免因客户端未对方括号转义的 IPv6 地址走 HTTP 代理导致 parse 失败与 missing fakeip
            dns_servers.push(json!({
                "tag": "fakeip",
                "type": "fakeip",
                "inet4_range": "198.18.0.0/15"
            }));
        }
        dns_servers.push(canonical_bootstrap_server(&self.dns_bootstrap_doh));
        dns_servers.push(canonical_bootstrap_backup_server(
            &self.dns_bootstrap_backup_doh,
        ));
        dns_servers.push(canonical_local_dns_server(false));

        // ---- 阶段5: 组装最终 JSON ----
        let config = json!({
            // $schema 注入（plan-Q A.4-3）：内核忽略此字段，用户把 config.json
            // 拿到 VS Code 等兼容编辑器可自动获得字段补全与校验
            "$schema": "https://sing-box.sagernet.org/schema.json",
            "log": {
                // P1 修复：见 generate_minimal_config 同名注释（370 节点下
                // info 级逐连接日志导致 1.7MB/天 + 每行一次文件开关系统调用）。
                "level": "warn",
                "timestamp": true
            },
            "dns": {
                "servers": dns_servers,
                "rules": dns_rules,
                // sing-box 规范与内核强校验：default server 严禁为 fakeip（changelog: default server can no longer be fakeip）
                // 待代理域名由 dns.rules 尾部规则 route 到 fakeip，此处 final 保持为真实 remote DoH 承担内部兜底
                "final": "remote",
                "strategy": if self.enable_ipv6 { "prefer_ipv4" } else { "ipv4_only" },
                // P2 优化：DNS LRU 容量。内核默认取 max(cache_capacity, 1024)
                // （dns/client.go NewClient），1024 条在 370 节点 + 日常浏览
                // 场景下容易触顶重解析。4096 足以覆盖一个高频使用会话。
                "cache_capacity": 4096,
                // 1.14.0：乐观缓存（过期立即返回+后台刷新）与查询超时（快速失败）
                "optimistic": self.dns_optimistic_cache,
                "timeout": format!("{}s", self.dns_timeout_secs.max(1))
            },
            "inbounds": [
                {
                    "type": "mixed",
                    "tag": "mixed-in",
                    "listen": if self.allow_lan { "0.0.0.0" } else { "127.0.0.1" },
                    "listen_port": self.mixed_port,
                    // P2 优化：TCP Fast Open（shared/listen.md tcp_fast_open）。
                    // 代理入口是本机应用 → 内核的高频短连接路径（浏览器并发建连），
                    // TFO 可省掉一个 RTT 的握手延迟。
                    "tcp_fast_open": true
                    // 注意：严禁在此添加 sniff/sniff_override_destination ——
                    // 这两个入站字段在 sing-box 1.13 已移除，1.14 直接拒载整份配置；
                    // 嗅探由 route.rules 首条 {"action":"sniff"} 承担
                }
            ],
            "outbounds": final_outbounds,
            "route": route,
            "experimental": {
                "clash_api": {
                    "external_controller": format!("127.0.0.1:{}", self.clash_api_port),
                    "secret": super::clash_api::get_clash_api_secret()
                },
                "cache_file": {
                    "enabled": true,
                    // DNS 缓存与 Fake-IP 双向映射持久化（experimental/cache-file.md）
                    // 避免内核重启/热重载后丢失映射表，导致客户端系统 DNS 缓存中未过期的 Fake-IP 寻址失效
                    "store_fakeip": true,
                    "store_dns": true,
                    "path": crate::get_data_root().join("cache.db").to_string_lossy().to_string()
                }
            }
        });

        Ok(config)
    }
}

/// 将存量配置中的 `auto` selector 出站同步为 `interrupt_exist_connections: false`
///
/// 供 `rebuild_config_from_settings` 在修补既有 `config.json` 时调用，确保无需
/// 重新导入订阅即可关闭常规优选对存量健康长连接的全局中断；返回值表示是否发生改动。
pub fn patch_auto_selector_interrupt_setting(outbounds: &mut [Value]) -> bool {
    let mut modified = false;
    for out in outbounds.iter_mut() {
        let is_auto_selector = out.get("tag").and_then(|t| t.as_str()) == Some("auto")
            && out.get("type").and_then(|t| t.as_str()) == Some("selector");
        if !is_auto_selector {
            continue;
        }
        if out.get("interrupt_exist_connections").and_then(|v| v.as_bool()) != Some(false) {
            if let Some(obj) = out.as_object_mut() {
                obj.insert("interrupt_exist_connections".to_string(), json!(false));
                modified = true;
            }
        }
    }
    modified
}

/// 节点出站标准 `domain_resolver`：单 server 约束下采用 20s 短 TTL 缓存 + 禁用乐观缓存 + 3s 单次解析超时
pub fn canonical_node_domain_resolver() -> Value {
    json!({
        "server": "bootstrap",
        "rewrite_ttl": DEFAULT_NODE_RESOLVER_REWRITE_TTL,
        "disable_optimistic_cache": true,
        "timeout": DEFAULT_NODE_RESOLVER_TIMEOUT
    })
}

/// 判断出站类型是否属于实体代理节点（非策略组 / direct / block / dns）
pub fn is_proxy_node_outbound_type(otype: &str) -> bool {
    !otype.is_empty()
        && !matches!(
            otype,
            "selector" | "urltest" | "direct" | "block" | "dns" | "dns-out"
        )
}

/// 为实体代理节点补齐或升级 `domain_resolver` 与 `connect_timeout` 默认值
///
/// - `preserve_explicit_resolver == true` 时保留订阅自带的非 `bootstrap` 解析器；
///   若缺失、仍为旧版纯字符串 `"bootstrap"` 或旧版 `bootstrap` 配置对象，升级为 `canonical_node_domain_resolver()`。
/// - 除 legacy `wireguard` 外，若缺失或为空 `connect_timeout`，统一写入 `"4s"`。
pub fn apply_node_dial_defaults(
    raw: &mut Value,
    fallback_type: Option<&str>,
    preserve_explicit_resolver: bool,
) -> bool {
    let otype = raw
        .get("type")
        .and_then(|t| t.as_str())
        .filter(|s| !s.is_empty())
        .or(fallback_type)
        .unwrap_or("")
        .to_string();
    if !is_proxy_node_outbound_type(&otype) {
        return false;
    }

    let Some(obj) = raw.as_object_mut() else {
        return false;
    };
    let mut modified = false;
    let desired_resolver = canonical_node_domain_resolver();

    let should_write_resolver = match obj.get("domain_resolver") {
        None => true,
        Some(Value::String(s)) => !preserve_explicit_resolver || s == "bootstrap",
        Some(Value::Object(map)) => {
            !preserve_explicit_resolver
                || map.get("server").and_then(|v| v.as_str()) == Some("bootstrap")
        }
        Some(_) => !preserve_explicit_resolver,
    };
    if should_write_resolver && obj.get("domain_resolver") != Some(&desired_resolver) {
        obj.insert("domain_resolver".to_string(), desired_resolver);
        modified = true;
    }

    if otype != "wireguard" {
        let missing_timeout = obj
            .get("connect_timeout")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().is_empty())
            .unwrap_or(true);
        if missing_timeout {
            obj.insert(
                "connect_timeout".to_string(),
                Value::String(DEFAULT_NODE_CONNECT_TIMEOUT.to_string()),
            );
            modified = true;
        }
    }

    // Hysteria2 QUIC 稳定性默认调优：
    // 1. 未指定带宽上限（走 BBR）且未显式指定 bbr_profile 时默认 conservative，减轻 UDP 突发 QoS；
    // 2. 默认 keep_alive_period="10s" 维持 CGNAT/家用路由器 UDP 映射，防止静默假死；
    // 3. 默认 disable_path_mtu_discovery=true 避免宽带丢弃 ICMP 分片包引发 QUIC 大包黑洞。
    if otype == "hysteria2" {
        let has_rate_limit = obj.contains_key("up_mbps") || obj.contains_key("down_mbps");
        let missing_bbr_profile = obj
            .get("bbr_profile")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().is_empty())
            .unwrap_or(true);
        if !has_rate_limit && missing_bbr_profile {
            obj.insert(
                "bbr_profile".to_string(),
                Value::String("conservative".to_string()),
            );
            modified = true;
        }
        let missing_keep_alive = obj
            .get("keep_alive_period")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().is_empty())
            .unwrap_or(true);
        if missing_keep_alive {
            obj.insert(
                "keep_alive_period".to_string(),
                Value::String("10s".to_string()),
            );
            modified = true;
        }
        if !obj.contains_key("disable_path_mtu_discovery") {
            obj.insert("disable_path_mtu_discovery".to_string(), Value::Bool(true));
            modified = true;
        }
    }

    modified
}

/// 从 `stats_db` 读取各节点最近一次解锁检测映射（供 `ConfigBuilder` 与增量同步共用）
pub fn load_unlock_state_map() -> HashMap<String, Value> {
    crate::core::stats_db::get_latest_unlock_per_node()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| {
            r.services
                .as_object()
                .map(|m| (r.node_tag, Value::Object(m.clone())))
        })
        .collect()
}

fn is_generated_custom_group_outbound(out: &Value) -> bool {
    out.get("type").and_then(|t| t.as_str()) == Some("selector")
        && out
            .get("tag")
            .and_then(|t| t.as_str())
            .is_some_and(|t| t.starts_with("custom-"))
}

fn extract_lowercase_string_array(val: Option<&Value>) -> Vec<String> {
    val.and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str())
                .map(|s| s.to_lowercase())
                .collect()
        })
        .unwrap_or_default()
}

fn extract_unique_string_array(val: Option<&Value>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = val.and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                let s = s.to_string();
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        }
    }
    out
}

fn resolve_rule_match_types(rule: &Value) -> Vec<String> {
    let multi = extract_unique_string_array(rule.get("match_types"));
    if !multi.is_empty() {
        return multi;
    }
    let single = rule
        .get("match_type")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("keyword");
    vec![single.to_string()]
}

/// 判断自定义分组规则是否包含 unlock 匹配方式（兼容单选 match_type 与多选 match_types）
pub fn rule_has_unlock_match(rule: &Value) -> bool {
    resolve_rule_match_types(rule)
        .iter()
        .any(|t| t == "unlock")
}

struct CompiledCustomMatcher<'a> {
    match_types: Vec<String>,
    match_logic: &'a str,
    keywords: Vec<String>,
    protocols: Vec<String>,
    compiled_regex: Option<regex::Regex>,
    unlock_services: Vec<String>,
    unlock_statuses: Vec<String>,
    unlock_service_mode: &'a str,
}

impl<'a> CompiledCustomMatcher<'a> {
    fn from_rule(rule: &'a Value) -> Self {
        let match_types = resolve_rule_match_types(rule);
        let match_logic = rule
            .get("match_logic")
            .and_then(|v| v.as_str())
            .unwrap_or("all");
        let compiled_regex = if match_types.iter().any(|t| t == "regex") {
            rule.get("pattern")
                .and_then(|v| v.as_str())
                .and_then(|p| regex::Regex::new(p).ok())
        } else {
            None
        };
        let keywords = extract_lowercase_string_array(rule.get("keywords"));
        let protocols = extract_lowercase_string_array(rule.get("protocols"));

        let unlock_obj = rule.get("unlock");
        let mut unlock_services =
            extract_unique_string_array(unlock_obj.and_then(|u| u.get("services")));
        if unlock_services.is_empty() {
            if let Some(s) = unlock_obj
                .and_then(|u| u.get("service"))
                .and_then(|s| s.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                unlock_services.push(s.to_string());
            }
        }
        let mut unlock_statuses =
            extract_unique_string_array(unlock_obj.and_then(|u| u.get("statuses")));
        if unlock_statuses.is_empty() {
            if let Some(s) = unlock_obj
                .and_then(|u| u.get("status"))
                .and_then(|s| s.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                unlock_statuses.push(s.to_string());
            }
        }
        let unlock_service_mode = unlock_obj
            .and_then(|u| u.get("service_mode"))
            .and_then(|s| s.as_str())
            .unwrap_or("all");

        Self {
            match_types,
            match_logic,
            keywords,
            protocols,
            compiled_regex,
            unlock_services,
            unlock_statuses,
            unlock_service_mode,
        }
    }

    fn matches_single(
        &self,
        mtype: &str,
        tag: &str,
        protocol_lower: &str,
        unlock_state: &HashMap<String, Value>,
    ) -> bool {
        match mtype {
            "keyword" => {
                if self.keywords.is_empty() {
                    return false;
                }
                let tag_lower = tag.to_lowercase();
                self.keywords.iter().any(|kw| tag_lower.contains(kw))
            }
            "regex" => self
                .compiled_regex
                .as_ref()
                .is_some_and(|re| re.is_match(tag)),
            "protocol" => {
                !self.protocols.is_empty() && self.protocols.iter().any(|p| p == protocol_lower)
            }
            "unlock" => {
                if self.unlock_services.is_empty() || self.unlock_statuses.is_empty() {
                    return false;
                }
                let Some(node_unlock) = unlock_state.get(tag) else {
                    return false;
                };
                let check_svc = |svc: &String| {
                    node_unlock
                        .get(svc.as_str())
                        .and_then(|v| v.as_str())
                        .is_some_and(|st| self.unlock_statuses.iter().any(|expect| expect == st))
                };
                if self.unlock_service_mode == "any" {
                    self.unlock_services.iter().any(check_svc)
                } else {
                    self.unlock_services.iter().all(check_svc)
                }
            }
            _ => false,
        }
    }

    fn matches(&self, tag: &str, protocol_lower: &str, unlock_state: &HashMap<String, Value>) -> bool {
        if self.match_types.is_empty() {
            return false;
        }
        if self.match_logic == "any" {
            self.match_types
                .iter()
                .any(|t| self.matches_single(t, tag, protocol_lower, unlock_state))
        } else {
            self.match_types
                .iter()
                .all(|t| self.matches_single(t, tag, protocol_lower, unlock_state))
        }
    }
}

/// 将 `custom_group_rules` + `unlock_state` 全量同步到 `outbounds`（支持新增、成员刷新、清理失效组并维护 `proxy` 引用）
///
/// 全量构建（`ConfigBuilder::build`）与增量设置/解锁同步（`rebuild_config_from_settings`）共用此函数，
/// 避免两处维护不同的规则匹配或 `proxy.outbounds` 拼接逻辑；返回值表示是否发生实际修改。
pub fn sync_custom_groups_in_outbounds(
    outbounds: &mut Vec<Value>,
    rules: &[Value],
    unlock_state: &HashMap<String, Value>,
) -> bool {
    let old_defaults: HashMap<String, String> = outbounds
        .iter()
        .filter(|o| is_generated_custom_group_outbound(o))
        .filter_map(|o| {
            let tag = o.get("tag").and_then(|t| t.as_str())?;
            let def = o.get("default").and_then(|d| d.as_str())?;
            Some((tag.to_string(), def.to_string()))
        })
        .collect();

    let old_custom_tags: std::collections::HashSet<String> = outbounds
        .iter()
        .filter(|o| is_generated_custom_group_outbound(o))
        .filter_map(|o| o.get("tag").and_then(|t| t.as_str()).map(String::from))
        .collect();

    let existing_custom_objs: Vec<Value> = outbounds
        .iter()
        .filter(|o| is_generated_custom_group_outbound(o))
        .cloned()
        .collect();

    let real_nodes: Vec<(String, String)> = outbounds
        .iter()
        .filter_map(|o| {
            let otype = o.get("type").and_then(|t| t.as_str())?;
            if !is_proxy_node_outbound_type(otype) {
                return None;
            }
            let tag = o.get("tag").and_then(|t| t.as_str())?;
            Some((tag.to_string(), otype.to_lowercase()))
        })
        .collect();

    let non_custom_tags: std::collections::HashSet<String> = outbounds
        .iter()
        .filter(|o| !is_generated_custom_group_outbound(o))
        .filter_map(|o| o.get("tag").and_then(|t| t.as_str()).map(String::from))
        .collect();

    let mut desired_custom_objs: Vec<Value> = Vec::new();
    let mut desired_custom_tags: Vec<String> = Vec::new();
    let mut seen_custom_tags: std::collections::HashSet<String> = std::collections::HashSet::new();

    for rule in rules {
        let enabled = rule
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let name = rule
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let group_type = rule
            .get("group_type")
            .and_then(|v| v.as_str())
            .unwrap_or("virtual");
        if !enabled || name.is_empty() || !matches!(group_type, "selector" | "urltest" | "balance")
        {
            continue;
        }

        let matcher = CompiledCustomMatcher::from_rule(rule);
        let member_tags: Vec<String> = real_nodes
            .iter()
            .filter(|(tag, otype)| matcher.matches(tag, otype, unlock_state))
            .map(|(tag, _)| tag.clone())
            .collect();
        if member_tags.is_empty() {
            log::warn!("[config] 自定义分组 [{}] 无匹配节点，跳过生成", name);
            continue;
        }

        let group_tag = format!("custom-{}", name);
        if non_custom_tags.contains(&group_tag) || !seen_custom_tags.insert(group_tag.clone()) {
            log::warn!(
                "[config] 自定义分组 tag [{}] 与既有出站冲突，跳过生成",
                group_tag
            );
            continue;
        }

        // 若旧默认选中节点仍在新成员列表内则保留，避免无关刷新重置选中状态
        let default_tag = old_defaults
            .get(&group_tag)
            .filter(|d| member_tags.iter().any(|m| m == *d))
            .cloned()
            .unwrap_or_else(|| member_tags[0].clone());

        // 三种类型统一降级为 selector：组成员本就取自 auto 池，「组内自动选最快」由 AutoSelector 驱动
        desired_custom_objs.push(json!({
            "type": "selector",
            "tag": group_tag,
            "outbounds": member_tags,
            "default": default_tag,
            "interrupt_exist_connections": false
        }));
        desired_custom_tags.push(group_tag);
    }

    let mut modified = false;
    if existing_custom_objs != desired_custom_objs {
        outbounds.retain(|o| !is_generated_custom_group_outbound(o));
        if !desired_custom_objs.is_empty() {
            let insert_idx = outbounds
                .iter()
                .position(|o| {
                    o.get("type")
                        .and_then(|t| t.as_str())
                        .is_some_and(is_proxy_node_outbound_type)
                })
                .unwrap_or(outbounds.len());
            outbounds.splice(insert_idx..insert_idx, desired_custom_objs);
        }
        modified = true;
    }

    // 同步 proxy 主组中的自定义组引用，并确保 custom-* 排在实体节点之前
    let policy_tags: std::collections::HashSet<String> = outbounds
        .iter()
        .filter(|o| {
            matches!(
                o.get("type").and_then(|t| t.as_str()),
                Some("selector") | Some("urltest")
            )
        })
        .filter_map(|o| o.get("tag").and_then(|t| t.as_str()).map(String::from))
        .collect();
    let all_valid_tags: std::collections::HashSet<String> = outbounds
        .iter()
        .filter_map(|o| o.get("tag").and_then(|t| t.as_str()).map(String::from))
        .collect();
    let desired_tag_set: std::collections::HashSet<&str> =
        desired_custom_tags.iter().map(|s| s.as_str()).collect();

    if let Some(proxy_obj) = outbounds
        .iter_mut()
        .find(|o| o.get("tag").and_then(|t| t.as_str()) == Some("proxy"))
    {
        if let Some(arr) = proxy_obj.get_mut("outbounds").and_then(|o| o.as_array_mut()) {
            let mut target_arr: Vec<Value> = arr
                .iter()
                .filter(|v| {
                    let tag = v.as_str().unwrap_or_default();
                    !old_custom_tags.contains(tag)
                        && !desired_tag_set.contains(tag)
                        && !(tag.starts_with("custom-") && !non_custom_tags.contains(tag))
                })
                .cloned()
                .collect();
            if !desired_custom_tags.is_empty() {
                let at = target_arr
                    .iter()
                    .position(|t| !policy_tags.contains(t.as_str().unwrap_or_default()))
                    .unwrap_or(target_arr.len());
                target_arr.splice(
                    at..at,
                    desired_custom_tags
                        .iter()
                        .map(|t| Value::String(t.clone())),
                );
            }
            if *arr != target_arr {
                *arr = target_arr;
                modified = true;
            }
        }

        // 若 proxy.default 指向已删除/失效的 custom-* 组，回退到首项（如 auto）防内核校错
        let default_invalid = proxy_obj
            .get("default")
            .and_then(|v| v.as_str())
            .is_some_and(|d| !all_valid_tags.contains(d));
        if default_invalid {
            if let Some(first_valid) = proxy_obj
                .get("outbounds")
                .and_then(|o| o.as_array())
                .and_then(|a| a.first())
                .cloned()
            {
                proxy_obj["default"] = first_valid;
                modified = true;
            }
        }
    }

    modified
}

/// 国旗 emoji → 地区码
///
/// 数据驱动：实测 372 节点订阅横跨 32 个国家/地区，若只认 6 个
/// （旧实现仅 HK/JP/US/TW/SG/KR），其余 295 个节点全落进 OTHER——
/// 占比 80% 的「其他」组既无地理意义，也让按地区分治失效。
///
/// 顺序即优先级：先中文关键词（部分机场用 🇨🇳 前缀标注港台，如
/// `🇨🇳 香港-极速-anytls-001`），再国旗，最后英文缩写。
const FLAG_REGION: &[(&str, &str)] = &[
    ("🇭🇰", "HK"), ("🇯🇵", "JP"), ("🇺🇸", "US"), ("🇹🇼", "TW"),
    ("🇸🇬", "SG"), ("🇰🇷", "KR"),
    ("🇨🇳", "CN"), ("🇬🇧", "GB"), ("🇩🇪", "DE"), ("🇫🇷", "FR"),
    ("🇨🇦", "CA"), ("🇦🇺", "AU"), ("🇷🇺", "RU"), ("🇮🇳", "IN"),
    ("🇧🇷", "BR"), ("🇳🇱", "NL"), ("🇹🇷", "TR"), ("🇸🇪", "SE"),
    ("🇨🇭", "CH"), ("🇩🇰", "DK"), ("🇳🇴", "NO"), ("🇵🇱", "PL"),
    ("🇺🇦", "UA"), ("🇻🇳", "VN"), ("🇹🇭", "TH"), ("🇮🇩", "ID"),
    ("🇵🇭", "PH"), ("🇲🇾", "MY"), ("🇻🇭", "VN"), ("🇦🇷", "AR"),
    ("🇨🇱", "CL"), ("🇿🇦", "ZA"), ("🇦🇪", "AE"), ("🇮🇱", "IL"),
    ("🇹🇷", "TR"), ("🇰🇿", "KZ"), ("🇺🇿", "UZ"), ("🇦🇿", "AZ"),
    ("🇬🇪", "GE"), ("🇲🇩", "MD"), ("🇷🇴", "RO"), ("🇧🇬", "BG"),
    ("🇬🇷", "GR"), ("🇵🇹", "PT"), ("🇨🇿", "CZ"), ("🇭🇺", "HU"),
    ("🇷🇸", "RS"), ("🇸🇰", "SK"), ("🇸🇮", "SI"), ("🇭🇷", "HR"),
    ("🇪🇪", "EE"), ("🇱🇹", "LT"), ("🇱🇻", "LV"), ("🇧🇪", "BE"),
    ("🇦🇹", "AT"), ("🇮🇹", "IT"), ("🇪🇸", "ES"), ("🇵🇹", "PT"),
    ("🇨🇭", "CH"), ("🇲🇽", "MX"), ("🇨🇴", "CO"), ("🇵🇪", "PE"),
    ("🇮🇶", "IQ"), ("🇪🇬", "EG"), ("🇳🇬", "NG"), ("🇰🇪", "KE"),
    ("🇲🇦", "MA"), ("🇹🇳", "TN"), ("🇳🇬", "NG"), ("🇹🇬", "TG"),
    ("🇲🇰", "MK"), ("🇦🇱", "AL"), ("🇲🇩", "MD"), ("🇲🇽", "MX"),
];

/// 中文关键词 → 地区码
///
/// 必须排在国旗之前：本项目实测订阅用 🇨🇳 前缀标注港台节点
/// （`🇨🇳 香港-极速-anytls-001` / `🇨🇳 台湾-住宅家宽-anytls-001`），
/// 若国旗优先会把 20 个港台节点误判为 CN。
const CN_KEYWORD_REGION: &[(&str, &str)] = &[
    ("香港", "HK"), ("日本", "JP"), ("美国", "US"), ("美國", "US"),
    ("台湾", "TW"), ("臺灣", "TW"), ("台灣", "TW"), ("新加坡", "SG"),
    ("韩国", "KR"), ("韓國", "KR"), ("英国", "GB"), ("英國", "GB"),
    ("德国", "DE"), ("法国", "FR"), ("加拿大", "CA"), ("澳洲", "AU"),
    ("澳大利亚", "AU"), ("俄罗斯", "RU"), ("印度", "IN"), ("巴西", "BR"),
    ("荷兰", "NL"), ("土耳其", "TR"), ("瑞典", "SE"), ("瑞士", "CH"),
    ("丹麦", "DK"), ("挪威", "NO"), ("波兰", "PL"), ("乌克兰", "UA"),
    ("越南", "VN"), ("泰国", "TH"), ("印尼", "ID"), ("菲律宾", "PH"),
    ("马来西亚", "MY"), ("阿根廷", "AR"), ("智利", "CL"), ("南非", "ZA"),
    ("阿联酋", "AE"), ("以色列", "IL"), ("哈萨克斯坦", "KZ"),
    ("乌兹别克斯坦", "UZ"), ("阿塞拜疆", "AZ"), ("格鲁吉亚", "GE"),
    ("摩尔多瓦", "MD"), ("罗马尼亚", "RO"), ("保加利亚", "BG"),
    ("希腊", "GR"), ("葡萄牙", "PT"), ("捷克", "CZ"), ("匈牙利", "HU"),
    ("塞尔维亚", "RS"), ("斯洛伐克", "SK"), ("斯洛文尼亚", "SI"),
    ("克罗地亚", "HR"), ("爱沙尼亚", "EE"), ("立陶宛", "LT"),
    ("拉脱维亚", "LV"), ("比利时", "BE"), ("奥地利", "AT"), ("意大利", "IT"),
    ("西班牙", "ES"), ("墨西哥", "MX"), ("哥伦比亚", "CO"), ("秘鲁", "PE"),
    ("伊拉克", "IQ"), ("埃及", "EG"), ("尼日利亚", "NG"), ("肯尼亚", "KE"),
    ("摩洛哥", "MA"), ("突尼斯", "TN"), ("多哥", "TG"), ("北马其顿", "MK"),
    ("阿尔巴尼亚", "AL"), ("中国大陆", "CN"), ("中国", "CN"),
];

/// 英文缩写 → 地区码（按 token 精确匹配，避免 "us" 误匹配 "Russia"）
const EN_TOKEN_REGION: &[(&str, &str)] = &[
    ("hk", "HK"), ("hongkong", "HK"), ("hong", "HK"),
    ("jp", "JP"), ("japan", "JP"), ("tokyo", "JP"), ("osaka", "JP"),
    ("us", "US"), ("usa", "US"), ("united", "US"), ("america", "US"),
    ("tw", "TW"), ("taiwan", "TW"),
    ("sg", "SG"), ("singapore", "SG"),
    ("kr", "KR"), ("korea", "KR"), ("seoul", "KR"),
    ("gb", "GB"), ("uk", "GB"), ("britain", "GB"), ("london", "GB"),
    ("de", "DE"), ("germany", "DE"), ("fr", "FR"), ("france", "FR"),
    ("ca", "CA"), ("canada", "CA"), ("au", "AU"), ("australia", "AU"),
    ("ru", "RU"), ("russia", "RU"), ("in", "IN"), ("india", "IN"),
    ("br", "BR"), ("brazil", "BR"), ("nl", "NL"), ("netherlands", "NL"),
    ("tr", "TR"), ("turkey", "TR"), ("se", "SE"), ("sweden", "SE"),
    ("ch", "CH"), ("switzerland", "CH"), ("dk", "DK"), ("denmark", "DK"),
    ("no", "NO"), ("norway", "NO"), ("pl", "PL"), ("poland", "PL"),
    ("ua", "UA"), ("ukraine", "UA"), ("vn", "VN"), ("vietnam", "VN"),
    ("th", "TH"), ("thailand", "TH"), ("id", "ID"), ("indonesia", "ID"),
    ("ph", "PH"), ("philippines", "PH"), ("my", "MY"), ("malaysia", "MY"),
    ("ar", "AR"), ("argentina", "AR"), ("cl", "CL"), ("chile", "CL"),
    ("za", "ZA"), ("ae", "AE"), ("il", "IL"), ("kz", "KZ"),
    ("uz", "UZ"), ("az", "AZ"), ("ge", "GE"), ("md", "MD"),
    ("ro", "RO"), ("bg", "BG"), ("gr", "GR"), ("pt", "PT"),
    ("cz", "CZ"), ("hu", "HU"), ("rs", "RS"), ("sk", "SK"),
    ("si", "SI"), ("hr", "HR"), ("ee", "EE"), ("lt", "LT"),
    ("lv", "LV"), ("be", "BE"), ("at", "AT"), ("it", "IT"),
    ("es", "ES"), ("mx", "MX"), ("co", "CO"), ("pe", "PE"),
    ("iq", "IQ"), ("eg", "EG"), ("ng", "NG"), ("ke", "KE"),
    ("ma", "MA"), ("tn", "TN"), ("tg", "TG"), ("mk", "MK"),
    ("al", "AL"), ("cn", "CN"), ("china", "CN"),
];

/// 识别节点 tag 属于哪个地区
///
/// 三级匹配，顺序即优先级：
/// 1. 中文关键词（最精确；且能纠正本订阅用 🇨🇳 标注港台的非常规前缀）
/// 2. 国旗 emoji（覆盖实测 32 国）
/// 3. 英文缩写（token 精确匹配）
///
/// 都未命中才落 OTHER——实测修复后 OTHER 从 295 降至个位数。
fn detect_region(tag: &str) -> String {
    let lower = tag.to_lowercase();

    for (kw, region) in CN_KEYWORD_REGION {
        if tag.contains(*kw) {
            return region.to_string();
        }
    }
    for (flag, region) in FLAG_REGION {
        if tag.contains(*flag) {
            return region.to_string();
        }
    }
    let tokens = tokenize_tag(&lower);
    for t in &tokens {
        if let Some((_, region)) = EN_TOKEN_REGION.iter().find(|(k, _)| k == t) {
            return region.to_string();
        }
    }
    "OTHER".to_string()
}

fn tokenize_tag(s: &str) -> Vec<&str> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect()
}

/// 构造 canonical 直连 DNS 服务器（节点域名解析主备共用；承载按 scheme 缺省 https）。
/// 空/非法输入回退默认 default_addr；若填写的是域名（如 dns.alidns.com），
/// 依 docs/sing-box_docs/dns/server/https.zh.md 必须设置 domain_resolver
/// 解析该域名——用 local 承担（不依赖代理，无回环）。不设 detour：
/// 新版 https 服务器默认直连出站（防“用代理解析代理服务器地址”回环）。
/// ConfigBuilder::build 与 rebuild_config_from_settings 共用（防两路径漂移）。
/// 拆分 DNS 服务器地址的 scheme 前缀。
///
/// 用户可在设置页写 `udp://119.29.29.29` / `https://dns.alidns.com` 显式指定承载；
/// 不写前缀时沿用历史语义 https（存量配置零影响）。识别 sing-box dns server
/// 支持的承载全集（udp/tcp/tls/https/quic/h3），未知前缀整体当 host（与旧行为
/// 一致，非法值由内核拒载暴露，不会静默改变语义）。
fn split_dns_scheme(addr: &str) -> (&str, &str) {
    for ty in ["udp", "tcp", "tls", "https", "quic", "h3"] {
        let prefix = format!("{}://", ty);
        // 空 host（`udp://`）也按该承载返回空串：让调用方回退默认值，
        // 而不是把整个 "udp://" 当 host 写进 server（内核会拒载配置）
        if let Some(rest) = addr.strip_prefix(&prefix) {
            return (ty, rest);
        }
    }
    ("https", addr)
}
/// 构造 canonical 直连 DNS 服务器（节点域名解析主备共用；承载按 scheme 缺省 https）。
/// 空/非法输入回退默认 default_addr（可含 scheme）；若 host 是域名（如 dns.alidns.com），
/// 依 docs/sing-box_docs/dns/server/https.zh.md 必须设置 domain_resolver
/// 解析该域名——用 local 承担（不依赖代理，无回环）。不设 detour：
/// 新版 https 服务器默认直连出站（防用代理解析代理服务器地址回环）。
/// ConfigBuilder::build 与 rebuild_config_from_settings 共用（防两路径漂移）。
fn canonical_direct_dns_server(tag: &str, addr: &str, default_addr: &str) -> Value {
    let trimmed = addr.trim();
    let raw = if trimmed.is_empty() {
        default_addr
    } else {
        trimmed
    };
    let (scheme, host) = split_dns_scheme(raw);
    let mut obj = json!({
        "tag": tag,
        "type": scheme,
        "server": host
    });
    if host.parse::<std::net::IpAddr>().is_err() {
        obj["domain_resolver"] = json!("local");
    }
    obj
}

/// 节点域名解析主解析器（默认 223.5.5.5 alidns，https）
pub fn canonical_bootstrap_server(addr: &str) -> Value {
    canonical_direct_dns_server("bootstrap", addr, "223.5.5.5")
}

/// 节点域名解析备用解析器。
///
/// 默认 udp://114.114.114.114：与主用 223.5.5.5(https) 同时异构厂商与承载通道。
/// 2026-12-10 实录：223/1.12 两台 DoH 对同一机场域名返回完全相同的应答组（后端同源），
/// 且 DoH 冷启动存在 TTL=1s 竞速窗口，期间可能给出负答（日志中 NXDOMAIN，而同 IP 的
/// UDP 入口正常）。备用腿走裸 UDP + 独立厂商后，「主用 DoH 抽风」不再直接打穿到 local。
pub fn canonical_bootstrap_backup_server(addr: &str) -> Value {
    canonical_direct_dns_server("bootstrap-backup", addr, "udp://114.114.114.114")
}

/// 生成 local DNS server 配置。
///
/// 在 macOS TUN 模式下，系统 DNS 会被自动指向 TUN 对端地址 `172.19.0.2`，
/// 以强制 `mDNSResponder` 的查询进入 `utun` 隧道、根除物理网卡抢答泄漏。
/// 此时若 sing-box 内部的 `"local"` 仍使用 `type: "local"`，它会从系统配置
/// 读回 `172.19.0.2` 并向其发起查询，造成 `utun` 自回环风暴。
/// 因此在 macOS 开启 TUN 时，直接绑定物理网卡 DHCP 真实上游 DNS（UDP 直连），
/// 其余场景保持 `type: "local"` + `neighbor_domain`。
pub fn canonical_local_dns_server(tun_enabled: bool) -> Value {
    if cfg!(target_os = "macos") && tun_enabled {
        let upstream_ip = crate::system::sysproxy::resolve_macos_upstream_dns_ip();
        json!({
            "tag": "local",
            "type": "udp",
            "server": upstream_ip
        })
    } else {
        json!({
            "tag": "local",
            "type": "local",
            // 1.14.0：单标签与 .lan/.local 后缀域名走系统邻居解析器
            "neighbor_domain": [".", ".lan", ".local"]
        })
    }
}

/// 规范化用户输入的 DoH 地址：剥离 URL 形态与 scheme 前缀
/// （`https://dns.google/dns-query` → `dns.google`，`udp://119.29.29.29` →
/// `119.29.29.29`）。1.14 新 DNS 服务器 schema 的 `server` 字段只接受 host，
/// scheme 残留会让内核拒载**整份配置**（不只是该 DNS 条目）。
///
/// 这里是远端 DoH 专用路径（经代理解析境外域名，必须是加密通道），
/// 故 scheme 一律丢弃而不映射为 `type`：用户在远端字段误填 `udp://` 时
/// 降级为 https 而非把整份配置搞成非法。DnsPanel 输入框为自由文本，
/// 后端必须兜底规整。
pub fn normalize_doh_host(addr: &str) -> String {
    let mut s = addr.trim();
    // http:// 是历史容错形态（schema 里没有 http type，按 https 处理）
    if let Some(rest) = s.strip_prefix("http://") {
        s = rest;
    }
    let (_, host) = split_dns_scheme(s);
    host.split('/').next().unwrap_or(host).trim().to_string()
}

/// 生成 remote DNS server（远端 DoH，经代理解析境外域名）。
///
/// **domain_resolver 强制项**：docs/dns/server/https.md:47 —— server 为域名时
/// 必须设置 domain_resolver（1.14 缺失即拒载）。用户从 DnsPanel 可填任意
/// 形态，此处统一：URL 剥离 → 空/非法回退 8.8.8.8 → 域名补
/// `domain_resolver: "local"`（local 不依赖代理，无回环）。
/// ConfigBuilder::build 与 rebuild_config_from_settings 共用（防两路径漂移）。
pub fn canonical_remote_doh_server_value(addr: &str, detour_tag: Option<&str>) -> Value {
    let normalized = normalize_doh_host(addr);
    let host = if normalized.is_empty() {
        "8.8.8.8".to_string()
    } else {
        normalized
    };
    let mut obj = json!({
        "tag": "remote",
        "type": "https",
        "server": host
    });
    if obj["server"].as_str().map(|s| s.parse::<std::net::IpAddr>().is_err()) == Some(true) {
        obj["domain_resolver"] = json!("local");
    }
    if let Some(tag) = detour_tag {
        obj["detour"] = json!(tag);
    }
    obj
}

/// 判断倒数第二级是否属于常见的国家二级顶级域（如 com.cn, net.cn, co.uk, com.hk 等）
fn is_multi_part_tld(second_last: &str, last: &str) -> bool {
    let common_second = [
        "com", "net", "org", "edu", "gov", "co", "ac", "ne", "or", "biz", "info", "mil",
    ];
    last.len() == 2 && common_second.contains(&second_last)
}

/// 提取域名的顶级可注册主域（Apex Domain），防止二级公共后缀（如 com.cn、co.uk）
/// 被误作为主域名注入通配规则，导致巨量正常公网请求被误劫持
pub fn extract_registrable_parent_suffix(domain: &str) -> Option<String> {
    let domain = domain.trim().trim_end_matches('.');
    let parts: Vec<&str> = domain.split('.').filter(|p| !p.is_empty()).collect();
    let len = parts.len();
    if len < 2 {
        return None;
    }

    let last = parts[len - 1].to_ascii_lowercase();
    let second_last = parts[len - 2].to_ascii_lowercase();

    if is_multi_part_tld(&second_last, &last) {
        if len >= 3 {
            Some(format!(
                "{}.{}.{}",
                parts[len - 3].to_ascii_lowercase(),
                second_last,
                last
            ))
        } else {
            // 如裸 "com.cn"，不能作为通配主域
            None
        }
    } else {
        Some(format!("{}.{}", second_last, last))
    }
}

/// 构建 dns.rules 规则列表（公共函数，供 ConfigBuilder::build 与
/// rebuild_config_from_settings 统一调用——两条生成路径共用同一实现防漂移）
///
/// 规则顺序（不可变，内核按序匹配）：
/// 1. Direct 模式全量本地解析（TUN 劫持查询不依赖 detour=proxy 的 remote DoH）
/// 2. 节点服务器域名 → 主备对冲链（1.14.0 evaluate/response_rcode/respond）：
///    - evaluate 先问 bootstrap（主直连 DoH；不用 local：运营商递归不可靠；
///      不用 remote：用代理解析代理服务器地址回环）
///    - 响应为 NXDOMAIN/SERVFAIL → route 到 bootstrap-backup（异构运营商
///      独立缓存：机场子域轮换的删除窗口会被单一递归器按 SOA 负缓存放大成
///      约 10 分钟死区——2026-09-18 TUN 全瘫事故根因——备用递归器大概率
///      未踩中该窗口，一次查询内立即愈合）
///    - 双 DoH 仍负答 → route 到 local（系统/运营商递归）：机场域名常有
///      「只有运营商递归收录」的分裂解析（2026-10-20 实录：两个直连 DoH
///      全天 NXDOMAIN、local 全绿，主内核节点全拨不通 → 守卫故障转移风暴），
///      local 是最后一条能解析节点服务器域名的路径
///    - 其余响应 → respond 直接采用主解析器答案（正常路径零额外查询）
///    - 兜底 route → bootstrap：evaluate 无响应（网络抖动）时查询不落空到
///      final=remote 造成回环
/// 3. 智能分流 v2（smart_v2 && has_geoip 时启用，1.14.0 响应级分流）：
///    - evaluate 向 local 发查询并保存响应（不终止匹配）
///    - 答案 IP 命中 geoip-cn → respond 直接采用本地答案（后续 route 按 IP 直连）
///    - 否则 fallthrough 到 geosite-cn 名单规则 / remote DoH
///    （v2 链整块注入替换 geosite-cn 名单规则：名单语义被解析结果归属取代）
/// 4. geosite-cn 名单直连（v1 语义，仅 smart_v2 未启用时注入）
///
/// has_geoip=false（无订阅态/rule-set 未就绪）时 v2 链不注入，
/// match_response 引用未注册 rule-set 会在内核初始化期拒载。
pub fn build_dns_rules(
    server_domains: &[String],
    has_geosite: bool,
    has_geoip: bool,
    smart_v2: bool,
    is_fake_ip: bool,
) -> Vec<Value> {
    build_dns_rules_with_custom(server_domains, has_geosite, has_geoip, smart_v2, is_fake_ip, &[])
}

/// 生成节点域名（精确 `domain` 或主根域 `domain_suffix`）的三层 DNS 对冲链：
/// 1. `evaluate` 查询主直连 DoH (`bootstrap`)；
/// 2. 若返回 `NXDOMAIN` / `SERVFAIL`，使用 `evaluate` 查询备用直连 DoH (`bootstrap-backup`) 并刷新已评估响应
///    （必须用 `evaluate` 而非终结动作 `route`，否则规则链在此提前终止，后续 `local` 回退永远不可达）；
/// 3. 若备用 DoH 仍为 `NXDOMAIN` / `SERVFAIL`，通过 `route` 交由系统/运营商 `local` 递归兜底；
/// 4. 其余正常响应通过 `respond` 直接返回已评估响应；
/// 5. 链尾无条件 `route -> bootstrap`，防止 `evaluate` 无响应时穿透至下游 `v2` 或 `final=remote` 造成回环。
fn push_node_domain_hedge_rules(rules: &mut Vec<Value>, match_key: &str, domains: &[String]) {
    rules.push(json!({ match_key: domains, "action": "evaluate", "server": "bootstrap", "disable_cache": true }));
    rules.push(json!({ match_key: domains, "match_response": true, "response_rcode": "NXDOMAIN", "action": "evaluate", "server": "bootstrap-backup", "disable_cache": true }));
    rules.push(json!({ match_key: domains, "match_response": true, "response_rcode": "SERVFAIL", "action": "evaluate", "server": "bootstrap-backup", "disable_cache": true }));
    rules.push(json!({ match_key: domains, "match_response": true, "response_rcode": "NXDOMAIN", "action": "route", "server": "local", "disable_cache": true }));
    rules.push(json!({ match_key: domains, "match_response": true, "response_rcode": "SERVFAIL", "action": "route", "server": "local", "disable_cache": true }));
    rules.push(json!({ match_key: domains, "match_response": true, "action": "respond" }));
    rules.push(json!({ match_key: domains, "action": "route", "server": "bootstrap", "disable_cache": true }));
}

/// 构建包含自定义直连规则的 dns.rules 规则列表
pub fn build_dns_rules_with_custom(
    server_domains: &[String],
    has_geosite: bool,
    has_geoip: bool,
    smart_v2: bool,
    is_fake_ip: bool,
    custom_rules: &[crate::commands::routing::CustomRuleItem],
) -> Vec<Value> {
    let mut rules = vec![
        // Direct 模式全量本地解析（与 route 的 clash_mode 单一真相源对齐）：
        // TUN 下系统 DNS 劫持的查询在 Direct 模式走 local，不依赖 remote DoH / fakeip
        //（detour "proxy" 引用不经过 route.rules，Direct 前置规则对 DoH 无效，
        //  节点故障时直连模式域名解析不应随之失败）
        json!({ "clash_mode": "Direct", "action": "route", "server": "local" }),
    ];

    if !server_domains.is_empty() {
        // 节点域名主备对冲链（带 disable_cache: true 防本地固化负缓存死区）：
        // 1. evaluate 先查主直连 DoH (bootstrap，默认 223.5.5.5)；
        // 2. 响应为 NXDOMAIN/SERVFAIL 时继续 evaluate 备用直连 DNS (bootstrap-backup，
        //    默认 udp://114.114.114.114：与主用 https 通道+厂商双异构)；
        // 3. 双 DoH 仍负答 → route 回退 local（系统/运营商递归）；
        // 4. respond 采纳答案；
        // 5. 兜底 route -> bootstrap，保证链内必定闭合，绝不泄漏至 proxy 回环！
        //
        // 2026-10-20 实录（修复 3 的由来）：机场节点域名 *.zf-all.9999231.xyz
        // 只存在于运营商递归——探测面（local）全程 235/262 健康，而两个直连
        // DoH 全天 NXDOMAIN。主内核拨不通任何节点，守卫 66 秒内连切 30 个
        // 节点（故障转移风暴），用户全程无法上网。原链只有 DoH 没有 local
        // 逃生门，DoH 未收录机场域名即全盘皆输。local 答案被污染时表现为
        // 拨号失败，与现状等同，无回归风险。
        push_node_domain_hedge_rules(&mut rules, "domain", server_domains);

        // 提取公共主根域（如 9999231.xyz）通配直连兜底：
        // 防止机场后端高频动态轮换出的新子域尚未进入订阅快照时，因未匹配而漏入 proxy 造成死锁回环。
        // 同样补 local 回退：轮换出的新子域若两个 DoH 都没收录，local 是最后
        // 一条能解析它的路径（与上方 server_domains 链同构，evaluate 化让
        // match_response 链能检查 DoH 应答）。
        let mut parent_suffixes: Vec<String> = Vec::new();
        for d in server_domains {
            if let Some(suffix) = extract_registrable_parent_suffix(d) {
                if !parent_suffixes.contains(&suffix) {
                    parent_suffixes.push(suffix);
                }
            }
        }
        if !parent_suffixes.is_empty() {
            push_node_domain_hedge_rules(&mut rules, "domain_suffix", &parent_suffixes);
        }
    }

    // 筛选自定义直连规则（域名类直连提前路由至 local 解析，避免在 Fake-IP 下分配虚假 IP 或走污染的 remote DoH）
    let mut direct_domains = Vec::new();
    let mut direct_suffixes = Vec::new();
    let mut direct_keywords = Vec::new();
    let mut direct_regexes = Vec::new();

    for cr in custom_rules {
        if !cr.enabled || cr.outbound_tag.trim() != "direct" {
            continue;
        }
        let payloads = crate::commands::routing::parse_custom_rule_payloads(&cr.rule_type, &cr.payload);
        if payloads.is_empty() {
            continue;
        }
        match cr.rule_type.as_str() {
            "domain" => {
                for p in payloads {
                    if !direct_domains.contains(&p) {
                        direct_domains.push(p);
                    }
                }
            }
            "domain_suffix" => {
                for p in payloads {
                    if !direct_suffixes.contains(&p) {
                        direct_suffixes.push(p);
                    }
                }
            }
            "domain_keyword" => {
                for p in payloads {
                    if !direct_keywords.contains(&p) {
                        direct_keywords.push(p);
                    }
                }
            }
            "domain_regex" => {
                for p in payloads {
                    if !direct_regexes.contains(&p) {
                        direct_regexes.push(p);
                    }
                }
            }
            _ => {}
        }
    }

    if !direct_domains.is_empty() {
        rules.push(json!({ "domain": direct_domains, "action": "route", "server": "local" }));
    }
    if !direct_suffixes.is_empty() {
        rules.push(json!({ "domain_suffix": direct_suffixes, "action": "route", "server": "local" }));
    }
    if !direct_keywords.is_empty() {
        rules.push(json!({ "domain_keyword": direct_keywords, "action": "route", "server": "local" }));
    }
    if !direct_regexes.is_empty() {
        rules.push(json!({ "domain_regex": direct_regexes, "action": "route", "server": "local" }));
    }

    if smart_v2 && has_geoip {
        // v2 链（顺序由生成器固定，respond 必须有先行 evaluate，内核否则运行时报错）
        rules.push(json!({ "action": "evaluate", "server": "local" }));
        rules
            .push(json!({ "match_response": true, "rule_set": ["geoip-cn"], "action": "respond" }));
        if is_fake_ip {
            // 拦截 HTTPS/SVCB (Type 65/64) 查询并返回空 NOERROR：
            // 1. sing-box fakeip 服务器仅支持 A/AAAA，直接把 HTTPS 查询送入 fakeip 会报错
            //    `only IP queries are supported by fakeip`；
            // 2. 阻止 HTTPS 记录中的 ipv6hint 诱导客户端绕过 Fake-IP 直连黑洞 IPv6。
            rules.push(json!({
                "query_type": ["HTTPS", "SVCB"],
                "action": "predefined",
                "rcode": "NOERROR"
            }));
            rules.push(json!({
                "query_type": ["A", "AAAA"],
                "action": "route",
                "server": "fakeip",
                // 重写 Fake-IP 响应的 TTL 为 60 秒，避免子资源每次重复查 DNS 拖慢首包
                "rewrite_ttl": 60
            }));
        } else {
            rules.push(json!({ "action": "route", "server": "remote" }));
        }
    } else if has_geosite {
        // v1 名单语义：国内域名由 local DNS 权威解析
        rules.push(json!({ "rule_set": "geosite-cn", "action": "route", "server": "local" }));
    }

    // 境外与待代理域名分流：
    // 若开启 Fake-IP，未命中直连的域名统一分配 fakeip（0ms 响应、彻底免疫本地 GFW 投毒与公网 DNS 限流）
    // 仅将 A/AAAA 路由到 fakeip，HTTPS/SVCB 提前返回 NOERROR 空响应，其余查询类型自然落入 dns.final = remote
    if is_fake_ip {
        rules.push(json!({
            "query_type": ["HTTPS", "SVCB"],
            "action": "predefined",
            "rcode": "NOERROR"
        }));
        rules.push(json!({
            "query_type": ["A", "AAAA"],
            "action": "route",
            "server": "fakeip",
            // 重写 Fake-IP 响应的 TTL 为 60 秒，避免子资源每次重复查 DNS 拖慢首包
            "rewrite_ttl": 60
        }));
    }

    rules
}

/// 构建完整的 route.rules 规则列表（公共函数，供 ConfigBuilder 和 rebuild_config_from_settings 统一调用）
///
/// 规则匹配顺序（严格遵循域名优先、IP后置原则）：
/// 1. 基础嗅探与 DNS 劫持
/// 2. App-Matrix 应用进程分流规则
/// 3. Custom Rules 自定义域名分流规则
/// 4. 国内域名规则集直连（geosite-cn -> direct，避免境外域名提前触发国内 DNS 解析遭受污染）
/// 5. 私有内网 IP 直连（ip_is_private -> direct）
/// 6. Custom Rules 自定义 IP 分流规则 (ip_cidr)
/// 7. 国内 IP 规则集直连（geoip-cn -> direct）
/// 8. 兜底策略由 route.final 决定（Rule/Global 模式下为 proxy）
///
/// 模式门控语义（有意设计）：
/// - geosite/geoip 通用规则带 clash_mode:"rule" —— Global 模式下整体失效（全局代理=不用智能分流）
/// - App-Matrix / Custom Rules 用户显式规则不门控 —— 任何模式下都尊重用户意图
///   （与 Clash Verge Rev 的 Global 行为一致：显式规则优先于模式）
/// - process_name 规则仅在 TUN 接管下可命中（系统代理下源进程是 sing-box 自身），
///   前端 AppMatrixList 已做模式提示
pub fn build_full_route_rules(has_geosite: bool, has_geoip: bool) -> Vec<Value> {
    build_full_route_rules_filtered(has_geosite, has_geoip, None)
}

/// 构建路由规则，并可按当前配置中的 outbound tag 过滤失效引用。
/// `valid_tags` 为 None 时仅执行不依赖当前配置的 default 清理，供纯函数测试/兼容调用使用。
pub fn build_full_route_rules_filtered(
    has_geosite: bool,
    has_geoip: bool,
    valid_tags: Option<&std::collections::HashSet<String>>,
) -> Vec<Value> {
    let mut rules = vec![
        // P2 优化：限定嗅探协议范围并限制 100ms 超时，避免非 HTTP/TLS 首包挂起。
        json!({ "action": "sniff", "sniffer": ["http", "tls", "quic", "dns"], "timeout": "100ms" }),
        json!({ "protocol": "dns", "action": "hijack-dns" }),
        // 防御 GFW DNS 投毒黑洞：直接 reject 经典伪造 IP，促使客户端 Happy Eyeballs
        // 算法在 0ms 内瞬间降级到 IPv4 Fake-IP，避免向代理出站死等握手超时（context deadline exceeded）
        json!({
            "ip_cidr": [
                "2001::1/128",
                "2001::/128"
            ],
            "action": "reject"
        }),
    ];
    let has_tag = |tag: &str| valid_tags.map_or(true, |tags| tags.contains(tag));
    // Direct 模式全量直连（clash_mode 单一真相源：运行时 PATCH mode 与
    // 重启后 default_mode 行为一致；此规则须在所有分流规则之前）
    if has_tag("direct") {
        rules.push(json!({ "clash_mode": "direct", "action": "route", "outbound": "direct" }));
    }
    // Global 模式显式绑定到 proxy；该规则同时让 ClashAPI 的 mode-list
    // 在存在 proxy 时包含 global，而不是依赖不可见的隐式模式集合。
    // 放在用户显式规则之后，保持显式 App/Custom 规则优先级。
    // 1. 注入 App-Matrix 应用分流规则 (优先级高于通用域名分流)
    let app_rules = crate::commands::routing::load_app_rules_internal();
    let mut app_rules: Vec<_> = app_rules.into_iter().collect();
    app_rules.sort_by(|a, b| a.0.cmp(&b.0));
    for (proc_name, outbound) in &app_rules {
        let outbound = outbound.trim();
        if proc_name.trim().is_empty()
            || outbound.is_empty()
            || outbound == "default"
            || valid_tags.is_some_and(|tags| !tags.contains(outbound))
        {
            continue;
        }
        rules.push(json!({
            "process_name": [proc_name],
            "outbound": outbound
        }));
    }

    // 1.1 注入应用自身进程直连保护规则（若用户未在 App-Matrix 中显式覆盖）：
    // Auroweave 自身发出的普通出站请求（如订阅拉取回退直连、连通性直连基线检测、应用更新检测等）
    // 在 TUN 模式下应直接走物理直连，避免被 TUN 截获并送入可能已失效的 proxy 出站导致死锁
    if has_tag("direct") {
        let mut self_proc_names = vec![
            "Auroweave".to_string(),
            "auroweave".to_string(),
            "Auroweave.exe".to_string(),
            "auroweave.exe".to_string(),
        ];
        if let Ok(exe_path) = std::env::current_exe() {
            if let Some(name) = exe_path.file_name().and_then(|n| n.to_str()) {
                if !self_proc_names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
                    self_proc_names.push(name.to_string());
                }
            }
        }
        let user_configured = app_rules.iter().any(|(p, _)| {
            self_proc_names.iter().any(|n| n.eq_ignore_ascii_case(p))
        });
        if !user_configured {
            // 严格限定仅对来自 TUN 入站（tun-in）的自身流量直连，避免在 TUN 模式下订阅更新/回退死锁；
            // 绝不能对 mixed 代理端口（mixed-in）生效，否则客户端内部测出口 IP 的探测请求会被误判直连导致永远显示本地 IP
            rules.push(json!({
                "inbound": ["tun-in"],
                "process_name": self_proc_names,
                "outbound": "direct"
            }));
        }
    }

    // 2. 注入自定义分流规则 (先处理域名与规则集规则，IP规则暂存后续注入)
    let custom_rules = crate::commands::routing::load_custom_rules_internal();
    let config_dir = crate::get_config_dir();
    let mut custom_ip_rules = Vec::new();

    for cr in custom_rules {
        if !cr.enabled || cr.outbound_tag.trim().is_empty() {
            continue;
        }
        let payloads = crate::commands::routing::parse_custom_rule_payloads(&cr.rule_type, &cr.payload);
        if payloads.is_empty() {
            continue;
        }
        let outbound = cr.outbound_tag.trim().to_string();
        if outbound == "default" || valid_tags.is_some_and(|tags| !tags.contains(&outbound)) {
            continue;
        }

        match cr.rule_type.as_str() {
            "domain" => {
                rules.push(json!({ "domain": payloads, "outbound": outbound }));
            }
            "domain_suffix" => {
                rules.push(json!({ "domain_suffix": payloads, "outbound": outbound }));
            }
            "domain_keyword" => {
                rules.push(json!({ "domain_keyword": payloads, "outbound": outbound }));
            }
            "domain_regex" => {
                rules.push(json!({ "domain_regex": payloads, "outbound": outbound }));
            }
            "ip_cidr" => {
                custom_ip_rules.push(json!({ "ip_cidr": payloads, "outbound": outbound }));
            }
            "rule_set" => {
                let available_tags: Vec<String> = payloads
                    .iter()
                    .filter_map(|item| resolve_custom_rule_set_entry(item, &config_dir))
                    .filter(|rs| seed_custom_ruleset_from_bundle(rs))
                    .map(|rs| rs.tag)
                    .collect();
                if !available_tags.is_empty() {
                    rules.push(json!({ "rule_set": available_tags, "outbound": outbound }));
                }
            }
            _ => {
                rules.push(json!({ "domain_suffix": payloads, "outbound": outbound }));
            }
        }
    }

    // 3. 注入国内域名规则集直连规则 (域名优先匹配，避免未匹配的境外域名提前进行本地 DNS 解析遭投毒)
    if has_geosite && has_tag("direct") {
        rules.push(json!({
            "clash_mode": "rule",
            "rule_set": ["geosite-cn"],
            "outbound": "direct"
        }));
    }

    // 4. 私有内网 IP 直连规则 (放置在域名规则之后)
    if has_tag("direct") {
        rules.push(json!({
            "ip_is_private": true,
            "outbound": "direct"
        }));
    }

    // 5. 注入自定义 IP CIDR 规则
    rules.extend(custom_ip_rules);

    // 6. 注入国内 IP 规则集直连规则 (geoip-cn)
    if has_geoip && has_tag("direct") {
        rules.push(json!({
            "clash_mode": "rule",
            "rule_set": ["geoip-cn"],
            "outbound": "direct"
        }));
    }

    // Global 兜底规则仅在 proxy 真实存在时生成；放在显式规则之后，
    // 既让 mode-list 暴露 Global，又不覆盖用户显式 App/Custom 分流。
    if has_tag("proxy") {
        rules.push(json!({
            "clash_mode": "global",
            "action": "route",
            "outbound": "proxy"
        }));
    }

    rules
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_registrable_parent_suffix() {
        // 普通两级域名
        assert_eq!(
            extract_registrable_parent_suffix("sub.example.com").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            extract_registrable_parent_suffix("example.com").as_deref(),
            Some("example.com")
        );

        // 多级国家二级域名（如 com.cn, co.uk, com.hk）
        assert_eq!(
            extract_registrable_parent_suffix("node1.hk.example.com.cn").as_deref(),
            Some("example.com.cn")
        );
        assert_eq!(
            extract_registrable_parent_suffix("hk.node.co.uk").as_deref(),
            Some("node.co.uk")
        );
        assert_eq!(
            extract_registrable_parent_suffix("trojan.fast.com.hk").as_deref(),
            Some("fast.com.hk")
        );

        // 纯二级公共后缀不应被提取为有效主域
        assert_eq!(extract_registrable_parent_suffix("com.cn"), None);
        assert_eq!(extract_registrable_parent_suffix("co.uk"), None);
        assert_eq!(extract_registrable_parent_suffix("net.cn"), None);

        // 单段或空
        assert_eq!(extract_registrable_parent_suffix("localhost"), None);
        assert_eq!(extract_registrable_parent_suffix(""), None);
    }

    // ---- build_dns_rules（智能分流 v2 共享函数）四象限 ----

    #[test]
    fn test_build_dns_rules_v2_enabled_with_geoip() {
        // v2 开 + geoip 就绪 + realip 模式：节点域名主备对冲链 + evaluate/match_response/respond 三行链
        let rules = build_dns_rules(&["node.example.com".to_string()], true, true, true, false);
        assert_eq!(
            rules[0],
            json!({ "clash_mode": "Direct", "action": "route", "server": "local" }),
            "Direct 前置必须保持首条"
        );
        // 节点域名对冲链：evaluate bootstrap → 双 DoH 负答切 backup → 仍负答回退 local → respond → 兜底 route
        assert_eq!(
            rules[1],
            json!({ "domain": ["node.example.com"], "action": "evaluate", "server": "bootstrap", "disable_cache": true })
        );
        assert_eq!(
            rules[2],
            json!({ "domain": ["node.example.com"], "match_response": true, "response_rcode": "NXDOMAIN", "action": "evaluate", "server": "bootstrap-backup", "disable_cache": true })
        );
        assert_eq!(
            rules[3],
            json!({ "domain": ["node.example.com"], "match_response": true, "response_rcode": "SERVFAIL", "action": "evaluate", "server": "bootstrap-backup", "disable_cache": true })
        );
        assert_eq!(
            rules[4],
            json!({ "domain": ["node.example.com"], "match_response": true, "response_rcode": "NXDOMAIN", "action": "route", "server": "local", "disable_cache": true }),
            "双 DoH NXDOMAIN 后回退 local（2026-10-20 实录：机场域名只在运营商递归有记录）"
        );
        assert_eq!(
            rules[5],
            json!({ "domain": ["node.example.com"], "match_response": true, "response_rcode": "SERVFAIL", "action": "route", "server": "local", "disable_cache": true })
        );
        assert_eq!(
            rules[6],
            json!({ "domain": ["node.example.com"], "match_response": true, "action": "respond" })
        );
        assert_eq!(
            rules[7],
            json!({ "domain": ["node.example.com"], "action": "route", "server": "bootstrap", "disable_cache": true })
        );
        // 通配根域兜底链（同样带 local 回退：evaluate → 双 DoH 负答 → evaluate backup → 仍负答 → route local → respond → route）
        assert_eq!(
            rules[8],
            json!({ "domain_suffix": ["example.com"], "action": "evaluate", "server": "bootstrap", "disable_cache": true })
        );
        assert_eq!(
            rules[9],
            json!({ "domain_suffix": ["example.com"], "match_response": true, "response_rcode": "NXDOMAIN", "action": "evaluate", "server": "bootstrap-backup", "disable_cache": true })
        );
        assert_eq!(
            rules[10],
            json!({ "domain_suffix": ["example.com"], "match_response": true, "response_rcode": "SERVFAIL", "action": "evaluate", "server": "bootstrap-backup", "disable_cache": true })
        );
        assert_eq!(
            rules[11],
            json!({ "domain_suffix": ["example.com"], "match_response": true, "response_rcode": "NXDOMAIN", "action": "route", "server": "local", "disable_cache": true })
        );
        assert_eq!(
            rules[12],
            json!({ "domain_suffix": ["example.com"], "match_response": true, "response_rcode": "SERVFAIL", "action": "route", "server": "local", "disable_cache": true })
        );
        assert_eq!(
            rules[13],
            json!({ "domain_suffix": ["example.com"], "match_response": true, "action": "respond" })
        );
        assert_eq!(
            rules[14],
            json!({ "domain_suffix": ["example.com"], "action": "route", "server": "bootstrap", "disable_cache": true })
        );
        // v2 智能分流（动态定位：节点域链/通配链规则数变化不该拖垮下游断言）
        let v2_eval = rules
            .iter()
            .position(|r| {
                r.get("action").and_then(|a| a.as_str()) == Some("evaluate")
                    && r.get("server").and_then(|s| s.as_str()) == Some("local")
                    && r.get("domain").is_none()
                    && r.get("domain_suffix").is_none()
            })
            .expect("v2 evaluate→local 应存在");
        assert_eq!(
            rules[v2_eval],
            json!({ "action": "evaluate", "server": "local" }),
            "evaluate 必须先于 respond"
        );
        assert_eq!(
            rules[v2_eval + 1],
            json!({ "match_response": true, "rule_set": ["geoip-cn"], "action": "respond" })
        );
        assert_eq!(
            rules[v2_eval + 2],
            json!({ "action": "route", "server": "remote" })
        );
    }

    #[test]
    fn test_build_dns_rules_fakeip_mode() {
        // Fake-IP 模式测试：未命中直连的待代理域名应 route 到 fakeip
        let rules = build_dns_rules(&["node.example.com".to_string()], true, true, true, true);
        let fakeip_rule = rules.iter().find(|r| {
            r.get("action").and_then(|a| a.as_str()) == Some("route")
                && r.get("server").and_then(|s| s.as_str()) == Some("fakeip")
                && r.get("domain").is_none()
        });
        assert!(
            fakeip_rule.is_some(),
            "Fake-IP 模式必须生成 route 到 fakeip 的分流规则"
        );
    }

    #[test]
    fn test_node_domain_hedge_chain_terminates_before_v2() {
        // 结构性约束：节点域名链必须自带无条件兜底 route（链内终止），
        // 否则 evaluate 无响应时查询会穿透到 v2 链（evaluate→local，污染语义）
        // 或 final=remote（用代理解析代理服务器地址，回环）
        let rules = build_dns_rules(&["node.example.com".to_string()], true, true, true, false);
        let chain_end = rules
            .iter()
            .position(|r| {
                r.get("domain").is_some()
                    && r.get("action").and_then(|a| a.as_str()) == Some("route")
                    && r.get("server").and_then(|s| s.as_str()) == Some("bootstrap")
                    && r.get("match_response").is_none()
            })
            .expect("对冲链必须有无条件兜底 route→bootstrap");
        let v2_start = rules
            .iter()
            .position(|r| {
                r.get("action").and_then(|a| a.as_str()) == Some("evaluate")
                    && r.get("server").and_then(|s| s.as_str()) == Some("local")
            })
            .expect("v2 链应存在");
        assert!(chain_end < v2_start, "对冲链必须在 v2 链之前闭合");
    }

    #[test]
    fn test_build_dns_rules_v2_disabled_falls_back_to_geosite() {
        // v2 关 + geosite 就绪：恢复 v1 名单语义（回归保障）
        let rules = build_dns_rules(&[], true, true, false, false);
        assert_eq!(rules.len(), 2);
        assert_eq!(
            rules[1],
            json!({ "rule_set": "geosite-cn", "action": "route", "server": "local" })
        );
        assert!(!rules
            .iter()
            .any(|r| r.get("action").and_then(|a| a.as_str()) == Some("evaluate")));
        assert!(!rules
            .iter()
            .any(|r| r.get("match_response").and_then(|m| m.as_bool()) == Some(true)));
    }

    #[test]
    fn test_build_dns_rules_v2_enabled_without_geoip_not_injected() {
        // v2 开但 geoip 未就绪（无订阅态）：不注入 v2 链（match_response 引用
        // 未注册 rule-set 会拒载），geosite 可用时回退 v1 语义
        let rules = build_dns_rules(&[], true, false, true, false);
        assert_eq!(rules.len(), 2);
        assert_eq!(
            rules[1],
            json!({ "rule_set": "geosite-cn", "action": "route", "server": "local" })
        );
        assert!(
            !rules.iter().any(|r| r.get("match_response").is_some()),
            "geoip 缺失时不得注入 v2 链"
        );
    }

    #[test]
    fn test_build_dns_rules_no_rule_sets_minimal() {
        // 双 rule-set 均缺失 + v2 开：仅剩 Direct 前置（无任何名单/响应链）
        let rules = build_dns_rules(&[], false, false, true, false);
        assert_eq!(rules.len(), 1);
        assert_eq!(
            rules[0],
            json!({ "clash_mode": "Direct", "action": "route", "server": "local" })
        );
    }

    #[test]
    fn test_build_dns_rules_empty_domains_skip_domain_rule() {
        // 节点 server 全为 IP 时域名规则不注入
        let rules = build_dns_rules(&[], false, false, false, false);
        assert!(!rules.iter().any(|r| r.get("domain").is_some()));
    }

    /// 用临时 .srs 文件让 has_geoip/has_geosite 为真，验证 ConfigBuilder
    /// 全量生成路径注入 v2 链（与单测纯函数互补，覆盖 build 集成）
    #[test]
    fn test_config_builder_injects_v2_chain() {
        let tmp = std::env::temp_dir();
        let geosite = tmp.join("auroweave-test-geosite-cn.srs");
        let geoip = tmp.join("auroweave-test-geoip-cn.srs");
        std::fs::write(&geosite, b"stub").unwrap();
        std::fs::write(&geoip, b"stub").unwrap();

        let outbounds = vec![make_node("🇯🇵 日本-001")];
        let builder = ConfigBuilder::new(outbounds)
            .with_local_rule_sets(
                Some(geosite.to_string_lossy().to_string()),
                Some(geoip.to_string_lossy().to_string()),
            )
            .with_dns("1.1.1.1".to_string(), 5, true, true);
        let config = builder.build().expect("build config 应该成功");

        let dns_rules = config["dns"]["rules"].as_array().unwrap();
        let evaluate_idx = dns_rules
            .iter()
            .position(|r| r.get("action").and_then(|a| a.as_str()) == Some("evaluate"));
        let respond_idx = dns_rules.iter().position(|r| {
            r.get("action").and_then(|a| a.as_str()) == Some("respond")
                && r.get("match_response").and_then(|m| m.as_bool()) == Some(true)
        });
        let fakeip_idx = dns_rules.iter().position(|r| {
            r.get("action").and_then(|a| a.as_str()) == Some("route")
                && r.get("server").and_then(|s| s.as_str()) == Some("fakeip")
        });
        assert!(evaluate_idx.is_some(), "v2 开启时 evaluate 应存在");
        assert!(
            respond_idx.is_some(),
            "v2 开启时 match_response+respond 应存在"
        );
        assert!(
            fakeip_idx.is_some(),
            "fakeip 模式下 v2 链尾 route→fakeip 应存在"
        );
        assert!(
            evaluate_idx.unwrap() < respond_idx.unwrap(),
            "evaluate 必须先于 respond"
        );
        assert!(
            respond_idx.unwrap() < fakeip_idx.unwrap(),
            "respond 必须先于兜底 route→fakeip"
        );

        // route.rule_set 必须注册 geoip-cn（v2 链引用它）
        let route_rule_sets = config["route"]["rule_set"].as_array().unwrap();
        assert!(route_rule_sets
            .iter()
            .any(|rs| rs.get("tag").and_then(|t| t.as_str()) == Some("geoip-cn")));

        // realip 模式下验证尾部 route 到 remote
        let builder_realip = ConfigBuilder::new(vec![make_node("🇯🇵 日本-001")])
            .with_dns_mode("realip")
            .with_local_rule_sets(
                Some(geosite.to_string_lossy().to_string()),
                Some(geoip.to_string_lossy().to_string()),
            )
            .with_dns("1.1.1.1".to_string(), 5, true, true);
        let config_realip = builder_realip
            .build()
            .expect("build config realip 应该成功");
        let dns_rules_realip = config_realip["dns"]["rules"].as_array().unwrap();
        let remote_idx = dns_rules_realip.iter().position(|r| {
            r.get("action").and_then(|a| a.as_str()) == Some("route")
                && r.get("server").and_then(|s| s.as_str()) == Some("remote")
        });
        assert!(
            remote_idx.is_some(),
            "realip 模式下 v2 链尾 route→remote 应存在"
        );

        // 验证性能优化断言：默认策略 ipv4_only 与 100ms 嗅探超时
        assert_eq!(config["dns"]["strategy"], "ipv4_only");
        assert_eq!(config["route"]["rules"][0]["action"], "sniff");
        assert_eq!(config["route"]["rules"][0]["timeout"], "100ms");

        // 验证 Fake-IP rewrite_ttl 为 60 秒
        let fakeip_rule = dns_rules
            .iter()
            .find(|r| r.get("server").and_then(|s| s.as_str()) == Some("fakeip"))
            .unwrap();
        assert_eq!(fakeip_rule["rewrite_ttl"], 60);

        // 验证 with_ipv6(true) 策略为 prefer_ipv4
        let builder_ipv6 = ConfigBuilder::new(vec![make_node("🇯🇵 日本-001")]).with_ipv6(true);
        let config_ipv6 = builder_ipv6.build().unwrap();
        assert_eq!(config_ipv6["dns"]["strategy"], "prefer_ipv4");

        let _ = std::fs::remove_file(&geosite);
        let _ = std::fs::remove_file(&geoip);
    }

    #[test]
    fn test_build_full_route_rules_order() {
        let rules = build_full_route_rules(true, true);
        assert!(!rules.is_empty());

        // 验证域名规则 (geosite-cn) 在私有 IP 规则 (ip_is_private) 之前
        let geosite_idx = rules.iter().position(|r| {
            r.get("rule_set")
                .and_then(|rs| rs.as_array())
                .map(|arr| arr.iter().any(|item| item.as_str() == Some("geosite-cn")))
                .unwrap_or(false)
        });
        let ip_private_idx = rules.iter().position(|r| {
            r.get("ip_is_private")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        });

        assert!(geosite_idx.is_some());
        assert!(ip_private_idx.is_some());
        assert!(
            geosite_idx.unwrap() < ip_private_idx.unwrap(),
            "geosite-cn 规则必须排在 ip_is_private 规则之前"
        );
    }

    #[test]
    fn test_custom_group_real_outbounds() {
        let outbounds = vec![make_node("🇯🇵 日本-极速-001"), make_node("🇭🇰 香港-极速-001")];
        let rules = vec![
            json!({
                "name": "日本优选", "enabled": true, "group_type": "selector",
                "match_type": "keyword", "keywords": ["日本", "JP"], "order": 0
            }),
            json!({
                "name": "空匹配组", "enabled": true, "group_type": "urltest",
                "match_type": "keyword", "keywords": ["不存在的关键词"], "order": 1
            }),
            json!({
                "name": "纯展示组", "enabled": true, "group_type": "virtual",
                "match_type": "keyword", "keywords": ["香港"], "order": 2
            }),
        ];
        let config = ConfigBuilder::new(outbounds)
            .with_custom_groups(rules)
            .build()
            .expect("build config 应该成功");

        let outs = config["outbounds"].as_array().unwrap();
        let jp = outs
            .iter()
            .find(|o| o.get("tag").and_then(|t| t.as_str()) == Some("custom-日本优选"))
            .expect("应生成 selector 自定义组");
        assert_eq!(jp.get("type").and_then(|t| t.as_str()), Some("selector"));
        let members = jp.get("outbounds").and_then(|o| o.as_array()).unwrap();
        assert!(members
            .iter()
            .any(|m| m.as_str() == Some("🇯🇵 日本-极速-001")));
        assert!(
            !members
                .iter()
                .any(|m| m.as_str() == Some("🇭🇰 香港-极速-001")),
            "关键词不匹配的节点不应入组"
        );

        assert!(
            outs.iter()
                .all(|o| o.get("tag").and_then(|t| t.as_str()) != Some("custom-空匹配组")),
            "空匹配组不应生成"
        );
        assert!(
            outs.iter()
                .all(|o| o.get("tag").and_then(|t| t.as_str()) != Some("custom-纯展示组")),
            "virtual 类型不进内核"
        );

        // proxy 主组应挂入自定义组 tag
        let proxy = outs
            .iter()
            .find(|o| o.get("tag").and_then(|t| t.as_str()) == Some("proxy"))
            .unwrap();
        let proxy_members = proxy.get("outbounds").and_then(|o| o.as_array()).unwrap();
        assert!(
            proxy_members
                .iter()
                .any(|m| m.as_str() == Some("custom-日本优选")),
            "自定义组应挂入 proxy 主组"
        );

        // 自定义组须排在实体节点之前（与其他策略组同区），否则在数百成员的
        // proxy 列表里沉底看不见
        let custom_idx = proxy_members
            .iter()
            .position(|m| m.as_str() == Some("custom-日本优选"))
            .unwrap();
        let node_idx = proxy_members
            .iter()
            .position(|m| m.as_str() == Some("🇯🇵 日本-极速-001"))
            .unwrap();
        assert!(custom_idx < node_idx, "自定义组应排在实体节点之前");
    }

    #[test]
    fn test_config_builder_dns_and_fake_node_filtering() {
        let outbounds = vec![
            ParsedOutbound {
                tag: "认准官网地址".to_string(),
                r#type: "vless".to_string(),
                server: Some("zf-tw1.9999231.xyz".to_string()),
                server_port: Some(500),
                raw_json: json!({ "type": "vless", "tag": "认准官网地址", "server": "zf-tw1.9999231.xyz", "server_port": 500, "uuid": "xxx" }),
            },
            ParsedOutbound {
                tag: "🇯🇵 日本-极速-001".to_string(),
                r#type: "vless".to_string(),
                server: Some("zf-jp.9999231.xyz".to_string()),
                server_port: Some(1004),
                raw_json: json!({ "type": "vless", "tag": "🇯🇵 日本-极速-001", "server": "zf-jp.9999231.xyz", "server_port": 1004, "uuid": "xxx" }),
            },
            ParsedOutbound {
                tag: "🇭🇰 香港-极速-001".to_string(),
                r#type: "vless".to_string(),
                server: Some("zf-hk.9999231.xyz".to_string()),
                server_port: Some(1001),
                raw_json: json!({ "type": "vless", "tag": "🇭🇰 香港-极速-001", "server": "zf-hk.9999231.xyz", "server_port": 1001, "uuid": "xxx" }),
            },
        ];

        let builder = ConfigBuilder::new(outbounds);
        let config = builder.build().expect("build config 应该成功");

        // 验证 DNS 配置
        let dns = config.get("dns").expect("应该包含 dns 配置");
        let servers = dns
            .get("servers")
            .and_then(|s| s.as_array())
            .expect("servers 应该存在");
        let local_srv = servers
            .iter()
            .find(|s| s.get("tag").and_then(|t| t.as_str()) == Some("local"))
            .expect("应该包含 local dns");
        assert_eq!(
            local_srv.get("type").and_then(|t| t.as_str()),
            Some("local")
        );
        assert!(
            local_srv.get("server").is_none(),
            "type: local 不应有 server 字段"
        );
        // 1.14.0 neighbor_domain：局域网单标签/.lan/.local 域名走系统邻居解析器
        assert_eq!(
            local_srv
                .get("neighbor_domain")
                .and_then(|n| n.as_array())
                .map(|a| a.len()),
            Some(3),
            "local dns 应包含 neighbor_domain 3 项"
        );

        // 节点域名专用解析器：bootstrap（国内直连 DoH，不经运营商递归、不经代理防回环）
        let bootstrap_srv = servers
            .iter()
            .find(|s| s.get("tag").and_then(|t| t.as_str()) == Some("bootstrap"))
            .expect("应该包含 bootstrap dns");
        assert_eq!(
            bootstrap_srv.get("type").and_then(|t| t.as_str()),
            Some("https")
        );
        assert_eq!(
            bootstrap_srv.get("server").and_then(|s| s.as_str()),
            Some("223.5.5.5")
        );
        assert!(
            bootstrap_srv.get("detour").is_none(),
            "bootstrap 不得 detour 经代理（用代理解析代理地址会回环）"
        );

        // 备用解析器：bootstrap-backup（默认 udp://114.114.114.114，厂商+通道双异构对冲负缓存与 DoH 冷启动负答）
        let backup_srv = servers
            .iter()
            .find(|s| s.get("tag").and_then(|t| t.as_str()) == Some("bootstrap-backup"))
            .expect("应该包含 bootstrap-backup dns");
        assert_eq!(
            backup_srv.get("type").and_then(|t| t.as_str()),
            Some("udp")
        );
        assert_eq!(
            backup_srv.get("server").and_then(|s| s.as_str()),
            Some("114.114.114.114")
        );
        assert!(
            backup_srv.get("detour").is_none(),
            "bootstrap-backup 不得 detour 经代理"
        );

        // Direct 模式 DNS 规则必须前置（TUN 下劫持的查询在 Direct 模式走 local，
        // 不依赖 detour=proxy 的 remote DoH——节点故障时直连解析不受影响）
        let dns_rules = dns
            .get("rules")
            .and_then(|r| r.as_array())
            .expect("dns rules 应存在");
        assert!(!dns_rules.is_empty());
        assert_eq!(
            dns_rules[0].get("clash_mode").and_then(|m| m.as_str()),
            Some("Direct"),
            "dns.rules 首条必须是 clash_mode:Direct→local"
        );
        assert_eq!(
            dns_rules[0].get("server").and_then(|s| s.as_str()),
            Some("local")
        );

        // 节点服务器域名规则：主备对冲链 + local 回退
        // （evaluate→bootstrap / 双 DoH 负答→backup / 仍负答→local / respond / 兜底）
        let domain_rules: Vec<&Value> = dns_rules
            .iter()
            .filter(|r| r.get("domain").is_some())
            .collect();
        assert_eq!(domain_rules.len(), 7, "节点域名应生成 7 条对冲链规则（含 local 回退）");
        assert_eq!(
            domain_rules[0].get("action").and_then(|a| a.as_str()),
            Some("evaluate")
        );
        assert_eq!(
            domain_rules[0].get("server").and_then(|s| s.as_str()),
            Some("bootstrap")
        );
        assert_eq!(
            domain_rules[1].get("action").and_then(|a| a.as_str()),
            Some("evaluate"),
            "备用 DoH 必须用 evaluate，确保失败后能继续走到 local 兜底"
        );
        assert_eq!(
            domain_rules[1]
                .get("response_rcode")
                .and_then(|s| s.as_str()),
            Some("NXDOMAIN"),
            "主解析器负缓存毒化时切备用"
        );
        assert_eq!(
            domain_rules[1].get("server").and_then(|s| s.as_str()),
            Some("bootstrap-backup")
        );
        assert_eq!(
            domain_rules[2].get("action").and_then(|a| a.as_str()),
            Some("evaluate"),
            "SERVFAIL 切备用 DoH 同样必须用 evaluate"
        );
        // 2026-10-20 实录回归：双 DoH 全部负答时必须回退 local（运营商递归）。
        // 机场节点域名（*.zf-all.9999231.xyz）只存在于运营商递归——DoH 全天
        // NXDOMAIN 而 local 全绿，无此回退时主内核节点全拨不通、守卫陷入
        // 故障转移风暴（66 秒 30 次切换）。
        assert_eq!(
            domain_rules[3].get("server").and_then(|s| s.as_str()),
            Some("local"),
            "双 DoH NXDOMAIN 后必须回退 local"
        );
        assert_eq!(
            domain_rules[3]
                .get("response_rcode")
                .and_then(|s| s.as_str()),
            Some("NXDOMAIN")
        );
        assert_eq!(
            domain_rules[4].get("server").and_then(|s| s.as_str()),
            Some("local"),
            "双 DoH SERVFAIL 后必须回退 local"
        );
        assert_eq!(
            domain_rules[4]
                .get("response_rcode")
                .and_then(|s| s.as_str()),
            Some("SERVFAIL")
        );
        assert_eq!(
            domain_rules[5].get("action").and_then(|a| a.as_str()),
            Some("respond"),
            "正常响应由 respond 采用主解析器答案"
        );
        assert_eq!(
            domain_rules[6].get("server").and_then(|s| s.as_str()),
            Some("bootstrap"),
            "兜底 route 必须在链尾防穿透"
        );

        // 主根域通配链（9999231.xyz）同样必须带 local 回退（轮换出的新子域
        // 未必在订阅快照里，DoH 未收录时 local 是唯一解析路径）
        let suffix_rules: Vec<&Value> = dns_rules
            .iter()
            .filter(|r| r.get("domain_suffix").is_some())
            .collect();
        assert!(!suffix_rules.is_empty(), "应生成主根域通配规则");
        let suffix_local: Vec<&&Value> = suffix_rules
            .iter()
            .filter(|r| {
                r.get("server").and_then(|s| s.as_str()) == Some("local")
                    && r.get("match_response") == Some(&json!(true))
            })
            .collect();
        assert_eq!(
            suffix_local.len(),
            2,
            "主根域通配链必须包含 NXDOMAIN/SERVFAIL 两条 local 回退"
        );

        // 验证 auto urltest 策略组中过滤了公告伪节点
        let outbounds_arr = config
            .get("outbounds")
            .and_then(|o| o.as_array())
            .expect("outbounds 应该存在");
        let auto_group = outbounds_arr
            .iter()
            .find(|o| o.get("tag").and_then(|t| t.as_str()) == Some("auto"))
            .expect("应该包含 auto 分组");
        let auto_nodes = auto_group
            .get("outbounds")
            .and_then(|n| n.as_array())
            .expect("auto 节点列表");
        let auto_tags: Vec<String> = auto_nodes
            .iter()
            .filter_map(|s| s.as_str().map(|v| v.to_string()))
            .collect();

        assert!(
            !auto_tags.contains(&"认准官网地址".to_string()),
            "auto 分组不应包含公告节点"
        );
        assert!(
            auto_tags.contains(&"🇯🇵 日本-极速-001".to_string()),
            "auto 分组应包含有效日本节点"
        );
        assert!(
            auto_tags.contains(&"🇭🇰 香港-极速-001".to_string()),
            "auto 分组应包含有效香港节点"
        );
    }

    #[test]
    fn test_config_builder_sing_box_1_14_check() {
        let outbounds = vec![make_node("🇯🇵 日本-极速-001"), make_node("🇭🇰 香港-极速-001")];
        // 1. Fake-IP 模式全量配置
        let config_fakeip = ConfigBuilder::new(outbounds.clone())
            .build()
            .expect("Fake-IP 配置构建应该成功");

        let tmp = std::env::temp_dir();
        let path_fakeip = tmp.join("test-singbox-fakeip-check.json");
        std::fs::write(
            &path_fakeip,
            serde_json::to_string_pretty(&config_fakeip).unwrap(),
        )
        .unwrap();

        // 2. Real-IP 模式全量配置
        let config_realip = ConfigBuilder::new(outbounds)
            .with_dns_mode("realip")
            .build()
            .expect("Real-IP 配置构建应该成功");
        let path_realip = tmp.join("test-singbox-realip-check.json");
        std::fs::write(
            &path_realip,
            serde_json::to_string_pretty(&config_realip).unwrap(),
        )
        .unwrap();

        // 查找项目内置 sidecar 二进制进行内核级合法性校验。
        // 不硬编码版本号（此前写死 sing-box-1.14.0，内核每次升级都要改测试代码；
        // 一旦漏改，`if exists()` 会静默跳过校验，最有价值的回归防线形同虚设）。
        // 复用 core_paths::resolve_core_binary（按 mtime 取最新的内核本体）——
        // 与运行时 SidecarManager 走同一解析逻辑，测试校验的就是实际会跑的那个二进制。
        let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        // resolve_core_binary 的候选目录含相对路径（相对 CWD），测试运行时 CWD
        // 不保证是仓库根，故先切到 manifest_dir 再解析，随后还原。
        let prev_cwd = std::env::current_dir().ok();
        std::env::set_current_dir(&manifest_dir).ok();
        let sidecar_bin = crate::core_paths::resolve_core_binary();
        if let Some(prev) = prev_cwd {
            let _ = std::env::set_current_dir(prev);
        }

        // 找不到内核时给出显式提示而非静默跳过——静默跳过会让这道
        // 最关键的回归防线（内核级配置校验）在 CI/新环境里形同虚设。
        let Some(sidecar_bin) = sidecar_bin else {
            panic!(
                "未找到 sing-box 内核二进制（已查找 {}）；\
                 请先执行 `npm run download:sing-box` 后再跑测试",
                manifest_dir.join("sidecar-bin").display()
            );
        };

        let out_fakeip = std::process::Command::new(&sidecar_bin)
            .args(["check", "-c", &path_fakeip.to_string_lossy()])
            .output()
            .expect("执行 sing-box check fakeip 应该成功");
        let stderr_fakeip = String::from_utf8_lossy(&out_fakeip.stderr);
        assert!(
            out_fakeip.status.success(),
            "sing-box check fakeip 必须成功（内核 {}），stderr: {}",
            sidecar_bin.display(),
            stderr_fakeip
        );

        let out_realip = std::process::Command::new(&sidecar_bin)
            .args(["check", "-c", &path_realip.to_string_lossy()])
            .output()
            .expect("执行 sing-box check realip 应该成功");
        let stderr_realip = String::from_utf8_lossy(&out_realip.stderr);
        assert!(
            out_realip.status.success(),
            "sing-box check realip 必须成功（内核 {}），stderr: {}",
            sidecar_bin.display(),
            stderr_realip
        );

        let _ = std::fs::remove_file(path_fakeip);
        let _ = std::fs::remove_file(path_realip);

        // 3. 域名形态远端 DoH（C1 回归）：remote server 为域名时必须自动补
        // domain_resolver（docs/dns/server/https.md:47），且真实内核 check 通过
        let config_domain_doh = ConfigBuilder::new(vec![make_node("🇯🇵 日本-001")])
            .with_dns("dns.google".to_string(), 5, true, false)
            .build()
            .expect("域名 DoH 配置构建应该成功");
        let remote = config_domain_doh["dns"]["servers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["tag"] == "remote")
            .unwrap()
            .clone();
        assert_eq!(remote["server"], "dns.google");
        assert_eq!(
            remote["domain_resolver"], "local",
            "域名形态 remote DoH 必须自动补 domain_resolver"
        );
        let path_domain = tmp.join("test-singbox-domain-doh-check.json");
        std::fs::write(
            &path_domain,
            serde_json::to_string_pretty(&config_domain_doh).unwrap(),
        )
        .unwrap();
        let out_domain = std::process::Command::new(&sidecar_bin)
            .args(["check", "-c", &path_domain.to_string_lossy(), "--disable-color"])
            .output()
            .expect("执行 sing-box check 域名 DoH 应该成功");
        assert!(
            out_domain.status.success(),
            "sing-box check 域名 DoH 必须成功，stderr: {}",
            String::from_utf8_lossy(&out_domain.stderr)
        );
        let _ = std::fs::remove_file(path_domain);
    }

    #[test]
    fn test_normalize_doh_host_and_remote_server() {
        // URL 形态剥离 scheme 与 path
        assert_eq!(normalize_doh_host("https://dns.google/dns-query"), "dns.google");
        assert_eq!(normalize_doh_host("http://1.1.1.1/dns-query"), "1.1.1.1");
        assert_eq!(normalize_doh_host("  dns.google  "), "dns.google");
        // IP 形态不补 domain_resolver；域名形态补 local
        let ip = canonical_remote_doh_server_value("8.8.8.8", Some("proxy"));
        assert!(ip.get("domain_resolver").is_none(), "IP 形态不得补 domain_resolver");
        assert_eq!(ip["detour"], "proxy");
        let domain = canonical_remote_doh_server_value("dns.google", None);
        assert_eq!(domain["domain_resolver"], "local");
        assert!(domain.get("detour").is_none());
        // 空串回退默认 8.8.8.8
        let empty = canonical_remote_doh_server_value("", Some("proxy"));
        assert_eq!(empty["server"], "8.8.8.8");
    }

    /// 构造测试用节点的辅助函数
    fn make_node(tag: &str) -> ParsedOutbound {
        ParsedOutbound {
            tag: tag.to_string(),
            r#type: "vless".to_string(),
            server: Some(format!("srv-{}.example.com", tag.len())),
            server_port: Some(443),
            raw_json: json!({ "type": "vless", "tag": tag, "server": "srv.example.com", "server_port": 443, "uuid": "xxx" }),
        }
    }

    #[test]
    fn test_tag_dedup_rename_suffix() {
        // 重名节点应追加 -2/-3 后缀去重，outbound tag 全局唯一
        let outbounds = vec![
            make_node("🇯🇵 日本-A"),
            make_node("🇯🇵 日本-A"),
            make_node("🇯🇵 日本-A"),
        ];
        let builder = ConfigBuilder::new(outbounds);
        let config = builder.build().expect("build config 应该成功");

        let outbound_tags: Vec<String> = config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o.get("tag").and_then(|t| t.as_str()).map(|s| s.to_string()))
            .collect();

        assert!(outbound_tags.contains(&"🇯🇵 日本-A".to_string()));
        assert!(outbound_tags.contains(&"🇯🇵 日本-A-2".to_string()));
        assert!(outbound_tags.contains(&"🇯🇵 日本-A-3".to_string()));

        // tag 全局唯一
        let mut sorted = outbound_tags.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            outbound_tags.len(),
            "outbound tag 必须全局唯一"
        );

        // urltest 分组引用的 tag 必须与实际节点 tag 一致（重命名后同步）
        let auto_group = config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o.get("tag").and_then(|t| t.as_str()) == Some("auto"))
            .unwrap();
        let auto_refs: Vec<String> = auto_group["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t.as_str().map(|s| s.to_string()))
            .collect();
        assert!(
            auto_refs.contains(&"🇯🇵 日本-A-2".to_string()),
            "urltest 引用需同步重命名后的 tag"
        );
    }

    #[test]
    fn test_reserved_tag_conflict_skipped() {
        // 与保留名 direct/block/proxy/auto/balance/{region}-auto 冲突的节点应被跳过
        let outbounds = vec![
            make_node("direct"),
            make_node("auto"),
            make_node("HK-auto"),
            make_node("🇭🇰 香港-真实-001"),
        ];
        let builder = ConfigBuilder::new(outbounds);
        let config = builder.build().expect("build config 应该成功");

        let outbound_tags: Vec<&str> = config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o.get("tag").and_then(|t| t.as_str()))
            .collect();

        // direct/auto 只应出现一次（内置出站），冲突节点不会产生同名第二份
        assert_eq!(outbound_tags.iter().filter(|t| **t == "direct").count(), 1);
        assert_eq!(outbound_tags.iter().filter(|t| **t == "auto").count(), 1);
        // "HK-auto" 节点被跳过，不会与地区 urltest 分组 tag 冲突
        let hk_auto_count = outbound_tags.iter().filter(|t| **t == "HK-auto").count();
        assert!(
            hk_auto_count <= 1,
            "HK-auto 若存在只能是 urltest 分组，不能有同名节点出站"
        );
        // 真实节点保留
        assert!(outbound_tags.contains(&"🇭🇰 香港-真实-001"));
    }

    #[test]
    fn test_auto_group_disabled_skips_region_groups() {
        // 关闭自动分组：不生成 {region}-auto 组，proxy/balance 成员也不含它们
        let outbounds = vec![
            make_node("🇭🇰 香港-001"),
            make_node("🇯🇵 日本-001"),
            make_node("🇺🇸 美国-001"),
        ];
        let config = ConfigBuilder::new(outbounds)
            .with_auto_group(false)
            .build()
            .expect("build config 应该成功");

        let outbounds_arr = config["outbounds"].as_array().unwrap();
        let tags: Vec<&str> = outbounds_arr
            .iter()
            .filter_map(|o| o.get("tag").and_then(|t| t.as_str()))
            .collect();
        // 没有任何地区组出站
        assert!(
            !tags.iter().any(|t| t.ends_with("-auto") && *t != "auto"),
            "关闭自动分组后不应存在地区组: {:?}",
            tags
        );
        // proxy / balance 成员不含地区组
        for group_tag in ["proxy", "balance"] {
            let group = outbounds_arr
                .iter()
                .find(|o| o.get("tag").and_then(|t| t.as_str()) == Some(group_tag))
                .expect("组应存在");
            let members: Vec<&str> = group["outbounds"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|v| v.as_str())
                .collect();
            assert!(
                !members.iter().any(|m| m.ends_with("-auto") && *m != "auto"),
                "{} 成员不应含地区组: {:?}",
                group_tag,
                members
            );
        }
        // 真实节点仍全部在 auto 里
        let auto = outbounds_arr
            .iter()
            .find(|o| o.get("tag").and_then(|t| t.as_str()) == Some("auto"))
            .expect("auto 组应存在");
        let auto_members: Vec<&str> = auto["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(auto_members.len(), 3, "auto 应仍含全部节点");
    }

    #[test]
    fn test_auto_group_enabled_by_default_generates_region_groups() {
        // 默认（开启）行为不变：地区组照常生成
        let outbounds = vec![make_node("🇭🇰 香港-001"), make_node("🇯🇵 日本-001")];
        let config = ConfigBuilder::new(outbounds)
            .build()
            .expect("build config 应该成功");
        let tags: Vec<&str> = config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o.get("tag").and_then(|t| t.as_str()))
            .collect();
        assert!(tags.contains(&"HK-auto"), "默认应生成 HK-auto");
        assert!(tags.contains(&"JP-auto"), "默认应生成 JP-auto");
    }

    #[test]
    fn test_dns_route_gating_consistent() {
        // geosite_cn_path 指向不存在的文件时：DNS 规则与 route rule-set 均不引用 geosite-cn
        let outbounds = vec![make_node("🇯🇵 日本-001")];
        let builder = ConfigBuilder::new(outbounds).with_local_rule_sets(
            Some("/nonexistent/geosite-cn.srs".to_string()),
            Some("/nonexistent/geoip-cn.srs".to_string()),
        );
        let config = builder.build().expect("build config 应该成功");

        let dns_rules = config["dns"]["rules"].as_array().unwrap();
        let dns_refs_geosite = dns_rules.iter().any(|r| {
            r.get("rule_set")
                .and_then(|rs| rs.as_array())
                .map(|arr| arr.iter().any(|i| i.as_str() == Some("geosite-cn")))
                .unwrap_or(false)
                || r.get("rule_set").and_then(|rs| rs.as_str()) == Some("geosite-cn")
        });
        let route_rule_sets: Vec<&str> = config["route"]
            .get("rule_set")
            .and_then(|rs| rs.as_array())
            .map(|arr| arr.iter().filter_map(|i| i.as_str()).collect())
            .unwrap_or_default();

        assert!(!dns_refs_geosite, "文件不存在时 DNS 不得引用 geosite-cn");
        assert!(
            !route_rule_sets.contains(&"geosite-cn"),
            "文件不存在时 route 不得注册 geosite-cn"
        );
    }

    #[test]
    fn test_route_rules_filter_invalid_outbound_and_expose_global() {
        let tags = ["direct", "proxy"]
            .into_iter()
            .map(str::to_string)
            .collect::<std::collections::HashSet<_>>();
        let rules = build_full_route_rules_filtered(true, true, Some(&tags));
        assert!(rules.iter().any(|rule| {
            rule.get("clash_mode").and_then(|mode| mode.as_str()) == Some("global")
                && rule.get("outbound").and_then(|outbound| outbound.as_str()) == Some("proxy")
        }));
        assert!(rules.iter().all(|rule| {
            rule.get("outbound").and_then(|outbound| outbound.as_str()) != Some("default")
        }));

        let no_direct = ["proxy"]
            .into_iter()
            .map(str::to_string)
            .collect::<std::collections::HashSet<_>>();
        let rules = build_full_route_rules_filtered(true, true, Some(&no_direct));
        assert!(!rules.iter().any(|rule| {
            rule.get("outbound").and_then(|outbound| outbound.as_str()) == Some("direct")
        }));
    }

    #[test]
    fn test_custom_groups_are_selectors_without_probing() {
        // 2026-09-28 探测面改造：自定义组三种类型（selector/urltest/balance）
        // 统一降级为 selector。组成员本就取自 auto 池，保留 urltest 只会让同一批
        // 节点再被探一轮（实测 custom-Gemini可用 65 成员 ≈ 每轮 65 次冗余探测）。
        // 「组内自动选最快」改由 AutoSelector 驱动，group_configs 的
        // url/interval/tolerance 因此不再写入配置。
        let config = ConfigBuilder::new(vec![make_node("日本节点")])
            .with_custom_groups(vec![
                json!({
                    "name": "jp", "enabled": true, "group_type": "urltest",
                    "match_type": "keyword", "keywords": ["日本"]
                }),
                json!({
                    "name": "balance", "enabled": true, "group_type": "balance",
                    "match_type": "keyword", "keywords": ["日本"]
                }),
            ])
            .build()
            .expect("build config 应该成功");
        let outbounds = config["outbounds"].as_array().unwrap();
        let jp = outbounds.iter().find(|o| o["tag"] == "custom-jp").unwrap();
        let balance = outbounds
            .iter()
            .find(|o| o["tag"] == "custom-balance")
            .unwrap();
        for (name, g) in [("custom-jp", jp), ("custom-balance", balance)] {
            assert_eq!(g["type"], "selector", "{} 应为 selector", name);
            assert!(g.get("url").is_none(), "{} 不应带 url", name);
            assert!(g.get("interval").is_none(), "{} 不应带 interval", name);
            assert!(g.get("tolerance").is_none(), "{} 不应带 tolerance", name);
            assert_eq!(g["outbounds"], json!(["日本节点"]));
            // default 兜底：cache 无记录时不至于空组
            assert_eq!(g["default"], "日本节点");
        }
    }

    /// 地区识别：本订阅用 🇨🇳 前缀标注港台节点，中文关键词必须优先于国旗
    #[test]
    fn test_detect_region_prefers_cn_keyword_over_flag() {
        // 旧实现按国旗优先，会把下面 20 个节点误判为 CN
        assert_eq!(detect_region("🇨🇳 香港-极速-anytls-001"), "HK");
        assert_eq!(detect_region("🇨🇳 台湾-住宅家宽-anytls-001"), "TW");
        // 真正的中国大陆节点仍应判 CN
        assert_eq!(detect_region("🇨🇳 中国-直连-001"), "CN");
    }

    /// 地区识别：覆盖实测 372 节点订阅出现的国家
    #[test]
    fn test_detect_region_covers_real_subscription_countries() {
        let cases = [
            ("🇺🇸 美国-下载专用-anytls-001", "US"),
            ("🇸🇬 新加坡极速-anytls-001", "SG"),
            ("🇯🇵 日本-住宅家宽-anytls-001", "JP"),
            ("🇻🇳 越南-极速-anytls-001", "VN"),
            ("🇨🇦 加拿大-全解锁-anytls-001", "CA"),
            ("🇹🇷 土耳其-住宅家宽-anytls-001", "TR"),
            ("🇧🇷 巴西-住宅家宽-anytls-001", "BR"),
            ("🇸🇪 瑞典-住宅家宽-hy2-001", "SE"),
            ("🇲🇰 北马其顿-住宅家宽-anytls-001", "MK"),
            ("🇩🇪 德国-法兰克福-anytls-001", "DE"),
            ("🇳🇱 荷兰-阿姆斯特丹-anytls-001", "NL"),
        ];
        for (tag, want) in cases {
            assert_eq!(detect_region(tag), want, "{}", tag);
        }
    }

    /// 地区识别：英文 token 精确匹配，不得子串误命中
    #[test]
    fn test_detect_region_token_boundary() {
        assert_eq!(detect_region("US-Los Angeles-01"), "US");
        assert_eq!(detect_region("russia-01"), "RU", "russia 属 RU");
        // "us" 不得误匹配 "Russia"/"Australia" 中的子串
        assert_eq!(detect_region("Australia-01"), "AU");
        assert_ne!(detect_region("Russia-Moscow-01"), "US");
    }

    /// 地区识别：无法判定才落 OTHER
    #[test]
    fn test_detect_region_falls_back_to_other() {
        assert_eq!(detect_region("SKYLUMO.CC"), "OTHER");
        assert_eq!(detect_region("⚠️ 如果现在只能看到少数线路"), "OTHER");
    }

    /// 探测面改造的核心契约：生成的配置里**不再有任何 urltest 出站**。
    ///
    /// 这是本次改造收益的根——旧架构每轮 805 次探测全部来自 urltest 组
    /// （auto 370 + OTHER 295 + custom-Gemini 65 + 地区组 75），且都经主实例
    /// 发出，实测导致用户真实请求 15.2s 超时（338 次）。urltest 组归零后，
    /// 内核不再发任何健康检查，探测全部由独立进程的探测面承担。
    #[test]
    fn test_no_urltest_outbound_remains() {
        let config = ConfigBuilder::new(vec![
            make_node("🇺🇸 美国-极速-anytls-001"),
            make_node("🇯🇵 日本-住宅家宽-anytls-001"),
            make_node("🇹🇼 台湾-住宅家宽-anytls-001"),
        ])
        .with_custom_groups(vec![json!({
            "name": "Gemini可用", "enabled": true, "group_type": "urltest",
            "match_type": "keyword", "keywords": ["美国"]
        })])
        .build()
        .expect("build config 应该成功");

        let outbounds = config["outbounds"].as_array().unwrap();
        let urltests: Vec<&str> = outbounds
            .iter()
            .filter(|o| o["type"] == "urltest")
            .filter_map(|o| o["tag"].as_str())
            .collect();
        assert!(
            urltests.is_empty(),
            "配置中不应残留 urltest 出站（会重新发起健康检查），实际: {:?}",
            urltests
        );
        // auto / 地区组 / 自定义组都应为 selector
        for tag in ["auto", "balance", "custom-Gemini可用"] {
            let g = outbounds.iter().find(|o| o["tag"] == tag);
            if let Some(g) = g {
                assert_eq!(g["type"], "selector", "{} 应为 selector", tag);
            }
        }
    }

    /// auto 改 selector 后仍必须保留「default」兜底：
    /// cache_file 无记录（首次安装/清缓存）时，组不能没有默认出口。
    #[test]
    fn test_auto_selector_has_default_fallback() {
        let config = ConfigBuilder::new(vec![
            make_node("🇺🇸 美国-极速-anytls-001"),
            make_node("🇯🇵 日本-住宅家宽-anytls-001"),
        ])
        .build()
        .expect("build config 应该成功");
        let outbounds = config["outbounds"].as_array().unwrap();
        let auto = outbounds.iter().find(|o| o["tag"] == "auto").unwrap();
        assert_eq!(auto["type"], "selector");
        assert_eq!(
            auto["interrupt_exist_connections"], false,
            "auto 组应保持 interrupt_exist_connections=false，避免常规优选打断健康长连接"
        );
        let members = auto["outbounds"].as_array().unwrap();
        assert_eq!(members.len(), 2, "auto 成员应为全部有效节点");
        assert_eq!(
            auto["default"], members[0].as_str().unwrap(),
            "default 应指向首个成员，作为 cache 无记录时的兜底"
        );
    }

    #[test]
    fn test_patch_auto_selector_interrupt_setting_updates_legacy_config() {
        let mut outbounds = vec![
            json!({
                "type": "selector",
                "tag": "auto",
                "outbounds": ["n1", "n2"],
                "interrupt_exist_connections": true
            }),
            json!({
                "type": "selector",
                "tag": "proxy",
                "outbounds": ["auto", "n1"]
            }),
        ];
        assert!(patch_auto_selector_interrupt_setting(&mut outbounds));
        assert_eq!(outbounds[0]["interrupt_exist_connections"], false);
        assert!(outbounds[1].get("interrupt_exist_connections").is_none());
        // 幂等：再次修补返回 false
        assert!(!patch_auto_selector_interrupt_setting(&mut outbounds));
    }

    /// 地区组成员是 auto 成员的子集——这正是「组不再自己探测」的收益前提。
    #[test]
    fn test_region_groups_are_subsets_of_auto() {
        let config = ConfigBuilder::new(vec![
            make_node("🇺🇸 美国-极速-anytls-001"),
            make_node("🇺🇸 美国-住宅家宽-anytls-002"),
            make_node("🇯🇵 日本-住宅家宽-anytls-001"),
        ])
        .build()
        .expect("build config 应该成功");
        let outbounds = config["outbounds"].as_array().unwrap();
        let auto: std::collections::HashSet<&str> = outbounds
            .iter()
            .find(|o| o["tag"] == "auto")
            .unwrap()["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for o in outbounds.iter().filter(|o| o["type"] == "selector") {
            let tag = o["tag"].as_str().unwrap();
            if !tag.ends_with("-auto") || tag == "auto" {
                continue;
            }
            for m in o["outbounds"].as_array().unwrap() {
                let m = m.as_str().unwrap();
                assert!(
                    auto.contains(m),
                    "{} 的成员 {} 必须属于 auto（否则组成员永不被探测）",
                    tag,
                    m
                );
            }
        }
    }

    /// P0 回归（2026-09-27）：节点出站必须自带 domain_resolver，
    /// 且 route 上不得再有 default_domain_resolver——
    /// 后者会让出站解析绕过 dns.rules（详见 build() 阶段1 注释）。
    #[test]
    fn test_node_outbounds_bind_bootstrap_resolver() {
        let config = ConfigBuilder::new(vec![make_node("🇯🇵 日本-01")])
            .build()
            .expect("build config 应该成功");

        assert!(
            config["route"].get("default_domain_resolver").is_none(),
            "route 不得保留 default_domain_resolver（会使出站解析绕过 dns.rules）"
        );

        let outbounds = config["outbounds"].as_array().unwrap();
        let node = outbounds
            .iter()
            .find(|o| o["tag"] == "🇯🇵 日本-01")
            .expect("应包含节点出站");
        assert_eq!(
            node["domain_resolver"],
            canonical_node_domain_resolver(),
            "节点出站必须显式绑定带 20s 短 TTL、禁用乐观缓存与 3s timeout 的 bootstrap（直连 DoH）"
        );
        assert_eq!(
            node["connect_timeout"],
            DEFAULT_NODE_CONNECT_TIMEOUT,
            "节点出站必须设置 4s connect_timeout，低于 Go 客户端默认 10s TLSHandshakeTimeout"
        );

        let direct = outbounds
            .iter()
            .find(|o| o["tag"] == "direct")
            .expect("应包含 direct 出站");
        assert_eq!(
            direct["domain_resolver"], "local",
            "direct 同样必须自带解析器"
        );
    }

    /// P1 回归（2026-09-27）：balance 组改为 selector，
    /// 每轮 urltest 探测请求数应从「auto + balance 全量重复」降为单份。
    #[test]
    fn test_balance_group_is_selector_without_probing() {
        let config = ConfigBuilder::new(vec![
            make_node("🇯🇵 日本-01"),
            make_node("🇺🇸 美国-01"),
        ])
        .build()
        .expect("build config 应该成功");

        let outbounds = config["outbounds"].as_array().unwrap();
        let balance = outbounds
            .iter()
            .find(|o| o["tag"] == "balance")
            .expect("应包含 balance 组");

        assert_eq!(
            balance["type"], "selector",
            "balance 不应再是 urltest（会与 auto 重复发探测）"
        );
        assert_eq!(balance["default"], "auto", "默认仍走全局最优");
        // selector 不发健康检查，故不应带 urltest 专属字段
        for field in ["url", "interval", "tolerance", "idle_timeout"] {
            assert!(
                balance.get(field).is_none(),
                "selector 组不应携带 urltest 字段 {field}"
            );
        }

        // 探测总量断言：urltest 组数应只剩 auto + 各地区组，
        // 不再出现与 auto 成员完全相同的第二个全量组。
        let auto_members: Vec<&str> = outbounds
            .iter()
            .find(|o| o["tag"] == "auto")
            .and_then(|o| o["outbounds"].as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
            .expect("auto 组应存在");
        let balance_members: Vec<&str> = balance["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_ne!(
            balance_members, auto_members,
            "balance 成员不应与 auto 完全相同（那正是重复探测的根因）"
        );
    }

    /// P1 回归（2026-09-27）：应用级流量统计依赖 ClashAPI processPath，
    /// 而内核仅在 needFindProcess 时才做进程搜索。
    #[test]
    fn test_route_enables_find_process_for_app_traffic() {
        let config = ConfigBuilder::new(vec![make_node("🇯🇵 日本-01")])
            .build()
            .expect("build config 应该成功");
        assert_eq!(
            config["route"]["find_process"], true,
            "必须开启 find_process，否则无 App-Matrix 规则时 processPath 恒空"
        );
    }

    #[test]
    fn test_config_builder_sanitizes_hyphen_server_ports() {
        let node = ParsedOutbound {
            tag: "hy2-node".to_string(),
            r#type: "hysteria2".to_string(),
            server: Some("h2.example.com".to_string()),
            server_port: None,
            raw_json: json!({
                "type": "hysteria2",
                "tag": "hy2-node",
                "server": "h2.example.com",
                "password": "pw",
                "server_ports": ["30000-40000"]
            }),
        };
        let config = ConfigBuilder::new(vec![node])
            .build()
            .expect("build config 应该成功");
        let node_out = config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["tag"] == "hy2-node")
            .expect("hy2-node 应该在 outbounds 中");
        assert_eq!(node_out["server_ports"][0], "30000:40000");
        assert!(node_out.get("server_port").is_none());
    }

    #[test]
    fn test_self_process_rule_scoped_to_tun_inbound() {
        let rules = build_full_route_rules_filtered(true, true, None);
        let self_rule = rules
            .iter()
            .find(|r| {
                r.get("process_name")
                    .and_then(|p| p.as_array())
                    .map(|arr| arr.iter().any(|name| name == "Auroweave"))
                    .unwrap_or(false)
            })
            .expect("必须存在 Auroweave 自身进程保护规则");

        assert_eq!(
            self_rule.get("inbound").and_then(|i| i.as_array()),
            Some(&vec![json!("tun-in")]),
            "自身进程保护规则必须严格限定在 tun-in 入站，绝不能拦截 mixed 代理"
        );
        assert_eq!(self_rule["outbound"], "direct");
    }

    #[test]
    fn test_build_dns_rules_with_custom_direct_domains_before_fakeip_and_v2() {
        use crate::commands::routing::CustomRuleItem;

        let custom_rules = vec![
            CustomRuleItem {
                id: "1".to_string(),
                name: None,
                rule_type: "domain".to_string(),
                payload: "direct.example.com".to_string(),
                outbound_tag: "direct".to_string(),
                enabled: true,
                description: None,
            },
            CustomRuleItem {
                id: "2".to_string(),
                name: None,
                rule_type: "domain_suffix".to_string(),
                payload: "direct-suffix.com".to_string(),
                outbound_tag: "direct".to_string(),
                enabled: true,
                description: None,
            },
            CustomRuleItem {
                id: "3".to_string(),
                name: None,
                rule_type: "domain_keyword".to_string(),
                payload: "direct-keyword".to_string(),
                outbound_tag: "direct".to_string(),
                enabled: true,
                description: None,
            },
            CustomRuleItem {
                id: "4".to_string(),
                name: None,
                rule_type: "domain_regex".to_string(),
                payload: "^direct.*\\.com$".to_string(),
                outbound_tag: "direct".to_string(),
                enabled: true,
                description: None,
            },
            // 以下规则不应进入 dns.rules
            CustomRuleItem {
                id: "5".to_string(),
                name: None,
                rule_type: "ip_cidr".to_string(),
                payload: "1.1.1.1/32".to_string(),
                outbound_tag: "direct".to_string(),
                enabled: true,
                description: None,
            },
            CustomRuleItem {
                id: "6".to_string(),
                name: None,
                rule_type: "domain".to_string(),
                payload: "proxy.example.com".to_string(),
                outbound_tag: "proxy".to_string(),
                enabled: true,
                description: None,
            },
            CustomRuleItem {
                id: "7".to_string(),
                name: None,
                rule_type: "domain".to_string(),
                payload: "disabled.example.com".to_string(),
                outbound_tag: "direct".to_string(),
                enabled: false,
                description: None,
            },
        ];

        let rules = build_dns_rules_with_custom(
            &["server.example.com".to_string()],
            true,
            true,
            true,
            true,
            &custom_rules,
        );

        // 验证 4 类 direct 规则均存在且 action: route, server: local
        let domain_rule_idx = rules.iter().position(|r| {
            r.get("domain")
                .and_then(|d| d.as_array())
                .is_some_and(|arr| arr.iter().any(|v| v == "direct.example.com"))
                && r.get("action") == Some(&json!("route"))
                && r.get("server") == Some(&json!("local"))
        }).expect("应存在 direct domain 规则且指向 local");

        let suffix_rule_idx = rules.iter().position(|r| {
            r.get("domain_suffix")
                .and_then(|d| d.as_array())
                .is_some_and(|arr| arr.iter().any(|v| v == "direct-suffix.com"))
                && r.get("action") == Some(&json!("route"))
                && r.get("server") == Some(&json!("local"))
        }).expect("应存在 direct domain_suffix 规则且指向 local");

        let keyword_rule_idx = rules.iter().position(|r| {
            r.get("domain_keyword")
                .and_then(|d| d.as_array())
                .is_some_and(|arr| arr.iter().any(|v| v == "direct-keyword"))
                && r.get("action") == Some(&json!("route"))
                && r.get("server") == Some(&json!("local"))
        }).expect("应存在 direct domain_keyword 规则且指向 local");

        let regex_rule_idx = rules.iter().position(|r| {
            r.get("domain_regex")
                .and_then(|d| d.as_array())
                .is_some_and(|arr| arr.iter().any(|v| v == "^direct.*\\.com$"))
                && r.get("action") == Some(&json!("route"))
                && r.get("server") == Some(&json!("local"))
        }).expect("应存在 direct domain_regex 规则且指向 local");

        // 验证排在 smart_v2 的 evaluate 之前
        let v2_evaluate_idx = rules.iter().position(|r| {
            r.get("action") == Some(&json!("evaluate")) && r.get("server") == Some(&json!("local"))
        }).expect("应存在 v2 evaluate 规则");

        // 验证排在 fakeip 规则之前
        let fakeip_idx = rules.iter().position(|r| {
            r.get("server") == Some(&json!("fakeip"))
        }).expect("应存在 fakeip 规则");

        assert!(domain_rule_idx < v2_evaluate_idx);
        assert!(suffix_rule_idx < v2_evaluate_idx);
        assert!(keyword_rule_idx < v2_evaluate_idx);
        assert!(regex_rule_idx < v2_evaluate_idx);
        assert!(domain_rule_idx < fakeip_idx);
        assert!(suffix_rule_idx < fakeip_idx);
        assert!(keyword_rule_idx < fakeip_idx);
        assert!(regex_rule_idx < fakeip_idx);

        // 验证 proxy/disabled/ip_cidr 规则不进入 dns.rules
        for r in &rules {
            if let Some(d) = r.get("domain").and_then(|d| d.as_array()) {
                assert!(!d.iter().any(|v| v == "proxy.example.com"));
                assert!(!d.iter().any(|v| v == "disabled.example.com"));
            }
            assert!(r.get("ip_cidr").is_none());
        }
    }

    #[test]
    fn test_sync_custom_groups_adds_updates_and_removes() {
        let mut outbounds = vec![
            json!({ "type": "direct", "tag": "direct" }),
            json!({ "type": "selector", "tag": "proxy", "outbounds": ["auto", "🇯🇵 日本-1", "🇺🇸 美国-1"], "default": "auto" }),
            json!({ "type": "selector", "tag": "auto", "outbounds": ["🇯🇵 日本-1", "🇺🇸 美国-1"] }),
            json!({ "type": "vless", "tag": "🇯🇵 日本-1" }),
            json!({ "type": "vless", "tag": "🇺🇸 美国-1" }),
        ];
        let mut unlock_state = HashMap::new();
        unlock_state.insert("🇯🇵 日本-1".to_string(), json!({ "gemini": "yes" }));

        let rules_v1 = vec![json!({
            "name": "Gemini可用",
            "enabled": true,
            "group_type": "urltest",
            "match_type": "unlock",
            "unlock": { "service": "gemini", "status": "yes" }
        })];
        assert!(sync_custom_groups_in_outbounds(
            &mut outbounds,
            &rules_v1,
            &unlock_state
        ));
        assert!(
            !sync_custom_groups_in_outbounds(&mut outbounds, &rules_v1, &unlock_state),
            "幂等重复同步不应返回修改"
        );
        let gemini_v1 = outbounds
            .iter()
            .find(|o| o["tag"] == "custom-Gemini可用")
            .expect("应新增 unlock 自定义组");
        assert_eq!(gemini_v1["outbounds"], json!(["🇯🇵 日本-1"]));
        assert_eq!(
            outbounds
                .iter()
                .find(|o| o["tag"] == "proxy")
                .unwrap()["outbounds"],
            json!(["auto", "custom-Gemini可用", "🇯🇵 日本-1", "🇺🇸 美国-1"])
        );

        // 解锁结果变化：美国节点变为 yes，日本节点失效 -> 现有组原地更新成员与 default
        unlock_state.insert("🇯🇵 日本-1".to_string(), json!({ "gemini": "no" }));
        unlock_state.insert("🇺🇸 美国-1".to_string(), json!({ "gemini": "yes" }));
        assert!(sync_custom_groups_in_outbounds(
            &mut outbounds,
            &rules_v1,
            &unlock_state
        ));
        let gemini_v2 = outbounds
            .iter()
            .find(|o| o["tag"] == "custom-Gemini可用")
            .unwrap();
        assert_eq!(gemini_v2["outbounds"], json!(["🇺🇸 美国-1"]));
        assert_eq!(gemini_v2["default"], "🇺🇸 美国-1");

        // 规则关闭后应同步清理出站本体及 proxy 引用
        let rules_v3 = vec![json!({
            "name": "Gemini可用",
            "enabled": false,
            "group_type": "urltest",
            "match_type": "unlock",
            "unlock": { "service": "gemini", "status": "yes" }
        })];
        assert!(sync_custom_groups_in_outbounds(
            &mut outbounds,
            &rules_v3,
            &unlock_state
        ));
        assert!(outbounds.iter().all(|o| o["tag"] != "custom-Gemini可用"));
        assert_eq!(
            outbounds
                .iter()
                .find(|o| o["tag"] == "proxy")
                .unwrap()["outbounds"],
            json!(["auto", "🇯🇵 日本-1", "🇺🇸 美国-1"])
        );
    }

    #[test]
    fn test_apply_node_dial_defaults_upgrades_legacy_bootstrap_and_preserves_custom() {
        let mut legacy = json!({ "type": "anytls", "tag": "n1", "domain_resolver": "bootstrap" });
        assert!(apply_node_dial_defaults(&mut legacy, None, true));
        assert_eq!(legacy["domain_resolver"], canonical_node_domain_resolver());
        assert_eq!(legacy["connect_timeout"], DEFAULT_NODE_CONNECT_TIMEOUT);

        // 旧版对象形态（disable_cache: true）也应平滑升级为带短 TTL 与禁用乐观缓存的新形态
        let mut old_obj = json!({
            "type": "anytls",
            "tag": "n1_old",
            "domain_resolver": {
                "server": "bootstrap",
                "disable_cache": true,
                "timeout": "3s"
            },
            "connect_timeout": DEFAULT_NODE_CONNECT_TIMEOUT
        });
        assert!(apply_node_dial_defaults(&mut old_obj, None, true));
        assert_eq!(old_obj["domain_resolver"], canonical_node_domain_resolver());

        let mut custom = json!({
            "type": "vless",
            "tag": "n2",
            "domain_resolver": "local",
            "connect_timeout": "2s"
        });
        assert!(!apply_node_dial_defaults(&mut custom, None, true));
        assert_eq!(custom["domain_resolver"], "local");
        assert_eq!(custom["connect_timeout"], "2s");
    }

    #[test]
    fn test_hysteria2_defaults_to_conservative_bbr_when_unspecified() {
        let mut hy2 = json!({ "type": "hysteria2", "tag": "h1" });
        assert!(apply_node_dial_defaults(&mut hy2, None, true));
        assert_eq!(hy2["bbr_profile"], "conservative");
        assert_eq!(hy2["keep_alive_period"], "10s");
        assert_eq!(hy2["disable_path_mtu_discovery"], true);

        let mut hy2_explicit = json!({
            "type": "hysteria2",
            "tag": "h2",
            "domain_resolver": canonical_node_domain_resolver(),
            "connect_timeout": DEFAULT_NODE_CONNECT_TIMEOUT,
            "bbr_profile": "aggressive",
            "keep_alive_period": "20s",
            "disable_path_mtu_discovery": false
        });
        assert!(!apply_node_dial_defaults(&mut hy2_explicit, None, true));
        assert_eq!(hy2_explicit["bbr_profile"], "aggressive");
        assert_eq!(hy2_explicit["keep_alive_period"], "20s");
        assert_eq!(hy2_explicit["disable_path_mtu_discovery"], false);

        let mut hy2_brutal = json!({
            "type": "hysteria2",
            "tag": "h3",
            "domain_resolver": canonical_node_domain_resolver(),
            "connect_timeout": DEFAULT_NODE_CONNECT_TIMEOUT,
            "up_mbps": 100
        });
        assert!(apply_node_dial_defaults(&mut hy2_brutal, None, true));
        assert!(hy2_brutal.get("bbr_profile").is_none());
        assert_eq!(hy2_brutal["keep_alive_period"], "10s");
        assert_eq!(hy2_brutal["disable_path_mtu_discovery"], true);
    }

    #[test]
    fn test_custom_group_multi_select_match_types_and_unlock_logic() {
        let mut outbounds = vec![
            json!({ "type": "selector", "tag": "proxy", "outbounds": ["auto", "🇯🇵 日本-1", "🇺🇸 美国-1", "🇸🇬 新加坡-1"] }),
            json!({ "type": "urltest", "tag": "auto", "outbounds": ["🇯🇵 日本-1", "🇺🇸 美国-1", "🇸🇬 新加坡-1"] }),
            json!({ "type": "vless", "tag": "🇯🇵 日本-1" }),
            json!({ "type": "trojan", "tag": "🇺🇸 美国-1" }),
            json!({ "type": "vless", "tag": "🇸🇬 新加坡-1" }),
        ];

        let mut unlock_state = HashMap::new();
        unlock_state.insert(
            "🇯🇵 日本-1".to_string(),
            json!({ "gemini": "yes", "netflix": "risky" }),
        );
        unlock_state.insert(
            "🇺🇸 美国-1".to_string(),
            json!({ "gemini": "yes", "netflix": "yes" }),
        );
        unlock_state.insert(
            "🇸🇬 新加坡-1".to_string(),
            json!({ "gemini": "no", "netflix": "yes" }),
        );

        let rules = vec![
            // 多选 match_types (keyword + unlock) + AND + 多服务多状态
            json!({
                "id": "r1",
                "name": "日本或美国Gemini可用",
                "enabled": true,
                "match_type": "keyword",
                "match_types": ["keyword", "unlock"],
                "match_logic": "all",
                "group_type": "selector",
                "keywords": ["日本", "美国"],
                "pattern": "",
                "protocols": [],
                "unlock": {
                    "service": "gemini",
                    "status": "yes",
                    "services": ["gemini", "netflix"],
                    "statuses": ["yes", "risky"],
                    "service_mode": "all"
                }
            }),
            // 多选 match_types (protocol + unlock) + OR
            json!({
                "id": "r2",
                "name": "VLESS或Netflix全解锁",
                "enabled": true,
                "match_type": "protocol",
                "match_types": ["protocol", "unlock"],
                "match_logic": "any",
                "group_type": "selector",
                "keywords": [],
                "pattern": "",
                "protocols": ["vless"],
                "unlock": {
                    "service": "netflix",
                    "status": "yes",
                    "services": ["netflix"],
                    "statuses": ["yes"],
                    "service_mode": "all"
                }
            }),
        ];

        assert!(rule_has_unlock_match(&rules[0]));
        assert!(sync_custom_groups_in_outbounds(
            &mut outbounds,
            &rules,
            &unlock_state
        ));

        let g1 = outbounds
            .iter()
            .find(|o| o["tag"] == "custom-日本或美国Gemini可用")
            .unwrap();
        assert_eq!(g1["outbounds"], json!(["🇯🇵 日本-1", "🇺🇸 美国-1"]));

        let g2 = outbounds
            .iter()
            .find(|o| o["tag"] == "custom-VLESS或Netflix全解锁")
            .unwrap();
        assert_eq!(g2["outbounds"], json!(["🇯🇵 日本-1", "🇺🇸 美国-1", "🇸🇬 新加坡-1"]));
    }

    #[test]
    fn test_multi_payload_custom_rule_group_in_dns_and_route() {
        use crate::commands::routing::{parse_custom_rule_payloads, CustomRuleItem};

        // 1. 验证多分隔符与去重、# 注释清理、以及正则保留逗号
        let parsed = parse_custom_rule_payloads(
            "domain_suffix",
            "github.com\ngithubusercontent.com, ghcr.io # 容器镜像\ngithub.com；github.io",
        );
        assert_eq!(
            parsed,
            vec!["github.com", "githubusercontent.com", "ghcr.io", "github.io"]
        );

        let regex_parsed = parse_custom_rule_payloads(
            "domain_regex",
            "^[a-z]{1,3}\\.example\\.com$\n^api\\..+$",
        );
        assert_eq!(
            regex_parsed,
            vec!["^[a-z]{1,3}\\.example\\.com$", "^api\\..+$"]
        );

        // 2. 验证多域名直连规则进入 dns.rules local 数组
        let direct_group = vec![CustomRuleItem {
            id: "g-direct".to_string(),
            name: Some("内网与公司域名组".to_string()),
            rule_type: "domain_suffix".to_string(),
            payload: "corp.local\nintranet.example.com".to_string(),
            outbound_tag: "direct".to_string(),
            enabled: true,
            description: None,
        }];
        let dns_rules = build_dns_rules_with_custom(&[], false, false, false, true, &direct_group);
        let has_both_in_local = dns_rules.iter().any(|r| {
            r.get("server") == Some(&json!("local"))
                && r.get("domain_suffix")
                    .and_then(|v| v.as_array())
                    .is_some_and(|arr| {
                        arr.iter().any(|x| x == "corp.local")
                            && arr.iter().any(|x| x == "intranet.example.com")
                    })
        });
        assert!(has_both_in_local, "多域名直连组应全部注入 local DNS 规则");
    }
}
