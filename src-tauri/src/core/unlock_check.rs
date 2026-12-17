/// 流媒体 + AI 服务解锁检测引擎
/// （Gemini / Claude / ChatGPT / Netflix / Disney+ / YouTube / Copilot）
/// 作者: TanXiang
///
/// 判据来源（2026-12-17 核对同步，上游参考 sinspired/subs-check-pro 2026-12-14
/// `b17ebb3` 与各官方最新地区政策；历史基线含 beck-8/subs-check 与 lmc999）：
/// - Gemini：主判据为正文地区码提取（`"Vcenbf":"XX"` / `,2,1,200,"XXX"` /
///   viewer session 含转义引号）+ 三级地区划分（同步 Google 2026-12-02/03
///   全球免费 Tasks 放开政策）：
///   - 封禁列表 {CHN,RUS,BLR,CUB,IRN,PRK,SYR} → No（若 edHLke + XgpeRd 双真
///     存在矛盾则降为 Risky 提示政策变化）；
///   - Tasks 合规排除区（EEA 30 国 + UK + CH + NG，共 33 区；可对话但任务不可用）→ Risky；
///   - 其余 190+ 支持地区（含 US/JP/KR/CA/AU/IN/SG/TW/HK/MO 等）→ Yes；
///   /sorry/ Bot 盾时额外以 policies.google.com 核验出口是否落在封禁区。
///   旧 marker `45631641,null,true` 保留为无地区码时的回退自救通道（settings 可更新）。
/// - Claude：主判据 `claude.ai/cdn-cgi/trace` 按行提取 `loc=XX` + 封禁列表
///   {AF,BY,CN,CU,HK,IR,KP,MO,RU,SY} → No；命中 Anthropic 2026-11-12 官方
///   Supported Regions 清单 → Yes；有效两位码但不在清单内（推定/待确认）→ Risky；
///   trace 无结论时回退旧重定向判据（兼容 claude.ai / claude.com 域名迁移与 451）。
/// - ChatGPT：`api.openai.com/compliance/cookie_requirements` 含 unsupported_country
///   或 451 = 封锁 No（空体视为异常 Failed）；Web 通过后叠加 `ios.chat.openai.com/`
///   客户端探测——注意根路径返回 `type="dc"` 且 `cf_details` 含
///   `request is not allowed. please try again later.` 属 Cloudflare 预期正向信号
///   （即使 HTTP 403 也不应误判风控），仅命中封锁文案/451/未识别 403 判仅 Web 可用 Risky。
/// - Netflix：并发探测非自制剧 81280792（LEGO Ninjago）+ 自制剧 70143836
///   （Breaking Bad），叠加正文不可用文案与 final_url 域名/路径校验防 200 假阳性；
///   403/451=No；非自制可用=全解锁 Yes；非自制不可用且自制可用=仅自制剧 Risky；
///   双探均失败时降级参考 fast.com CDN。
/// - Disney+：devices → token → graphql 三步（补齐 Accept / Accept-Language 头）；
///   451 或 forbidden-location / unsupported_country 等明确地区封锁文案=No；
///   普通无标记 403=Risky（边缘/WAF 拦截）；JP 特判可解锁；inSupportedLocation=true=Yes。
/// - YouTube：`youtube.com/premium?hl=en` 单页——校验 final_url 域名与 CN 跳转/sorry 盾；
///   正文含 CN 信号或不可用文案=No；移除过宽的 `youtube premium` 产品名匹配，
///   要求 `ad-free` 或 `spunlimited` 能力标记才判 Yes。
/// - Copilot：API 优先（`/c/api/user` 返回有效 `id` + 两位 `regionCode` 单请求直通 Yes），
///   API 未直通时回退主页校验（须落 `copilot.microsoft.com` 且无 Cloudflare 拦截页；
///   主页通过且 API 为 401 判 Yes，否则判 Risky 仅 Web 可用）。
///
/// 状态映射：全解锁/Unlocked→Yes；部分可用/风控/未确认地区→Risky；封禁/无服务→No；
/// 网络层失败/超时→Failed。
///
/// 检测必须拿到真实状态码/正文：Gemini 封锁页是 HTTP 200、Claude 封锁是 302
/// 落 200，ClashAPI delay（非 2xx 才算失败）会把两者误报为可用。
use crate::error::AppError;
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// 检测目标服务（新增服务 = 扩这个枚举 + 探测分发 + 前端徽章映射）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UnlockService {
    Gemini,
    Claude,
    Chatgpt,
    Netflix,
    Disney,
    Youtube,
    Copilot,
}

impl UnlockService {
    pub fn as_str(&self) -> &'static str {
        match self {
            UnlockService::Gemini => "gemini",
            UnlockService::Claude => "claude",
            UnlockService::Chatgpt => "chatgpt",
            UnlockService::Netflix => "netflix",
            UnlockService::Disney => "disney",
            UnlockService::Youtube => "youtube",
            UnlockService::Copilot => "copilot",
        }
    }

    /// 前端徽章字母（NodeCard 紧凑胶囊）
    pub fn badge(&self) -> &'static str {
        match self {
            UnlockService::Gemini => "G",
            UnlockService::Claude => "C",
            UnlockService::Chatgpt => "O",
            UnlockService::Netflix => "N",
            UnlockService::Disney => "D",
            UnlockService::Youtube => "Y",
            UnlockService::Copilot => "P",
        }
    }

    pub fn from_str_value(s: &str) -> Option<Self> {
        match s {
            "gemini" => Some(UnlockService::Gemini),
            "claude" => Some(UnlockService::Claude),
            "chatgpt" => Some(UnlockService::Chatgpt),
            "netflix" => Some(UnlockService::Netflix),
            "disney" => Some(UnlockService::Disney),
            "youtube" => Some(UnlockService::Youtube),
            "copilot" => Some(UnlockService::Copilot),
            _ => None,
        }
    }
}

/// 全部可检测服务（settings 启用集的候选全集）
pub const ALL_SERVICES: [UnlockService; 7] = [
    UnlockService::Gemini,
    UnlockService::Claude,
    UnlockService::Chatgpt,
    UnlockService::Netflix,
    UnlockService::Disney,
    UnlockService::Youtube,
    UnlockService::Copilot,
];

/// settings 启用集 → 待测服务列表
///
/// 空/缺失 = 全部启用；未知条目忽略。批量与单点共用（前端不传 services 时
/// 即消费这份配置，「设置内选择启用哪些站点」的唯一真相源）。
pub fn services_from_settings(
    settings: &crate::commands::settings::AppSettings,
) -> Vec<UnlockService> {
    if settings.unlock_services_enabled.is_empty() {
        return ALL_SERVICES.to_vec();
    }
    ALL_SERVICES
        .iter()
        .copied()
        .filter(|s| settings.unlock_services_enabled.iter().any(|e| e == s.as_str()))
        .collect()
}

/// 单服务检测结果
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UnlockStatus {
    /// 服务在该出口可用
    Yes,
    /// 地区封锁（服务侧判定不支持当前地区）
    No,
    /// 部分可用 / IP 风控疑似拦截（仅自制剧、仅 Web 可用、403 挑战等启发式信号）
    Risky,
    /// 出口无法访问该服务（网络层失败/超时，与地区封锁区分）
    Failed,
}

/// 单节点一次检测的完整结果（随进度事件流式回传 + 落库）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnlockCheckResult {
    pub node_tag: String,
    /// 各服务检测结果
    pub services: std::collections::HashMap<String, UnlockStatus>,
    /// 出口 IP（ip-api 查询，可选层）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub egress_ip: Option<String>,
    /// 出口国家代码（ISO alpha-2）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country_code: Option<String>,
    /// ip-api heuristic:出口为机房/托管 IP（Claude 风控的主要信号）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hosting: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_flag: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub isp: Option<String>,
    pub tested_at: i64,
}

/// 判据配置（settings 可更新——正文特征会随服务方改版/轮换变化）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnlockCheckParams {
    /// Gemini 回退 marker（主判据无三字码时使用；默认 45631641,null,true）
    pub gemini_marker: String,
    /// Claude 回退判据：重定向落点特征（默认 app-unavailable-in-region）
    pub claude_block_marker: String,
    /// ChatGPT 封锁正文特征（默认 unsupported_country）
    pub chatgpt_block_marker: String,
}

impl Default for UnlockCheckParams {
    fn default() -> Self {
        Self {
            gemini_marker: "45631641,null,true".to_string(),
            claude_block_marker: "app-unavailable-in-region".to_string(),
            chatgpt_block_marker: "unsupported_country".to_string(),
        }
    }
}

impl UnlockCheckParams {
    pub fn from_settings(settings: &crate::commands::settings::AppSettings) -> Self {
        let d = Self::default();
        Self {
            gemini_marker: if settings.unlock_gemini_marker.trim().is_empty() {
                d.gemini_marker
            } else {
                settings.unlock_gemini_marker.clone()
            },
            claude_block_marker: if settings.unlock_claude_block_marker.trim().is_empty() {
                d.claude_block_marker
            } else {
                settings.unlock_claude_block_marker.clone()
            },
            chatgpt_block_marker: if settings.unlock_chatgpt_block_marker.trim().is_empty() {
                d.chatgpt_block_marker
            } else {
                settings.unlock_chatgpt_block_marker.clone()
            },
        }
    }
}

/// 经过出口端口捕获的一次响应（分类器的输入；pub 仅为匹配分类器的可见性）
pub struct ServiceResponse {
    pub status: u16,
    /// 跟随重定向后的最终 URL
    pub final_url: String,
    pub body: String,
    /// 流式分块读取是否被中断或达到上限（用于区分网络慢未读全与真实的地区封禁）
    pub truncated: bool,
}

// ---- 判据常量（2026-12-17 同步：sinspired/subs-check-pro 2026-12-14 + 各官方最新政策）----

/// Gemini 封禁地区（ISO alpha-2，首部 "Vcenbf":"XX"）
const GEMINI_BLOCKED_ALPHA2: [&str; 7] =
    ["CN", "RU", "BY", "CU", "IR", "KP", "SY"];
/// Gemini 封禁地区（ISO alpha-3）
///
/// HKG/MAC 已剔除：Google 2026-03 起逐步向香港/澳门开放 Gemini
/// （sinspired/subs-check-pro gemini.go 实录，blockedRegions 中二者置 false）。
const GEMINI_BLOCKED_ALPHA3: [&str; 7] =
    ["CHN", "RUS", "BLR", "CUB", "IRN", "PRK", "SYR"];

/// Gemini Tasks 合规排除区（ISO alpha-2，共 33 国）：
/// 2026-12-02/03 Google 已将免费 Gemini Tasks 放开至全球 190+ 支持地区，
/// 仅 EEA（27 个 EU 成员国 + NO/IS/LI）、英国（GB）、瑞士（CH）、尼日利亚（NG）
/// 仍暂不可用 Tasks（可正常对话但任务受限 → 归 Risky）。
const GEMINI_TASKS_EXCLUDED_ALPHA2: [&str; 33] = [
    // EU 27
    "AT", "BE", "BG", "CY", "CZ", "DE", "DK", "EE", "ES", "FI", "FR", "GR", "HR", "HU", "IE",
    "IT", "LT", "LU", "LV", "MT", "NL", "PL", "PT", "RO", "SE", "SI", "SK",
    // 非 EU 的 EEA 3 国
    "NO", "IS", "LI",
    // 英国 / 瑞士 / 尼日利亚
    "GB", "CH", "NG",
];

/// Gemini Tasks 合规排除区（ISO alpha-3，共 33 国）
const GEMINI_TASKS_EXCLUDED_ALPHA3: [&str; 33] = [
    // EU 27
    "AUT", "BEL", "BGR", "CYP", "CZE", "DEU", "DNK", "EST", "ESP", "FIN", "FRA", "GRC", "HRV",
    "HUN", "IRL", "ITA", "LTU", "LUX", "LVA", "MLT", "NLD", "POL", "PRT", "ROU", "SWE", "SVN",
    "SVK",
    // 非 EU 的 EEA 3 国
    "NOR", "ISL", "LIE",
    // 英国 / 瑞士 / 尼日利亚
    "GBR", "CHE", "NGA",
];

/// 校验是否属于 Gemini 封禁地区（兼容 alpha-2 与 alpha-3）
fn is_gemini_blocked_region(code: &str) -> bool {
    let upper = code.to_ascii_uppercase();
    if upper.len() == 2 {
        GEMINI_BLOCKED_ALPHA2.contains(&upper.as_str())
    } else {
        GEMINI_BLOCKED_ALPHA3.contains(&upper.as_str())
    }
}

