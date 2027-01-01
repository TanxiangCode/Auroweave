//! sing-box preflight and authenticated local readiness, shared by daemon and GUI.
use serde_json::Value;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::Command,
    time::timeout,
};

pub async fn validate(binary: &Path, config: &[u8]) -> Result<(), String> {
    let mut cmd = Command::new(binary);
    cmd.args(["--disable-color", "check", "-c", "stdin"])
        .env("ENABLE_DEPRECATED_MISSING_DOMAIN_RESOLVER", "true")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .stdout(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    let mut child = cmd.spawn().map_err(|e| format!("无法执行配置检查: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("无法传入候选配置")?;
    timeout(Duration::from_secs(10), async {
        let (write, out) = tokio::join!(
            async move {
                stdin.write_all(config).await?;
                stdin.shutdown().await
            },
            child.wait_with_output()
        );
        let out = out.map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!(
                "内核拒绝配置: {}",
                String::from_utf8_lossy(&out.stderr)
                    .chars()
                    .take(1200)
                    .collect::<String>()
            ));
        }
        write.map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "配置检查超时")?
}

pub struct Endpoint {
    api: u16,
    mixed: u16,
    secret: String,
    client: reqwest::Client,
}
impl Endpoint {
    pub fn new(api: u16, mixed: u16, secret: &str) -> Result<Self, String> {
        if api == 0 || mixed == 0 || secret.is_empty() || api == mixed {
            return Err("内核端口或鉴权配置无效".into());
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_millis(500))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            api,
            mixed,
            secret: secret.into(),
            client,
        })
    }
    fn parse_loopback_port(addr: &str) -> Option<u16> {
        let addr = addr.trim();
        let port_str = addr
            .strip_prefix("127.0.0.1:")
            .or_else(|| addr.strip_prefix("[::1]:"))
            .or_else(|| {
                addr.len()
                    .checked_sub("localhost:".len())
                    .filter(|_| addr[.."localhost:".len()].eq_ignore_ascii_case("localhost:"))
                    .map(|_| &addr["localhost:".len()..])
            })?;
        port_str.parse::<u16>().ok().filter(|&p| p > 0)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let config: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        let api = &config["experimental"]["clash_api"];
        let port = api["external_controller"]
            .as_str()
            .and_then(Self::parse_loopback_port)
            .ok_or("控制接口必须绑定回环地址")?;
        let mixed = config["inbounds"]
            .as_array()
            .and_then(|arr| arr.iter().find(|i| i["type"] == "mixed"))
            .and_then(|v| v["listen_port"].as_u64())
            .and_then(|v| u16::try_from(v).ok())
            .ok_or("缺少 mixed 入口")?;
        Self::new(port, mixed, api["secret"].as_str().unwrap_or_default())
    }
    pub async fn ready(&self) -> bool {
        let api = async {
            let res = self
                .client
                .get(format!("http://127.0.0.1:{}/proxies", self.api))
                .bearer_auth(&self.secret)
                .send()
                .await
                .ok()?;
            if !res.status().is_success() {
                return None;
            }
            let json = res.json::<Value>().await.ok()?;
            json["proxies"]
                .as_object()
                .filter(|m| !m.is_empty())
                .map(|_| ())
        };
        let socks = async {
            let mut s = TcpStream::connect(("127.0.0.1", self.mixed)).await.ok()?;
            s.write_all(&[5, 1, 0]).await.ok()?;
            let mut buf = [0; 2];
            s.read_exact(&mut buf).await.ok()?;
            (buf == [5, 0]).then_some(())
        };
        matches!(
            timeout(Duration::from_millis(600), async {
                tokio::join!(api, socks)
            })
            .await,
            Ok((Some(()), Some(())))
        )
    }
    pub async fn wait(&self, duration: Duration) -> bool {
        timeout(duration, async {
            loop {
                if self.ready().await {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
        })
        .await
        .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    async fn simulated(status: &'static str, body: &'static str, reply: [u8; 2]) -> bool {
        let api = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mixed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ep = Endpoint::new(
            api.local_addr().unwrap().port(),
            mixed.local_addr().unwrap().port(),
            "test",
        )
        .unwrap();
        let server = async move {
            let (mut s, _) = api.accept().await.unwrap();
            let mut buf = [0; 2048];
            let n = s.read(&mut buf).await.unwrap();
            assert!(String::from_utf8_lossy(&buf[..n])
                .to_lowercase()
                .contains("authorization: bearer test"));
            s.write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
            let (mut s, _) = mixed.accept().await.unwrap();
            let mut hello = [0; 3];
            s.read_exact(&mut hello).await.unwrap();
            assert_eq!(hello, [5, 1, 0]);
            s.write_all(&reply).await.unwrap();
        };
        tokio::join!(ep.ready(), server).0
    }
    #[tokio::test]
    async fn rejects_wrong_service_and_broken_inbound() {
        let good = r#"{"proxies":{"direct":{}}}"#;
        assert!(!simulated("401 Unauthorized", good, [5, 0]).await);
        assert!(!simulated("200 OK", "{}", [5, 0]).await);
        assert!(!simulated("200 OK", good, [5, 255]).await);
        assert!(simulated("200 OK", good, [5, 0]).await);
    }

    #[test]
    fn parse_accepts_loopback_hosts_and_rejects_non_loopback() {
        for host in ["127.0.0.1:9090", "localhost:9090", "LOCALHOST:9090", "[::1]:9090"] {
            let cfg = format!(
                r#"{{"experimental":{{"clash_api":{{"external_controller":"{host}","secret":"s"}}}},"inbounds":[{{"type":"mixed","listen_port":7890}}]}}"#
            );
            assert!(Endpoint::parse(cfg.as_bytes()).is_ok(), "should accept {host}");
        }
        for bad in ["0.0.0.0:9090", "192.168.1.10:9090", ":9090", "127.0.0.1:0"] {
            let cfg = format!(
                r#"{{"experimental":{{"clash_api":{{"external_controller":"{bad}","secret":"s"}}}},"inbounds":[{{"type":"mixed","listen_port":7890}}]}}"#
            );
            assert!(Endpoint::parse(cfg.as_bytes()).is_err(), "should reject {bad}");
        }
    }
}
