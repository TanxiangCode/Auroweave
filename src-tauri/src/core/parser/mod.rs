/// 订阅解析器入口
/// 作者: TanXiang
///
/// 支持格式自动识别与转换：
/// 1. Sing-box JSON 原生配置/节点数组
/// 2. Clash / Mihomo YAML
/// 3. V2ray / Base64 (vmess://, vless://, ss://, trojan://, hy2://)
pub mod clash;
pub mod v2ray;
pub mod singbox;

use crate::error::AppError;
use serde::{Deserialize, Serialize};

/// 格式化后的统一 sing-box outbound 抽象
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ParsedOutbound {
    pub tag: String,
    pub r#type: String,
    pub server: Option<String>,
    pub server_port: Option<u16>,
    pub raw_json: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubscriptionFormat {
    SingboxJson,
    ClashYaml,
    Base64Uri,
    Unknown,
}

/// 自动检测格式并解析出 Outbound 列表
///
/// 各解析器依次尝试，失败时记录首个解析器的具体错误原因，
/// 在最终错误信息中携带，避免"解析失败"细节被逐层吞掉。
pub fn parse_subscription_content(content: &str) -> Result<(SubscriptionFormat, Vec<ParsedOutbound>), AppError> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err(AppError::Subscription("订阅内容为空".to_string()));
    }

    // 首个解析器的具体失败原因（最终错误中携带）
    let mut first_err: Option<String> = None;

    // 1. 尝试 Sing-box JSON
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        match singbox::parse_singbox_json(trimmed) {
            Ok(outbounds) => return Ok((SubscriptionFormat::SingboxJson, outbounds)),
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(format!("singbox JSON: {}", e));
                }
            }
        }
    }

    // 2. 尝试 Clash YAML
    if trimmed.contains("proxies:") || trimmed.contains("Proxy:") {
        match clash::parse_clash_yaml(trimmed) {
            Ok(outbounds) => return Ok((SubscriptionFormat::ClashYaml, outbounds)),
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(format!("clash YAML: {}", e));
                }
            }
        }
    }

    // 3. 尝试 Base64 / URI 列表（失败不产生有意义的错误信息，跳过记录）
    if let Ok(outbounds) = v2ray::parse_v2ray_base64(trimmed) {
        if !outbounds.is_empty() {
            return Ok((SubscriptionFormat::Base64Uri, outbounds));
        }
    }

    // 兜底尝试 YAML
    match clash::parse_clash_yaml(trimmed) {
        Ok(outbounds) => {
            if !outbounds.is_empty() {
                return Ok((SubscriptionFormat::ClashYaml, outbounds));
            }
        }
        Err(e) => {
            if first_err.is_none() {
                first_err = Some(format!("clash YAML: {}", e));
            }
        }
    }

    let detail = first_err.unwrap_or_else(|| "所有解析器均未产出有效节点".to_string());
    Err(AppError::Subscription(format!("未知的订阅格式或解析失败（{}）", detail)))
}

