/// 流媒体 + AI 服务解锁检测引擎
/// （Gemini / Claude / ChatGPT / Netflix / Disney+ / YouTube）
/// 作者: TanXiang
///
/// 判据来源（2026-10-24 抓取核对，beck-8/subs-check master `check/platform/*.go`；
/// v1 三服务判据源自 lmc999/RegionRestrictionCheck 2026-09-06 实测复核）：
/// - Gemini：**主判据已切换**为正文地区码提取（`"Vcenbf":"XX"` / `,2,1,200,"XXX"` /
///   viewer session）+ 三级地区划分：
///   - 封禁列表 {CHN,RUS,BLR,CUB,IRN,PRK,SYR} → No；
///   - 免费任务区 {USA,JPN,KOR,CAN,AUS,IND}（对话与任务均可用）→ Yes；
///   - 其余可对话但任务受限的地区 → Risky（部分可用）。
///   旧 marker `45631641,null,true` 保留为无地区码时的回退自救通道（settings 可更新）。
/// - Claude：主判据 `claude.ai/cdn-cgi/trace` 提取 `loc=XX` + 封禁列表
///   {AF,BY,CN,CU,HK,IR,KP,MO,RU,SY}（不依赖重定向行为）；trace 无结论时回退
///   旧重定向判据（302 落 app-unavailable-in-region），final_url 同时接受
///   claude.ai / claude.com（Anthropic 域名迁移，2026-10-24 本机 curl 实锤
///   claude.ai 已 302 迁往 claude.com）。
/// - ChatGPT：`api.openai.com/compliance/cookie_requirements` 含
///   unsupported_country = 封锁（补 platform.openai.com origin/referer 头对齐
///   lmc999 侧现行实现，降低 Cloudflare 异常流量误报；beck-8 侧无此头，属
///   低风险增强）；另增 `ios.chat.openai.com` 客户端探测——Web 通过但客户端
///   被挡（unsupported_country / vpn / disallowed isp / blocked）= 仅 Web
///   可用，归 Risky 档。
/// - Netflix：fast.com CDN API（403=封禁；200 取 targets[0].location.country）
///   → title 81280792（非自制/地区限制内容）+ 70143836（自制剧）双探：
///   403=封禁 No；非自制 2xx/301=全解锁 Yes；非自制 404 且自制 2xx/301=仅自制
///   剧 Risky。
/// - Disney+：devices → token → graphql 三步（上游同款 assertion/授权头）；
///   403/forbidden-location=封禁 No；JP 特判可解锁；inSupportedLocation=true=Yes、
///   false=No（即将上线）。
/// - YouTube：`youtube.com/premium?hl=en` 单页——正文含 google.cn 判送中 No；
///   无 premium 正向关键词不算解锁；正向关键词（youtube premium / ad-free /
///   "browseid":"spunlimited"）齐全 = Yes。
///
/// 状态映射：全解锁/Unlocked→Yes；仅自制剧（部分可用）→Risky；封禁/封禁区/
/// 无服务→No；网络层失败/超时→Failed。
///
/// 检测必须拿到真实状态码/正文：Gemini 封锁页是 HTTP 200、Claude 封锁是 302
/// 落 200，ClashAPI delay（非 2xx 才算失败）会把两者误报为可用。
use crate::error::AppError;
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/125.0.0.0 Safari/537.36";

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

// ---- 判据常量（来源：beck-8/subs-check master，2026-10-24 抓取）----

/// Gemini 封禁地区（ISO alpha-2，首部 "Vcenbf":"XX"）
const GEMINI_BLOCKED_ALPHA2: [&str; 7] =
    ["CN", "RU", "BY", "CU", "IR", "KP", "SY"];
/// Gemini 封禁地区（ISO alpha-3）
///
/// HKG/MAC 已剔除：Google 2026-03 起逐步向香港/澳门开放 Gemini
/// （sinspired/subs-check-pro gemini.go 实录，blockedRegions 中二者置 false）。
/// beck-8 侧列表尚未跟进，勿再照搬。
const GEMINI_BLOCKED_ALPHA3: [&str; 7] =
    ["CHN", "RUS", "BLR", "CUB", "IRN", "PRK", "SYR"];