/// 校验是否属于 Gemini Tasks 合规排除区（兼容 alpha-2 与 alpha-3）
fn is_gemini_tasks_excluded_region(code: &str) -> bool {
    let upper = code.to_ascii_uppercase();
    if upper.len() == 2 {
        GEMINI_TASKS_EXCLUDED_ALPHA2.contains(&upper.as_str())
    } else {
        GEMINI_TASKS_EXCLUDED_ALPHA3.contains(&upper.as_str())
    }
}

/// 按地区码判定 Gemini 解锁档位（同步 2026-12 全球免费 Tasks 政策）：
/// 封禁区 → No；EEA/UK/CH/NG Tasks 合规排除区 → Risky；其余 190+ 支持地区 → Yes
fn classify_gemini_region(code: &str) -> UnlockStatus {
    if is_gemini_blocked_region(code) {
        UnlockStatus::No
    } else if is_gemini_tasks_excluded_region(code) {
        UnlockStatus::Risky
    } else {
        UnlockStatus::Yes
    }
}

/// Claude 明确封禁地区（ISO alpha-2，cdn-cgi/trace loc=）
const CLAUDE_BLOCKED_REGIONS: [&str; 10] =
    ["AF", "BY", "CN", "CU", "HK", "IR", "KP", "MO", "RU", "SY"];

/// Anthropic Supported Regions Policy 官方支持清单（2026-11-12 生效，同步 subs-check-pro claude.go）
/// 明确封禁区 → No；命中此清单 → Yes；有效两位码但不在清单内（如 VE/XK）→ Risky（未确认/推定受限）
const CLAUDE_SUPPORTED_REGIONS: &str = "AL DZ AD AO AG AR AM AU AT AZ BS BH BD BB BE BZ BJ BT BO BA BW BR BN BG BF BI CV KH CM CA CF TD CL CO KM CG CD CR CI HR CY CZ DK DJ DM DO EC EG SV GQ ER EE SZ ET FJ FI FR GA GM GE DE GH GR GD GT GN GW GY HT HN HU IS IN ID IQ IE IL IT JM JP JO KZ KE KI KW KG LA LV LB LS LR LY LI LT LU MG MW MY MV ML MT MH MR MU MX FM MD MC MN ME MA MZ NA NR NP NL NZ NI NE NG MK NO OM PK PW PS PA PG PY PE PH PL PT QA RO RW KN LC VC WS SM ST SA SN RS SC SL SG SK SI SO SB ZA KR SS ES LK SD SR SE CH TW TJ TZ TH TL TG TO TT TN TR TM TV UG UA AE GB US UY UZ VU VA VN ZM ZW PR AS GU MP VI";

fn is_claude_supported_region(code: &str) -> bool {
    CLAUDE_SUPPORTED_REGIONS.split_whitespace().any(|c| c == code)
}

const CLAUDE_TRACE_URL: &str = "https://claude.ai/cdn-cgi/trace";
const CLAUDE_HOME_URL: &str = "https://claude.ai/";
const CHATGPT_COOKIES_URL: &str = "https://api.openai.com/compliance/cookie_requirements";
const CHATGPT_IOS_URL: &str = "https://ios.chat.openai.com/";
const NETFLIX_CDN_URL: &str = "https://api.fast.com/netflix/speedtest/v2?https=true&token=YXNkZmFzZGxmbnNkYWZoYXNkZmhrYWxm&urlCount=1";
const DISNEY_DEVICES_URL: &str = "https://disney.api.edge.bamgrid.com/devices";
const DISNEY_TOKEN_URL: &str = "https://disney.api.edge.bamgrid.com/token";
const DISNEY_GRAPHQL_URL: &str = "https://disney.api.edge.bamgrid.com/graph/v1/device/graphql";
const YOUTUBE_PREMIUM_URL: &str = "https://www.youtube.com/premium?hl=en";
const COPILOT_HOME_URL: &str = "https://copilot.microsoft.com/";
const COPILOT_API_URL: &str = "https://copilot.microsoft.com/c/api/user";
/// Gemini 地区回退源：policies.google.com 无 Cookie、不触发 bot 检测
/// （主页面无三字码或触发 /sorry/ 时的第二数据源，subs-check-pro google_loc.go 同款）
const GOOGLE_POLICIES_URL: &str = "https://policies.google.com/terms?hl=en-US";

/// Disney+ 设备注册 assertion（上游同款；匿名设备声明，不涉及账号）
const DISNEY_ASSERTION: &str =
    r#"{"deviceFamily":"browser","applicationRuntime":"chrome","deviceProfile":"windows","attributes":{}}"#;
/// Disney+ 公共 API 授权头（上游同款，官方 web 客户端内置值）
const DISNEY_AUTH: &str =
    "Bearer ZGlzbmV5JmJyb3dzZXImMS4wLjA.Cu56AgSfBTDag5NiRA81oLHkDZfu5L3CKadnefEAY84";
/// Disney+ token 交换表单体（DISNEYASSERTION 占位符在运行时替换）
const DISNEY_TOKEN_BODY: &str = "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Atoken-exchange&latitude=0&longitude=0&platform=browser&subject_token=DISNEYASSERTION&subject_token_type=urn%3Abamtech%3Aparams%3Aoauth%3Atoken-type%3Adevice";

/// Gemini 正文地区代码提取，包含三种形态：
/// 0. HTML 头部前 2.5KB 处注入的 ISO-2 字母国家码 `"Vcenbf":"XX"`（极速早停主判据）
/// 1. 政策层片段 `,2,1,200,"XXX"`（beck-8 / policies 页同族）
/// 2. viewer session 层 `[1,null,null,<id>,<num>,"XXX"`（兼容转义引号 `\"XXX\"`，subs-check-pro 主用）
fn extract_gemini_region(body: &str) -> Option<String> {
    let hay = body.as_bytes();

    // 形态 0：优先匹配首部 2.5KB 处的 "Vcenbf":"XX"（2 字母大写国家码）
    let needle_vce: &[u8] = b"\"Vcenbf\":\"";
    if hay.len() >= needle_vce.len() + 3 {
        for i in 0..=(hay.len() - needle_vce.len() - 3) {
            if &hay[i..i + needle_vce.len()] == needle_vce {
                let c = &hay[i + needle_vce.len()..i + needle_vce.len() + 2];
                if let Ok(code) = std::str::from_utf8(c) {
                    if code.chars().all(|ch| ch.is_ascii_uppercase())
                        && hay[i + needle_vce.len() + 2] == b'"'
                    {
                        return Some(code.to_string());
                    }
                }
            }
        }
    }

    // 形态 1：政策层片段 `,2,1,200,"XXX"`
    let needle: &[u8] = b",2,1,200,\"";
    if hay.len() >= needle.len() + 4 {
        for i in 0..=(hay.len() - needle.len() - 4) {
            if &hay[i..i + needle.len()] == needle {
                let c = &hay[i + needle.len()..i + needle.len() + 3];
                let code = std::str::from_utf8(c).ok()?;
                if code.chars().all(|ch| ch.is_ascii_uppercase())
                    && hay[i + needle.len() + 3] == b'"'
                {
                    return Some(code.to_string());
                }
            }
        }
    }

    // 形态 2：,null,null,<digits>,<digits>,"XXX"（兼容 JSON 转义引号 \"XXX\"）
    let head: &[u8] = b",null,null,";
    let mut search = 0usize;
    while let Some(rel) = body[search.min(body.len())..].find(",null,null,") {
        let h = search + rel;
        let mut p = h + head.len();
        while p < hay.len() && (hay[p].is_ascii_digit() || hay[p] == b',') {
            p += 1;
        }
        // 允许可选反斜杠转义（如 \"USA\"）
        if p < hay.len() && hay[p] == b'\\' {
            p += 1;
        }
        if p + 4 < hay.len() && hay[p] == b'"' {
            let code_start = p + 1;
            let code_end = code_start + 3;
            let mut close = code_end;
            if close < hay.len() && hay[close] == b'\\' {
                close += 1;
            }
            if close < hay.len() && hay[close] == b'"' {
                if let Ok(code) = std::str::from_utf8(&hay[code_start..code_end]) {
                    if code.chars().all(|ch| ch.is_ascii_uppercase()) {
                        return Some(code.to_string());
                    }
                }
            }
        }
        search = h + head.len();
    }
    None
}

/// policies.google.com 地区提取：`\d,\d,200,"XXX"`（政策层片段，同族形态）
fn extract_policies_region(body: &str) -> Option<String> {
    let hay = body.as_bytes();
    let needle: &[u8] = b",200,\"";
    if hay.len() < needle.len() + 4 {
        return None;
    }
    for i in 0..=(hay.len() - needle.len() - 4) {
        // 前缀必须是数字,数字（如 2,1,200），排除普通正文误命中
        if i < 3 || !hay[i - 1].is_ascii_digit() || !hay[i - 3].is_ascii_digit() {
            continue;
        }
        if &hay[i..i + needle.len()] == needle {
            let c = &hay[i + needle.len()..i + needle.len() + 3];
            let code = std::str::from_utf8(c).ok()?;
            if code.chars().all(|ch| ch.is_ascii_uppercase())
                && hay[i + needle.len() + 3] == b'"'
            {
                return Some(code.to_string());
            }
        }
    }
    None
}

/// cdn-cgi/trace 正文按行提取 `loc=XX`（Cloudflare 标准回显行，避免误匹配其他含 `loc=` 子串的键）
fn extract_trace_loc(body: &str) -> Option<String> {
    for line in body.lines() {
        if let Some(val) = line.trim().strip_prefix("loc=") {
            let code = val.trim();
            if code.len() == 2 && code.chars().all(|ch| ch.is_ascii_alphabetic()) {
                return Some(code.to_ascii_uppercase());
            }
        }
    }
    None
}

/// 校验 Gemini 页面是否同时包含 edHLke 与 XgpeRd 两个正向功能标记（用于封禁区交叉验证）
fn gemini_has_dual_feature_flags(body: &str) -> bool {
    let has_edhlke = body.contains("[45700351,null,true") && body.contains("edHLke");
    let has_xgperd = body.contains("[45631641,null,true") && body.contains("XgpeRd");
    has_edhlke && has_xgperd
}

/// Gemini 分类（主判据地区码 + 封禁/合规排除分级；无地区码回退 settings marker）
fn classify_gemini(resp: &ServiceResponse, params: &UnlockCheckParams) -> UnlockStatus {
    if resp.status == 451 {
        return UnlockStatus::No;
    }
    // 403 在 Gemini 语境是 IP 风控（Google 蜜罐 IP 拦截）而非地区封锁
    if resp.status == 403 {
        return UnlockStatus::Risky;
    }
    if resp.status != 200 {
        return UnlockStatus::Failed;
    }
    // Google bot 风控：重定向落 /sorry/ 是 IP 风险信号，不是地区封锁
    // （subs-check-pro 同款判据，误判成 No 会把风控 IP 报成"未解锁"）
    if resp.final_url.contains("/sorry/") {
        return UnlockStatus::Risky;
    }
    // 1. 优先提取地区码（2 字母或 3 字母），按封禁/Tasks 排除/全解锁三级分类
    if let Some(region) = extract_gemini_region(&resp.body) {
        let status = classify_gemini_region(&region);
        // 上游 subs-check-pro 交叉验证：若命中封禁名单但页面功能标记 edHLke + XgpeRd 均为 true，
        // 说明封锁状态可能已变化或存在 IP 定位偏差，标记 Risky 而非武断判 No
        if status == UnlockStatus::No && gemini_has_dual_feature_flags(&resp.body) {
            return UnlockStatus::Risky;
        }
        return status;
    }
    // 2. 回退：最新功能特征（edHLke / XgpeRd）或旧 marker（Google 轮换期用户可在 settings 自救）
    if resp.body.contains("[45700351,null,true")
        || resp.body.contains("[45631641,null,true")
        || resp.body.contains(&params.gemini_marker)
    {
        return UnlockStatus::Yes;
    }
    // 3. 封锁文案特征命中即判 No
    let lower = resp.body.to_lowercase();
    if lower.contains("isn't currently supported")
        || lower.contains("not available in your country")
        || lower.contains("not supported in your country")
    {
        return UnlockStatus::No;
    }
    // 4. 若流式读取发生截断且未获取到任何有效判据，判 Failed 以便触发 policies 备用源
    if resp.truncated {
        return UnlockStatus::Failed;
    }
    // 5. 若未截断且返回 200，且落点在正常业务路径（如 /app），判 Yes
    if resp.final_url.contains("/app") {
        return UnlockStatus::Yes;
    }
    // 封锁页通常返回 200 但没有有效特征
    UnlockStatus::No
}