/// 检查节点是否属于机场公告、流量信息、到期提示等非真实代理节点
///
/// 判定策略（宁可漏判公告节点，不可误杀真实节点）：
/// 1. 占位服务器地址 + 占位端口
/// 2. 强特征关键词：任意命中即判伪（"到期"、"剩余"、"流量"、"官网"、
///    "网址"、"发布"、"更新"、"订阅"、"expire"、"traffic"）
/// 3. 域名 TLD 结尾：tag 以 ".com"/".cc"/".org"/".net"/".xyz"/".top" 结尾
///    （要求出现在末尾，避免误杀名称中含 ".com" 的真实节点）
/// 4. 弱特征关键词分两组，单组内命中 ≥2 个才判伪（单独出现不足以定性）
///    - 组1 社群/引导类：推荐、群、group、频道、channel、官方、关注、
///      认准、教程、请勿、通知、发布页
///    - 组2 状态/地址类：reset、remain、已用、套餐、有效、测速、阻断、
///      http://、https://
/// 5. 公告 Emoji 提示符开头
pub fn is_announcement_or_fake_node(tag: &str, server: Option<&str>, port: Option<u16>) -> bool {
    let lower_tag = tag.to_lowercase();

    // 1. 检查服务器地址是否为常见占位符
    if let Some(srv) = server {
        let trimmed_srv = srv.trim();
        if trimmed_srv == "1.1.1.1" || trimmed_srv == "127.0.0.1" || trimmed_srv == "0.0.0.0" || trimmed_srv == "240.0.0.1" {
            // 如果端口为 0 或 8888 / 1234 等非标准占位端口，判定为伪节点
            if let Some(p) = port {
                if p == 0 || p == 8888 || p == 1234 || p == 500 {
                    return true;
                }
            }
        }
    }

    // 2. 强特征关键词：单命中即判伪
    let strong_keywords = [
        "到期", "剩余", "流量", "官网", "网址",
        "发布", "更新", "订阅", "expire", "traffic",
    ];
    if strong_keywords.iter().any(|kw| lower_tag.contains(kw)) {
        return true;
    }

    // 3. 域名 TLD 类关键词：必须出现在 tag 末尾（trim 尾部空白后 ends_with 匹配），
    //    避免误杀名称中间含 ".com" 等字样的真实节点
    let trimmed_lower_tag = lower_tag.trim_end();
    let tld_keywords = [".com", ".cc", ".org", ".net", ".xyz", ".top"];
    if tld_keywords.iter().any(|kw| trimmed_lower_tag.ends_with(kw)) {
        return true;
    }

    // 4. 弱特征关键词分两组：单组内命中 >= 2 个才判伪
    //    组1: 社群/引流类词汇，组2: 状态/地址类词汇
    let group1 = [
        "推荐", "群", "group", "频道", "channel", "官方",
        "关注", "认准", "教程", "请勿", "通知", "发布页",
    ];
    let group2 = [
        "reset", "remain", "已用", "套餐", "有效",
        "测速", "阻断", "http://", "https://",
    ];
    let g1_hits = group1.iter().filter(|kw| lower_tag.contains(**kw)).count();
    if g1_hits >= 2 {
        return true;
    }
    let g2_hits = group2.iter().filter(|kw| lower_tag.contains(**kw)).count();
    if g2_hits >= 2 {
        return true;
    }

    // 5. 检查是否以特定 Emoji 提示符开头
    if tag.starts_with("⚠️") || tag.starts_with("📢") || tag.starts_with("📌") || tag.starts_with("ℹ️") {
        return true;
    }

    false
}

/// 判断 ParsedOutbound 是否为真实有效的代理节点
pub fn is_valid_proxy_node(out: &ParsedOutbound) -> bool {
    // 基础协议检查（snell 自 sing-box 1.14.0 起原生支持；wireguard 已在 sing-box 1.13+ 废弃 outbound 并升级为 endpoint，出站解析层暂不纳为独立出站）
    let valid_types = ["ss", "shadowsocks", "vmess", "vless", "trojan", "hysteria2", "hy2", "tuic", "socks", "http", "anytls", "snell", "hysteria"];
    if !valid_types.contains(&out.r#type.to_lowercase().as_str()) {
        return false;
    }

    !is_announcement_or_fake_node(&out.tag, out.server.as_deref(), out.server_port)
}