/// Gemini 免费任务区（ISO alpha-2）：官方开放对话与任务功能的 6 个地区
const GEMINI_FULL_UNLOCK_ALPHA2: [&str; 6] = ["US", "JP", "KR", "CA", "AU", "IN"];
/// Gemini 免费任务区（ISO alpha-3）
const GEMINI_FULL_UNLOCK_ALPHA3: [&str; 6] = ["USA", "JPN", "KOR", "CAN", "AUS", "IND"];

/// 校验是否属于 Gemini 封禁地区（兼容 alpha-2 与 alpha-3）
fn is_gemini_blocked_region(code: &str) -> bool {
    if code.len() == 2 {
        GEMINI_BLOCKED_ALPHA2.contains(&code)
    } else {
        GEMINI_BLOCKED_ALPHA3.contains(&code)
    }
}

/// 校验是否属于 Gemini 全解锁地区（对话 + 任务均可用，兼容 alpha-2 与 alpha-3）
fn is_gemini_full_unlock_region(code: &str) -> bool {
    if code.len() == 2 {
        GEMINI_FULL_UNLOCK_ALPHA2.contains(&code)
    } else {
        GEMINI_FULL_UNLOCK_ALPHA3.contains(&code)
    }
}

/// 按地区码判定 Gemini 解锁档位：
/// 封禁区 → No；6 个免费任务区 → Yes；其余可对话但任务受限的地区 → Risky
fn classify_gemini_region(code: &str) -> UnlockStatus {
    if is_gemini_blocked_region(code) {
        UnlockStatus::No
    } else if is_gemini_full_unlock_region(code) {
        UnlockStatus::Yes
    } else {
        UnlockStatus::Risky
    }
}
/// Claude 封禁地区（ISO alpha-2，cdn-cgi/trace loc=）
const CLAUDE_BLOCKED_REGIONS: [&str; 10] =
    ["AF", "BY", "CN", "CU", "HK", "IR", "KP", "MO", "RU", "SY"];

