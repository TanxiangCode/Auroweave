//! 主实例、延迟测试、吞吐测试共用的节点解析策略。
//! 通过内核原生规则实现，服务模式退出桌面端后仍可运行。
use super::{config_builder as builder, parser::ParsedOutbound};
use crate::{commands::settings::AppSettings, error::AppError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashMap},
    hash::{Hash, Hasher},
    net::{IpAddr, UdpSocket},
    sync::{Mutex, OnceLock},
};

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    Primary,
    #[default]
    Adaptive,
    Parallel,
}

/// 新配置缺省为 auto，已保存的布尔开关保持原值。
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum DualStack {
    #[default]
    Auto,
    #[serde(untagged)]
    Fixed(bool),
}

impl DualStack {
    fn enabled(self) -> bool {
        match self {
            Self::Fixed(value) => value,
            Self::Auto => has_ipv6_route(crate::probe::scheduler::network_path()[1]),
        }
    }
}

// 系统选择的公网源地址只能说明存在路由。仅有本地地址时不额外查询 AAAA。
fn has_ipv6_route(source: Option<IpAddr>) -> bool {
    let Some(IpAddr::V6(ip)) = source else {
        return false;
    };
    let [first, second, ..] = ip.segments();
    first & 0xe000 == 0x2000 && (first, second) != (0x2001, 0xdb8)
}

fn same_server(a: &Value, b: &Value) -> bool {
    let a = a["server"].as_str().unwrap_or("").trim_end_matches('.');
    let b = b["server"].as_str().unwrap_or("").trim_end_matches('.');
    match (a.parse::<IpAddr>(), b.parse::<IpAddr>()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a.eq_ignore_ascii_case(b),
    }
}

const IN: &str = "aw-node-in";
const DNS: &str = "aw-node-dns";
const DNS_V4: &str = "aw-node-dns-v4-apps";

pub fn fingerprint(nodes: &[ParsedOutbound], settings: &AppSettings) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (
        super::test_core::node_fingerprint(nodes),
        settings.node_dns_policy,
        settings.node_dual_stack.enabled(),
        &settings.dns_bootstrap_doh,
        &settings.dns_bootstrap_backup_doh,
    )
        .hash(&mut h);
    h.finish()
}

static LOOPBACK_PORTS: OnceLock<Mutex<HashMap<u16, u16>>> = OnceLock::new();

/// 释放指定平面的节点 DNS 回环端口缓存（内核绑定失败或重建前调用，避免端口被占后死锁）
pub fn reset_loopback_port(plane: u16) {
    if let Some(lock) = LOOPBACK_PORTS.get() {
        let mut ports = lock.lock().unwrap_or_else(|e| e.into_inner());
        ports.remove(&plane);
    }
}

fn loopback_port(plane: u16) -> Result<u16, AppError> {
    let mut ports = LOOPBACK_PORTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(port) = ports.get(&plane) {
        return Ok(*port);
    }
    for _ in 0..16 {
        let addr = UdpSocket::bind(("127.0.0.1", 0))
            .and_then(|s| s.local_addr())
            .map_err(|e| AppError::Io(format!("分配节点 DNS 回环端口失败: {e}")))?;
        if !ports.values().any(|&p| p == addr.port()) {
            ports.insert(plane, addr.port());
            return Ok(addr.port());
        }
    }
    Err(AppError::Config("节点 DNS 端口冲突".into()))
}

fn list<'a>(v: &'a mut Value, k: &str) -> Result<&'a mut Vec<Value>, AppError> {
    if v[k].is_null() {
        v[k] = json!([]);
    }
    v[k].as_array_mut()
        .ok_or_else(|| AppError::Config(format!("{k} 必须为数组")))
}

pub fn configure(config: &mut Value, settings: &AppSettings, plane: u16) -> Result<(), AppError> {
    configure_resolved(config, settings, plane, settings.node_dual_stack.enabled())
}