/// Gemini 地区回退分类：policies.google.com 的 `,200,"XXX"` 政策层片段或首部 Vcenbf。
/// 页面无三字码、无 marker 或触发 /sorry/ 时调用；按统一地区分级规则判定。
fn classify_gemini_policies(resp: &ServiceResponse) -> UnlockStatus {
    if !(200..300).contains(&resp.status) {
        return UnlockStatus::No;
    }
    if let Some(region) =
        extract_gemini_region(&resp.body).or_else(|| extract_policies_region(&resp.body))
    {
        classify_gemini_region(&region)
    } else {
        UnlockStatus::No
    }
}

/// Claude 主判据：cdn-cgi/trace 的 loc=XX + 封禁列表 + 官方 2026-11-12 支持清单。
/// None = trace 无结论（结构变化/非 2xx），调用方回退旧重定向判据。
fn classify_claude_trace(resp: &ServiceResponse) -> Option<UnlockStatus> {
    if resp.status == 451 {
        return Some(UnlockStatus::No);
    }
    if resp.status == 403 {
        return Some(UnlockStatus::Risky);
    }
    if !(200..300).contains(&resp.status) {
        return None;
    }
    let loc = extract_trace_loc(&resp.body)?;
    if CLAUDE_BLOCKED_REGIONS.contains(&loc.as_str()) {
        Some(UnlockStatus::No)
    } else if is_claude_supported_region(&loc) {
        Some(UnlockStatus::Yes)
    } else {
        // 有效两位码但未在 Anthropic 官方支持清单内（如 VE/XK）：标为 Risky（待确认）
        Some(UnlockStatus::Risky)
    }
}

/// Claude 回退判据：重定向落点（final_url 兼容 claude.ai / claude.com 域名迁移与 451）
fn classify_claude_legacy(resp: &ServiceResponse, params: &UnlockCheckParams) -> UnlockStatus {
    if resp.status == 451
        || resp.final_url.contains("app-unavailable-in-region")
        || resp.final_url.contains(&params.claude_block_marker)
    {
        UnlockStatus::No
    } else if resp.status == 403 {
        // Cloudflare 数据中心 IP 拦截（近似判断，非确定）
        UnlockStatus::Risky
    } else if (200..300).contains(&resp.status)
        && (resp.final_url.contains("claude.ai") || resp.final_url.contains("claude.com"))
    {
        UnlockStatus::Yes
    } else {
        UnlockStatus::Failed
    }
}

/// ChatGPT Web 层分类（cookie_requirements；客户端探测在其上叠加 Risky）
fn classify_chatgpt_web(resp: &ServiceResponse, params: &UnlockCheckParams) -> UnlockStatus {
    let lower = resp.body.to_lowercase();
    let marker_lower = params.chatgpt_block_marker.to_lowercase();
    if resp.status == 451 || (!marker_lower.is_empty() && lower.contains(&marker_lower)) {
        return UnlockStatus::No;
    }
    if resp.status == 403 {
        // api.openai.com 403 = Cloudflare 风控拦截（经典 _cf_chl 挑战）
        return UnlockStatus::Risky;
    }
    if !(200..300).contains(&resp.status) {
        return UnlockStatus::Failed;
    }
    if resp.body.trim().is_empty() {
        return UnlockStatus::Failed;
    }
    UnlockStatus::Yes
}

/// 判断 ios.chat.openai.com 根路径响应是否为预期的 Cloudflare DC 正向信号：
/// `{"type":"dc","cf_details":"...request is not allowed. please try again later."}`
/// 该响应常伴随 HTTP 403，表示请求已正常抵达 iOS 入口，不得误判为客户端封锁。
fn is_chatgpt_ios_positive_dc_marker(body: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    let is_dc = v
        .get("type")
        .and_then(|t| t.as_str())
        .map(|s| s.trim().eq_ignore_ascii_case("dc"))
        .unwrap_or(false);
    let has_details = v
        .get("cf_details")
        .and_then(|d| d.as_str())
        .map(|s| {
            s.trim()
                .to_ascii_lowercase()
                .contains("request is not allowed. please try again later.")
        })
        .unwrap_or(false);
    is_dc && has_details
}

/// ChatGPT 客户端探测（ios.chat.openai.com/）：命中封锁/风控文案或未识别 403/451 = App 侧被挡。
/// 根路径命中预期 `type="dc"` 正向信号直接放行；非确定 5xx 不连坐成风控。
fn chatgpt_client_blocked(resp: &ServiceResponse) -> bool {
    if is_chatgpt_ios_positive_dc_marker(&resp.body) {
        return false;
    }
    let lower = resp.body.to_lowercase();
    if [
        "unsupported_country",
        "vpn",
        "disallowed isp",
        "sorry, you have been blocked",
    ]
    .iter()
    .any(|m| lower.contains(m))
    {
        return true;
    }
    if resp.status == 451 || resp.status == 403 {
        return true;
    }
    false
}

/// YouTube Premium 分类：final_url 域名/CN 跳转 + 451/403 + 正文 CN 信号 + 能力标记
fn classify_youtube(resp: &ServiceResponse) -> UnlockStatus {
    let url_lower = resp.final_url.to_lowercase();
    if url_lower.contains("google.cn") || url_lower.contains("/unsupported_browser") {
        return UnlockStatus::No;
    }
    if url_lower.contains("/sorry/") {
        return UnlockStatus::Risky;
    }
    if resp.status == 451 {
        return UnlockStatus::No;
    }
    if resp.status == 403 {
        return UnlockStatus::Risky;
    }
    if !(200..300).contains(&resp.status) {
        return UnlockStatus::Failed;
    }
    if !url_lower.is_empty() && !url_lower.contains("youtube.com") {
        return UnlockStatus::Failed;
    }
    // 送中信号集（subs-check-pro 同款扩充）：跳转残留链接 / JSON state 地区
    // 标记 / CN IP 常见落地页，任一命中即 CN 路由
    let lower = resp.body.to_lowercase();
    let cn_signal = lower.contains("www.google.cn")
        || lower.contains("\"gl\":\"cn\"")
        || lower.contains("youtube.com/unsupported_browser");
    if cn_signal {
        return UnlockStatus::No;
    }
    if lower.contains("premium is not available in your country")
        || lower.contains("premium is not available in your region")
    {
        return UnlockStatus::No;
    }
    // 上游 2026-12 修正："youtube premium" 仅是产品名，会出现在未开通/导航文案中造成假阳性；
    // 必须命中具体服务能力标记（ad-free 或 spunlimited）才判可用。
    let unlocked = lower.contains("ad-free") || lower.contains("spunlimited");
    if unlocked {
        UnlockStatus::Yes
    } else {
        UnlockStatus::No
    }
}

/// Netflix 单标题探测结论（结合 HTTP 状态码、重定向落点与正文不可用文案）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NetflixTitleProbe {
    /// 标题页可访问（合法 2xx/301 且落点/正文无地区不可用提示）
    Available,
    /// 该标题在当前地区不可用（404、重定向离题、或 200 页含 "Oh no!" / 不可用文案）
    Unavailable,
    /// IP / 地区明确封禁（403 / 451）
    Banned,
    /// 网络/服务端临时错误（5xx 等）
    Error,
}

/// Netflix 单标题响应分类（纯函数；叠加 subs-check-pro 正文与 URL 校验防 200 假阳性）
fn classify_netflix_title(
    resp: &ServiceResponse,
    title_id: &str,
    expected_keyword: &str,
) -> NetflixTitleProbe {
    let lower = resp.body.to_lowercase();
    if lower.contains("oh no!")
        || lower.contains("isn't available to watch in your country")
        || lower.contains("isn’t available to watch in your country")
        || lower.contains("is not available to watch in your country")
    {
        return NetflixTitleProbe::Unavailable;
    }
    if resp.status == 403 || resp.status == 451 {
        return NetflixTitleProbe::Banned;
    }
    if resp.status == 404 {
        return NetflixTitleProbe::Unavailable;
    }
    if (200..300).contains(&resp.status) || resp.status == 301 {
        let url_lower = resp.final_url.to_lowercase();
        let expected_path = format!("/title/{}", title_id);
        let valid_url =
            url_lower.is_empty() || (url_lower.contains("netflix.com") && url_lower.contains(&expected_path));
        if !valid_url {
            return NetflixTitleProbe::Unavailable;
        }
        // 若正文非空且预期片名存在，做片名确认（防止 200 登录/拦截页假阳性）
        if !resp.body.trim().is_empty()
            && !expected_keyword.is_empty()
            && !lower.contains(&expected_keyword.to_lowercase())
        {
            return NetflixTitleProbe::Unavailable;
        }
        return NetflixTitleProbe::Available;
    }
    NetflixTitleProbe::Error
}

/// Netflix title 双探 → 结论（纯函数）。
/// 非自制剧 81280792（LEGO Ninjago）/ 自制剧 70143836（Breaking Bad）：
/// Banned=封禁 No；非自制 Available=全解锁 Yes；非自制 Unavailable 且自制 Available=仅自制剧 Risky。
fn netflix_conclude(
    non_original: Option<NetflixTitleProbe>,
    original: Option<NetflixTitleProbe>,
) -> UnlockStatus {
    match (non_original, original) {
        (Some(NetflixTitleProbe::Banned), _) | (_, Some(NetflixTitleProbe::Banned)) => {
            UnlockStatus::No
        }
        (Some(NetflixTitleProbe::Available), _) => UnlockStatus::Yes,
        (Some(NetflixTitleProbe::Unavailable), Some(NetflixTitleProbe::Available)) => {
            UnlockStatus::Risky
        }
        (None | Some(NetflixTitleProbe::Error), None | Some(NetflixTitleProbe::Error)) => {
            UnlockStatus::Failed
        }
        _ => UnlockStatus::No,
    }
}

/// Disney+ 响应是否明确为地区/法律封禁（HTTP 451 或明确地理封锁文案；普通无标记 403 归 WAF/风控）
fn disney_is_banned(status: u16, body: &str) -> bool {
    if status == 451 {
        return true;
    }
    let lower = body.to_lowercase();
    [
        "forbidden-location",
        "unsupported_country",
        "not available in your country",
        "not available in your region",
        "403 error",
    ]
    .iter()
    .any(|m| lower.contains(m))
}

/// Disney+ graphql 证据 → 结论（纯函数）。
/// JP 在 graphql 恒不返回 inSupportedLocation=true 但实际已解锁（上游特判）。
fn disney_conclude(region: Option<&str>, in_supported: Option<bool>) -> UnlockStatus {
    let Some(region) = region else {
        return UnlockStatus::No;
    };
    if region.eq_ignore_ascii_case("JP") {
        return UnlockStatus::Yes;
    }
    match in_supported {
        Some(true) => UnlockStatus::Yes,
        // false = 即将上线/不支持地区，当前不可用
        _ => UnlockStatus::No,
    }
}

/// Disney+ 主页回退：`region":"XX` 提取（graphql 拿不到区域信息时兜底）
fn extract_disney_main_region(body: &str) -> Option<String> {
    let hay = body.as_bytes();
    let needle: &[u8] = b"region\":\"";
    for i in 0..hay.len().saturating_sub(needle.len()) {
        if &hay[i..i + needle.len()] == needle {
            let take: Vec<u8> = hay[i + needle.len()..]
                .iter()
                .copied()
                .take_while(|&b| b != b'"' && b != b'\\')
                .take(8)
                .collect();
            if !take.is_empty() {
                return Some(String::from_utf8_lossy(&take).to_string());
            }
        }
    }
    None
}

/// 服务探测 URL（Claude 主判据走 trace 端点）
pub fn service_url(service: UnlockService) -> &'static str {
    match service {
        UnlockService::Gemini => "https://gemini.google.com",
        UnlockService::Claude => CLAUDE_TRACE_URL,
        UnlockService::Chatgpt => CHATGPT_COOKIES_URL,
        UnlockService::Netflix => NETFLIX_CDN_URL,
        UnlockService::Disney => DISNEY_DEVICES_URL,
        UnlockService::Youtube => YOUTUBE_PREMIUM_URL,
        UnlockService::Copilot => COPILOT_HOME_URL,
    }
}

/// 经出口端口请求服务页面（跟随重定向、读正文）。
/// 调用方负责先把出口钉到目标节点——此函数只管"发出请求并取回响应"。
async fn fetch_service_response(
    client: &reqwest::Client,
    url: &str,
) -> Result<ServiceResponse, AppError> {
    fetch_service_response_streaming(client, url, &[], None).await
}

/// 带附加头的请求变体（ChatGPT origin/referer、iOS 客户端头等）
async fn fetch_service_response_with(
    client: &reqwest::Client,
    url: &str,
    headers: &[(&str, &str)],
) -> Result<ServiceResponse, AppError> {
    fetch_service_response_streaming(client, url, headers, None).await
}