/// 规范化 sing-box outbound 中的 server_ports 端口范围列表。
///
/// 背景与官方规范（sing-box outbound/hysteria2）：
/// - sing-box 1.11+ 的 `server_ports` 字段要求元素必须为 `"start:end"` 格式的端口范围字符串，
///   或单个端口用 `"port:port"` 区间表示（单端口字符串如 `"8080"` 会直接被校验拒绝 `bad port range: 8080`）。
/// - 生态兼容性：
///   - 许多 Hysteria2 节点链接（v2ray 订阅生态）采用 `mport=30000-40000` 或 `mport=2080:3000,3001`。
///   - Mihomo/Clash 配置中的 ports 常见为 `"30000-40000"`、`"2080:3000"` 或端口序列 `[30000, 30001]`。
///
/// 规范化逻辑：
/// 1. 拆分：按逗号切分所有子项并 trim；
/// 2. 转换：
///    - 含 `:` 或 `-` 的区间（如 `30000-40000`、`2080:3000`）：解析出两端端口，若均为合法 1..=65535 端口，
///      排序后输出标准 `"min:max"` 格式；
///    - 单个端口（如 `8080`）：解析为合法 1..=65535 端口后，输出标准 `"8080:8080"` 区间格式；
/// 3. 过滤与容错：
///    - 丢弃非数字、端口为 0 或超限 (> 65535) 的脏数据项，并记录警告日志；
/// 4. 去重：保持原有顺序去重；
/// 5. 兜底：若所有项均非法导致结果为空，返回 None（便于调用方安全回退至单端口 server_port）。
pub fn normalize_server_ports<I, S>(inputs: I) -> Option<Vec<String>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut result = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for item in inputs {
        for part in item.as_ref().split(',') {
            let s = part.trim();
            if s.is_empty() {
                continue;
            }

            // 处理范围（冒号或短横线）
            let range_opt = if let Some((start_s, end_s)) = s.split_once(':').or_else(|| s.split_once('-')) {
                let start_res = start_s.trim().parse::<u16>();
                let end_res = end_s.trim().parse::<u16>();
                match (start_res, end_res) {
                    (Ok(start), Ok(end)) if start > 0 && end > 0 => {
                        let min_p = std::cmp::min(start, end);
                        let max_p = std::cmp::max(start, end);
                        Some(format!("{}:{}", min_p, max_p))
                    }
                    _ => {
                        log::warn!("[parser] 忽略非法的端口范围项: {}", s);
                        None
                    }
                }
            } else {
                // 单端口转换为区间
                match s.parse::<u16>() {
                    Ok(p) if p > 0 => Some(format!("{}:{}", p, p)),
                    _ => {
                        log::warn!("[parser] 忽略非法的单个端口项: {}", s);
                        None
                    }
                }
            };

            if let Some(range_str) = range_opt {
                if seen.insert(range_str.clone()) {
                    result.push(range_str);
                }
            }
        }
    }

    if result.is_empty() {
        None
    } else {
        Some(result)
    }
}

/// 从 WebSocket 请求路径中提取 0-RTT early data 参数，并剥离参数规范化路径（DRY 共享组件）。
///
/// 针对 Clash / Mihomo 中配置的 `ws-opts.path: "/?ed=2048"` 等格式：
/// - 提取 `ed=` 参数对应的字节数（如 `2048`）作为 `max_early_data`；
/// - 从路径中剔除 `ed=` 参数（例如 `"/?ed=2048"` 还原为 `"/"`，`"/ws?ed=2048"` 还原为 `"/ws"`，`"/ws?a=1&ed=2048"` 还原为 `"/ws?a=1"`）；
/// - 若提取成功，sing-box 需配套配置 `early_data_header_name: "Sec-WebSocket-Protocol"`。
pub fn extract_ws_early_data_from_path(raw_path: &str) -> (String, Option<u32>) {
    if !raw_path.contains("ed=") {
        return (raw_path.to_string(), None);
    }

    let (path_part, query_part) = match raw_path.split_once('?') {
        Some((p, q)) => (p, q),
        None => return (raw_path.to_string(), None),
    };

    let mut ed_val: Option<u32> = None;
    let mut remaining_query: Vec<&str> = Vec::new();

    for param in query_part.split('&') {
        if let Some(val_str) = param.strip_prefix("ed=") {
            if let Ok(n) = val_str.parse::<u32>() {
                if n > 0 {
                    ed_val = Some(n);
                    continue;
                }
            }
        }
        if !param.is_empty() {
            remaining_query.push(param);
        }
    }

    if ed_val.is_none() {
        return (raw_path.to_string(), None);
    }

    let cleaned_path = if remaining_query.is_empty() {
        if path_part.is_empty() {
            "/".to_string()
        } else {
            path_part.to_string()
        }
    } else {
        format!("{}?{}", if path_part.is_empty() { "/" } else { path_part }, remaining_query.join("&"))
    };

    (cleaned_path, ed_val)
}

