/**
 * DNS 服务器地址规整（设置页自由文本 → 后端 split_dns_scheme 可识别的形态）
 * 作者: TanXiang
 *
 * 后端 `core::config_builder::split_dns_scheme` 按 scheme 前缀决定 sing-box
 * DNS server 的 `type`（缺省 https，兼容存量配置）。两侧口径必须一致，
 * 否则前端放过了后端不认的形态，内核会拒载整份配置。
 *
 * 承载白名单按字段用途区分：
 * - bootstrap / backup（节点域名直连解析）：udp:// 与 tcp:// 是明文但直连，
 *   正是「DoH 抽风时换通道对冲」的关键手段，https:// 为默认；
 *   tls:// / quic:// / h3:// 不开放——它们需要 TLS server_name（填 IP 时
 *   SNI 与证书不匹配，握手必然失败），而设置页没有收这个字段。
 * - remote（远端 DoH，经代理解析境外域名）：只承载加密解析，固定 https。
 */

/** 地址用途：bootstrap 主/备解析器 vs 远端 DoH */
export type DnsAddressRole = "bootstrap" | "remote";

/** 允许显式声明 scheme 的承载（未声明时缺省 https） */
const ALLOWED_SCHEMES: Record<DnsAddressRole, readonly string[]> = {
  bootstrap: ["udp", "tcp", "https"],
  remote: ["https"],
};

/** host 安全字符：字母/数字/点/短横线/冒号（覆盖 IPv4/IPv6/域名） */
const HOST_PATTERN = /^[A-Za-z0-9._:-]+$/;

/** 剥离地址上的 scheme 前缀（用于「主备同址」比较与后端兜底规整） */
export function stripDnsScheme(value: string): string {
  return value.trim().replace(/^[a-z][a-z0-9+.-]*:\/\//i, "");
}

function dnsIdentity(value: string): string {
  const host = stripDnsScheme(value).toLowerCase().replace(/\.+$/, "");
  if (host.includes(":")) {
    try {
      return new URL(`https://[${host}]`).hostname;
    } catch {
      return host;
    }
  }
  return host;
}

export function sameDnsServer(a: string, b: string): boolean {
  return dnsIdentity(a) === dnsIdentity(b);
}

/** 与后端自动策略一致。无前缀的已保存地址使用 HTTPS。 */
export function canRaceDns(primary: string, backup: string): boolean {
  return [primary, backup].every(value => {
    const address = value.trim();
    return !!address && (!address.includes("://") || address.startsWith("https://"));
  }) && !sameDnsServer(primary, backup);
}

/**
 * 规整并校验用户输入的 DNS 地址。
 *
 * - 显式 scheme（whitelisted）保留，host 部分剥离 path
 * - 无 scheme 沿用历史语义（剥为 host，后端按 https 承载）
 * - `http://` 历史容错形态按无 scheme 处理
 * - 仅允许 host 安全字符，其余一律拒绝
 *
 * 返回 null 表示输入非法（调用方应提示且不落盘）。
 */
export function normalizeDnsAddress(raw: string, role: DnsAddressRole): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;

  // http:// 是历史容错形态（schema 里没有 http 承载，旧版在这里剥后按 https 处理）
  const withoutPlainHttp = trimmed.replace(/^http:\/\//i, "");

  // 先判 scheme 前缀本身：`udp://`（空 host）也必须被拒，不能落到下面
  // 「无 scheme」分支后被当成 host `udp:` 写进 server 字段
  const schemePrefix = withoutPlainHttp.match(/^([A-Za-z][A-Za-z0-9+.-]*):\/\//);
  if (schemePrefix) {
    const scheme = schemePrefix[1].toLowerCase();
    if (!ALLOWED_SCHEMES[role].includes(scheme)) return null;
    const host = withoutPlainHttp.slice(schemePrefix[0].length).split("/")[0].trim();
    if (!host || !HOST_PATTERN.test(host)) return null;
    return `${scheme}://${host}`;
  }

  // 无 scheme（含历史 http:// 形态）：后端按 https 承载
  const host = withoutPlainHttp.split("/")[0].trim();
  if (!host || !HOST_PATTERN.test(host)) return null;
  return host;
}

/** 校验并返回可落盘的值；空串回退 fallback，非法输入返回 null */
export function resolveDnsAddress(
  raw: string,
  fallback: string,
  role: DnsAddressRole
): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return fallback;
  return normalizeDnsAddress(trimmed, role);
}