/// 正文读取上限：2MB（实测 Gemini 首页已涨至 ~920KB，扩至 2MB 防止接近 1MB 截断漏匹配尾部地区码）
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// 单请求等待响应头阶段超时
const HEADERS_TIMEOUT: Duration = Duration::from_secs(12);
/// 流式分块正文读取阶段总时间上限
const STREAMING_TIMEOUT: Duration = Duration::from_secs(12);

/// 流式分块读取 + 早停谓词 + 超时容错的核心请求函数。
///
/// 针对慢速高延迟节点（如 200 Kbps = 25 KB/s、RTT 1068ms）进行优化：
/// 1. 分阶段超时：等待响应头 12s，流式分块读取 12s。
/// 2. 早停（Early-Stop）：每读到一个 chunk 调用 `early_stop`，若返回 true 立即提前截断。
/// 3. 超时容错：若流式读取发生超时或截断错误，只要状态码为 200 且已读取非空正文，
///    依然构造 Ok(ServiceResponse) 返回给分类器，避免直接判定为 Failed。
async fn fetch_service_response_streaming(
    client: &reqwest::Client,
    url: &str,
    headers: &[(&str, &str)],
    early_stop: Option<&(dyn Fn(&str) -> bool + Send + Sync)>,
) -> Result<ServiceResponse, AppError> {
    let mut req = client
        .get(url)
        .header("user-agent", BROWSER_UA)
        .header("accept-language", "en-US,en;q=0.9");
    for (k, v) in headers {
        req = req.header(*k, *v);
    }

    // 阶段1：等待响应头
    let resp = match tokio::time::timeout(HEADERS_TIMEOUT, req.send()).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return Err(AppError::Network(format!("请求 {} 失败: {}", url, e))),
        Err(_) => {
            return Err(AppError::Network(format!(
                "请求 {} 等待响应头超时 ({}s)",
                url,
                HEADERS_TIMEOUT.as_secs()
            )))
        }
    };

    let status = resp.status().as_u16();
    let final_url = resp.url().to_string();

    // 阶段2：流式分块读取，带早停与时间上限
    let mut body_bytes = Vec::new();
    let stream_deadline = tokio::time::Instant::now() + STREAMING_TIMEOUT;
    let mut mut_resp = resp;
    let mut read_interrupted = false;
    let mut hit_early_stop = false;

    while body_bytes.len() < MAX_BODY_BYTES {
        let now = tokio::time::Instant::now();
        if now >= stream_deadline {
            read_interrupted = true;
            break;
        }
        let remaining_time = stream_deadline - now;
        match tokio::time::timeout(remaining_time, mut_resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                let to_take = chunk.len().min(MAX_BODY_BYTES - body_bytes.len());
                body_bytes.extend_from_slice(&chunk[..to_take]);

                if let Some(predicate) = early_stop {
                    let current_text = String::from_utf8_lossy(&body_bytes);
                    if predicate(&current_text) {
                        hit_early_stop = true;
                        break;
                    }
                }
                if to_take < chunk.len() {
                    break;
                }
            }
            Ok(Ok(None)) => {
                // 正常 EOF
                break;
            }
            Ok(Err(_e)) => {
                read_interrupted = true;
                break;
            }
            Err(_) => {
                read_interrupted = true;
                break;
            }
        }
    }

    // 关键容错：若流式读取被中断（超时或网络错误），但已获得非空正文且状态码为 200，
    // 依然构造有效响应交付分类器，不判 Failed
    if read_interrupted && body_bytes.is_empty() {
        return Err(AppError::Network(format!(
            "读取 {} 流式响应未获取到数据即中断",
            url
        )));
    }
    if read_interrupted && status != 200 && body_bytes.is_empty() {
        return Err(AppError::Network(format!(
            "读取 {} 流式响应中断且状态码为 {}",
            url, status
        )));
    }

    let truncated = !hit_early_stop && (read_interrupted || body_bytes.len() >= MAX_BODY_BYTES);
    let body = String::from_utf8_lossy(&body_bytes).into_owned();
    Ok(ServiceResponse {
        status,
        final_url,
        body,
        truncated,
    })
}

/// Copilot API 响应是否直接证明全解锁（纯函数，subs-check-pro 2026-12 同款）：
/// 2xx 且 JSON 含非空 `id` 与两位大写 `regionCode` → 单请求直通 Yes。
fn copilot_api_ok(api: &ServiceResponse) -> bool {
    if !(200..300).contains(&api.status) {
        return false;
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&api.body) else {
        return false;
    };
    let has_id = v
        .get("id")
        .and_then(|s| s.as_str())
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let valid_region = v
        .get("regionCode")
        .and_then(|s| s.as_str())
        .map(|s| {
            let trimmed = s.trim();
            trimmed.len() == 2 && trimmed.chars().all(|ch| ch.is_ascii_alphabetic())
        })
        .unwrap_or(false);
    has_id && valid_region
}

/// Copilot 主页是否被 Cloudflare 拦截（纯函数）
fn is_cloudflare_block_body(body: &str) -> bool {
    let lower = body.to_lowercase();
    lower.contains("attention required! | cloudflare")
        || lower.contains("sorry, you have been blocked")
        || lower.contains("you are unable to access")
}

/// Copilot 主页可达性（纯函数，subs-check-pro 2026-12 同款）：
/// 状态 2xx、落点仍在 `copilot.microsoft.com`（未跳 `cn.bing`/`blocked`/`sorry`）且无 Cloudflare 拦截页。
fn copilot_home_ok(home: &ServiceResponse) -> bool {
    let lower = home.final_url.to_lowercase();
    if lower.contains("cn.bing") || lower.contains("blocked") || lower.contains("sorry") {
        return false;
    }
    if !(200..300).contains(&home.status) || is_cloudflare_block_body(&home.body) {
        return false;
    }
    // 确认最终落点主机名仍在 copilot.microsoft.com（兼容空 URL 夹具）
    lower.is_empty() || lower.contains("copilot.microsoft.com")
}

/// Copilot API 未直通时结合主页复核的分类结论（纯函数）：
/// - 主页不可达：408/429/5xx 归 Failed，其余归 No；
/// - 主页可达：API 返回 401（仅未登录，服务可达）判 Yes，其余（403/非 2xx/网络失败）判 Risky（仅 Web 可用）。
fn classify_copilot_fallback(
    api: Option<&ServiceResponse>,
    home: Option<&ServiceResponse>,
) -> UnlockStatus {
    let Some(h) = home else {
        return UnlockStatus::Failed;
    };
    if !copilot_home_ok(h) {
        if h.status == 408 || h.status == 429 || h.status >= 500 {
            return UnlockStatus::Failed;
        }
        return UnlockStatus::No;
    }
    match api {
        Some(a) if a.status == 401 => UnlockStatus::Yes,
        _ => UnlockStatus::Risky,
    }
}