/// 确保 outbound 的 server_ports 与 ws/httpupgrade 协议参数符合 sing-box 规范（DRY 共享组件）。
///
/// 1. 存量 ws / httpupgrade 节点的 ALPN 清洗修复：
///    当 transport.type 为 ws 或 httpupgrade 时，若 tls.alpn 包含 "h2"（如 ["h2", "http/1.1"]），
///    强制修正为 ["http/1.1"]，避免 Cloudflare 等 CDN 协商 h2 导致 WS 升级握手报 502 Bad Gateway；
/// 2. 存量 WebSocket 节点的 0-RTT Early Data 清洗修复：
///    若 transport.type == "ws" 且 path 中包含 ?ed=2048，自动剥离 path 并注入 max_early_data 与 early_data_header_name；
/// 3. Hysteria / Hysteria2 端口跳跃清洗：
///    若包含 server_ports，规范化为合法的 "min:max" 冒号区间并移除互斥的 server_port；
///    若全部非法，安全移除 server_ports，并尝试用 fallback_port 恢复单端口配置。
pub fn sanitize_outbound_server_ports(raw_json: &mut serde_json::Value, fallback_port: Option<u16>) {
    let Some(obj) = raw_json.as_object_mut() else { return; };

    // 1. 存量 ws / httpupgrade 节点的 ALPN 与 Early Data 清洗
    let is_ws_transport = obj.get("transport")
        .and_then(|t| t.get("type"))
        .and_then(|v| v.as_str())
        .map(|s| matches!(s, "ws" | "httpupgrade"))
        .unwrap_or(false);

    if is_ws_transport {
        if let Some(tls) = obj.get_mut("tls").and_then(|t| t.as_object_mut()) {
            if let Some(alpn) = tls.get("alpn").and_then(|a| a.as_array()) {
                let has_h2 = alpn.iter().any(|v| v.as_str() == Some("h2"));
                if has_h2 {
                    tls.insert("alpn".to_string(), serde_json::json!(["http/1.1"]));
                }
            }
        }

        // 存量 WebSocket 节点的 Early Data 清洗：若 path 包含 ?ed=2048，自动剥离并注入 max_early_data
        if let Some(transport) = obj.get_mut("transport").and_then(|t| t.as_object_mut()) {
            if transport.get("type").and_then(|v| v.as_str()) == Some("ws") {
                if let Some(raw_p) = transport.get("path").and_then(|p| p.as_str()).map(|s| s.to_string()) {
                    let (cleaned_path, ed_opt) = extract_ws_early_data_from_path(&raw_p);
                    if let Some(ed) = ed_opt {
                        transport.insert("path".to_string(), serde_json::json!(cleaned_path));
                        if !transport.contains_key("max_early_data") {
                            transport.insert("max_early_data".to_string(), serde_json::json!(ed));
                        }
                        if !transport.contains_key("early_data_header_name") {
                            transport.insert("early_data_header_name".to_string(), serde_json::json!("Sec-WebSocket-Protocol"));
                        }
                    }
                }
            }
        }
    }

    // 存量 anytls 节点的 ALPN 清洗：若误注入了旧默认的 ["h2", "http/1.1"]，将其移除以使用 sing-box 原生握手
    if obj.get("type").and_then(|v| v.as_str()) == Some("anytls") {
        if let Some(tls) = obj.get_mut("tls").and_then(|t| t.as_object_mut()) {
            if let Some(alpn) = tls.get("alpn").and_then(|a| a.as_array()) {
                if alpn.len() == 2 && alpn[0] == "h2" && alpn[1] == "http/1.1" {
                    tls.remove("alpn");
                }
            }
        }
    }

    // 2. 检查 server_ports
    let type_name = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if !matches!(type_name, "hysteria" | "hysteria2" | "hy2") && !obj.contains_key("server_ports") {
        return;
    }

    if let Some(sp) = obj.get("server_ports") {
        let seq: Option<Vec<String>> = match sp {
            serde_json::Value::Array(arr) => Some(
                arr.iter().filter_map(|x| match x {
                    serde_json::Value::String(s) => Some(s.clone()),
                    serde_json::Value::Number(n) => Some(n.to_string()),
                    _ => None,
                }).collect(),
            ),
            serde_json::Value::String(s) => Some(vec![s.clone()]),
            _ => None,
        };

        if let Some(ports) = seq.and_then(|p| normalize_server_ports(&p)) {
            obj.insert("server_ports".to_string(), serde_json::json!(ports));
            obj.remove("server_port");
        } else {
            obj.remove("server_ports");
            if !obj.contains_key("server_port") {
                if let Some(port) = fallback_port {
                    obj.insert("server_port".to_string(), serde_json::json!(port));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_announcement_or_fake_node() {
        assert!(is_announcement_or_fake_node("认准官网地址", Some("zf-tw1.9999231.xyz"), Some(500)));
        assert!(is_announcement_or_fake_node("SKYLUMO.CC", Some("zf-tw1.9999231.xyz"), Some(500)));
        assert!(is_announcement_or_fake_node("⚠️请勿全批量测速", Some("zf-tw1.9999231.xyz"), Some(500)));
        assert!(is_announcement_or_fake_node("套餐到期：永久有效", Some("zf-tw1.9999231.xyz"), Some(500)));
        assert!(is_announcement_or_fake_node("剩余流量：9999214.57 GB", Some("zf-tw1.9999231.xyz"), Some(500)));
        assert!(is_announcement_or_fake_node("⚠️ 如果现在只能看到少数线路", Some("1.1.1.1"), Some(8888)));

        // 真实节点不应判定为假节点
        assert!(!is_announcement_or_fake_node("🇨🇳 台湾-住宅家宽-001", Some("zf-tw1.9999231.xyz"), Some(1001)));
        assert!(!is_announcement_or_fake_node("🇯🇵 日本-极速-001", Some("zf-jp.9999231.xyz"), Some(1004)));
        assert!(!is_announcement_or_fake_node("🇺🇸 美国-下载专用-001", Some("zf-tw1.9999231.xyz"), Some(1002)));
    }

    #[test]
    fn test_fake_node_keyword_conservative() {
        // TLD 结尾匹配：域名形式结尾判伪
        assert!(is_announcement_or_fake_node("SKYLUMO.CC", Some("srv.example.com"), Some(443)));
        assert!(is_announcement_or_fake_node("官网 example.com", Some("srv.example.com"), Some(443)));

        // 名称中间含 ".com" 但不以之结尾的真实节点不应误杀
        assert!(!is_announcement_or_fake_node("IEPL-aws.com专线-东京-01", Some("srv.example.com"), Some(443)));

        // 单独弱关键词不足以判伪（避免误杀真实节点）
        assert!(!is_announcement_or_fake_node("香港-推荐线路-01", Some("srv.example.com"), Some(443)));
        assert!(!is_announcement_or_fake_node("新加坡-群组高速-01", Some("srv.example.com"), Some(443)));

        // 同组内两个弱关键词组合才判伪
        assert!(is_announcement_or_fake_node("推荐加入TG群", Some("srv.example.com"), Some(443)));
        assert!(is_announcement_or_fake_node("已用流量套餐查询", Some("srv.example.com"), Some(443)));

        // 强关键词单命中即判伪
        assert!(is_announcement_or_fake_node("距离到期还有7天", Some("srv.example.com"), Some(443)));
        assert!(is_announcement_or_fake_node("expire in 3 days", Some("srv.example.com"), Some(443)));
    }

    #[test]
    fn test_parse_subscription_content_carries_first_error() {
        // 格式非法但携带首个解析器的具体错误
        let result = parse_subscription_content("proxies: 123");
        assert!(result.is_err());
        let msg = format!("{}", result.err().unwrap());
        assert!(msg.contains("clash YAML"), "最终错误应携带首个解析器错误，实际: {}", msg);
    }

    #[test]
    fn test_normalize_server_ports() {
        // 1. 短横线范围规范化
        let r1 = normalize_server_ports(["30000-40000"]).unwrap();
        assert_eq!(r1, vec!["30000:40000"]);

        // 2. 冒号范围保持
        let r2 = normalize_server_ports(["2080:3000"]).unwrap();
        assert_eq!(r2, vec!["2080:3000"]);

        // 3. 逆序范围自动纠偏
        let r3 = normalize_server_ports(["40000-30000"]).unwrap();
        assert_eq!(r3, vec!["30000:40000"]);

        // 4. 单端口转换为区间
        let r4 = normalize_server_ports(["8080"]).unwrap();
        assert_eq!(r4, vec!["8080:8080"]);

        // 5. 逗号分隔与混合输入
        let r5 = normalize_server_ports(["2080:3000, 30000-40000, 8080"]).unwrap();
        assert_eq!(r5, vec!["2080:3000", "30000:40000", "8080:8080"]);

        // 6. 脏数据过滤与容错
        let r6 = normalize_server_ports(["abc", "0", "70000", "30000-40000", "100:0"]).unwrap();
        assert_eq!(r6, vec!["30000:40000"]);

        // 7. 全部非法返回 None
        let r7 = normalize_server_ports(["abc", "70000"]);
        assert!(r7.is_none());
    }

    #[test]
    fn test_sanitize_outbound_server_ports() {
        use serde_json::json;

        // 1. hy2 含有短横线 server_ports 时规范化并移除 server_port
        let mut raw = json!({
            "type": "hysteria2",
            "server": "example.com",
            "server_port": 443,
            "server_ports": ["30000-40000"]
        });
        sanitize_outbound_server_ports(&mut raw, Some(443));
        assert_eq!(raw["server_ports"][0], "30000:40000");
        assert!(raw.get("server_port").is_none());

        // 2. 全部非法时移除 server_ports 并恢复 fallback_port
        let mut bad_raw = json!({
            "type": "hysteria2",
            "server": "example.com",
            "server_ports": ["invalid-port"]
        });
        sanitize_outbound_server_ports(&mut bad_raw, Some(8443));
        assert!(bad_raw.get("server_ports").is_none());
        assert_eq!(bad_raw["server_port"], 8443);

        // 3. 非 hysteria 类型不受影响（除非是 ws 节点的 alpn）
        let mut vless_raw = json!({
            "type": "vless",
            "server": "example.com",
            "server_port": 443
        });
        sanitize_outbound_server_ports(&mut vless_raw, Some(443));
        assert_eq!(vless_raw["server_port"], 443);

        // 4. ws 节点存量数据中含有 h2 alpn 时，强制修正为 ["http/1.1"]
        let mut ws_raw = json!({
            "type": "vless",
            "server": "example.com",
            "server_port": 443,
            "transport": {
                "type": "ws",
                "path": "/test"
            },
            "tls": {
                "enabled": true,
                "server_name": "example.com",
                "alpn": ["h2", "http/1.1"]
            }
        });
        sanitize_outbound_server_ports(&mut ws_raw, Some(443));
        assert_eq!(ws_raw["tls"]["alpn"], json!(["http/1.1"]));

        // 5. ws 存量数据中含 ?ed=2048 时，剥离 path 并注入 max_early_data
        let mut ws_ed_raw = json!({
            "type": "vmess",
            "server": "example.com",
            "server_port": 443,
            "transport": {
                "type": "ws",
                "path": "/?ed=2048"
            }
        });
        sanitize_outbound_server_ports(&mut ws_ed_raw, Some(443));
        assert_eq!(ws_ed_raw["transport"]["path"], "/");
        assert_eq!(ws_ed_raw["transport"]["max_early_data"], 2048);
        assert_eq!(ws_ed_raw["transport"]["early_data_header_name"], "Sec-WebSocket-Protocol");
    }

    #[test]
    fn test_extract_ws_early_data_from_path() {
        assert_eq!(
            extract_ws_early_data_from_path("/?ed=2048"),
            ("/".to_string(), Some(2048))
        );
        assert_eq!(
            extract_ws_early_data_from_path("/ws?ed=2048"),
            ("/ws".to_string(), Some(2048))
        );
        assert_eq!(
            extract_ws_early_data_from_path("/ws?a=1&ed=2048"),
            ("/ws?a=1".to_string(), Some(2048))
        );
        assert_eq!(
            extract_ws_early_data_from_path("/ws?ed=2048&b=2"),
            ("/ws?b=2".to_string(), Some(2048))
        );
        assert_eq!(
            extract_ws_early_data_from_path("/regular/path"),
            ("/regular/path".to_string(), None)
        );
    }
}