fn configure_resolved(
    config: &mut Value,
    settings: &AppSettings,
    plane: u16,
    dual_stack: bool,
) -> Result<(), AppError> {
    list(config, "inbounds")?.retain(|v| v["tag"] != IN);
    let restore_v4 = list(&mut config["dns"], "servers")?
        .iter()
        .any(|v| v["tag"] == DNS_V4);
    let app_v4 = json!({"query_type":["AAAA"],"action":"predefined","rcode":"NOERROR"});
    if restore_v4 {
        config["dns"]["strategy"] = json!("ipv4_only");
        let rules = list(&mut config["dns"], "rules")?;
        if let Some(i) = rules.iter().position(|r| r == &app_v4) {
            rules.remove(i);
        }
    }
    list(&mut config["dns"], "servers")?.retain(|v| v["tag"] != DNS && v["tag"] != DNS_V4);
    for key in ["dns", "route"] {
        list(&mut config[key], "rules")?.retain(|v| v["inbound"] != json!([IN]));
    }
    let primary = builder::canonical_bootstrap_server(&settings.dns_bootstrap_doh);
    let backup = builder::canonical_bootstrap_backup_server(&settings.dns_bootstrap_backup_doh);
    let parallel = match settings.node_dns_policy {
        Policy::Primary => false,
        Policy::Adaptive => primary["type"] == "https" && backup["type"] == "https",
        Policy::Parallel => true,
    } && !same_server(&primary, &backup);
    let protect_v4 = parallel && dual_stack && config["dns"]["strategy"] == "ipv4_only";
    let server_tag = if protect_v4 { DNS_V4 } else { DNS };
    let mut names = BTreeSet::new();
    for out in list(config, "outbounds")? {
        let ty = out["type"].as_str().unwrap_or("");
        if !builder::is_proxy_node_outbound_type(ty) {
            continue;
        }
        // 保留配置编辑器显式指定的私有解析器，避免并行时向公共上游发送内网名称。
        let existing = &out["domain_resolver"];
        if existing
            .as_str()
            .or_else(|| existing["server"].as_str())
            .is_some_and(|server| !matches!(server, "bootstrap" | DNS | DNS_V4))
        {
            continue;
        }
        let tcp = matches!(
            ty,
            "http" | "socks" | "vmess" | "vless" | "trojan" | "shadowsocks" | "anytls" | "ssh"
        ) && out["transport"]["type"] != "quic"
            && out["network"] != "udp";
        let name = out["server"]
            .as_str()
            .unwrap_or("")
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if name.is_empty() || name.parse::<std::net::IpAddr>().is_ok() {
            continue;
        }
        let mut resolver = builder::canonical_node_domain_resolver();
        let public_name = name.contains('.')
            && !["local", "internal", "lan", "home.arpa", "localhost"]
                .iter()
                .any(|suffix| {
                    name == *suffix
                        || name
                            .strip_suffix(suffix)
                            .is_some_and(|prefix| prefix.ends_with('.'))
                });
        if parallel && public_name {
            names.insert(name);
            resolver["server"] = json!(server_tag);
        }
        if protect_v4 && !tcp {
            resolver["strategy"] = json!("ipv4_only");
        }
        if dual_stack && tcp {
            resolver["strategy"] = json!("prefer_ipv4");
            if out["fallback_delay"].is_null() {
                out["fallback_delay"] = json!("250ms");
            }
        } else if out["fallback_delay"] == "250ms"
            && out["domain_resolver"]["strategy"] == "prefer_ipv4"
        {
            out.as_object_mut().unwrap().remove("fallback_delay");
        }
        out["domain_resolver"] = resolver;
    }
    if names.is_empty() {
        return Ok(());
    }
    let port = loopback_port(plane)?;
    list(config, "inbounds")?.push(
        json!({"type":"direct","network":"udp","tag":IN,"listen":"127.0.0.1",
        "listen_port":port,"override_address":"127.0.0.1","override_port":53}),
    );
    list(&mut config["route"], "rules")?.insert(0, json!({"inbound":[IN],"action":"hijack-dns"}));
    list(&mut config["dns"], "servers")?
        .push(json!({"type":"udp","tag":server_tag,"server":"127.0.0.1","server_port":port}));
    let mut rules = vec![];
    for (tag, server, speculative) in [
        ("aw-primary", "bootstrap", false),
        ("aw-backup", "bootstrap-backup", true),
    ] {
        let evaluate = json!({"inbound":[IN],"domain":names,"query_type":["A","AAAA"],"action":"evaluate",
            "tag":tag,"server":server,"speculative":speculative,"timeout":"2s","disable_cache":true});
        rules.push(evaluate);
        rules.push(json!({"inbound":[IN],"match_response":tag,"response_rcode":"NOERROR","ip_accept_any":true,"action":"respond","race":true}));
    }
    rules.push(json!({"inbound":[IN],"action":"predefined","rcode":"SERVFAIL"}));
    // ipv4_only 会在 evaluate 之前拦截 AAAA。节点入口先处理，业务 DNS 保留原限制。
    if protect_v4 {
        config["dns"]["strategy"] = json!("prefer_ipv4");
        rules.push(app_v4);
    }
    list(&mut config["dns"], "rules")?.splice(0..0, rules);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_settings_use_adaptive_defaults_and_existing_overrides_round_trip() {
        let mut json = serde_json::to_value(AppSettings::default()).unwrap();
        for key in [
            "node_dual_stack",
            "node_dns_policy",
            "dns_bootstrap_backup_doh",
            "routing_profile",
            "close_connections_on_switch",
        ] {
            json.as_object_mut().unwrap().remove(key);
        }
        let settings: AppSettings = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(settings.node_dns_policy, Policy::Adaptive);
        assert_eq!(settings.node_dual_stack, DualStack::Auto);
        assert_eq!(
            settings.routing_profile,
            crate::probe::quality::Profile::Adaptive
        );
        assert!(!settings.close_connections_on_switch);
        assert_eq!(settings.dns_bootstrap_backup_doh, "https://doh.pub");
        assert_eq!(
            serde_json::to_value(&settings).unwrap()["node_dual_stack"],
            "auto"
        );
        for value in [true, false] {
            json["node_dual_stack"] = json!(value);
            json["node_dns_policy"] = json!("primary");
            json["routing_profile"] = json!("shadow");
            json["close_connections_on_switch"] = json!(true);
            let saved: AppSettings = serde_json::from_value(json.clone()).unwrap();
            assert_eq!(saved.node_dual_stack.enabled(), value);
            assert_eq!(
                serde_json::to_value(&saved).unwrap()["node_dual_stack"],
                value
            );
            assert_eq!(saved.node_dns_policy, Policy::Primary);
            assert_eq!(
                saved.routing_profile,
                crate::probe::quality::Profile::Shadow
            );
            assert!(saved.close_connections_on_switch);
        }
    }

    #[test]
    fn automatic_dns_requires_distinct_https_and_a_public_node_name() {
        let mut cfg = json!({"dns":{"strategy":"ipv4_only"},"outbounds":[
            {"type":"http","server":"a.test"}, {"type":"socks","server":"home.arpa"},
            {"type":"http","server":"foo.lan"}, {"type":"http","server":"127.0.0.1"},
            {"type":"http","server":"private.example","domain_resolver":{"server":"private-dns"}}]});
        let mut settings = AppSettings::default();
        configure_resolved(&mut cfg, &settings, 26, false).unwrap();
        assert_eq!(cfg["dns"]["rules"][0]["domain"], json!(["a.test"]));
        assert_eq!(cfg["outbounds"][0]["domain_resolver"]["server"], DNS);
        assert_eq!(
            cfg["outbounds"][1]["domain_resolver"]["server"],
            "bootstrap"
        );
        assert_eq!(
            cfg["outbounds"][2]["domain_resolver"]["server"],
            "bootstrap"
        );
        assert!(cfg["outbounds"][3]["domain_resolver"].is_null());
        assert_eq!(
            cfg["outbounds"][4]["domain_resolver"]["server"],
            "private-dns"
        );
        for (a, b) in [
            ("223.5.5.5", "udp://114.114.114.114"),
            ("tcp://1.1.1.1", "doh.pub"),
            ("DOH.pub.", "https://doh.pub"),
            ("2400::1", "2400:0:0::1"),
        ] {
            settings.dns_bootstrap_doh = a.into();
            settings.dns_bootstrap_backup_doh = b.into();
            configure_resolved(&mut cfg, &settings, 26, false).unwrap();
            assert_eq!(cfg["inbounds"], json!([]));
            assert_eq!(
                cfg["outbounds"][0]["domain_resolver"]["server"],
                "bootstrap"
            );
        }
    }

    #[test]
    fn auto_dual_stack_requires_global_route_and_supported_tcp_transport() {
        assert!(!has_ipv6_route(None));
        for source in [
            "127.0.0.1",
            "::",
            "::1",
            "fe80::1",
            "fd00::1",
            "2001:db8::1",
        ] {
            assert!(!has_ipv6_route(Some(source.parse().unwrap())));
        }
        assert!(has_ipv6_route(Some("2400::1".parse().unwrap())));
        let mut cfg = json!({"dns":{"strategy":"ipv4_only"},"outbounds":[
            {"type":"http","server":"a.test"}, {"type":"tuic","server":"b.test"},
            {"type":"vmess","server":"c.test","transport":{"type":"quic"}},
            {"type":"socks","server":"d.test","network":"udp"}]});
        let settings = AppSettings::default();
        configure_resolved(&mut cfg, &settings, 27, false).unwrap();
        let ipv4 = cfg.clone();
        assert!(ipv4["outbounds"][0]["fallback_delay"].is_null());
        configure_resolved(&mut cfg, &settings, 27, true).unwrap();
        assert_eq!(cfg["outbounds"][0]["fallback_delay"], "250ms");
        for i in 1..=3 {
            assert!(cfg["outbounds"][i]["fallback_delay"].is_null());
            assert_eq!(
                cfg["outbounds"][i]["domain_resolver"]["strategy"],
                "ipv4_only"
            );
        }
        configure_resolved(&mut cfg, &settings, 27, false).unwrap();
        assert_eq!(cfg, ipv4);
    }

    #[tokio::test]
    #[ignore = "需要内置 sing-box、Python 和 OpenSSL，仅使用临时回环服务"]
    async fn native_dns_lab() {
        use std::{
            io::Write,
            process::{Command, Stdio},
        };
        let names = [
            "ok", "slow", "nxdomain", "servfail", "empty", "drop", "slowonly", "bothfail",
            "onlyv6", "dual",
        ];
        let options = AppSettings::default();
        let mut config = json!({"dns":{"strategy":"ipv4_only"},"outbounds":names.map(|name|json!({"type":"http","server":format!("{name}.test"),"tag":name}))});
        // 在仅有 IPv4 的测试机上也模拟一条 IPv6 路由。
        configure_resolved(
            &mut config,
            &options,
            202,
            has_ipv6_route(Some("2400::1".parse().unwrap())),
        )
        .unwrap();
        let binary = std::path::Path::new("sidecar-bin/windows-x64/sing-box.exe");
        // 实际默认 DoH 只做配置检查，故障注入仍仅使用回环上游。
        for dual in [false, true] {
            let mut defaults = json!({
                "dns":{"strategy":"ipv4_only","servers":[
                    builder::canonical_bootstrap_server(&options.dns_bootstrap_doh),
                    builder::canonical_bootstrap_backup_server(&options.dns_bootstrap_backup_doh),
                    {"type":"local","tag":"local"}
                ]},
                "outbounds":[{"type":"http","server":"test.example","server_port":443,"tag":"test"}]
            });
            configure_resolved(&mut defaults, &options, 203, dual).unwrap();
            core_readiness::validate(binary, &serde_json::to_vec(&defaults).unwrap())
                .await
                .unwrap();
        }
        let minimal = json!({"inbounds":[{"tag":"mixed-in","type":"mixed","listen":"127.0.0.1","listen_port":28890}],
            "experimental":{"clash_api":{"external_controller":"127.0.0.1:29090","secret":"test-only"}},
            "outbounds":[{"tag":"direct","type":"direct"}]});
        core_readiness::validate(binary, &serde_json::to_vec(&minimal).unwrap())
            .await
            .unwrap();
        assert!(core_readiness::validate(
            binary,
            br#"{"outbounds":[{"type":"invalid-outbound"}]}"#
        )
        .await
        .is_err());
        let mut child = Command::new(std::env::var_os("PYTHON").unwrap_or_else(|| "python".into()))
            .args([
                "-I",
                "-S",
                "-u",
                "../docs/experiments/connection_lab.py",
                "--mode",
                "race",
                "--generated",
                "--rounds",
                "3",
            ])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(config.to_string().as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn explicit_parallel_is_isolated_reversible_and_stable() {
        let mut cfg = json!({"dns":{"strategy":"ipv4_only"},"outbounds":[{"type":"http","server":"a.test"},{"type":"tuic","server":"b.local"},{"type":"direct"}]});
        let mut options = AppSettings {
            dns_bootstrap_backup_doh: "udp://114.114.114.114".into(),
            ..Default::default()
        };
        configure(&mut cfg, &options, 20).unwrap();
        assert!(cfg["inbounds"].as_array().unwrap().is_empty());
        options.node_dns_policy = Policy::Parallel;
        options.node_dual_stack = DualStack::Fixed(true);
        configure(&mut cfg, &options, 20).unwrap();
        let first = cfg.clone();
        configure(&mut cfg, &options, 20).unwrap();
        assert_eq!(cfg, first);
        assert_eq!(cfg["dns"]["rules"][0]["domain"], json!(["a.test"]));
        assert_eq!(
            cfg["outbounds"][0]["domain_resolver"]["strategy"],
            "prefer_ipv4"
        );
        assert_eq!(
            cfg["outbounds"][1]["domain_resolver"]["server"],
            "bootstrap"
        );
        configure(&mut cfg, &options, 21).unwrap();
        assert_ne!(first["inbounds"], cfg["inbounds"]);
        options.node_dns_policy = Policy::Primary;
        options.node_dual_stack = DualStack::Fixed(false);
        configure(&mut cfg, &options, 21).unwrap();
        assert_eq!(cfg["dns"]["rules"], json!([]));
        assert_eq!(cfg["dns"]["strategy"], "ipv4_only");
        assert_eq!(
            cfg["outbounds"][0]["domain_resolver"],
            builder::canonical_node_domain_resolver()
        );
    }
}