/// 单服务探测分发：AI 服务走「单 GET / API 优先 + 纯分类器」；
/// Netflix / Disney+ 需要多步交互，走各自专用探测。
async fn probe_service(
    client: &reqwest::Client,
    service: UnlockService,
    params: &UnlockCheckParams,
) -> UnlockStatus {
    match service {
        UnlockService::Gemini => {
            // 早停条件：提取到地区码、回退 marker、或正向/负向明确文案（命中后无需再下载几百 KB 静态脚本）
            let early_stop = |body: &str| {
                extract_gemini_region(body).is_some()
                    || body.contains(&params.gemini_marker)
                    || {
                        let lower = body.to_lowercase();
                        lower.contains("isn't currently supported")
                            || lower.contains("not available in your country")
                            || lower.contains("not supported in your country")
                    }
            };
            let main_res = fetch_service_response_streaming(
                client,
                service_url(service),
                &[(
                    "accept",
                    "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                )],
                Some(&early_stop),
            )
            .await;

            let hit_sorry = main_res
                .as_ref()
                .map(|r| r.final_url.contains("/sorry/"))
                .unwrap_or(false);
            let main_status = match main_res {
                Ok(resp) => classify_gemini(&resp, params),
                Err(_) => UnlockStatus::Failed,
            };

            // 若主请求已确定 Yes，或已确定非 /sorry/ 的 Risky（如 EEA/UK/CH/NG Tasks 排除区或 403 风控），直接返回
            if main_status == UnlockStatus::Yes || (main_status == UnlockStatus::Risky && !hit_sorry)
            {
                return main_status;
            }

            // 主请求返回 No、Failed，或触发 /sorry/ Bot 盾：
            // 回退查询轻量级 policies.google.com（无 Cookie、不触发 bot 检测）核验出口归属地。
            let policies_early_stop = |body: &str| {
                extract_gemini_region(body).is_some()
                    || extract_policies_region(body).is_some()
            };
            match fetch_service_response_streaming(
                client,
                GOOGLE_POLICIES_URL,
                &[],
                Some(&policies_early_stop),
            )
            .await
            {
                Ok(p) => {
                    let pol_status = classify_gemini_policies(&p);
                    if hit_sorry {
                        // /sorry/ 场景：若出口本身在封禁区（如 CN），降级为 No；否则保留 Risky（风控提示）
                        if pol_status == UnlockStatus::No {
                            UnlockStatus::No
                        } else {
                            UnlockStatus::Risky
                        }
                    } else {
                        pol_status
                    }
                }
                Err(_) => main_status,
            }
        }
        UnlockService::Claude => {
            // 主判据：cdn-cgi/trace 的 loc=XX + 封禁列表 + 官方 2026-11-12 支持清单
            if let Ok(resp) = fetch_service_response(client, CLAUDE_TRACE_URL).await {
                if let Some(v) = classify_claude_trace(&resp) {
                    return v;
                }
            }
            // 回退：旧重定向判据（trace 端点结构变化/不可用时不至于整服务失明）
            match fetch_service_response(client, CLAUDE_HOME_URL).await {
                Ok(resp) => classify_claude_legacy(&resp, params),
                Err(_) => UnlockStatus::Failed,
            }
        }
        UnlockService::Chatgpt => {
            // Web 层：cookie_requirements（补 platform.openai.com 头对齐 lmc999
            // 侧现行实现，降低被 Cloudflare 归为异常流量的 403 误报）
            let web = match fetch_service_response_with(
                client,
                CHATGPT_COOKIES_URL,
                &[
                    ("origin", "https://platform.openai.com"),
                    ("referer", "https://platform.openai.com/"),
                ],
            )
            .await
            {
                Ok(resp) => resp,
                Err(_) => return UnlockStatus::Failed,
            };
            match classify_chatgpt_web(&web, params) {
                UnlockStatus::Yes => {
                    // Web 通过 → 叠加客户端探测（补全移动端头对齐 subs-check-pro 2026-12）：
                    // App 侧被挡 = 仅 Web 可用（Risky）；根路径 type="dc" 403 属正向信号直接放行
                    match fetch_service_response_with(
                        client,
                        CHATGPT_IOS_URL,
                        &[
                            ("user-agent", "Mozilla/5.0 (iPhone; CPU iPhone OS 16_6_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/16G29 ChatGPT/3.0"),
                            ("accept", "application/json"),
                            ("content-type", "application/json"),
                            ("x-requested-with", "com.openai.chatgpt"),
                            ("referer", "https://chat.openai.com/"),
                            ("origin", "https://chat.openai.com"),
                            ("sec-fetch-site", "same-origin"),
                            ("sec-ch-ua-mobile", "?1"),
                        ],
                    )
                    .await
                    {
                        Ok(r) if chatgpt_client_blocked(&r) => UnlockStatus::Risky,
                        // 客户端探测网络失败不连坐：Web 判据已通过
                        _ => UnlockStatus::Yes,
                    }
                }
                other => other,
            }
        }
        UnlockService::Copilot => {
            // API 优先（subs-check-pro 2026-12 同款）：先探 /c/api/user，返回有效 id + regionCode 单请求直通 Yes；
            // 未直通时再回退主页校验实际服务入口，降低正常节点的请求次数。
            let api = fetch_service_response_with(
                client,
                COPILOT_API_URL,
                &[("accept", "application/json")],
            )
            .await
            .ok();
            if let Some(ref a) = api {
                if copilot_api_ok(a) {
                    return UnlockStatus::Yes;
                }
            }
            let home = fetch_service_response_with(
                client,
                COPILOT_HOME_URL,
                &[(
                    "accept",
                    "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                )],
            )
            .await
            .ok();
            classify_copilot_fallback(api.as_ref(), home.as_ref())
        }
        UnlockService::Netflix => probe_netflix(client).await,
        UnlockService::Disney => probe_disney(client).await,
        UnlockService::Youtube => {
            match fetch_service_response_with(
                client,
                YOUTUBE_PREMIUM_URL,
                &[
                    (
                        "accept",
                        "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
                    ),
                    ("sec-fetch-mode", "navigate"),
                    ("sec-fetch-site", "none"),
                ],
            )
            .await
            {
                Ok(resp) => classify_youtube(&resp),
                Err(_) => UnlockStatus::Failed,
            }
        }
    }
}

/// Netflix 探测：并发 title 双探为主判据（叠加正文/URL 校验，准确区分全解锁与仅自制剧），
/// fast.com CDN 退居降级参考
async fn probe_netflix(client: &reqwest::Client) -> UnlockStatus {
    // 主判据：并发探测非自制剧（81280792 LEGO Ninjago）与自制剧（70143836 Breaking Bad）
    // 许多仅解锁自制剧的机房 IP 访问 fast.com 也会返回 200，不能仅凭 CDN 200 判全解锁。
    let (non_original, original) = tokio::join!(
        netflix_title_probe(client, "81280792", "LEGO Ninjago"),
        netflix_title_probe(client, "70143836", "Breaking Bad")
    );
    let concluded = netflix_conclude(non_original, original);
    if concluded != UnlockStatus::Failed {
        return concluded;
    }

    // 降级参考：仅当 title 双探均无法拿到有效结论时，回退查 fast.com CDN
    match fetch_service_response(client, NETFLIX_CDN_URL).await {
        Ok(r) if r.status == 403 || r.status == 451 => UnlockStatus::No,
        Ok(r) if (200..300).contains(&r.status) => {
            let has_region = serde_json::from_str::<serde_json::Value>(&r.body)
                .ok()
                .and_then(|v| {
                    v.get("targets")?
                        .get(0)?
                        .get("location")?
                        .get("country")?
                        .as_str()
                        .map(|_| true)
                })
                .unwrap_or(false);
            if has_region {
                // 无法证实非自制剧解锁时保守记为 Risky（仅自制/部分可达）
                UnlockStatus::Risky
            } else {
                UnlockStatus::Failed
            }
        }
        _ => UnlockStatus::Failed,
    }
}

async fn netflix_title_probe(
    client: &reqwest::Client,
    title_id: &str,
    expected_keyword: &str,
) -> Option<NetflixTitleProbe> {
    let url = format!("https://www.netflix.com/title/{}", title_id);
    fetch_service_response_with(
        client,
        &url,
        &[(
            "accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )],
    )
    .await
    .ok()
    .map(|r| classify_netflix_title(&r, title_id, expected_keyword))
}

/// Disney+ 探测：devices → token → graphql 三步（上游同款匿名设备流程）
async fn probe_disney(client: &reqwest::Client) -> UnlockStatus {
    // 步骤1：设备注册拿 assertion（451/地理封锁文案=No；普通无标记 403=WAF/IP 风控 Risky）
    let dev_resp = match client
        .post(DISNEY_DEVICES_URL)
        .header("user-agent", BROWSER_UA)
        .header("accept", "application/json")
        .header("accept-language", "en-US,en;q=0.9")
        .header("authorization", DISNEY_AUTH)
        .header("content-type", "application/json")
        .body(DISNEY_ASSERTION)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return UnlockStatus::Failed,
    };
    let dev_status = dev_resp.status().as_u16();
    let dev_text = dev_resp.text().await.unwrap_or_default();
    if disney_is_banned(dev_status, &dev_text) {
        return UnlockStatus::No;
    }
    if dev_status == 403 {
        return UnlockStatus::Risky;
    }
    if !(200..300).contains(&dev_status) {
        return UnlockStatus::Failed;
    }
    let assertion = match serde_json::from_str::<serde_json::Value>(&dev_text)
        .ok()
        .and_then(|v| v.get("assertion")?.as_str().map(String::from))
    {
        Some(a) if !a.is_empty() => a,
        _ => return UnlockStatus::Failed,
    };

    // 步骤2：token 交换拿 refresh_token（forbidden-location/451=封禁地区）
    let token_body = DISNEY_TOKEN_BODY.replace("DISNEYASSERTION", &assertion);
    let token_resp = match client
        .post(DISNEY_TOKEN_URL)
        .header("user-agent", BROWSER_UA)
        .header("accept", "application/json")
        .header("accept-language", "en-US,en;q=0.9")
        .header("authorization", DISNEY_AUTH)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(token_body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return UnlockStatus::Failed,
    };
    let token_status = token_resp.status().as_u16();
    let token_text = token_resp.text().await.unwrap_or_default();
    if disney_is_banned(token_status, &token_text) {
        return UnlockStatus::No;
    }
    if token_status == 403 {
        return UnlockStatus::Risky;
    }
    if !(200..300).contains(&token_status) {
        return UnlockStatus::Failed;
    }
    let refresh_token = match serde_json::from_str::<serde_json::Value>(&token_text)
        .ok()
        .and_then(|v| v.get("refresh_token")?.as_str().map(String::from))
    {
        Some(t) if !t.is_empty() => t,
        _ => return UnlockStatus::No,
    };

    // 步骤3：graphql 会话查询拿地区 + inSupportedLocation
    let query = format!(
        r#"{{"query":"mutation refreshToken($input: RefreshTokenInput!) {{refreshToken(refreshToken: $input) {{activeSession {{sessionId}}}}}}","variables":{{"input":{{"refreshToken":"{}"}}}}}}"#,
        refresh_token
    );
    let gql_resp = match client
        .post(DISNEY_GRAPHQL_URL)
        .header("user-agent", BROWSER_UA)
        .header("accept", "application/json")
        .header("accept-language", "en-US,en;q=0.9")
        .header("authorization", DISNEY_AUTH)
        .header("content-type", "application/json")
        .body(query)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return UnlockStatus::Failed,
    };
    let gql_status = gql_resp.status().as_u16();
    let gql_text = gql_resp.text().await.unwrap_or_default();
    if disney_is_banned(gql_status, &gql_text) {
        return UnlockStatus::No;
    }
    if gql_status == 403 {
        return UnlockStatus::Risky;
    }
    if !(200..300).contains(&gql_status) {
        return UnlockStatus::Failed;
    }
    let region = extract_json_string_field(&gql_text, "countryCode");
    match region {
        Some(r) => {
            let supported = extract_json_bool_field(&gql_text, "inSupportedLocation");
            disney_conclude(Some(&r), supported)
        }
        // graphql 无区域信息：主页兜底（region":"XX"）
        None => match fetch_service_response(client, "https://www.disneyplus.com/").await {
            Ok(resp) => match extract_disney_main_region(&resp.body) {
                Some(_) => UnlockStatus::Yes,
                None => UnlockStatus::No,
            },
            Err(_) => UnlockStatus::No,
        },
    }
}

/// 轻量 JSON 字段提取（graphql 响应无严格 schema，逐字段正则式扫描足够）
fn extract_json_string_field(body: &str, field: &str) -> Option<String> {
    let hay = body.as_bytes();
    let mut probe = format!("\"{}\":", field).into_bytes();
    probe.push(b'"');
    let needle: &[u8] = &probe;
    for i in 0..hay.len().saturating_sub(needle.len()) {
        if &hay[i..i + needle.len()] == needle {
            let start = i + needle.len();
            let take: Vec<u8> = hay[start..]
                .iter()
                .copied()
                .take_while(|&b| b != b'"' && b != b'\\')
                .take(16)
                .collect();
            if !take.is_empty() {
                return Some(String::from_utf8_lossy(&take).to_string());
            }
        }
    }
    None
}

fn extract_json_bool_field(body: &str, field: &str) -> Option<bool> {
    let hay = body.as_bytes();
    let needle: &[u8] = &format!("\"{}\":", field).into_bytes();
    for i in 0..hay.len().saturating_sub(needle.len()) {
        if &hay[i..i + needle.len()] == needle {
            let rest = &hay[i + needle.len()..];
            if rest.starts_with(b"true") {
                return Some(true);
            }
            if rest.starts_with(b"false") {
                return Some(false);
            }
        }
    }
    None
}

/// 出口信息聚合（IP/归属国/hosting/proxy/ISP）
#[derive(Debug, Clone, Default)]
pub struct EgressInfo {
    pub ip: Option<String>,
    pub country_code: Option<String>,
    pub hosting: Option<bool>,
    pub proxy_flag: Option<bool>,
    pub isp: Option<String>,
}

/// 出口 GeoIP 轮询起点计数器（Round-Robin 均衡分摊请求，避免单源被限流或封禁）
static EGRESS_SOURCE_COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

async fn fetch_egress_info_source(client: &reqwest::Client, index: usize) -> Result<EgressInfo, AppError> {
    match index % 4 {
        0 => {
            // Source 1: ip.sb
            let resp = client
                .get("https://api.ip.sb/geoip")
                .header("user-agent", BROWSER_UA)
                .timeout(Duration::from_secs(8))
                .send()
                .await
                .map_err(|e| AppError::Network(format!("ip.sb 查询失败: {}", e)))?;
            if !resp.status().is_success() {
                return Err(AppError::Network(format!("ip.sb 返回 HTTP {}", resp.status())));
            }
            let v: serde_json::Value = resp.json().await
                .map_err(|e| AppError::Network(format!("解析 ip.sb 响应失败: {}", e)))?;
            let ip = str_field(&v, "ip");
            if ip.is_none() {
                return Err(AppError::Network("ip.sb 缺少 ip 字段".to_string()));
            }
            Ok(EgressInfo {
                ip,
                country_code: str_field(&v, "country_code").or_else(|| str_field(&v, "countryCode")),
                hosting: None,
                proxy_flag: None,
                isp: str_field(&v, "isp").or_else(|| str_field(&v, "organization")),
            })
        }
        1 => {
            // Source 2: freeipapi
            let resp = client
                .get("https://free.freeipapi.com/api/v1/json")
                .header("user-agent", BROWSER_UA)
                .timeout(Duration::from_secs(8))
                .send()
                .await
                .map_err(|e| AppError::Network(format!("freeipapi 查询失败: {}", e)))?;
            if !resp.status().is_success() {
                return Err(AppError::Network(format!("freeipapi 返回 HTTP {}", resp.status())));
            }
            let v: serde_json::Value = resp.json().await
                .map_err(|e| AppError::Network(format!("解析 freeipapi 响应失败: {}", e)))?;
            let ip = str_field(&v, "ipAddress").or_else(|| str_field(&v, "ip"));
            if ip.is_none() {
                return Err(AppError::Network("freeipapi 缺少 ip 字段".to_string()));
            }
            Ok(EgressInfo {
                ip,
                country_code: str_field(&v, "countryCode").or_else(|| str_field(&v, "country_code")),
                hosting: None,
                proxy_flag: bool_field(&v, "isProxy"),
                isp: str_field(&v, "asnOrganization").or_else(|| str_field(&v, "isp")),
            })
        }
        2 => {
            // Source 3: ip-api.com
            let resp = client
                .get("http://ip-api.com/json?fields=status,query,countryCode,isp,proxy,hosting&lang=zh-CN")
                .header("user-agent", BROWSER_UA)
                .timeout(Duration::from_secs(8))
                .send()
                .await
                .map_err(|e| AppError::Network(format!("ip-api 查询失败: {}", e)))?;
            if !resp.status().is_success() {
                return Err(AppError::Network(format!("ip-api 返回 HTTP {}", resp.status())));
            }
            let v: serde_json::Value = resp.json().await
                .map_err(|e| AppError::Network(format!("解析 ip-api 响应失败: {}", e)))?;
            if v.get("status").and_then(|s| s.as_str()) == Some("fail") {
                return Err(AppError::Network("ip-api 查询状态为 fail".to_string()));
            }
            let ip = str_field(&v, "query");
            if ip.is_none() {
                return Err(AppError::Network("ip-api 缺少 query 字段".to_string()));
            }
            Ok(EgressInfo {
                ip,
                country_code: str_field(&v, "countryCode"),
                hosting: bool_field(&v, "hosting"),
                proxy_flag: bool_field(&v, "proxy"),
                isp: str_field(&v, "isp"),
            })
        }
        _ => {
            // Source 4: ipwho.is
            let resp = client
                .get("https://ipwho.is/")
                .header("user-agent", BROWSER_UA)
                .timeout(Duration::from_secs(8))
                .send()
                .await
                .map_err(|e| AppError::Network(format!("ipwho.is 查询失败: {}", e)))?;
            if !resp.status().is_success() {
                return Err(AppError::Network(format!("ipwho.is 返回 HTTP {}", resp.status())));
            }
            let v: serde_json::Value = resp.json().await
                .map_err(|e| AppError::Network(format!("解析 ipwho.is 响应失败: {}", e)))?;
            if v.get("success").and_then(|b| b.as_bool()) == Some(false) {
                return Err(AppError::Network("ipwho.is 查询状态为失败".to_string()));
            }
            let ip = str_field(&v, "ip");
            if ip.is_none() {
                return Err(AppError::Network("ipwho.is 缺少 ip 字段".to_string()));
            }
            let isp = v.get("connection")
                .and_then(|c| c.get("isp"))
                .and_then(|s| s.as_str())
                .map(String::from);
            let hosting = v.get("security")
                .and_then(|s| s.get("hosting"))
                .and_then(|b| b.as_bool());
            let proxy_flag = v.get("security")
                .and_then(|s| s.get("proxy"))
                .and_then(|b| b.as_bool());
            Ok(EgressInfo {
                ip,
                country_code: str_field(&v, "country_code"),
                hosting,
                proxy_flag,
                isp,
            })
        }
    }
}

/// 出口信息查询（经出口端口）：采用 4 源 Round-Robin 均衡轮询与故障转移。
/// 候选源包含：
/// 0. api.ip.sb
/// 1. free.freeipapi.com
/// 2. ip-api.com
/// 3. ipwho.is
/// 若当前源发生限流、TCP Reset 或超时，自动故障转移至下一源，保障批量测速时 IP 解析的高可用性。
pub async fn fetch_egress_info(client: &reqwest::Client) -> Result<EgressInfo, AppError> {
    let start_idx = EGRESS_SOURCE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut last_err = None;
    for attempt in 0..4 {
        let idx = (start_idx + attempt) % 4;
        match fetch_egress_info_source(client, idx).await {
            Ok(info) => return Ok(info),
            Err(e) => {
                log::debug!("[unlock] 出口 GeoIP 数据源 [{}] 查询失败，故障转移至下一个: {}", idx, e);
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| AppError::Network("所有出口 GeoIP 数据源查询均失败".to_string())))
}

fn str_field(v: &serde_json::Value, k: &str) -> Option<String> {
    v.get(k).and_then(|x| x.as_str()).map(|s| s.to_string())
}

fn bool_field(v: &serde_json::Value, k: &str) -> Option<bool> {
    v.get(k).and_then(|x| x.as_bool())
}

/// 对"当前出口"执行一轮完整检测。
///
/// `egress_port`：流量出口的本地 mixed 端口——主实例（selector 已被调用方
/// 切到目标节点）传 mixed_port；test-core 专属端口（inbound 规则已钉死到
/// 目标节点）传 port_base+i。检测语义两种通道完全一致。
/// services 为空时只做 ip 层；with_ip=false 跳过 ip 层。
///
/// 各服务 + ip 层全部并行：单服务经代理远端往返 2-5s，串行六服务 15-30s
/// 是单节点检测的耗时大头；各探测相互独立无共享状态，墙钟时间收敛到
/// 最慢一路（Disney+ 三步交互约 5-8s）。
pub async fn check_current_exit(
    egress_port: u16,
    services: &[UnlockService],
    with_ip: bool,
    params: &UnlockCheckParams,
) -> Result<UnlockCheckResult, AppError> {
    let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{}", egress_port))
        .map_err(|e| AppError::Network(format!("创建本地代理客户端失败: {}", e)))?;
    let client = reqwest::Client::builder()
        .proxy(proxy)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(25))
        .build()
        .map_err(|e| AppError::Network(e.to_string()))?;

    // 并行任务组：探测枚举 + ip 层（JoinSet 要求同型任务，用 ProbeOutcome 分派）
    enum ProbeOutcome {
        Service(String, UnlockStatus),
        Ip(Result<EgressInfo, AppError>),
    }
    let mut join_set = tokio::task::JoinSet::new();
    for &service in services {
        join_set.spawn({
            let client = client.clone();
            let params = params.clone();
            async move {
                let status = probe_service(&client, service, &params).await;
                ProbeOutcome::Service(service.as_str().to_string(), status)
            }
        });
    }
    if with_ip {
        join_set.spawn({
            let client = client.clone();
            async move { ProbeOutcome::Ip(fetch_egress_info(&client).await) }
        });
    }

    let mut service_results = Vec::with_capacity(services.len());
    let mut ip_result: Option<EgressInfo> = None;
    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok(ProbeOutcome::Service(name, status)) => service_results.push((name, status)),
            Ok(ProbeOutcome::Ip(Ok(info))) => ip_result = Some(info),
            Ok(ProbeOutcome::Ip(Err(e))) => {
                // ip 层失败不判 Failed——服务层结果依然有效，仅 IP 层缺省
                log::debug!("[unlock] ip 层查询失败（结果保留服务层字段）: {}", e);
            }
            Err(e) => log::debug!("[unlock] 并行探测任务异常: {}", e),
        }
    }

    let mut result = UnlockCheckResult {
        node_tag: String::new(), // 由调用方回填
        services: std::collections::HashMap::new(),
        egress_ip: None,
        country_code: None,
        hosting: None,
        proxy_flag: None,
        isp: None,
        tested_at: chrono::Utc::now().timestamp_millis(),
    };
    for (name, status) in service_results {
        result.services.insert(name, status);
    }
    // ip 层失败不判 Failed——服务层结果依然有效，仅 IP 层缺省
    if let Some(info) = ip_result {
        result.egress_ip = info.ip;
        result.country_code = info.country_code;
        result.hosting = info.hosting;
        result.proxy_flag = info.proxy_flag;
        result.isp = info.isp;
    }

    Ok(result)
}

/// 为单元测试暴露的响应构造器（生产代码不使用）
#[cfg(test)]
pub(crate) fn test_response(status: u16, final_url: &str, body: &str) -> ServiceResponse {
    test_response_truncated(status, final_url, body, false)
}

#[cfg(test)]
pub(crate) fn test_response_truncated(status: u16, final_url: &str, body: &str, truncated: bool) -> ServiceResponse {
    ServiceResponse {
        status,
        final_url: final_url.to_string(),
        body: body.to_string(),
        truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> UnlockCheckParams {
        UnlockCheckParams::default()
    }

    // ---- Gemini：地区码主判据（2026-12 全球免费 Tasks 政策）+ marker 回退 ----

    #[test]
    fn gemini_available_via_alpha2_vcenbf() {
        // 首部 2.5KB 处注入的 "Vcenbf":"US" → Yes
        let body = r#"<!doctype html><html><head><script>window.WIZ_global_data={"Vcenbf":"US"};</script></head><body>"#;
        let resp = test_response(200, "https://gemini.google.com/", body);
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::Yes);
    }

    #[test]
    fn gemini_blocked_via_alpha2_vcenbf() {
        let body = r#"<!doctype html><html><head><script>window.WIZ_global_data={"Vcenbf":"CN"};</script></head><body>"#;
        let resp = test_response(200, "https://gemini.google.com/", body);
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::No);
    }

    #[test]
    fn gemini_truncated_stream_without_region_is_failed() {
        // 慢节点流式超时截断，未拿到地区码且未命中明确文案时，返回 Failed 触发备用源
        let resp = test_response_truncated(
            200,
            "https://gemini.google.com/",
            "<html><head><script>",
            true,
        );
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::Failed);
    }

    #[test]
    fn gemini_untruncated_app_url_is_yes() {
        let resp = test_response_truncated(
            200,
            "https://gemini.google.com/app",
            "<html>normal app</html>",
            false,
        );
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::Yes);
    }

    #[test]
    fn gemini_available_via_alpha3_region() {
        // 上游现行判据：,2,1,200,"USA" → 非封禁且非合规排除区即可用
        let body = r#"someprefix,2,1,200,"USA",other"#;
        let resp = test_response(200, "https://gemini.google.com/", body);
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::Yes);
    }

    #[test]
    fn gemini_escaped_quotes_viewer_session_region() {
        // viewer session 层 JSON 转义引号形态（\"SGP\"）
        let body = r#"[1,null,null,123,456,\"SGP\""#;
        assert_eq!(extract_gemini_region(body).as_deref(), Some("SGP"));
        let resp = test_response(200, "https://gemini.google.com/", body);
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::Yes);
    }

    #[test]
    fn gemini_blocked_region_via_alpha3() {
        // 注意夹具形态:needle 是 `,2,1,200,"XXX"`——`2` 前是逗号不是 `[`。
        let body = r#"prefix,2,1,200,"CHN",suffix"#;
        let resp = test_response(200, "https://gemini.google.com/", body);
        assert_eq!(
            classify_gemini(&resp, &params()),
            UnlockStatus::No,
            "封禁区三字码必须判 No"
        );
    }

    #[test]
    fn gemini_blocked_region_with_dual_feature_flags_is_risky() {
        // 封禁区但 edHLke + XgpeRd 双功能标记同时为 true：存在政策/定位矛盾，标 Risky
        let body = r#"prefix,2,1,200,"CHN",[45700351,null,true,"edHLke"],[45631641,null,true,"XgpeRd"]"#;
        let resp = test_response(200, "https://gemini.google.com/", body);
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::Risky);
    }

    #[test]
    fn gemini_451_is_no() {
        let resp = test_response(451, "https://gemini.google.com/", "");
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::No);
    }

    #[test]
    fn gemini_global_free_tasks_regions_are_yes() {
        // 2026-12-02/03 全球免费 Tasks 放开至 190+ 支持地区（含 SG/TW/HK/MO/AE 等）
        for code in ["US", "JP", "KR", "CA", "AU", "IN", "SG", "TW", "HK", "MO", "AE"] {
            let body = format!(r#"<script>window.WIZ_global_data={{"Vcenbf":"{code}"}};</script>"#);
            let resp = test_response(200, "https://gemini.google.com/", &body);
            assert_eq!(
                classify_gemini(&resp, &params()),
                UnlockStatus::Yes,
                "alpha-2 全球支持地区 {code} 必须判 Yes"
            );
        }
        for code in ["USA", "JPN", "KOR", "CAN", "AUS", "IND", "SGP", "TWN", "HKG", "MAC"] {
            for body in [
                format!(r#"prefix,2,1,200,"{code}",suffix"#),
                format!(r#"[1,null,null,123,456,"{code}""#),
            ] {
                let resp = test_response(200, "https://gemini.google.com/", &body);
                assert_eq!(
                    classify_gemini(&resp, &params()),
                    UnlockStatus::Yes,
                    "alpha-3 全球支持地区 {code}（形态 {body}）必须判 Yes"
                );
            }
        }
    }

    #[test]
    fn gemini_tasks_excluded_regions_are_risky() {
        // 仅 EEA（27 EU + NO/IS/LI）、英国（GB）、瑞士（CH）、尼日利亚（NG）Tasks 不可用 → Risky
        for code in ["DE", "FR", "NO", "IS", "LI", "GB", "CH", "NG"] {
            let body = format!(r#"<script>window.WIZ_global_data={{"Vcenbf":"{code}"}};</script>"#);
            let resp = test_response(200, "https://gemini.google.com/", &body);
            assert_eq!(
                classify_gemini(&resp, &params()),
                UnlockStatus::Risky,
                "alpha-2 Tasks 合规排除区 {code} 必须判 Risky"
            );
        }
        for code in ["DEU", "FRA", "NOR", "GBR", "CHE", "NGA"] {
            let body = format!(r#"prefix,2,1,200,"{code}",suffix"#);
            let resp = test_response(200, "https://gemini.google.com/", &body);
            assert_eq!(
                classify_gemini(&resp, &params()),
                UnlockStatus::Risky,
                "alpha-3 Tasks 合规排除区 {code} 必须判 Risky"
            );
        }
    }

    #[test]
    fn gemini_sorry_redirect_is_ip_risk_control() {
        // Google bot 风控落 /sorry/：是 IP 风险不是地区封锁
        let resp = test_response(200, "https://www.google.com/sorry/index", "");
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::Risky);
    }

    #[test]
    fn gemini_policies_fallback_extracts_region() {
        // 政策层片段形态:\d,\d,200,"XXX"（三字码）
        let body = r#"prefix 2,1,200,"SGP",null suffix"#;
        assert_eq!(extract_policies_region(body).as_deref(), Some("SGP"));
        // 无数字前缀的相似串不得误命中
        assert_eq!(extract_policies_region(r#"xx,200,"SGP""#), None);
    }

    #[test]
    fn gemini_policies_fallback_classification() {
        let ok_jp = test_response(200, "https://policies.google.com/terms", r#"2,1,200,"JPN""#);
        assert_eq!(classify_gemini_policies(&ok_jp), UnlockStatus::Yes);
        let ok_sg = test_response(200, "https://policies.google.com/terms", r#"2,1,200,"SGP""#);
        assert_eq!(classify_gemini_policies(&ok_sg), UnlockStatus::Yes);
        let risky_de = test_response(200, "https://policies.google.com/terms", r#"2,1,200,"DEU""#);
        assert_eq!(classify_gemini_policies(&risky_de), UnlockStatus::Risky);
        let blocked = test_response(200, "https://policies.google.com/terms", r#"2,1,200,"CHN""#);
        assert_eq!(classify_gemini_policies(&blocked), UnlockStatus::No);
        let none = test_response(200, "https://policies.google.com/terms", "普通条款页");
        assert_eq!(classify_gemini_policies(&none), UnlockStatus::No);
    }

    #[test]
    fn gemini_falls_back_to_settings_marker() {
        // 主判据无三字码时回退旧 marker（混淆 ID 轮换期间的自救通道）
        let body = r#"},[45772048,null,false],[45631641,null,true,"XgpeRd"],"#;
        let resp = test_response(200, "https://gemini.google.com/", body);
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::Yes);
    }

    #[test]
    fn gemini_custom_marker_from_settings_overrides_default() {
        // Google 再轮换混淆 ID 后用户改 settings——新 marker 必须立即生效
        let mut p = params();
        p.gemini_marker = "99999999,null,true".to_string();
        let resp = test_response(200, "https://gemini.google.com/", "xx99999999,null,trueyy");
        assert_eq!(classify_gemini(&resp, &p), UnlockStatus::Yes);
        // 默认 marker 不再命中且无三字码 → No
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::No);
    }

    #[test]
    fn gemini_region_blocked_page_is_200_without_any_marker() {
        let body = "<html>Not available in your country</html>";
        let resp = test_response(200, "https://gemini.google.com/", body);
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::No);
    }

    #[test]
    fn gemini_403_is_ip_risk_control() {
        let resp = test_response(403, "https://gemini.google.com/", "");
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::Risky);
    }

    #[test]
    fn gemini_network_error_is_failed() {
        let resp = test_response(502, "https://gemini.google.com/", "");
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::Failed);
    }

    // ---- Claude：trace 主判据（2026-11-12 官方支持清单）+ 重定向回退 ----

    #[test]
    fn claude_trace_available_region() {
        for code in ["US", "TW", "SG", "JP"] {
            let body = format!("fl=abc\nip=1.2.3.4\nloc={code}\ntls=HTTP/2\n");
            let resp = test_response(200, "https://claude.ai/cdn-cgi/trace", &body);
            assert_eq!(
                classify_claude_trace(&resp),
                Some(UnlockStatus::Yes),
                "官方支持地区 {code} 必须判 Yes"
            );
        }
    }

    #[test]
    fn claude_trace_blocked_region() {
        for code in ["CN", "HK", "MO", "RU", "BY"] {
            let body = format!("loc={code}\n");
            let resp = test_response(200, "https://claude.ai/cdn-cgi/trace", &body);
            assert_eq!(
                classify_claude_trace(&resp),
                Some(UnlockStatus::No),
                "封禁区 {code} 必须判 No"
            );
        }
    }

    #[test]
    fn claude_trace_unlisted_valid_region_is_risky() {
        // 有效两位码但未在 Anthropic 官方支持清单内（如 VE/XK）→ Risky
        for code in ["VE", "XK"] {
            let body = format!("fl=abc\nloc={code}\n");
            let resp = test_response(200, "https://claude.ai/cdn-cgi/trace", &body);
            assert_eq!(
                classify_claude_trace(&resp),
                Some(UnlockStatus::Risky),
                "未列明地区 {code} 必须判 Risky"
            );
        }
    }

    #[test]
    fn claude_trace_line_prefix_avoids_substring_false_match() {
        // 按行匹配 loc=，避免其他字段后缀含 loc=CN 造成误判
        let body = "other_loc=CN\nloc=US\n";
        let resp = test_response(200, "https://claude.ai/cdn-cgi/trace", body);
        assert_eq!(classify_claude_trace(&resp), Some(UnlockStatus::Yes));
    }

    #[test]
    fn claude_trace_without_loc_is_inconclusive() {
        let body = "fl=abc\nip=1.2.3.4\n";
        let resp = test_response(200, "https://claude.ai/cdn-cgi/trace", body);
        assert_eq!(classify_claude_trace(&resp), None, "无 loc 应回退旧判据");
    }

    #[test]
    fn claude_trace_403_is_risky_and_451_is_no() {
        let resp_403 = test_response(403, "https://claude.ai/cdn-cgi/trace", "");
        assert_eq!(classify_claude_trace(&resp_403), Some(UnlockStatus::Risky));
        let resp_451 = test_response(451, "https://claude.ai/cdn-cgi/trace", "");
        assert_eq!(classify_claude_trace(&resp_451), Some(UnlockStatus::No));
    }

    #[test]
    fn claude_legacy_available_redirects_to_login() {
        let resp = test_response(200, "https://claude.ai/login", "");
        assert_eq!(classify_claude_legacy(&resp, &params()), UnlockStatus::Yes);
    }

    #[test]
    fn claude_legacy_accepts_claude_com_domain_migration() {
        // Anthropic 域名迁移后 login 落点换成 claude.com 也不得误判
        let resp = test_response(200, "https://claude.com/login", "");
        assert_eq!(classify_claude_legacy(&resp, &params()), UnlockStatus::Yes);
    }

    #[test]
    fn claude_legacy_region_block_redirect_and_451() {
        let resp = test_response(200, "https://claude.com/app-unavailable-in-region", "");
        assert_eq!(classify_claude_legacy(&resp, &params()), UnlockStatus::No);
        let resp_451 = test_response(451, "https://claude.ai/", "");
        assert_eq!(classify_claude_legacy(&resp_451, &params()), UnlockStatus::No);
    }

    #[test]
    fn claude_legacy_cloudflare_403_is_risky() {
        let resp = test_response(403, "https://claude.ai/", "Just a moment...");
        assert_eq!(classify_claude_legacy(&resp, &params()), UnlockStatus::Risky);
    }

    #[test]
    fn claude_legacy_unreachable_is_failed() {
        let resp = test_response(502, "https://claude.ai/", "");
        assert_eq!(classify_claude_legacy(&resp, &params()), UnlockStatus::Failed);
    }

    // ---- ChatGPT：Web 层 + 客户端探测 ----

    #[test]
    fn chatgpt_web_available() {
        let resp = test_response(
            200,
            "https://api.openai.com/compliance/cookie_requirements",
            "{}",
        );
        assert_eq!(classify_chatgpt_web(&resp, &params()), UnlockStatus::Yes);
    }

    #[test]
    fn chatgpt_web_unsupported_country_and_451() {
        let body = r#"{"error":"unsupported_country"}"#;
        let resp =
            test_response(200, "https://api.openai.com/compliance/cookie_requirements", body);
        assert_eq!(classify_chatgpt_web(&resp, &params()), UnlockStatus::No);

        let resp_451 =
            test_response(451, "https://api.openai.com/compliance/cookie_requirements", "");
        assert_eq!(classify_chatgpt_web(&resp_451, &params()), UnlockStatus::No);
    }

    #[test]
    fn chatgpt_web_empty_body_is_failed() {
        let resp = test_response(
            200,
            "https://api.openai.com/compliance/cookie_requirements",
            "   ",
        );
        assert_eq!(classify_chatgpt_web(&resp, &params()), UnlockStatus::Failed);
    }

    #[test]
    fn chatgpt_web_cf_challenge_403() {
        let resp = test_response(403, "https://api.openai.com/", "_cf_chl_opt");
        assert_eq!(classify_chatgpt_web(&resp, &params()), UnlockStatus::Risky);
    }

    #[test]
    fn chatgpt_client_positive_dc_403_does_not_block() {
        // ios.chat.openai.com/ 根路径返回 type="dc" + 指定 cf_details 时即使 HTTP 403 也属正向信号
        let body = r#"{"type":"dc","cf_details":"Your request is not allowed. Please try again later."}"#;
        let resp = test_response(403, "https://ios.chat.openai.com/", body);
        assert!(!chatgpt_client_blocked(&resp));
    }

    #[test]
    fn chatgpt_client_unrecognized_403_and_451_block() {
        let resp_403 = test_response(403, "https://ios.chat.openai.com/", r#"{"error":"blocked"}"#);
        assert!(chatgpt_client_blocked(&resp_403));
        let resp_451 = test_response(451, "https://ios.chat.openai.com/", "");
        assert!(chatgpt_client_blocked(&resp_451));
    }

    #[test]
    fn chatgpt_client_vpn_marker_means_web_only() {
        // 客户端探测命中 vpn 文案 = App 侧被挡（仅 Web 可用）
        let resp = test_response(200, "https://ios.chat.openai.com/", "VPN detected");
        assert!(chatgpt_client_blocked(&resp));
    }

    #[test]
    fn chatgpt_client_disallowed_isp_marker_blocks() {
        let resp = test_response(
            200,
            "https://ios.chat.openai.com/",
            "{\"error\":\"disallowed ISP\"}",
        );
        assert!(chatgpt_client_blocked(&resp));
    }

    #[test]
    fn chatgpt_client_ok_response_does_not_block() {
        let resp = test_response(200, "https://ios.chat.openai.com/", "{\"ok\":true}");
        assert!(!chatgpt_client_blocked(&resp));
    }

    #[test]
    fn chatgpt_client_non_2xx_not_treated_as_blocked() {
        // 探测端 502 不连坐成风控
        let resp = test_response(502, "https://ios.chat.openai.com/", "");
        assert!(!chatgpt_client_blocked(&resp));
    }

    // ---- Netflix ----

    #[test]
    fn netflix_title_classifier_validates_body_and_url() {
        let title_url = format!("https://www.netflix.com{}", "/title/81280792");
        let ok = test_response(200, &title_url, "<html><title>LEGO Ninjago | Netflix</title></html>");
        assert_eq!(
            classify_netflix_title(&ok, "81280792", "LEGO Ninjago"),
            NetflixTitleProbe::Available
        );

        // 200 但正文提示不可用 → Unavailable（防假阳性）
        let oh_no = test_response(
            200,
            &title_url,
            "<html>Oh no! This title currently isn't available to watch in your country.</html>",
        );
        assert_eq!(
            classify_netflix_title(&oh_no, "81280792", "LEGO Ninjago"),
            NetflixTitleProbe::Unavailable
        );

        // 200 但重定向离题到登录页 → Unavailable
        let login_url = format!("https://www.netflix.com{}", "/login");
        let redirected = test_response(200, &login_url, "<html>LEGO Ninjago</html>");
        assert_eq!(
            classify_netflix_title(&redirected, "81280792", "LEGO Ninjago"),
            NetflixTitleProbe::Unavailable
        );

        // 200 但正文不含片名关键词 → Unavailable
        let missing_kw = test_response(200, &title_url, "<html>Sign In</html>");
        assert_eq!(
            classify_netflix_title(&missing_kw, "81280792", "LEGO Ninjago"),
            NetflixTitleProbe::Unavailable
        );

        // 403 / 451 → Banned
        let banned_403 = test_response(403, &title_url, "");
        assert_eq!(
            classify_netflix_title(&banned_403, "81280792", "LEGO Ninjago"),
            NetflixTitleProbe::Banned
        );
        let banned_451 = test_response(451, &title_url, "");
        assert_eq!(
            classify_netflix_title(&banned_451, "81280792", "LEGO Ninjago"),
            NetflixTitleProbe::Banned
        );
    }

    #[test]
    fn netflix_full_unlock_via_non_original_title() {
        assert_eq!(
            netflix_conclude(
                Some(NetflixTitleProbe::Available),
                Some(NetflixTitleProbe::Available)
            ),
            UnlockStatus::Yes
        );
        assert_eq!(
            netflix_conclude(Some(NetflixTitleProbe::Available), None),
            UnlockStatus::Yes
        );
    }

    #[test]
    fn netflix_originals_only_is_risky() {
        // 非自制剧不可用且自制剧可达 = 仅自制剧（部分可用）
        assert_eq!(
            netflix_conclude(
                Some(NetflixTitleProbe::Unavailable),
                Some(NetflixTitleProbe::Available)
            ),
            UnlockStatus::Risky
        );
    }

    #[test]
    fn netflix_banned_is_no() {
        assert_eq!(
            netflix_conclude(Some(NetflixTitleProbe::Banned), None),
            UnlockStatus::No
        );
        assert_eq!(
            netflix_conclude(None, Some(NetflixTitleProbe::Banned)),
            UnlockStatus::No
        );
    }

    #[test]
    fn netflix_all_unreachable_is_failed() {
        assert_eq!(netflix_conclude(None, None), UnlockStatus::Failed);
        assert_eq!(
            netflix_conclude(Some(NetflixTitleProbe::Error), Some(NetflixTitleProbe::Error)),
            UnlockStatus::Failed
        );
    }

    #[test]
    fn netflix_ambiguous_is_no() {
        // 均不可用 = 不算解锁
        assert_eq!(
            netflix_conclude(
                Some(NetflixTitleProbe::Unavailable),
                Some(NetflixTitleProbe::Unavailable)
            ),
            UnlockStatus::No
        );
    }

    // ---- Disney+ ----

    #[test]
    fn disney_banned_distinguishes_geo_block_from_plain_waf_403() {
        assert!(disney_is_banned(451, ""));
        assert!(disney_is_banned(403, r#"{"errors":[{"code":"forbidden-location"}]}"#));
        assert!(disney_is_banned(403, "unsupported_country"));
        // 无地区封锁文案的普通 403 归 WAF/边缘风控（Risky），不直接判封禁
        assert!(!disney_is_banned(403, "{}"));
    }

    #[test]
    fn disney_supported_region_is_yes() {
        assert_eq!(disney_conclude(Some("US"), Some(true)), UnlockStatus::Yes);
    }

    #[test]
    fn disney_jp_special_case_is_yes() {
        // JP 在 graphql 恒不返回 true 但实际已解锁（上游特判）
        assert_eq!(disney_conclude(Some("JP"), Some(false)), UnlockStatus::Yes);
    }

    #[test]
    fn disney_soon_or_unsupported_is_no() {
        assert_eq!(
            disney_conclude(Some("XX"), Some(false)),
            UnlockStatus::No,
            "即将上线/不支持地区当前不可用"
        );
        assert_eq!(disney_conclude(None, Some(true)), UnlockStatus::No);
    }

    #[test]
    fn disney_graphql_field_extraction() {
        let body = r#"{"data":{"refreshToken":{"activeSession":{"sessionId":"x","location":{"countryCode":"SG","inSupportedLocation":true}}}}}"#;
        assert_eq!(
            extract_json_string_field(body, "countryCode").as_deref(),
            Some("SG")
        );
        assert_eq!(
            extract_json_bool_field(body, "inSupportedLocation"),
            Some(true)
        );
    }

    #[test]
    fn disney_main_page_region_extraction() {
        let body = r#"window.__data = {"session":{},"region":"JP"};"#;
        assert_eq!(extract_disney_main_region(body).as_deref(), Some("JP"));
    }

    // ---- YouTube ----

    #[test]
    fn youtube_available_with_positive_keyword() {
        for body in [
            r#"<html>YouTube Premium and ad-free viewing</html>"#,
            r#"<html>{"browseId":"SPunlimited"}</html>"#,
        ] {
            let resp = test_response(200, "https://www.youtube.com/premium?hl=en", body);
            assert_eq!(classify_youtube(&resp), UnlockStatus::Yes);
        }
    }

    #[test]
    fn youtube_product_name_alone_is_not_enough() {
        // 仅出现 "YouTube Premium" 产品名但无 ad-free / spunlimited 能力标记 → No（防假阳性）
        let body = r#"<html><title>YouTube Premium</title></html>"#;
        let resp = test_response(200, "https://www.youtube.com/premium?hl=en", body);
        assert_eq!(classify_youtube(&resp), UnlockStatus::No);
    }

    #[test]
    fn youtube_not_available_page_is_no() {
        let body = "Premium is not available in your country";
        let resp = test_response(200, "https://www.youtube.com/premium?hl=en", body);
        assert_eq!(classify_youtube(&resp), UnlockStatus::No);
    }

    #[test]
    fn youtube_cn_redirect_and_sorry_and_451() {
        let body = r#"href="https://www.google.cn/""#;
        let resp = test_response(200, "https://www.youtube.com/premium?hl=en", body);
        assert_eq!(classify_youtube(&resp), UnlockStatus::No);

        let cn_url = test_response(200, "https://www.google.cn/", "ad-free");
        assert_eq!(classify_youtube(&cn_url), UnlockStatus::No);

        let sorry_url = test_response(200, "https://www.google.com/sorry/index", "");
        assert_eq!(classify_youtube(&sorry_url), UnlockStatus::Risky);

        let resp_451 = test_response(451, "https://www.youtube.com/premium?hl=en", "");
        assert_eq!(classify_youtube(&resp_451), UnlockStatus::No);

        // 非 youtube.com 域名落点 → Failed
        let other_host = test_response(200, "https://gemini.google.com/", "ad-free");
        assert_eq!(classify_youtube(&other_host), UnlockStatus::Failed);
    }

    #[test]
    fn youtube_extra_cn_signals_are_no() {
        // subs-check-pro 扩充的 CN 信号:JSON state 地区标记与 CN 落地页
        for body in [
            r#"<script>{"gl":"CN"}</script>"#.to_string(),
            r#"<a href="https://youtube.com/unsupported_browser">"#.to_string(),
        ] {
            let resp = test_response(200, "https://www.youtube.com/premium?hl=en", &body);
            assert_eq!(classify_youtube(&resp), UnlockStatus::No, "CN 信号: {body}");
        }
    }

    #[test]
    fn youtube_page_without_premium_keywords_is_no() {
        // 页面可达但无正向关键词：不得仅凭可达判可用
        let body = "<html>普通首页</html>";
        let resp = test_response(200, "https://www.youtube.com/premium?hl=en", body);
        assert_eq!(classify_youtube(&resp), UnlockStatus::No);
    }

    #[test]
    fn youtube_network_error_is_failed() {
        let resp = test_response(502, "https://www.youtube.com/premium?hl=en", "");
        assert_eq!(classify_youtube(&resp), UnlockStatus::Failed);
    }

    // ---- Copilot ----

    #[test]
    fn copilot_api_ok_requires_id_and_two_letter_region() {
        let ok = test_response(200, COPILOT_API_URL, r#"{"id":"u-1","regionCode":"US"}"#);
        assert!(copilot_api_ok(&ok));

        let empty_json = test_response(200, COPILOT_API_URL, "{}");
        assert!(!copilot_api_ok(&empty_json));

        let bad_region = test_response(200, COPILOT_API_URL, r#"{"id":"u-1","regionCode":"USA"}"#);
        assert!(!copilot_api_ok(&bad_region));

        let unauth = test_response(401, COPILOT_API_URL, "");
        assert!(!copilot_api_ok(&unauth));
    }

    #[test]
    fn copilot_home_redirect_and_cf_block_is_no() {
        let home = test_response(200, "https://cn.bing.com/chat", "");
        assert!(!copilot_home_ok(&home));
        let home = test_response(200, "https://copilot.microsoft.com/blocked", "");
        assert!(!copilot_home_ok(&home));
        let cf_block = test_response(
            200,
            "https://copilot.microsoft.com/",
            "<html>Attention Required! | Cloudflare</html>",
        );
        assert!(!copilot_home_ok(&cf_block));
    }

    #[test]
    fn copilot_home_http_error_is_no() {
        let home = test_response(503, "https://copilot.microsoft.com/", "");
        assert!(!copilot_home_ok(&home));
    }

    #[test]
    fn copilot_home_ok_passes() {
        let home = test_response(200, "https://copilot.microsoft.com/", "");
        assert!(copilot_home_ok(&home));
    }

    #[test]
    fn copilot_fallback_home_ok_and_api_401_is_yes() {
        let api_401 = test_response(401, COPILOT_API_URL, "");
        let home_ok = test_response(200, "https://copilot.microsoft.com/", "");
        assert_eq!(
            classify_copilot_fallback(Some(&api_401), Some(&home_ok)),
            UnlockStatus::Yes
        );
    }

    #[test]
    fn copilot_fallback_home_ok_and_api_403_or_none_is_risky() {
        let api_403 = test_response(403, COPILOT_API_URL, "");
        let home_ok = test_response(200, "https://copilot.microsoft.com/", "");
        assert_eq!(
            classify_copilot_fallback(Some(&api_403), Some(&home_ok)),
            UnlockStatus::Risky,
            "API 拒绝 = 仅 Web 可用"
        );
        assert_eq!(
            classify_copilot_fallback(None, Some(&home_ok)),
            UnlockStatus::Risky
        );
    }

    #[test]
    fn copilot_fallback_home_blocked_is_no_and_5xx_is_failed() {
        let home_cn = test_response(200, "https://cn.bing.com/chat", "");
        assert_eq!(
            classify_copilot_fallback(None, Some(&home_cn)),
            UnlockStatus::No
        );
        let home_503 = test_response(503, "https://copilot.microsoft.com/", "");
        assert_eq!(
            classify_copilot_fallback(None, Some(&home_503)),
            UnlockStatus::Failed
        );
        assert_eq!(classify_copilot_fallback(None, None), UnlockStatus::Failed);
    }

    // ---- 通用 ----

    #[test]
    fn service_roundtrip() {
        for s in ALL_SERVICES {
            assert_eq!(UnlockService::from_str_value(s.as_str()), Some(s));
        }
        assert_eq!(UnlockService::from_str_value("nope"), None);
    }

    #[test]
    fn services_from_settings_respects_enabled_set() {
        let mut s = crate::commands::settings::AppSettings::default();
        // 空 = 全部启用
        assert_eq!(services_from_settings(&s).len(), 7);
        s.unlock_services_enabled = vec!["gemini".to_string(), "youtube".to_string()];
        let got = services_from_settings(&s);
        assert_eq!(got.len(), 2);
        assert!(got.contains(&UnlockService::Gemini));
        assert!(got.contains(&UnlockService::Youtube));
        // 未知条目忽略
        s.unlock_services_enabled = vec!["bogus".to_string()];
        assert!(services_from_settings(&s).is_empty());
    }

    // ---- 流式早停与部分正文提取测试 ----

    #[test]
    fn gemini_early_stop_predicate_matches_early_region() {
        let p = params();
        let early_stop = |body: &str| {
            extract_gemini_region(body).is_some() || body.contains(&p.gemini_marker)
        };

        // 前期数据不完整时不会早停
        assert!(!early_stop("<html><head><script>"));
        // 出现三字码后立即早停
        assert!(early_stop(r#"<html><head><script>var data = [,2,1,200,"USA"];"#));
        // 出现回退 marker 时也能早停
        assert!(early_stop("some prefix 45631641,null,true other suffix"));
    }

    #[test]
    fn gemini_partial_body_extraction_on_truncated_stream() {
        // 模拟慢速节点流式分块读取仅获取到前 40KB 便发生超时截断的情况
        let mut simulated_truncated_body = String::with_capacity(40 * 1024);
        simulated_truncated_body.push_str("<!doctype html><html><head>");
        simulated_truncated_body.push_str(r#"window.WIZ_global_data = {,2,1,200,"USA"};"#);
        simulated_truncated_body.push_str(&"x".repeat(30 * 1024));

        let resp = test_response(200, "https://gemini.google.com/", &simulated_truncated_body);
        assert_eq!(
            classify_gemini(&resp, &params()),
            UnlockStatus::Yes,
            "截断的部分正文中含有三字码时必须判定为 Yes"
        );
    }

    #[tokio::test]
    async fn fetch_service_response_streaming_early_stops() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        // 启动一个发送大响应体但首部带有三字码的假服务器
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let header = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nTransfer-Encoding: chunked\r\n\r\n";
                let _ = stream.write_all(header.as_bytes()).await;

                // 第一个 chunk 带有早停三字码
                let chunk1_data = r#"prefix,2,1,200,"USA"suffix"#;
                let chunk1 = format!("{:X}\r\n{}\r\n", chunk1_data.len(), chunk1_data);
                let _ = stream.write_all(chunk1.as_bytes()).await;
                let _ = stream.flush().await;

                // 之后每隔 100ms 持续发送大 chunk
                for _ in 0..50 {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    let dummy = "a".repeat(1024);
                    let c = format!("{:X}\r\n{}\r\n", dummy.len(), dummy);
                    if stream.write_all(c.as_bytes()).await.is_err() {
                        // 客户端提前关闭连接即表明成功早停
                        break;
                    }
                }
            }
        });

        let client = reqwest::Client::new();
        let url = format!("http://127.0.0.1:{}/gemini", port);
        let early_stop = |body: &str| extract_gemini_region(body).is_some();

        let started = std::time::Instant::now();
        let res = fetch_service_response_streaming(&client, &url, &[], Some(&early_stop)).await;
        let elapsed = started.elapsed();

        assert!(res.is_ok(), "流式请求应成功返回: {:?}", res.err());
        let resp = res.unwrap();
        assert_eq!(resp.status, 200);
        assert!(extract_gemini_region(&resp.body).is_some());
        assert!(
            elapsed < Duration::from_millis(500),
            "早停机制应在首个 chunk 命中后立即返回，耗时应远小于 5 秒，实际: {:?}",
            elapsed
        );
    }

    #[test]
    fn gemini_body_limit_covers_920kb_page_and_recognizes_feature_flags() {
        assert!(
            MAX_BODY_BYTES >= 2 * 1024 * 1024,
            "Gemini 页面已超 920KB，缓冲上限应至少 2MB"
        );

        let resp = ServiceResponse {
            status: 200,
            final_url: "https://gemini.google.com/app".to_string(),
            body: r#"<html>[45700351,null,true,null,null,null,"edHLke"]</html>"#.to_string(),
            truncated: false,
        };
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::Yes);
    }
}