const CLAUDE_TRACE_URL: &str = "https://claude.ai/cdn-cgi/trace";
const CLAUDE_HOME_URL: &str = "https://claude.ai/";
const CHATGPT_COOKIES_URL: &str = "https://api.openai.com/compliance/cookie_requirements";
const CHATGPT_IOS_URL: &str = "https://ios.chat.openai.com";
const NETFLIX_CDN_URL: &str = "https://api.fast.com/netflix/speedtest/v2?https=true&token=YXNkZmFzZGxmbnNkYWZoYXNkZmhrYWxm&urlCount=1";
const DISNEY_DEVICES_URL: &str = "https://disney.api.edge.bamgrid.com/devices";
const DISNEY_TOKEN_URL: &str = "https://disney.api.edge.bamgrid.com/token";
const DISNEY_GRAPHQL_URL: &str = "https://disney.api.edge.bamgrid.com/graph/v1/device/graphql";
const YOUTUBE_PREMIUM_URL: &str = "https://www.youtube.com/premium?hl=en";
const COPILOT_HOME_URL: &str = "https://copilot.microsoft.com/";
const COPILOT_API_URL: &str = "https://copilot.microsoft.com/c/api/user";
/// Gemini 地区回退源：policies.google.com 无 Cookie、不触发 bot 检测
/// （主页面无三字码时的第二数据源，subs-check-pro google_loc.go 同款）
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
/// 2. viewer session 层 `[1,null,null,<id>,<num>,"XXX"`（subs-check-pro 主用）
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

    // 形态 2：,null,null,<digits>,<digits>,"XXX"
    let head: &[u8] = b",null,null,";
    let mut search = 0usize;
    while let Some(rel) = body[search.min(body.len())..].find(",null,null,") {
        let h = search + rel;
        let mut p = h + head.len();
        while p < hay.len() && (hay[p].is_ascii_digit() || hay[p] == b',') {
            p += 1;
        }
        // p 应落在收尾逗号后的引号上（digits 段以 ',' 结束再接 '"'）
        if p + 5 <= hay.len()
            && hay[p] == b'"'
            && hay[p + 4] == b'"'
        {
            if let Ok(code) = std::str::from_utf8(&hay[p + 1..p + 4]) {
                if code.chars().all(|ch| ch.is_ascii_uppercase()) {
                    return Some(code.to_string());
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

/// cdn-cgi/trace 正文 `loc=XX` 提取（Cloudflare 标准回显行）
fn extract_trace_loc(body: &str) -> Option<String> {
    let hay = body.as_bytes();
    let needle: &[u8] = b"loc=";
    for i in 0..hay.len().saturating_sub(needle.len() + 1) {
        if &hay[i..i + needle.len()] == needle {
            let c = &hay[i + needle.len()..(i + needle.len() + 2).min(hay.len())];
            if let Ok(code) = std::str::from_utf8(c) {
                if code.chars().all(|ch| ch.is_ascii_alphabetic()) {
                    return Some(code.to_ascii_uppercase());
                }
            }
        }
    }
    None
}

/// Gemini 分类（主判据地区码 + 封禁列表；无地区码回退 settings marker）
fn classify_gemini(resp: &ServiceResponse, params: &UnlockCheckParams) -> UnlockStatus {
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
    // 1. 优先提取地区码（2 字母或 3 字母），按封禁/全解锁/仅对话三级分类
    if let Some(region) = extract_gemini_region(&resp.body) {
        return classify_gemini_region(&region);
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
/// 页面无三字码且无 marker 时调用；按统一地区分级规则判定。
fn classify_gemini_policies(resp: &ServiceResponse) -> UnlockStatus {
    if !(200..300).contains(&resp.status) {
        return UnlockStatus::No;
    }
    if let Some(region) = extract_gemini_region(&resp.body).or_else(|| extract_policies_region(&resp.body)) {
        classify_gemini_region(&region)
    } else {
        UnlockStatus::No
    }
}

/// Claude 主判据：cdn-cgi/trace 的 loc=XX + 封禁列表。
/// None = trace 无结论（结构变化/非 2xx），调用方回退旧重定向判据。
fn classify_claude_trace(resp: &ServiceResponse) -> Option<UnlockStatus> {
    if resp.status == 403 {
        return Some(UnlockStatus::Risky);
    }
    if !(200..300).contains(&resp.status) {
        return None;
    }
    let loc = extract_trace_loc(&resp.body)?;
    Some(if CLAUDE_BLOCKED_REGIONS.contains(&loc.as_str()) {
        UnlockStatus::No
    } else {
        UnlockStatus::Yes
    })
}

/// Claude 回退判据：重定向落点（final_url 兼容 claude.ai / claude.com 域名迁移）
fn classify_claude_legacy(resp: &ServiceResponse, params: &UnlockCheckParams) -> UnlockStatus {
    if resp.final_url.contains("app-unavailable-in-region")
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
    if resp.status == 403 {
        // api.openai.com 403 = Cloudflare 风控拦截（经典 _cf_chl 挑战）
        return UnlockStatus::Risky;
    }
    if !(200..300).contains(&resp.status) {
        return UnlockStatus::Failed;
    }
    if resp.body.contains(&params.chatgpt_block_marker) {
        UnlockStatus::No
    } else {
        UnlockStatus::Yes
    }
}

/// ChatGPT 客户端探测（ios.chat.openai.com）：命中封锁/风控文案 = App 侧被挡。
/// 非确定状态码（非 2xx 非 403）不判 blocked——不把探测端故障连坐成风控。
fn chatgpt_client_blocked(resp: &ServiceResponse) -> bool {
    if resp.status == 403 {
        return true;
    }
    if !(200..300).contains(&resp.status) {
        return false;
    }
    let lower = resp.body.to_lowercase();
    ["unsupported_country", "vpn", "disallowed isp", "sorry, you have been blocked"]
        .iter()
        .any(|m| lower.contains(m))
}

/// YouTube Premium 分类：送中路由/无服务页/正向关键词齐全性
fn classify_youtube(resp: &ServiceResponse) -> UnlockStatus {
    if resp.status == 403 {
        return UnlockStatus::Risky;
    }
    if !(200..300).contains(&resp.status) {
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
    // 必须命中正向关键词才算真正解锁，否则仅凭页面可达会把未开通地区的
    // 落地页误判为可用
    let unlocked = lower.contains("youtube premium")
        || lower.contains("ad-free")
        || lower.contains("\"browseid\":\"spunlimited\"");
    if unlocked {
        UnlockStatus::Yes
    } else {
        UnlockStatus::No
    }
}

/// Netflix title 双探 → 结论（纯函数）。
/// 非自制剧 81280792（地区限制内容）/ 自制剧 70143836：
/// 403=IP 封禁；非自制 2xx/301=全解锁；非自制 404 且自制 2xx/301=仅自制剧。
fn netflix_conclude(non_original: Option<u16>, original: Option<u16>) -> UnlockStatus {
    let ok = |s: u16| (200..300).contains(&s) || s == 301;
    match (non_original, original) {
        (Some(403), _) | (_, Some(403)) => UnlockStatus::No,
        (Some(s), _) if ok(s) => UnlockStatus::Yes,
        (Some(404), Some(s)) if ok(s) => UnlockStatus::Risky,
        (None, None) => UnlockStatus::Failed,
        _ => UnlockStatus::No,
    }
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

/// Copilot 主页可达性（纯函数）：状态 4xx+ 或重定向落 cn.bing/blocked/sorry
/// = 区域不可用（subs-check-pro 同款判据）
fn copilot_home_ok(home: &ServiceResponse) -> bool {
    let lower = home.final_url.to_lowercase();
    if lower.contains("cn.bing") || lower.contains("blocked") || lower.contains("sorry") {
        return false;
    }
    (200..300).contains(&home.status)
}

/// Copilot App 侧可用性（纯函数）：/c/api/user 200/401=可用（401 只是未登录，
/// 服务本身可达）；403=API 拒绝（仅 Web 可用）；探测未完成不连坐成不可用。
fn classify_copilot_api(api: Option<&ServiceResponse>) -> UnlockStatus {
    match api {
        Some(a) => match a.status {
            200 | 401 => UnlockStatus::Yes,
            403 => UnlockStatus::Risky,
            s if (200..300).contains(&s) => UnlockStatus::Yes,
            _ => UnlockStatus::Risky,
        },
        // 主页已确认可达但 API 探测未完成（网络失败）：部分可达
        None => UnlockStatus::Risky,
    }
}

/// 单服务探测分发：AI 服务走「单 GET + 纯分类器」；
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
                &[],
                Some(&early_stop),
            )
            .await;

            let main_status = match main_res {
                Ok(resp) => classify_gemini(&resp, params),
                Err(_) => UnlockStatus::Failed,
            };

            // 若主请求已确定 Yes 或 403/sorry 风控（Risky），直接返回
            match main_status {
                UnlockStatus::Yes | UnlockStatus::Risky => main_status,
                UnlockStatus::No | UnlockStatus::Failed => {
                    // 主请求返回 No 或 Failed（慢节点握手/读取彻底失败）：
                    // 继续尝试轻量级的 policies.google.com（无 Cookie、不触发 bot 检测，全地区开放）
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
                            match pol_status {
                                UnlockStatus::Yes | UnlockStatus::Risky | UnlockStatus::No => pol_status,
                                _ => main_status,
                            }
                        }
                        Err(_) => main_status,
                    }
                }
            }
        }
        UnlockService::Claude => {
            // 主判据：cdn-cgi/trace 的 loc=XX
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
                    // Web 通过 → 叠加客户端探测：App 侧被挡 = 仅 Web 可用
                    match fetch_service_response_with(
                        client,
                        CHATGPT_IOS_URL,
                        &[
                            ("user-agent", "Mozilla/5.0 (iPhone; CPU iPhone OS 16_6_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/16G29 ChatGPT/3.0"),
                            ("accept", "application/json"),
                            ("x-requested-with", "com.openai.chatgpt"),
                            ("referer", "https://chat.openai.com/"),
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
            // 两步（subs-check-pro 同款）：主页重定向判可达 → /c/api/user 判 App 侧
            let home = match fetch_service_response(client, COPILOT_HOME_URL).await {
                Ok(r) => r,
                Err(_) => return UnlockStatus::Failed,
            };
            if !copilot_home_ok(&home) {
                return UnlockStatus::No;
            }
            let api = fetch_service_response_with(
                client,
                COPILOT_API_URL,
                &[("accept", "application/json")],
            )
            .await
            .ok();
            classify_copilot_api(api.as_ref())
        }
        UnlockService::Netflix => probe_netflix(client).await,
        UnlockService::Disney => probe_disney(client).await,
        UnlockService::Youtube => {
            match fetch_service_response(client, YOUTUBE_PREMIUM_URL).await {
                Ok(resp) => classify_youtube(&resp),
                Err(_) => UnlockStatus::Failed,
            }
        }
    }
}

/// Netflix 探测：并发 title 双探为主判据（准确区分全解锁与仅自制剧），fast.com CDN 退居降级参考
async fn probe_netflix(client: &reqwest::Client) -> UnlockStatus {
    // 主判据：并发探测非自制剧（81280792）与自制剧（70143836）
    // 许多仅解锁自制剧的机房 IP 访问 fast.com 也会返回 200，不能仅凭 CDN 200 判全解锁。
    let (non_original, original) = tokio::join!(
        netflix_title_status(client, "81280792"),
        netflix_title_status(client, "70143836")
    );
    let concluded = netflix_conclude(non_original, original);
    if concluded != UnlockStatus::Failed {
        return concluded;
    }

    // 降级参考：仅当 title 双探均无法拿到 HTTP 状态时，回退查 fast.com CDN
    match fetch_service_response(client, NETFLIX_CDN_URL).await {
        Ok(r) if r.status == 403 => UnlockStatus::No,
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

async fn netflix_title_status(client: &reqwest::Client, title_id: &str) -> Option<u16> {
    let url = format!("https://www.netflix.com/title/{}", title_id);
    fetch_service_response(client, &url)
        .await
        .ok()
        .map(|r| r.status)
}

/// Disney+ 探测：devices → token → graphql 三步（上游同款匿名设备流程）
async fn probe_disney(client: &reqwest::Client) -> UnlockStatus {
    // 步骤1：设备注册拿 assertion（403=IP 封禁）
    let assertion = match client
        .post(DISNEY_DEVICES_URL)
        .header("user-agent", BROWSER_UA)
        .header("authorization", DISNEY_AUTH)
        .header("content-type", "application/json")
        .body(DISNEY_ASSERTION)
        .send()
        .await
    {
        Ok(r) if r.status().as_u16() == 403 => return UnlockStatus::No,
        Ok(r) => match r.json::<serde_json::Value>().await {
            Ok(v) => match v.get("assertion").and_then(|a| a.as_str()) {
                Some(a) => a.to_string(),
                None => return UnlockStatus::Failed,
            },
            Err(_) => return UnlockStatus::Failed,
        },
        Err(_) => return UnlockStatus::Failed,
    };

    // 步骤2：token 交换拿 refresh_token（forbidden-location=封禁地区）
    let token_body = DISNEY_TOKEN_BODY.replace("DISNEYASSERTION", &assertion);
    let token_resp = match client
        .post(DISNEY_TOKEN_URL)
        .header("user-agent", BROWSER_UA)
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
    if token_text.contains("forbidden-location") || token_text.contains("403 ERROR") {
        return UnlockStatus::No;
    }
    if !(200..300).contains(&token_status) {
        return UnlockStatus::Failed;
    }
    let refresh_token = match serde_json::from_str::<serde_json::Value>(&token_text)
        .ok()
        .and_then(|v| v.get("refresh_token")?.as_str().map(String::from))
    {
        Some(t) => t,
        None => return UnlockStatus::No,
    };

    // 步骤3：graphql 会话查询拿地区 + inSupportedLocation
    let query = format!(
        r#"{{"query":"mutation refreshToken($input: RefreshTokenInput!) {{refreshToken(refreshToken: $input) {{activeSession {{sessionId}}}}}}","variables":{{"input":{{"refreshToken":"{}"}}}}}}"#,
        refresh_token
    );
    let gql_text = match client
        .post(DISNEY_GRAPHQL_URL)
        .header("user-agent", BROWSER_UA)
        .header("authorization", DISNEY_AUTH)
        .header("content-type", "application/json")
        .body(query)
        .send()
        .await
    {
        Ok(r) if (200..300).contains(&r.status().as_u16()) => {
            r.text().await.unwrap_or_default()
        }
        Ok(_) => return UnlockStatus::Failed,
        Err(_) => return UnlockStatus::Failed,
    };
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

    // ---- Gemini：地区码主判据 + marker 回退 ----

    #[test]
    fn gemini_available_via_alpha2_vcenbf() {
        // 首部 2.5KB 处注入的 "Vcenbf":"US"（免费任务区）→ Yes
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
        let resp = test_response_truncated(200, "https://gemini.google.com/", "<html><head><script>", true);
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::Failed);
    }

    #[test]
    fn gemini_untruncated_app_url_is_yes() {
        let resp = test_response_truncated(200, "https://gemini.google.com/app", "<html>normal app</html>", false);
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::Yes);
    }

    #[test]
    fn gemini_available_via_alpha3_region() {
        // 上游现行判据：,2,1,200,"USA" → 非封禁区即可用
        let body = r#"someprefix,2,1,200,"USA",other"#;
        let resp = test_response(200, "https://gemini.google.com/", body);
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::Yes);
    }

    #[test]
    fn gemini_blocked_region_via_alpha3() {
        // 注意夹具形态:needle 是 `,2,1,200,"XXX"`——`2` 前是逗号不是 `[`。
        // 早先写成 `],[2,1,200,...` 时提取必然失败,CHN 用例靠"无提取→回退→No"
        // 蒙对过,别再引入这种假阳性夹具。
        let body = r#"prefix,2,1,200,"CHN",suffix"#;
        let resp = test_response(200, "https://gemini.google.com/", body);
        assert_eq!(
            classify_gemini(&resp, &params()),
            UnlockStatus::No,
            "封禁区三字码必须判 No"
        );
    }

    #[test]
    fn gemini_hk_and_mac_unblocked_since_2026_03() {
        // Google 2026-03 起对香港/澳门开放 Gemini 普通对话，但任务（Tasks）功能受限：
        // 不得判为封禁 No，按部分可用归入 Risky。
        // 两种正文形态都必须能提取三字码
        for code in ["HKG", "MAC"] {
            for body in [
                // 形态1:政策层片段,`2` 前是逗号(见上条夹具教训)
                format!(r#"prefix,2,1,200,"{code}",suffix"#),
                // 形态2:viewer session 层
                format!(r#"[1,null,null,123,456,"{code}""#),
            ] {
                let resp = test_response(200, "https://gemini.google.com/", &body);
                assert_eq!(
                    classify_gemini(&resp, &params()),
                    UnlockStatus::Risky,
                    "{code} 已开放对话但任务受限（形态 {body}），必须判 Risky"
                );
            }
        }
    }

    #[test]
    fn gemini_full_unlock_six_regions_are_yes() {
        // 免费任务区 6 国（对话 + 任务全解锁），兼容 alpha-2 与 alpha-3
        for code in ["US", "JP", "KR", "CA", "AU", "IN"] {
            let body = format!(r#"<script>window.WIZ_global_data={{"Vcenbf":"{code}"}};</script>"#);
            let resp = test_response(200, "https://gemini.google.com/", &body);
            assert_eq!(
                classify_gemini(&resp, &params()),
                UnlockStatus::Yes,
                "alpha-2 全解锁地区 {code} 必须判 Yes"
            );
        }
        for code in ["USA", "JPN", "KOR", "CAN", "AUS", "IND"] {
            let body = format!(r#"prefix,2,1,200,"{code}",suffix"#);
            let resp = test_response(200, "https://gemini.google.com/", &body);
            assert_eq!(
                classify_gemini(&resp, &params()),
                UnlockStatus::Yes,
                "alpha-3 全解锁地区 {code} 必须判 Yes"
            );
        }
    }

    #[test]
    fn gemini_chat_only_regions_are_risky() {
        // 非封禁但任务受限的地区（需升级 Pro 才可用任务，或 EEA/UK/CH/NG 等合规排除区）→ Risky
        for code in ["SG", "TW", "AE", "DE", "GB", "CH", "NG"] {
            let body = format!(r#"<script>window.WIZ_global_data={{"Vcenbf":"{code}"}};</script>"#);
            let resp = test_response(200, "https://gemini.google.com/", &body);
            assert_eq!(
                classify_gemini(&resp, &params()),
                UnlockStatus::Risky,
                "alpha-2 任务受限地区 {code} 必须判 Risky"
            );
        }
        for code in ["SGP", "TWN", "DEU", "GBR", "CHE", "NGA"] {
            let body = format!(r#"prefix,2,1,200,"{code}",suffix"#);
            let resp = test_response(200, "https://gemini.google.com/", &body);
            assert_eq!(
                classify_gemini(&resp, &params()),
                UnlockStatus::Risky,
                "alpha-3 任务受限地区 {code} 必须判 Risky"
            );
        }
    }

    #[test]
    fn gemini_sorry_redirect_is_ip_risk_control() {
        // Google bot 风控落 /sorry/：是 IP 风险不是地区封锁，误报 No 会把
        // 风控 IP 报成"未解锁"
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
        let ok = test_response(200, "https://policies.google.com/terms", r#"2,1,200,"JPN""#);
        assert_eq!(classify_gemini_policies(&ok), UnlockStatus::Yes);
        let risky = test_response(200, "https://policies.google.com/terms", r#"2,1,200,"SGP""#);
        assert_eq!(classify_gemini_policies(&risky), UnlockStatus::Risky);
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

    // ---- Claude：trace 主判据 + 重定向回退 ----

    #[test]
    fn claude_trace_available_region() {
        let body = "fl=abc\nip=1.2.3.4\nloc=US\ntls=HTTP/2\n";
        let resp = test_response(200, "https://claude.ai/cdn-cgi/trace", body);
        assert_eq!(
            classify_claude_trace(&resp),
            Some(UnlockStatus::Yes),
            "非封禁区 loc 必须判 Yes"
        );
    }

    #[test]
    fn claude_trace_blocked_region() {
        let body = "loc=CN\n";
        let resp = test_response(200, "https://claude.ai/cdn-cgi/trace", body);
        assert_eq!(
            classify_claude_trace(&resp),
            Some(UnlockStatus::No),
            "封禁区 loc 必须判 No"
        );
    }

    #[test]
    fn claude_trace_without_loc_is_inconclusive() {
        let body = "fl=abc\nip=1.2.3.4\n";
        let resp = test_response(200, "https://claude.ai/cdn-cgi/trace", body);
        assert_eq!(classify_claude_trace(&resp), None, "无 loc 应回退旧判据");
    }

    #[test]
    fn claude_trace_403_is_risky() {
        let resp = test_response(403, "https://claude.ai/cdn-cgi/trace", "");
        assert_eq!(classify_claude_trace(&resp), Some(UnlockStatus::Risky));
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
    fn claude_legacy_region_block_redirect() {
        let resp = test_response(
            200,
            "https://claude.com/app-unavailable-in-region",
            "",
        );
        assert_eq!(classify_claude_legacy(&resp, &params()), UnlockStatus::No);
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
    fn chatgpt_web_unsupported_country() {
        let body = r#"{"error":"unsupported_country"}"#;
        let resp =
            test_response(200, "https://api.openai.com/compliance/cookie_requirements", body);
        assert_eq!(classify_chatgpt_web(&resp, &params()), UnlockStatus::No);
    }

    #[test]
    fn chatgpt_web_cf_challenge_403() {
        let resp = test_response(403, "https://api.openai.com/", "_cf_chl_opt");
        assert_eq!(classify_chatgpt_web(&resp, &params()), UnlockStatus::Risky);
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
    fn netflix_full_unlock_via_non_original_title() {
        assert_eq!(netflix_conclude(Some(200), Some(200)), UnlockStatus::Yes);
        assert_eq!(netflix_conclude(Some(301), None), UnlockStatus::Yes);
    }

    #[test]
    fn netflix_originals_only_is_risky() {
        // 非自制剧 404 且自制剧可达 = 仅自制剧（部分可用）
        assert_eq!(netflix_conclude(Some(404), Some(200)), UnlockStatus::Risky);
    }

    #[test]
    fn netflix_banned_403_is_no() {
        assert_eq!(netflix_conclude(Some(403), None), UnlockStatus::No);
        assert_eq!(netflix_conclude(None, Some(403)), UnlockStatus::No);
    }

    #[test]
    fn netflix_all_unreachable_is_failed() {
        assert_eq!(netflix_conclude(None, None), UnlockStatus::Failed);
    }

    #[test]
    fn netflix_ambiguous_is_no() {
        // 页面可达但无结论（如均 404）= 不算解锁
        assert_eq!(netflix_conclude(Some(404), Some(404)), UnlockStatus::No);
    }

    // ---- Disney+ ----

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
        assert_eq!(extract_json_bool_field(body, "inSupportedLocation"), Some(true));
    }

    #[test]
    fn disney_main_page_region_extraction() {
        let body = r#"window.__data = {"session":{},"region":"JP"};"#;
        assert_eq!(extract_disney_main_region(body).as_deref(), Some("JP"));
    }

    // ---- YouTube ----

    #[test]
    fn youtube_available_with_positive_keyword() {
        let body = r#"<html>YouTube Premium and ad-free viewing</html>"#;
        let resp = test_response(200, "https://www.youtube.com/premium?hl=en", body);
        assert_eq!(classify_youtube(&resp), UnlockStatus::Yes);
    }

    #[test]
    fn youtube_not_available_page_is_no() {
        let body = "Premium is not available in your country";
        let resp = test_response(200, "https://www.youtube.com/premium?hl=en", body);
        assert_eq!(classify_youtube(&resp), UnlockStatus::No);
    }

    #[test]
    fn youtube_cn_redirect_is_no() {
        let body = r#"href="https://www.google.cn/""#;
        let resp = test_response(200, "https://www.youtube.com/premium?hl=en", body);
        assert_eq!(classify_youtube(&resp), UnlockStatus::No);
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
    fn copilot_home_redirect_to_cn_bing_is_no() {
        let home = test_response(200, "https://cn.bing.com/chat", "");
        assert!(!copilot_home_ok(&home));
        let home = test_response(200, "https://copilot.microsoft.com/blocked", "");
        assert!(!copilot_home_ok(&home));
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
    fn copilot_api_ok_or_unauthorized_means_available() {
        // 401 = 未登录但服务可达,与 200 同判可用
        assert_eq!(
            classify_copilot_api(Some(&test_response(200, COPILOT_API_URL, "{}"))),
            UnlockStatus::Yes
        );
        assert_eq!(
            classify_copilot_api(Some(&test_response(401, COPILOT_API_URL, ""))),
            UnlockStatus::Yes
        );
    }

    #[test]
    fn copilot_api_403_is_web_only_risky() {
        assert_eq!(
            classify_copilot_api(Some(&test_response(403, COPILOT_API_URL, ""))),
            UnlockStatus::Risky,
            "API 拒绝 = 仅 Web 可用"
        );
    }

    #[test]
    fn copilot_api_unprobed_is_partial_risky() {
        // 主页可达但 API 探测网络失败:不连坐成 No
        assert_eq!(classify_copilot_api(None), UnlockStatus::Risky);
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
        assert!(MAX_BODY_BYTES >= 2 * 1024 * 1024, "Gemini 页面已超 920KB，缓冲上限应至少 2MB");

        let resp = ServiceResponse {
            status: 200,
            final_url: "https://gemini.google.com/app".to_string(),
            body: r#"<html>[45700351,null,true,null,null,null,"edHLke"]</html>"#.to_string(),
            truncated: false,
        };
        assert_eq!(classify_gemini(&resp, &params()), UnlockStatus::Yes);
    }
}
